use std::time::{Duration, Instant};

use rmcp::model::CallToolResult;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::OwnserpHandler;
use super::test_support::{McpClient, test_settings};
use crate::audit::CallIdentity;
use crate::ledger::testing::{busy_ledger, queue_waiting_row};
use crate::ledger::{Ledger, ledger_file_path};
use crate::scratch_dir::ScratchDir;
use crate::tools::ToolContext;
use crate::work_states::{self, CALL_CUT_OFF, LEDGER_ROW_CUT, Report};

const KEY: (&str, &str) = ("SERPER_API_KEY", "test-key");

fn arguments(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn codes(call_result: &CallToolResult) -> Vec<String> {
    let body = call_result.structured_content.as_ref().expect("a body");
    body["problems"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|problem| problem["code"].as_str().map(str::to_owned))
        .collect()
}

fn handler_at(label: &str, upstream: &str) -> (OwnserpHandler, ScratchDir) {
    let scratch = ScratchDir::new(label);
    let settings = test_settings(&scratch, &[KEY], true);
    let context = ToolContext::with_base_url(settings, upstream).expect("context");
    let handler = OwnserpHandler::from_context(context, None).expect("handler");
    (handler, scratch)
}

async fn upstream(status: u16, body: Value, delay: Duration) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(
            wiremock::ResponseTemplate::new(status)
                .set_body_json(body)
                .set_delay(delay),
        )
        .mount(&server)
        .await;
    server
}

fn found() -> Value {
    json!({"organic": [{"title": "t", "link": "https://example.com/"}], "credits": 1})
}

async fn ask(handler: &OwnserpHandler, tool: &str, given: Value) -> CallToolResult {
    handler
        .invoke_with(
            &CallIdentity::default(),
            tool,
            Some(&arguments(given)),
            &CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn an_open_problem_opens_the_instructions_goes_out_at_once_and_stands_in_a_failed_answer() {
    let server = upstream(200, found(), Duration::ZERO).await;
    let mut client = McpClient::open_with("told-session", &server.uri(), false, json!({})).await;
    let ledger_dir = client.handler.context().settings.ledger_dir().to_path_buf();
    work_states::note_event(
        &ledger_dir,
        &Report::new(&LEDGER_ROW_CUT, ""),
        "the last row was removed",
    );
    client.handler.send_news().await;
    let message = client.next_message().await;
    assert_eq!(message["method"], "notifications/message", "{message}");
    assert_eq!(message["params"]["data"]["code"], "ledger.row_cut");
    assert_eq!(message["params"]["level"], "critical");
    let failed = client
        .request(
            1,
            "tools/call",
            json!({"name": "search", "arguments": {"q": "x", "nope": 1}}),
        )
        .await;
    let result = &failed["result"];
    assert_eq!(result["isError"], true, "{failed}");
    assert_eq!(
        result["structuredContent"]["problems"][0]["code"],
        "ledger.row_cut"
    );
    let text = result["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("ledger.row_cut"), "{text}");
    let unknown = client
        .request(2, "tools/call", json!({"name": "nope", "arguments": {}}))
        .await;
    assert!(unknown["error"]["data"]["problems"].is_null(), "{unknown}");
    let instructions = client.handler.get_info_text();
    assert!(
        instructions.starts_with("OwnSERP has open problems"),
        "{instructions}"
    );
    assert!(instructions.contains("data_lost: ledger.row_cut"));
}

#[tokio::test]
async fn paid_calls_run_with_a_ledger_that_cannot_be_opened_and_every_answer_says_so() {
    let server = upstream(200, found(), Duration::ZERO).await;
    let scratch = ScratchDir::new("told-no-ledger");
    let settings = test_settings(&scratch, &[KEY], false);
    let path = ledger_file_path(settings.ledger_dir());
    let mut context = ToolContext::with_base_url(settings, &server.uri()).expect("context");
    std::fs::remove_file(&path).expect("remove");
    std::fs::create_dir(&path).expect("a folder in its place");
    context.ledger = Ledger::open_or_wait(path.clone());
    let handler = OwnserpHandler::from_context(context, None).expect("handler");
    for words in ["first", "second"] {
        let answer = ask(&handler, "search", json!({"q": words})).await;
        assert_ne!(answer.is_error, Some(true), "{answer:?}");
        assert!(
            codes(&answer).contains(&"ledger.unwritten".to_owned()),
            "{words}: {answer:?}"
        );
    }
    assert_eq!(handler.context().ledger.queued(), 2);
    std::fs::remove_dir(&path).expect("free again");
    let started = Instant::now();
    while !handler.context().ledger.recover_if_unhealthy() || handler.context().ledger.queued() > 0
    {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "it stays closed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let healed = ask(&handler, "search", json!({"q": "third"})).await;
    let body = healed.structured_content.as_ref().expect("body");
    assert_eq!(body["problems"][0]["level"], "recovered", "{body}");
    let totals = handler.context().ledger.totals().expect("totals");
    assert_eq!(totals.credits, 3, "no row was lost");
}

#[tokio::test]
async fn a_ledger_that_another_process_holds_is_told_until_it_is_free_and_no_call_waits_for_it() {
    let server = upstream(200, found(), Duration::ZERO).await;
    let scratch = ScratchDir::new("told-held-ledger");
    let settings = test_settings(&scratch, &[KEY], false);
    let path = ledger_file_path(settings.ledger_dir());
    let mut context = ToolContext::with_base_url(settings, &server.uri()).expect("context");
    let (ledger, holder) = busy_ledger(&path);
    queue_waiting_row(&ledger, 11);
    context.ledger = ledger;
    let handler = OwnserpHandler::from_context(context, None).expect("handler");
    let answer = ask(&handler, "search", json!({"q": "tides"})).await;
    assert_ne!(answer.is_error, Some(true), "{answer:?}");
    assert_eq!(codes(&answer), ["ledger.busy"], "{answer:?}");
    holder.unlock().expect("the other process lets go");
    let ledger = handler.context().ledger.clone();
    ledger.flush().expect("the rows are written");
    let healed = ask(&handler, "search", json!({"q": "moon"})).await;
    let body = healed.structured_content.as_ref().expect("body");
    assert_eq!(body["problems"][0]["code"], "ledger.busy", "{body}");
    assert_eq!(body["problems"][0]["level"], "recovered", "{body}");
    assert_eq!(ledger.totals().expect("totals").calls, 3, "no row was lost");
}

#[tokio::test]
async fn usage_says_in_its_text_what_is_over_and_was_not_told_yet() {
    let (handler, _scratch) = handler_at("told-usage", "http://127.0.0.1:9");
    let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
    for index in 0..12 {
        work_states::note_event(
            &ledger_dir,
            &Report::new(&CALL_CUT_OFF, "").at_place(&format!("call {index}")),
            &format!("call {index} was cut off"),
        );
    }
    let first = ask(&handler, "usage", json!({})).await;
    let text = |answer: &CallToolResult| {
        let block = answer.content.first().and_then(|block| block.as_text());
        block.expect("a text").text.clone()
    };
    for index in 0..12 {
        let told = format!("OwnSERP problem: call {index} was cut off");
        assert!(text(&first).contains(&told), "{told}: {}", text(&first));
    }
    assert_eq!(codes(&first).len(), 10, "the body stays short");
    assert!(text(&first).contains("ownserp doctor --json holds 2 older ones"));
    let second = ask(&handler, "usage", json!({})).await;
    assert!(!text(&second).contains("OwnSERP problem"), "told once");
    work_states::note_event(
        &ledger_dir,
        &Report::new(&LEDGER_ROW_CUT, ""),
        "the last row was removed",
    );
    let third = ask(&handler, "usage", json!({})).await;
    assert_eq!(text(&third).matches("ledger.row_cut").count(), 1);
    assert_eq!(codes(&third).len(), 11);
}

#[tokio::test]
async fn serper_that_fails_is_kept_until_it_answers_again() {
    let server = upstream(502, json!({"message": "Bad gateway"}), Duration::ZERO).await;
    let (handler, _scratch) = handler_at("told-serper", &server.uri());
    let first = ask(&handler, "search", json!({"q": "one"})).await;
    assert_eq!(codes(&first), ["serper.failing"], "{first:?}");
    let second = ask(&handler, "search", json!({"q": "two"})).await;
    assert!(codes(&second).is_empty(), "told once: {second:?}");
    let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
    assert_eq!(work_states::recorded_problems(&ledger_dir)[0].count, 2);
    server.reset().await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(found()))
        .mount(&server)
        .await;
    let healed = ask(&handler, "search", json!({"q": "three"})).await;
    let body = healed.structured_content.expect("body");
    assert_eq!(body["problems"][0]["level"], "recovered", "{body}");
}

#[tokio::test]
async fn a_run_that_fails_after_a_paid_part_names_the_credits_of_that_part() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::path("/search"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(found()))
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::any())
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"news": []}))
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;
    let (handler, _scratch) = handler_at("told-run-credits", &server.uri());
    let handler = handler.with_deadline_cap(Duration::from_millis(700));
    let late = ask(
        &handler,
        "research",
        json!({"question": "how do tides work", "angles": ["search", "news"], "maxPages": 0}),
    )
    .await;
    let body = late.structured_content.expect("body");
    assert_eq!(body["code"], "ownserp.deadline_exceeded", "{body}");
    assert_eq!(body["creditsAtRisk"], 2, "{body}");
}

#[tokio::test]
async fn an_arguments_key_that_cannot_be_used_does_not_stop_the_start() {
    let scratch = ScratchDir::new("told-args-key");
    let settings = test_settings(&scratch, &[KEY], false);
    let ledger_dir = settings.ledger_dir().to_path_buf();
    std::fs::create_dir_all(ledger_dir.join("args.key.lock")).expect("a folder in its way");
    std::fs::write(ledger_dir.join("args.key"), "short").expect("a damaged key");
    let context = ToolContext::for_server(settings).expect("the server starts");
    let kept = work_states::recorded_problems(&ledger_dir);
    assert!(
        kept.iter()
            .any(|problem| problem.code == "args_key.unusable"),
        "{kept:?}"
    );
    drop(context);
}

#[tokio::test]
async fn a_failed_answer_names_the_credits_it_can_have_cost() {
    let broken = upstream(502, json!({"message": "Bad gateway"}), Duration::ZERO).await;
    let (handler, _scratch) = handler_at("told-credits", &broken.uri());
    let failed = ask(&handler, "scrape", json!({"url": "https://example.com/"})).await;
    let body = failed.structured_content.expect("body");
    assert_eq!(body["mayBeBilled"], true, "{body}");
    assert_eq!(body["creditsAtRisk"], 10, "{body}");
    let refusing = upstream(429, json!({"message": "slow down"}), Duration::ZERO).await;
    let (handler, _scratch) = handler_at("told-unbilled", &refusing.uri());
    let refused = ask(&handler, "search", json!({"q": "x"})).await;
    let body = refused.structured_content.expect("body");
    assert_eq!(body["mayBeBilled"], false, "{body}");
    assert!(body["creditsAtRisk"].is_null(), "{body}");
}

#[tokio::test]
async fn a_keyed_call_that_finished_after_its_client_left_is_told_and_replays_for_nothing() {
    let server = upstream(200, found(), Duration::from_millis(300)).await;
    let (handler, _scratch) = handler_at("told-late", &server.uri());
    let given = arguments(json!({"q": "tides", "runOnceKey": "late-call-0001"}));
    let client = CancellationToken::new();
    let leaving = handler.invoke_detached(
        CallIdentity::default(),
        "search".to_owned(),
        Some(given.clone()),
        &client,
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), leaving)
            .await
            .is_err(),
        "the client leaves first"
    );
    let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
    let started = Instant::now();
    while work_states::recorded_problems(&ledger_dir)
        .iter()
        .all(|problem| problem.code != "call.finished_late")
    {
        assert!(started.elapsed() < Duration::from_secs(10), "nothing told");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let again = handler
        .invoke_detached(
            CallIdentity::default(),
            "search".to_owned(),
            Some(given),
            &CancellationToken::new(),
        )
        .await;
    assert_eq!(codes(&again), ["call.finished_late"], "{again:?}");
    let body = again.structured_content.expect("body");
    assert_eq!(body["cost"]["credits"], 0, "{body}");
    let sent = server.received_requests().await.expect("recording");
    assert_eq!(sent.len(), 1, "paid once");
}

#[tokio::test]
async fn an_answer_that_cannot_be_stored_for_its_key_says_so() {
    let server = upstream(200, found(), Duration::from_millis(200)).await;
    let (handler, scratch) = handler_at("told-unstored", &server.uri());
    let folder = scratch.join("run-once");
    let blocking = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::write(&folder, "a file where the answers go").expect("block");
    };
    let call = ask(
        &handler,
        "search",
        json!({"q": "tides", "runOnceKey": "unstored-0001"}),
    );
    let (answer, ()) = tokio::join!(call, blocking);
    let body = answer.structured_content.as_ref().expect("body");
    let has_note = body["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|note| note["code"] == "answer_not_stored");
    assert!(has_note, "{body}");
    assert!(
        codes(&answer).contains(&"run_once.unwritten".to_owned()),
        "{body}"
    );
}

#[tokio::test]
async fn a_late_answer_that_could_not_be_stored_is_never_promised_for_a_repeat() {
    let server = upstream(200, found(), Duration::from_millis(400)).await;
    let (handler, scratch) = handler_at("told-late-unstored", &server.uri());
    let client = CancellationToken::new();
    let leaving = handler.invoke_detached(
        CallIdentity::default(),
        "search".to_owned(),
        Some(arguments(
            json!({"q": "tides", "runOnceKey": "late-unstored-1"}),
        )),
        &client,
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), leaving)
            .await
            .is_err(),
        "the client leaves first"
    );
    let folder = scratch.join("run-once");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, "a file where the answers go").expect("block");
    let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
    let started = Instant::now();
    let told = loop {
        let kept = work_states::recorded_problems(&ledger_dir);
        let found = kept
            .into_iter()
            .find(|problem| problem.message.contains("after its client left"));
        if let Some(problem) = found {
            break problem;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "nothing told");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(told.code, "call.cut_off", "{told:?}");
    assert!(told.message.contains("could not be stored"), "{told:?}");
}
