use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, answer_clipped, append_call_or_log, append_failure, args_hash, cost_info,
    deliver, kept_or_recorded, placeholder_cost, recorded, reported_credits, reserve_budget,
    shaped,
};
use super::search_shaping::project;
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::ledger::CallRecord;
use crate::projection::usd_text;
use crate::response::{BatchEntry, BatchOutput, CostInfo, Note, note, note_clauses};
use crate::text::{self, LABEL_CHARS, MESSAGE_CHARS};
use crate::tools::args::{BatchArgs, MAX_BATCH_QUERIES, PresentedArgs};
use crate::tools::specs::BATCH_TOOL;
use crate::types::Preset;

const NO_ENTRY: &str = "Serper returned no entry for this query, and it may still have been billed";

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
    context: &ToolContext,
    args: BatchArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = args.kind.endpoint();
    if let Some(refusal) = super::sub_call_refusal(context, endpoint.tool_name()) {
        return Err(refusal);
    }
    let bodies = args.bodies(context.settings.default_freshness())?;
    let (estimates, total) = batch_estimates(&args, endpoint);
    let mut reservation = reserve_budget(context, total).await?;
    let body = Value::Array(bodies);
    let hashed = args_hash(context, &body)?;
    let attempt = Attempt::new(BATCH_TOOL, endpoint.path(), &hashed, total);
    let outcome = context.client.post(endpoint, &body, cancellation).await;
    let raw = recorded(context, &attempt, outcome).await?;
    let Some(responses) = raw.as_array() else {
        let error = Error::Upstream {
            status: 200,
            message: "the batch response was not an array".to_owned(),
        };
        append_failure(context, &attempt, &error).await;
        return Err(error);
    };
    let sent: Vec<String> = args
        .queries
        .iter()
        .map(|query| text::sanitize(&query.q))
        .collect();
    let (charged, reported) = settle_batch_credits(responses, &estimates, &sent);
    let mut entries = batch_entries(responses, sent, endpoint, args.preset());
    for entry in &mut entries {
        entry.error = entry
            .error
            .take()
            .map(|message| context.client.scrub_key(&message));
    }
    report_finished_queries(&entries);
    let total_queries = entries.len();
    let adjusted = args.adjustments();
    let output = BatchOutput {
        entries,
        cost: placeholder_cost(),
        truncated: false,
        notes: Vec::new(),
    };
    let paid = attempt.success(reported.then_some(charged), 0);
    let shaping = shaped(&output).and_then(Payload::fitted);
    let payload = kept_or_recorded(context, paid.clone(), &mut reservation, shaping).await?;
    append_call_or_log(
        context,
        CallRecord {
            tokens: (payload.bytes / 4) as u64,
            response_bytes: payload.bytes as u64,
            ..paid
        },
        reservation.take(),
    )
    .await;
    let cost = cost_info(context, charged, None);
    deliver(
        payload,
        &cost,
        args.text_mode(),
        |delivered| {
            let entries = delivered.get("entries").and_then(Value::as_array);
            let delivered_queries = entries.map_or(total_queries, Vec::len);
            let failed = entries.map_or(0, |entries| {
                entries
                    .iter()
                    .filter(|entry| entry.get("error").is_some_and(|error| !error.is_null()))
                    .count()
            });
            let empty = entries.map_or(0, |entries| {
                entries.iter().filter(|entry| is_empty_entry(entry)).count()
            });
            let mut notes = batch_notes(
                Tally {
                    delivered: delivered_queries,
                    total: total_queries,
                    failed,
                    empty,
                },
                answer_clipped(delivered),
            );
            notes.extend(adjusted.iter().cloned());
            notes
        },
        |delivered, notes| {
            let delivered_queries = delivered
                .get("entries")
                .and_then(Value::as_array)
                .map_or(total_queries, Vec::len);
            batch_line(delivered_queries, &cost, notes)
        },
    )
}

fn batch_estimates(args: &BatchArgs, endpoint: Endpoint) -> (Vec<u32>, u32) {
    let estimates: Vec<u32> = args
        .queries
        .iter()
        .map(|query| endpoint.estimated_cost(query.num).get())
        .collect();
    let total = estimates
        .iter()
        .fold(0u32, |sum, credits| sum.saturating_add(*credits));
    (estimates, total)
}

fn batch_entries(
    responses: &[Value],
    sent: Vec<String>,
    endpoint: Endpoint,
    preset: Preset,
) -> Vec<BatchEntry> {
    let mut entries: Vec<BatchEntry> = responses
        .iter()
        .map(|query_response| batch_entry(query_response, endpoint, preset))
        .collect();
    let missing: Vec<String> = answered_by(responses, &sent)
        .into_iter()
        .zip(sent)
        .filter_map(|(answer, query)| answer.is_none().then_some(query))
        .collect();
    entries.extend(missing.into_iter().map(|query| BatchEntry {
        query: Some(query),
        results: Vec::new(),
        search_information: None,
        error: Some(NO_ENTRY.to_owned()),
    }));
    entries
}

fn echoed_query(query_response: &Value) -> Option<String> {
    query_response
        .get("searchParameters")
        .and_then(|params| params.get("q"))
        .and_then(Value::as_str)
        .map(text::sanitize)
}

fn answered_by(responses: &[Value], sent: &[String]) -> Vec<Option<usize>> {
    let mut answers: Vec<Option<usize>> = vec![None; sent.len()];
    let mut unechoed = Vec::new();
    for (position, response) in responses.iter().enumerate() {
        let slot = echoed_query(response).and_then(|echoed| {
            answers
                .iter_mut()
                .zip(sent)
                .find(|(answer, query)| answer.is_none() && **query == echoed)
        });
        match slot {
            Some((answer, _)) => *answer = Some(position),
            None => unechoed.push(position),
        }
    }
    // An entry that echoes no sent query is taken to answer the earliest one left.
    let mut spare = unechoed.into_iter();
    for answer in answers.iter_mut().filter(|answer| answer.is_none()) {
        *answer = spare.next();
    }
    answers
}

fn batch_entry(query_response: &Value, endpoint: Endpoint, preset: Preset) -> BatchEntry {
    let query = echoed_query(query_response);
    let (results, search_information, error) = match project(endpoint, query_response, preset) {
        Ok(projection) => (
            projection
                .envelope
                .get("results")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            projection.envelope.get("searchInformation").cloned(),
            None,
        ),
        Err(error) => (
            Vec::new(),
            None,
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
        search_information,
        error,
    }
}

fn report_finished_queries(entries: &[BatchEntry]) {
    let total = entries.len();
    for (index, entry) in entries.iter().enumerate() {
        let state = if entry.error.is_some() {
            "failed"
        } else {
            "answered"
        };
        let position = index.saturating_add(1);
        crate::tools::progress::step(Some(total), &format!("query {position} of {total} {state}"));
    }
}

#[derive(Debug, Clone, Copy)]
struct Tally {
    delivered: usize,
    total: usize,
    failed: usize,
    empty: usize,
}

fn is_empty_entry(entry: &Value) -> bool {
    entry.get("error").is_none_or(Value::is_null)
        && entry
            .get("results")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
}

fn batch_notes(tally: Tally, is_clipped: bool) -> Vec<Note> {
    let Tally {
        delivered,
        total,
        failed,
        empty,
    } = tally;
    let mut notes = Vec::new();
    if failed > 0 {
        notes.push(Note::new(
            note::QUERIES_FAILED,
            format!("{failed} of them failed"),
            "read each entry's error",
        ));
    }
    if empty > 0 {
        notes.push(Note::new(
            note::NO_RESULTS,
            format!("{empty} of them came back with no results"),
            "shorten those queries, drop sites or the date arguments, or set tbs all, then batch them again; each query costs its single price",
        ));
    }
    if delivered < total {
        notes.push(Note::new(
            note::ANSWER_CLIPPED,
            format!(
                "{} queries were left out to fit the response budget",
                total.saturating_sub(delivered)
            ),
            "re-run them in a smaller batch",
        ));
    } else if is_clipped {
        notes.push(Note::new(
            note::ANSWER_CLIPPED,
            "clipped to fit the response budget",
            "each query keeps its top results, so run fewer queries to see them all",
        ));
    }
    notes
}

fn batch_line(delivered: usize, cost: &CostInfo, notes: &[Note]) -> String {
    let mut line = format!(
        "{} queries; cost: {} credits ({})",
        delivered,
        cost.credits,
        usd_text(cost.usd)
    );
    line.push_str(&note_clauses(notes));
    line
}

#[cfg(test)]
fn batch_summary(
    delivered: usize,
    total: usize,
    failed: usize,
    is_clipped: bool,
    cost: &CostInfo,
) -> String {
    batch_line(
        delivered,
        cost,
        &batch_notes(
            Tally {
                delivered,
                total,
                failed,
                empty: 0,
            },
            is_clipped,
        ),
    )
}

fn settle_batch_credits(responses: &[Value], estimates: &[u32], sent: &[String]) -> (u32, bool) {
    let mut was_reported = false;
    let charged = answered_by(responses, sent)
        .into_iter()
        .zip(estimates)
        .map(|(answer, estimate)| {
            let figure = answer
                .and_then(|position| responses.get(position))
                .and_then(reported_credits);
            match figure {
                Some(credits) => {
                    was_reported = true;
                    credits
                }
                None => *estimate,
            }
        })
        .fold(0u32, u32::saturating_add);
    (charged, was_reported)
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

    #[tokio::test]
    async fn a_batch_kind_left_out_of_allowed_tools_is_refused_and_sends_nothing() {
        let server = wiremock::MockServer::start().await;
        let scratch = crate::scratch_dir::ScratchDir::new("batch-allowed");
        std::fs::write(
            scratch.profile(),
            "allowed_tools = [\"batch\", \"search\"]\n",
        )
        .expect("profile");
        let settings = crate::config::test_support::settings_in(
            &scratch,
            &[("SERPER_API_KEY", "test-key")],
            |overrides| overrides,
        );
        let context = ToolContext::with_base_url(settings, &server.uri()).expect("context");
        let cancellation = CancellationToken::new();
        let shopping = serde_json::json!({"kind": "shopping", "queries": [{"q": "shoes"}]})
            .as_object()
            .cloned();
        let refused = super::super::call(&context, "batch", shopping.as_ref(), &cancellation).await;
        let value = serde_json::to_value(&refused).expect("json");
        assert_eq!(value["isError"], true, "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["code"], "ownserp.tool_disabled", "{body}");
        assert!(
            body.to_string()
                .contains("tool shopping is turned off by allowed_tools"),
            "{body}"
        );
        assert_eq!(
            server.received_requests().await.map(|seen| seen.len()),
            Some(0)
        );
    }

    #[tokio::test]
    async fn every_finished_query_sends_one_progress_step() {
        use crate::tools::progress::{Progress, recording_sink, reporting};

        let (sink, seen) = recording_sink();
        let responses = vec![
            serde_json::json!({"searchParameters": {"q": "a"}, "organic": []}),
            serde_json::json!({"statusCode": 502}),
        ];
        let sent = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let entries = batch_entries(&responses, sent, Endpoint::Search, Preset::default());
        reporting(Progress::reporting_to(sink), async {
            report_finished_queries(&entries);
        })
        .await;
        let seen = seen.lock().expect("lock").clone();
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(
            seen[0],
            (1.0, Some(3.0), "query 1 of 3 answered".to_owned())
        );
        assert_eq!(seen[1].2, "query 2 of 3 failed");
        assert_eq!(seen[2].0, 3.0);
    }

    #[test]
    fn batch_credits_follow_each_reported_figure_and_fall_back_to_the_estimate() {
        let responses = vec![
            serde_json::json!({"credits": 2}),
            serde_json::json!({}),
            serde_json::json!({"credits": "many"}),
        ];
        let sent = ["a", "b", "c"].map(str::to_owned);
        assert_eq!(
            settle_batch_credits(&responses, &[3, 3, 3], &sent),
            (8, true)
        );
        assert_eq!(settle_batch_credits(&[], &[3, 6], &sent[..2]), (9, false));
    }

    #[test]
    fn a_query_with_no_answer_keeps_its_own_estimate_wherever_it_sat() {
        let responses = vec![
            serde_json::json!({"searchParameters": {"q": "a"}, "credits": 1}),
            serde_json::json!({"searchParameters": {"q": "c"}, "credits": 1}),
        ];
        let sent = ["a", "b", "c"].map(str::to_owned);
        assert_eq!(
            settle_batch_credits(&responses, &[1, 2, 1], &sent),
            (4, true)
        );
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
    fn every_query_is_estimated_at_its_single_price() {
        let args: BatchArgs = serde_json::from_value(serde_json::json!({
            "kind": "images",
            "queries": [{"q": "a"}, {"q": "b", "num": 20}]
        }))
        .expect("parse");
        assert_eq!(batch_estimates(&args, Endpoint::Images), (vec![1, 2], 3));
    }

    #[test]
    fn a_rewritten_query_is_named_on_its_entry_except_under_minimal() {
        let response = serde_json::json!({
            "searchParameters": {"q": "teh"},
            "searchInformation": {"showingResultsFor": "the"},
            "organic": []
        });
        let entry = batch_entry(&response, Endpoint::Search, Preset::Standard);
        assert_eq!(
            entry.search_information,
            Some(serde_json::json!({"showingResultsFor": "the"}))
        );
        let entry = batch_entry(&response, Endpoint::Search, Preset::Minimal);
        assert_eq!(entry.search_information, None);
    }

    #[test]
    fn a_failed_query_carries_its_own_error_and_the_rest_keep_their_results() {
        let responses = vec![
            serde_json::json!({"searchParameters": {"q": "a"}, "organic": [{"title": "one", "link": "l", "position": 1}]}),
            serde_json::json!({"statusCode": 502}),
        ];
        let sent = vec!["a".to_owned(), "b".to_owned()];
        let entries = batch_entries(&responses, sent, Endpoint::Search, Preset::default());
        assert_eq!(entries.len(), 2);
        let first = entries.first().expect("first");
        assert_eq!(first.query.as_deref(), Some("a"));
        assert_eq!(first.results.len(), 1);
        assert!(first.error.is_none());
        let second = entries.get(1).expect("second");
        assert_eq!(second.error.as_deref(), Some("upstream answered 502"));
    }

    #[test]
    fn a_query_dropped_from_the_middle_is_the_one_reported_missing() {
        let responses = vec![
            serde_json::json!({"searchParameters": {"q": "a"}}),
            serde_json::json!({"searchParameters": {"q": "c"}}),
        ];
        let sent = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let entries = batch_entries(&responses, sent, Endpoint::Search, Preset::default());
        assert_eq!(entries.len(), 3);
        let missing = entries.get(2).expect("missing");
        assert_eq!(missing.query.as_deref(), Some("b"));
        assert!(missing.results.is_empty());
        assert_eq!(missing.error.as_deref(), Some(NO_ENTRY));
    }

    #[test]
    fn entries_without_an_echo_answer_the_earliest_queries() {
        let responses = vec![serde_json::json!({"statusCode": 502})];
        let sent = vec!["a".to_owned(), "a".to_owned(), "b".to_owned()];
        let entries = batch_entries(&responses, sent, Endpoint::Search, Preset::default());
        let queries: Vec<Option<&str>> =
            entries.iter().map(|entry| entry.query.as_deref()).collect();
        assert_eq!(queries, [None, Some("a"), Some("b")]);
    }

    #[test]
    fn a_batch_names_its_failures_and_cuts_as_notes() {
        let codes = |notes: Vec<Note>| -> Vec<String> {
            notes.into_iter().map(|found| found.code).collect()
        };
        let tally = |delivered, total, failed, empty| Tally {
            delivered,
            total,
            failed,
            empty,
        };
        assert_eq!(
            codes(batch_notes(tally(1, 3, 1, 0), true)),
            ["queries_failed", "answer_clipped"]
        );
        assert_eq!(
            codes(batch_notes(tally(3, 3, 0, 0), true)),
            ["answer_clipped"]
        );
        assert!(batch_notes(tally(3, 3, 0, 0), false).is_empty());
        let empty = batch_notes(tally(3, 3, 0, 2), false);
        assert_eq!(codes(empty.clone()), ["no_results"]);
        assert!(empty[0].message.starts_with("2 of them"), "{empty:?}");
        assert!(is_empty_entry(
            &serde_json::json!({"results": [], "error": null})
        ));
        assert!(!is_empty_entry(
            &serde_json::json!({"results": [], "error": "boom"})
        ));
        assert!(!is_empty_entry(
            &serde_json::json!({"results": [{"title": "x"}]})
        ));
        let args: BatchArgs = serde_json::from_value(serde_json::json!({
            "kind": "search",
            "queries": [{"q": "a", "num": 5}, {"q": "b"}]
        }))
        .expect("parse");
        let adjusted = args.adjustments();
        let raised = adjusted.first().expect("num 5 was raised");
        assert_eq!(raised.code, "input_adjusted");
        assert!(raised.message.contains("num"), "{raised:?}");
        assert!(raised.message.contains("10"), "{raised:?}");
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
            batch_summary(2, 2, 0, false, &cost),
            "2 queries; cost: 6 credits (usd unknown)"
        );
        assert!(batch_summary(1, 3, 0, true, &cost).contains("; 2 queries were left out"));
        assert!(batch_summary(3, 3, 0, true, &cost).contains("each query keeps its top results"));
        let failing = batch_summary(3, 3, 2, false, &cost);
        assert!(
            failing.contains("; 2 of them failed: read each entry's error"),
            "{failing}"
        );
        assert!(!batch_summary(3, 3, 0, false, &cost).contains("failed"));
    }
}
