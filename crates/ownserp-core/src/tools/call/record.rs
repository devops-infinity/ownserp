use std::time::Instant;

use hmac::{Hmac, KeyInit, Mac};
use rmcp::model::{CallToolResult, ContentBlock};
use secrecy::ExposeSecret;
use serde::Serialize;
use serde_json::Value;
use sha2::Sha256;

use super::ToolContext;
use crate::cost::{usd_for_call, usd_for_credits};
use crate::error::{Error, Result, json};
use crate::ledger::{CallRecord, CallStatus, Reservation};
use crate::projection::{self, MAX_RESULT_BYTES};
use crate::response::CostInfo;
use crate::types::TextMode;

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
    summary: impl FnOnce(&Value) -> String,
) -> Result<CallToolResult> {
    let Payload { mut value, bytes } = payload;
    let cost_value = shaped(cost)?;
    let cost_bytes = measure(&cost_value)?;
    value
        .as_object_mut()
        .ok_or_else(|| Error::Projection("envelope is not a JSON object".into()))?
        .insert("cost".to_owned(), cost_value);
    if bytes.saturating_add(cost_bytes) > MAX_RESULT_BYTES {
        value = projection::fit_to_budget(value, MAX_RESULT_BYTES);
    }
    let text = match mode {
        TextMode::Full => {
            serde_json::to_string(&value).map_err(json("writing a result as text"))?
        }
        TextMode::Summary => summary(&value),
    };
    Ok(tool_result(value, text))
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
    deliver(payload, &cost, TextMode::Summary, summary)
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
    if let Some(ceiling) = ctx.settings.per_call_credit_ceiling()
        && credits > ceiling
    {
        return Err(Error::BudgetRefused(format!(
            "{credits} credits is above the per-call ceiling of {ceiling}"
        )));
    }
    let Some(budget) = ctx.settings.session_budget_credits() else {
        return Ok(None);
    };
    let ledger = ctx.ledger.clone();
    let reservation = tokio::task::spawn_blocking(move || ledger.reserve(credits, budget))
        .await
        .map_err(|error| Error::Ledger(error.to_string()))??;
    Ok(Some(reservation))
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
    let ledger = ctx.ledger.clone();
    tokio::task::spawn_blocking(move || ledger.append_reserved(call_record, reservation))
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

pub(super) async fn append_failure(ctx: &ToolContext, attempt: &Attempt<'_>, error: &Error) {
    let call_record = attempt.failure(error);
    let ledger = ctx.ledger.clone();
    match tokio::task::spawn_blocking(move || ledger.append(call_record)).await {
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
