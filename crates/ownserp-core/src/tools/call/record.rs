use std::time::Instant;

use hmac::{Hmac, KeyInit, Mac};
use rmcp::model::{CallToolResult, ContentBlock};
use serde::Serialize;
use serde_json::Value;
use sha2::Sha256;

use super::ToolContext;
use crate::caller_policy;
use crate::cost::{usd_for_call, usd_for_credits};
use crate::error::{Error, Result, json};
use crate::ledger::{CallRecord, CallStatus, Reservation};
use crate::projection::{self, MAX_RESULT_BYTES};
use crate::response::{CostInfo, Note, note_clauses};
use crate::types::TextMode;
use crate::work_states;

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

pub(super) fn answer_clipped(delivered: &Value) -> bool {
    delivered.get("truncated").and_then(Value::as_bool) == Some(true)
}

pub(super) async fn finish_free(
    context: &ToolContext,
    attempt: &Attempt<'_>,
    response_bytes: u64,
    payload: Payload,
    notes: Vec<Note>,
    summary: impl FnOnce(&Value) -> String,
) -> Result<CallToolResult> {
    append_call_or_log(context, attempt.success(Some(0), response_bytes), None).await;
    let cost = cost_info(context, 0, None);
    deliver(
        payload,
        &cost,
        TextMode::Summary,
        |_| notes.clone(),
        |delivered, notes| summary(delivered) + &note_clauses(notes),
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
        is_estimate: None,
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
        is_estimate: None,
    }
}

/// Holds the credits of a call in flight; a claim that cannot be written never stops the call.
pub(super) async fn reserve_credits(context: &ToolContext, credits: u32) -> Option<Reservation> {
    let ledger = context.ledger.clone();
    let caller = caller_policy::scoped_caller();
    let note_request = work_states::note_paid_request();
    let reserved = tokio::task::spawn_blocking(move || {
        if let Some(note_request) = note_request {
            note_request(credits);
        }
        ledger.reserve_for(crate::Credits::from(credits), caller.as_deref())
    })
    .await
    .unwrap_or_else(|error| Err(Error::Ledger(error.to_string())));
    match reserved {
        Ok(reservation) => Some(reservation),
        Err(error) => {
            tracing::warn!(%error, "no claim was published for a paid call; the call still runs");
            None
        }
    }
}

fn note_known_cost(call_record: &CallRecord) {
    if let Some(billed) = call_record
        .credits_actual
        .filter(|_| !call_record.cache_hit)
    {
        work_states::note_billed(call_record.credits_estimated, billed);
    }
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
    note_known_cost(&call_record);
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
    if let Err(error) = &outcome {
        append_failure(context, attempt, error).await;
    }
    outcome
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
    let call_record = attempt.failure(error);
    note_known_cost(&call_record);
    let pending = context.ledger.pending_row(call_record, None);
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
    let mut mac = context
        .hash_key
        .with_key(|key| Hmac::<Sha256>::new_from_slice(key))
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
    async fn a_paid_call_holds_a_claim_with_or_without_a_number_it_passes() {
        for profile in [
            "",
            "session_budget_credits = 1\nper_call_credit_ceiling = 1\n",
        ] {
            let (context, _scratch) = tool_context("record-claim", profile);
            let reservation = reserve_credits(&context, 3).await;
            assert!(reservation.is_some(), "a crash mid-call must leave a claim");
            assert_eq!(context.ledger.pending(), 3);
            drop(reservation);
            assert_eq!(context.ledger.pending(), 0);
        }
    }

    #[tokio::test]
    async fn a_claim_that_cannot_be_written_never_stops_a_call() {
        let (context, _scratch) =
            tool_context("record-claim-fault", "session_budget_credits = 10\n");
        let ledger = context.ledger.path();
        let temp = ledger.with_file_name("calls.reservations.jsonl.tmp");
        std::fs::create_dir(temp).expect("a folder where the claim copy goes");
        for _ in 0..2 {
            assert!(reserve_credits(&context, 1).await.is_none());
            assert_eq!(context.ledger.pending(), 0);
        }
    }

    #[tokio::test]
    async fn a_shaping_failure_after_a_paid_call_still_records_the_call() {
        let (context, _scratch) = tool_context("record-shaping", "");
        let mut reservation = reserve_credits(&context, 3).await;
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
    async fn a_scoped_caller_marks_its_holds_and_its_rows() {
        let (context, _scratch) = tool_context("record-caller", "");
        let policy = std::sync::Arc::new(crate::caller_policy::CallerPolicy::default());
        caller_policy::acting_for(&policy, Some("alpha"), async {
            let held = reserve_credits(&context, 2).await;
            let attempt = Attempt::new("search", "/search", "0", 2);
            append_call_or_log(&context, attempt.success(Some(2), 0), held).await;
        })
        .await;
        assert_eq!(
            crate::ledger::testing::day_of(&context.ledger, "alpha"),
            (1, 2)
        );
    }
}
