//! Tests the result types and the tool contract against recorded Serper payloads.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

mod common;
#[path = "common/tool_calls.rs"]
mod tool_calls;

use ownserp_core::{AnswerBox, KnowledgeGraph, OrganicItem, PeopleAlsoAsk};
use serde_json::{Value, json};
use tool_calls::{
    call, error_code, error_message, fixture, mount, note_text, note_with_code, serve, tool_context,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(section: &Value) -> Value {
    let typed: T = serde_json::from_value(section.clone()).expect("typed section");
    serde_json::to_value(typed).expect("section serializes")
}

#[test]
fn the_typed_sections_reproduce_the_recorded_payload() {
    let recorded = fixture();
    let sections = [
        (
            "knowledgeGraph",
            round_trip::<KnowledgeGraph>(&recorded["knowledgeGraph"]),
        ),
        ("answerBox", round_trip::<AnswerBox>(&recorded["answerBox"])),
        (
            "peopleAlsoAsk",
            round_trip::<Vec<PeopleAlsoAsk>>(&recorded["peopleAlsoAsk"]),
        ),
        (
            "organic",
            round_trip::<Vec<OrganicItem>>(&recorded["organic"]),
        ),
    ];
    for (name, typed) in sections {
        assert_eq!(typed, recorded[name], "{name}");
    }
}

#[tokio::test]
async fn search_returns_a_typed_envelope_with_cost() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture()))
        .expect(1)
        .mount(&server)
        .await;
    let context = tool_context("search", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc", "num": 10})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)));
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.get("results").and_then(Value::as_array).map(Vec::len),
        Some(8)
    );
    assert!(body.get("knowledgeGraph").is_some());
    assert!(body.get("answerBox").is_some());
    assert_eq!(
        body.get("relatedSearches")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(6),
        "standard preset keeps six related searches"
    );
    assert!(
        body.pointer("/results/0/attributes").is_none(),
        "standard preset drops the attributes map"
    );
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(1)
    );
    let text = value
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .expect("summary text");
    assert!(text.starts_with("8 results"), "summary was: {text}");
    insta::assert_json_snapshot!("search_standard", body);
}

#[tokio::test]
async fn minimal_preset_drops_snippets_and_sections() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(fixture()),
    )
    .await;
    let context = tool_context("minimal", &server.uri(), 0);
    let value = call(
        &context,
        "search",
        json!({"q": "apple inc", "fields": "minimal"}),
    )
    .await;
    let body = value.get("structuredContent").expect("structured content");
    assert!(body.get("knowledgeGraph").is_none());
    assert!(body.get("relatedSearches").is_none());
    assert!(body.pointer("/results/0/snippet").is_none());
    assert!(body.pointer("/results/0/title").is_some());
}

#[tokio::test]
async fn unknown_arguments_are_rejected_before_any_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture()))
        .expect(0)
        .mount(&server)
        .await;
    let context = tool_context("unknown", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc", "bogus": true})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(true)));
    assert_eq!(error_code(&value), Some("ownserp.bad_request"));
    let message = value
        .pointer("/structuredContent/message")
        .and_then(Value::as_str)
        .expect("message");
    assert!(message.contains("unknown argument bogus"), "{message}");
    assert_eq!(
        value
            .pointer("/structuredContent/isRetryable")
            .and_then(Value::as_bool),
        Some(false)
    );
}

#[tokio::test]
async fn upstream_auth_failure_maps_to_a_stable_error_code() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(401).set_body_json(json!({"message": "Unauthorized"})),
    )
    .await;
    let context = tool_context("auth", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
    assert_eq!(error_code(&value), Some("ownserp.auth_failed"));
    let message = error_message(&value);
    assert!(message.contains("401"));
}

#[tokio::test]
async fn every_call_lands_in_the_ledger_chain() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(fixture()),
    )
    .await;
    let context = tool_context("ledger", &server.uri(), 0);
    call(&context, "search", json!({"q": "apple inc"})).await;
    let path = context.ledger().path().to_owned();
    let rows = ownserp_core::verify(&path).expect("chain verifies");
    assert_eq!(rows, 1);
    let totals = context.ledger().totals().expect("totals");
    assert_eq!(totals.calls, 1);
    assert_eq!(totals.credits, 1);
    assert_eq!(
        totals.per_tool.get("search").map(|entry| entry.calls),
        Some(1)
    );
}

#[tokio::test]
async fn a_cache_hit_costs_nothing_and_says_so() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture()))
        .expect(1)
        .mount(&server)
        .await;
    let context = tool_context("cache", &server.uri(), 60);
    let first = call(&context, "search", json!({"q": "apple inc"})).await;
    let second = call(&context, "search", json!({"q": "apple inc"})).await;
    assert_eq!(
        first
            .pointer("/structuredContent/cost/credits")
            .and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(
        second
            .pointer("/structuredContent/cost/credits")
            .and_then(Value::as_u64),
        Some(0)
    );
    assert_eq!(
        second
            .pointer("/structuredContent/cost/cacheHit")
            .and_then(Value::as_bool),
        Some(true)
    );
    let totals = context.ledger().totals().expect("totals");
    assert_eq!(totals.cache_hits, 1);
    assert_eq!(totals.credits, 1);
}

#[tokio::test]
async fn a_reported_credit_count_is_not_charged_again_on_a_cache_hit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "credits": 2,
            "organic": [{"title": "Apple", "link": "https://a.example/", "position": 1}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let context = tool_context("cache-credits", &server.uri(), 60);
    for _ in 0..2 {
        call(&context, "search", json!({"q": "apple inc"})).await;
    }
    let totals = context.ledger().totals().expect("totals");
    assert_eq!(totals.cache_hits, 1);
    assert_eq!(totals.credits, 2);
}

#[tokio::test]
async fn locations_are_free_and_unauthenticated() {
    let server = serve(
        "GET",
        "/locations",
        ResponseTemplate::new(200).set_body_json(json!([
            {
                "name": "Dhaka, Bangladesh",
                "canonicalName": "Dhaka,Bangladesh",
                "googleId": "ChIJL6wWn9nKVTcR",
                "countryCode": "BD",
                "targetType": "City"
            }
        ])),
    )
    .await;
    let context = tool_context("locations", &server.uri(), 0);
    let value = call(&context, "locations", json!({"q": "dhaka"})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)));
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.pointer("/results/0/canonicalName")
            .and_then(Value::as_str),
        Some("Dhaka,Bangladesh")
    );
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(0)
    );
}

#[tokio::test]
async fn a_search_answers_with_the_destination_links_by_default() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!({
            "organic": [
                {"title": "Apple", "link": "https://www.apple.com/", "position": 1},
                {"title": "Wikipedia", "link": "https://www.google.com/goto?url=CAESa", "position": 2}
            ],
            "credits": 1
        })),
    )
    .await;
    mount(
        &server,
        "POST",
        "/resolve",
        ResponseTemplate::new(200).set_body_json(json!({
            "organic": [
                {"title": "Apple", "link": "https://www.apple.com/", "position": 1},
                {"title": "Wikipedia", "link": "https://en.wikipedia.org/wiki/Apple_Inc.", "position": 2}
            ]
        })),
    )
    .await;
    let context = tool_context("auto-resolve", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple"})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)));
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.pointer("/results/1/link").and_then(Value::as_str),
        Some("https://en.wikipedia.org/wiki/Apple_Inc.")
    );
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(1)
    );
}

#[tokio::test]
async fn a_search_leaves_the_redirects_when_resolution_is_off() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!({
            "organic": [
                {"title": "Wikipedia", "link": "https://www.google.com/goto?url=CAESa", "position": 1}
            ],
            "credits": 1
        })),
    )
    .await;
    let context = tool_context("auto-resolve-off", &server.uri(), 0);
    let value = call(
        &context,
        "search",
        json!({"q": "apple", "resolveLinks": false}),
    )
    .await;
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.pointer("/results/0/link").and_then(Value::as_str),
        Some("https://www.google.com/goto?url=CAESa")
    );
}

#[tokio::test]
async fn resolve_turns_google_links_into_destinations_for_free() {
    let server = serve(
        "POST",
        "/resolve",
        ResponseTemplate::new(200).set_body_json(json!({
            "organic": [
                {"title": "Apple Inc. - Wikipedia", "link": "https://en.wikipedia.org/wiki/Apple_Inc."},
                {"title": "Apple", "link": "https://www.google.com/goto?url=CAESb"}
            ],
            "retryAfter": 20
        })),
    )
    .await;
    let context = tool_context("resolve", &server.uri(), 0);
    let value = call(
        &context,
        "resolve",
        json!({"links": [
            "https://www.google.com/goto?url=CAESa",
            "https://www.google.com/goto?url=CAESb"
        ]}),
    )
    .await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)));
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.pointer("/results/0/resolved").and_then(Value::as_str),
        Some("https://en.wikipedia.org/wiki/Apple_Inc.")
    );
    assert_eq!(
        body.pointer("/results/1/resolved").and_then(Value::as_str),
        Some("https://www.google.com/goto?url=CAESb")
    );
    assert_eq!(
        body.pointer("/retryAfter").and_then(Value::as_u64),
        Some(20)
    );
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(0)
    );
}

#[tokio::test]
async fn the_reviews_tool_requires_exactly_one_identifier() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    let context = tool_context("reviews", &server.uri(), 0);
    let value = call(&context, "reviews", json!({"cid": "123", "fid": "456"})).await;
    assert_eq!(error_code(&value), Some("ownserp.bad_request"));
}

#[tokio::test]
async fn every_search_family_tool_projects_its_own_section() {
    let cases = vec![
        (
            "/news",
            "news",
            json!({"q": "x"}),
            json!({"news": [{"title": "n", "link": "l", "position": 1}]}),
        ),
        (
            "/images",
            "images",
            json!({"q": "x"}),
            json!({"images": [{"title": "i", "imageUrl": "u", "position": 1}]}),
        ),
        (
            "/places",
            "places",
            json!({"q": "x"}),
            json!({"places": [{"title": "p", "address": "a", "position": 1}]}),
        ),
        (
            "/videos",
            "videos",
            json!({"q": "x"}),
            json!({"videos": [{"title": "v", "link": "l", "position": 1}]}),
        ),
        (
            "/shopping",
            "shopping",
            json!({"q": "x"}),
            json!({"shopping": [{"title": "s", "price": "$1", "position": 1}]}),
        ),
        (
            "/scholar",
            "scholar",
            json!({"q": "x"}),
            json!({"organic": [{"title": "p", "link": "l", "position": 1}]}),
        ),
        (
            "/patents",
            "patents",
            json!({"q": "x"}),
            json!({"patents": [{"title": "p", "link": "l", "position": 1}]}),
        ),
        (
            "/autocomplete",
            "autocomplete",
            json!({"q": "x"}),
            json!({"suggestions": [{"value": "a"}]}),
        ),
        (
            "/lens",
            "lens",
            json!({"url": "https://example.org/a.png"}),
            json!({"visualMatches": [{"title": "m", "link": "l", "position": 1}]}),
        ),
        (
            "/maps",
            "maps",
            json!({"q": "x", "ll": "@1.5,2.5,14z"}),
            json!({"places": [{"title": "p", "position": 1}]}),
        ),
    ];
    for (endpoint, tool, args, body) in cases {
        let server = serve(
            "POST",
            endpoint,
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
        let context = tool_context(&format!("family{tool}"), &server.uri(), 0);
        let value = call(&context, tool, args).await;
        assert_eq!(
            value.get("isError"),
            Some(&Value::Bool(false)),
            "{tool} failed: {value}"
        );
        let count = value
            .pointer("/structuredContent/results")
            .and_then(Value::as_array)
            .map(Vec::len);
        assert_eq!(count, Some(1), "{tool} returned {count:?}");
    }
}

fn organic_page(count: usize) -> Value {
    let organic: Vec<Value> = (1..=count)
        .map(|position| {
            json!({
                "title": format!("result {position}"),
                "link": format!("https://example.org/{position}"),
                "position": position
            })
        })
        .collect();
    json!({ "organic": organic, "credits": 1 })
}

#[tokio::test]
async fn a_raised_result_count_is_named_in_a_note() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(organic_page(3)),
    )
    .await;
    let context = tool_context("note-adjusted", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple", "num": 5})).await;
    let note = note_with_code(&value, "input_adjusted").expect("an input_adjusted note");
    let message = note_text(note, "message");
    assert!(
        message.contains("num") && message.contains("10"),
        "{message}"
    );
    assert!(!note_text(note, "nextStep").is_empty(), "{note}");
    let text = value
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .expect("summary");
    assert!(text.contains(message), "{text}");
    let requests = server.received_requests().await.expect("recording");
    let sent: Value = serde_json::from_slice(&requests[0].body).expect("sent body");
    assert_eq!(sent["num"], 10);
}

#[tokio::test]
async fn a_full_page_names_the_next_page_and_its_price() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(organic_page(10)),
    )
    .await;
    let context = tool_context("note-next-page", &server.uri(), 0);
    let full = call(
        &context,
        "search",
        json!({"q": "apple", "resolveLinks": false}),
    )
    .await;
    let note = note_with_code(&full, "next_page").expect("a next_page note");
    let next_step = note_text(note, "nextStep");
    assert!(next_step.contains("page 2"), "{next_step}");
    assert!(next_step.contains("1 credit"), "{next_step}");

    let short = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(organic_page(4)),
    )
    .await;
    let context = tool_context("note-short-page", &short.uri(), 0);
    let partial = call(
        &context,
        "search",
        json!({"q": "apple", "resolveLinks": false}),
    )
    .await;
    assert!(note_with_code(&partial, "next_page").is_none(), "{partial}");
}

#[tokio::test]
async fn a_shaped_query_reaches_serper_as_one_operator_string() {
    let server = serve(
        "POST",
        "/news",
        ResponseTemplate::new(200).set_body_json(json!({"news": []})),
    )
    .await;
    let context = tool_context("query-shaping", &server.uri(), 0);
    let value = call(
        &context,
        "news",
        json!({
            "q": "rate cut",
            "exactPhrases": ["central bank"],
            "sites": ["reuters.com"],
            "publishedAfter": "2026-01-01"
        }),
    )
    .await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    let requests = server.received_requests().await.expect("recording");
    let sent: Value = serde_json::from_slice(&requests[0].body).expect("sent body");
    assert_eq!(
        sent["q"],
        "rate cut \"central bank\" site:reuters.com after:2026-01-01"
    );

    let refused = call(&context, "news", json!({"q": "x", "filetypes": ["exe"]})).await;
    assert_eq!(error_code(&refused), Some("ownserp.bad_request"));
}

#[tokio::test]
async fn places_maps_and_shopping_refuse_a_query_shaping_argument_before_any_request() {
    for (route, tool) in [
        ("/places", "places"),
        ("/maps", "maps"),
        ("/shopping", "shopping"),
    ] {
        let server = serve(
            "POST",
            route,
            ResponseTemplate::new(200).set_body_json(json!({})),
        )
        .await;
        let context = tool_context(&format!("plain{tool}"), &server.uri(), 0);
        let refused = call(
            &context,
            tool,
            json!({"q": "coffee", "sites": ["example.com"]}),
        )
        .await;
        assert_eq!(
            error_code(&refused),
            Some("ownserp.bad_request"),
            "{tool}: {refused}"
        );
        assert!(
            error_message(&refused).contains("sites"),
            "{tool}: {refused}"
        );
        let requests = server.received_requests().await.expect("recording");
        assert!(requests.is_empty(), "{tool} sent a request");
    }
}
