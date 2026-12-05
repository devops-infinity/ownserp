use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::pages::scrape;
use super::record::{
    Payload, answer_clipped, cost_info, deliver, placeholder_cost, shaped, usd_text,
};
use super::search::search_from_args;
use crate::caller_policy::scoped_tool_refusal;
use crate::client::call_deadline;
use crate::cost::{Endpoint, SCRAPE_RESERVATION_CREDITS};
use crate::error::{BudgetCause, Error, Result};
use crate::passage_model::Fallback;
use crate::projection::{self, ResearchHit};
use crate::response::{
    CostInfo, Note, PageState, ResearchCoverage, ResearchOutput, ResearchSource, Verdict, note,
    note_clauses,
};
use crate::text::{self, MESSAGE_CHARS};
use crate::tools::args::{ResearchAngle, ResearchArgs, ScrapeArgs};
use crate::tools::progress;
use crate::tools::research::{
    self, Candidate, NextCallInputs, ReadAccess, ReadPage, Reads, ResearchRequest, StopKind,
    WordOverlap, rank_passages,
};
use crate::tools::specs;
use crate::types::{Preset, TextMode};

const PAGE_READ_CHARS: u32 = 40_000;
const PAGES_AT_ONCE: usize = 2;
const PASSAGE_SCORING_BUDGET: Duration = Duration::from_secs(30);
const MIN_BACKFILL_TIME: Duration = Duration::from_secs(10);
const SUMMARY_TITLE_CHARS: usize = 160;
const PROGRESS_STEPS: usize = 4;

#[derive(Debug)]
enum Stop {
    Budget { detail: String, cause: BudgetCause },
    Deadline,
}

impl Stop {
    fn reason(&self) -> String {
        match self {
            Self::Budget { detail, .. } => format!("the budget refused a sub-call ({detail})"),
            Self::Deadline => {
                "too little of the run's deadline was left for another sub-call".to_owned()
            }
        }
    }

    const fn kind(&self) -> StopKind {
        match self {
            Self::Budget { .. } => StopKind::Budget,
            Self::Deadline => StopKind::Deadline,
        }
    }

    fn note(&self) -> Note {
        let next_step = match self {
            Self::Budget { .. } => format!(
                "call usage to see the budget left, or pass a lower maxPages: each page read reserves {SCRAPE_RESERVATION_CREDITS} credits"
            ),
            Self::Deadline => "lower effort or maxPages so the run fits its deadline".to_owned(),
        };
        let why = self.reason();
        Note::new(
            note::RESEARCH_STOPPED,
            format!("research stopped early and returns what it gathered: {why}"),
            next_step,
        )
    }
}

#[derive(Debug)]
enum Absorbed {
    Fatal(Error),
    Stopped,
    Failed(&'static str),
}

#[derive(Debug, Default)]
struct Withheld {
    angles: Vec<ResearchAngle>,
    reads: bool,
}

impl Withheld {
    fn from_request(ctx: &ToolContext, request: &mut ResearchRequest) -> Result<Self> {
        let angles = request.drop_angles(|angle| sub_call_refusal(ctx, angle.as_str()))?;
        let reads =
            request.max_pages > 0 && sub_call_refusal(ctx, Endpoint::Scrape.tool_name()).is_some();
        if reads {
            request.max_pages = 0;
        }
        Ok(Self { angles, reads })
    }

    fn notes(&self) -> Vec<Note> {
        let mut notes = Vec::new();
        if !self.angles.is_empty() {
            let names: Vec<&str> = self.angles.iter().map(|angle| angle.as_str()).collect();
            notes.push(Note::new(
                note::ANGLES_NOT_ALLOWED,
                format!(
                    "the plan leaves out {}, which this server or caller may not call",
                    names.join(", ")
                ),
                "pass angles this caller may call, or ask the operator to allow the tool",
            ));
        }
        if self.reads {
            notes.push(Note::new(
                note::READS_NOT_ALLOWED,
                "no page was read, because this server or caller may not call scrape",
                "work from the snippets, or ask the operator to allow scrape",
            ));
        }
        notes
    }
}

fn sub_call_refusal(ctx: &ToolContext, tool: &str) -> Option<Error> {
    let disabled = specs::find(tool).and_then(|spec| {
        ctx.settings
            .disabled_by(spec.name, specs::switch(spec))
            .map(|switch| Error::ToolDisabled {
                name: tool.to_owned(),
                switch,
            })
    });
    disabled.or_else(|| scoped_tool_refusal(tool))
}

#[derive(Debug, Clone, Copy)]
struct Deadlines {
    call: Option<Instant>,
    run: Option<Instant>,
}

#[derive(Debug, Default)]
struct Run {
    credits: u32,
    read_credits: u32,
    stop: Option<Stop>,
    kept_error: Option<Error>,
    failed_angles: Vec<(ResearchAngle, &'static str)>,
    passages_fallback: Option<Fallback>,
    unanswered: usize,
    backfill: Option<(usize, usize)>,
    withheld: Withheld,
}

impl Run {
    fn charge(&mut self, body: &Value) {
        let credits = body
            .pointer("/cost/credits")
            .and_then(Value::as_u64)
            .and_then(|credits| u32::try_from(credits).ok())
            .unwrap_or(0);
        self.credits = self.credits.saturating_add(credits);
    }

    fn absorb(&mut self, error: Error, estimate: u32) -> Absorbed {
        self.credits = self.credits.saturating_add(error.billed_credits(estimate));
        match error {
            Error::Cancelled => Absorbed::Fatal(Error::Cancelled),
            error @ Error::BudgetRefused { .. } => {
                if self.stop.is_none()
                    && let Error::BudgetRefused { cause, message, .. } = &error
                {
                    self.stop = Some(Stop::Budget {
                        detail: text::clean(message, MESSAGE_CHARS),
                        cause: *cause,
                    });
                }
                self.keep(error);
                Absorbed::Stopped
            }
            other => {
                let code = other.code();
                self.keep(other);
                Absorbed::Failed(code)
            }
        }
    }

    fn keep(&mut self, error: Error) {
        let replaces = self
            .kept_error
            .as_ref()
            .is_none_or(|kept| error.may_be_billed() && !kept.may_be_billed());
        if replaces {
            self.kept_error = Some(error);
        }
    }

    fn may_continue(&mut self, ctx: &ToolContext, deadlines: Deadlines) -> bool {
        if self.stop.is_some() {
            return false;
        }
        let room = call_deadline(ctx.settings.request_timeout_secs());
        let is_late = deadlines
            .call
            .is_some_and(|deadline| time_left(deadline) < room)
            || deadlines
                .run
                .is_some_and(|deadline| time_left(deadline).is_zero());
        if is_late {
            self.stop = Some(Stop::Deadline);
        }
        !is_late
    }

    fn read_access(&self, ctx: &ToolContext) -> ReadAccess {
        if self.withheld.reads {
            return ReadAccess::Withheld;
        }
        let is_capped = ctx
            .settings
            .per_call_credit_ceiling()
            .is_some_and(|ceiling| ceiling < SCRAPE_RESERVATION_CREDITS)
            || matches!(
                self.stop,
                Some(Stop::Budget {
                    cause: BudgetCause::Ceiling,
                    ..
                })
            );
        if is_capped {
            ReadAccess::Ceiling
        } else {
            ReadAccess::Open
        }
    }
}

fn time_left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

pub(super) async fn research(
    ctx: &ToolContext,
    args: ResearchArgs,
    arguments: Option<&Map<String, Value>>,
    deadline: Option<Instant>,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let mut request = ResearchRequest::new(&args)?;
    let withheld = Withheld::from_request(ctx, &mut request)?;
    let given = arguments.cloned().unwrap_or_default();
    if request.is_plan_only {
        return answer_plan(ctx, &request, &given, &withheld);
    }
    let deadlines = Deadlines {
        call: deadline,
        run: request.run_deadline(deadline),
    };
    progress::step(
        Some(PROGRESS_STEPS),
        &format!(
            "planned {} and up to {}",
            counted(request.angles.len(), "search angle", "search angles"),
            counted(usize::from(request.max_pages), "page read", "page reads")
        ),
    );
    let mut run = Run {
        withheld,
        ..Run::default()
    };
    let found = run_searches(ctx, &request, deadlines, cancellation, &mut run).await?;
    progress::step(
        Some(PROGRESS_STEPS),
        &format!(
            "searched: {} of {} answered",
            found.len(),
            counted(request.angles.len(), "angle", "angles")
        ),
    );
    if found.is_empty()
        && let Some(error) = run.kept_error.take()
    {
        return Err(error);
    }
    let merged = research::merge(&found);
    let distinct_sources = merged.candidates.len();
    let (kept, filtered_out) = research::keep_related(
        &request.question,
        merged.candidates,
        usize::from(request.max_sources),
    );
    let pages = PageRun {
        ctx,
        request: &request,
        kept: &kept,
        deadlines,
        cancellation,
    };
    let reads = pages.read(&mut run).await?;
    let read_count = reads.values().filter(|read| read.is_some()).count();
    progress::step(
        Some(PROGRESS_STEPS),
        &format!("read {}", counted(read_count, "page", "pages")),
    );
    let (sources, counts) = research::sources(&kept, reads, request.preset, crate::utc::unix_now());
    let coverage = ResearchCoverage {
        angles_planned: request.angles.len(),
        angles_answered: found.len(),
        angles_failed: run.failed_angles.len(),
        results_seen: merged.results_seen,
        distinct_sources,
        kept_sources: kept.len(),
        filtered_out,
        hosts: counts.hosts,
        independent_origins: counts.independent_origins,
        read_origins: counts.read_origins,
        dated_sources: counts.dated_sources,
        newest_date: counts.newest_date,
        pages_read: counts.pages_read,
        pages_failed: counts.pages_failed,
        pages_with_passages: counts.pages_with_passages,
    };
    answer_run(ctx, &request, &given, Gathered { sources, coverage }, &run)
}

async fn run_searches(
    ctx: &ToolContext,
    request: &ResearchRequest,
    deadlines: Deadlines,
    cancellation: &CancellationToken,
    run: &mut Run,
) -> Result<Vec<(ResearchAngle, Vec<ResearchHit>)>> {
    let mut found = Vec::new();
    for planned in &request.angles {
        if !run.may_continue(ctx, deadlines) {
            break;
        }
        let angle = planned.endpoint;
        let args = request.search.clone();
        let estimate = angle.endpoint().estimated_cost(args.num).get();
        match search_from_args(ctx, angle.endpoint(), args, deadlines.call, cancellation).await {
            Ok(result) => {
                let body = result.structured_content.unwrap_or_default();
                run.charge(&body);
                found.push((angle, projection::research_hits(&body)));
            }
            Err(error) => match run.absorb(error, estimate) {
                Absorbed::Fatal(error) => return Err(error),
                Absorbed::Stopped => {}
                Absorbed::Failed(code) => run.failed_angles.push((angle, code)),
            },
        }
    }
    Ok(found)
}

struct PageRun<'a> {
    ctx: &'a ToolContext,
    request: &'a ResearchRequest,
    kept: &'a [Candidate],
    deadlines: Deadlines,
    cancellation: &'a CancellationToken,
}

type PageTexts = Vec<(usize, String)>;

impl PageRun<'_> {
    async fn read(&self, run: &mut Run) -> Result<Reads> {
        let per_host = self.request.pages_per_host();
        let picked = research::pick_pages(self.kept, usize::from(self.request.max_pages), per_host);
        let mut reads = Reads::new();
        let mut texts = PageTexts::new();
        self.read_wave(&picked, run, &mut reads, &mut texts).await?;
        let failed: Vec<usize> = reads
            .iter()
            .filter(|(_, read)| read.is_none())
            .map(|(index, _)| *index)
            .collect();
        let room = self.backfill_room(run, failed.len());
        let extra = research::backfill(self.kept, &picked, &failed, room, per_host);
        if !extra.is_empty() {
            let before = texts.len();
            self.read_wave(&extra, run, &mut reads, &mut texts).await?;
            run.backfill = Some((extra.len(), texts.len().saturating_sub(before)));
        }
        self.rank(texts, run, &mut reads).await;
        Ok(reads)
    }

    // A replacement read never lifts the page credits past what the plan holds for its reads.
    fn backfill_room(&self, run: &Run, failed: usize) -> usize {
        if failed == 0 || run.stop.is_some() {
            return 0;
        }
        let has_time = self
            .deadlines
            .run
            .is_none_or(|deadline| time_left(deadline) >= MIN_BACKFILL_TIME);
        if !has_time {
            return 0;
        }
        let held = u32::from(self.request.max_pages).saturating_mul(SCRAPE_RESERVATION_CREDITS);
        let room = held.saturating_sub(run.read_credits) / SCRAPE_RESERVATION_CREDITS;
        usize::try_from(room).unwrap_or(0)
    }

    async fn read_wave(
        &self,
        picked: &[usize],
        run: &mut Run,
        reads: &mut Reads,
        texts: &mut PageTexts,
    ) -> Result<()> {
        let before = run.credits;
        for pair in picked.chunks(PAGES_AT_ONCE) {
            if !run.may_continue(self.ctx, self.deadlines) {
                break;
            }
            let outcomes = match pair {
                [first, second] => {
                    let (one, two) = tokio::join!(self.read_one(*first), self.read_one(*second));
                    vec![(*first, one), (*second, two)]
                }
                [only] => vec![(*only, self.read_one(*only).await)],
                _ => Vec::new(),
            };
            for (index, outcome) in outcomes {
                match outcome {
                    Ok(body) => {
                        run.charge(&body);
                        let text = page_text(&body);
                        reads.insert(
                            index,
                            Some(ReadPage {
                                passages: Vec::new(),
                                text_hash: research::text_hash(text),
                                published_on: research::page_day(&body),
                            }),
                        );
                        texts.push((index, text.to_owned()));
                    }
                    Err(error) => match run.absorb(error, SCRAPE_RESERVATION_CREDITS) {
                        Absorbed::Fatal(error) => return Err(error),
                        Absorbed::Stopped => {}
                        Absorbed::Failed(_) => {
                            reads.insert(index, None);
                        }
                    },
                }
            }
        }
        run.read_credits = run
            .read_credits
            .saturating_add(run.credits.saturating_sub(before));
        Ok(())
    }

    async fn rank(&self, texts: PageTexts, run: &mut Run, reads: &mut Reads) {
        if texts.is_empty() {
            return;
        }
        let budget = self
            .deadlines
            .run
            .map_or(PASSAGE_SCORING_BUDGET, |deadline| {
                time_left(deadline).min(PASSAGE_SCORING_BUDGET)
            });
        let pages = Arc::new(texts);
        let shared = Arc::clone(&pages);
        let question: Arc<str> = Arc::from(self.request.question.as_str());
        let judged = crate::passage_model::judged(
            crate::passage_model::research_directory(),
            budget,
            self.cancellation,
            move |judge| {
                shared
                    .iter()
                    .map(|(index, text)| (*index, rank_passages(judge, &question, text)))
                    .collect::<Vec<_>>()
            },
        )
        .await;
        let ranked = match judged {
            Ok(judged) => {
                run.passages_fallback = judged.fallback;
                run.unanswered = judged.unanswered;
                judged.value
            }
            Err(fallback) => {
                run.passages_fallback = Some(fallback);
                pages
                    .iter()
                    .map(|(index, text)| {
                        let ranked = rank_passages(&WordOverlap, &self.request.question, text);
                        (*index, ranked)
                    })
                    .collect()
            }
        };
        for (index, passages) in ranked {
            if let Some(Some(read)) = reads.get_mut(&index) {
                read.passages = passages;
            }
        }
    }

    async fn read_one(&self, index: usize) -> Result<Value> {
        let url = self
            .kept
            .get(index)
            .map(|candidate| candidate.hit.url.clone())
            .ok_or_else(|| Error::Projection("a picked page is not among the sources".into()))?;
        let args = ScrapeArgs {
            url,
            include_markdown: Some(true),
            include_images: Some(false),
            include_links: Some(false),
            include_videos: Some(false),
            max_chars: Some(PAGE_READ_CHARS),
            offset: Some(0),
            fields: Some(Preset::Full),
            result_text: Some(TextMode::Summary),
        };
        let result = scrape(self.ctx, args, self.cancellation).await?;
        Ok(result.structured_content.unwrap_or_default())
    }
}

fn page_text(body: &Value) -> &str {
    body.get("markdown")
        .or_else(|| body.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

struct Gathered {
    sources: Vec<ResearchSource>,
    coverage: ResearchCoverage,
}

fn answer_run(
    ctx: &ToolContext,
    request: &ResearchRequest,
    given: &Map<String, Value>,
    gathered: Gathered,
    run: &Run,
) -> Result<CallToolResult> {
    let Gathered { sources, coverage } = gathered;
    let stopped = run.stop.as_ref().map(Stop::reason);
    let assessment = research::assess(&coverage, request.needs(), stopped.as_deref());
    progress::step(
        Some(PROGRESS_STEPS),
        &format!("assessed: {}", verdict_word(assessment.verdict)),
    );
    let angles = request.endpoints();
    let reads = run.read_access(ctx);
    let unread_url = sources
        .iter()
        .find(|source| source.page == PageState::NotRead)
        .map(|source| source.url.as_str());
    let permits = |tool: &str| sub_call_refusal(ctx, tool).is_none();
    let next_calls = research::next_calls(&NextCallInputs {
        given,
        question: &request.question,
        effort: request.effort,
        angles: &angles,
        max_pages: request.max_pages,
        verdict: assessment.verdict,
        unread_url,
        stop: run.stop.as_ref().map(Stop::kind),
        reads,
        permits: &permits,
    });
    let mut notes = run_notes(request, run, &coverage);
    notes.extend(research::dead_end_note(assessment.verdict, &next_calls));
    let output = ResearchOutput {
        question: text::sanitize(&request.question),
        is_plan_only: false,
        plan: request.plan(),
        sources,
        coverage: Some(coverage),
        assessment: Some(assessment),
        next_calls,
        cost: placeholder_cost(),
        truncated: false,
        notes: Vec::new(),
    };
    let payload = Payload::fitted(shaped(&output)?)?;
    let cost = cost_info(ctx, run.credits, None);
    deliver(
        payload,
        &cost,
        request.mode,
        |delivered| with_clip_note(&notes, delivered),
        |delivered, notes| research_line(delivered, &cost, notes),
    )
}

const fn verdict_word(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Empty => "empty",
        Verdict::Thin => "thin",
        Verdict::Sufficient => "sufficient",
    }
}

fn run_notes(request: &ResearchRequest, run: &Run, coverage: &ResearchCoverage) -> Vec<Note> {
    let mut notes: Vec<Note> = request.routed_note().into_iter().collect();
    notes.extend(run.withheld.notes());
    notes.extend(run.stop.as_ref().map(Stop::note));
    if !run.failed_angles.is_empty() {
        let failed: Vec<String> = run
            .failed_angles
            .iter()
            .map(|(angle, code)| format!("{} ({code})", angle.as_str()))
            .collect();
        notes.push(Note::new(
            note::ANGLE_FAILED,
            format!("a search angle failed: {}", failed.join(", ")),
            "run research again, or call the failed endpoint's own tool to see its error",
        ));
    }
    if let Some(fallback) = &run.passages_fallback {
        notes.push(Note::new(
            note::PASSAGES_BY_WORDS,
            format!(
                "passages were picked by word match: {}",
                text::clean(&fallback.reason(), MESSAGE_CHARS)
            ),
            fallback.next_step(),
        ));
    }
    if run.unanswered > 0 {
        notes.push(Note::new(
            note::PASSAGES_UNANSWERED,
            format!(
                "the passage model found no passage that answers the question on {} of {}",
                run.unanswered,
                counted(coverage.pages_read, "read page", "read pages")
            ),
            "call scrape on a source without passages to read it whole, or ask the question in other words",
        ));
    }
    if coverage.pages_failed > 0 {
        let tried = coverage.pages_failed.saturating_add(coverage.pages_read);
        notes.push(Note::new(
            note::READ_FAILED,
            format!("{} of {tried} page reads failed", coverage.pages_failed),
            "call scrape on a source whose page is failed to see its error, or read another source",
        ));
    }
    if let Some((tried, read)) = run.backfill {
        notes.push(Note::new(
            note::PAGES_BACKFILLED,
            format!(
                "after reads failed, research tried {} from other hosts and read {read}",
                counted(tried, "more page", "more pages")
            ),
            "cite the replacement pages like any other source",
        ));
    }
    notes
}

fn with_clip_note(notes: &[Note], delivered: &Value) -> Vec<Note> {
    let mut found = notes.to_vec();
    if answer_clipped(delivered) {
        found.push(Note::new(
            note::ANSWER_CLIPPED,
            "sources were left out to fit the response limits",
            "pass a lower maxSources, or use fields=minimal",
        ));
    }
    found
}

fn research_line(delivered: &Value, cost: &CostInfo, notes: &[Note]) -> String {
    let verdict = delivered
        .pointer("/assessment/verdict")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let sources = delivered.get("sources").and_then(Value::as_array);
    let count = sources.map_or(0, Vec::len);
    let read = sources.map_or(0, |sources| {
        sources
            .iter()
            .filter(|source| source.get("page").and_then(Value::as_str) == Some("read"))
            .count()
    });
    let mut line = format!(
        "{verdict}: {count} sources, {read} pages read; cost: {} credits ({})",
        cost.credits,
        usd_text(cost.usd)
    );
    line.push_str(&note_clauses(notes));
    let top = sources
        .and_then(|sources| sources.first())
        .and_then(|first| first.get("title"))
        .and_then(Value::as_str);
    if let Some(title) = top {
        line.push_str(&format!(
            "; top: {}",
            text::cap(title, SUMMARY_TITLE_CHARS).0
        ));
    }
    line
}

fn answer_plan(
    ctx: &ToolContext,
    request: &ResearchRequest,
    given: &Map<String, Value>,
    withheld: &Withheld,
) -> Result<CallToolResult> {
    let plan = request.plan();
    let angles: Vec<&str> = plan
        .angles
        .iter()
        .map(|angle| angle.endpoint.as_str())
        .collect();
    let head = format!(
        "plan: {}; up to {} page reads; usually {} credits, holding up to {}; cost: 0 credits",
        angles.join(", "),
        plan.max_pages,
        plan.usual_credits,
        plan.reserved_credits
    );
    let next_calls = vec![research::plan_call(given, &plan)];
    let output = ResearchOutput {
        question: text::sanitize(&request.question),
        is_plan_only: true,
        plan,
        sources: Vec::new(),
        coverage: None,
        assessment: None,
        next_calls,
        cost: placeholder_cost(),
        truncated: false,
        notes: Vec::new(),
    };
    let mut notes: Vec<Note> = request.routed_note().into_iter().collect();
    notes.extend(withheld.notes());
    let payload = Payload::fitted(shaped(&output)?)?;
    let cost = cost_info(ctx, 0, None);
    deliver(
        payload,
        &cost,
        request.mode,
        |_| notes.clone(),
        |_, notes| head + &note_clauses(notes),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    const QUESTION: &str = "how does transformer attention work";

    fn page_for(url: &str) -> String {
        format!(
            "# Attention\n\nTransformer attention lets each token weigh every other token when the model builds its representation, as {url} explains.\n\nCookie settings and privacy choices for this site are stored on your device."
        )
    }

    fn scraped(request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let url = body["url"].as_str().unwrap_or_default();
        ResponseTemplate::new(200).set_body_json(json!({"markdown": page_for(url), "credits": 2}))
    }

    fn context(label: &str, base_url: &str, profile: &str) -> (ToolContext, ScratchDir) {
        let scratch = ScratchDir::new(label);
        std::fs::write(scratch.profile(), profile).expect("profile");
        let settings = settings_in(&scratch, &[("SERPER_API_KEY", "test-key")], |overrides| {
            crate::config::Overrides {
                cache_ttl_secs: Some(0),
                ..overrides
            }
        });
        let ctx = ToolContext::with_base_url(settings, base_url).expect("context");
        (ctx, scratch)
    }

    fn organic() -> Value {
        let result = |position: u32, host: &str| {
            json!({
                "title": format!("Transformer attention on {host}"),
                "link": format!("https://{host}/attention"),
                "snippet": "How transformer attention works",
                "position": position
            })
        };
        json!({"organic": [
            result(1, "alpha.example"),
            result(2, "beta.example"),
            result(3, "gamma.example"),
            result(4, "delta.example")
        ]})
    }

    async fn upstream(news_status: u16) -> MockServer {
        upstream_with(news_status, organic(), scraped).await
    }

    async fn upstream_with(
        news_status: u16,
        results: Value,
        pages: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
    ) -> MockServer {
        let server = MockServer::start().await;
        let answers = [
            ("/search", 200, results),
            ("/news", news_status, json!({"news": []})),
        ];
        for (route, status, body) in answers {
            Mock::given(method("POST"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/"))
            .respond_with(pages)
            .mount(&server)
            .await;
        server
    }

    fn organic_on(urls: &[&str]) -> Value {
        let results: Vec<Value> = urls
            .iter()
            .enumerate()
            .map(|(position, url)| {
                json!({
                    "title": format!("Transformer attention on {url}"),
                    "link": url,
                    "snippet": "How transformer attention works",
                    "date": "3 days ago",
                    "position": position + 1
                })
            })
            .collect();
        json!({"organic": results})
    }

    async fn run_research(ctx: &ToolContext, arguments: Value) -> Value {
        let arguments = arguments.as_object().cloned().expect("object");
        let cancellation = CancellationToken::new();
        let result = super::super::call(ctx, "research", Some(&arguments), &cancellation).await;
        serde_json::to_value(&result).expect("json")
    }

    fn ledger_tools(ctx: &ToolContext) -> Vec<String> {
        std::fs::read_to_string(ctx.ledger.path())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("row"))
            .filter_map(|row| row["tool"].as_str().map(str::to_owned))
            .collect()
    }

    fn ledger_credits(ctx: &ToolContext) -> Vec<u64> {
        std::fs::read_to_string(ctx.ledger.path())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("row"))
            .map(|row| {
                row["credits_actual"]
                    .as_u64()
                    .or_else(|| row["credits_estimated"].as_u64())
                    .expect("credits")
            })
            .collect()
    }

    async fn answering(routes: &[(&str, u16)]) -> MockServer {
        let server = MockServer::start().await;
        for (route, status) in routes {
            let body = if *route == "/search" {
                organic()
            } else {
                json!({"news": []})
            };
            Mock::given(method("POST"))
                .and(path(*route))
                .respond_with(ResponseTemplate::new(*status).set_body_json(body))
                .mount(&server)
                .await;
        }
        server
    }

    fn note_codes(body: &Value) -> Vec<&str> {
        body["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|note| note["code"].as_str())
            .collect()
    }

    async fn page_reads(server: &MockServer) -> usize {
        let requests = server.received_requests().await.expect("recording");
        requests
            .iter()
            .filter(|request| request.url.path() == "/")
            .count()
    }

    #[tokio::test]
    async fn research_plans_reads_pages_and_cites_numbered_sources() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context("research-run", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["plan"]["effort"], "quick");
        assert_eq!(body["plan"]["angles"][0]["endpoint"], "search");
        let sources = body["sources"].as_array().expect("sources");
        let ids: Vec<&str> = sources
            .iter()
            .filter_map(|source| source["id"].as_str())
            .collect();
        assert_eq!(ids, ["S1", "S2", "S3", "S4"]);
        let first = &sources[0];
        assert_eq!(first["page"], "read");
        assert_eq!(first["endpoint"], "search");
        assert_eq!(first["url"], "https://alpha.example/attention");
        let passages = first["passages"].as_array().expect("passages");
        assert!(!passages.is_empty() && passages.len() <= 3, "{first}");
        let passage = passages[0].as_str().expect("a passage");
        assert!(
            passage.starts_with("Transformer attention lets"),
            "{passage}"
        );
        assert_eq!(sources[3]["page"], "notRead");
        assert_eq!(body["assessment"]["verdict"], "sufficient", "{body}");
        assert_eq!(body["coverage"]["pagesRead"], 3);
        assert_eq!(body["cost"]["credits"], 7);
        assert!(note_codes(body).contains(&"routed"), "{body}");
        assert_eq!(page_reads(&server).await, 3);
        let tools = ledger_tools(&ctx);
        assert_eq!(tools.len(), 4, "one ledger row per sub-call: {tools:?}");
        assert_eq!(tools.iter().filter(|tool| *tool == "search").count(), 1);
        assert_eq!(tools.iter().filter(|tool| *tool == "scrape").count(), 3);
        let totals = ctx.ledger.totals().expect("totals");
        assert_eq!(totals.credits, 7);
        assert_eq!(ctx.ledger.pending(), 0);
        let text = value["content"][0]["text"].as_str().expect("summary");
        assert!(
            text.starts_with("sufficient: 4 sources, 3 pages read; cost: 7 credits"),
            "{text}"
        );
        assert!(
            text.contains("; the search endpoint leads the plan"),
            "{text}"
        );
        assert!(
            text.ends_with("; top: Transformer attention on alpha.example"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn without_the_passage_model_research_picks_passages_by_words_and_says_so() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context("research-words", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        assert!(note_codes(body).contains(&"passages_by_words"), "{body}");
        let passage = body["sources"][0]["passages"][0]
            .as_str()
            .expect("a passage");
        assert!(
            passage.starts_with("Transformer attention lets"),
            "{passage}"
        );
        let text = value["content"][0]["text"].as_str().expect("summary");
        assert!(
            text.contains(
                "; passages were picked by word match: the passage model is not installed: run ownserp passage-model sync"
            ),
            "{text}"
        );
    }

    #[tokio::test]
    async fn research_that_reads_no_page_adds_no_passage_note() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context(
            "research-no-pages",
            &server.uri(),
            "per_call_credit_ceiling = 5\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        let body = &value["structuredContent"];
        assert_eq!(body["coverage"]["pagesRead"], 0, "{body}");
        assert!(!note_codes(body).contains(&"passages_by_words"), "{body}");
    }

    #[tokio::test]
    async fn a_sub_call_above_the_ceiling_stops_the_run_and_keeps_what_was_gathered() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context(
            "research-ceiling",
            &server.uri(),
            "per_call_credit_ceiling = 5\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        let sources = body["sources"].as_array().expect("sources");
        assert_eq!(sources.len(), 4);
        assert!(sources.iter().all(|source| source["page"] == "notRead"));
        assert!(note_codes(body).contains(&"research_stopped"), "{body}");
        assert!(body.to_string().contains("per-call ceiling"), "{body}");
        assert_eq!(body["assessment"]["verdict"], "thin");
        assert_eq!(body["nextCalls"][0]["tool"], "usage");
        assert_eq!(body["cost"]["credits"], 1);
        assert_eq!(page_reads(&server).await, 0);
        assert_eq!(ledger_tools(&ctx), ["search"]);
        assert_eq!(ctx.ledger.pending(), 0);
        let text = value["content"][0]["text"].as_str().expect("summary");
        assert!(text.contains("; research stopped early"), "{text}");
    }

    #[tokio::test]
    async fn a_spent_session_budget_stops_after_the_reads_it_could_hold() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context(
            "research-budget",
            &server.uri(),
            "session_budget_credits = 12\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["coverage"]["pagesRead"], 1, "{body}");
        assert!(note_codes(body).contains(&"research_stopped"), "{body}");
        assert_eq!(body["cost"]["credits"], 3);
        assert_eq!(page_reads(&server).await, 1);
        assert_eq!(ledger_tools(&ctx).len(), 2);
        assert_eq!(ctx.ledger.totals().expect("totals").credits, 3);
        assert_eq!(ctx.ledger.pending(), 0);
    }

    #[tokio::test]
    async fn plan_only_spends_nothing_and_states_the_estimate() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(0)
            .mount(&server)
            .await;
        let (ctx, _scratch) = context("research-plan", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "isPlanOnly": true})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["isPlanOnly"], true);
        assert_eq!(body["plan"]["angles"].as_array().map(Vec::len), Some(2));
        assert_eq!(body["plan"]["usualCredits"], 14);
        assert_eq!(body["plan"]["reservedCredits"], 62);
        assert_eq!(body["cost"]["credits"], 0);
        assert!(body.get("sources").is_none());
        assert_eq!(body["nextCalls"][0]["tool"], "research");
        let rerun = &body["nextCalls"][0]["arguments"];
        assert_eq!(rerun, &json!({"question": QUESTION}));
        let requests = server.received_requests().await.expect("recording");
        assert!(requests.is_empty(), "{requests:?}");
        let totals = ctx.ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (0, 0));
        let text = value["content"][0]["text"].as_str().expect("summary");
        assert!(
            text.starts_with("plan: search, news; up to 6 page reads; usually 14 credits"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_failed_angle_is_named_and_the_other_angles_are_kept() {
        let server = upstream(500).await;
        let (ctx, _scratch) = context("research-angle", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        assert!(note_codes(body).contains(&"angle_failed"), "{body}");
        assert_eq!(body["coverage"]["anglesFailed"], 1);
        assert_eq!(body["assessment"]["verdict"], "thin");
        assert_eq!(body["sources"].as_array().map(Vec::len), Some(4));
    }

    #[tokio::test]
    async fn a_billed_failure_outranks_an_earlier_unbilled_one_in_the_returned_error() {
        let server = answering(&[("/search", 503), ("/news", 502)]).await;
        let (ctx, _scratch) = context("research-billed-error", &server.uri(), "");
        let arguments = json!({"question": QUESTION, "angles": ["search", "news"]});
        let value = run_research(&ctx, arguments).await;
        assert_eq!(value["isError"], Value::Bool(true), "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["code"], "ownserp.upstream_failed", "{body}");
        assert_eq!(body["upstreamStatus"], 502, "{body}");
        let calls = body["nextCalls"].as_array().expect("nextCalls");
        assert!(
            calls.iter().all(|call| call.get("afterSecs").is_none()),
            "{body}"
        );
        assert_eq!(calls[0]["tool"], "usage", "{body}");
    }

    #[tokio::test]
    async fn a_billed_failed_angle_counts_in_the_research_cost_as_in_the_ledger() {
        let server = answering(&[("/search", 200), ("/news", 502)]).await;
        let (ctx, _scratch) = context("research-billed-cost", &server.uri(), "");
        let arguments = json!({"question": QUESTION, "angles": ["search", "news"], "maxPages": 0});
        let value = run_research(&ctx, arguments).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        let rows = ledger_credits(&ctx);
        assert_eq!(rows.len(), 2, "{rows:?}");
        let spent: u64 = rows.iter().sum();
        assert_eq!(spent, 2);
        assert_eq!(body["cost"]["credits"], spent, "{body}");
        assert_eq!(ctx.ledger.totals().expect("totals").credits, spent);
    }

    #[tokio::test]
    async fn a_search_tool_or_scrape_left_out_of_allowed_tools_is_skipped_with_a_note() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context(
            "research-allowed",
            &server.uri(),
            "allowed_tools = [\"research\", \"search\"]\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        let angles = body["plan"]["angles"].as_array().expect("angles");
        assert_eq!(angles.len(), 1, "{body}");
        assert_eq!(angles[0]["endpoint"], "search");
        let codes = note_codes(body);
        assert!(codes.contains(&"angles_not_allowed"), "{body}");
        assert!(codes.contains(&"reads_not_allowed"), "{body}");
        assert_eq!(body["coverage"]["pagesRead"], 0, "{body}");
        assert_eq!(page_reads(&server).await, 0);
        assert_eq!(ledger_tools(&ctx), ["search"]);
        assert_eq!(body["cost"]["credits"], 1);
        let rerun = body["nextCalls"].as_array().expect("nextCalls");
        assert!(rerun.iter().all(|call| call["tool"] != "scrape"), "{body}");
    }

    #[tokio::test]
    async fn research_with_no_allowed_angle_gets_the_error_the_search_tool_would() {
        let server = MockServer::start().await;
        let (ctx, _scratch) = context(
            "research-no-angle",
            &server.uri(),
            "allowed_tools = [\"research\", \"search\"]\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION, "angles": ["news"]})).await;
        assert_eq!(value["isError"], Value::Bool(true), "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["code"], "ownserp.tool_disabled", "{body}");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("news")),
            "{body}"
        );
        let requests = server.received_requests().await.expect("recording");
        assert!(requests.is_empty(), "{requests:?}");
    }

    #[test]
    fn the_caller_hold_covers_every_routed_research_plan() {
        let questions = [
            "latest news on tides",
            "papers on tides",
            "tides prior art",
            "tides",
        ];
        for question in questions {
            for effort in ["quick", "standard", "deep"] {
                let arguments = json!({"question": question, "effort": effort});
                let args: ResearchArgs = serde_json::from_value(arguments.clone()).expect("args");
                let plan = ResearchRequest::new(&args).expect("request").plan();
                let held =
                    crate::caller_policy::worst_hold("research", arguments.as_object(), true);
                assert!(
                    held >= u64::from(plan.reserved_credits),
                    "{question} {effort}"
                );
            }
        }
    }

    #[tokio::test]
    async fn research_returns_the_error_when_no_search_answered() {
        let server = upstream(500).await;
        let (ctx, _scratch) = context("research-failed", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "angles": ["news"]})).await;
        assert_eq!(value["isError"], Value::Bool(true), "{value}");
        assert_eq!(
            value["structuredContent"]["code"],
            "ownserp.upstream_failed"
        );
        assert_eq!(page_reads(&server).await, 0);
    }
    #[tokio::test]
    async fn research_reports_progress_at_plan_search_read_and_assess() {
        use std::sync::Mutex;

        use crate::tools::progress::{Progress, ProgressSink, reporting};

        let server = upstream(200).await;
        let (ctx, _scratch) = context("research-progress", &server.uri(), "");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let sink: ProgressSink = Arc::new(move |position, total, message: &str| {
            recorder
                .lock()
                .expect("lock")
                .push((position, total, message.to_owned()));
        });
        let arguments = json!({"question": QUESTION, "effort": "quick"});
        let value = reporting(Progress::reporting_to(sink), run_research(&ctx, arguments)).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let seen = seen.lock().expect("lock").clone();
        let messages: Vec<&str> = seen.iter().map(|step| step.2.as_str()).collect();
        assert_eq!(
            messages,
            [
                "planned 1 search angle and up to 3 page reads",
                "searched: 1 of 1 angle answered",
                "read 3 pages",
                "assessed: sufficient",
            ]
        );
        assert!(seen.iter().all(|step| step.1 == Some(4.0)), "{seen:?}");
        assert_eq!(seen.last().map(|step| step.0), Some(4.0));
    }

    #[tokio::test]
    async fn copies_of_one_page_are_mirrors_and_count_once() {
        let same = |_: &Request| {
            ResponseTemplate::new(200)
                .set_body_json(json!({"markdown": page_for("one place"), "credits": 2}))
        };
        let server = upstream_with(200, organic(), same).await;
        let (ctx, _scratch) = context("research-mirrors", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        let body = &value["structuredContent"];
        assert_eq!(body["sources"][0].get("mirrorOf"), None, "{body}");
        assert_eq!(body["sources"][1]["mirrorOf"], "S1", "{body}");
        assert_eq!(body["sources"][2]["mirrorOf"], "S1", "{body}");
        assert_eq!(body["coverage"]["pagesRead"], 3);
        assert_eq!(body["coverage"]["readOrigins"], 1);
        assert_eq!(body["coverage"]["pagesWithPassages"], 1);
        assert_eq!(body["assessment"]["verdict"], "thin");
    }

    #[tokio::test]
    async fn hosts_of_one_registrable_domain_are_one_origin() {
        let urls = [
            "https://docs.python.org/attention",
            "https://wiki.python.org/attention",
            "https://python.org/attention",
        ];
        let server = upstream_with(200, organic_on(&urls), scraped).await;
        let (ctx, _scratch) = context("research-origins", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        let body = &value["structuredContent"];
        assert_eq!(body["coverage"]["hosts"], 3, "{body}");
        assert_eq!(body["coverage"]["independentOrigins"], 1, "{body}");
        assert_eq!(body["coverage"]["readOrigins"], 1, "{body}");
        assert_eq!(body["assessment"]["verdict"], "thin");
        let reason = body["assessment"]["reasons"][0]
            .as_str()
            .unwrap_or_default();
        assert!(
            reason.contains("3 hosts share a registrable domain"),
            "{reason}"
        );
    }

    #[tokio::test]
    async fn a_run_within_one_named_site_reads_enough_of_it_to_be_sufficient() {
        let urls = [
            "https://docs.rs/a/attention",
            "https://docs.rs/b/attention",
            "https://docs.rs/c/attention",
            "https://docs.rs/d/attention",
        ];
        let server = upstream_with(200, organic_on(&urls), scraped).await;
        let (ctx, _scratch) = context("research-sites", &server.uri(), "");
        let arguments = json!({"question": QUESTION, "effort": "quick", "sites": ["docs.rs"]});
        let value = run_research(&ctx, arguments).await;
        let body = &value["structuredContent"];
        assert_eq!(body["coverage"]["pagesRead"], 3, "{body}");
        assert_eq!(body["assessment"]["verdict"], "sufficient", "{body}");
    }

    #[tokio::test]
    async fn a_failed_read_is_replaced_from_another_host_within_the_held_credits() {
        let gone_on_alpha = |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
            if body["url"].as_str().unwrap_or_default().contains("alpha") {
                return ResponseTemplate::new(404).set_body_json(json!({"message": "gone"}));
            }
            scraped(request)
        };
        let server = upstream_with(200, organic(), gone_on_alpha).await;
        let (ctx, _scratch) = context("research-backfill", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        assert_eq!(value["isError"], Value::Bool(false), "{value}");
        let body = &value["structuredContent"];
        assert_eq!(body["sources"][0]["page"], "failed", "{body}");
        assert_eq!(body["sources"][3]["page"], "read", "{body}");
        assert_eq!(body["coverage"]["pagesRead"], 3, "{body}");
        assert!(note_codes(body).contains(&"pages_backfilled"), "{body}");
        let spent = body["cost"]["credits"].as_u64().expect("credits");
        let held = body["plan"]["reservedCredits"].as_u64().expect("held");
        assert!(spent <= held, "{spent} {held}");
    }

    #[tokio::test]
    async fn sources_carry_the_page_date_before_the_search_date() {
        let dated_beta = |request: &Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
            let url = body["url"].as_str().unwrap_or_default();
            let mut page = json!({"markdown": page_for(url), "credits": 2});
            if url.contains("beta") {
                page["jsonld"] = json!({"datePublished": "2025-12-24T09:00:00Z"});
            }
            ResponseTemplate::new(200).set_body_json(page)
        };
        let urls = [
            "https://alpha.example/attention",
            "https://beta.example/attention",
            "https://gamma.example/attention",
        ];
        let server = upstream_with(200, organic_on(&urls), dated_beta).await;
        let (ctx, _scratch) = context("research-dates", &server.uri(), "");
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        let body = &value["structuredContent"];
        let sources = body["sources"].as_array().expect("sources");
        assert_eq!(sources[1]["publishedAt"], "2025-12-24", "{body}");
        assert_eq!(sources[1]["dateSource"], "page", "{body}");
        assert_eq!(sources[0]["dateSource"], "search", "{body}");
        let searched = sources[0]["publishedAt"].as_str().expect("a day");
        assert_eq!(searched.len(), 10, "{searched}");
        assert_eq!(body["coverage"]["newestDate"], searched, "{body}");
    }

    #[tokio::test]
    async fn a_ceiling_below_a_read_offers_research_without_reads_and_never_scrape() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context(
            "research-ceiling-next",
            &server.uri(),
            "per_call_credit_ceiling = 5\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        let body = &value["structuredContent"];
        let calls = body["nextCalls"].as_array().expect("nextCalls");
        assert!(calls.iter().all(|call| call["tool"] != "scrape"), "{body}");
        assert!(
            calls
                .iter()
                .any(|call| call["tool"] == "research" && call["arguments"]["maxPages"] == 0),
            "{body}"
        );
    }

    #[tokio::test]
    async fn next_calls_leave_out_a_tool_the_caller_may_not_call() {
        let server = upstream(200).await;
        let (ctx, _scratch) = context(
            "research-next-allowed",
            &server.uri(),
            "session_budget_credits = 12\nallowed_tools = [\"research\", \"search\", \"scrape\"]\n",
        );
        let value = run_research(&ctx, json!({"question": QUESTION, "effort": "quick"})).await;
        let body = &value["structuredContent"];
        assert!(note_codes(body).contains(&"research_stopped"), "{body}");
        let calls = body["nextCalls"].as_array().expect("nextCalls");
        assert!(calls.iter().all(|call| call["tool"] != "usage"), "{body}");
    }
}
