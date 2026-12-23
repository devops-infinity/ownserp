use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::conditions::note_form;
use super::links::resolve_links_in;
use super::record::{
    Attempt, Payload, answer_clipped, append_call_or_log, append_failure, args_hash, cost_info,
    deliver, kept_or_recorded, measure, placeholder_cost, recorded, reported_credits,
    reserve_credits, shaped,
};
use super::search::{
    has_results, is_one_page, mark_links_as_ours, max_answer_age, resolve_timeout, rewritten_query,
};
use super::search_shaping::project;
use crate::cache::{CachedBody, cache_key};
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::ledger::{CallRecord, CallStatus};
use crate::projection::{self, AnswerForm, usd_text};
use crate::response::{
    BatchEntry, BatchOutput, CostInfo, Note, WHERE_RESULTS_ARE, note, note_clauses,
};
use crate::text::{self, LABEL_CHARS, MESSAGE_CHARS};
use crate::tools::args::{BatchArgs, MAX_BATCH_QUERIES, PresentedArgs};
use crate::tools::specs::BATCH_TOOL;
use crate::types::Preset;

const LINKS_WAIT: Duration = Duration::from_secs(20);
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
    mut args: BatchArgs,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let endpoint = args.kind.endpoint();
    if let Some(refusal) = super::sub_call_refusal(context, endpoint.tool_name()) {
        return Err(refusal);
    }
    let adjusted = args.adjustments();
    let places = args.merge_repeats();
    let asked = asked_queries(context, &args, endpoint)?;
    let hashed = args_hash(context, &bodies_of(asked.iter()))?;
    let sent: Vec<&AskedQuery> = asked
        .iter()
        .filter(|query| query.cached.is_none())
        .collect();
    let total = sent
        .iter()
        .fold(0u32, |sum, query| sum.saturating_add(query.credits));
    let attempt = Attempt::new(BATCH_TOOL, endpoint.path(), &hashed, total);
    let mut reservation = None;
    let mut raw = if sent.is_empty() {
        Value::Array(Vec::new())
    } else {
        reservation = reserve_credits(context, total).await;
        let body = bodies_of(sent.iter().copied());
        let outcome = context.client.post(endpoint, &body, cancellation).await;
        recorded(context, &attempt, outcome).await?
    };
    let answered_at = Instant::now();
    let mut waiting: Vec<Option<Value>> = asked.iter().map(AskedQuery::waiting_answer).collect();
    if context.settings.auto_resolve_links() {
        let wait = resolve_timeout(context, deadline)
            .map_or(Duration::ZERO, |timeout| timeout.min(LINKS_WAIT));
        let mut open: Vec<&mut Value> = std::iter::once(&mut raw)
            .chain(waiting.iter_mut().flatten())
            .collect();
        resolve_links_in(context, &mut open, wait, cancellation).await;
    }
    let kept: Vec<Option<(CachedBody, u64)>> = asked
        .iter()
        .zip(waiting)
        .map(|(query, now)| query.kept_answer(context, now, answered_at))
        .collect();
    let Some(responses) = raw.as_array() else {
        let error = Error::Upstream {
            status: 200,
            message: "the batch response was not an array".to_owned(),
        };
        append_failure(context, &attempt, &error).await;
        return Err(error);
    };
    let names: Vec<String> = sent.iter().map(|query| query.name.clone()).collect();
    let estimates: Vec<u32> = sent.iter().map(|query| query.credits).collect();
    let (charged, reported) = settle_batch_credits(responses, &estimates, &names);
    let is_estimate = !sent.is_empty() && !every_cost_is_known(responses, &names);
    let answers = answered_by(responses, &names);
    if let Some(form) = telling_form(responses, endpoint) {
        note_form(context, endpoint, &form).await;
    }
    keep_answers(context, endpoint, &sent, responses, &answers);
    let cached: Vec<Option<BatchEntry>> = asked
        .iter()
        .zip(&kept)
        .map(|(query, kept)| cached_entry(query, kept.as_ref(), endpoint, args.preset()))
        .collect();
    let entries = batch_entries(responses, names, endpoint, args.preset());
    let mut entries = in_asked_places(entries, &answers, responses.len(), &cached, &places);
    for entry in &mut entries {
        entry.error = entry
            .error
            .take()
            .map(|message| context.client.scrub_key(&message));
    }
    report_finished_queries(&entries);
    let total_queries = entries.len();
    let from_cache = entries
        .iter()
        .filter(|entry| entry.cache_hit == Some(true))
        .count();
    let shown_entries = entries.clone();
    let output = BatchOutput {
        entries,
        cost: placeholder_cost(),
        truncated: false,
        problems: Vec::new(),
        notes: Vec::new(),
    };
    let paid = if sent.is_empty() {
        CallRecord {
            status: CallStatus::Cache.to_string(),
            cache_hit: true,
            ..attempt.success(None, 0)
        }
    } else {
        attempt.success(reported.then_some(charged), 0)
    };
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
    let oldest_age = asked
        .iter()
        .filter_map(|query| query.cached.as_ref().map(|(_, age)| *age))
        .max()
        .filter(|_| sent.is_empty());
    let cost = cost_info(context, charged, oldest_age).estimated(is_estimate);
    let extra = batch_extra_notes(
        &asked,
        responses,
        &shown_entries,
        endpoint,
        args.preset(),
        &cost,
    );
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
            notes.extend(extra.iter().cloned());
            notes.extend(adjusted.iter().cloned());
            notes
        },
        |delivered, notes| {
            let delivered_queries = delivered
                .get("entries")
                .and_then(Value::as_array)
                .map_or(total_queries, Vec::len);
            batch_line(delivered_queries, from_cache, &cost, notes) + WHERE_RESULTS_ARE
        },
    )
}

/// The form of an answer that lost its results, or of any other one; a failed query says nothing about it.
fn telling_form(responses: &[Value], endpoint: Endpoint) -> Option<AnswerForm> {
    let mut forms: Vec<AnswerForm> = responses
        .iter()
        .filter(|response| {
            response.get("message").is_none() && response.get("statusCode").is_none()
        })
        .map(|response| projection::answer_form(endpoint, response))
        .collect();
    let index = forms
        .iter()
        .position(|form| form.fault.is_some())
        .unwrap_or(0);
    (index < forms.len()).then(|| forms.swap_remove(index))
}

fn every_cost_is_known(responses: &[Value], sent: &[String]) -> bool {
    answered_by(responses, sent).into_iter().all(|answer| {
        answer
            .and_then(|position| responses.get(position))
            .is_some_and(|response| reported_credits(response).is_some())
    })
}

fn listed(positions: &[usize]) -> String {
    let numbers: Vec<String> = positions
        .iter()
        .map(|position| position.saturating_add(1).to_string())
        .collect();
    numbers.join(", ")
}

/// What the entries of a batch do not say themselves.
fn batch_extra_notes(
    asked: &[AskedQuery],
    responses: &[Value],
    entries: &[BatchEntry],
    endpoint: Endpoint,
    preset: Preset,
    cost: &CostInfo,
) -> Vec<Note> {
    let mut notes: Vec<Note> = cost.estimate_note().into_iter().collect();
    if entries
        .iter()
        .flat_map(|entry| &entry.results)
        .any(projection::holds_goto_link)
    {
        notes.push(Note::new(
            note::LINKS_UNRESOLVED,
            "some links are still Google redirects",
            "pass them to the resolve tool, which is free, to get their targets",
        ));
    }
    notes.extend(one_page_note(asked, entries));
    let guessed: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.query.is_none())
        .map(|(position, _)| position)
        .collect();
    if !guessed.is_empty() {
        notes.push(Note::new(
            note::QUERY_GUESSED,
            format!(
                "entry {} does not name its query, so its place in the list is a guess",
                listed(&guessed)
            ),
            "check that the results fit the query at that place, or send that query alone",
        ));
    }
    let rewritten: Vec<String> = responses
        .iter()
        .filter(|_| preset == Preset::Minimal)
        .filter_map(rewritten_query)
        .collect();
    if !rewritten.is_empty() {
        notes.push(Note::new(
            note::QUERY_REWRITTEN,
            format!(
                "Google searched for \"{}\" instead of the words in q",
                rewritten.join("\", \"")
            ),
            "send the query alone with exactPhrases when the exact words matter",
        ));
    }
    let forms = || {
        responses
            .iter()
            .map(|response| projection::answer_form(endpoint, response))
    };
    let incomplete: usize = forms().map(|form| form.incomplete_count).sum();
    if incomplete > 0 {
        notes.push(Note::new(
            note::ROWS_INCOMPLETE,
            format!(
                "{incomplete} of {} rows came without a field that a result needs, such as its title or link",
                forms().map(|form| form.row_count).sum::<usize>()
            ),
            "use the other rows, or send that query alone with fields full",
        ));
    }
    notes
}

/// Names the queries that asked for more results than the one page that Google gave.
fn one_page_note(asked: &[AskedQuery], entries: &[BatchEntry]) -> Option<Note> {
    let cut: Vec<&str> = asked
        .iter()
        .filter(|query| {
            let size = query.body.get("num").and_then(Value::as_u64);
            let given = entries
                .iter()
                .find(|entry| entry.query.as_deref() == Some(query.name.as_str()))
                .map_or(0, |entry| entry.results.len());
            size.and_then(|size| usize::try_from(size).ok())
                .is_some_and(|size| is_one_page(given, size))
        })
        .map(|query| query.name.as_str())
        .collect();
    let first = cut.first()?;
    Some(Note::new(
        note::NEXT_PAGE,
        format!(
            "{} asked for more results than the one page of about 10 that Google gave, such as {}",
            text::counted(
                u64::try_from(cut.len()).unwrap_or(u64::MAX),
                "query",
                "queries"
            ),
            text::clean(first, LABEL_CHARS)
        ),
        "send the query again without num and with page 2 for the next results; each page costs the price of one query",
    ))
}

struct AskedQuery {
    name: String,
    body: Value,
    credits: u32,
    slot: Option<CacheSlot>,
    cached: Option<(CachedBody, u64)>,
}

/// Where the cache holds the answer of one query: under the key a single search uses by default, or under its plain key.
struct CacheSlot {
    resolved: Option<String>,
    plain: String,
    max_age: Duration,
}

impl CacheSlot {
    fn new(
        context: &ToolContext,
        endpoint: Endpoint,
        body: &Value,
        max_age: Duration,
    ) -> Result<Self> {
        let key_of = |body: &Value| -> Result<String> {
            Ok(cache_key(endpoint.tool_name(), &args_hash(context, body)?))
        };
        let resolved = if context.settings.auto_resolve_links() {
            let mut resolved_body = body.clone();
            mark_links_as_ours(&mut resolved_body);
            Some(key_of(&resolved_body)?)
        } else {
            None
        };
        Ok(Self {
            resolved,
            plain: key_of(body)?,
            max_age,
        })
    }

    fn read(&self, context: &ToolContext) -> Option<(CachedBody, u64)> {
        [self.resolved.as_ref(), Some(&self.plain)]
            .into_iter()
            .flatten()
            .find_map(|key| context.cache.get_within(key, self.max_age))
    }

    // An answer that still holds Google redirect links never stands under the key of a resolved one.
    fn key_for(&self, response: &Value) -> String {
        self.resolved
            .as_ref()
            .filter(|_| !projection::holds_goto_link(response))
            .unwrap_or(&self.plain)
            .clone()
    }
}

fn asked_queries(
    context: &ToolContext,
    args: &BatchArgs,
    endpoint: Endpoint,
) -> Result<Vec<AskedQuery>> {
    let bodies = args.bodies(context.settings.default_freshness())?;
    args.queries
        .iter()
        .zip(bodies)
        .map(|(query, body)| {
            let slot = if query.tbs.is_none() {
                let max_age = max_answer_age(body.get("tbs").and_then(Value::as_str));
                Some(CacheSlot::new(context, endpoint, &body, max_age)?)
            } else {
                None
            };
            Ok(AskedQuery {
                name: text::sanitize(&query.q),
                credits: endpoint.estimated_cost(query.num).get(),
                cached: slot.as_ref().and_then(|slot| slot.read(context)),
                body,
                slot,
            })
        })
        .collect()
}

fn bodies_of<'a>(queries: impl Iterator<Item = &'a AskedQuery>) -> Value {
    Value::Array(queries.map(|query| query.body.clone()).collect())
}

impl AskedQuery {
    /// The cached answer when some of its links are still Google redirects.
    fn waiting_answer(&self) -> Option<Value> {
        let (answer, _) = self.cached.as_ref()?;
        projection::holds_goto_link(&answer.body).then(|| Value::clone(&answer.body))
    }

    /// The cached answer with the links that were resolved now, which later calls get too.
    fn kept_answer(
        &self,
        context: &ToolContext,
        now: Option<Value>,
        answered_at: Instant,
    ) -> Option<(CachedBody, u64)> {
        let (cached, age) = self.cached.as_ref()?;
        let changed = now.filter(|now| *cached.body != *now);
        let (Some(now), Some(slot)) = (changed, &self.slot) else {
            return self.cached.clone();
        };
        let Ok(bytes) = measure(&now) else {
            return self.cached.clone();
        };
        let answer = CachedBody {
            body: Arc::new(now),
            bytes,
        };
        let age_now = Duration::from_secs(*age).saturating_add(answered_at.elapsed());
        context
            .cache
            .put_aged(slot.key_for(&answer.body), answer.clone(), age_now);
        Some((answer, *age))
    }
}

fn cached_entry(
    query: &AskedQuery,
    kept: Option<&(CachedBody, u64)>,
    endpoint: Endpoint,
    preset: Preset,
) -> Option<BatchEntry> {
    let (answer, age) = kept?;
    let entry = batch_entry(&answer.body, endpoint, preset);
    Some(BatchEntry {
        query: entry.query.or_else(|| Some(query.name.clone())),
        cache_hit: Some(true),
        cached_age_secs: Some(*age),
        ..entry
    })
}

const ECHOED_ARGUMENTS: [&str; 5] = ["gl", "hl", "num", "page", "tbs"];

// Only an answer that is surely this query's is kept: it stands in the query's place and repeats its arguments.
fn keep_answers(
    context: &ToolContext,
    endpoint: Endpoint,
    sent: &[&AskedQuery],
    responses: &[Value],
    answers: &[Option<usize>],
) {
    if responses.len() != sent.len() {
        return;
    }
    for (position, (query, response)) in sent.iter().zip(responses).enumerate() {
        let is_in_place = answers.get(position).copied().flatten() == Some(position);
        let Some(slot) = query.slot.as_ref().filter(|_| {
            is_in_place
                && repeats_arguments(response, &query.body)
                && has_results(endpoint, response)
        }) else {
            continue;
        };
        if let Ok(bytes) = measure(response) {
            let answer = CachedBody {
                body: Arc::new(response.clone()),
                bytes,
            };
            context.cache.put(slot.key_for(response), answer);
        }
    }
}

fn repeats_arguments(response: &Value, body: &Value) -> bool {
    let Some(echo) = response.get("searchParameters") else {
        return false;
    };
    echo.get("q") == body.get("q")
        && ECHOED_ARGUMENTS
            .iter()
            .all(|name| match (echo.get(name), body.get(name)) {
                (Some(echoed), Some(asked)) => echoed == asked,
                _ => true,
            })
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
        cache_hit: None,
        cached_age_secs: None,
    }));
    entries
}

fn in_asked_places(
    entries: Vec<BatchEntry>,
    answers: &[Option<usize>],
    response_count: usize,
    cached: &[Option<BatchEntry>],
    places: &[usize],
) -> Vec<BatchEntry> {
    if places.len() == answers.len() {
        return entries;
    }
    let mut missing = response_count..;
    let positions: Vec<Option<usize>> = answers
        .iter()
        .map(|answer| answer.or_else(|| missing.next()))
        .collect();
    let mut fresh = positions.iter().copied().flatten();
    let by_query: Vec<Option<&BatchEntry>> = cached
        .iter()
        .map(|kept| {
            kept.as_ref()
                .or_else(|| fresh.next().and_then(|position| entries.get(position)))
        })
        .collect();
    let asked = places
        .iter()
        .filter_map(|place| by_query.get(*place).copied().flatten());
    let unasked = entries
        .iter()
        .enumerate()
        .filter(|(position, _)| !positions.contains(&Some(*position)))
        .map(|(_, entry)| entry);
    asked.chain(unasked).cloned().collect()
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
            .or_else(|| {
                let form = projection::answer_form(endpoint, query_response);
                form.fault.map(|fault| fault.message())
            })
    });
    BatchEntry {
        query,
        results,
        search_information,
        error,
        cache_hit: None,
        cached_age_secs: None,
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

fn batch_line(delivered: usize, from_cache: usize, cost: &CostInfo, notes: &[Note]) -> String {
    let mut line = format!("{delivered} queries");
    if from_cache > 0 {
        line.push_str(&format!(", {from_cache} from the cache"));
    }
    line.push_str(&format!(
        "; {}: {} credits ({})",
        cost.cost_word(),
        cost.credits,
        usd_text(cost.usd)
    ));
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
        0,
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
    fn a_repeated_query_takes_the_answer_or_the_failure_of_its_first_place() {
        let asked = |responses: &[Value], places: &[usize]| -> Vec<(Option<String>, bool)> {
            let sent = ["a", "b"].map(str::to_owned).to_vec();
            let answers = answered_by(responses, &sent);
            let entries = batch_entries(responses, sent, Endpoint::Search, Preset::default());
            in_asked_places(entries, &answers, responses.len(), &[None, None], places)
                .into_iter()
                .map(|entry| (entry.query, entry.error.is_some()))
                .collect()
        };
        let named = |query: &str, has_failed: bool| (Some(query.to_owned()), has_failed);
        let echo =
            |query: &str| serde_json::json!({"searchParameters": {"q": query}, "organic": []});
        assert_eq!(
            asked(&[echo("b"), echo("a")], &[0, 1, 0]),
            [named("a", false), named("b", false), named("a", false)]
        );
        assert_eq!(
            asked(&[echo("b")], &[0, 0, 1]),
            [named("a", true), named("a", true), named("b", false)]
        );
        assert_eq!(
            asked(&[echo("a"), echo("b"), echo("c")], &[0, 1, 1]),
            [
                named("a", false),
                named("b", false),
                named("b", false),
                named("c", false)
            ]
        );
    }

    #[test]
    fn a_kept_answer_stands_in_its_place_beside_the_fresh_ones() {
        let echo =
            |query: &str| serde_json::json!({"searchParameters": {"q": query}, "organic": []});
        let kept = BatchEntry {
            cache_hit: Some(true),
            ..batch_entry(&echo("kept"), Endpoint::Search, Preset::default())
        };
        let responses = [echo("b"), echo("a")];
        let sent = ["a", "b"].map(str::to_owned).to_vec();
        let answers = answered_by(&responses, &sent);
        let entries = batch_entries(&responses, sent, Endpoint::Search, Preset::default());
        let cached = [None, Some(kept), None];
        let placed = in_asked_places(entries, &answers, 2, &cached, &[0, 1, 2, 1]);
        let shown: Vec<(Option<&str>, bool)> = placed
            .iter()
            .map(|entry| (entry.query.as_deref(), entry.cache_hit.is_some()))
            .collect();
        assert_eq!(
            shown,
            [
                (Some("a"), false),
                (Some("kept"), true),
                (Some("b"), false),
                (Some("kept"), true)
            ]
        );
    }

    #[tokio::test]
    async fn a_batch_query_follows_the_age_and_link_rules_of_a_single_search() {
        let scratch = crate::scratch_dir::ScratchDir::new("batch-slots");
        std::fs::write(scratch.profile(), "default_freshness = \"hour\"\n").expect("profile");
        let settings =
            crate::config::test_support::settings_in(&scratch, &[], |overrides| overrides);
        let context = ToolContext::new(settings).expect("context");
        let args: BatchArgs = serde_json::from_value(serde_json::json!({
            "kind": "search",
            "queries": [{"q": "a"}, {"q": "a", "tbs": "all"}, {"q": "a", "publishedAfter": "2026-01-01"}]
        }))
        .expect("arguments");
        let asked = asked_queries(&context, &args, Endpoint::Search).expect("queries");
        let ages: Vec<Option<Duration>> = asked
            .iter()
            .map(|query| query.slot.as_ref().map(|slot| slot.max_age))
            .collect();
        assert_eq!(
            ages,
            [Some(Duration::from_secs(3600)), None, Some(Duration::MAX)]
        );
        let slot = asked[0].slot.as_ref().expect("a slot");
        let answer = |link: &str| serde_json::json!({"organic": [{"link": link}]});
        assert_eq!(
            Some(slot.key_for(&answer("https://a.example/"))),
            slot.resolved
        );
        assert_eq!(
            slot.key_for(&answer("https://www.google.com/goto?url=x")),
            slot.plain
        );
    }

    #[test]
    fn only_an_answer_that_repeats_the_arguments_of_its_query_is_kept() {
        let body = serde_json::json!({"q": "tides", "gl": "gb", "hl": "en", "num": 10});
        for (echo, is_same) in [
            (serde_json::json!({"q": "tides"}), true),
            (
                serde_json::json!({"q": "tides", "gl": "gb", "num": 10, "type": "search"}),
                true,
            ),
            (serde_json::json!({"q": "tides", "gl": "us"}), false),
            (serde_json::json!({"q": "tide"}), false),
        ] {
            let response = serde_json::json!({"searchParameters": echo});
            assert_eq!(repeats_arguments(&response, &body), is_same, "{response}");
        }
        assert!(!repeats_arguments(&serde_json::json!({}), &body));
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
            is_estimate: None,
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
