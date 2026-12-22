use std::time::Instant;

use hmac::{Hmac, KeyInit, Mac};
use rmcp::model::{CallToolResult, ContentBlock};
use secrecy::ExposeSecret;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::Sha256;

use super::ToolContext;
use crate::caller_policy::{self, CallerCaps};
use crate::cost::{usd_for_call, usd_for_credits};
use crate::error::{BudgetCause, Error, Result, budget_refused, json};
use crate::ledger::{CallRecord, CallStatus, Reservation};
use crate::projection::{self, MAX_RESULT_BYTES};
use crate::response::{CostInfo, Note};
use crate::tools::specs::USAGE_TOOL;
use crate::types::TextMode;

const NOTE_FIT_ROUNDS: usize = 3;
const NOTES_KEY_BYTES: usize = ",\"notes\":".len();

#[derive(Clone, Copy)]
pub(super) struct Attempt<'a> {
    pub(super) tool: &'a str,
    pub(super) endpoint: &'a str,
    pub(super) args_hash: &'a str,
    pub(super) credits: u32,
    pub(super) started: Instant,
}

impl<'a> Attempt<'a> {
    pub(super) fn new(tool: &'a str, endpoint: &'a str, args_hash: &'a str, credits: u32) -> Self {
        Self {
            tool,
            endpoint,
            args_hash,
            credits,
            started: Instant::now(),
        }
    }

    pub(super) fn success(&self, credits_actual: Option<u32>, response_bytes: u64) -> CallRecord {
        CallRecord {
            tool: self.tool.to_owned(),
            endpoint: self.endpoint.to_owned(),
            args_hash: self.args_hash.to_owned(),
            credits_estimated: self.credits,
            credits_actual,
            batch_multiplier: 1,
            duration_ms: elapsed_ms(self.started),
            status: CallStatus::Ok.to_string(),
            response_bytes,
            tokens: 0,
            tokens_saved: 0,
            cache_hit: false,
            caller: caller_policy::scoped_caller(),
        }
    }

    pub(super) fn failure(&self, error: &Error) -> CallRecord {
        CallRecord {
            status: CallStatus::of_error(error).to_string(),
            ..self.success(error.is_unbilled().then_some(0), 0)
        }
    }
}

pub(super) struct Payload {
    value: Value,
    pub(super) bytes: usize,
}

impl Payload {
    pub(super) fn measured(value: Value) -> Result<Self> {
        let bytes = measure(&value)?;
        Ok(Self { value, bytes })
    }

    pub(super) fn fitted(value: Value) -> Result<Self> {
        Self::measured(projection::fit_to_budget(value, MAX_RESULT_BYTES))
    }
}

pub(super) fn shaped<T: Serialize + ?Sized>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(json("shaping a result"))
}

pub(super) fn reported_credits(response: &Value) -> Option<u32> {
    response
        .get("credits")
        .and_then(Value::as_u64)
        .and_then(|credits| u32::try_from(credits).ok())
}

pub(super) fn measure(value: &Value) -> Result<usize> {
    Ok(serde_json::to_vec(value)
        .map_err(json("measuring a result"))?
        .len())
}

pub(super) fn deliver(
    payload: Payload,
    cost: &CostInfo,
    mode: TextMode,
    notes: impl Fn(&Value) -> Vec<Note>,
    summary: impl FnOnce(&Value, &[Note]) -> String,
) -> Result<CallToolResult> {
    let Payload { mut value, bytes } = payload;
    let cost_value = shaped(cost)?;
    let cost_bytes = measure(&cost_value)?;
    envelope_object(&mut value)?.insert("cost".to_owned(), cost_value);
    let mut size = bytes.saturating_add(cost_bytes);
    let mut found = notes(&value);
    for _ in 0..NOTE_FIT_ROUNDS {
        let limit = MAX_RESULT_BYTES.saturating_sub(notes_bytes(&found)?);
        if size <= limit {
            break;
        }
        value = projection::fit_to_budget(value, limit);
        size = measure(&value)?;
        found = notes(&value);
    }
    if !found.is_empty() {
        envelope_object(&mut value)?.insert("notes".to_owned(), shaped(&found)?);
        if measure(&value)? > MAX_RESULT_BYTES {
            value = projection::fit_to_budget(value, MAX_RESULT_BYTES);
        }
    }
    let text = match mode {
        TextMode::Full => {
            serde_json::to_string(&value).map_err(json("writing a result as text"))?
        }
        TextMode::Summary => summary(&value, &found),
    };
    Ok(tool_result(value, text))
}

fn envelope_object(value: &mut Value) -> Result<&mut serde_json::Map<String, Value>> {
    value
        .as_object_mut()
        .ok_or_else(|| Error::Projection("envelope is not a JSON object".into()))
}

fn notes_bytes(notes: &[Note]) -> Result<usize> {
    if notes.is_empty() {
        return Ok(0);
    }
    Ok(measure(&shaped(notes)?)?.saturating_add(NOTES_KEY_BYTES))
}

pub(super) fn no_notes(_: &Value) -> Vec<Note> {
    Vec::new()
}

pub(super) fn answer_clipped(delivered: &Value) -> bool {
    delivered.get("truncated").and_then(Value::as_bool) == Some(true)
}

pub(super) async fn finish_free(
    context: &ToolContext,
    attempt: &Attempt<'_>,
    hold: Option<Reservation>,
    response_bytes: u64,
    payload: Payload,
    summary: impl FnOnce(&Value) -> String,
) -> Result<CallToolResult> {
    append_call_or_log(context, attempt.success(Some(0), response_bytes), hold).await;
    let cost = cost_info(context, 0, None);
    deliver(
        payload,
        &cost,
        TextMode::Summary,
        no_notes,
        |delivered, _| summary(delivered),
    )
}

pub(super) fn tool_result(structured: Value, text: String) -> CallToolResult {
    let mut result = CallToolResult::structured(structured);
    result.content = vec![ContentBlock::text(text)];
    result
}

pub(super) fn placeholder_cost() -> CostInfo {
    CostInfo {
        credits: 0,
        usd: None,
        session_credits: 0,
        session_usd: None,
        cache_hit: None,
        cached_age_secs: None,
    }
}

pub(super) fn cost_info(context: &ToolContext, credits: u32, cache_age: Option<u64>) -> CostInfo {
    let committed = context.ledger.committed_credits();
    CostInfo {
        credits,
        usd: usd_for_call(
            credits,
            context.settings.pack(),
            context.settings.usd_per_1k(),
        ),
        session_credits: committed,
        session_usd: usd_for_credits(
            committed,
            context.settings.pack(),
            context.settings.usd_per_1k(),
        ),
        cache_hit: cache_age.map(|_| true),
        cached_age_secs: cache_age,
    }
}

pub(super) async fn reserve_budget(
    context: &ToolContext,
    credits: u32,
) -> Result<Option<Reservation>> {
    reserve_budget_at(context, credits, credits).await
}

pub(super) async fn reserve_budget_at(
    context: &ToolContext,
    credits: u32,
    usual: u32,
) -> Result<Option<Reservation>> {
    if let Some(ceiling) = context.settings.per_call_credit_ceiling()
        && credits > ceiling
    {
        return Err(ceiling_refusal(credits, usual, ceiling));
    }
    let budget = context.settings.session_budget_credits();
    let caps = caller_policy::scoped_caps();
    let is_enforced = budget.is_some() || caps.as_ref().is_some_and(CallerCaps::limits_spend);
    let ledger = context.ledger.clone();
    let reserved = tokio::task::spawn_blocking(move || {
        ledger.reserve_for(crate::Credits::from(credits), budget, caps.as_ref())
    })
    .await
    .map_err(|error| Error::Ledger(error.to_string()))?;
    let error = match reserved {
        Ok(reservation) => return Ok(Some(reservation)),
        Err(error) => error,
    };
    if is_enforced || is_limit_refusal(&error) || budget_elsewhere(context).await {
        caller_policy::scoped_note_refusal(&error);
        return Err(error);
    }
    tracing::warn!(%error, "no claim was published for a paid call; with no budget or caller cap to check the call still runs");
    Ok(None)
}

async fn budget_elsewhere(context: &ToolContext) -> bool {
    let ledger = context.ledger.clone();
    tokio::task::spawn_blocking(move || ledger.budget_view(None))
        .await
        .is_ok_and(|view| view.is_ok_and(|view| view.budget.is_some()))
}

fn is_limit_refusal(error: &Error) -> bool {
    matches!(
        error,
        Error::BudgetRefused { .. } | Error::CallerRateLimited { .. }
    )
}

pub(super) async fn check_caller_day(
    context: &ToolContext,
    tool: &str,
    arguments: Option<&Map<String, Value>>,
) -> Result<()> {
    let Some(caps) = caller_policy::scoped_caps().filter(CallerCaps::counts_day) else {
        return Ok(());
    };
    if tool == USAGE_TOOL {
        return Ok(());
    }
    let hold = caller_policy::scoped_hold(tool, arguments);
    let ledger = context.ledger.clone();
    let caller = caps.name.clone();
    let usage = tokio::task::spawn_blocking(move || ledger.caller_use(&caller))
        .await
        .map_err(|error| Error::Ledger(error.to_string()))??;
    match caps.refusal(&usage, hold) {
        Some(refusal) => {
            caller_policy::scoped_note_refusal(&refusal);
            Err(refusal)
        }
        None => Ok(()),
    }
}

pub(super) async fn hold_caller_call(context: &ToolContext) -> Result<Option<Reservation>> {
    let Some(caps) = caller_policy::scoped_caps().filter(CallerCaps::counts_day) else {
        return Ok(None);
    };
    let ledger = context.ledger.clone();
    let held = tokio::task::spawn_blocking(move || ledger.hold_call(&caps))
        .await
        .map_err(|error| Error::Ledger(error.to_string()))?;
    match held {
        Ok(reservation) => Ok(Some(reservation)),
        Err(error) => {
            caller_policy::scoped_note_refusal(&error);
            Err(error)
        }
    }
}

fn ceiling_refusal(credits: u32, usual: u32, ceiling: u32) -> Error {
    let mut detail = format!("{credits} credits is above the per-call ceiling of {ceiling}");
    if usual < credits {
        detail.push_str(&format!(
            "; the call is checked at its worst price of {credits} credits, and it usually costs {usual}"
        ));
    }
    budget_refused(BudgetCause::Ceiling, &detail)
}

async fn append_call_record(
    context: &ToolContext,
    call_record: CallRecord,
    reservation: Option<Reservation>,
) -> Result<()> {
    tracing::debug!(
        tool = %call_record.tool,
        credits = call_record.credits_estimated,
        cache_hit = call_record.cache_hit,
        status = %call_record.status,
        "tool call"
    );
    let pending = context.ledger.pending_row(call_record, reservation);
    tokio::task::spawn_blocking(move || pending.write())
        .await
        .map_err(|error| Error::Ledger(error.to_string()))??;
    Ok(())
}

pub(super) async fn append_call_or_log(
    context: &ToolContext,
    call_record: CallRecord,
    reservation: Option<Reservation>,
) {
    if let Err(error) = append_call_record(context, call_record, reservation).await {
        tracing::error!(%error, "a completed call could not be written to the ledger");
    }
}

pub(super) async fn recorded<T>(
    context: &ToolContext,
    attempt: &Attempt<'_>,
    outcome: Result<T>,
) -> Result<T> {
    recorded_holding(context, attempt, &mut None, outcome).await
}

pub(super) async fn recorded_holding<T>(
    context: &ToolContext,
    attempt: &Attempt<'_>,
    hold: &mut Option<Reservation>,
    outcome: Result<T>,
) -> Result<T> {
    match outcome {
        Ok(value) => Ok(value),
        Err(error) => {
            write_failure(context, attempt, &error, hold.take()).await;
            Err(error)
        }
    }
}

pub(super) async fn kept_or_recorded<T>(
    context: &ToolContext,
    paid: CallRecord,
    reservation: &mut Option<Reservation>,
    outcome: Result<T>,
) -> Result<T> {
    match outcome {
        Ok(value) => Ok(value),
        Err(error) => {
            let call_record = CallRecord {
                status: CallStatus::of_error(&error).to_string(),
                ..paid
            };
            append_call_or_log(context, call_record, reservation.take()).await;
            Err(error)
        }
    }
}

pub(super) async fn append_failure(context: &ToolContext, attempt: &Attempt<'_>, error: &Error) {
    write_failure(context, attempt, error, None).await;
}

async fn write_failure(
    context: &ToolContext,
    attempt: &Attempt<'_>,
    error: &Error,
    reservation: Option<Reservation>,
) {
    let pending = context
        .ledger
        .pending_row(attempt.failure(error), reservation);
    match tokio::task::spawn_blocking(move || pending.write()).await {
        Ok(Ok(_)) => {}
        Ok(Err(ledger_error)) => {
            tracing::warn!(error = %ledger_error, "failed to record a failed call");
        }
        Err(join_error) => {
            tracing::warn!(error = %join_error, "ledger task failed");
        }
    }
}

pub(super) fn args_hash(context: &ToolContext, body: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(body).map_err(json("hashing the call arguments"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(context.hash_key.expose_secret())
        .map_err(|error| Error::Config(format!("the arguments key is unusable: {error}")))?;
    mac.update(&bytes);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    fn tool_context(label: &str, profile: &str) -> (ToolContext, ScratchDir) {
        let scratch = ScratchDir::new(label);
        std::fs::write(scratch.profile(), profile).expect("profile");
        let settings = settings_in(&scratch, &[], |overrides| overrides);
        (ToolContext::new(settings).expect("context"), scratch)
    }

    #[tokio::test]
    async fn a_paid_call_holds_a_claim_even_without_a_session_budget() {
        let (context, _scratch) = tool_context("record-claim-no-budget", "");
        let reservation = reserve_budget(&context, 3).await.expect("reservation");
        assert!(reservation.is_some(), "a crash mid-call must leave a claim");
        assert_eq!(context.ledger.pending(), 3);
        drop(reservation);
        assert_eq!(context.ledger.pending(), 0);
    }

    fn block_reservation_writes(context: &ToolContext) {
        let ledger = context.ledger.path();
        let stem = ledger
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("ledger stem");
        let temp = ledger.with_file_name(format!("{stem}.reservations.jsonl.tmp"));
        std::fs::create_dir(temp).expect("a folder where the claim copy goes");
    }

    #[tokio::test]
    async fn a_ledger_fault_refuses_an_unbudgeted_call_while_another_process_has_a_budget() {
        let scratch = ScratchDir::new("record-fault-budget-elsewhere");
        std::fs::write(scratch.profile(), "session_budget_credits = 10\n").expect("profile");
        let budgeted = ToolContext::new(settings_in(&scratch, &[], |overrides| overrides))
            .expect("budgeted process");
        std::fs::write(scratch.profile(), "").expect("profile");
        let unbudgeted = ToolContext::new(settings_in(&scratch, &[], |overrides| overrides))
            .expect("unbudgeted process on the same ledger");
        let _held = reserve_budget(&budgeted, 2).await.expect("2 of 10");
        block_reservation_writes(&unbudgeted);
        let refused = reserve_budget(&unbudgeted, 1)
            .await
            .expect_err("the budget of 10 elsewhere cannot be checked");
        assert_eq!(refused.code(), "ownserp.ledger_fault");
        assert_eq!(unbudgeted.ledger.pending(), 0);

        let (alone, _alone_scratch) = tool_context("record-fault-no-budget", "");
        block_reservation_writes(&alone);
        let unclaimed = reserve_budget(&alone, 1)
            .await
            .expect("no budget anywhere, so the call runs");
        assert!(unclaimed.is_none());
    }

    #[tokio::test]
    async fn a_shaping_failure_after_a_paid_call_still_records_the_call() {
        let (context, _scratch) = tool_context("record-shaping", "session_budget_credits = 10\n");
        let mut reservation = reserve_budget(&context, 3).await.expect("reservation");
        assert_eq!(context.ledger.pending(), 3);
        let attempt = Attempt::new("search", "/search", "0", 3);
        let shaping: Result<Payload> = Err(Error::Projection("shape".to_owned()));
        let outcome = kept_or_recorded(
            &context,
            attempt.success(Some(2), 0),
            &mut reservation,
            shaping,
        )
        .await;
        assert!(outcome.is_err());
        assert!(reservation.is_none(), "the hold went with the row");
        let totals = context.ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (1, 2));
        assert_eq!(context.ledger.pending(), 0);
    }

    fn clipped_note(delivered: &Value) -> Vec<Note> {
        if answer_clipped(delivered) {
            vec![Note::new(
                crate::response::note::ANSWER_CLIPPED,
                "clipped to fit the response budget",
                "ask for less",
            )]
        } else {
            Vec::new()
        }
    }

    #[test]
    fn a_clipped_answer_carries_a_note_with_a_code_a_message_and_a_next_step() {
        let (context, _scratch) = tool_context("record-notes", "");
        let items: Vec<Value> = (0..400)
            .map(|index| {
                serde_json::json!({"title": index.to_string(), "snippet": "s".repeat(1_000)})
            })
            .collect();
        let payload = Payload::measured(serde_json::json!({"results": items, "truncated": false}))
            .expect("payload");
        let cost = cost_info(&context, 1, None);
        let result = deliver(
            payload,
            &cost,
            TextMode::Summary,
            clipped_note,
            |_, notes| crate::response::note_clauses(notes),
        )
        .expect("delivered");
        let whole = serde_json::to_value(&result).expect("json");
        let body = whole.get("structuredContent").expect("structured");
        assert!(serde_json::to_vec(body).expect("bytes").len() <= MAX_RESULT_BYTES);
        let note = body
            .pointer("/notes/0")
            .expect("a clipped answer carries a note");
        assert_eq!(
            note.get("code").and_then(Value::as_str),
            Some("answer_clipped")
        );
        assert!(note.get("message").and_then(Value::as_str).is_some());
        assert!(note.get("nextStep").and_then(Value::as_str).is_some());
        let text = whole
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .expect("text");
        assert_eq!(text, "; clipped to fit the response budget: ask for less");
        let small = Payload::measured(serde_json::json!({"results": []})).expect("payload");
        let quiet = deliver(small, &cost, TextMode::Summary, clipped_note, |_, _| {
            String::new()
        })
        .expect("delivered");
        assert!(
            quiet
                .structured_content
                .expect("structured")
                .get("notes")
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_scoped_caller_marks_its_rows_and_its_day_holds_across_processes() {
        let scratch = ScratchDir::new("record-caller-day");
        crate::caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"creditsPerDay": 3}}}"#,
        );
        let store = scratch.join("tokens.json");
        let pairs = [
            (
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0918273645akblcmdneofpgqhr",
            ),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = settings_in(&scratch, &pairs, |overrides| overrides);
        let policy = std::sync::Arc::new(
            crate::caller_policy::CallerPolicy::load(&settings).expect("policy"),
        );
        let first = ToolContext::new(settings.clone()).expect("context");
        let second = ToolContext::new(settings).expect("another process on the same ledger");
        caller_policy::acting_for(&policy, Some("alpha"), async {
            let held = reserve_budget(&first, 2).await.expect("2 of 3");
            let attempt = Attempt::new("search", "/search", "0", 2);
            append_call_or_log(&first, attempt.success(Some(2), 0), held).await;
            let refused = reserve_budget(&second, 2)
                .await
                .expect_err("2 spent and 2 more pass creditsPerDay 3");
            assert_eq!(refused.code(), "ownserp.caller_rate_limited");
            let early = check_caller_day(&second, "maps", None)
                .await
                .expect_err("maps reserves 3, more than the 1 credit left");
            assert!(early.to_string().contains("creditsPerDay 3"), "{early}");
            check_caller_day(&second, "search", None)
                .await
                .expect("one credit is left for a search");
        })
        .await;
        let ledger = std::fs::read_to_string(first.ledger.path()).expect("ledger");
        assert!(ledger.contains(r#""caller":"alpha""#), "{ledger}");
        check_caller_day(&second, "maps", None)
            .await
            .expect("stdio has no caller, so no day cap applies");
        let stdio = reserve_budget(&second, 2).await.expect("stdio reserves");
        assert!(stdio.is_some());
    }

    #[tokio::test]
    async fn a_caller_with_no_calls_left_can_still_read_its_usage() {
        let scratch = ScratchDir::new("record-usage-day");
        crate::caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"callsPerDay": 1}}}"#,
        );
        let store = scratch.join("tokens.json");
        let pairs = [
            (
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0918273645akblcmdneofpgqhr",
            ),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = settings_in(&scratch, &pairs, |overrides| overrides);
        let policy = std::sync::Arc::new(
            crate::caller_policy::CallerPolicy::load(&settings).expect("policy"),
        );
        let context = ToolContext::new(settings).expect("context");
        caller_policy::acting_for(&policy, Some("alpha"), async {
            let attempt = Attempt::new("search", "/search", "0", 1);
            append_call_or_log(&context, attempt.success(Some(1), 0), None).await;
            check_caller_day(&context, "status", None)
                .await
                .expect_err("the one call of the day is used");
            check_caller_day(&context, "usage", None)
                .await
                .expect("usage says when the next call is free");
        })
        .await;
    }

    #[tokio::test]
    async fn a_free_call_of_a_day_capped_caller_holds_its_call_until_its_row_is_written() {
        let scratch = ScratchDir::new("record-free-hold");
        crate::caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"callsPerDay": 1}}}"#,
        );
        let store = scratch.join("tokens.json");
        let pairs = [
            (
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0918273645akblcmdneofpgqhr",
            ),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = settings_in(&scratch, &pairs, |overrides| overrides);
        let policy = std::sync::Arc::new(
            crate::caller_policy::CallerPolicy::load(&settings).expect("policy"),
        );
        let first = ToolContext::new(settings.clone()).expect("context");
        let second = ToolContext::new(settings).expect("another process on the same ledger");
        caller_policy::acting_for(&policy, Some("alpha"), async {
            let hold = hold_caller_call(&first)
                .await
                .expect("the one call of the day")
                .expect("a day-capped caller takes a hold");
            let refused = hold_caller_call(&second)
                .await
                .expect_err("the held call fills callsPerDay 1");
            assert_eq!(refused.code(), "ownserp.caller_rate_limited");
            assert!(refused.retry_after_secs().is_some());
            let attempt = Attempt::new("status", "/health", "0", 0);
            let payload = Payload::measured(serde_json::json!({})).expect("payload");
            finish_free(&first, &attempt, Some(hold), 0, payload, |_| String::new())
                .await
                .expect("delivered");
            let usage = second.ledger.caller_use("alpha").expect("usage");
            assert_eq!((usage.day_calls(), usage.held.calls), (1, 0));
        })
        .await;
        let stdio = hold_caller_call(&second)
            .await
            .expect("stdio has no caller");
        assert!(stdio.is_none(), "stdio takes no hold");
    }

    #[tokio::test]
    async fn a_ceiling_refusal_names_the_usual_price_of_a_reserved_call() {
        let (context, _scratch) = tool_context("record-ceiling", "per_call_credit_ceiling = 5\n");
        let error = reserve_budget_at(&context, 10, 2)
            .await
            .expect_err("10 is above 5");
        let message = error.to_string();
        assert!(message.contains("per-call ceiling: "), "{message}");
        assert!(message.contains("usually costs 2"), "{message}");
        assert!(error.remedy().contains("a scrape reserves 10 credits"));
        let plain = reserve_budget(&context, 6).await.expect_err("6 is above 5");
        assert!(!plain.to_string().contains("usually costs"), "{plain}");
    }
}
