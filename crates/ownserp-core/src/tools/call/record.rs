use std::time::Instant;

use hmac::{Hmac, KeyInit, Mac};
use rmcp::model::{CallToolResult, ContentBlock};
use secrecy::ExposeSecret;
use serde::Serialize;
use serde_json::Value;
use sha2::Sha256;

use super::ToolContext;
use crate::cost::{usd_for_call, usd_for_credits};
use crate::error::{BudgetCause, Error, Result, budget_refused, json};
use crate::ledger::{CallRecord, CallStatus, Reservation};
use crate::projection::{self, MAX_RESULT_BYTES};
use crate::response::{CostInfo, Note};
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
    ctx: &ToolContext,
    attempt: &Attempt<'_>,
    response_bytes: u64,
    payload: Payload,
    summary: impl FnOnce(&Value) -> String,
) -> Result<CallToolResult> {
    append_call_or_log(ctx, attempt.success(Some(0), response_bytes), None).await;
    let cost = cost_info(ctx, 0, None);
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

pub(super) fn cost_info(ctx: &ToolContext, credits: u32, cache_age: Option<u64>) -> CostInfo {
    let committed = ctx.ledger.committed_credits();
    CostInfo {
        credits,
        usd: usd_for_call(credits, ctx.settings.pack(), ctx.settings.usd_per_1k()),
        session_credits: committed,
        session_usd: usd_for_credits(committed, ctx.settings.pack(), ctx.settings.usd_per_1k()),
        cache_hit: cache_age.map(|_| true),
        cached_age_secs: cache_age,
    }
}

pub(super) fn usd_text(usd: Option<f64>) -> String {
    usd.map_or_else(|| "usd unknown".to_owned(), |value| format!("${value:.6}"))
}

pub(super) async fn reserve_budget(ctx: &ToolContext, credits: u32) -> Result<Option<Reservation>> {
    reserve_budget_at(ctx, credits, credits).await
}

pub(super) async fn reserve_budget_at(
    ctx: &ToolContext,
    credits: u32,
    usual: u32,
) -> Result<Option<Reservation>> {
    if let Some(ceiling) = ctx.settings.per_call_credit_ceiling()
        && credits > ceiling
    {
        return Err(ceiling_refusal(credits, usual, ceiling));
    }
    let budget = ctx.settings.session_budget_credits();
    let ledger = ctx.ledger.clone();
    let reserved = tokio::task::spawn_blocking(move || {
        ledger.reserve(
            crate::Credits::from(credits),
            budget.unwrap_or(crate::Credits::new(u64::MAX)),
        )
    })
    .await
    .map_err(|error| Error::Ledger(error.to_string()))?;
    match (reserved, budget) {
        (Ok(reservation), _) => Ok(Some(reservation)),
        (Err(error), Some(_)) => Err(error),
        (Err(error), None) => {
            tracing::warn!(%error, "no claim was published for a paid call; with no session budget the call still runs");
            Ok(None)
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
    budget_refused(BudgetCause::Ceiling, &detail, None)
}

async fn append_call_record(
    ctx: &ToolContext,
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
    let pending = ctx.ledger.pending_row(call_record, reservation);
    tokio::task::spawn_blocking(move || pending.write())
        .await
        .map_err(|error| Error::Ledger(error.to_string()))??;
    Ok(())
}

pub(super) async fn append_call_or_log(
    ctx: &ToolContext,
    call_record: CallRecord,
    reservation: Option<Reservation>,
) {
    if let Err(error) = append_call_record(ctx, call_record, reservation).await {
        tracing::error!(%error, "a completed call could not be written to the ledger");
    }
}

pub(super) async fn recorded<T>(
    ctx: &ToolContext,
    attempt: &Attempt<'_>,
    outcome: Result<T>,
) -> Result<T> {
    match outcome {
        Ok(value) => Ok(value),
        Err(error) => {
            append_failure(ctx, attempt, &error).await;
            Err(error)
        }
    }
}

pub(super) async fn kept_or_recorded<T>(
    ctx: &ToolContext,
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
            append_call_or_log(ctx, call_record, reservation.take()).await;
            Err(error)
        }
    }
}

pub(super) async fn append_failure(ctx: &ToolContext, attempt: &Attempt<'_>, error: &Error) {
    let pending = ctx.ledger.pending_row(attempt.failure(error), None);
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

pub(super) fn args_hash(ctx: &ToolContext, body: &Value) -> Result<String> {
    let bytes = serde_json::to_vec(body).map_err(json("hashing the call arguments"))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(ctx.hash_key.expose_secret())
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

    fn context(label: &str, profile: &str) -> (ToolContext, ScratchDir) {
        let scratch = ScratchDir::new(label);
        std::fs::write(scratch.profile(), profile).expect("profile");
        let settings = settings_in(&scratch, &[], |overrides| overrides);
        (ToolContext::new(settings).expect("context"), scratch)
    }

    #[tokio::test]
    async fn a_paid_call_holds_a_claim_even_without_a_session_budget() {
        let (ctx, _scratch) = context("record-claim-no-budget", "");
        let reservation = reserve_budget(&ctx, 3).await.expect("reservation");
        assert!(reservation.is_some(), "a crash mid-call must leave a claim");
        assert_eq!(ctx.ledger.pending(), 3);
        drop(reservation);
        assert_eq!(ctx.ledger.pending(), 0);
    }

    #[tokio::test]
    async fn a_shaping_failure_after_a_paid_call_still_records_the_call() {
        let (ctx, _scratch) = context("record-shaping", "session_budget_credits = 10\n");
        let mut reservation = reserve_budget(&ctx, 3).await.expect("reservation");
        assert_eq!(ctx.ledger.pending(), 3);
        let attempt = Attempt::new("search", "/search", "0", 3);
        let shaping: Result<Payload> = Err(Error::Projection("shape".to_owned()));
        let outcome =
            kept_or_recorded(&ctx, attempt.success(Some(2), 0), &mut reservation, shaping).await;
        assert!(outcome.is_err());
        assert!(reservation.is_none(), "the hold went with the row");
        let totals = ctx.ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (1, 2));
        assert_eq!(ctx.ledger.pending(), 0);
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
        let (ctx, _scratch) = context("record-notes", "");
        let items: Vec<Value> = (0..400)
            .map(|index| {
                serde_json::json!({"title": index.to_string(), "snippet": "s".repeat(1_000)})
            })
            .collect();
        let payload = Payload::measured(serde_json::json!({"results": items, "truncated": false}))
            .expect("payload");
        let cost = cost_info(&ctx, 1, None);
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
    async fn a_ceiling_refusal_names_the_usual_price_of_a_reserved_call() {
        let (ctx, _scratch) = context("record-ceiling", "per_call_credit_ceiling = 5\n");
        let error = reserve_budget_at(&ctx, 10, 2)
            .await
            .expect_err("10 is above 5");
        let message = error.to_string();
        assert!(message.contains("per-call ceiling: "), "{message}");
        assert!(message.contains("usually costs 2"), "{message}");
        assert!(error.remedy().contains("a scrape reserves 10 credits"));
        let plain = reserve_budget(&ctx, 6).await.expect_err("6 is above 5");
        assert!(!plain.to_string().contains("usually costs"), "{plain}");
    }
}
