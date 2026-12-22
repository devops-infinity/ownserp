//! Tests how the tool contract books credits against the session budget and the ledger.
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

use ownserp_core::ToolContext;
use serde_json::{Value, json};
use tool_calls::{
    assert_settled, call, context_with_profile, error_code, error_message, remedy_text, retryable,
    serve, tool_context,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn assert_booked_free_and_counted(context: &ToolContext, failure: &str) {
    let ledger = std::fs::read_to_string(context.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_actual\":0"),
        "{failure} must be booked at zero: {ledger}"
    );

    let body = call(context, "usage", json!({})).await;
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
    let context = tool_context("scrape", &server.uri(), 0);
    let value = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/page"}),
    )
    .await;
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
async fn scraping_above_the_ceiling_is_refused_before_spending() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"markdown": "x"})))
        .expect(0)
        .mount(&server)
        .await;
    let context = context_with_profile("ceiling", &server.uri(), "per_call_credit_ceiling = 5\n");
    let value = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/hard"}),
    )
    .await;
    assert_eq!(error_code(&value), Some("ownserp.budget_refused"));
    assert_eq!(
        value
            .pointer("/structuredContent/nextCalls/0/tool")
            .and_then(Value::as_str),
        Some("usage")
    );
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
    let context =
        context_with_profile("budget-once", &server.uri(), "session_budget_credits = 1\n");
    let value = call(&context, "reviews", json!({"cid": "123"})).await;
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
    let context = context_with_profile(
        "budget-spent",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    let first = call(&context, "reviews", json!({"cid": "123"})).await;
    assert_eq!(error_code(&first), None, "{first}");
    assert_settled(&context, 1);

    let second = call(&context, "reviews", json!({"cid": "456"})).await;
    assert_budget_refused(&second);
    assert_settled(&context, 1);
}

#[tokio::test]
async fn a_batch_above_the_session_budget_is_refused_before_any_request() {
    let server = expect_no_post().await;
    let context = context_with_profile(
        "budget-batch",
        &server.uri(),
        "enable_batch = true\nsession_budget_credits = 1\n",
    );
    let value = call(
        &context,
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
    assert_settled(&context, 0);
}

#[tokio::test]
async fn usage_shows_the_budget_other_processes_hold_and_reserve_agrees() {
    let server = expect_no_post().await;
    let context = context_with_profile(
        "budget-elsewhere",
        &server.uri(),
        "session_budget_credits = 10\n",
    );
    let other = ownserp_core::Ledger::open(context.ledger().path()).expect("another process");
    let held = other
        .reserve(
            ownserp_core::Credits::new(6),
            ownserp_core::Credits::new(10),
        )
        .expect("held elsewhere");
    let usage = call(&context, "usage", json!({})).await;
    assert_eq!(
        usage
            .pointer("/structuredContent/budgetRemaining")
            .and_then(Value::as_u64),
        Some(4),
        "{usage}"
    );
    let value = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/page"}),
    )
    .await;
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
async fn a_lower_budget_in_another_process_caps_this_one_while_its_claim_lives() {
    let server = expect_no_post().await;
    let context = context_with_profile(
        "budget-lowest",
        &server.uri(),
        "session_budget_credits = 100\n",
    );
    let other = ownserp_core::Ledger::open(context.ledger().path()).expect("another process");
    let held = other
        .reserve(
            ownserp_core::Credits::new(2),
            ownserp_core::Credits::new(10),
        )
        .expect("held under a budget of 10");
    let usage = call(&context, "usage", json!({})).await;
    let report = usage.get("structuredContent").expect("body");
    assert_eq!(report["budgetCredits"], 10, "{usage}");
    assert_eq!(report["budgetRemaining"], 8, "{usage}");
    let value = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/page"}),
    )
    .await;
    assert_eq!(
        error_code(&value),
        Some("ownserp.budget_refused"),
        "{value}"
    );
    let message = error_message(&value);
    for part in [
        "the lowest budget among the processes that share this ledger applies",
        "session_budget_credits 10, and",
        "session_budget_credits 100, so",
    ] {
        assert!(message.contains(part), "{part}: {value}");
    }
    drop(held);
    drop(other);
}

#[tokio::test]
async fn a_scrape_holds_its_maximum_price_against_the_session_budget() {
    let server = expect_no_post().await;
    let context = context_with_profile(
        "budget-scrape",
        &server.uri(),
        "session_budget_credits = 5\n",
    );
    let value = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/page"}),
    )
    .await;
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
    assert_settled(&context, 0);
}

#[tokio::test]
async fn a_server_error_charges_nothing() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(500).set_body_json(json!({"message": "boom"})),
    )
    .await;
    let context = tool_context("server-error-charge", &server.uri(), 0);
    let failed = call(&context, "search", json!({"q": "x"})).await;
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

    assert_booked_free_and_counted(&context, "a 5xx").await;
}

#[tokio::test]
async fn a_scrape_without_a_reported_price_books_the_maximum_estimate() {
    let server = serve(
        "POST",
        "/",
        ResponseTemplate::new(200).set_body_json(json!({"markdown": "# Title\n\nBody."})),
    )
    .await;
    let context = tool_context("scrape-estimate", &server.uri(), 0);
    let result = call(
        &context,
        "scrape",
        json!({"url": "https://example.org/page"}),
    )
    .await;
    assert_eq!(error_code(&result), None);
    let ledger = std::fs::read_to_string(context.ledger().path()).expect("ledger");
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
    let context = tool_context("exhausted", &server.uri(), 0);
    let body = call(&context, "search", json!({"q": "x"})).await;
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
    let context = tool_context("rejected-charge", &server.uri(), 0);
    let failed = call(&context, "search", json!({"q": "x"})).await;
    assert_eq!(error_code(&failed), Some("ownserp.auth_failed"));

    assert_booked_free_and_counted(&context, "a rejected call").await;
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
    let context = tool_context("locked-ledger", &server.uri(), 0);
    let lock = hold_ledger(&context);

    let value = call(&context, "search", json!({"q": "x"})).await;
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
    assert_eq!(context.ledger().queued(), 1, "the row waits in the queue");
    assert_eq!(context.ledger().queued_credits().get(), 1);
    lock.release();
    assert_written_after_release(&context, 1).await;
    assert_eq!(context.ledger().totals().expect("totals").credits, 1);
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

fn hold_ledger(context: &ToolContext) -> HeldLock {
    let path = context.ledger().path().to_owned();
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

async fn assert_written_after_release(context: &ToolContext, rows: u64) {
    let path = context.ledger().path().to_owned();
    let step = std::time::Duration::from_millis(250);
    for _ in 0..40 {
        if context.ledger().queued() == 0 && ownserp_core::verify(&path).ok() == Some(rows) {
            break;
        }
        tokio::time::sleep(step).await;
    }
    assert_eq!(ownserp_core::verify(&path).expect("chain verifies"), rows);
    assert_eq!(
        context.ledger().queued(),
        0,
        "the queue drains once the lock is free"
    );
    assert_eq!(context.ledger().lost(), 0, "no row may be lost");
}

#[tokio::test]
async fn a_held_ledger_lock_reports_the_last_known_usage_snapshot() {
    let server = MockServer::start().await;
    let context = tool_context("usage-locked", &server.uri(), 0);
    let lock = hold_ledger(&context);
    let value = call(&context, "usage", json!({})).await;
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
    assert_written_after_release(&context, 0).await;
    let fresh = call(&context, "usage", json!({})).await;
    assert_eq!(
        fresh
            .pointer("/structuredContent/ledger/creditsStale")
            .and_then(Value::as_bool),
        Some(false),
        "{fresh}"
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
    let context = tool_context("reported", &server.uri(), 0);
    let value = call(&context, "search", json!({"q": "apple inc"})).await;
    let body = value.get("structuredContent").expect("structured content");
    assert_eq!(
        body.pointer("/cost/credits").and_then(Value::as_u64),
        Some(3),
        "the cost object carries the reported figure"
    );
    let ledger = std::fs::read_to_string(context.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_actual\":3"),
        "ledger was: {ledger}"
    );
}

#[tokio::test]
async fn a_gateway_timeout_on_a_paid_search_books_the_estimate_against_the_budget() {
    let server = serve(
        "POST",
        "/search",
        ResponseTemplate::new(504).set_body_json(json!({"message": "gateway timeout"})),
    )
    .await;
    let context = context_with_profile(
        "gateway-timeout",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    let failed = call(&context, "search", json!({"q": "x"})).await;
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
    let ledger = std::fs::read_to_string(context.ledger().path()).expect("ledger");
    assert!(
        ledger.contains("\"credits_estimated\":1") && ledger.contains("\"credits_actual\":null"),
        "a 504 must be booked at the estimate: {ledger}"
    );
    assert_settled(&context, 1);

    let refused = call(&context, "search", json!({"q": "y"})).await;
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
    let context = context_with_profile(
        "service-unavailable",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    let failed = call(&context, "search", json!({"q": "x"})).await;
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
    assert_settled(&context, 0);
    assert_booked_free_and_counted(&context, "a 503").await;

    let again = call(&context, "search", json!({"q": "y"})).await;
    assert_eq!(
        error_code(&again),
        Some("ownserp.upstream_failed"),
        "{again}"
    );
    let requests = server.received_requests().await.expect("recording");
    assert_eq!(requests.len(), 2, "a 503 must leave the budget untouched");
}
