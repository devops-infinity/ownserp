//! Tests the tool contract against upstream failures, account probes, usage, batch, and scrape.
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

use ownserp_core::{AccountProbe, HealthProbe, ToolContext, call_tool};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tool_calls::{
    arguments, assert_settled, call, context_with, error_code, error_message, fixture,
    keyless_context, mount, note_text, note_with_code, remedy_text, result_json, retryable, serve,
    tool_context,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn a_disabled_batch_tool_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(0)
        .mount(&server)
        .await;
    let context = tool_context("batchoff", &server.uri(), 0);
    let value = call(
        &context,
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
    let context = context_with("batchtool", &server.uri(), 0, true);
    let args = json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]});
    let value = call(&context, "batch", args).await;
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
async fn a_query_written_twice_in_a_batch_is_sent_and_paid_once() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_json(json!([
            {"searchParameters": {"q": "a"}, "organic": [{"title": "one", "link": "l", "position": 1}], "credits": 1},
            {"searchParameters": {"q": "b"}, "organic": [{"title": "two", "link": "l", "position": 1}], "credits": 1},
            {"searchParameters": {"q": "a"}, "organic": [{"title": "three", "link": "l", "position": 1}], "credits": 1}
        ])),
    )
    .await;
    let context = context_with("batch-repeat", &server.uri(), 0, true);
    let queries = json!([{"q": "a"}, {"q": "b"}, {"q": "a"}, {"q": "a", "gl": "gb"}]);
    let value = call(
        &context,
        "batch",
        json!({"kind": "search", "queries": queries}),
    )
    .await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    let requests = server.received_requests().await.expect("recording");
    let sent: Vec<Value> = requests
        .iter()
        .map(|request| request.body_json().expect("body"))
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].as_array().map(Vec::len), Some(3), "{sent:?}");
    let body = value.get("structuredContent").expect("structured content");
    let titles: Vec<Option<&str>> = body["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["results"][0]["title"].as_str())
        .collect();
    assert_eq!(
        titles,
        [Some("one"), Some("two"), Some("one"), Some("three")]
    );
    assert_eq!(body["cost"]["credits"], 3, "{body}");
    assert_settled(&context, 3);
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
    let context = context_with("batch-short", &server.uri(), 0, true);
    let args = json!({"kind": "search", "queries": [{"q": "a"}, {"q": " b "}]});
    let value = call(&context, "batch", args).await;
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
    assert_settled(&context, 2);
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
    let context = tool_context("scrape-videos", &server.uri(), 0);
    let value = call(
        &context,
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
    let context = tool_context("usagetool", &server.uri(), 0);
    call(&context, "search", json!({"q": "apple inc"})).await;
    let value = call(&context, "usage", json!({})).await;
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
    let context = context_with("batch-limit", &server.uri(), 0, true);
    let queries: Vec<Value> = (0..101)
        .map(|index| json!({"q": format!("q{index}")}))
        .collect();
    let value = call(
        &context,
        "batch",
        json!({"kind": "search", "queries": queries}),
    )
    .await;
    assert_eq!(error_code(&value), Some("ownserp.bad_request"), "{value}");
    let message = error_message(&value);
    assert!(message.contains("queries holds 101 items"), "{message}");
    let requests = server.received_requests().await.expect("recording");
    assert!(requests.is_empty(), "no query may reach the upstream");
}

async fn live_usage(context: &ToolContext) -> Value {
    let value = call(context, "usage", json!({"live": true})).await;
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
    let body = live_usage(&tool_context("live-balance", &server.uri(), 0)).await;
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
        (
            tool_context("live-refused", &refused.uri(), 0),
            "answered 401",
        ),
        (
            tool_context("live-empty", &empty.uri(), 0),
            "carried no credit balance",
        ),
        (
            keyless_context("live-keyless", Some(&empty.uri())),
            "no API key",
        ),
    ];
    for (context, reason) in cases {
        let body = live_usage(&context).await;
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
    let context = tool_context("live-unreachable", &format!("http://127.0.0.1:{port}"), 0);
    let body = live_usage(&context).await;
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
async fn a_non_json_success_body_is_an_upstream_error() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_string("<html>not json</html>"),
    )
    .await;
    let context = tool_context("nonjson", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(true)));
    assert_eq!(error_code(&value), Some("ownserp.upstream_failed"));
    let message = error_message(&value);
    assert_eq!(
        message, "upstream returned 200: a body of 21 bytes that is not JSON",
        "it is told once, and nothing of the body is repeated"
    );
    let body = &value["structuredContent"];
    assert_eq!(body["mayBeBilled"], true, "{body}");
    assert_eq!(body["isRetryable"], false, "{body}");
    let ledger = std::fs::read_to_string(context.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_estimated\":1") && ledger.contains("\"credits_actual\":null"),
        "it is booked at its price, because it may have been billed: {ledger}"
    );
    let requests = server.received_requests().await.expect("recording");
    assert_eq!(requests.len(), 1, "a paid call is not sent again by itself");
}

#[tokio::test]
async fn an_oversized_announced_body_is_refused_before_reading() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(200).set_body_string(" ".repeat(4 * 1024 * 1024 + 10)),
    )
    .await;
    let context = tool_context("oversize", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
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
    let context = tool_context("scrapebudget", &server.uri(), 0);
    let value = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/long"}),
    )
    .await;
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
    let context = tool_context("noretry", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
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
    let context = tool_context("retry429", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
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
    let context = tool_context("cancel", &server.uri(), 0);
    let args = arguments(json!({"q": "apple inc"}));
    let token = CancellationToken::new();
    let signal = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        signal.cancel();
    });
    let result = call_tool(&context, "search", Some(&args), &token).await;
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
    let context = tool_context("noisyerror", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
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
    let context = tool_context("probes", &server.uri(), 0);
    let cancellation = CancellationToken::new();
    assert_eq!(
        context.client().health(&cancellation).await,
        HealthProbe::Answered(json!({"status": "ok"}))
    );
    assert_eq!(
        context.client().account_probe(&cancellation).await,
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
    let context = tool_context("probesfail", &server.uri(), 0);
    let cancellation = CancellationToken::new();
    assert_eq!(
        context.client().health(&cancellation).await,
        HealthProbe::Rejected { status: 503 }
    );
    assert_eq!(
        context.client().account_probe(&cancellation).await,
        AccountProbe::Answered {
            status: 401,
            credits: None
        }
    );
    let status = call(&context, "status", json!({})).await;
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
    let ledger = std::fs::read_to_string(context.ledger().path()).expect("ledger");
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
    let context = tool_context("status", &server.uri(), 0);
    let value = call(&context, "status", json!({})).await;
    assert_eq!(value.get("isError"), Some(&Value::Bool(false)), "{value}");
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(body.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(0)
    );
}

#[tokio::test]
async fn a_paid_call_without_a_key_is_refused_locally_with_the_local_remedy() {
    let context = keyless_context("paid", None);
    let body = call(&context, "search", json!({"q": "x"})).await;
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
    let context = keyless_context("free", None);
    let answered = call_tool(&context, "usage", None, &CancellationToken::new()).await;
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
    let context = context_with("batch-hidden", &server.uri(), 0, false);
    let body = call(&context, "batch", json!({"queries": [{"q": "x"}]})).await;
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
    let context = tool_context("scrape-offset", &server.uri(), 0);
    let first = call(
        &context,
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
        &context,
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
        &context,
        "scrape",
        json!({"url": "https://example.org/long", "maxChars": 8, "offset": 16}),
    )
    .await;
    let body = last.get("structuredContent").expect("structured content");
    assert_eq!(body["markdown"], "ghij", "{body}");
    assert!(body.get("nextOffset").is_none(), "{body}");
    assert!(note_with_code(&last, "page_text_cut").is_none(), "{last}");

    let usage = call(&context, "usage", json!({})).await;
    assert_eq!(usage.pointer("/structuredContent/credits"), Some(&json!(2)));
    assert_eq!(
        usage.pointer("/structuredContent/cacheHits"),
        Some(&json!(2))
    );
}

#[tokio::test]
async fn an_unbilled_service_outage_offers_a_timed_retry_and_a_gateway_failure_does_not() {
    let unavailable = serve(
        "POST",
        "/search",
        ResponseTemplate::new(503).set_body_json(json!({"message": "unavailable"})),
    )
    .await;
    let context = tool_context("retry-503", &unavailable.uri(), 0);
    let failed = call(&context, "search", json!({"q": "x"})).await;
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
    let context = tool_context("retry-502", &gateway.uri(), 0);
    let failed = call(&context, "search", json!({"q": "x"})).await;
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
    let context = tool_context("usage-errors", &server.uri(), 0);
    let failed = call(&context, "search", json!({"q": "x"})).await;
    assert_eq!(error_code(&failed), Some("ownserp.bad_request"));
    let usage = call(&context, "usage", json!({})).await;
    assert_eq!(
        usage.pointer("/structuredContent/version"),
        Some(&json!(ownserp_core::VERSION))
    );
    assert_eq!(
        usage.pointer("/structuredContent/errorCount"),
        Some(&json!(1))
    );
}

fn echoing(request: &wiremock::Request) -> ResponseTemplate {
    let answer = |query: &Value| {
        json!({
            "searchParameters": {"q": query["q"], "gl": query["gl"]},
            "organic": [{"title": query["q"], "link": "https://a.example/", "position": 1}],
            "suggestions": [{"value": query["q"]}],
            "credits": 1
        })
    };
    let body: Value = request.body_json().expect("a JSON body");
    let answered = match body.as_array() {
        Some(queries) => Value::Array(queries.iter().map(answer).collect()),
        None => answer(&body),
    };
    ResponseTemplate::new(200).set_body_json(answered)
}

async fn echoing_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(echoing)
        .mount(&server)
        .await;
    server
}

async fn sent_bodies(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.expect("recording");
    requests
        .iter()
        .map(|request| request.body_json().expect("body"))
        .collect()
}

fn cached_entries(value: &Value) -> Vec<bool> {
    value["structuredContent"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            let is_cached = entry["cacheHit"] == true;
            assert_eq!(entry["cachedAgeSecs"].is_u64(), is_cached, "{entry}");
            is_cached
        })
        .collect()
}

#[tokio::test]
async fn a_batch_reads_and_fills_the_cache_of_the_single_search() {
    let server = echoing_server().await;
    let context = context_with("batch-cache", &server.uri(), 600, true);
    let batch = async |queries: Value| {
        let arguments = json!({"kind": "search", "queries": queries});
        let value = call(&context, "batch", arguments).await;
        assert_eq!(value["isError"], false, "{value}");
        value
    };
    call(&context, "search", json!({"q": "a"})).await;
    let live = json!({"q": "live", "tbs": "all"});

    let mixed = batch(json!([{"q": "a"}, {"q": "b"}, live, {"q": "a"}])).await;
    assert_eq!(
        cached_entries(&mixed),
        [true, false, false, true],
        "{mixed}"
    );
    let body = &mixed["structuredContent"];
    assert_eq!(body["cost"]["credits"], 2, "{body}");
    assert!(body["cost"].get("cacheHit").is_none(), "{body}");
    let titles: Vec<&Value> = (0..4)
        .map(|place| &body["entries"][place]["results"][0]["title"])
        .collect();
    assert_eq!(titles, ["a", "b", "live", "a"], "{body}");
    let sent = sent_bodies(&server).await;
    let asked: Vec<&Value> = sent[1].as_array().expect("a batch").iter().collect();
    assert_eq!(asked.len(), 2, "{sent:?}");
    assert_eq!(
        (&asked[0]["q"], &asked[1]["q"]),
        (&json!("b"), &json!("live"))
    );
    assert_settled(&context, 3);

    let whole = batch(json!([{"q": "b"}, {"q": "a"}])).await;
    assert_eq!(cached_entries(&whole), [true, true], "{whole}");
    assert_eq!(whole["structuredContent"]["cost"]["credits"], 0, "{whole}");
    assert_eq!(
        whole["structuredContent"]["cost"]["cacheHit"], true,
        "{whole}"
    );
    let text = whole["content"][0]["text"].as_str().expect("text");
    assert!(
        text.starts_with("2 queries, 2 from the cache; cost: 0 credits"),
        "{text}"
    );
    let single = call(&context, "search", json!({"q": "b"})).await;
    assert_eq!(
        single["structuredContent"]["cost"]["cacheHit"], true,
        "{single}"
    );
    assert_eq!(sent_bodies(&server).await.len(), 2, "nothing more was sent");
    assert_settled(&context, 3);

    let again = batch(json!([live])).await;
    assert_eq!(cached_entries(&again), [false], "{again}");
    let news = json!({"kind": "news", "queries": [{"q": "a"}]});
    let news = call(&context, "batch", news).await;
    assert_eq!(
        cached_entries(&news),
        [false],
        "another kind has its own answers"
    );
    assert_settled(&context, 5);
}

#[tokio::test]
async fn a_batch_keeps_no_answer_it_cannot_place_and_no_empty_one() {
    let answer = |query: &str, results: Value| json!({"searchParameters": {"q": query}, "organic": results, "credits": 1});
    let found = json!([{"title": "t", "link": "https://a.example/", "position": 1}]);
    for (label, answers) in [
        (
            "batch-swapped",
            json!([answer("b", found.clone()), answer("a", found.clone())]),
        ),
        (
            "batch-empty",
            json!([answer("a", json!([])), {"message": "failed", "statusCode": 500}]),
        ),
        ("batch-short", json!([answer("b", found.clone())])),
    ] {
        let template = ResponseTemplate::new(200).set_body_json(answers);
        let server = serve("POST", "/search", template).await;
        let context = context_with(label, &server.uri(), 600, true);
        for sends in 1..=2 {
            let arguments = json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}]});
            let value = call(&context, "batch", arguments).await;
            assert!(cached_entries(&value).iter().all(|hit| !hit), "{value}");
            assert_eq!(sent_bodies(&server).await.len(), sends, "{label}");
        }
    }
}

#[tokio::test]
async fn autocomplete_answers_from_the_cache_until_tbs_asks_for_a_live_answer() {
    let server = echoing_server().await;
    let context = context_with("autocomplete-live", &server.uri(), 600, true);
    for (arguments, is_cached) in [
        (json!({"q": "how to"}), false),
        (json!({"q": "how to"}), true),
        (json!({"q": "how to", "tbs": "all"}), false),
        (json!({"q": "how to", "tbs": "qdr:d"}), false),
        (json!({"q": "how to"}), true),
    ] {
        let value = call(&context, "autocomplete", arguments.clone()).await;
        let body = &value["structuredContent"];
        assert_eq!(body["results"][0]["value"], "how to", "{value}");
        assert_eq!(body["cost"]["cacheHit"] == true, is_cached, "{arguments}");
    }
    let sent = sent_bodies(&server).await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(
        sent.iter().all(|body| body.get("tbs").is_none()),
        "suggestions carry no time window: {sent:?}"
    );
    assert_settled(&context, 3);
}
