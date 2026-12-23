mod dates;
mod passages;
mod routing;
mod sources;
mod verdict;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

pub(crate) use dates::page_day;
pub(crate) use passages::{WordOverlap, rank_passages};
pub(crate) use sources::{
    Candidate, keep_related, merge, pick_pages, redirects_to_read, replacement_picks,
    with_addresses,
};
pub(crate) use verdict::{NextCallInputs, assess, dead_end_note, next_calls, plan_call};

use crate::cost::{Endpoint, research_credits};
use crate::error::{Error, Result};
use crate::response::{
    DateSource, Note, PageState, PlannedAngle, ResearchPlan, ResearchSource, note,
};
use crate::tools::args::{
    PresentedArgs, RESEARCH_RESULT_COUNT, ResearchAngle, ResearchArgs, ResearchEffort, SearchArgs,
};
use crate::types::{Preset, TextMode};

#[derive(Debug, Clone)]
pub(crate) struct ResearchRequest {
    pub(crate) question: String,
    pub(crate) effort: ResearchEffort,
    pub(crate) angles: Vec<PlannedAngle>,
    pub(crate) search: SearchArgs,
    pub(crate) max_pages: u8,
    pub(crate) max_sources: u8,
    pub(crate) needs_dates: bool,
    pub(crate) is_plan_only: bool,
    pub(crate) preset: Preset,
    pub(crate) mode: TextMode,
    named_origins: usize,
    route: Option<routing::Route>,
}

impl ResearchRequest {
    pub(crate) fn new(args: &ResearchArgs) -> Result<Self> {
        let question = args.question()?;
        let effort = args.effort();
        let (angles, route) = match args.asked_angles()? {
            Some(asked) => (
                asked
                    .into_iter()
                    .map(|endpoint| PlannedAngle {
                        endpoint,
                        reason: "the angles argument names it".to_owned(),
                    })
                    .collect(),
                None,
            ),
            None => {
                let route = routing::route(&question);
                (planned_angles(route, effort.angle_count()), Some(route))
            }
        };
        let search = args.search_args();
        for angle in &angles {
            search.body(angle.endpoint.endpoint(), None)?;
        }
        let max_sources = args.source_count()?;
        let named_origins = args
            .sites
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|site| sources::origin_of(site))
            .collect::<BTreeSet<String>>()
            .len();
        Ok(Self {
            question,
            effort,
            angles,
            search,
            max_pages: args.page_reads()?.min(max_sources),
            max_sources,
            needs_dates: args.needs_dates(),
            is_plan_only: args.is_plan_only.unwrap_or(false),
            preset: args.preset(),
            mode: args.text_mode(),
            named_origins,
            route,
        })
    }

    // Named sites lift the per-host cap, so a run within one site can read enough of it.
    pub(crate) fn redirects_to_read(&self, kept: &[Candidate]) -> Vec<usize> {
        redirects_to_read(kept, usize::from(self.max_pages), self.pages_per_host())
    }

    pub(crate) fn pages_per_host(&self) -> usize {
        if self.named_origins > 0 {
            usize::from(self.max_pages).max(sources::PAGES_PER_HOST)
        } else {
            sources::PAGES_PER_HOST
        }
    }

    pub(crate) fn needs(&self) -> verdict::Needs {
        let origins = match self.named_origins {
            0 => verdict::MIN_ORIGINS,
            named => named.min(verdict::MIN_ORIGINS),
        };
        verdict::Needs {
            page_budget: self.max_pages,
            origins,
            needs_dates: self.needs_dates,
        }
    }

    pub(crate) fn run_deadline(&self, call_deadline: Option<Instant>) -> Option<Instant> {
        let own = Instant::now().checked_add(Duration::from_secs(effort_secs(self.effort)));
        match (own, call_deadline) {
            (Some(own), Some(call)) => Some(own.min(call)),
            (own, call) => own.or(call),
        }
    }

    pub(crate) fn drop_angles(
        &mut self,
        refusal: impl Fn(ResearchAngle) -> Option<Error>,
    ) -> Result<Vec<ResearchAngle>> {
        let mut dropped = Vec::new();
        let mut first_refusal = None;
        self.angles
            .retain(|planned| match refusal(planned.endpoint) {
                Some(error) => {
                    if first_refusal.is_none() {
                        first_refusal = Some(error);
                    }
                    dropped.push(planned.endpoint);
                    false
                }
                None => true,
            });
        match first_refusal {
            Some(error) if self.angles.is_empty() => Err(error),
            _ => Ok(dropped),
        }
    }

    pub(crate) fn endpoints(&self) -> Vec<ResearchAngle> {
        self.angles.iter().map(|angle| angle.endpoint).collect()
    }

    pub(crate) fn plan(&self) -> ResearchPlan {
        let searches: Vec<Endpoint> = self
            .angles
            .iter()
            .map(|angle| angle.endpoint.endpoint())
            .collect();
        let (usual, reserved) = research_credits(&searches, RESEARCH_RESULT_COUNT, self.max_pages);
        ResearchPlan {
            effort: self.effort,
            angles: self.angles.clone(),
            results_per_angle: RESEARCH_RESULT_COUNT,
            max_pages: self.max_pages,
            max_sources: self.max_sources,
            usual_credits: usual,
            reserved_credits: reserved,
        }
    }

    pub(crate) fn routed_note(&self) -> Option<Note> {
        let leads = |route: &routing::Route| {
            self.angles
                .first()
                .is_some_and(|planned| planned.endpoint == route.angle)
        };
        self.route.filter(leads).map(|route| {
            Note::new(
                note::ROUTED,
                format!(
                    "the {} endpoint leads the plan because {}",
                    route.angle.as_str(),
                    route.reason()
                ),
                "pass angles, such as [\"search\", \"news\"], to choose the endpoints yourself",
            )
        })
    }
}

fn planned_angles(route: routing::Route, count: usize) -> Vec<PlannedAngle> {
    let order = match route.angle {
        ResearchAngle::Search => [
            ResearchAngle::Search,
            ResearchAngle::News,
            ResearchAngle::Scholar,
        ],
        ResearchAngle::News => [
            ResearchAngle::News,
            ResearchAngle::Search,
            ResearchAngle::Scholar,
        ],
        ResearchAngle::Scholar => [
            ResearchAngle::Scholar,
            ResearchAngle::Search,
            ResearchAngle::News,
        ],
        ResearchAngle::Patents => [
            ResearchAngle::Patents,
            ResearchAngle::Search,
            ResearchAngle::Scholar,
        ],
        ResearchAngle::Videos => [
            ResearchAngle::Videos,
            ResearchAngle::Search,
            ResearchAngle::News,
        ],
    };
    order
        .into_iter()
        .take(count)
        .enumerate()
        .map(|(position, endpoint)| PlannedAngle {
            endpoint,
            reason: if position == 0 {
                route.reason()
            } else {
                widening_reason(endpoint).to_owned()
            },
        })
        .collect()
}

const fn effort_secs(effort: ResearchEffort) -> u64 {
    match effort {
        ResearchEffort::Quick => 45,
        ResearchEffort::Standard => 90,
        ResearchEffort::Deep => 150,
    }
}

const fn widening_reason(angle: ResearchAngle) -> &'static str {
    match angle {
        ResearchAngle::Search => "the effort adds general web pages",
        ResearchAngle::News => "the effort adds dated news stories",
        ResearchAngle::Scholar => "the effort adds papers and their citations",
        ResearchAngle::Patents => "the effort adds patent records",
        ResearchAngle::Videos => "the effort adds talks and tutorials",
    }
}

/// A page research read: its ranked passages, a hash of its text, and the day it names as published.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReadPage {
    pub(crate) passages: Vec<String>,
    pub(crate) text_hash: Option<String>,
    pub(crate) published_on: Option<String>,
}

/// Each picked page by its source index; None marks a read that failed.
pub(crate) type Reads = BTreeMap<usize, Option<ReadPage>>;

pub(crate) fn text_hash(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    (!words.is_empty()).then(|| hex::encode(Sha256::digest(words.join(" ").to_lowercase())))
}

/// What the sources add to the coverage.
#[derive(Debug, Default)]
pub(crate) struct SourceCounts {
    pub(crate) hosts: usize,
    pub(crate) independent_origins: usize,
    pub(crate) read_origins: usize,
    pub(crate) dated_sources: usize,
    pub(crate) newest_date: Option<String>,
    pub(crate) pages_read: usize,
    pub(crate) pages_failed: usize,
    pub(crate) pages_with_passages: usize,
}

#[derive(Debug, Default)]
struct Tally {
    counts: SourceCounts,
    origins: BTreeSet<String>,
    read_origins: BTreeSet<String>,
    first_by_hash: BTreeMap<String, (String, String)>,
}

impl Tally {
    // A page whose text matches an earlier read is a mirror of it and takes that read's origin.
    fn mirror(&mut self, id: &str, origin: &mut String, page: Option<&ReadPage>) -> Option<String> {
        let hash = page?.text_hash.clone()?;
        match self.first_by_hash.get(&hash) {
            Some((first_id, first_origin)) => {
                origin.clone_from(first_origin);
                Some(first_id.clone())
            }
            None => {
                self.first_by_hash
                    .insert(hash, (id.to_owned(), origin.clone()));
                None
            }
        }
    }

    fn count(&mut self, source: &ResearchSource, origin: String, was_dated: bool) {
        let counts = &mut self.counts;
        match source.page {
            PageState::Read => {
                counts.pages_read = counts.pages_read.saturating_add(1);
                if source.mirror_of.is_none() {
                    self.read_origins.insert(origin.clone());
                    if !source.passages.is_empty() {
                        counts.pages_with_passages = counts.pages_with_passages.saturating_add(1);
                    }
                }
            }
            PageState::Failed => counts.pages_failed = counts.pages_failed.saturating_add(1),
            PageState::NotRead => {}
        }
        if was_dated {
            counts.dated_sources = counts.dated_sources.saturating_add(1);
        }
        if source.published_at > counts.newest_date {
            counts.newest_date.clone_from(&source.published_at);
        }
        if !origin.is_empty() {
            self.origins.insert(origin);
        }
    }

    fn finish(self, kept: &[Candidate]) -> SourceCounts {
        SourceCounts {
            hosts: sources::host_count(kept),
            independent_origins: self.origins.len(),
            read_origins: self.read_origins.len(),
            ..self.counts
        }
    }
}

pub(crate) fn sources(
    kept: &[Candidate],
    mut reads: Reads,
    preset: Preset,
    now_unix: u64,
) -> (Vec<ResearchSource>, SourceCounts) {
    let is_minimal = preset == Preset::Minimal;
    let mut tally = Tally::default();
    let mut built = Vec::with_capacity(kept.len());
    for (index, candidate) in kept.iter().enumerate() {
        let id = format!("S{}", index.saturating_add(1));
        let (page, read) = match reads.remove(&index) {
            Some(Some(read)) => (PageState::Read, Some(read)),
            Some(None) => (PageState::Failed, None),
            None => (PageState::NotRead, None),
        };
        let mut origin = sources::origin_of(&sources::host_of(&candidate.hit.url));
        let mirror_of = tally.mirror(&id, &mut origin, read.as_ref());
        let (published_at, date_source) = published(candidate, read.as_ref(), now_unix);
        let mut passages = read.map(|read| read.passages).unwrap_or_default();
        if is_minimal {
            passages.truncate(1);
        }
        let source = ResearchSource {
            id,
            url: candidate.hit.url.clone(),
            title: candidate.hit.title.clone(),
            endpoint: candidate.angle,
            date: candidate.hit.date.clone().filter(|_| !is_minimal),
            published_at,
            date_source: date_source.filter(|_| !is_minimal),
            snippet: candidate.hit.snippet.clone().filter(|_| !is_minimal),
            page,
            mirror_of,
            passages,
            found_by: (preset == Preset::Full).then(|| candidate.found_by.clone()),
        };
        let was_dated = source.published_at.is_some() || candidate.hit.date.is_some();
        tally.count(&source, origin, was_dated);
        built.push(source);
    }
    (built, tally.finish(kept))
}

fn published(
    candidate: &Candidate,
    read: Option<&ReadPage>,
    now_unix: u64,
) -> (Option<String>, Option<DateSource>) {
    if let Some(day) = read.and_then(|read| read.published_on.clone()) {
        return (Some(day), Some(DateSource::Page));
    }
    candidate
        .hit
        .date
        .as_deref()
        .and_then(|date| dates::search_day(date, now_unix))
        .map_or((None, None), |day| (Some(day), Some(DateSource::Search)))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::projection::ResearchHit;

    fn attempt(arguments: Value) -> Result<ResearchRequest> {
        let args: ResearchArgs = serde_json::from_value(arguments).expect("arguments parse");
        ResearchRequest::new(&args)
    }

    fn request(arguments: Value) -> ResearchRequest {
        attempt(arguments).expect("a valid request")
    }

    fn endpoints(request: &ResearchRequest) -> Vec<&'static str> {
        request
            .angles
            .iter()
            .map(|angle| angle.endpoint.as_str())
            .collect()
    }

    #[test]
    fn the_effort_sets_the_angles_and_page_reads_and_the_route_leads() {
        let quick = request(json!({"question": "recent papers on attention", "effort": "quick"}));
        assert_eq!(endpoints(&quick), ["scholar"]);
        assert_eq!(quick.max_pages, 3);
        let standard = request(json!({"question": "how tides work"}));
        assert_eq!(endpoints(&standard), ["search", "news"]);
        assert_eq!(standard.max_pages, 6);
        let deep = request(json!({"question": "battery patent", "effort": "deep"}));
        assert_eq!(endpoints(&deep), ["patents", "search", "scholar"]);
        assert_eq!(deep.max_pages, 10);
        let note = deep.routed_note().expect("a routed note");
        assert_eq!(note.code, "routed");
        let expected = "the patents endpoint leads the plan because the question says \"patent\"";
        assert!(note.message.contains(expected), "{}", note.message);
        assert!(note.next_step.contains("angles"));
    }

    #[test]
    fn named_angles_replace_the_route_and_carry_no_routed_note() {
        let named = request(json!({
            "question": "recent papers on attention",
            "angles": ["videos", "news"],
            "maxPages": 0
        }));
        assert_eq!(endpoints(&named), ["videos", "news"]);
        assert_eq!(named.max_pages, 0);
        assert!(named.routed_note().is_none());
    }

    #[test]
    fn the_plan_states_the_usual_and_the_reserved_credits() {
        let plan = request(json!({"question": "how tides work"})).plan();
        assert_eq!(plan.usual_credits, 2 + 6 * 2);
        assert_eq!(plan.reserved_credits, 2 + 6 * 10);
        assert_eq!(plan.results_per_angle, 20);
        let capped = request(json!({"question": "tides", "maxSources": 2}));
        assert_eq!(
            capped.max_pages, 2,
            "no more pages are read than sources are kept"
        );
    }

    #[test]
    fn bad_research_arguments_are_refused_before_any_call() {
        let every_angle = json!(["search", "news", "scholar", "patents", "videos"]);
        for arguments in [
            json!({"question": "   "}),
            json!({"question": "q", "angles": []}),
            json!({"question": "q", "angles": ["news", "news"]}),
            json!({"question": "q", "angles": every_angle}),
            json!({"question": "q", "maxPages": 11}),
            json!({"question": "q", "maxSources": 0}),
            json!({"question": "q", "sites": ["not a host"]}),
            json!({"question": "q", "publishedAfter": "2026-13-01"}),
        ] {
            assert!(attempt(arguments.clone()).is_err(), "{arguments}");
        }
        for refused in [
            json!({"question": "q", "angles": ["shopping"]}),
            json!({"question": "q", "angles": ["maps"]}),
            json!({"question": "q", "angles": ["lens"]}),
            json!({"question": "q", "q": "x"}),
        ] {
            assert!(
                serde_json::from_value::<ResearchArgs>(refused.clone()).is_err(),
                "{refused}"
            );
        }
    }

    fn hit(url: &str, title: Option<&str>, detail: Option<&str>) -> ResearchHit {
        ResearchHit {
            url: url.to_owned(),
            title: title.map(str::to_owned),
            snippet: detail.map(str::to_owned),
            date: detail.map(str::to_owned),
        }
    }

    fn read(passages: &[&str], text: &str) -> Option<ReadPage> {
        Some(ReadPage {
            passages: passages
                .iter()
                .map(|passage| (*passage).to_owned())
                .collect(),
            text_hash: text_hash(text),
            published_on: None,
        })
    }

    #[test]
    fn sources_are_numbered_and_the_preset_sets_their_detail() {
        let found = vec![(
            ResearchAngle::Search,
            vec![
                hit("https://a.example/1", Some("one"), Some("2026-01-01")),
                hit("https://b.example/2", None, None),
            ],
        )];
        let kept = merge(&found).candidates;
        let reads = || Reads::from([(0, read(&["a", "b"], "page one")), (1, None)]);
        let (standard, counts) = sources(&kept, reads(), Preset::Standard, 0);
        let ids: Vec<&str> = standard.iter().map(|source| source.id.as_str()).collect();
        assert_eq!(ids, ["S1", "S2"]);
        assert_eq!(standard[0].page, PageState::Read);
        assert_eq!(standard[0].passages.len(), 2);
        assert_eq!(standard[0].date.as_deref(), Some("2026-01-01"));
        assert_eq!(standard[0].published_at.as_deref(), Some("2026-01-01"));
        assert_eq!(standard[0].date_source, Some(DateSource::Search));
        assert!(standard[0].found_by.is_none());
        assert_eq!(standard[1].page, PageState::Failed);
        assert_eq!((counts.pages_read, counts.pages_failed), (1, 1));
        assert_eq!(counts.newest_date.as_deref(), Some("2026-01-01"));
        let (minimal, _) = sources(&kept, reads(), Preset::Minimal, 0);
        assert_eq!(minimal[0].passages.len(), 1);
        assert!(minimal[0].snippet.is_none() && minimal[0].date.is_none());
        let (full, _) = sources(&kept, Reads::new(), Preset::Full, 0);
        assert_eq!(full[0].page, PageState::NotRead);
        assert_eq!(
            full[0].found_by.as_deref(),
            Some(&[ResearchAngle::Search][..])
        );
    }

    #[test]
    fn hosts_of_one_domain_count_as_one_origin_and_a_mirror_counts_once() {
        let found = vec![(
            ResearchAngle::Search,
            vec![
                hit("https://docs.python.org/a", Some("a"), None),
                hit("https://wiki.python.org/b", Some("b"), None),
                hit("https://python.org/c", Some("c"), None),
                hit("https://mirror.example/a", Some("a"), None),
                hit("https://other.example/d", Some("d"), None),
            ],
        )];
        let kept = merge(&found).candidates;
        let reads = Reads::from([
            (0, read(&["x"], "Same   text\nof the page")),
            (1, read(&["y"], "second page")),
            (2, read(&[], "third page")),
            (3, read(&["x"], "same text of the PAGE")),
        ]);
        let (built, counts) = sources(&kept, reads, Preset::Standard, 0);
        assert_eq!(counts.hosts, 5);
        assert_eq!(counts.independent_origins, 2);
        assert_eq!(counts.read_origins, 1);
        assert_eq!(counts.pages_read, 4);
        assert_eq!(counts.pages_with_passages, 2, "the mirror is not counted");
        assert_eq!(built[3].mirror_of.as_deref(), Some("S1"));
        assert!(built[0].mirror_of.is_none());
    }

    #[test]
    fn a_page_date_outranks_the_search_date() {
        let found = vec![(
            ResearchAngle::News,
            vec![hit("https://a.example/1", Some("one"), Some("3 days ago"))],
        )];
        let kept = merge(&found).candidates;
        let dated = ReadPage {
            published_on: Some("2025-12-24".to_owned()),
            ..ReadPage::default()
        };
        let (built, counts) = sources(&kept, Reads::from([(0, Some(dated))]), Preset::Standard, 0);
        assert_eq!(built[0].published_at.as_deref(), Some("2025-12-24"));
        assert_eq!(built[0].date_source, Some(DateSource::Page));
        assert_eq!(counts.dated_sources, 1);
        let (unread, _) = sources(&kept, Reads::new(), Preset::Standard, 400_000);
        assert_eq!(unread[0].published_at.as_deref(), Some("1970-01-02"));
        assert_eq!(unread[0].date_source, Some(DateSource::Search));
    }

    #[test]
    fn named_sites_raise_the_host_cap_and_lower_the_origins_needed() {
        let open = request(json!({"question": "rust traits"}));
        assert_eq!(open.pages_per_host(), 2);
        assert_eq!(open.needs().origins, 3);
        let one_site = request(json!({"question": "rust traits", "sites": ["docs.rs"]}));
        assert_eq!(one_site.pages_per_host(), 6);
        assert_eq!(one_site.needs().origins, 1);
        let one_domain = request(json!({
            "question": "rust traits",
            "sites": ["docs.python.org", "wiki.python.org", "python.org"]
        }));
        assert_eq!(one_domain.needs().origins, 1);
    }

    #[test]
    fn each_effort_has_its_own_deadline_within_the_call_deadline() {
        let start = Instant::now();
        for (effort, secs) in [("quick", 45), ("standard", 90), ("deep", 150)] {
            let run = request(json!({"question": "tides", "effort": effort}));
            let deadline = run.run_deadline(None).expect("deadline");
            let given = deadline.saturating_duration_since(start);
            assert!(given >= Duration::from_secs(secs), "{effort}");
            assert!(given <= Duration::from_secs(secs + 1), "{effort}");
            let sooner = start + Duration::from_secs(10);
            assert_eq!(run.run_deadline(Some(sooner)), Some(sooner));
        }
    }
}
