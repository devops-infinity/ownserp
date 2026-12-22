use serde_json::{Map, Value, json};

use crate::cost::{Endpoint, SCRAPE_RESERVATION_CREDITS};
use crate::response::{
    Assessment, Note, ResearchCoverage, ResearchNextCall, ResearchPlan, Verdict, note,
};
use crate::text::counted;
use crate::tools::args::{QUERY_SHAPING_ARGUMENTS, ResearchAngle, ResearchEffort};
use crate::tools::specs::{RESEARCH_TOOL, USAGE_TOOL};

pub(crate) const MIN_ORIGINS: usize = 3;
const MIN_PAGES_WITH_PASSAGES: usize = 2;
const MAX_NEXT_CALLS: usize = 3;
const MAX_OTHER_ANGLES: usize = 2;
const NEXT_READ_CHARS: u32 = 20_000;
const PLAN_ONLY: &str = "isPlanOnly";
const DEAD_END_STEP: &str =
    "rephrase the question with other words or a narrower topic, then run research again";
const OTHER_ANGLES: [ResearchAngle; 5] = [
    ResearchAngle::News,
    ResearchAngle::Scholar,
    ResearchAngle::Search,
    ResearchAngle::Videos,
    ResearchAngle::Patents,
];

/// What a run must reach to be sufficient, beside the coverage it gathered.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Needs {
    pub(crate) page_budget: u8,
    pub(crate) origins: usize,
    pub(crate) needs_dates: bool,
}

pub(crate) fn assess(
    coverage: &ResearchCoverage,
    needs: Needs,
    stopped: Option<&str>,
) -> Assessment {
    let mut reasons = Vec::new();
    if coverage.distinct_sources == 0 {
        reasons.push("no angle returned a result".to_owned());
        reasons.extend(failed_angles(coverage));
        reasons.extend(stopped.map(stopped_early));
        return Assessment {
            verdict: Verdict::Empty,
            reasons,
        };
    }
    reasons.extend(origin_shortfall(coverage, needs));
    let pages_needed = MIN_PAGES_WITH_PASSAGES.min(usize::from(needs.page_budget));
    if coverage.pages_with_passages < pages_needed {
        reasons.push(format!(
            "only {} gave passages that match the question, and {pages_needed} {} needed",
            counted(
                u64::try_from(coverage.pages_with_passages).unwrap_or(u64::MAX),
                "page",
                "pages"
            ),
            if pages_needed == 1 { "is" } else { "are" }
        ));
    }
    if needs.needs_dates && coverage.dated_sources == 0 {
        reasons.push("a publication date range was set, but no source carries a date".to_owned());
    }
    reasons.extend(failed_angles(coverage));
    reasons.extend(stopped.map(stopped_early));
    if !reasons.is_empty() {
        return Assessment {
            verdict: Verdict::Thin,
            reasons,
        };
    }
    Assessment {
        verdict: Verdict::Sufficient,
        reasons: vec![sufficient_reason(coverage, needs.page_budget)],
    }
}

// With page reads, only the origins whose pages were read count; without them, the origins seen in results.
fn origin_shortfall(coverage: &ResearchCoverage, needs: Needs) -> Option<String> {
    let reads = needs.page_budget > 0;
    let (origins, needed) = if reads {
        (
            coverage.read_origins,
            needs.origins.min(usize::from(needs.page_budget)),
        )
    } else {
        (coverage.independent_origins, needs.origins)
    };
    if origins >= needed {
        return None;
    }
    let was = if origins == 1 { "was" } else { "were" };
    let found = if !reads {
        format!("{was} seen in search results")
    } else if coverage.independent_origins > origins {
        format!("{was} read out of {} seen", coverage.independent_origins)
    } else {
        "answered".to_owned()
    };
    let shared = if coverage.hosts > coverage.independent_origins
        && coverage.independent_origins == origins
    {
        format!(
            " ({} share a registrable domain or mirror each other)",
            counted(
                u64::try_from(coverage.hosts).unwrap_or(u64::MAX),
                "host",
                "hosts"
            )
        )
    } else {
        String::new()
    };
    Some(format!(
        "only {} {found}{shared}, and {needed} {} independent footing",
        counted(
            u64::try_from(origins).unwrap_or(u64::MAX),
            "independent origin",
            "independent origins"
        ),
        if needed == 1 { "gives" } else { "give" }
    ))
}

fn sufficient_reason(coverage: &ResearchCoverage, page_budget: u8) -> String {
    if page_budget == 0 {
        return format!(
            "{} seen in search results, and no page was read",
            counted(
                u64::try_from(coverage.independent_origins).unwrap_or(u64::MAX),
                "independent origin",
                "independent origins"
            )
        );
    }
    format!(
        "{} and {} with passages that match the question",
        counted(
            u64::try_from(coverage.read_origins).unwrap_or(u64::MAX),
            "independent origin",
            "independent origins"
        ),
        counted(
            u64::try_from(coverage.pages_with_passages).unwrap_or(u64::MAX),
            "page",
            "pages"
        )
    )
}

fn failed_angles(coverage: &ResearchCoverage) -> Option<String> {
    if coverage.angles_failed == 0 {
        return None;
    }
    let failed = counted(
        u64::try_from(coverage.angles_failed).unwrap_or(u64::MAX),
        "angle",
        "angles",
    );
    Some(format!("{failed} failed"))
}

fn stopped_early(why: &str) -> String {
    format!("research stopped early: {why}")
}

/// Why a run stopped before it finished its plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopKind {
    Budget,
    /// A day limit or a busy ledger, with the seconds until it frees.
    Wait(u64),
    Deadline,
}

/// Whether the caller can read pages with scrape at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadAccess {
    Open,
    Withheld,
    Ceiling,
}

pub(crate) struct NextCallInputs<'a> {
    pub(crate) given: &'a Map<String, Value>,
    pub(crate) question: &'a str,
    pub(crate) effort: ResearchEffort,
    pub(crate) angles: &'a [ResearchAngle],
    pub(crate) max_pages: u8,
    pub(crate) verdict: Verdict,
    pub(crate) unread_url: Option<&'a str>,
    pub(crate) stop: Option<StopKind>,
    pub(crate) reads: ReadAccess,
    pub(crate) permits: &'a dyn Fn(&str) -> bool,
}

pub(crate) fn next_calls(inputs: &NextCallInputs<'_>) -> Vec<ResearchNextCall> {
    let mut calls = Vec::new();
    if inputs.stop == Some(StopKind::Budget) {
        calls.push(call(
            USAGE_TOOL,
            json!({}),
            "Free: shows the credits spent and the budget left.",
        ));
    }
    if let Some(StopKind::Wait(after_secs)) = inputs.stop {
        return after_the_wait(inputs, after_secs);
    }
    calls.extend(without_reads(inputs));
    if inputs.stop == Some(StopKind::Deadline) {
        calls.extend(lighter(inputs));
    }
    match inputs.verdict {
        Verdict::Sufficient => calls.extend(read_unread(inputs)),
        Verdict::Thin => {
            if inputs.stop.is_none() {
                calls.extend(wider(inputs));
            }
            calls.extend(unfiltered(inputs));
            calls.extend(read_unread(inputs));
        }
        Verdict::Empty => {
            calls.extend(unfiltered(inputs));
            calls.extend(web_search(inputs));
            if inputs.stop.is_none() {
                calls.extend(wider(inputs));
            }
        }
    }
    calls.retain(|offered| (inputs.permits)(&offered.tool));
    if calls.is_empty() && inputs.verdict != Verdict::Sufficient {
        calls.extend(other_angles(inputs).filter(|offered| (inputs.permits)(&offered.tool)));
    }
    calls.truncate(MAX_NEXT_CALLS);
    calls
}

// The refused call was one this run needed, so more reads or a wider run would only be refused too.
fn after_the_wait(inputs: &NextCallInputs<'_>, after_secs: u64) -> Vec<ResearchNextCall> {
    if inputs.verdict == Verdict::Sufficient {
        return Vec::new();
    }
    let mut again = call(
        RESEARCH_TOOL,
        Value::Object(repeated(inputs.given)),
        &format!(
            "Runs the research again after {}, when the refused call can fit.",
            counted(after_secs, "second", "seconds")
        ),
    );
    again.after_secs = Some(after_secs);
    vec![again]
}

pub(crate) fn dead_end_note(verdict: Verdict, calls: &[ResearchNextCall]) -> Option<Note> {
    (verdict != Verdict::Sufficient && calls.is_empty()).then(|| {
        Note::new(
            note::NO_NEXT_CALL,
            "no next call can widen this research",
            DEAD_END_STEP,
        )
    })
}

pub(crate) fn plan_call(given: &Map<String, Value>, plan: &ResearchPlan) -> ResearchNextCall {
    call(
        RESEARCH_TOOL,
        Value::Object(repeated(given)),
        &format!(
            "Runs this plan: it usually costs {} credits and holds up to {} while it runs.",
            plan.usual_credits, plan.reserved_credits
        ),
    )
}

fn call(tool: &str, arguments: Value, reason: &str) -> ResearchNextCall {
    ResearchNextCall {
        tool: tool.to_owned(),
        arguments,
        reason: reason.to_owned(),
        after_secs: None,
    }
}

fn repeated(given: &Map<String, Value>) -> Map<String, Value> {
    let mut arguments = given.clone();
    arguments.remove(PLAN_ONLY);
    arguments
}

const fn narrower(effort: ResearchEffort) -> Option<ResearchEffort> {
    match effort {
        ResearchEffort::Quick => None,
        ResearchEffort::Standard => Some(ResearchEffort::Quick),
        ResearchEffort::Deep => Some(ResearchEffort::Standard),
    }
}

fn wider(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let wider = inputs.effort.wider()?;
    if inputs.given.contains_key("angles") && inputs.given.contains_key("maxPages") {
        return None;
    }
    let mut arguments = repeated(inputs.given);
    arguments.insert("effort".to_owned(), json!(wider.as_str()));
    Some(call(
        RESEARCH_TOOL,
        Value::Object(arguments),
        &format!(
            "Widens the run to {} effort, which searches more angles and reads more pages.",
            wider.as_str()
        ),
    ))
}

// After a deadline stop the same question is offered smaller, never wider.
fn lighter(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let mut arguments = repeated(inputs.given);
    let fewer_pages = inputs.max_pages / 2;
    let effort_shapes_run =
        !(inputs.given.contains_key("angles") && inputs.given.contains_key("maxPages"));
    if let Some(narrower) = narrower(inputs.effort).filter(|_| effort_shapes_run) {
        arguments.insert("effort".to_owned(), json!(narrower.as_str()));
        if inputs.given.contains_key("maxPages") {
            arguments.insert("maxPages".to_owned(), json!(fewer_pages));
        }
        return Some(call(
            RESEARCH_TOOL,
            Value::Object(arguments),
            &format!(
                "Runs at {} effort, which searches fewer angles and reads fewer pages, so the run fits its deadline.",
                narrower.as_str()
            ),
        ));
    }
    if inputs.max_pages == 0 {
        return None;
    }
    arguments.insert("maxPages".to_owned(), json!(fewer_pages));
    Some(call(
        RESEARCH_TOOL,
        Value::Object(arguments),
        &format!("Reads at most {fewer_pages} pages, so the run fits its deadline."),
    ))
}

fn without_reads(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    if inputs.reads != ReadAccess::Ceiling || inputs.max_pages == 0 {
        return None;
    }
    let mut arguments = repeated(inputs.given);
    arguments.insert("maxPages".to_owned(), json!(0));
    Some(call(
        RESEARCH_TOOL,
        Value::Object(arguments),
        &format!(
            "Repeats the research without page reads, because each read reserves {SCRAPE_RESERVATION_CREDITS} credits and the per-call credit ceiling is lower."
        ),
    ))
}

fn unfiltered(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let narrowing: Vec<&str> = QUERY_SHAPING_ARGUMENTS
        .into_iter()
        .filter(|name| inputs.given.contains_key(*name))
        .collect();
    if narrowing.is_empty() {
        return None;
    }
    let mut arguments = repeated(inputs.given);
    for name in &narrowing {
        arguments.remove(*name);
    }
    Some(call(
        RESEARCH_TOOL,
        Value::Object(arguments),
        &format!(
            "Repeats the research without {}, which narrowed the search.",
            narrowing.join(", ")
        ),
    ))
}

fn read_unread(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    if inputs.reads != ReadAccess::Open || inputs.stop == Some(StopKind::Budget) {
        return None;
    }
    let url = inputs.unread_url?;
    Some(call(
        Endpoint::Scrape.tool_name(),
        json!({"url": url, "maxChars": NEXT_READ_CHARS}),
        "Reads the best source that research did not read.",
    ))
}

fn web_search(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    if inputs.angles.contains(&ResearchAngle::Search) {
        return None;
    }
    Some(call(
        Endpoint::Search.tool_name(),
        json!({"q": inputs.question}),
        "Asks the web search, which no angle of this run used.",
    ))
}

fn other_angles(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let unused: Vec<&str> = OTHER_ANGLES
        .into_iter()
        .filter(|angle| !inputs.angles.contains(angle))
        .map(ResearchAngle::as_str)
        .filter(|name| (inputs.permits)(name))
        .take(MAX_OTHER_ANGLES)
        .collect();
    if unused.is_empty() {
        return None;
    }
    let mut arguments = repeated(inputs.given);
    arguments.insert("angles".to_owned(), json!(unused));
    let is_plan_only = inputs.stop == Some(StopKind::Budget);
    if is_plan_only {
        arguments.insert(PLAN_ONLY.to_owned(), json!(true));
    }
    let reason = format!(
        "{} the research with the {} {}, which this run did not search.",
        if is_plan_only { "Plans" } else { "Repeats" },
        unused.join(" and "),
        if unused.len() == 1 { "angle" } else { "angles" }
    );
    Some(call(RESEARCH_TOOL, Value::Object(arguments), &reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage() -> ResearchCoverage {
        ResearchCoverage {
            angles_planned: 2,
            angles_answered: 2,
            angles_failed: 0,
            results_seen: 30,
            distinct_sources: 24,
            kept_sources: 15,
            filtered_out: 9,
            hosts: 9,
            independent_origins: 8,
            read_origins: 5,
            dated_sources: 4,
            newest_date: None,
            pages_read: 6,
            pages_failed: 0,
            pages_with_passages: 5,
        }
    }

    const fn needs(page_budget: u8, needs_dates: bool) -> Needs {
        Needs {
            page_budget,
            origins: MIN_ORIGINS,
            needs_dates,
        }
    }

    #[test]
    fn enough_origins_and_passages_are_sufficient() {
        let assessment = assess(&coverage(), needs(6, false), None);
        assert_eq!(assessment.verdict, Verdict::Sufficient);
        assert_eq!(
            assessment.reasons,
            ["5 independent origins and 5 pages with passages that match the question"]
        );
    }

    #[test]
    fn few_origins_few_passages_a_failed_angle_or_an_early_stop_are_thin() {
        let narrow = ResearchCoverage {
            read_origins: 2,
            pages_with_passages: 1,
            angles_failed: 1,
            ..coverage()
        };
        let assessment = assess(
            &narrow,
            needs(6, true),
            Some("the budget refused a sub-call"),
        );
        assert_eq!(assessment.verdict, Verdict::Thin);
        assert_eq!(assessment.reasons.len(), 4, "{:?}", assessment.reasons);
        let names = |wanted: &str| {
            assessment
                .reasons
                .iter()
                .any(|reason| reason.contains(wanted))
        };
        assert!(
            names("only 2 independent origins were read out of 8 seen"),
            "{:?}",
            assessment.reasons
        );
        assert!(names("1 angle failed"), "{:?}", assessment.reasons);
        assert!(names(
            "research stopped early: the budget refused a sub-call"
        ));
        let undated = ResearchCoverage {
            dated_sources: 0,
            ..coverage()
        };
        assert_eq!(
            assess(&undated, needs(6, true), None).verdict,
            Verdict::Thin
        );
        let dates_not_asked = assess(&undated, needs(6, false), None);
        assert_eq!(dates_not_asked.verdict, Verdict::Sufficient);
    }

    #[test]
    fn hosts_of_one_registrable_domain_are_one_origin_and_thin() {
        let one_domain = ResearchCoverage {
            hosts: 3,
            independent_origins: 1,
            read_origins: 1,
            pages_with_passages: 3,
            ..coverage()
        };
        let assessment = assess(&one_domain, needs(6, false), None);
        assert_eq!(assessment.verdict, Verdict::Thin);
        assert_eq!(
            assessment.reasons,
            [
                "only 1 independent origin answered (3 hosts share a registrable domain or mirror each other), and 3 give independent footing"
            ]
        );
        let unread = assess(&one_domain, needs(0, false), None);
        assert_eq!(unread.verdict, Verdict::Thin);
        assert!(
            unread.reasons[0].starts_with("only 1 independent origin was seen in search results"),
            "{:?}",
            unread.reasons
        );
    }

    #[test]
    fn named_sites_lower_the_origins_a_run_needs() {
        let one_site = ResearchCoverage {
            hosts: 1,
            independent_origins: 1,
            read_origins: 1,
            pages_with_passages: 4,
            ..coverage()
        };
        let named = Needs {
            origins: 1,
            ..needs(6, false)
        };
        assert_eq!(assess(&one_site, named, None).verdict, Verdict::Sufficient);
        assert_eq!(
            assess(&one_site, needs(6, false), None).verdict,
            Verdict::Thin
        );
    }

    #[test]
    fn no_source_is_empty_and_no_page_budget_asks_for_no_passages() {
        let nothing = ResearchCoverage {
            distinct_sources: 0,
            ..coverage()
        };
        assert_eq!(
            assess(&nothing, needs(6, false), None).verdict,
            Verdict::Empty
        );
        let unread = ResearchCoverage {
            pages_with_passages: 0,
            read_origins: 0,
            ..coverage()
        };
        let no_reads = assess(&unread, needs(0, false), None);
        assert_eq!(no_reads.verdict, Verdict::Sufficient);
        assert_eq!(
            no_reads.reasons,
            ["8 independent origins seen in search results, and no page was read"]
        );
    }

    fn every_tool(_: &str) -> bool {
        true
    }

    fn no_reads_or_usage(tool: &str) -> bool {
        !matches!(tool, "scrape" | "usage")
    }

    fn inputs<'a>(given: &'a Map<String, Value>, verdict: Verdict) -> NextCallInputs<'a> {
        NextCallInputs {
            given,
            question: "solid state battery",
            effort: ResearchEffort::Standard,
            angles: &[ResearchAngle::Scholar],
            max_pages: 6,
            verdict,
            unread_url: Some("https://a.example/unread"),
            stop: None,
            reads: ReadAccess::Open,
            permits: &every_tool,
        }
    }

    fn tools(calls: &[ResearchNextCall]) -> Vec<&str> {
        calls.iter().map(|call| call.tool.as_str()).collect()
    }

    #[test]
    fn a_thin_result_offers_a_wider_run_an_unfiltered_run_and_a_read() {
        let given = json!({
            "question": "solid state battery",
            "sites": ["a.example"],
            "isPlanOnly": false
        });
        let given = given.as_object().cloned().expect("object");
        let calls = next_calls(&inputs(&given, Verdict::Thin));
        assert_eq!(tools(&calls), ["research", "research", "scrape"]);
        let wider = calls.first().expect("wider");
        assert_eq!(wider.arguments["effort"], "deep");
        assert!(wider.arguments.get(PLAN_ONLY).is_none());
        let unfiltered = calls.get(1).expect("unfiltered");
        assert!(unfiltered.arguments.get("sites").is_none());
        assert!(unfiltered.reason.contains("sites"));
        assert_eq!(calls[2].arguments["url"], "https://a.example/unread");
    }

    #[test]
    fn an_empty_result_offers_the_web_search_and_a_budget_stop_offers_usage_and_no_read() {
        let given = json!({"question": "solid state battery"});
        let given = given.as_object().cloned().expect("object");
        let calls = next_calls(&inputs(&given, Verdict::Empty));
        assert_eq!(tools(&calls), ["search", "research"]);
        assert_eq!(calls[0].arguments, json!({"q": "solid state battery"}));
        let stopped = NextCallInputs {
            stop: Some(StopKind::Budget),
            ..inputs(&given, Verdict::Thin)
        };
        assert_eq!(tools(&next_calls(&stopped)), ["usage"]);
        let sufficient = next_calls(&inputs(&given, Verdict::Sufficient));
        assert_eq!(tools(&sufficient), ["scrape"]);
    }

    #[test]
    fn next_calls_name_only_tools_the_caller_may_call() {
        let given = json!({"question": "solid state battery"});
        let given = given.as_object().cloned().expect("object");
        let refused = NextCallInputs {
            stop: Some(StopKind::Budget),
            permits: &no_reads_or_usage,
            ..inputs(&given, Verdict::Sufficient)
        };
        assert!(next_calls(&refused).is_empty());
        let allows_all_but_search = |tool: &str| tool != "search";
        let empty = NextCallInputs {
            permits: &allows_all_but_search,
            ..inputs(&given, Verdict::Empty)
        };
        assert_eq!(tools(&next_calls(&empty)), ["research"]);
    }

    #[test]
    fn a_ceiling_below_a_read_offers_the_run_without_reads_and_no_scrape() {
        let given = json!({"question": "solid state battery"});
        let given = given.as_object().cloned().expect("object");
        let capped = NextCallInputs {
            stop: Some(StopKind::Budget),
            reads: ReadAccess::Ceiling,
            ..inputs(&given, Verdict::Thin)
        };
        let calls = next_calls(&capped);
        assert_eq!(tools(&calls), ["usage", "research"]);
        assert_eq!(calls[1].arguments["maxPages"], 0);
        assert!(calls[1].reason.contains("per-call credit ceiling"));
    }

    #[test]
    fn a_deep_empty_run_over_every_routed_angle_still_offers_other_angles() {
        let given = json!({"question": "solid state battery", "effort": "deep"});
        let given = given.as_object().cloned().expect("object");
        let deep = NextCallInputs {
            effort: ResearchEffort::Deep,
            angles: &[
                ResearchAngle::Search,
                ResearchAngle::News,
                ResearchAngle::Scholar,
            ],
            ..inputs(&given, Verdict::Empty)
        };
        let calls = next_calls(&deep);
        assert_eq!(tools(&calls), ["research"]);
        assert_eq!(calls[0].arguments["angles"], json!(["videos", "patents"]));
        let only_search = NextCallInputs {
            angles: &[ResearchAngle::Search],
            ..deep
        };
        let calls = next_calls(&only_search);
        assert_eq!(calls[0].arguments["angles"], json!(["news", "scholar"]));
        assert!(dead_end_note(Verdict::Empty, &calls).is_none());
        let note = dead_end_note(Verdict::Thin, &[]).expect("a note");
        assert_eq!(note.code, "no_next_call");
        assert!(dead_end_note(Verdict::Sufficient, &[]).is_none());
    }

    fn effort_rank(effort: &str) -> u8 {
        match effort {
            "quick" => 0,
            "deep" => 2,
            _ => 1,
        }
    }

    fn pick<T: Copy>(options: &[T], number: &mut usize) -> T {
        let chosen = options[*number % options.len()];
        *number /= options.len();
        chosen
    }

    #[test]
    fn every_next_call_respects_the_stop_the_reads_and_the_callers_tools() {
        let verdicts = [Verdict::Empty, Verdict::Thin, Verdict::Sufficient];
        let stops = [
            None,
            Some(StopKind::Budget),
            Some(StopKind::Wait(9)),
            Some(StopKind::Deadline),
        ];
        let efforts = [
            ResearchEffort::Quick,
            ResearchEffort::Standard,
            ResearchEffort::Deep,
        ];
        let narrowing = [false, true];
        let angle_sets: [&[ResearchAngle]; 3] = [
            &[ResearchAngle::Search],
            &[
                ResearchAngle::Search,
                ResearchAngle::News,
                ResearchAngle::Scholar,
            ],
            &[ResearchAngle::Scholar],
        ];
        let unread = [None, Some("https://a.example/unread")];
        let access = [ReadAccess::Open, ReadAccess::Withheld, ReadAccess::Ceiling];
        let permit_sets: [&dyn Fn(&str) -> bool; 2] = [&every_tool, &no_reads_or_usage];
        let total = 3 * 4 * 3 * 2 * 3 * 2 * 3 * 2;
        for case_number in 0..total {
            let mut number = case_number;
            let verdict = pick(&verdicts, &mut number);
            let stop = pick(&stops, &mut number);
            let effort = pick(&efforts, &mut number);
            let is_narrowed = pick(&narrowing, &mut number);
            let angles = pick(&angle_sets, &mut number);
            let unread_url = pick(&unread, &mut number);
            let reads = pick(&access, &mut number);
            let permits = pick(&permit_sets, &mut number);
            let mut given = json!({"question": "q", "effort": effort.as_str()});
            if is_narrowed {
                given["sites"] = json!(["a.example"]);
            }
            let given = given.as_object().cloned().expect("object");
            check_case(&NextCallInputs {
                given: &given,
                question: "q",
                effort,
                angles,
                max_pages: effort.page_reads(),
                verdict,
                unread_url,
                stop,
                reads,
                permits,
            });
        }
    }

    fn check_case(case: &NextCallInputs<'_>) {
        let calls = next_calls(case);
        let label = format!(
            "{:?} {:?} {:?} {:?} {:?} {:?}",
            case.verdict, case.stop, case.effort, case.angles, case.reads, case.unread_url
        );
        assert!(calls.len() <= MAX_NEXT_CALLS, "{label}");
        assert!(
            calls.iter().all(|offered| (case.permits)(&offered.tool)),
            "{label}"
        );
        if matches!(case.stop, Some(StopKind::Wait(_))) {
            assert!(
                calls
                    .iter()
                    .all(|offered| offered.tool == "research" && offered.after_secs == Some(9)),
                "{label}: {calls:?}"
            );
            assert_eq!(calls.is_empty(), case.verdict == Verdict::Sufficient);
            return;
        }
        let given_rank = effort_rank(case.effort.as_str());
        if case.stop == Some(StopKind::Deadline) {
            for offered in calls.iter().filter(|offered| offered.tool == "research") {
                let effort = offered.arguments["effort"].as_str().unwrap_or("standard");
                assert!(effort_rank(effort) <= given_rank, "{label}: {offered:?}");
            }
            let is_lighter = |offered: &ResearchNextCall| {
                offered.tool == "research"
                    && (offered.arguments["effort"]
                        .as_str()
                        .is_some_and(|effort| effort_rank(effort) < given_rank)
                        || offered.arguments["maxPages"]
                            .as_u64()
                            .is_some_and(|pages| pages < u64::from(case.max_pages)))
            };
            assert!(calls.iter().any(is_lighter), "{label}: {calls:?}");
        }
        if case.stop == Some(StopKind::Budget) || case.reads != ReadAccess::Open {
            assert!(
                calls.iter().all(|offered| offered.tool != "scrape"),
                "{label}"
            );
        }
        if case.stop == Some(StopKind::Budget) && (case.permits)("usage") {
            assert_eq!(
                calls.first().map(|offered| offered.tool.as_str()),
                Some("usage")
            );
        }
        if case.reads == ReadAccess::Ceiling {
            assert!(
                calls
                    .iter()
                    .any(|offered| offered.arguments["maxPages"] == json!(0)),
                "{label}: {calls:?}"
            );
        }
        let is_dead_end = case.verdict != Verdict::Sufficient && calls.is_empty();
        assert_eq!(dead_end_note(case.verdict, &calls).is_some(), is_dead_end);
        if case.verdict == Verdict::Empty && case.stop.is_none() {
            assert!(!calls.is_empty(), "{label}");
        }
    }

    #[test]
    fn the_plan_call_runs_the_same_arguments_without_the_plan_switch() {
        let given = json!({"question": "q", "isPlanOnly": true, "effort": "deep"});
        let given = given.as_object().cloned().expect("object");
        let plan = ResearchPlan {
            effort: ResearchEffort::Deep,
            angles: Vec::new(),
            results_per_angle: 20,
            max_pages: 10,
            max_sources: 15,
            usual_credits: 23,
            reserved_credits: 103,
        };
        let call = plan_call(&given, &plan);
        assert_eq!(call.tool, "research");
        assert_eq!(call.arguments, json!({"question": "q", "effort": "deep"}));
        assert!(call.reason.contains("23 credits"), "{}", call.reason);
        assert!(call.reason.contains("103"), "{}", call.reason);
    }
}
