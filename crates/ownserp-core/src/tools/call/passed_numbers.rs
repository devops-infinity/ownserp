use rmcp::model::CallToolResult;
use serde_json::Value;

use super::ToolContext;
use crate::caller_policy::{self, ScopedNumbers};
use crate::error::Error;
use crate::ledger::ChainUse;
use crate::numbers::{ReferenceNumber, call_cost_number, passed_note, shared_credits_number};
use crate::response::{Note, note, with_fitted_note};

/// Adds one note to an answer when a number the operator set for reference is passed.
pub(super) async fn noted(
    context: &ToolContext,
    tool: &str,
    result: CallToolResult,
) -> CallToolResult {
    let Some(credits) = result
        .structured_content
        .as_ref()
        .and_then(|body| body.pointer("/cost/credits"))
        .and_then(Value::as_u64)
    else {
        return result;
    };
    let scoped = caller_policy::scoped_numbers();
    let (numbers, is_day_unread) = numbers_after(context, credits, scoped.as_ref()).await;
    let result = if is_day_unread {
        with_fitted_note(result, &unchecked_note())
    } else {
        result
    };
    let Some(note) = passed_note(&numbers) else {
        return result;
    };
    tracing::info!(
        tool,
        caller = scoped.as_ref().map(|scoped| scoped.caller.as_str()),
        "{}",
        note.message
    );
    with_fitted_note(result, &note)
}

fn unchecked_note() -> Note {
    Note::new(
        note::NUMBER_UNCHECKED,
        "the ledger could not be read, so the numbers of this caller's day were not compared",
        "go on as usual, because these numbers stop no call; usage shows them once the ledger reads again",
    )
}

/// The numbers with their use now, and whether the use of the day could not be read.
async fn numbers_after(
    context: &ToolContext,
    credits: u64,
    scoped: Option<&ScopedNumbers>,
) -> (Vec<ReferenceNumber>, bool) {
    let settings = &context.settings;
    let mut found: Vec<ReferenceNumber> =
        call_cost_number(settings, Some(credits), "credits of this call")
            .into_iter()
            .collect();
    let mut power_credits = None;
    let mut is_day_unread = false;
    if let Some(ScopedNumbers {
        caller,
        numbers,
        minute_calls,
    }) = scoped
    {
        power_credits = numbers.power_credits;
        let day = if numbers.counts_day() {
            let chain = chain_use(context, vec![caller.clone()]).await;
            is_day_unread = chain.is_none();
            chain.and_then(|chain| chain.days.get(caller).copied())
        } else {
            None
        };
        found.extend(numbers.with_use(Some(*minute_calls), day));
    }
    let spent = context.ledger.committed_credits();
    found.extend(shared_credits_number(settings, power_credits, Some(spent)));
    (found, is_day_unread)
}

async fn chain_use(context: &ToolContext, callers: Vec<String>) -> Option<ChainUse> {
    let ledger = context.ledger.clone();
    tokio::task::spawn_blocking(move || ledger.chain_use(&callers))
        .await
        .unwrap_or_else(|error| Err(Error::Ledger(error.to_string())))
        .inspect_err(|error| {
            tracing::warn!(%error, "the ledger could not be read for the reference numbers");
        })
        .ok()
}
