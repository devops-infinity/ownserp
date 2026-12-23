use std::io::IsTerminal;

use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    CancellationToken, CaseScore, EvalSummary, GoldenCase, Ledger, OwnserpHandler, Settings,
    ShutdownSignals, ToolContext,
};

use crate::cli::EvalArgs;
use crate::exit::{self, CommandExit};
use crate::output::{finish_after_print, plural, print, tell};
use crate::runtime;
use crate::tool::{flush_before_exit, run_until_stopped};
use crate::ui::{Check, Page, Problem, Report, Section, Status};

#[derive(Debug)]
struct Run {
    scores: Vec<CaseScore>,
    stopped_by: Option<u8>,
}

fn over_max_credits(planned: u64, max_credits: u64, case_count: usize) -> Option<String> {
    (planned > max_credits).then(|| {
        format!(
            "the golden file plans {planned} credits over {case_count} cases, more than --max-credits {max_credits}; raise --max-credits or remove cases. Nothing was spent."
        )
    })
}

pub(crate) fn run(args: EvalArgs) -> anyhow::Result<()> {
    let cases = ownserp_core::load_golden(&args.file)
        .map_err(|error| CommandExit::usage(error.to_string()))?;
    let planned = ownserp_core::planned_credits(&cases);
    if let Some(refusal) = over_max_credits(planned, args.max_credits, cases.len()) {
        return Err(CommandExit::usage(refusal));
    }
    let thresholds = args.thresholds();
    let settings = Settings::load(args.paths.into_overrides())?;
    let context = ToolContext::new(settings)?;
    let ledger = context.ledger().clone();
    let handler = OwnserpHandler::from_context(context, None)?;
    let should_show_progress = !args.json && std::io::stderr().is_terminal();
    let run = run_cases(&handler, &ledger, &cases, should_show_progress)?;
    flush_before_exit(&ledger);
    drop(handler);
    drop(ledger);
    let summary = ownserp_core::summarize(&run.scores);
    let unmet = summary.unmet_thresholds(&thresholds);
    let value = report_json(&run.scores, &summary, planned, args.max_credits, &unmet);
    let failure = failure_of(&run, &summary, cases.len(), &unmet);
    let outcome = match &failure {
        None => Ok(()),
        Some((code, message)) if args.json => Err(CommandExit::error(*code, message.clone())),
        Some((code, _)) => Err(CommandExit::silent(*code)),
    };
    let report = report_of(&run, &summary, planned, &unmet, failure.as_ref());
    let printed = print(args.json, &value, |page: &mut Page| page.report(&report));
    finish_after_print(outcome, printed)
}

fn run_cases(
    handler: &OwnserpHandler,
    ledger: &Ledger,
    cases: &[GoldenCase],
    should_show_progress: bool,
) -> anyhow::Result<Run> {
    let runtime = runtime::current_thread()?;
    Ok(runtime::block_on_and_stop(runtime, async {
        let mut signals = ShutdownSignals::register();
        let next_stop = async || signals.next().await;
        run_cases_until_stopped(handler, ledger, cases, should_show_progress, next_stop).await
    }))
}

async fn run_cases_until_stopped(
    handler: &OwnserpHandler,
    ledger: &Ledger,
    cases: &[GoldenCase],
    should_show_progress: bool,
    next_stop: impl AsyncFnMut() -> u8,
) -> Run {
    let cancellation = CancellationToken::new();
    let scoring = async {
        let mut scores = Vec::with_capacity(cases.len());
        for (index, case) in cases.iter().enumerate() {
            if cancellation.is_cancelled() {
                break;
            }
            let position = index.saturating_add(1);
            if should_show_progress {
                tell(|page| page.sentence(&format!("eval: case {position} of {}", cases.len())));
            }
            scores.push(ownserp_core::run_case(handler, case, position, &cancellation).await);
        }
        scores
    };
    let (scores, stopped_by) = run_until_stopped(scoring, next_stop, &cancellation, ledger).await;
    Run { scores, stopped_by }
}

fn failure_of(
    run: &Run,
    summary: &EvalSummary,
    case_count: usize,
    unmet: &[String],
) -> Option<(u8, String)> {
    if let Some(code) = run.stopped_by {
        return Some((
            code,
            format!(
                "interrupted after {} of {case_count} cases; the report covers the cases that ran",
                run.scores.len()
            ),
        ));
    }
    if let Some(first) = run.scores.iter().find_map(|score| score.error.as_deref()) {
        return Some((
            exit::code_for(first),
            format!(
                "{} of {} calls failed, the first with {first}; the report names each error code",
                summary.error_count, summary.case_count
            ),
        ));
    }
    (!unmet.is_empty()).then(|| {
        (
            exit::FAILURE,
            format!("threshold not met: {}", unmet.join("; ")),
        )
    })
}

fn report_json(
    scores: &[CaseScore],
    summary: &EvalSummary,
    planned: u64,
    max_credits: u64,
    unmet: &[String],
) -> Value {
    json!({
        "summary": summary,
        "plannedCredits": planned,
        "maxCredits": max_credits,
        "unmetThresholds": unmet,
        "cases": scores,
    })
}

fn rate_text(rate: Option<f64>) -> String {
    rate.map_or_else(|| "n/a".to_owned(), |rate| format!("{rate:.2}"))
}

fn case_check(score: &CaseScore) -> Check {
    Check {
        status: if score.is_failed() {
            Status::Failed
        } else {
            Status::Ok
        },
        name: format!("{}. {}", score.case, score.tool),
        value: format!(
            "{}: recall {:.2}, reciprocal rank {:.2}, freshness {}, {} results, {} ms, {}",
            score.query,
            score.recall,
            score.reciprocal_rank,
            rate_text(score.freshness),
            score.result_count,
            score.elapsed_ms,
            plural(score.credits, "credit")
        ),
    }
}

fn case_problem(score: &CaseScore) -> Problem {
    let what = if score.error.is_some() {
        "the call failed"
    } else {
        "no expected result came back"
    };
    Problem {
        what: format!("case {}, {}: {what}", score.case, score.query),
        causes: score
            .missing
            .iter()
            .map(|missing| format!("missing {missing}"))
            .collect(),
        code: score.error.clone().unwrap_or_default(),
        ..Problem::default()
    }
}

fn scores_note(summary: &EvalSummary, planned: u64) -> String {
    let freshness = summary.freshness.map_or_else(
        || "n/a".to_owned(),
        |rate| format!("{rate:.4} over {} cases", summary.freshness_case_count),
    );
    format!(
        "Hit rate {:.4}, mean recall {:.4}, mean reciprocal rank {:.4}, freshness {freshness}, latency p50 {} ms and p95 {} ms, {} of {planned} planned credits spent.",
        summary.hit_rate,
        summary.mean_recall,
        summary.mean_reciprocal_rank,
        summary.latency_p50_ms,
        summary.latency_p95_ms,
        summary.credits_spent
    )
}

fn report_of(
    run: &Run,
    summary: &EvalSummary,
    planned: u64,
    unmet: &[String],
    failure: Option<&(u8, String)>,
) -> Report {
    let failed_cases = run.scores.iter().filter(|score| score.is_failed());
    let mut problems: Vec<(Status, Problem)> = failed_cases
        .map(|score| (Status::Failed, case_problem(score)))
        .collect();
    problems.extend(unmet.iter().map(|bar| {
        let problem = Problem {
            what: bar.clone(),
            ..Problem::default()
        };
        (Status::Failed, problem)
    }));
    if let Some((_, message)) = failure.filter(|_| run.stopped_by.is_some()) {
        problems.push((Status::Failed, crate::output::problem_from(message)));
    }
    let result = match (failure, problems.is_empty()) {
        (Some(_), _) => Status::Failed,
        (None, false) => Status::Warning,
        (None, true) => Status::Ok,
    };
    Report {
        title: format!("ownserp {} eval", ownserp_core::VERSION),
        sections: vec![
            Section {
                heading: "Cases",
                checks: run.scores.iter().map(case_check).collect(),
                note: String::new(),
            },
            Section {
                heading: "Scores",
                checks: Vec::new(),
                note: scores_note(summary, planned),
            },
        ],
        not_run: Vec::new(),
        not_run_reason: String::new(),
        problems,
        result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::fixtures::at_both_widths;

    fn score(case: usize, is_hit: bool, error: Option<&str>) -> CaseScore {
        let mut score = CaseScore::default();
        score.case = case;
        score.query = "rust \"async\"".to_owned();
        score.tool = "search".to_owned();
        score.is_hit = is_hit;
        score.recall = if is_hit { 1.0 } else { 0.0 };
        score.reciprocal_rank = if is_hit { 0.5 } else { 0.0 };
        score.freshness = None;
        score.result_count = 10;
        score.elapsed_ms = 120;
        score.credits = 1;
        score.missing = if is_hit {
            Vec::new()
        } else {
            vec!["a.example".to_owned()]
        };
        score.error = error.map(str::to_owned);
        score
    }

    fn run_of(scores: Vec<CaseScore>, stopped_by: Option<u8>) -> Run {
        Run { scores, stopped_by }
    }

    #[test]
    fn a_plan_over_the_credit_cap_is_refused_before_any_call() {
        assert_eq!(over_max_credits(3, 3, 3), None);
        let refusal = over_max_credits(4, 3, 2).expect("refused");
        assert!(
            refusal.contains("plans 4 credits over 2 cases"),
            "{refusal}"
        );
        assert!(refusal.contains("--max-credits 3"), "{refusal}");
        assert!(refusal.contains("Nothing was spent"), "{refusal}");
    }

    #[test]
    fn a_missed_threshold_exits_one_and_names_the_threshold() {
        let scores = vec![score(1, true, None), score(2, false, None)];
        let summary = ownserp_core::summarize(&scores);
        let unmet = summary.unmet_thresholds(&{
            let mut thresholds = ownserp_core::EvalThresholds::default();
            thresholds.min_hit_rate = Some(0.9);
            thresholds
        });
        let run = run_of(scores, None);
        let (code, message) = failure_of(&run, &summary, 2, &unmet).expect("a failure");
        assert_eq!(code, exit::FAILURE);
        assert!(
            message.starts_with("threshold not met: hit rate 0.5"),
            "{message}"
        );
        assert_eq!(failure_of(&run, &summary, 2, &[]), None);
    }

    #[test]
    fn one_failed_call_exits_with_the_code_of_the_first_error() {
        let scores = vec![
            score(1, true, None),
            score(2, false, Some("ownserp.rate_limited")),
            score(3, false, Some("ownserp.upstream_failed")),
        ];
        let summary = ownserp_core::summarize(&scores);
        let failed = run_of(scores, None);
        let (code, message) = failure_of(&failed, &summary, 3, &[]).expect("a failure");
        assert_eq!(code, exit::REFUSED);
        assert!(message.starts_with("2 of 3 calls failed"), "{message}");
        assert!(message.contains("ownserp.rate_limited"), "{message}");
    }

    #[test]
    fn a_stop_signal_exits_with_its_code_and_counts_the_cases_that_ran() {
        let scores = vec![score(1, true, None)];
        let summary = ownserp_core::summarize(&scores);
        let stopped = run_of(scores, Some(143));
        let (code, message) = failure_of(&stopped, &summary, 3, &[]).expect("a failure");
        assert_eq!(code, 143);
        assert!(
            message.contains("interrupted after 1 of 3 cases"),
            "{message}"
        );
    }

    #[test]
    fn the_report_names_each_case_the_scores_and_the_credits_spent() {
        let scores = vec![
            score(1, true, None),
            score(2, false, Some("ownserp.upstream_failed")),
            score(3, false, None),
        ];
        let summary = ownserp_core::summarize(&scores);
        let run = run_of(scores, None);
        let failure = failure_of(&run, &summary, 3, &[]);
        let mut report = report_of(&run, &summary, 3, &[], failure.as_ref());
        report.title = "ownserp 0.0.0 eval".to_owned();
        insta::assert_snapshot!("eval", at_both_widths(|page| page.report(&report)));
        let value = report_json(&run.scores, &summary, 3, 5, &["hit rate".to_owned()]);
        assert_eq!(value["summary"]["creditsSpent"], 3);
        assert_eq!(value["plannedCredits"], 3);
        assert_eq!(value["maxCredits"], 5);
        assert_eq!(value["cases"][1]["error"], "ownserp.upstream_failed");
        assert_eq!(value["unmetThresholds"][0], "hit rate");
    }

    #[test]
    fn a_missed_case_without_a_threshold_is_a_warning_and_no_failure() {
        let scores = vec![score(1, true, None), score(2, false, None)];
        let summary = ownserp_core::summarize(&scores);
        let run = run_of(scores, None);
        assert_eq!(
            report_of(&run, &summary, 2, &[], None).result,
            Status::Warning
        );
    }
}
