use std::time::Instant;

use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, append_call_or_log, append_failure, args_hash, cost_info, deliver,
    placeholder_cost, recorded, reserve_budget, usd_text,
};
use super::search::project;
use crate::cost::{BATCH_MULTIPLIER, Endpoint};
use crate::error::{Error, Result, json};
use crate::ledger::CallRecord;
use crate::response::{BatchEntry, BatchOutput, CostInfo};
use crate::text::{self, LABEL_CHARS, MESSAGE_CHARS};
use crate::tools::args::{BatchArgs, MAX_BATCH_QUERIES, PresentedArgs};
use crate::tools::specs::BATCH_TOOL;
use crate::types::Preset;

pub(super) fn reject_oversized_queries(arguments: Option<&Map<String, Value>>) -> Result<()> {
    let Some(queries) = arguments
        .and_then(|map| map.get("queries"))
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    if queries.len() > MAX_BATCH_QUERIES {
        return Err(Error::InvalidArgs(format!(
            "queries holds {} items, above the {MAX_BATCH_QUERIES} limit",
            queries.len()
        )));
    }
    Ok(())
}

pub(super) async fn batch(
    ctx: &ToolContext,
    args: BatchArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = args.kind.endpoint();
    let bodies = args.bodies(ctx.settings.default_freshness())?;
    let (estimates, total) = batch_estimates(&args, endpoint);
    let mut reservation = reserve_budget(ctx, total).await?;
    let body = Value::Array(bodies);
    let hashed = args_hash(ctx, &body)?;
    let attempt = Attempt {
        tool: BATCH_TOOL,
        endpoint: endpoint.path(),
        args_hash: &hashed,
        credits: total,
        started: Instant::now(),
    };
    let outcome = ctx.client.post(endpoint, &body, cancellation).await;
    let raw = recorded(ctx, &attempt, outcome).await?;
    let Some(responses) = raw.as_array() else {
        let error = Error::Upstream {
            status: 200,
            message: "the batch response was not an array".to_owned(),
        };
        append_failure(ctx, &attempt, &error).await;
        return Err(error);
    };
    let (charged, reported) = reconcile_batch_credits(responses, &estimates);
    let entries = batch_entries(responses, endpoint, args.preset());
    let total_queries = entries.len();
    let output = BatchOutput {
        entries,
        cost: placeholder_cost(),
        truncated: false,
    };
    let payload =
        Payload::fitted(serde_json::to_value(&output).map_err(json("shaping a result"))?)?;
    append_call_or_log(
        ctx,
        CallRecord {
            batch_multiplier: BATCH_MULTIPLIER,
            tokens: (payload.bytes / 4) as u64,
            ..attempt.success(reported.then_some(charged), payload.bytes as u64)
        },
        reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, charged, None);
    deliver(payload, &cost, args.text_mode(), |delivered| {
        let delivered_queries = delivered
            .get("entries")
            .and_then(Value::as_array)
            .map_or(total_queries, Vec::len);
        batch_summary(delivered_queries, total_queries, &cost)
    })
}

fn batch_estimates(args: &BatchArgs, endpoint: Endpoint) -> (Vec<u32>, u32) {
    let estimates: Vec<u32> = args
        .queries
        .iter()
        .map(|query| {
            endpoint
                .estimated_cost(query.num)
                .get()
                .saturating_mul(BATCH_MULTIPLIER)
        })
        .collect();
    let total = estimates
        .iter()
        .fold(0u32, |sum, credits| sum.saturating_add(*credits));
    (estimates, total)
}

fn batch_entries(responses: &[Value], endpoint: Endpoint, preset: Preset) -> Vec<BatchEntry> {
    responses
        .iter()
        .map(|query_response| batch_entry(query_response, endpoint, preset))
        .collect()
}

fn batch_entry(query_response: &Value, endpoint: Endpoint, preset: Preset) -> BatchEntry {
    let query = query_response
        .get("searchParameters")
        .and_then(|params| params.get("q"))
        .and_then(Value::as_str)
        .map(text::sanitize);
    let (results, error) = match project(endpoint, query_response, preset) {
        Ok(projection) => (
            projection
                .envelope
                .get("results")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            None,
        ),
        Err(error) => (
            Vec::new(),
            Some(text::cap(&error.to_string(), MESSAGE_CHARS).0),
        ),
    };
    let error = error.or_else(|| {
        query_response
            .get("message")
            .and_then(Value::as_str)
            .map(|message| text::clean(message, MESSAGE_CHARS))
            .or_else(|| query_response.get("statusCode").map(upstream_code_text))
    });
    BatchEntry {
        query,
        results,
        error,
    }
}

fn batch_summary(delivered: usize, total: usize, cost: &CostInfo) -> String {
    let mut line = format!(
        "{} queries; cost: {} credits ({})",
        delivered,
        cost.credits,
        usd_text(cost.usd)
    );
    if delivered < total {
        line.push_str(&format!(
            "; {} queries were left out to fit the response budget: re-run them in a smaller batch",
            total - delivered
        ));
    }
    line
}

fn reconcile_batch_credits(responses: &[Value], estimates: &[u32]) -> (u32, bool) {
    let mut reported = false;
    let charged = estimates
        .iter()
        .enumerate()
        .map(|(index, estimate)| {
            match responses
                .get(index)
                .and_then(|entry| entry.get("credits"))
                .and_then(Value::as_u64)
                .and_then(|credits| u32::try_from(credits).ok())
            {
                Some(credits) => {
                    reported = true;
                    credits
                }
                None => *estimate,
            }
        })
        .fold(0u32, u32::saturating_add);
    (charged, reported)
}

fn upstream_code_text(code: &Value) -> String {
    let shown = match code {
        Value::Number(number) => number.to_string(),
        Value::String(code) => text::sanitize(code),
        _ => "an unreadable status".to_owned(),
    };
    format!("upstream answered {}", text::cap(&shown, LABEL_CHARS).0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_credits_follow_each_reported_figure_and_fall_back_to_the_estimate() {
        let responses = vec![
            serde_json::json!({"credits": 2}),
            serde_json::json!({}),
            serde_json::json!({"credits": "many"}),
        ];
        assert_eq!(reconcile_batch_credits(&responses, &[3, 3, 3]), (8, true));
        assert_eq!(reconcile_batch_credits(&[], &[3, 6]), (9, false));
    }

    #[test]
    fn a_batch_status_code_is_a_number_or_short_clean_text() {
        assert_eq!(
            upstream_code_text(&serde_json::json!(502)),
            "upstream answered 502"
        );
        let noisy = format!("bad\u{200B}{}", "x".repeat(500));
        let shown = upstream_code_text(&serde_json::json!(noisy));
        assert!(!shown.contains('\u{200B}'), "{shown}");
        assert!(
            shown.chars().count() <= "upstream answered ".len() + 64 + 1,
            "{shown}"
        );
        assert_eq!(
            upstream_code_text(&serde_json::json!({"nested": true})),
            "upstream answered an unreadable status"
        );
    }

    #[test]
    fn every_query_is_estimated_at_three_times_its_single_price() {
        let args: BatchArgs = serde_json::from_value(serde_json::json!({
            "kind": "images",
            "queries": [{"q": "a"}, {"q": "b", "num": 20}]
        }))
        .expect("parse");
        assert_eq!(batch_estimates(&args, Endpoint::Images), (vec![3, 6], 9));
    }

    #[test]
    fn a_failed_query_carries_its_own_error_and_the_rest_keep_their_results() {
        let responses = vec![
            serde_json::json!({"searchParameters": {"q": "a"}, "organic": [{"title": "one", "link": "l", "position": 1}]}),
            serde_json::json!({"statusCode": 502}),
        ];
        let entries = batch_entries(&responses, Endpoint::Search, Preset::default());
        assert_eq!(entries.len(), 2);
        let first = entries.first().expect("first");
        assert_eq!(first.query.as_deref(), Some("a"));
        assert_eq!(first.results.len(), 1);
        assert!(first.error.is_none());
        let second = entries.get(1).expect("second");
        assert_eq!(second.error.as_deref(), Some("upstream answered 502"));
    }

    #[test]
    fn the_batch_summary_names_the_queries_left_out() {
        let cost = CostInfo {
            credits: 6,
            usd: None,
            session_credits: 6,
            session_usd: None,
            cache_hit: None,
            cached_age_secs: None,
        };
        assert_eq!(
            batch_summary(2, 2, &cost),
            "2 queries; cost: 6 credits (usd unknown)"
        );
        assert!(batch_summary(1, 3, &cost).contains("; 2 queries were left out"));
    }
}
