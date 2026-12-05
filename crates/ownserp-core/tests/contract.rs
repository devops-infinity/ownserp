//! Tests the result types and the tool contract against recorded Serper payloads.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

mod common;

use ownserp_core::ToolContext;

mod contexts {
    use std::ops::Deref;

    use ownserp_core::{Settings, ToolContext};

    use crate::common::{ScratchDir, no_env, settings_in};

    pub(crate) struct Scoped {
        ctx: ToolContext,
        _scratch: ScratchDir,
    }

    impl Deref for Scoped {
        type Target = ToolContext;

        fn deref(&self) -> &ToolContext {
            &self.ctx
        }
    }

    pub(crate) fn context(label: &str, base_url: &str, cache_ttl_secs: u64) -> Scoped {
        context_with(label, base_url, cache_ttl_secs, false)
    }

    pub(crate) fn context_with(
        label: &str,
        base_url: &str,
        cache_ttl_secs: u64,
        enable_batch: bool,
    ) -> Scoped {
        let scratch = ScratchDir::new(label);
        let settings = settings_in(&scratch, test_key, |overrides| {
            let mut built = overrides;
            built.cache_ttl_secs = Some(cache_ttl_secs);
            built.enable_batch = Some(enable_batch);
            built
        })
        .expect("settings load");
        connected(scratch, settings, Some(base_url))
    }

    pub(crate) fn context_with_profile(label: &str, base_url: &str, profile_text: &str) -> Scoped {
        let scratch = ScratchDir::new(label);
        std::fs::write(scratch.profile(), profile_text).expect("profile");
        let settings = settings_in(&scratch, test_key, |overrides| overrides).expect("settings");
        connected(scratch, settings, Some(base_url))
    }

    pub(crate) fn keyless_context(label: &str, base_url: Option<&str>) -> Scoped {
        let scratch = ScratchDir::new(label);
        let settings = settings_in(&scratch, no_env, |overrides| overrides).expect("settings load");
        connected(scratch, settings, base_url)
    }

    fn test_key(name: &str) -> Option<String> {
        (name == "SERPER_API_KEY").then(|| "test-key".to_owned())
    }

    fn connected(scratch: ScratchDir, settings: Settings, base_url: Option<&str>) -> Scoped {
        let ctx = match base_url {
            Some(base_url) => ToolContext::with_base_url(settings, base_url),
            None => ToolContext::new(settings),
        }
        .expect("context");
        Scoped {
            ctx,
            _scratch: scratch,
        }
    }
}

use contexts::{context, context_with, context_with_profile, keyless_context};
use ownserp_core::call_tool;
use ownserp_core::{
    AccountProbe, AnswerBox, HealthProbe, KnowledgeGraph, OrganicItem, PeopleAlsoAsk,
};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const RECORDED_SEARCH: &str = include_str!("fixtures/search.json");

fn fixture() -> Value {
    serde_json::from_str(RECORDED_SEARCH).expect("recorded fixture")
}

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

fn arguments(value: Value) -> Map<String, Value> {
    value.as_object().expect("object arguments").clone()
}

fn result_json(result: &impl serde::Serialize) -> Value {
    serde_json::to_value(result).expect("result serializes")
}

fn error_code(value: &Value) -> Option<&str> {
    value
        .get("structuredContent")
        .and_then(|body| body.get("code"))
        .and_then(Value::as_str)
}

fn error_message(value: &Value) -> &str {
    value
        .pointer("/structuredContent/message")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

async fn call(ctx: &ToolContext, tool: &str, args: Value) -> Value {
    let args = arguments(args);
    let result = call_tool(ctx, tool, Some(&args), &CancellationToken::new()).await;
    result_json(&result)
}

async fn mount(server: &MockServer, verb: &str, route: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn serve(verb: &str, route: &str, response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    mount(&server, verb, route, response).await;
    server
}

async fn assert_booked_free_and_counted(ctx: &ToolContext, failure: &str) {
    let ledger = std::fs::read_to_string(ctx.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_actual\":0"),
        "{failure} must be booked at zero: {ledger}"
    );

    let body = call(ctx, "usage", json!({})).await;
    assert_eq!(
        body.pointer("/structuredContent/credits")
            .and_then(Value::as_u64),
        Some(0),
        "{failure} must not spend credits"
    );
    assert_eq!(
        body.pointer("/structuredContent/calls")
            .and_then(Value::as_u64),
        Some(1),
        "{failure} is still one recorded call"
    );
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
    let ctx = context("search", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc", "num": 10})).await;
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
    let ctx = context("minimal", &server.uri(), 0);
    let value = call(
        &ctx,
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
    let ctx = context("unknown", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc", "bogus": true})).await;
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
    let ctx = context("auth", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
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
    let ctx = context("ledger", &server.uri(), 0);
    call(&ctx, "search", json!({"q": "apple inc"})).await;
    let path = ctx.ledger().path().to_owned();
    let rows = ownserp_core::verify(&path).expect("chain verifies");
    assert_eq!(rows, 1);
    let totals = ctx.ledger().totals().expect("totals");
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
    let ctx = context("cache", &server.uri(), 60);
    let first = call(&ctx, "search", json!({"q": "apple inc"})).await;
    let second = call(&ctx, "search", json!({"q": "apple inc"})).await;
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
    let totals = ctx.ledger().totals().expect("totals");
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
            "organic": []
        })))
        .expect(1)
        .mount(&server)
        .await;
    let ctx = context("cache-credits", &server.uri(), 60);
    for _ in 0..2 {
        call(&ctx, "search", json!({"q": "apple inc"})).await;
    }
    let totals = ctx.ledger().totals().expect("totals");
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
    let ctx = context("locations", &server.uri(), 0);
    let value = call(&ctx, "locations", json!({"q": "dhaka"})).await;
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
    let ctx = context("auto-resolve", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple"})).await;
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
    let ctx = context("auto-resolve-off", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple", "resolveLinks": false})).await;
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
    let ctx = context("resolve", &server.uri(), 0);
    let value = call(
        &ctx,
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
async fn scrape_reports_the_credits_the_response_names() {
    let server = serve(
        "POST",
        "/",
        ResponseTemplate::new(200).set_body_json(json!({
            "markdown": "# Example\n\nBody text.",
            "credits": 6
        })),
    )
    .await;
    let ctx = context("scrape", &server.uri(), 0);
    let value = call(&ctx, "scrape", json!({"url": "https://example.org/page"})).await;
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(body.get("credits").and_then(Value::as_u64), Some(6));
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(6)
    );
    assert!(
        body.get("markdown")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("Example"))
    );
}

#[tokio::test]
async fn a_disabled_batch_tool_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(0)
        .mount(&server)
        .await;
    let ctx = context("batchoff", &server.uri(), 0);
    let value = call(
        &ctx,
        "batch",
        json!({"kind": "search", "queries": [{"q": "a"}]}),
    )
    .await;
    assert_eq!(error_code(&value), Some("ownserp.tool_disabled"));
    assert!(
        value.to_string().contains("enable_batch"),
        "the refusal must name the switch: {value}"
    );
}

#[tokio::test]
async fn scraping_above_the_ceiling_is_refused_before_spending() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"markdown": "x"})))
        .expect(0)
        .mount(&server)
        .await;
    let ctx = context_with_profile("ceiling", &server.uri(), "per_call_credit_ceiling = 5\n");
    let value = call(&ctx, "scrape", json!({"url": "https://example.org/hard"})).await;
    assert_eq!(error_code(&value), Some("ownserp.budget_refused"));
    assert_eq!(
        value
            .pointer("/structuredContent/nextCalls/0/tool")
            .and_then(Value::as_str),
        Some("usage")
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
    let ctx = context("reviews", &server.uri(), 0);
    let value = call(&ctx, "reviews", json!({"cid": "123", "fid": "456"})).await;
    assert_eq!(error_code(&value), Some("ownserp.bad_request"));
}

#[tokio::test]
async fn a_one_credit_call_fits_a_one_credit_budget() {
    let server = serve(
        "POST",
        "/reviews",
        ResponseTemplate::new(200).set_body_json(json!({
            "reviews": [
                {"rating": 4.5, "date": "2026-01-02", "snippet": "fine", "author": "A", "title": "T", "position": 1}
            ]
        })),
    )
    .await;
    let ctx = context_with_profile("budget-once", &server.uri(), "session_budget_credits = 1\n");
    let value = call(&ctx, "reviews", json!({"cid": "123"})).await;
    assert_eq!(
        error_code(&value),
        None,
        "a one-credit call must fit a one-credit budget"
    );
    assert_eq!(
        value
            .get("structuredContent")
            .and_then(|body| body.get("cost"))
            .and_then(|cost| cost.get("credits"))
            .and_then(Value::as_u64),
        Some(1)
    );
}

fn assert_settled(ctx: &ToolContext, credits: u64) {
    let totals = ctx.ledger().totals().expect("totals");
    assert_eq!(totals.credits, credits);
    assert_eq!(ctx.ledger().pending(), 0, "no reservation may stay held");
}

fn assert_budget_refused(value: &Value) {
    assert_eq!(error_code(value), Some("ownserp.budget_refused"), "{value}");
    assert_eq!(
        value
            .pointer("/structuredContent/nextCalls/0/tool")
            .and_then(Value::as_str),
        Some("usage"),
        "{value}"
    );
}

async fn expect_no_post() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_spent_session_budget_refuses_the_next_call_before_any_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/reviews"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"reviews": []})))
        .expect(1)
        .mount(&server)
        .await;
    let ctx = context_with_profile(
        "budget-spent",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    let first = call(&ctx, "reviews", json!({"cid": "123"})).await;
    assert_eq!(error_code(&first), None, "{first}");
    assert_settled(&ctx, 1);

    let second = call(&ctx, "reviews", json!({"cid": "456"})).await;
    assert_budget_refused(&second);
    assert_settled(&ctx, 1);
}

#[tokio::test]
async fn a_batch_above_the_session_budget_is_refused_before_any_request() {
    let server = expect_no_post().await;
    let ctx = context_with_profile(
        "budget-batch",
        &server.uri(),
        "enable_batch = true\nsession_budget_credits = 1\n",
    );
    let value = call(
        &ctx,
        "batch",
        json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]}),
    )
    .await;
    assert_budget_refused(&value);
    assert!(
        error_message(&value).contains("2 more"),
        "two queries hold two credits: {value}"
    );
    let requests = server.received_requests().await.expect("recording");
    assert!(requests.is_empty(), "no query may reach the upstream");
    assert_settled(&ctx, 0);
}

#[tokio::test]
async fn usage_shows_the_budget_other_processes_hold_and_reserve_agrees() {
    let server = expect_no_post().await;
    let ctx = context_with_profile(
        "budget-elsewhere",
        &server.uri(),
        "session_budget_credits = 10\n",
    );
    let other = ownserp_core::Ledger::open(ctx.ledger().path()).expect("another process");
    let held = other
        .reserve(
            ownserp_core::Credits::new(6),
            ownserp_core::Credits::new(10),
        )
        .expect("held elsewhere");
    let usage = call(&ctx, "usage", json!({})).await;
    assert_eq!(
        usage
            .pointer("/structuredContent/budgetRemaining")
            .and_then(Value::as_u64),
        Some(4),
        "{usage}"
    );
    let value = call(&ctx, "scrape", json!({"url": "https://example.org/page"})).await;
    assert_eq!(
        error_code(&value),
        Some("ownserp.budget_refused"),
        "{value}"
    );
    let body = value.get("structuredContent").expect("body");
    assert_eq!(body["budgetCause"], "heldElsewhere", "{value}");
    assert_eq!(body["isRetryable"], true, "{value}");
    let wait = body["retryAfterSecs"].as_u64().expect("a wait");
    assert!((1..=600).contains(&wait), "{value}");
    assert_eq!(
        body.pointer("/nextCalls/0/tool"),
        Some(&json!("scrape")),
        "{value}"
    );
    assert_eq!(
        body.pointer("/nextCalls/0/afterSecs"),
        Some(&json!(wait)),
        "{value}"
    );
    assert!(
        error_message(&value).contains("6 held by other processes"),
        "{value}"
    );
    assert!(error_message(&value).contains("expires in"), "{value}");
    drop(held);
    drop(other);
}

#[tokio::test]
async fn a_scrape_holds_its_maximum_price_against_the_session_budget() {
    let server = expect_no_post().await;
    let ctx = context_with_profile(
        "budget-scrape",
        &server.uri(),
        "session_budget_credits = 5\n",
    );
    let value = call(&ctx, "scrape", json!({"url": "https://example.org/page"})).await;
    assert_budget_refused(&value);
    assert!(
        error_message(&value).contains("10 more"),
        "a scrape reserves ten credits: {value}"
    );
    let requests = server.received_requests().await.expect("recording");
    assert!(
        requests.is_empty(),
        "the scrape must not reach the upstream"
    );
    assert_settled(&ctx, 0);
}

#[tokio::test]
async fn a_server_error_charges_nothing() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})),
    )
    .await;
    let ctx = context("server-error-charge", &server.uri(), 0);
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(error_code(&failed), Some("ownserp.upstream_failed"));
    assert_eq!(
        failed
            .pointer("/structuredContent/isRetryable")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        failed
            .pointer("/structuredContent/nextCalls/0/tool")
            .and_then(Value::as_str),
        Some("status")
    );

    assert_booked_free_and_counted(&ctx, "a 5xx").await;
}

#[tokio::test]
async fn a_scrape_without_a_reported_price_books_the_maximum_estimate() {
    let server = serve(
        "POST",
        "/",
        ResponseTemplate::new(200).set_body_json(json!({"markdown": "# Title\n\nBody."})),
    )
    .await;
    let ctx = context("scrape-estimate", &server.uri(), 0);
    let result = call(&ctx, "scrape", json!({"url": "https://example.org/page"})).await;
    assert_eq!(error_code(&result), None);
    let ledger = std::fs::read_to_string(ctx.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_estimated\":10"),
        "an unknown scrape price must keep the maximum estimate: {ledger}"
    );
    assert!(
        ledger.contains("\"credits_actual\":null"),
        "an unknown scrape price must not book a figure: {ledger}"
    );
}

#[tokio::test]
async fn an_exhausted_balance_reports_its_own_code_and_top_up_remedy() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(400).set_body_json(json!({"message": "Not enough credits"})),
    )
    .await;
    let ctx = context("exhausted", &server.uri(), 0);
    let body = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(
        error_code(&body),
        Some("ownserp.credits_exhausted"),
        "an exhausted balance must not read as a rate limit"
    );
    assert!(
        body.to_string().contains("serper.dev/dashboard"),
        "the remedy must name the top-up step: {body}"
    );
}

#[tokio::test]
async fn a_rejected_call_charges_nothing() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(403).set_body_json(json!({"message": "bad key"})),
    )
    .await;
    let ctx = context("rejected-charge", &server.uri(), 0);
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(error_code(&failed), Some("ownserp.auth_failed"));

    assert_booked_free_and_counted(&ctx, "a rejected call").await;
}

#[tokio::test]
async fn a_recorded_call_survives_a_ledger_lock() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!({
            "searchParameters": {"q": "x", "type": "search"},
            "organic": [{"title": "t", "link": "l", "snippet": "s", "position": 1}],
            "credits": 1
        })),
    )
    .await;
    let ctx = context("locked-ledger", &server.uri(), 0);
    let lock = hold_ledger(&ctx);

    let value = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(
        error_code(&value),
        None,
        "a paid call must answer even when its row cannot be written"
    );
    assert_eq!(
        value
            .pointer("/structuredContent/cost/credits")
            .and_then(Value::as_u64),
        Some(1)
    );
    assert_eq!(ctx.ledger().queued(), 1, "the row waits in the queue");
    assert_eq!(ctx.ledger().queued_credits().get(), 1);
    lock.release();
    assert_written_after_release(&ctx, 1).await;
    assert_eq!(ctx.ledger().totals().expect("totals").credits, 1);
}

struct HeldLock {
    release: std::sync::mpsc::Sender<()>,
    holder: std::thread::JoinHandle<()>,
}

impl HeldLock {
    fn release(self) {
        self.release.send(()).expect("signal the holder");
        self.holder.join().expect("holder");
    }
}

fn hold_ledger(ctx: &ToolContext) -> HeldLock {
    let path = ctx.ledger().path().to_owned();
    let (locked, is_locked) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .expect("holder");
        file.try_lock().expect("exclusive lock");
        locked.send(()).expect("report the lock");
        let _ = released.recv();
        let _ = file.unlock();
    });
    is_locked.recv().expect("the holder took the lock");
    HeldLock { release, holder }
}

async fn assert_written_after_release(ctx: &ToolContext, rows: u64) {
    let path = ctx.ledger().path().to_owned();
    let step = std::time::Duration::from_millis(250);
    for _ in 0..40 {
        if ctx.ledger().queued() == 0 && ownserp_core::verify(&path).ok() == Some(rows) {
            break;
        }
        tokio::time::sleep(step).await;
    }
    assert_eq!(ownserp_core::verify(&path).expect("chain verifies"), rows);
    assert_eq!(
        ctx.ledger().queued(),
        0,
        "the queue drains once the lock is free"
    );
    assert_eq!(ctx.ledger().lost(), 0, "no row may be lost");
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
        let ctx = context(&format!("family{tool}"), &server.uri(), 0);
        let value = call(&ctx, tool, args).await;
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

#[tokio::test]
async fn the_batch_tool_reports_each_query() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!([
            {"searchParameters": {"q": "a"}, "organic": [{"title": "one", "link": "l", "position": 1}]},
            {"searchParameters": {"q": "b"}, "organic": [{"title": "two", "link": "l", "position": 1}]}
        ])),
    )
    .await;
    let ctx = context_with("batchtool", &server.uri(), 0, true);
    let args = json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]});
    let value = call(&ctx, "batch", args).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    let body = value.get("structuredContent").expect("structured content");
    let entries = body
        .get("entries")
        .and_then(Value::as_array)
        .expect("entries");
    assert_eq!(entries.len(), 2);
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(2),
        "two queries at one credit each"
    );
    assert_eq!(
        entries
            .first()
            .and_then(|entry| entry.get("query"))
            .and_then(Value::as_str),
        Some("a")
    );
}

#[tokio::test]
async fn a_batch_query_with_no_upstream_entry_is_named_and_still_charged() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!([
            {"searchParameters": {"q": "a"}, "organic": [{"title": "one", "link": "l", "position": 1}]}
        ])),
    )
    .await;
    let ctx = context_with("batch-short", &server.uri(), 0, true);
    let args = json!({"kind": "search", "queries": [{"q": "a"}, {"q": " b "}]});
    let value = call(&ctx, "batch", args).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.get("entries").and_then(Value::as_array).map(Vec::len),
        Some(2)
    );
    assert_eq!(
        body.pointer("/entries/1"),
        Some(&json!({
            "query": "b",
            "results": [],
            "error": "Serper returned no entry for this query, and it may still have been billed"
        }))
    );
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(2),
        "the unanswered query keeps its estimate"
    );
    assert_settled(&ctx, 2);
}

#[tokio::test]
async fn scrape_returns_video_objects_as_well_as_video_strings() {
    let server = serve(
        "POST",
        "/",
        ResponseTemplate::new(200).set_body_json(json!({
            "markdown": "# Title",
            "videos": [
                "https://example.org/a.mp4",
                {"url": "https://example.org/b.mp4", "title": "Cl\u{202E}ip"}
            ],
            "credits": 2
        })),
    )
    .await;
    let ctx = context("scrape-videos", &server.uri(), 0);
    let value = call(
        &ctx,
        "scrape",
        json!({"url": "https://example.org/page", "includeVideos": true}),
    )
    .await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    assert_eq!(
        value.pointer("/structuredContent/videos"),
        Some(&json!([
            "https://example.org/a.mp4",
            {"url": "https://example.org/b.mp4", "title": "Clip"}
        ]))
    );
}

#[tokio::test]
async fn the_usage_tool_reads_the_local_ledger() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(fixture()),
    )
    .await;
    let ctx = context("usagetool", &server.uri(), 0);
    call(&ctx, "search", json!({"q": "apple inc"})).await;
    let value = call(&ctx, "usage", json!({})).await;
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(body.get("calls").and_then(Value::as_u64), Some(1));
    assert_eq!(body.get("credits").and_then(Value::as_u64), Some(1));
    assert!(body.get("liveBalance").is_none());
}

#[tokio::test]
async fn a_batch_above_the_query_limit_is_refused_before_any_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(0)
        .mount(&server)
        .await;
    let ctx = context_with("batch-limit", &server.uri(), 0, true);
    let queries: Vec<Value> = (0..101)
        .map(|index| json!({"q": format!("q{index}")}))
        .collect();
    let value = call(&ctx, "batch", json!({"kind": "search", "queries": queries})).await;
    assert_eq!(error_code(&value), Some("ownserp.bad_request"), "{value}");
    let message = error_message(&value);
    assert!(message.contains("queries holds 101 items"), "{message}");
    let requests = server.received_requests().await.expect("recording");
    assert!(requests.is_empty(), "no query may reach the upstream");
}

async fn live_usage(ctx: &ToolContext) -> Value {
    let value = call(ctx, "usage", json!({"live": true})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    value
        .get("structuredContent")
        .cloned()
        .expect("structured content")
}

#[tokio::test]
async fn a_live_usage_call_reads_the_account_balance() {
    let server = serve(
        "GET",
        "/account",
        ResponseTemplate::new(200).set_body_json(json!({"credits": 1234})),
    )
    .await;
    let body = live_usage(&context("live-balance", &server.uri(), 0)).await;
    assert_eq!(body.get("liveBalance").and_then(Value::as_u64), Some(1234));
    assert!(body.get("liveBalanceError").is_none(), "{body}");
}

#[tokio::test]
async fn a_live_usage_call_names_why_the_balance_was_not_read() {
    let refused = serve("GET", "/account", ResponseTemplate::new(401)).await;
    let empty = serve(
        "GET",
        "/account",
        ResponseTemplate::new(200).set_body_json(json!({"plan": "starter"})),
    )
    .await;
    let cases = [
        (context("live-refused", &refused.uri(), 0), "answered 401"),
        (
            context("live-empty", &empty.uri(), 0),
            "carried no credit balance",
        ),
        (
            keyless_context("live-keyless", Some(&empty.uri())),
            "no API key",
        ),
    ];
    for (ctx, reason) in cases {
        let body = live_usage(&ctx).await;
        assert!(body.get("liveBalance").is_none(), "{body}");
        let error = body
            .get("liveBalanceError")
            .and_then(Value::as_str)
            .expect("liveBalanceError");
        assert!(error.contains(reason), "{error}");
    }
}

#[tokio::test]
async fn a_live_usage_call_to_an_unreachable_upstream_says_the_probe_failed() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = closed.local_addr().expect("address").port();
    drop(closed);
    let ctx = context("live-unreachable", &format!("http://127.0.0.1:{port}"), 0);
    let body = live_usage(&ctx).await;
    assert!(body.get("liveBalance").is_none(), "{body}");
    let error = body
        .get("liveBalanceError")
        .and_then(Value::as_str)
        .expect("liveBalanceError");
    assert!(
        error.starts_with("not read: the account probe failed: error sending request"),
        "{error}"
    );
}

#[tokio::test]
async fn a_held_ledger_lock_reports_the_last_known_usage_snapshot() {
    let server = MockServer::start().await;
    let ctx = context("usage-locked", &server.uri(), 0);
    let lock = hold_ledger(&ctx);
    let value = call(&ctx, "usage", json!({})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    assert_eq!(
        value
            .pointer("/structuredContent/ledger/creditsStale")
            .and_then(Value::as_bool),
        Some(true),
        "{value}"
    );
    let text = value
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .expect("summary text");
    assert!(text.contains("last known snapshot"), "{text}");
    lock.release();
    assert_written_after_release(&ctx, 0).await;
    let fresh = call(&ctx, "usage", json!({})).await;
    assert_eq!(
        fresh
            .pointer("/structuredContent/ledger/creditsStale")
            .and_then(Value::as_bool),
        Some(false),
        "{fresh}"
    );
}

#[tokio::test]
async fn a_non_json_success_body_is_an_upstream_error() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_string("<html>not json</html>"),
    )
    .await;
    let ctx = context("nonjson", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(true)));
    assert_eq!(error_code(&value), Some("ownserp.upstream_failed"));
    let message = error_message(&value);
    assert!(message.contains("not JSON"), "message was: {message}");
}

#[tokio::test]
async fn an_oversized_announced_body_is_refused_before_reading() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_string(" ".repeat(4 * 1024 * 1024 + 10)),
    )
    .await;
    let ctx = context("oversize", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(true)));
    let message = error_message(&value);
    assert!(message.contains("announced"), "message was: {message}");
}

#[tokio::test]
async fn a_scrape_larger_than_the_budget_is_trimmed_and_marked() {
    let server = MockServer::start().await;
    let oversized_markdown = "word ".repeat(60_000);
    mount(
        &server,
        "POST",
        "/",
        ResponseTemplate::new(200)
            .set_body_json(json!({"markdown": oversized_markdown, "credits": 2})),
    )
    .await;
    let ctx = context("scrapebudget", &server.uri(), 0);
    let value = call(&ctx, "scrape", json!({"url": "https://example.org/long"})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)));
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(body.get("truncated"), Some(&Value::Bool(true)));
    let size = serde_json::to_vec(body).expect("serialize").len();
    assert!(size <= 262_144, "trimmed body is {size} bytes");
}

#[tokio::test]
async fn a_server_error_on_a_paid_call_is_not_sent_again() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({"message": "busy"})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount(
        &server,
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(fixture()),
    )
    .await;
    let ctx = context("noretry", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
    assert_eq!(
        error_code(&value),
        Some("ownserp.upstream_failed"),
        "{value}"
    );
    assert_eq!(
        value
            .pointer("/structuredContent/isRetryable")
            .and_then(Value::as_bool),
        Some(true),
        "the caller decides whether to pay for a second attempt"
    );
    let requests = server.received_requests().await.expect("recording");
    assert_eq!(
        requests.len(),
        1,
        "a paid POST must reach the upstream once"
    );
}

#[tokio::test]
async fn a_rate_limit_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"message": "slow down"})))
        .expect(1)
        .mount(&server)
        .await;
    let ctx = context("retry429", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
    assert_eq!(error_code(&value), Some("ownserp.rate_limited"));
}

#[tokio::test]
async fn a_cancelled_call_reports_cancellation() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200)
            .set_delay(std::time::Duration::from_secs(2))
            .set_body_json(json!({"organic": []})),
    )
    .await;
    let ctx = context("cancel", &server.uri(), 0);
    let args = arguments(json!({"q": "apple inc"}));
    let token = CancellationToken::new();
    let signal = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        signal.cancel();
    });
    let result = call_tool(&ctx, "search", Some(&args), &token).await;
    let value = result_json(&result);
    assert_eq!(error_code(&value), Some("ownserp.cancelled"));
}

#[tokio::test]
async fn an_upstream_error_message_is_sanitized_and_capped() {
    let server = MockServer::start().await;
    let noisy = format!("bad\u{200B}\u{061C}{}", "word ".repeat(200));
    mount(
        &server,
        "POST",
        "/search",
        ResponseTemplate::new(500).set_body_json(json!({"message": noisy})),
    )
    .await;
    let ctx = context("noisyerror", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
    let message = value
        .pointer("/structuredContent/message")
        .and_then(Value::as_str)
        .expect("message");
    assert!(!message.contains('\u{200B}'));
    assert!(!message.contains('\u{061C}'));
    assert!(
        message.chars().count() <= 330,
        "message was {} chars, above the capped body plus the 23 character prefix",
        message.chars().count()
    );
}

#[tokio::test]
async fn the_health_and_balance_probes_read_their_own_paths() {
    let server = serve(
        "GET",
        "/health",
        ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})),
    )
    .await;
    mount(
        &server,
        "GET",
        "/account",
        ResponseTemplate::new(200).set_body_json(json!({"credits": 1234})),
    )
    .await;
    let ctx = context("probes", &server.uri(), 0);
    let cancellation = CancellationToken::new();
    assert_eq!(
        ctx.client().health(&cancellation).await,
        HealthProbe::Answered(json!({"status": "ok"}))
    );
    assert_eq!(
        ctx.client().account_probe(&cancellation).await,
        AccountProbe::Answered {
            status: 200,
            credits: Some(1234)
        }
    );
}

#[tokio::test]
async fn a_refused_probe_reports_its_real_status() {
    let server = serve("GET", "/health", ResponseTemplate::new(503)).await;
    mount(&server, "GET", "/account", ResponseTemplate::new(401)).await;
    let ctx = context("probesfail", &server.uri(), 0);
    let cancellation = CancellationToken::new();
    assert_eq!(
        ctx.client().health(&cancellation).await,
        HealthProbe::Rejected { status: 503 }
    );
    assert_eq!(
        ctx.client().account_probe(&cancellation).await,
        AccountProbe::Answered {
            status: 401,
            credits: None
        }
    );
    let status = call(&ctx, "status", json!({})).await;
    assert_eq!(
        error_code(&status),
        Some("ownserp.upstream_failed"),
        "{status}"
    );
    assert_eq!(error_message(&status), "api.serper.dev/health answered 503");
    assert_eq!(retryable(&status), Some(true), "{status}");
    assert!(
        remedy_text(&status).contains("nothing was billed"),
        "{status}"
    );
    let ledger = std::fs::read_to_string(ctx.ledger().path()).expect("ledger");
    assert!(ledger.contains("\"credits_actual\":0"), "{ledger}");
}

#[tokio::test]
async fn the_status_tool_reports_the_service_state() {
    let server = serve(
        "GET",
        "/health",
        ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "info": {"region": "us"}
        })),
    )
    .await;
    let ctx = context("status", &server.uri(), 0);
    let value = call(&ctx, "status", json!({})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(body.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(0)
    );
}

#[tokio::test]
async fn reported_credits_replace_the_estimate() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!({
            "credits": 3,
            "organic": [{"title": "one", "link": "l", "position": 1}]
        })),
    )
    .await;
    let ctx = context("reported", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple inc"})).await;
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(3),
        "the cost object carries the reported figure"
    );
    let ledger = std::fs::read_to_string(ctx.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_actual\":3"),
        "ledger was: {ledger}"
    );
}

#[tokio::test]
async fn a_paid_call_without_a_key_is_refused_locally_with_the_local_remedy() {
    let ctx = keyless_context("paid", None);
    let body = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(
        error_code(&body),
        Some("ownserp.auth_missing"),
        "a missing key must be caught before the network call: {body}"
    );
    assert!(
        body.to_string().contains("config set-api-key"),
        "the remedy must name the local fix: {body}"
    );
}

#[tokio::test]
async fn a_free_tool_still_answers_when_no_key_is_set() {
    let ctx = keyless_context("free", None);
    let answered = call_tool(&ctx, "usage", None, &CancellationToken::new()).await;
    assert_eq!(
        result_json(&answered)
            .get("isError")
            .and_then(Value::as_bool),
        Some(false),
        "a free tool must not be refused for a missing key"
    );
}

#[tokio::test]
async fn a_disabled_batch_tool_names_the_switch_that_enables_it() {
    let server = MockServer::start().await;
    let ctx = context_with("batch-hidden", &server.uri(), 0, false);
    let body = call(&ctx, "batch", json!({"queries": [{"q": "x"}]})).await;
    assert_eq!(error_code(&body), Some("ownserp.tool_disabled"));
    assert!(
        body.to_string().contains("enable_batch"),
        "the refusal must name the switch: {body}"
    );
}

#[test]
fn every_error_variant_carries_a_code_a_message_and_a_remedy() {
    let json_error = serde_json::from_str::<Value>("{").expect_err("invalid json");
    let errors = vec![
        ownserp_core::Error::MissingApiKey { cause: None },
        ownserp_core::Error::MissingApiKey {
            cause: Some("no session bus".to_owned()),
        },
        ownserp_core::Error::InvalidArgs("q".to_owned()),
        ownserp_core::Error::Upstream {
            status: 500,
            message: "down".to_owned(),
        },
        ownserp_core::Error::RateLimited {
            message: "slow down".to_owned(),
        },
        ownserp_core::Error::CreditsExhausted {
            message: "empty".to_owned(),
        },
        ownserp_core::Error::budget(ownserp_core::BudgetCause::Spent, "10 credits"),
        ownserp_core::Error::network("calling Serper", std::io::Error::other("reset")),
        ownserp_core::Error::Config("bad value".to_owned()),
        ownserp_core::Error::keychain("reading the key", std::io::Error::other("denied")),
        ownserp_core::Error::Ledger("broken chain".to_owned()),
        ownserp_core::Error::LedgerBusy("held".to_owned()),
        ownserp_core::Error::Io {
            context: "writing the ledger",
            source: std::io::Error::other("full"),
        },
        ownserp_core::Error::Json {
            context: "reading a body",
            source: json_error,
        },
        ownserp_core::Error::Projection("bad shape".to_owned()),
        ownserp_core::Error::UnknownTool {
            name: "nope".to_owned(),
        },
        ownserp_core::Error::ToolDisabled {
            name: "batch".to_owned(),
            switch: "enable_batch",
        },
        ownserp_core::Error::Cancelled,
        ownserp_core::Error::DeadlineExceeded,
        ownserp_core::Error::connect_failed(std::io::Error::other("unreachable")),
        ownserp_core::Error::Refused {
            code: "ownserp.busy",
            message: "busy".to_owned(),
            remedy: "Retry after one second.",
        },
    ];
    for error in errors {
        let body = error.to_json();
        let code = body.get("code").and_then(Value::as_str).unwrap_or_default();
        let message = body
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let remedy = body
            .get("remedy")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            code.starts_with("ownserp."),
            "{code} is not an ownserp code"
        );
        assert!(!message.is_empty(), "{code} carries no message");
        assert!(!remedy.is_empty(), "{code} carries no remedy");
        assert_eq!(
            body.get("isRetryable").and_then(Value::as_bool),
            Some(error.is_retryable()),
            "{code} does not say whether a retry is safe"
        );
    }
}

fn remedy_text(value: &Value) -> &str {
    value
        .pointer("/structuredContent/remedy")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn retryable(value: &Value) -> Option<bool> {
    value
        .pointer("/structuredContent/isRetryable")
        .and_then(Value::as_bool)
}

#[tokio::test]
async fn a_gateway_timeout_on_a_paid_search_books_the_estimate_against_the_budget() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(504).set_body_json(json!({"message": "gateway timeout"})),
    )
    .await;
    let ctx = context_with_profile(
        "gateway-timeout",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(
        error_code(&failed),
        Some("ownserp.upstream_failed"),
        "{failed}"
    );
    assert_eq!(retryable(&failed), Some(false), "{failed}");
    assert!(
        remedy_text(&failed).contains("may already have been billed"),
        "{failed}"
    );
    let ledger = std::fs::read_to_string(ctx.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_estimated\":1") && ledger.contains("\"credits_actual\":null"),
        "a 504 must be booked at the estimate: {ledger}"
    );
    assert_settled(&ctx, 1);

    let refused = call(&ctx, "search", json!({"q": "y"})).await;
    assert_budget_refused(&refused);
    let requests = server.received_requests().await.expect("recording");
    assert_eq!(
        requests.len(),
        1,
        "the spent budget must refuse before a second request"
    );
}

#[tokio::test]
async fn a_service_unavailable_answer_on_a_paid_search_books_nothing() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(503).set_body_json(json!({"message": "unavailable"})),
    )
    .await;
    let ctx = context_with_profile(
        "service-unavailable",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(
        error_code(&failed),
        Some("ownserp.upstream_failed"),
        "{failed}"
    );
    assert_eq!(retryable(&failed), Some(true), "{failed}");
    assert!(
        !remedy_text(&failed).contains("may already have been billed"),
        "{failed}"
    );
    assert_settled(&ctx, 0);
    assert_booked_free_and_counted(&ctx, "a 503").await;

    let again = call(&ctx, "search", json!({"q": "y"})).await;
    assert_eq!(
        error_code(&again),
        Some("ownserp.upstream_failed"),
        "{again}"
    );
    let requests = server.received_requests().await.expect("recording");
    assert_eq!(requests.len(), 2, "a 503 must leave the budget untouched");
}

fn note_with_code<'a>(body: &'a Value, code: &str) -> Option<&'a Value> {
    body.pointer("/structuredContent/notes")
        .and_then(Value::as_array)
        .and_then(|notes| {
            notes
                .iter()
                .find(|note| note.get("code").and_then(Value::as_str) == Some(code))
        })
}

fn note_text<'a>(note: &'a Value, field: &str) -> &'a str {
    note.get(field).and_then(Value::as_str).unwrap_or_default()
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
    let ctx = context("note-adjusted", &server.uri(), 0);
    let value = call(&ctx, "search", json!({"q": "apple", "num": 5})).await;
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
    let ctx = context("note-next-page", &server.uri(), 0);
    let full = call(&ctx, "search", json!({"q": "apple", "resolveLinks": false})).await;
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
    let ctx = context("note-short-page", &short.uri(), 0);
    let partial = call(&ctx, "search", json!({"q": "apple", "resolveLinks": false})).await;
    assert!(note_with_code(&partial, "next_page").is_none(), "{partial}");
}

#[tokio::test]
async fn a_scrape_read_on_from_its_offset_is_served_from_memory_for_free() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"markdown": "0123456789abcdefghij", "credits": 2})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let ctx = context("scrape-offset", &server.uri(), 0);
    let first = call(
        &ctx,
        "scrape",
        json!({"url": "https://example.org/long", "maxChars": 8}),
    )
    .await;
    let body = first.get("structuredContent").expect("structured content");
    assert_eq!(body["markdown"], "01234567", "{body}");
    assert_eq!(body["nextOffset"], 8, "{body}");
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(2)
    );
    let note = note_with_code(&first, "page_text_cut").expect("a page_text_cut note");
    assert!(note_text(note, "message").contains("8"), "{note}");
    assert!(note_text(note, "nextStep").contains("offset 8"), "{note}");

    let second = call(
        &ctx,
        "scrape",
        json!({"url": "https://example.org/long", "maxChars": 8, "offset": 8}),
    )
    .await;
    let body = second.get("structuredContent").expect("structured content");
    assert_eq!(body["markdown"], "89abcdef", "{body}");
    assert_eq!(body["nextOffset"], 16, "{body}");
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(0)
    );
    assert_eq!(
        body.pointer("/cost/cacheHit").and_then(Value::as_bool),
        Some(true)
    );

    let last = call(
        &ctx,
        "scrape",
        json!({"url": "https://example.org/long", "maxChars": 8, "offset": 16}),
    )
    .await;
    let body = last.get("structuredContent").expect("structured content");
    assert_eq!(body["markdown"], "ghij", "{body}");
    assert!(body.get("nextOffset").is_none(), "{body}");
    assert!(note_with_code(&last, "page_text_cut").is_none(), "{last}");

    let usage = call(&ctx, "usage", json!({})).await;
    assert_eq!(usage.pointer("/structuredContent/credits"), Some(&json!(2)));
    assert_eq!(
        usage.pointer("/structuredContent/cacheHits"),
        Some(&json!(2))
    );
}

#[tokio::test]
async fn a_shaped_query_reaches_serper_as_one_operator_string() {
    let server = serve(
        "POST",
        "/news",
        ResponseTemplate::new(200).set_body_json(json!({"news": []})),
    )
    .await;
    let ctx = context("query-shaping", &server.uri(), 0);
    let value = call(
        &ctx,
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

    let refused = call(&ctx, "news", json!({"q": "x", "filetypes": ["exe"]})).await;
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
        let ctx = context(&format!("plain{tool}"), &server.uri(), 0);
        let refused = call(&ctx, tool, json!({"q": "coffee", "sites": ["example.com"]})).await;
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

#[tokio::test]
async fn an_unbilled_service_outage_offers_a_timed_retry_and_a_gateway_failure_does_not() {
    let unavailable = serve(
        "POST",
        "/search",
        ResponseTemplate::new(503).set_body_json(json!({"message": "unavailable"})),
    )
    .await;
    let ctx = context("retry-503", &unavailable.uri(), 0);
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    let calls = failed
        .pointer("/structuredContent/nextCalls")
        .and_then(Value::as_array)
        .expect("nextCalls");
    let retry = calls
        .iter()
        .find(|entry| entry.get("afterSecs").is_some())
        .expect("a 503 carries a timed retry");
    assert_eq!(retry["tool"], "search");
    assert_eq!(retry["arguments"], json!({"q": "x"}));
    assert_eq!(
        failed.pointer("/structuredContent/upstreamStatus"),
        Some(&json!(503))
    );

    let gateway = serve(
        "POST",
        "/search",
        ResponseTemplate::new(502).set_body_json(json!({"message": "bad gateway"})),
    )
    .await;
    let ctx = context("retry-502", &gateway.uri(), 0);
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    let calls = failed
        .pointer("/structuredContent/nextCalls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        calls.iter().all(|entry| entry.get("afterSecs").is_none()),
        "{failed}"
    );
    assert_eq!(calls[0]["tool"], "usage", "{failed}");
    assert_eq!(
        failed.pointer("/structuredContent/upstreamStatus"),
        Some(&json!(502))
    );
}

#[tokio::test]
async fn usage_reports_the_server_version_and_the_failed_calls() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(400).set_body_json(json!({"message": "bad"})),
    )
    .await;
    let ctx = context("usage-errors", &server.uri(), 0);
    let failed = call(&ctx, "search", json!({"q": "x"})).await;
    assert_eq!(error_code(&failed), Some("ownserp.bad_request"));
    let usage = call(&ctx, "usage", json!({})).await;
    assert_eq!(
        usage.pointer("/structuredContent/version"),
        Some(&json!(ownserp_core::VERSION))
    );
    assert_eq!(
        usage.pointer("/structuredContent/errorCount"),
        Some(&json!(1))
    );
}
