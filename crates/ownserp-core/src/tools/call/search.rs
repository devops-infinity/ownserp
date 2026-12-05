use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::CallToolResult;
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, answer_clipped, append_call_or_log, args_hash, cost_info, deliver,
    kept_or_recorded, measure, placeholder_cost, recorded, reported_credits, reserve_budget,
    shaped,
};
use crate::cache::{CachedBody, Joined};
use crate::cost::Endpoint;
use crate::error::{Error, Result};
use crate::ledger::{CallRecord, CallStatus, Reservation};
use crate::projection::{self, MAX_RESULT_BYTES, SearchSections};
use crate::response::{Envelope, ListOutput, Note, note, note_clauses};
use crate::text;
use crate::tools::args::{
    DEFAULT_RESULT_COUNT, LensArgs, MAX_PAGE_TOKEN_CHARS, PresentedArgs, ReviewsArgs, SearchArgs,
};
use crate::types::{Preset, TextMode};

// The server's deadline starts before the call's, and the paid answer still has to be recorded.
const RESOLVE_DEADLINE_MARGIN: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CachePolicy {
    Use,
    Bypass,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkPolicy {
    Resolve,
    Keep,
}

struct SearchPlan {
    endpoint: Endpoint,
    body: Value,
    preset: Preset,
    mode: TextMode,
    credits: u32,
    cache: CachePolicy,
    links: LinkPolicy,
    deadline: Option<Instant>,
    adjusted: Vec<Note>,
    paging: Option<Paging>,
    default_window: Option<String>,
    dates: DateShaping,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DateShaping {
    newest_first: bool,
    after: Option<String>,
    before: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Paging {
    next: u32,
    size: usize,
    credits: u32,
}

fn bypass_plan(endpoint: Endpoint, body: Value, preset: Preset, mode: TextMode) -> SearchPlan {
    SearchPlan {
        endpoint,
        body,
        preset,
        mode,
        credits: endpoint.base_cost().get(),
        cache: CachePolicy::Bypass,
        links: LinkPolicy::Keep,
        deadline: None,
        adjusted: Vec::new(),
        paging: None,
        default_window: None,
        dates: DateShaping::default(),
    }
}

fn paging(endpoint: Endpoint, body: &Value) -> Option<Paging> {
    if endpoint == Endpoint::Autocomplete {
        return None;
    }
    let num = body
        .get("num")
        .and_then(Value::as_u64)
        .and_then(|num| u8::try_from(num).ok());
    let page = body
        .get("page")
        .and_then(Value::as_u64)
        .and_then(|page| u32::try_from(page).ok())
        .unwrap_or(1);
    Some(Paging {
        next: page.checked_add(1)?,
        size: usize::from(num.unwrap_or(DEFAULT_RESULT_COUNT)),
        credits: endpoint.estimated_cost(num).get(),
    })
}

const fn credit_unit(credits: u32) -> &'static str {
    if credits == 1 { "credit" } else { "credits" }
}

const fn is_nearly_full(result_count: usize, size: usize) -> bool {
    result_count > 0 && result_count.saturating_mul(5) >= size.saturating_mul(4)
}

fn next_page_note(tool: &str, paging: Paging, result_count: usize) -> Option<Note> {
    let unit = credit_unit(paging.credits);
    is_nearly_full(result_count, paging.size).then(|| {
        let held = if result_count >= paging.size {
            format!("the page is full with {result_count} results")
        } else {
            format!(
                "the page holds {result_count} of the {} results asked for, as when an answer box takes a slot",
                paging.size
            )
        };
        Note::new(
            note::NEXT_PAGE,
            format!("{held}, so more may follow"),
            format!(
                "call {tool} again with the same arguments and page {} for the next results; it costs {} {unit}",
                paging.next, paging.credits
            ),
        )
    })
}

fn shape_dates(envelope: &mut Value, dates: &DateShaping, now: u64) -> Vec<Note> {
    let Some(results) = envelope.get_mut("results").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let age_of = |item: &Value| {
        item.get("date")
            .and_then(Value::as_str)
            .and_then(|date| crate::eval::age_days(date, now))
    };
    let mut notes = Vec::new();
    let oldest = dates
        .after
        .as_deref()
        .and_then(|date| crate::eval::age_days(date, now));
    let newest = dates
        .before
        .as_deref()
        .and_then(|date| crate::eval::age_days(date, now));
    if oldest.is_some() || newest.is_some() {
        let before = results.len();
        results.retain(|item| {
            age_of(item).is_none_or(|age| {
                oldest.is_none_or(|limit| age <= limit) && newest.is_none_or(|limit| age >= limit)
            })
        });
        let dropped = before.saturating_sub(results.len());
        if dropped > 0 {
            notes.push(Note::new(
                note::DATE_FILTERED,
                format!(
                    "{dropped} results dated outside publishedAfter and publishedBefore were dropped; undated results were kept"
                ),
                "widen publishedAfter or publishedBefore to see them, and check the date on each page you cite",
            ));
        }
    }
    if dates.newest_first {
        if results.iter().any(|item| age_of(item).is_some()) {
            results.sort_by_key(|item| (age_of(item).is_none(), age_of(item)));
        } else if !results.is_empty() {
            notes.push(Note::new(
                note::SORT_WITHOUT_DATES,
                "no result on this page carries a date, so it keeps Google's order",
                "call news for dated stories, or read the date on each page",
            ));
        }
    }
    notes
}

const GOOGLE_QUERY_WORDS: usize = 32;

fn long_query_note(query: Option<&str>) -> Option<Note> {
    let words = query?.split_whitespace().count();
    (words > GOOGLE_QUERY_WORDS).then(|| {
        Note::new(
            note::QUERY_LONG,
            format!(
                "the query holds {words} words with its operators, and Google reads only the first {GOOGLE_QUERY_WORDS}"
            ),
            "shorten q to its distinctive words, or move a long phrase into exactPhrases",
        )
    })
}

fn thin_result_note(
    tool: &str,
    result_count: usize,
    paging: Option<Paging>,
    default_window: Option<&str>,
    credits: u32,
) -> Option<Note> {
    let price = format!("it costs {credits} {}", credit_unit(credits));
    if result_count == 0 {
        let next_step = match default_window {
            Some(window) => format!(
                "the search kept to the default date window tbs {window}; call {tool} again with tbs all to search every date, or shorten q and drop sites, filetypes, or the date arguments; {price}"
            ),
            None => format!(
                "shorten q, check its spelling, or drop sites, filetypes, or the date arguments, then call {tool} again; {price}"
            ),
        };
        return Some(Note::new(
            note::NO_RESULTS,
            "no results came back",
            next_step,
        ));
    }
    let window = default_window?;
    let size = paging?.size;
    (!is_nearly_full(result_count, size)).then(|| {
        Note::new(
            note::DEFAULT_WINDOW,
            format!(
                "{result_count} of the {size} results asked for came back, and the search kept to the default date window tbs {window}"
            ),
            format!("call {tool} again with tbs all to search every date; {price}"),
        )
    })
}

pub(super) async fn search_from_args(
    ctx: &ToolContext,
    endpoint: Endpoint,
    args: SearchArgs,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let resolve_links = args
        .resolve_links
        .unwrap_or_else(|| ctx.settings.auto_resolve_links());
    let mut body = args.body(endpoint, ctx.settings.default_freshness())?;
    if resolve_links && let Some(object) = body.as_object_mut() {
        object.insert("resolveLinks".to_owned(), Value::Bool(false));
    }
    let paging = paging(endpoint, &body);
    let default_window = args
        .tbs
        .is_none()
        .then(|| body.get("tbs").and_then(Value::as_str).map(str::to_owned))
        .flatten();
    let mut adjusted = args.adjustments();
    adjusted.extend(long_query_note(body.get("q").and_then(Value::as_str)));
    let plan = SearchPlan {
        endpoint,
        body,
        preset: args.preset(),
        mode: args.text_mode(),
        credits: endpoint.estimated_cost(args.num).get(),
        cache: if args.tbs.is_none() {
            CachePolicy::Use
        } else {
            CachePolicy::Bypass
        },
        links: if resolve_links {
            LinkPolicy::Resolve
        } else {
            LinkPolicy::Keep
        },
        deadline,
        adjusted,
        paging,
        default_window,
        dates: DateShaping {
            newest_first: args.sort == Some(crate::tools::args::ResultOrder::Date),
            after: args.published_after.clone(),
            before: args.published_before.clone(),
        },
    };
    search_and_record(ctx, plan, cancellation).await
}

pub(super) async fn reviews(
    ctx: &ToolContext,
    args: ReviewsArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let plan = bypass_plan(
        Endpoint::Reviews,
        args.body()?,
        args.preset(),
        args.text_mode(),
    );
    search_and_record(ctx, plan, cancellation).await
}

pub(super) async fn lens(
    ctx: &ToolContext,
    args: LensArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let plan = bypass_plan(
        Endpoint::Lens,
        args.body()?,
        args.preset(),
        args.text_mode(),
    );
    search_and_record(ctx, plan, cancellation).await
}

struct Fetched {
    raw: Arc<Value>,
    raw_bytes: usize,
    cache_age: Option<u64>,
    reservation: Option<Reservation>,
    joined: bool,
}

impl Fetched {
    fn shared(answer: CachedBody, age: u64) -> Self {
        Self {
            raw: answer.body,
            raw_bytes: answer.bytes,
            cache_age: Some(age),
            reservation: None,
            joined: false,
        }
    }

    fn joined(answer: CachedBody) -> Self {
        Self {
            joined: true,
            ..Self::shared(answer, 0)
        }
    }
}

struct Booking<'a> {
    attempt: Attempt<'a>,
    credits_actual: Option<u32>,
    charged: u32,
    cache_hit: bool,
}

impl<'a> Booking<'a> {
    fn new(attempt: Attempt<'a>, fetched: &Fetched) -> Self {
        let reported = reported_credits(&fetched.raw);
        if fetched.cache_age.is_some() {
            return Self {
                attempt: Attempt {
                    credits: 0,
                    ..attempt
                },
                credits_actual: None,
                charged: 0,
                cache_hit: true,
            };
        }
        Self {
            attempt,
            credits_actual: reported,
            charged: reported.unwrap_or(attempt.credits),
            cache_hit: false,
        }
    }

    fn record(&self, response_bytes: u64) -> CallRecord {
        CallRecord {
            cache_hit: self.cache_hit,
            ..self.attempt.success(self.credits_actual, response_bytes)
        }
    }

    fn delivered(&self, emitted_bytes: usize, raw_bytes: usize) -> CallRecord {
        let tokens = (emitted_bytes / 4) as u64;
        let status = if self.cache_hit {
            CallStatus::Cache
        } else {
            CallStatus::Ok
        };
        CallRecord {
            status: status.to_string(),
            tokens,
            tokens_saved: ((raw_bytes / 4) as u64).saturating_sub(tokens),
            ..self.record(emitted_bytes as u64)
        }
    }
}

struct SummaryInputs {
    result_count: usize,
    top_title: Option<String>,
    answer: Option<String>,
    next_token: Option<String>,
    charged: u32,
    usd: Option<f64>,
    cached: bool,
    joined: bool,
    over_budget: bool,
    unresolved_links: bool,
}

async fn search_and_record(
    ctx: &ToolContext,
    plan: SearchPlan,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let hashed = args_hash(ctx, &plan.body)?;
    let attempt = Attempt::new(
        plan.endpoint.tool_name(),
        plan.endpoint.path(),
        &hashed,
        plan.credits,
    );
    let mut fetched = fetch_or_join(ctx, &plan, &attempt, cancellation).await?;
    let booking = Booking::new(attempt, &fetched);
    let mut projection = project_or_record_failure(ctx, &plan, &booking, &mut fetched).await?;
    let date_notes = shape_dates(
        &mut projection.envelope,
        &plan.dates,
        crate::utc::unix_now(),
    );
    if !date_notes.is_empty() {
        projection.result_count = result_count(&projection.envelope);
    }
    let whole_bytes = measure(&projection.envelope)?;
    let answer = answer_text(&projection.envelope);
    let shaping = Payload::fitted(projection.envelope);
    let fitted =
        kept_or_recorded(ctx, booking.record(0), &mut fetched.reservation, shaping).await?;
    append_call_or_log(
        ctx,
        booking.delivered(fitted.bytes, fetched.raw_bytes),
        fetched.reservation.take(),
    )
    .await;
    let cost = cost_info(ctx, booking.charged, fetched.cache_age);
    let inputs = SummaryInputs {
        result_count: projection.result_count,
        top_title: projection.top_title,
        answer,
        next_token: projection.next_token,
        charged: booking.charged,
        usd: cost.usd,
        cached: booking.cache_hit,
        joined: fetched.joined,
        over_budget: whole_bytes.saturating_add(measure(&shaped(&cost)?)?) > MAX_RESULT_BYTES,
        unresolved_links: plan.links == LinkPolicy::Resolve
            && projection::holds_goto_link(&fetched.raw),
    };
    let mut extra = plan.adjusted;
    extra.extend(date_notes);
    extra.extend(
        plan.paging.and_then(|paging| {
            next_page_note(plan.endpoint.tool_name(), paging, inputs.result_count)
        }),
    );
    extra.extend(thin_result_note(
        plan.endpoint.tool_name(),
        inputs.result_count,
        plan.paging,
        plan.default_window.as_deref(),
        plan.paging.map_or(plan.credits, |paging| paging.credits),
    ));
    deliver(
        fitted,
        &cost,
        plan.mode,
        |delivered| {
            let mut notes = search_notes(delivered, &inputs);
            notes.extend(extra.iter().cloned());
            notes
        },
        |delivered, notes| summary_line(delivered, &inputs, notes),
    )
}

async fn fetch_or_join(
    ctx: &ToolContext,
    plan: &SearchPlan,
    attempt: &Attempt<'_>,
    cancellation: &CancellationToken,
) -> Result<Fetched> {
    let cacheable = plan.cache == CachePolicy::Use;
    let key = cache_key(attempt.tool, attempt.args_hash);
    if cacheable && let Some((answer, age)) = ctx.cache.get(&key) {
        return Ok(Fetched::shared(answer, age));
    }
    let lead = match ctx.cache.join_flight(&key, cancellation).await? {
        Joined::Shared(answer) => return Ok(Fetched::joined(answer)),
        Joined::Lead(lead) => lead,
    };
    if cacheable && let Some((answer, age)) = ctx.cache.get(&key) {
        lead.finish(&answer);
        return Ok(Fetched::shared(answer, age));
    }
    let mut reservation = reserve_budget(ctx, plan.credits).await?;
    let outcome = ctx
        .client
        .post(plan.endpoint, &plan.body, cancellation)
        .await;
    let mut raw = recorded(ctx, attempt, outcome).await?;
    let storable = plan.links == LinkPolicy::Keep
        || resolve_in_place(ctx, &mut raw, plan.deadline, cancellation).await;
    let paid = attempt.success(reported_credits(&raw), 0);
    let bytes = kept_or_recorded(ctx, paid, &mut reservation, measure(&raw)).await?;
    let answer = CachedBody {
        body: Arc::new(raw),
        bytes,
    };
    if cacheable && storable {
        ctx.cache.put(key, answer.clone());
    }
    lead.finish(&answer);
    Ok(Fetched {
        raw: answer.body,
        raw_bytes: answer.bytes,
        cache_age: None,
        reservation,
        joined: false,
    })
}

async fn project_or_record_failure(
    ctx: &ToolContext,
    plan: &SearchPlan,
    booking: &Booking<'_>,
    fetched: &mut Fetched,
) -> Result<Projection> {
    match project(plan.endpoint, &fetched.raw, plan.preset) {
        Ok(projection) => Ok(projection),
        Err(error) => {
            append_call_or_log(
                ctx,
                CallRecord {
                    status: CallStatus::of_error(&error).to_string(),
                    ..booking.record(0)
                },
                fetched.reservation.take(),
            )
            .await;
            Err(error)
        }
    }
}

const SUMMARY_ANSWER_CHARS: usize = 200;

fn answer_text(envelope: &Value) -> Option<String> {
    let answer_box = envelope.get("answerBox")?;
    ["answer", "snippet"]
        .into_iter()
        .find_map(|key| answer_box.get(key).and_then(Value::as_str))
        .map(text::sanitize)
        .filter(|answer| !answer.is_empty())
        .map(|answer| text::cap(&answer, SUMMARY_ANSWER_CHARS).0)
}

fn search_notes(delivered: &Value, inputs: &SummaryInputs) -> Vec<Note> {
    let mut notes = Vec::new();
    if answer_clipped(delivered) {
        notes.push(if inputs.over_budget {
            Note::new(
                note::ANSWER_CLIPPED,
                "clipped to fit the response budget",
                "lower num, narrow the query, or use fields=minimal to see the rest",
            )
        } else {
            Note::new(
                note::FIELDS_SHORTENED,
                "long text or related lists are shortened",
                "use fields=full to see them whole",
            )
        });
    }
    if inputs.unresolved_links {
        notes.push(Note::new(
            note::LINKS_UNRESOLVED,
            "some links are still Google redirects",
            "pass them to the resolve tool to get their targets",
        ));
    }
    notes
}

#[cfg(test)]
fn render_search(delivered: &Value, inputs: &SummaryInputs) -> String {
    summary_line(delivered, inputs, &search_notes(delivered, inputs))
}

fn summary_line(delivered: &Value, inputs: &SummaryInputs, notes: &[Note]) -> String {
    let count = delivered
        .get("results")
        .and_then(Value::as_array)
        .map_or(inputs.result_count, Vec::len);
    let top = first_title(delivered).or_else(|| inputs.top_title.clone());
    let mut line = projection::summary_text(count, top.as_deref(), inputs.charged, inputs.usd);
    if let Some(answer) = &inputs.answer {
        line.push_str(&format!("; answer: {answer}"));
    }
    line.push_str(&note_clauses(notes));
    if let Some(token) = inputs.next_token.as_deref().map(text::sanitize)
        && token.chars().count() <= MAX_PAGE_TOKEN_CHARS
    {
        line.push_str(&format!("; next page token: {token}"));
    }
    if inputs.joined {
        line.push_str("; shared with an identical call in flight");
    } else if inputs.cached {
        line.push_str("; served from cache");
    }
    line
}

async fn resolve_in_place(
    ctx: &ToolContext,
    raw: &mut Value,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> bool {
    if !projection::holds_goto_link(raw) {
        return true;
    }
    let Some(timeout) = resolve_timeout(ctx, deadline) else {
        tracing::warn!("no time was left in the call deadline to resolve the redirect links");
        return false;
    };
    let outcome = tokio::time::timeout(
        timeout,
        ctx.client
            .post_within(Endpoint::Resolve, &*raw, timeout, cancellation),
    )
    .await;
    adopt_resolution(raw, outcome)
}

fn resolve_timeout(ctx: &ToolContext, deadline: Option<Instant>) -> Option<Duration> {
    let profile_secs = ctx.client.default_timeout().as_secs();
    let own = Duration::from_secs(Endpoint::Resolve.request_timeout_secs(profile_secs));
    let timeout = deadline.map_or(own, |deadline| {
        let remaining = deadline.saturating_duration_since(Instant::now());
        own.min(remaining.saturating_sub(RESOLVE_DEADLINE_MARGIN))
    });
    (!timeout.is_zero()).then_some(timeout)
}

fn adopt_resolution(
    raw: &mut Value,
    outcome: std::result::Result<Result<Value>, tokio::time::error::Elapsed>,
) -> bool {
    match outcome {
        Ok(Ok(resolved)) => {
            projection::adopt_resolved_links(raw, &resolved);
            let complete = !projection::holds_goto_link(raw);
            if !complete {
                tracing::warn!("the response held a Google link that resolve did not replace");
            }
            complete
        }
        Ok(Err(error)) => {
            tracing::warn!(%error, "the redirect links could not be resolved before answering");
            false
        }
        Err(_) => {
            tracing::warn!("the redirect links were not resolved within the call deadline");
            false
        }
    }
}

pub(super) struct Projection {
    pub(super) envelope: Value,
    result_count: usize,
    top_title: Option<String>,
    next_token: Option<String>,
}

struct Shaped {
    envelope: Value,
    result_count: usize,
    top_title: Option<String>,
    cut: bool,
}

pub(super) fn project(endpoint: Endpoint, raw: &Value, preset: Preset) -> Result<Projection> {
    // Only a web search shows these, so only a web search may be marked as shortened by them.
    let sections = if endpoint == Endpoint::Search {
        projection::search_sections(raw, preset)
    } else {
        SearchSections::default()
    };
    let truncated = sections.truncated;
    let shaped = shape(endpoint, raw, preset, sections)?;
    let next_token = raw
        .get("nextPageToken")
        .and_then(Value::as_str)
        .map(text::sanitize);
    let mut envelope = shaped.envelope;
    if preset == Preset::Full {
        projection::add_unmapped_fields(endpoint, raw, &mut envelope);
    }
    if preset != Preset::Minimal
        && let Some(note) = raw.get("searchInformation").filter(|note| note.is_object())
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert(
            "searchInformation".to_owned(),
            projection::sanitize_value(note),
        );
    }
    if let Some(token) = &next_token
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert("nextPageToken".to_owned(), Value::String(token.clone()));
    }
    if (truncated || shaped.cut)
        && let Some(object) = envelope.as_object_mut()
    {
        object.insert("truncated".to_owned(), Value::Bool(true));
    }
    Ok(Projection {
        envelope,
        result_count: shaped.result_count,
        top_title: shaped.top_title,
        next_token,
    })
}

fn shape(
    endpoint: Endpoint,
    raw: &Value,
    preset: Preset,
    sections: SearchSections,
) -> Result<Shaped> {
    match endpoint {
        Endpoint::Search => {
            let (items, cut) = projection::organic(raw, preset);
            let top_title = items.first().and_then(|item| item.title.clone());
            let envelope = with_sections(Envelope::new(items, placeholder_cost()), sections)?;
            Ok(Shaped {
                result_count: result_count(&envelope),
                envelope,
                top_title,
                cut,
            })
        }
        Endpoint::Images => list_shape(projection::images(raw, preset), |item| item.title.clone()),
        Endpoint::News => list_shape(projection::news(raw, preset), |item| item.title.clone()),
        Endpoint::Places | Endpoint::Maps => {
            list_shape(projection::places(raw, preset), |item| item.title.clone())
        }
        Endpoint::Videos => list_shape(projection::videos(raw, preset), |item| item.title.clone()),
        Endpoint::Shopping => {
            list_shape(projection::shopping(raw, preset), |item| item.title.clone())
        }
        Endpoint::Scholar => {
            list_shape(projection::scholar(raw, preset), |item| item.title.clone())
        }
        Endpoint::Patents => {
            list_shape(projection::patents(raw, preset), |item| item.title.clone())
        }
        Endpoint::Autocomplete => list_shape((projection::suggestions(raw), false), |item| {
            Some(item.value.clone())
        }),
        Endpoint::Reviews => {
            list_shape(projection::reviews(raw, preset), |item| item.title.clone())
        }
        Endpoint::Lens => list_shape(projection::lens(raw, preset), |item| item.title.clone()),
        Endpoint::Locations => list_shape((projection::locations(raw), false), |item| {
            item.canonical_name.clone()
        }),
        Endpoint::Scrape | Endpoint::Resolve => Err(Error::InvalidArgs(format!(
            "{} is not a search family endpoint",
            endpoint.tool_name()
        ))),
    }
}

fn list_shape<T: Serialize>(
    (items, cut): (Vec<T>, bool),
    top_of: impl Fn(&T) -> Option<String>,
) -> Result<Shaped> {
    let top_title = items.first().and_then(top_of);
    let envelope = shaped(&ListOutput::new(items, placeholder_cost()))?;
    Ok(Shaped {
        result_count: result_count(&envelope),
        envelope,
        top_title,
        cut,
    })
}

fn with_sections<T: Serialize>(envelope: Envelope<T>, sections: SearchSections) -> Result<Value> {
    let mut envelope = envelope;
    envelope.knowledge_graph = sections.knowledge_graph;
    envelope.answer_box = sections.answer_box;
    envelope.people_also_ask = sections.people_also_ask;
    envelope.related_searches = sections.related_searches;
    envelope.search_parameters = sections.search_parameters;
    envelope.truncated |= sections.truncated;
    shaped(&envelope)
}

pub(super) fn result_count(envelope: &Value) -> usize {
    envelope
        .get("results")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn first_title(envelope: &Value) -> Option<String> {
    envelope
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first())
        .and_then(|first| first.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn cache_key(tool: &str, args_hash: &str) -> String {
    format!("{tool}:{args_hash}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    const CLIPPED_NOTE: &str = "; clipped to fit the response budget: lower num, narrow the query, or use fields=minimal to see the rest";
    const SHORTENED_NOTE: &str =
        "; long text or related lists are shortened: use fields=full to see them whole";
    const UNRESOLVED_NOTE: &str = "; some links are still Google redirects: pass them to the resolve tool to get their targets";

    #[test]
    fn a_full_page_names_the_next_page_and_its_price() {
        let body = serde_json::json!({"q": "cats", "num": 20});
        let images = paging(Endpoint::Images, &body).expect("images page");
        assert_eq!(
            images,
            Paging {
                next: 2,
                size: 20,
                credits: 2
            }
        );
        let full = next_page_note("images", images, 20).expect("a full page");
        assert_eq!(full.code, "next_page");
        assert!(full.next_step.contains("page 2"), "{full:?}");
        assert!(full.next_step.contains("it costs 2 credits"), "{full:?}");
        let short = next_page_note("images", images, 19).expect("an answer box can take a slot");
        assert!(
            short.message.contains("holds 19 of the 20 results"),
            "{short:?}"
        );
        assert!(next_page_note("images", images, 15).is_none());
        assert!(next_page_note("images", images, 0).is_none());
        let third =
            paging(Endpoint::News, &serde_json::json!({"q": "x", "page": 2})).expect("news page");
        let note = next_page_note("news", third, 10).expect("ten is a full default page");
        assert!(note.next_step.contains("page 3"), "{note:?}");
        assert!(note.next_step.ends_with("it costs 1 credit"), "{note:?}");
        assert!(paging(Endpoint::Autocomplete, &serde_json::json!({"q": "x"})).is_none());
    }

    #[test]
    fn an_empty_or_thin_answer_names_the_next_step() {
        let page = Paging {
            next: 2,
            size: 10,
            credits: 1,
        };
        let empty = thin_result_note("search", 0, Some(page), Some("qdr:y"), 1).expect("empty");
        assert_eq!(empty.code, "no_results");
        assert!(empty.next_step.contains("tbs all"), "{empty:?}");
        assert!(empty.next_step.ends_with("it costs 1 credit"), "{empty:?}");
        let empty = thin_result_note("news", 0, Some(page), None, 2).expect("empty");
        assert!(empty.next_step.starts_with("shorten q"), "{empty:?}");
        assert!(empty.next_step.ends_with("it costs 2 credits"), "{empty:?}");
        let thin = thin_result_note("search", 3, Some(page), Some("qdr:y"), 1).expect("thin");
        assert_eq!(thin.code, "default_window");
        assert!(thin.message.starts_with("3 of the 10 results"), "{thin:?}");
        assert!(thin_result_note("search", 9, Some(page), Some("qdr:y"), 1).is_none());
        assert!(thin_result_note("search", 3, Some(page), None, 1).is_none());
        assert!(thin_result_note("autocomplete", 3, None, None, 1).is_none());
    }

    #[test]
    fn dates_filter_and_sort_only_what_they_can_prove() {
        let now = crate::utc::unix_now();
        let page = || {
            serde_json::json!({"results": [
                {"title": "old", "date": "400 days ago"},
                {"title": "undated"},
                {"title": "new", "date": "2 days ago"},
                {"title": "mid", "date": "30 days ago"},
            ]})
        };
        let titles = |envelope: &Value| -> Vec<String> {
            envelope["results"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["title"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut sorted = page();
        let sort = DateShaping {
            newest_first: true,
            ..DateShaping::default()
        };
        assert!(shape_dates(&mut sorted, &sort, now).is_empty());
        assert_eq!(titles(&sorted), ["new", "mid", "old", "undated"]);
        let mut filtered = page();
        let window_start = crate::utc::rfc3339(now.saturating_sub(100 * 86_400));
        let window = DateShaping {
            after: window_start.get(..10).map(str::to_owned),
            ..DateShaping::default()
        };
        let notes = shape_dates(&mut filtered, &window, now);
        assert_eq!(titles(&filtered), ["undated", "new", "mid"]);
        assert_eq!(
            notes.first().map(|found| found.code.as_str()),
            Some("date_filtered")
        );
        let mut undated = serde_json::json!({"results": [{"title": "a"}]});
        let notes = shape_dates(&mut undated, &sort, now);
        assert_eq!(
            notes.first().map(|found| found.code.as_str()),
            Some("sort_without_dates")
        );
    }

    #[test]
    fn a_query_past_googles_word_limit_is_named() {
        let long = vec!["word"; 33].join(" ");
        let found = long_query_note(Some(&long)).expect("note");
        assert_eq!(found.code, "query_long");
        assert!(found.message.contains("33 words"), "{found:?}");
        assert!(long_query_note(Some(&vec!["word"; 32].join(" "))).is_none());
        assert!(long_query_note(None).is_none());
    }

    #[test]
    fn the_answer_box_reaches_the_summary_line() {
        let envelope = serde_json::json!({"answerBox": {"answer": "  Paris\u{200B} "}});
        assert_eq!(answer_text(&envelope).as_deref(), Some("Paris"));
        let snippet = serde_json::json!({"answerBox": {"snippet": "x".repeat(500)}});
        assert_eq!(
            answer_text(&snippet).map(|answer| answer.chars().count()),
            Some(SUMMARY_ANSWER_CHARS)
        );
        assert_eq!(answer_text(&serde_json::json!({"answerBox": {}})), None);
        assert_eq!(answer_text(&serde_json::json!({})), None);
    }

    #[test]
    fn the_search_notes_feed_the_summary_clauses() {
        let inputs = SummaryInputs {
            result_count: 1,
            answer: None,
            top_title: None,
            next_token: None,
            charged: 1,
            usd: None,
            cached: false,
            joined: false,
            over_budget: true,
            unresolved_links: true,
        };
        let delivered = serde_json::json!({"truncated": true});
        let notes = search_notes(&delivered, &inputs);
        let codes: Vec<&str> = notes.iter().map(|note| note.code.as_str()).collect();
        assert_eq!(codes, ["answer_clipped", "links_unresolved"]);
        let line = render_search(&delivered, &inputs);
        for note in &notes {
            assert!(line.contains(&note.clause()), "{line}");
        }
    }

    #[test]
    fn the_automatic_resolve_gets_the_resolve_timeout_and_leaves_a_margin() {
        let scratch = ScratchDir::new("resolve-timeout");
        let settings = settings_in(&scratch, &[], |overrides| overrides);
        let ctx = ToolContext::new(settings).expect("context");
        let full = Some(Duration::from_secs(90));
        assert_eq!(resolve_timeout(&ctx, None), full);
        let distant = Instant::now() + Duration::from_secs(600);
        assert_eq!(resolve_timeout(&ctx, Some(distant)), full);
        let near = Instant::now() + Duration::from_secs(60);
        let granted = resolve_timeout(&ctx, Some(near)).expect("time is left");
        assert!(
            granted <= Duration::from_secs(55) && granted > Duration::from_secs(45),
            "{granted:?}"
        );
        let spent = Instant::now() + RESOLVE_DEADLINE_MARGIN;
        assert_eq!(resolve_timeout(&ctx, Some(spent)), None);
    }

    #[test]
    fn the_summary_prints_the_page_token_whole_or_not_at_all() {
        let summary_with = |token: String| {
            let inputs = SummaryInputs {
                result_count: 1,
                answer: None,
                top_title: None,
                next_token: Some(token),
                charged: 1,
                usd: None,
                cached: false,
                joined: false,
                over_budget: false,
                unresolved_links: false,
            };
            render_search(&serde_json::json!({}), &inputs)
        };
        let longest = "c".repeat(MAX_PAGE_TOKEN_CHARS);
        let line = summary_with(longest.clone());
        assert!(
            line.ends_with(&format!("; next page token: {longest}")),
            "{line}"
        );
        let line = summary_with("c".repeat(MAX_PAGE_TOKEN_CHARS + 1));
        assert!(!line.contains("next page token"), "{line}");
    }

    #[test]
    fn the_summary_reads_the_delivered_envelope() {
        let envelope = serde_json::json!({
            "results": [{"title": "first"}, {"title": "second"}],
        });
        assert_eq!(result_count(&envelope), 2);
        assert_eq!(first_title(&envelope).as_deref(), Some("first"));
        let trimmed = serde_json::json!({"results": [], "truncated": true});
        assert_eq!(result_count(&trimmed), 0);
        assert_eq!(first_title(&trimmed), None);
    }

    #[test]
    fn a_shortened_answer_is_not_called_clipped_and_other_tools_ignore_search_sections() {
        let inputs = SummaryInputs {
            result_count: 1,
            answer: None,
            top_title: None,
            next_token: None,
            charged: 1,
            usd: None,
            cached: false,
            joined: false,
            over_budget: false,
            unresolved_links: false,
        };
        let line = render_search(&serde_json::json!({"truncated": true}), &inputs);
        assert!(line.contains(SHORTENED_NOTE), "{line}");
        assert!(!line.contains(CLIPPED_NOTE), "{line}");
        assert!(!line.contains(UNRESOLVED_NOTE), "{line}");
        let raw = serde_json::json!({
            "news": [{"title": "n", "link": "l"}],
            "relatedSearches": (0..9).map(|i| serde_json::json!({"query": i.to_string()})).collect::<Vec<_>>()
        });
        let projected = project(Endpoint::News, &raw, Preset::Standard).expect("news");
        assert_eq!(
            projected.envelope.get("truncated"),
            Some(&Value::Bool(false))
        );
    }

    #[test]
    fn reviews_and_lens_share_one_uncached_plan_at_the_base_price() {
        let plan = bypass_plan(
            Endpoint::Lens,
            Value::Null,
            Preset::default(),
            TextMode::default(),
        );
        assert_eq!(plan.credits, 3);
        assert!(plan.cache == CachePolicy::Bypass);
        assert!(plan.links == LinkPolicy::Keep);
        assert!(plan.deadline.is_none());
    }

    #[test]
    fn a_search_summary_names_the_clip_the_page_token_and_the_cache() {
        let inputs = SummaryInputs {
            result_count: 9,
            answer: None,
            top_title: Some("fallback".to_owned()),
            next_token: Some("tok\u{200B}en".to_owned()),
            charged: 0,
            usd: Some(0.0),
            cached: true,
            joined: false,
            over_budget: true,
            unresolved_links: true,
        };
        let delivered = serde_json::json!({"results": [{"title": "kept"}], "truncated": true});
        let line = render_search(&delivered, &inputs);
        assert!(line.contains("kept"), "{line}");
        assert!(line.contains(CLIPPED_NOTE), "{line}");
        assert!(line.contains(UNRESOLVED_NOTE), "{line}");
        assert!(line.contains("; next page token: tok"), "{line}");
        assert!(!line.contains('\u{200B}'), "{line}");
        assert!(line.ends_with("; served from cache"), "{line}");
        let unshaped = render_search(&serde_json::json!({}), &inputs);
        assert!(unshaped.contains("fallback"), "{unshaped}");
    }
}
