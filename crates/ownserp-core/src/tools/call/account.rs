use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, args_hash, finish_free, measure, placeholder_cost, recorded, shaped,
    tool_result, usd_text,
};
use crate::client::HEALTH_PATH;
use crate::cost::usd_for_credits;
use crate::error::{Error, Result};
use crate::ledger::{BudgetView, Totals};
use crate::projection;
use crate::response::{LedgerHealth, StatusOutput, ToolUsage, UsageOutput};
use crate::text::{self, LABEL_CHARS};
use crate::tools::args::{StatusArgs, UsageArgs};
use crate::tools::specs::STATUS_TOOL;

pub(super) async fn status(
    ctx: &ToolContext,
    _args: StatusArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let hashed = args_hash(ctx, &Value::Object(Map::new()))?;
    let attempt = Attempt::new(STATUS_TOOL, HEALTH_PATH, &hashed, 0);
    let outcome = match ctx.client.health(cancellation).await {
        Some(answer) => Ok(answer),
        None if cancellation.is_cancelled() => Err(Error::Cancelled),
        None => Err(Error::Upstream {
            status: 503,
            message: "api.serper.dev/health did not answer".to_owned(),
        }),
    };
    let health = recorded(ctx, &attempt, outcome).await?;
    let service_status = health
        .get("status")
        .and_then(Value::as_str)
        .map(|raw| text::clean(raw, LABEL_CHARS));
    let info = health.get("info").map(projection::sanitize_value);
    let response_bytes = measure(&health)?;
    let output = StatusOutput {
        status: service_status.clone(),
        info,
        cost: placeholder_cost(),
    };
    let payload = Payload::measured(shaped(&output)?)?;
    finish_free(ctx, &attempt, response_bytes as u64, payload, |_| {
        format!(
            "service status: {}",
            service_status.as_deref().unwrap_or("unknown")
        )
    })
    .await
}

pub(super) async fn usage(
    ctx: &ToolContext,
    args: UsageArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let budget = ctx.settings.session_budget_credits();
    let (totals, view, stale) = read_totals(ctx, budget).await;
    let per_tool = tool_usage(&totals);
    let (live_balance, live_balance_error) = if args.live.unwrap_or(false) {
        live_balance(ctx, cancellation).await
    } else {
        (None, None)
    };
    let ledger = ledger_health(ctx, stale);
    let lost = ledger.lost;
    let output = UsageOutput {
        calls: totals.calls,
        credits: totals.credits,
        usd: usd_for_credits(
            totals.credits,
            ctx.settings.pack(),
            ctx.settings.usd_per_1k(),
        ),
        tokens: totals.tokens,
        tokens_saved: totals.tokens_saved,
        cache_hits: totals.cache_hits,
        per_tool,
        budget_credits: budget,
        budget_remaining: view.remaining,
        live_balance,
        live_balance_error,
        ledger: Some(ledger),
    };
    let payload = shaped(&output)?;
    Ok(tool_result(
        payload,
        usage_text(&output, &view, stale, lost),
    ))
}

fn tool_usage(totals: &Totals) -> Vec<ToolUsage> {
    totals
        .per_tool
        .iter()
        .map(|(tool, entry)| ToolUsage {
            tool: text::clean(tool, LABEL_CHARS),
            calls: entry.calls,
            credits: entry.credits,
            tokens: entry.tokens,
            cache_hits: entry.cache_hits,
        })
        .collect()
}

fn usage_text(output: &UsageOutput, view: &BudgetView, stale: bool, lost: u64) -> String {
    let mut line = format!(
        "{} calls; {} credits ({}); {} tokens, {} saved",
        output.calls,
        output.credits,
        usd_text(output.usd),
        output.tokens,
        output.tokens_saved
    );
    if let Some(remaining) = view.remaining {
        line.push_str(&format!("; {remaining} credits left in the budget"));
    }
    if view.held_elsewhere > 0 {
        line.push_str(&format!(
            "; {} credits held by other processes",
            view.held_elsewhere
        ));
    }
    if stale {
        line.push_str("; the ledger totals are the last known snapshot");
    }
    if lost > 0 {
        line.push_str(&format!("; {lost} earlier calls could not be recorded"));
    }
    line
}

async fn read_totals(ctx: &ToolContext, budget: Option<u64>) -> (Totals, BudgetView, bool) {
    let ledger = ctx.ledger.clone();
    let read = tokio::task::spawn_blocking(move || {
        let totals = ledger.totals();
        let view = ledger.budget_view(budget);
        (totals, view)
    })
    .await;
    match read {
        Ok((totals, view)) => settle_reads(ctx, budget, totals, view),
        Err(join_error) => {
            tracing::warn!(
                %join_error,
                "the ledger task failed; reporting the last known snapshot"
            );
            (
                ctx.ledger.snapshot(),
                ctx.ledger.last_known_budget_view(budget),
                true,
            )
        }
    }
}

fn settle_reads(
    ctx: &ToolContext,
    budget: Option<u64>,
    totals: Result<Totals>,
    view: Result<BudgetView>,
) -> (Totals, BudgetView, bool) {
    if let Err(error) = &totals {
        tracing::warn!(
            %error,
            "the ledger totals could not be caught up; reporting the last known snapshot"
        );
    }
    if let Err(error) = &view {
        tracing::warn!(
            %error,
            "the budget could not be read with the other processes' claims; reporting this process's share only"
        );
    }
    let stale = totals.is_err();
    (
        totals.unwrap_or_else(|_| ctx.ledger.snapshot()),
        view.unwrap_or_else(|_| ctx.ledger.last_known_budget_view(budget)),
        stale,
    )
}

async fn live_balance(
    ctx: &ToolContext,
    cancellation: &CancellationToken,
) -> (Option<u64>, Option<String>) {
    match ctx.client.account_probe(cancellation).await {
        None => (
            None,
            Some("not read: no API key is attached to this client".to_owned()),
        ),
        Some((_, Some(credits))) => (Some(credits), None),
        Some((status, None)) if !(200..300).contains(&status) => (
            None,
            Some(format!("not read: the account probe answered {status}")),
        ),
        Some((_, None)) => (
            None,
            Some("not read: the account probe carried no credit balance".to_owned()),
        ),
    }
}

fn ledger_health(ctx: &ToolContext, stale: bool) -> LedgerHealth {
    LedgerHealth {
        healthy: ctx.ledger.healthy(),
        queued: ctx.ledger.queued(),
        queued_oldest_secs: ctx.ledger.queued_oldest_secs(),
        lost: ctx.ledger.lost(),
        lost_credits: ctx.ledger.lost_credits(),
        credits_stale: stale,
    }
}
