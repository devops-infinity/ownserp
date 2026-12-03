use rmcp::model::CallToolResult;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, append_call_or_log, args_hash, cost_info, deliver, finish_free,
    kept_or_recorded, placeholder_cost, recorded, reserve_budget_at, shaped, usd_text,
};
use super::search::result_count;
use crate::cost::{Endpoint, SCRAPE_RESERVATION_CREDITS};
use crate::error::Result;
use crate::ledger::CallRecord;
use crate::projection::{self, ScrapeLists};
use crate::response::{CostInfo, Envelope, ResolveOutput, ScrapeOutput};
use crate::tools::args::{LocationsArgs, PresentedArgs, ResolveArgs, ScrapeArgs};

pub(super) async fn scrape(
    ctx: &ToolContext,
    args: ScrapeArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = Endpoint::Scrape;
    let body = args.body()?;
    let hashed = args_hash(ctx, &body)?;
    let reserved = SCRAPE_RESERVATION_CREDITS;
    let usual = endpoint.estimated_cost(None).get();
    let mut reservation = reserve_budget_at(ctx, reserved, usual).await?;
    let attempt = Attempt::new(endpoint.tool_name(), endpoint.path(), &hashed, reserved);
    let outcome = ctx.client.post(endpoint, &body, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let asked = ScrapeLists {
        images: args.include_images.unwrap_or(false),
        links: args.include_links.unwrap_or(false),
        videos: args.include_videos.unwrap_or(false),
    };
    let content = projection::scrape_content(&raw, args.preset(), asked);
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
    let paid = CallRecord {
        credits_estimated: actual.unwrap_or(reserved),
        ..attempt.success(actual, 0)
    };
    let preset = args.preset();
    let shaping = shaped(&output).and_then(|mut value| {
        if preset == Preset::Full {
            projection::add_unmapped_page_fields(&raw, &mut value);
        }
        Payload::fitted(value)
    });
    let payload = kept_or_recorded(ctx, paid.clone(), &mut reservation, shaping).await?;
    append_call_or_log(
        ctx,
        CallRecord {
            tokens: (payload.bytes / 4) as u64,
            response_bytes: payload.bytes as u64,
            ..paid
        },
        reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, actual.unwrap_or(reserved), None);
    deliver(payload, &cost, args.text_mode(), |delivered| {
        scrape_summary(delivered, &cost)
    })
}
use crate::types::Preset;

fn scrape_summary(delivered: &Value, cost: &CostInfo) -> String {
    let markdown_chars = delivered
        .get("markdown")
        .and_then(Value::as_str)
        .map_or(0, |markdown| markdown.chars().count());
    let mut line = format!(
        "{markdown_chars} markdown characters; cost: {} credits ({})",
        cost.credits,
        usd_text(cost.usd)
    );
    if delivered.get("truncated").and_then(Value::as_bool) == Some(true) {
        line.push_str("; the page content was truncated to fit the response limits");
    }
    line
}

pub(super) async fn locations(
    ctx: &ToolContext,
    args: LocationsArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = Endpoint::Locations;
    let query = args.query()?;
    let pairs = Value::Array(
        query
            .iter()
            .map(|(key, value)| Value::String(format!("{key}={value}")))
            .collect(),
    );
    let hashed = args_hash(ctx, &pairs)?;
    let attempt = Attempt::new(endpoint.tool_name(), endpoint.path(), &hashed, 0);
    let outcome = ctx.client.get(endpoint, &query, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let items = projection::locations(&raw);
    let top = items.first().and_then(|item| item.canonical_name.clone());
    let payload = Payload::measured(shaped(&Envelope::new(items, placeholder_cost()))?)?;
    let bytes = payload.bytes as u64;
    finish_free(ctx, &attempt, bytes, payload, |delivered| {
        projection::summary_text(result_count(delivered), top.as_deref(), 0, Some(0.0))
    })
    .await
}

pub(super) async fn resolve(
    ctx: &ToolContext,
    args: ResolveArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = Endpoint::Resolve;
    let body = args.body()?;
    let hashed = args_hash(ctx, &body)?;
    let attempt = Attempt::new(endpoint.tool_name(), endpoint.path(), &hashed, 0);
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
    let payload = Payload::measured(shaped(&output)?)?;
    let bytes = payload.bytes as u64;
    finish_free(ctx, &attempt, bytes, payload, |_| {
        let mut text = projection::summary_text(count, top.as_deref(), 0, Some(0.0));
        if let Some(seconds) = retry_after {
            text.push_str(&format!("; retry after {seconds}s"));
        }
        text
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scrape_summary_counts_the_delivered_markdown_and_notes_truncation() {
        let cost = CostInfo {
            credits: 2,
            usd: None,
            session_credits: 2,
            session_usd: None,
            cache_hit: None,
            cached_age_secs: None,
        };
        let whole = serde_json::json!({"markdown": "# Title", "truncated": false});
        assert_eq!(
            scrape_summary(&whole, &cost),
            "7 markdown characters; cost: 2 credits (usd unknown)"
        );
        let clipped = serde_json::json!({"markdown": "# T...", "truncated": true});
        assert_eq!(
            scrape_summary(&clipped, &cost),
            "6 markdown characters; cost: 2 credits (usd unknown); the page content was truncated to fit the response limits"
        );
    }
}
