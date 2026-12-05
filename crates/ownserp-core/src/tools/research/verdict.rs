use serde_json::{Map, Value, json};

use crate::response::{Assessment, ResearchCoverage, ResearchNextCall, ResearchPlan, Verdict};
use crate::tools::args::{ResearchAngle, ResearchEffort};

const MIN_HOSTS: usize = 3;
const MIN_PAGES_WITH_PASSAGES: usize = 2;
const MAX_NEXT_CALLS: usize = 3;
const NEXT_READ_CHARS: u32 = 20_000;
const PLAN_ONLY: &str = "isPlanOnly";
const NARROWING_ARGUMENTS: [&str; 10] = [
    "exactPhrases",
    "anyWords",
    "excludeWords",
    "sites",
    "excludeSites",
    "filetypes",
    "titleTerms",
    "urlTerms",
    "publishedAfter",
    "publishedBefore",
];

pub(crate) fn assess(
    coverage: &ResearchCoverage,
    page_budget: u8,
    needs_dates: bool,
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
    if coverage.hosts < MIN_HOSTS {
        reasons.push(format!(
            "only {} answered, and {MIN_HOSTS} give independent footing",
            counted(coverage.hosts, "host", "hosts")
        ));
    }
    let pages_needed = MIN_PAGES_WITH_PASSAGES.min(usize::from(page_budget));
    if coverage.pages_with_passages < pages_needed {
        reasons.push(format!(
            "only {} gave passages that match the question, and {pages_needed} {} needed",
            counted(coverage.pages_with_passages, "page", "pages"),
            if pages_needed == 1 { "is" } else { "are" }
        ));
    }
    if needs_dates && coverage.dated_sources == 0 {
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
        reasons: vec![format!(
            "{} and {} with passages that match the question",
            counted(coverage.hosts, "host", "hosts"),
            counted(coverage.pages_with_passages, "page", "pages")
        )],
    }
}

fn failed_angles(coverage: &ResearchCoverage) -> Option<String> {
    if coverage.angles_failed == 0 {
        return None;
    }
    let failed = counted(coverage.angles_failed, "angle", "angles");
    Some(format!("{failed} failed"))
}

fn stopped_early(why: &str) -> String {
    format!("research stopped early: {why}")
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

#[derive(Debug)]
pub(crate) struct NextCallInputs<'a> {
    pub(crate) given: &'a Map<String, Value>,
    pub(crate) question: &'a str,
    pub(crate) effort: ResearchEffort,
    pub(crate) angles: &'a [ResearchAngle],
    pub(crate) verdict: Verdict,
    pub(crate) unread_url: Option<&'a str>,
    pub(crate) stopped_by_budget: bool,
}

pub(crate) fn next_calls(inputs: &NextCallInputs<'_>) -> Vec<ResearchNextCall> {
    let mut calls = Vec::new();
    if inputs.stopped_by_budget {
        calls.push(call(
            "usage",
            json!({}),
            "Free: shows the credits spent and the budget left.",
        ));
    }
    match inputs.verdict {
        Verdict::Sufficient => calls.extend(read_unread(inputs)),
        Verdict::Thin => {
            if !inputs.stopped_by_budget {
                calls.extend(wider(inputs));
            }
            calls.extend(unfiltered(inputs));
            calls.extend(read_unread(inputs));
        }
        Verdict::Empty => {
            calls.extend(unfiltered(inputs));
            calls.extend(web_search(inputs));
            if !inputs.stopped_by_budget {
                calls.extend(wider(inputs));
            }
        }
    }
    calls.truncate(MAX_NEXT_CALLS);
    calls
}

pub(crate) fn plan_call(given: &Map<String, Value>, plan: &ResearchPlan) -> ResearchNextCall {
    call(
        "research",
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
    }
}

fn repeated(given: &Map<String, Value>) -> Map<String, Value> {
    let mut arguments = given.clone();
    arguments.remove(PLAN_ONLY);
    arguments
}

fn wider(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let wider = inputs.effort.wider()?;
    if inputs.given.contains_key("angles") && inputs.given.contains_key("maxPages") {
        return None;
    }
    let mut arguments = repeated(inputs.given);
    arguments.insert("effort".to_owned(), json!(wider.as_str()));
    Some(call(
        "research",
        Value::Object(arguments),
        &format!(
            "Widens the run to {} effort, which searches more angles and reads more pages.",
            wider.as_str()
        ),
    ))
}

fn unfiltered(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let narrowing: Vec<&str> = NARROWING_ARGUMENTS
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
        "research",
        Value::Object(arguments),
        &format!(
            "Repeats the research without {}, which narrowed the search.",
            narrowing.join(", ")
        ),
    ))
}

fn read_unread(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    let url = inputs.unread_url?;
    Some(call(
        "scrape",
        json!({"url": url, "maxChars": NEXT_READ_CHARS}),
        "Reads the best source that research did not read.",
    ))
}

fn web_search(inputs: &NextCallInputs<'_>) -> Option<ResearchNextCall> {
    if inputs.angles.contains(&ResearchAngle::Search) {
        return None;
    }
    Some(call(
        "search",
        json!({"q": inputs.question}),
        "Asks the web search, which no angle of this run used.",
    ))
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
            dated_sources: 4,
            pages_read: 6,
            pages_failed: 0,
            pages_with_passages: 5,
        }
    }

    #[test]
    fn enough_hosts_and_passages_are_sufficient() {
        let assessment = assess(&coverage(), 6, false, None);
        assert_eq!(assessment.verdict, Verdict::Sufficient);
        assert_eq!(
            assessment.reasons,
            ["9 hosts and 5 pages with passages that match the question"]
        );
    }

    #[test]
    fn few_hosts_few_passages_a_failed_angle_or_an_early_stop_are_thin() {
        let narrow = ResearchCoverage {
            hosts: 2,
            pages_with_passages: 1,
            angles_failed: 1,
            ..coverage()
        };
        let assessment = assess(&narrow, 6, true, Some("the budget refused a sub-call"));
        assert_eq!(assessment.verdict, Verdict::Thin);
        assert_eq!(assessment.reasons.len(), 4, "{:?}", assessment.reasons);
        let names = |wanted: &str| {
            assessment
                .reasons
                .iter()
                .any(|reason| reason.contains(wanted))
        };
        assert!(names("only 2 hosts"), "{:?}", assessment.reasons);
        assert!(names("1 angle failed"), "{:?}", assessment.reasons);
        assert!(names(
            "research stopped early: the budget refused a sub-call"
        ));
        let undated = ResearchCoverage {
            dated_sources: 0,
            ..coverage()
        };
        assert_eq!(assess(&undated, 6, true, None).verdict, Verdict::Thin);
        let dates_not_asked = assess(&undated, 6, false, None);
        assert_eq!(dates_not_asked.verdict, Verdict::Sufficient);
    }

    #[test]
    fn no_source_is_empty_and_no_page_budget_asks_for_no_passages() {
        let nothing = ResearchCoverage {
            distinct_sources: 0,
            ..coverage()
        };
        assert_eq!(assess(&nothing, 6, false, None).verdict, Verdict::Empty);
        let unread = ResearchCoverage {
            pages_with_passages: 0,
            ..coverage()
        };
        let no_reads = assess(&unread, 0, false, None);
        assert_eq!(no_reads.verdict, Verdict::Sufficient);
    }

    fn inputs<'a>(given: &'a Map<String, Value>, verdict: Verdict) -> NextCallInputs<'a> {
        NextCallInputs {
            given,
            question: "solid state battery",
            effort: ResearchEffort::Standard,
            angles: &[ResearchAngle::Scholar],
            verdict,
            unread_url: Some("https://a.example/unread"),
            stopped_by_budget: false,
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
    fn an_empty_result_offers_the_web_search_and_a_budget_stop_offers_usage_first() {
        let given = json!({"question": "solid state battery"});
        let given = given.as_object().cloned().expect("object");
        let calls = next_calls(&inputs(&given, Verdict::Empty));
        assert_eq!(tools(&calls), ["search", "research"]);
        assert_eq!(calls[0].arguments, json!({"q": "solid state battery"}));
        let stopped = NextCallInputs {
            stopped_by_budget: true,
            ..inputs(&given, Verdict::Thin)
        };
        assert_eq!(tools(&next_calls(&stopped)), ["usage", "scrape"]);
        let sufficient = next_calls(&inputs(&given, Verdict::Sufficient));
        assert_eq!(tools(&sufficient), ["scrape"]);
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
