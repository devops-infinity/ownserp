mod passages;
mod routing;
mod sources;
mod verdict;

use std::collections::BTreeMap;

pub(crate) use passages::{WordOverlap, rank_passages};
pub(crate) use sources::{Candidate, host_count, keep_related, merge, pick_pages};
pub(crate) use verdict::{NextCallInputs, assess, next_calls, plan_call};

use crate::cost::{Endpoint, research_credits};
use crate::error::{Error, Result};
use crate::response::{Note, PageState, PlannedAngle, ResearchPlan, ResearchSource, note};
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
            route,
        })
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

const fn widening_reason(angle: ResearchAngle) -> &'static str {
    match angle {
        ResearchAngle::Search => "the effort adds general web pages",
        ResearchAngle::News => "the effort adds dated news stories",
        ResearchAngle::Scholar => "the effort adds papers and their citations",
        ResearchAngle::Patents => "the effort adds patent records",
        ResearchAngle::Videos => "the effort adds talks and tutorials",
    }
}

pub(crate) fn sources(
    kept: &[Candidate],
    reads: &BTreeMap<usize, Option<Vec<String>>>,
    preset: Preset,
) -> Vec<ResearchSource> {
    let is_minimal = preset == Preset::Minimal;
    kept.iter()
        .enumerate()
        .map(|(index, candidate)| {
            let (page, mut passages) = match reads.get(&index) {
                Some(Some(passages)) => (PageState::Read, passages.clone()),
                Some(None) => (PageState::Failed, Vec::new()),
                None => (PageState::NotRead, Vec::new()),
            };
            if is_minimal {
                passages.truncate(1);
            }
            ResearchSource {
                id: format!("S{}", index.saturating_add(1)),
                url: candidate.hit.url.clone(),
                title: candidate.hit.title.clone(),
                endpoint: candidate.angle,
                date: candidate.hit.date.clone().filter(|_| !is_minimal),
                snippet: candidate.hit.snippet.clone().filter(|_| !is_minimal),
                page,
                passages,
                found_by: (preset == Preset::Full).then(|| candidate.found_by.clone()),
            }
        })
        .collect()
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
        let passages = vec!["a".to_owned(), "b".to_owned()];
        let reads = BTreeMap::from([(0, Some(passages)), (1, None)]);
        let standard = sources(&kept, &reads, Preset::Standard);
        let ids: Vec<&str> = standard.iter().map(|source| source.id.as_str()).collect();
        assert_eq!(ids, ["S1", "S2"]);
        assert_eq!(standard[0].page, PageState::Read);
        assert_eq!(standard[0].passages.len(), 2);
        assert_eq!(standard[0].date.as_deref(), Some("2026-01-01"));
        assert!(standard[0].found_by.is_none());
        assert_eq!(standard[1].page, PageState::Failed);
        let minimal = sources(&kept, &reads, Preset::Minimal);
        assert_eq!(minimal[0].passages.len(), 1);
        assert!(minimal[0].snippet.is_none() && minimal[0].date.is_none());
        let full = sources(&kept, &BTreeMap::new(), Preset::Full);
        assert_eq!(full[0].page, PageState::NotRead);
        assert_eq!(
            full[0].found_by.as_deref(),
            Some(&[ResearchAngle::Search][..])
        );
    }
}
