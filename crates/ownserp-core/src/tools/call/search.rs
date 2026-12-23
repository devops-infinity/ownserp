use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::CallToolResult;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::conditions::{form_notes, note_form};
use super::links::{ANSWER_WAIT, resolve_links_in, unresolved_note};
use super::record::{
    Attempt, Payload, answer_clipped, append_call_or_log, args_hash, cost_info, deliver,
    kept_or_recorded, measure, recorded, reported_credits, reserve_credits, shaped,
};
use super::search_shaping::{DateShaping, Projection, project, result_count, shape_dates};
use crate::cache::{CachedBody, Joined, cache_key};
use crate::cost::Endpoint;
use crate::error::Result;
use crate::ledger::{CallRecord, CallStatus, Reservation};
use crate::projection::{self, MAX_RESULT_BYTES};
use crate::response::{CostInfo, Note, WHERE_RESULTS_ARE, note, note_clauses};
use crate::text::{self, counted};
use crate::tools::args::{
    DEFAULT_RESULT_COUNT, LensArgs, MAX_PAGE_TOKEN_CHARS, PresentedArgs, ReviewsArgs, SearchArgs,
};
use crate::types::{Preset, TextMode};
use crate::urls::local_address_advice;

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

const fn is_nearly_full(result_count: usize, size: usize) -> bool {
    result_count > 0 && result_count.saturating_mul(5) >= size.saturating_mul(4)
}

/// Whether more results were asked for than came back, and one page of Google is what came.
pub(super) fn is_one_page(result_count: usize, size: usize) -> bool {
    let page = usize::from(DEFAULT_RESULT_COUNT);
    size > page && result_count <= page && is_nearly_full(result_count, page)
}

fn next_page_note(endpoint: Endpoint, paging: Paging, result_count: usize) -> Option<Note> {
    let tool = endpoint.tool_name();
    if is_one_page(result_count, paging.size) {
        let price = counted(
            endpoint.estimated_cost(None).get().into(),
            "credit",
            "credits",
        );
        return Some(Note::new(
            note::NEXT_PAGE,
            format!(
                "asked for {}, got {result_count}: Google gave one page of about {DEFAULT_RESULT_COUNT} results",
                paging.size
            ),
            format!(
                "call {tool} again without num and with page {} for the next results; it costs {price}",
                paging.next
            ),
        ));
    }
    let price = counted(paging.credits.into(), "credit", "credits");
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
                "call {tool} again with the same arguments and page {} for the next results; it costs {price}",
                paging.next
            ),
        )
    })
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

fn no_local_image_note(body: &Value, result_count: usize) -> Option<Note> {
    if result_count > 0 {
        return None;
    }
    let advice = local_address_advice(body.get("url")?.as_str()?)?;
    Some(Note::new(
        note::NO_RESULTS,
        format!("no results came back: {}", advice.reason),
        advice.next_step,
    ))
}

fn thin_result_note(
    tool: &str,
    result_count: usize,
    paging: Option<Paging>,
    default_window: Option<&str>,
    credits: u32,
) -> Option<Note> {
    let price = format!("it costs {}", counted(credits.into(), "credit", "credits"));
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
    let size = paging?.size;
    let is_full = is_nearly_full(result_count, size) || is_one_page(result_count, size);
    let count = format!("{result_count} of the {size} results asked for came back");
    let Some(window) = default_window else {
        return (!is_full).then(|| {
            Note::new(
                note::FEW_RESULTS,
                count,
                format!("widen q or drop a filter when these are too few; {price}"),
            )
        });
    };
    let kept_to = format!("the search kept to the default date window tbs {window}");
    Some(Note::new(
        note::DEFAULT_WINDOW,
        if is_full {
            kept_to
        } else {
            format!("{count}, and {kept_to}")
        },
        format!("call {tool} again with tbs all to search every date; {price}"),
    ))
}

/// The other words that Google searched in place of the ones it got.
pub(super) fn rewritten_query(raw: &Value) -> Option<String> {
    raw.pointer("/searchInformation/showingResultsFor")
        .and_then(Value::as_str)
        .map(|words| text::clean(words, text::MESSAGE_CHARS))
        .filter(|words| !words.is_empty())
}

fn rewritten_note(raw: &Value) -> Option<Note> {
    let words = rewritten_query(raw)?;
    Some(Note::new(
        note::QUERY_REWRITTEN,
        format!("Google searched for \"{words}\" instead of the words in q"),
        "put the exact words into exactPhrases when they matter",
    ))
}

// The answer is asked for with its Google links as they are, and ownserp resolves them itself.
pub(super) fn mark_links_as_ours(body: &mut Value) {
    if let Some(object) = body.as_object_mut() {
        object.insert("resolveLinks".to_owned(), Value::Bool(false));
    }
}

pub(super) async fn search_from_args(
    context: &ToolContext,
    endpoint: Endpoint,
    args: SearchArgs,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let resolve_links = args
        .resolve_links
        .unwrap_or_else(|| context.settings.auto_resolve_links());
    let mut body = args.body(endpoint, context.settings.default_freshness())?;
    if resolve_links {
        mark_links_as_ours(&mut body);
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
            is_newest_first: args.sort == Some(crate::tools::args::ResultOrder::Date),
            after: args.published_after.clone(),
            before: args.published_before.clone(),
        },
    };
    search_and_record(context, plan, cancellation).await
}

pub(super) async fn reviews(
    context: &ToolContext,
    args: ReviewsArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let plan = bypass_plan(
        Endpoint::Reviews,
        args.body()?,
        args.preset(),
        args.text_mode(),
    );
    search_and_record(context, plan, cancellation).await
}

pub(super) async fn lens(
    context: &ToolContext,
    args: LensArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let plan = bypass_plan(
        Endpoint::Lens,
        args.body()?,
        args.preset(),
        args.text_mode(),
    );
    search_and_record(context, plan, cancellation).await
}

struct Fetched {
    raw: Arc<Value>,
    raw_bytes: usize,
    cache_age: Option<u64>,
    reservation: Option<Reservation>,
    is_joined: bool,
}

impl Fetched {
    fn shared(answer: CachedBody, age: u64) -> Self {
        Self {
            raw: answer.body,
            raw_bytes: answer.bytes,
            cache_age: Some(age),
            reservation: None,
            is_joined: false,
        }
    }

    fn joined(answer: CachedBody) -> Self {
        Self {
            is_joined: true,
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

    const fn is_estimate(&self) -> bool {
        !self.cache_hit && self.credits_actual.is_none()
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
    cost: CostInfo,
    cache_age: Option<u64>,
    is_unreadable: bool,
    is_joined: bool,
    is_over_budget: bool,
    is_resolving_links: bool,
}

async fn search_and_record(
    context: &ToolContext,
    plan: SearchPlan,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let hashed = args_hash(context, &plan.body)?;
    let attempt = Attempt::new(
        plan.endpoint.tool_name(),
        plan.endpoint.path(),
        &hashed,
        plan.credits,
    );
    let mut fetched = fetch_or_join(context, &plan, &attempt, cancellation).await?;
    let booking = Booking::new(attempt, &fetched);
    let mut projection = project_or_record_failure(context, &plan, &booking, &mut fetched).await?;
    let date_notes = shape_dates(
        &mut projection.envelope,
        &plan.dates,
        crate::utc::unix_now(),
    );
    if !date_notes.is_empty() {
        projection.result_count = result_count(&projection.envelope);
    }
    let whole_bytes = kept_or_recorded(
        context,
        booking.record(0),
        &mut fetched.reservation,
        measure(&projection.envelope),
    )
    .await?;
    let answer = answer_text(&projection.envelope);
    let shaping = Payload::fitted(projection.envelope);
    let fitted = kept_or_recorded(
        context,
        booking.record(0),
        &mut fetched.reservation,
        shaping,
    )
    .await?;
    append_call_or_log(
        context,
        booking.delivered(fitted.bytes, fetched.raw_bytes),
        fetched.reservation.take(),
    )
    .await;
    let form = projection::answer_form(plan.endpoint, &fetched.raw);
    if fetched.cache_age.is_none() {
        note_form(context, plan.endpoint, &form).await;
    }
    let cost =
        cost_info(context, booking.charged, fetched.cache_age).estimated(booking.is_estimate());
    let inputs = SummaryInputs {
        result_count: projection.result_count,
        top_title: projection.top_title,
        answer,
        next_token: projection.next_token,
        cost: cost.clone(),
        cache_age: fetched.cache_age,
        is_unreadable: form.fault.is_some(),
        is_joined: fetched.is_joined,
        is_over_budget: whole_bytes.saturating_add(measure(&shaped(&cost)?)?) > MAX_RESULT_BYTES,
        is_resolving_links: plan.links == LinkPolicy::Resolve,
    };
    let mut extra = form_notes(plan.endpoint.tool_name(), &form);
    extra.extend(rewritten_note(&fetched.raw));
    extra.extend(cost.estimate_note());
    extra.extend(plan.adjusted);
    extra.extend(date_notes);
    extra.extend(
        plan.paging
            .and_then(|paging| next_page_note(plan.endpoint, paging, inputs.result_count)),
    );
    let is_readable = !inputs.is_unreadable;
    extra.extend(
        no_local_image_note(&plan.body, inputs.result_count).or_else(|| {
            is_readable.then_some(())?;
            thin_result_note(
                plan.endpoint.tool_name(),
                inputs.result_count,
                plan.paging,
                plan.default_window.as_deref(),
                plan.paging.map_or(plan.credits, |paging| paging.credits),
            )
        }),
    );
    deliver(
        fitted,
        &cost,
        plan.mode,
        |delivered| {
            let mut notes = search_notes(delivered, &inputs);
            notes.extend(extra.iter().cloned());
            notes
        },
        |delivered, notes| summary_line(delivered, &inputs, notes) + WHERE_RESULTS_ARE,
    )
}

// An answer about the last hour is out of date once it is an hour old, whatever the cache keeps.
pub(super) fn max_answer_age(default_window: Option<&str>) -> Duration {
    match default_window {
        Some("qdr:h") => Duration::from_secs(60 * 60),
        Some("qdr:d") => Duration::from_secs(24 * 60 * 60),
        _ => Duration::MAX,
    }
}

pub(super) fn has_results(endpoint: Endpoint, raw: &Value) -> bool {
    project(endpoint, raw, Preset::default()).is_ok_and(|found| found.result_count > 0)
}

async fn fetch_or_join(
    context: &ToolContext,
    plan: &SearchPlan,
    attempt: &Attempt<'_>,
    cancellation: &CancellationToken,
) -> Result<Fetched> {
    let is_cacheable = plan.cache == CachePolicy::Use;
    let key = answer_key(context, plan.endpoint, &plan.body)?;
    let max_answer_age = max_answer_age(plan.default_window.as_deref());
    if is_cacheable && let Some((answer, age)) = context.cache.get_within(&key, max_answer_age) {
        return Ok(Fetched::shared(answer, age));
    }
    let lead = match context.cache.join_flight(&key, cancellation).await? {
        Joined::Shared(answer) => {
            return Ok(Fetched::joined(answer));
        }
        Joined::Lead(lead) => lead,
    };
    if is_cacheable && let Some((answer, age)) = context.cache.get_within(&key, max_answer_age) {
        lead.finish(&answer);
        return Ok(Fetched::shared(answer, age));
    }
    let redirect_key = redirect_key(context, plan)?;
    if let Some(redirect_key) = &redirect_key
        && let Some((answer, age)) = context.cache.get_within(redirect_key, max_answer_age)
    {
        let found_at = Instant::now();
        let mut raw = Value::clone(&answer.body);
        let is_settled = resolve_in_place(context, &mut raw, plan.deadline, cancellation).await;
        let answer = CachedBody {
            bytes: measure(&raw)?,
            body: Arc::new(raw),
        };
        let kept_under = if is_settled { &key } else { redirect_key };
        let age_now = Duration::from_secs(age).saturating_add(found_at.elapsed());
        context
            .cache
            .put_aged(kept_under.clone(), answer.clone(), age_now);
        lead.finish(&answer);
        return Ok(Fetched::shared(answer, age));
    }
    let mut reservation = reserve_credits(context, plan.credits).await;
    let outcome = context
        .client
        .post(plan.endpoint, &plan.body, cancellation)
        .await;
    let mut raw = recorded(context, attempt, outcome).await?;
    let is_settled = plan.links == LinkPolicy::Keep
        || resolve_in_place(context, &mut raw, plan.deadline, cancellation).await;
    let paid = attempt.success(reported_credits(&raw), 0);
    let bytes = kept_or_recorded(context, paid, &mut reservation, measure(&raw)).await?;
    let answer = CachedBody {
        body: Arc::new(raw),
        bytes,
    };
    if is_cacheable && has_results(plan.endpoint, &answer.body) {
        let kept_under = redirect_key.filter(|_| !is_settled).unwrap_or(key);
        context.cache.put(kept_under, answer.clone());
    }
    lead.finish(&answer);
    Ok(Fetched {
        raw: answer.body,
        raw_bytes: answer.bytes,
        cache_age: None,
        reservation,
        is_joined: false,
    })
}

/// Where a paid answer waits while some of its links are still Google redirects, which is also where a batch keeps it.
fn redirect_key(context: &ToolContext, plan: &SearchPlan) -> Result<Option<String>> {
    if plan.cache == CachePolicy::Bypass || plan.links == LinkPolicy::Keep {
        return Ok(None);
    }
    let mut body = plan.body.clone();
    if let Some(object) = body.as_object_mut() {
        object.remove("resolveLinks");
    }
    answer_key(context, plan.endpoint, &body).map(Some)
}

/// Where the cache holds the answer of a request, the same for every way to write the same request.
pub(super) fn answer_key(
    context: &ToolContext,
    endpoint: Endpoint,
    body: &Value,
) -> Result<String> {
    let mut asked = body.clone();
    if let Some(words) = body.get("q").and_then(Value::as_str)
        && let Some(object) = asked.as_object_mut()
    {
        let words: Vec<&str> = words.split_whitespace().collect();
        object.insert("q".to_owned(), Value::String(words.join(" ")));
        if brings_one_page(endpoint, body) {
            object.remove("num");
        }
    }
    Ok(cache_key(
        endpoint.tool_name(),
        &args_hash(context, &asked)?,
    ))
}

/// Whether Google answers with its usual page of 10 whatever `num` is: always for the first page of a web search, and
/// for the other lists when `num` is 10.
fn brings_one_page(endpoint: Endpoint, body: &Value) -> bool {
    let num = body.get("num").and_then(Value::as_u64);
    match endpoint {
        Endpoint::Search => body.get("page").is_none(),
        Endpoint::News | Endpoint::Images | Endpoint::Videos | Endpoint::Scholar => {
            num == Some(u64::from(DEFAULT_RESULT_COUNT))
        }
        _ => false,
    }
}

async fn project_or_record_failure(
    context: &ToolContext,
    plan: &SearchPlan,
    booking: &Booking<'_>,
    fetched: &mut Fetched,
) -> Result<Projection> {
    match project(plan.endpoint, &fetched.raw, plan.preset) {
        Ok(projection) => Ok(projection),
        Err(error) => {
            append_call_or_log(
                context,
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
        notes.push(if inputs.is_over_budget {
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
    if inputs.is_resolving_links {
        notes.extend(unresolved_note(delivered));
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
    let mut line = if inputs.is_unreadable && count == 0 {
        format!(
            "the answer could not be read; {}: {} credits ({})",
            inputs.cost.cost_word(),
            inputs.cost.credits,
            projection::usd_text(inputs.cost.usd)
        )
    } else {
        projection::summary_text(count, top.as_deref(), &inputs.cost)
    };
    if let Some(answer) = &inputs.answer {
        line.push_str(&format!("; answer: {answer}"));
    }
    line.push_str(&note_clauses(notes));
    if let Some(token) = inputs.next_token.as_deref().map(text::sanitize)
        && token.chars().count() <= MAX_PAGE_TOKEN_CHARS
    {
        line.push_str(&format!("; next page token: {token}"));
    }
    if inputs.is_joined {
        line.push_str("; shared with an identical call in flight");
    } else if let Some(age) = inputs.cache_age {
        line.push_str(&format!(
            "; from the cache, {} old: pass tbs to get a live answer",
            text::age_text(age)
        ));
    }
    line
}

async fn resolve_in_place(
    context: &ToolContext,
    raw: &mut Value,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> bool {
    if !projection::holds_goto_link(raw) {
        return true;
    }
    let Some(timeout) = resolve_timeout(context, deadline) else {
        tracing::warn!("no time was left in the call deadline to resolve the redirect links");
        return false;
    };
    resolve_links_in(
        context,
        &mut [raw],
        ANSWER_WAIT.within(timeout),
        cancellation,
    )
    .await;
    !projection::holds_goto_link(raw)
}

pub(super) fn resolve_timeout(
    context: &ToolContext,
    deadline: Option<Instant>,
) -> Option<Duration> {
    let profile_secs = context.client.default_timeout().as_secs();
    let own = Duration::from_secs(Endpoint::Resolve.request_timeout_secs(profile_secs));
    let timeout = deadline.map_or(own, |deadline| {
        let remaining = deadline.saturating_duration_since(Instant::now());
        own.min(remaining.saturating_sub(RESOLVE_DEADLINE_MARGIN))
    });
    (!timeout.is_zero()).then_some(timeout)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    const CLIPPED_NOTE: &str = "; clipped to fit the response budget: lower num, narrow the query, or use fields=minimal to see the rest";
    const SHORTENED_NOTE: &str =
        "; long text or related lists are shortened: use fields=full to see them whole";
    const UNRESOLVED_NOTE: &str = "; 1 link is still a Google redirect, because";

    #[test]
    fn a_default_window_of_an_hour_caps_the_age_of_a_cached_answer() {
        assert_eq!(max_answer_age(Some("qdr:h")), Duration::from_secs(3_600));
        assert_eq!(max_answer_age(Some("qdr:d")), Duration::from_secs(86_400));
        for wide in [Some("qdr:w"), Some("qdr:y"), None] {
            assert_eq!(max_answer_age(wide), Duration::MAX);
        }
    }

    #[test]
    fn one_page_of_google_in_place_of_the_asked_number_is_told_with_the_way_to_more() {
        let asked = |num: u8| paging(Endpoint::Search, &serde_json::json!({"q": "a", "num": num}));
        let thirty = asked(30).expect("paging");
        let note = next_page_note(Endpoint::Search, thirty, 10).expect("a note");
        assert_eq!(note.code, "next_page");
        assert!(note.message.starts_with("asked for 30, got 10"), "{note:?}");
        assert!(
            note.next_step.contains("without num and with page 2"),
            "{note:?}"
        );
        assert!(note.next_step.ends_with("it costs 1 credit"), "{note:?}");
        assert!(thin_result_note("search", 10, Some(thirty), None, 1).is_none());
        assert!(!is_one_page(3, 30) && !is_one_page(20, 30) && !is_one_page(10, 10));
    }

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
        let full = next_page_note(Endpoint::Images, images, 20).expect("a full page");
        assert_eq!(full.code, "next_page");
        assert!(full.next_step.contains("page 2"), "{full:?}");
        assert!(full.next_step.contains("it costs 2 credits"), "{full:?}");
        let short =
            next_page_note(Endpoint::Images, images, 19).expect("an answer box can take a slot");
        assert!(
            short.message.contains("holds 19 of the 20 results"),
            "{short:?}"
        );
        assert!(next_page_note(Endpoint::Images, images, 15).is_none());
        assert!(next_page_note(Endpoint::Images, images, 0).is_none());
        let third =
            paging(Endpoint::News, &serde_json::json!({"q": "x", "page": 2})).expect("news page");
        let note = next_page_note(Endpoint::News, third, 10).expect("ten is a full default page");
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
        let local = serde_json::json!({"url": "http://nas.lan/a.png"});
        let unseen = no_local_image_note(&local, 0).expect("an unread local image");
        assert_eq!(unseen.code, "no_results");
        assert!(
            unseen
                .next_step
                .contains("`ownsearch fetch http://nas.lan/a.png`"),
            "{unseen:?}"
        );
        assert!(no_local_image_note(&local, 3).is_none());
        assert!(no_local_image_note(&serde_json::json!({"q": "nas.lan"}), 0).is_none());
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
        let full = thin_result_note("search", 9, Some(page), Some("qdr:y"), 1).expect("a window");
        assert_eq!(full.code, "default_window");
        assert!(full.message.starts_with("the search kept to"), "{full:?}");
        let few = thin_result_note("search", 3, Some(page), None, 1).expect("few");
        assert_eq!(few.code, "few_results");
        assert!(thin_result_note("search", 9, Some(page), None, 1).is_none());
        assert!(thin_result_note("autocomplete", 3, None, None, 1).is_none());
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
            cost: super::super::record::placeholder_cost(),
            cache_age: None,
            is_unreadable: false,
            is_joined: false,
            is_over_budget: true,
            is_resolving_links: true,
        };
        let delivered = serde_json::json!({
            "results": [{"link": "https://www.google.com/goto?url=a"}],
            "truncated": true
        });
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
        let context = ToolContext::new(settings).expect("context");
        let full = Some(Duration::from_secs(90));
        assert_eq!(resolve_timeout(&context, None), full);
        let distant = Instant::now() + Duration::from_secs(600);
        assert_eq!(resolve_timeout(&context, Some(distant)), full);
        let near = Instant::now() + Duration::from_secs(60);
        let granted = resolve_timeout(&context, Some(near)).expect("time is left");
        assert!(
            granted <= Duration::from_secs(55) && granted > Duration::from_secs(45),
            "{granted:?}"
        );
        let spent = Instant::now() + RESOLVE_DEADLINE_MARGIN;
        assert_eq!(resolve_timeout(&context, Some(spent)), None);
    }

    #[test]
    fn the_summary_prints_the_page_token_whole_or_not_at_all() {
        let summary_with = |token: String| {
            let inputs = SummaryInputs {
                result_count: 1,
                answer: None,
                top_title: None,
                next_token: Some(token),
                cost: super::super::record::placeholder_cost(),
                cache_age: None,
                is_unreadable: false,
                is_joined: false,
                is_over_budget: false,
                is_resolving_links: false,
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
            cost: super::super::record::placeholder_cost(),
            cache_age: None,
            is_unreadable: false,
            is_joined: false,
            is_over_budget: false,
            is_resolving_links: false,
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
            cost: super::super::record::placeholder_cost(),
            cache_age: Some(180),
            is_unreadable: false,
            is_joined: false,
            is_over_budget: true,
            is_resolving_links: true,
        };
        let delivered = serde_json::json!({
            "results": [{"title": "kept", "link": "https://www.google.com/goto?url=a"}],
            "truncated": true
        });
        let line = render_search(&delivered, &inputs);
        assert!(line.contains("kept"), "{line}");
        assert!(line.contains(CLIPPED_NOTE), "{line}");
        assert!(line.contains(UNRESOLVED_NOTE), "{line}");
        assert!(line.contains("; next page token: tok"), "{line}");
        assert!(!line.contains('\u{200B}'), "{line}");
        assert!(
            line.ends_with("; from the cache, 3 minutes old: pass tbs to get a live answer"),
            "{line}"
        );
        let unshaped = render_search(&serde_json::json!({}), &inputs);
        assert!(unshaped.contains("fallback"), "{unshaped}");
    }
}
