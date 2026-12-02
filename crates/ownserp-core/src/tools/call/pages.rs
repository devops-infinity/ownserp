use std::time::Instant;

use rmcp::model::CallToolResult;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, append_call_or_log, args_hash, cost_info, deliver, placeholder_cost,
    recorded, reserve_budget, usd_text,
};
use super::search::result_count;
use crate::cost::{Endpoint, SCRAPE_RESERVATION_CREDITS};
use crate::error::{Result, json};
use crate::ledger::CallRecord;
use crate::projection;
use crate::response::{Envelope, ResolveOutput, ScrapeOutput};
use crate::tools::args::{LocationsArgs, PresentedArgs, ResolveArgs, ScrapeArgs};
use crate::types::TextMode;

pub(super) async fn scrape(
    ctx: &ToolContext,
    args: ScrapeArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = Endpoint::Scrape;
    let body = args.body()?;
    let hashed = args_hash(ctx, &body)?;
    let reserved = SCRAPE_RESERVATION_CREDITS;
    let mut reservation = reserve_budget(ctx, reserved).await?;
    let attempt = Attempt {
        tool: endpoint.tool_name(),
        endpoint: endpoint.path(),
        args_hash: &hashed,
        credits: reserved,
        started: Instant::now(),
    };
    let outcome = ctx.client.post(endpoint, &body, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let content = projection::scrape_content(&raw, args.preset());
    let actual = content.credits;
    let output = ScrapeOutput {
        markdown: content.markdown,
        text: content.text,
        title: content.title,
        credits: content.credits,
        images: content.images,
        links: content.links,
        videos: content.videos,
        truncated: content.truncated,
        cost: placeholder_cost(),
    };
    let markdown_chars = output
        .markdown
        .as_ref()
        .map_or(0, |text| text.chars().count());
    let payload =
        Payload::fitted(serde_json::to_value(&output).map_err(json("shaping a result"))?)?;
    append_call_or_log(
        ctx,
        CallRecord {
            credits_estimated: actual.unwrap_or(reserved),
            tokens: (payload.bytes / 4) as u64,
            ..attempt.success(actual, payload.bytes as u64)
        },
        reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, actual.unwrap_or(reserved), None);
    deliver(payload, &cost, args.text_mode(), |_| {
        format!(
            "{markdown_chars} markdown characters; cost: {} credits ({})",
            cost.credits,
            usd_text(cost.usd)
        )
    })
}

pub(super) async fn locations(
    ctx: &ToolContext,
    args: LocationsArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = Endpoint::Locations;
    let query = args.query()?;
    let started = Instant::now();
    let pairs = Value::Array(
        query
            .iter()
            .map(|(key, value)| Value::String(format!("{key}={value}")))
            .collect(),
    );
    let hashed = args_hash(ctx, &pairs)?;
    let attempt = Attempt {
        tool: endpoint.tool_name(),
        endpoint: endpoint.path(),
        args_hash: &hashed,
        credits: 0,
        started,
    };
    let outcome = ctx.client.get(endpoint, &query, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let items = projection::locations(&raw);
    let top = items.first().and_then(|item| item.canonical_name.clone());
    let payload = Payload::measured(
        serde_json::to_value(Envelope::new(items, placeholder_cost()))
            .map_err(json("shaping a result"))?,
    )?;
    append_call_or_log(ctx, attempt.success(Some(0), payload.bytes as u64), None).await;
    let cost = cost_info(ctx, 0, None);
    deliver(payload, &cost, TextMode::Summary, |delivered| {
        projection::summary_text(result_count(delivered), top.as_deref(), 0, Some(0.0))
    })
}

pub(super) async fn resolve(
    ctx: &ToolContext,
    args: ResolveArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = Endpoint::Resolve;
    let body = args.body()?;
    let hashed = args_hash(ctx, &body)?;
    let attempt = Attempt {
        tool: endpoint.tool_name(),
        endpoint: endpoint.path(),
        args_hash: &hashed,
        credits: 0,
        started: Instant::now(),
    };
    let outcome = ctx.client.post(endpoint, &body, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let (items, retry_after) = projection::resolved_links(&raw, &args.links);
    let count = items.len();
    let top = items.iter().find_map(|item| item.resolved.clone());
    let output = ResolveOutput {
        results: items,
        retry_after,
        cost: placeholder_cost(),
        truncated: false,
    };
    let payload =
        Payload::measured(serde_json::to_value(output).map_err(json("shaping a result"))?)?;
    append_call_or_log(ctx, attempt.success(Some(0), payload.bytes as u64), None).await;
    let cost = cost_info(ctx, 0, None);
    deliver(payload, &cost, TextMode::Summary, |_| {
        let mut text = projection::summary_text(count, top.as_deref(), 0, Some(0.0));
        if let Some(seconds) = retry_after {
            text.push_str(&format!("; retry after {seconds}s"));
        }
        text
    })
}
