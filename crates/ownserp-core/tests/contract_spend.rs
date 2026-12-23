//! Tests how the tool contract books credits in the ledger and names a passed reference number.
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
    assert_settled, call, context_with_profile, error_code, remedy_text, retryable, serve,
    tool_context,
};
use wiremock::{MockServer, ResponseTemplate};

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

fn passed_notes(value: &Value) -> Vec<&str> {
    value
        .pointer("/structuredContent/notes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|note| note["code"] == "number_passed")
        .filter_map(|note| note["message"].as_str())
        .collect()
}

fn a_review() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "reviews": [
            {"rating": 4.5, "date": "2026-01-02", "snippet": "fine", "author": "A", "title": "T", "position": 1}
        ]
    }))
}

#[tokio::test]
async fn a_scrape_above_the_ceiling_runs_and_carries_one_note() {
    let page = ResponseTemplate::new(200).set_body_json(json!({"markdown": "x", "credits": 10}));
    let server = serve("POST", "/", page).await;
    let context = context_with_profile("ceiling", &server.uri(), "per_call_credit_ceiling = 5\n");
    let arguments = json!({"url": "https://example.org/hard"});
    let value = call(&context, "scrape", arguments).await;
    assert_eq!(error_code(&value), None, "{value}");
    assert_eq!(
        passed_notes(&value),
        [
            "1 reference number is passed: per_call_credit_ceiling is 5, with 10 used (credits of this call)"
        ]
    );
    let text = value["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("per_call_credit_ceiling is 5"), "{text}");
    assert_settled(&context, 10);
}

#[tokio::test]
async fn a_spent_session_budget_refuses_nothing_and_the_note_starts_once_it_is_passed() {
    let server = serve("POST", "/reviews", a_review()).await;
    let context = context_with_profile(
        "budget-spent",
        &server.uri(),
        "session_budget_credits = 1\n",
    );
    for (cid, spent) in [("123", 1), ("456", 2), ("789", 3)] {
        let value = call(&context, "reviews", json!({"cid": cid})).await;
        assert_eq!(error_code(&value), None, "{value}");
        let notes = passed_notes(&value);
        assert_eq!(notes.len(), usize::from(spent > 1), "{value}");
        if let Some(note) = notes.first() {
            let expected = format!("session_budget_credits is 1, with {spent} used");
            assert!(note.contains(&expected), "{note}");
        }
        assert_settled(&context, spent);
    }
    let usage = call(&context, "usage", json!({})).await;
    let report = &usage["structuredContent"];
    assert_eq!(report["budgetCredits"], 1, "{usage}");
    assert_eq!(report["budgetRemaining"], 0, "{usage}");
    assert_eq!(report["referenceNumbers"][0]["used"], 3, "{usage}");
}

#[tokio::test]
async fn nothing_is_said_about_numbers_that_are_not_set() {
    let server = serve("POST", "/reviews", a_review()).await;
    let context = tool_context("no-numbers", &server.uri(), 0);
    let value = call(&context, "reviews", json!({"cid": "123"})).await;
    assert!(passed_notes(&value).is_empty(), "{value}");
    let usage = call(&context, "usage", json!({})).await;
    for member in ["budgetCredits", "budgetRemaining", "referenceNumbers"] {
        assert!(usage["structuredContent"].get(member).is_none(), "{usage}");
    }
    let text = usage["content"][0]["text"].as_str().expect("text");
    assert!(!text.contains("budget"), "{text}");
}

#[tokio::test]
async fn a_batch_past_every_number_runs_and_its_full_text_carries_the_note() {
    let answer =
        |query: &str| json!({"searchParameters": {"q": query}, "organic": [], "credits": 1});
    let answers = ResponseTemplate::new(200).set_body_json(json!([answer("a"), answer("b")]));
    let server = serve("POST", "/search", answers).await;
    let context = context_with_profile(
        "budget-batch",
        &server.uri(),
        "session_budget_credits = 0\nper_call_credit_ceiling = 1\n",
    );
    let value = call(
        &context,
        "batch",
        json!({"kind": "search", "queries": [{"q": "a"}, {"q": "b"}], "resultText": "full"}),
    )
    .await;
    let notes = passed_notes(&value);
    assert_eq!(notes.len(), 1, "{value}");
    assert!(notes[0].starts_with("2 reference numbers are passed"));
    let text = value["content"][0]["text"].as_str().expect("text");
    let full: Value = serde_json::from_str(text).expect("the full text is JSON");
    assert_eq!(full, value["structuredContent"]);
    assert_settled(&context, 2);
}

#[tokio::test]
async fn usage_shows_what_other_processes_hold_and_a_call_beside_them_runs() {
    let server = serve("POST", "/reviews", a_review()).await;
    let context = context_with_profile(
        "budget-elsewhere",
        &server.uri(),
        "session_budget_credits = 10\n",
    );
    let other = ownserp_core::Ledger::open(context.ledger().path()).expect("another process");
    let held = other
        .reserve(ownserp_core::Credits::new(12))
        .expect("held elsewhere");
    let usage = call(&context, "usage", json!({})).await;
    assert_eq!(usage["structuredContent"]["budgetRemaining"], 0, "{usage}");
    let text = usage["content"][0]["text"].as_str().expect("text");
    assert!(
        text.contains("12 credits held by other processes"),
        "{text}"
    );
    let value = call(&context, "reviews", json!({"cid": "123"})).await;
    assert_eq!(error_code(&value), None, "{value}");
    drop(held);
    drop(other);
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
    for (status, message) in [(400, "Not enough credits"), (402, "Payment Required")] {
        let server = serve(
            "POST",
            "/search",
            ResponseTemplate::new(status).set_body_json(json!({ "message": message })),
        )
        .await;
        let context = tool_context(&format!("exhausted-{status}"), &server.uri(), 0);
        let body = call(&context, "search", json!({"q": "x"})).await;
        assert_eq!(
            error_code(&body),
            Some("ownserp.credits_exhausted"),
            "an exhausted balance must not read as another failure: {body}"
        );
        assert_eq!(body["structuredContent"]["mayBeBilled"], false, "{body}");
        assert!(
            body.to_string().contains("serper.dev/dashboard"),
            "the remedy must name the top-up step: {body}"
        );
    }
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
async fn a_gateway_timeout_on_a_paid_search_books_the_estimate() {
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

    let requests = server.received_requests().await.expect("recording");
    assert_eq!(requests.len(), 1, "a 504 is not sent again");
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
    assert_eq!(requests.len(), 2, "both calls reached the upstream");
}
