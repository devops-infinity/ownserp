use std::sync::{Arc, OnceLock};

use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    CancellationToken, CaseScore, EvalSummary, GoldenCase, Ledger, OwnserpHandler, Settings,
    ToolContext, stop_signal,
};

use crate::cli::EvalArgs;
use crate::exit::{self, CommandExit};
use crate::output;
use crate::runtime;

#[derive(Debug)]
struct Run {
    scores: Vec<CaseScore>,
    stopped_by: Option<u8>,
}

fn over_budget(planned: u64, max_credits: u64, case_count: usize) -> Option<String> {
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
    if let Some(refusal) = over_budget(planned, args.max_credits, cases.len()) {
        return Err(CommandExit::usage(refusal));
    }
    let thresholds = args.thresholds();
    let settings = Settings::load(args.paths.into_overrides())?;
    let context = ToolContext::new(settings)?;
    let ledger = context.ledger().clone();
    let handler = OwnserpHandler::from_context(context, None)?;
    let run = run_cases(&handler, &cases)?;
    flush_before_exit(&ledger);
    drop(handler);
    drop(ledger);
    let summary = ownserp_core::summarize(&run.scores);
    let unmet = summary.unmet_thresholds(&thresholds);
    let value = report_json(&run.scores, &summary, planned, args.max_credits, &unmet);
    let lines = report_lines(&run.scores, &summary, planned);
    let printed = output::print(args.json, &value, &lines);
    output::finish_after_print(verdict(&run, &summary, cases.len(), &unmet), printed)
}

fn run_cases(handler: &OwnserpHandler, cases: &[GoldenCase]) -> anyhow::Result<Run> {
    let runtime = runtime::current_thread()?;
    Ok(runtime::block_on_and_stop(runtime, async {
        let cancellation = CancellationToken::new();
        let watcher = cancellation.clone();
        let stopped_by = Arc::new(OnceLock::new());
        let first_signal = Arc::clone(&stopped_by);
        let interrupt = tokio::spawn(async move {
            let _ = first_signal.set(stop_signal().await);
            watcher.cancel();
        });
        let mut scores = Vec::with_capacity(cases.len());
        for (index, case) in cases.iter().enumerate() {
            if cancellation.is_cancelled() {
                break;
            }
            let position = index.saturating_add(1);
            scores.push(ownserp_core::run_case(handler, case, position, &cancellation).await);
        }
        interrupt.abort();
        Run {
            scores,
            stopped_by: stopped_by.get().copied(),
        }
    }))
}

fn flush_before_exit(ledger: &Ledger) {
    if let Err(error) = ledger.flush() {
        output::report(&format!(
            "warning: the ledger could not be written before exit ({error}); rows still queued may be lost"
        ));
    }
}

fn verdict(
    run: &Run,
    summary: &EvalSummary,
    case_count: usize,
    unmet: &[String],
) -> anyhow::Result<()> {
    if let Some(code) = run.stopped_by {
        return Err(CommandExit::error(
            code,
            format!(
                "interrupted after {} of {case_count} cases; the report covers the cases that ran",
                run.scores.len()
            ),
        ));
    }
    if summary.case_count > 0 && summary.error_count == summary.case_count {
        let first_code = run
            .scores
            .iter()
            .find_map(|score| score.error.as_deref())
            .unwrap_or_default();
        return Err(CommandExit::error(
            exit::code_for(first_code),
            format!(
                "every case failed, the first with {first_code}; the report names each error code"
            ),
        ));
    }
    if unmet.is_empty() {
        Ok(())
    } else {
        Err(CommandExit::error(
            exit::FAILURE,
            format!("threshold not met: {}", unmet.join("; ")),
        ))
    }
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

fn case_line(score: &CaseScore) -> String {
    let status = if score.is_failed() { "FAIL" } else { "PASS" };
    let mut parts = vec![
        format!("hit {}", if score.is_hit { "yes" } else { "no" }),
        format!("recall {:.2}", score.recall),
        format!("reciprocal rank {:.2}", score.reciprocal_rank),
        format!("freshness {}", rate_text(score.freshness)),
        format!("{} results", score.result_count),
        format!("{} ms", score.elapsed_ms),
        format!("{} credits", score.credits),
    ];
    if let Some(code) = &score.error {
        parts.push(format!("error {code}"));
    }
    if !score.missing.is_empty() {
        parts.push(format!("missing {:?}", score.missing));
    }
    format!(
        "{status} case {} ({} {:?}): {}",
        score.case,
        score.tool,
        score.query,
        parts.join(", ")
    )
}

fn report_lines(scores: &[CaseScore], summary: &EvalSummary, planned: u64) -> Vec<String> {
    let freshness = summary.freshness.map_or_else(
        || "n/a".to_owned(),
        |rate| format!("{rate:.4} over {} cases", summary.freshness_case_count),
    );
    let failed = if summary.failed_cases.is_empty() {
        "none".to_owned()
    } else {
        summary
            .failed_cases
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines: Vec<String> = scores.iter().map(case_line).collect();
    lines.extend([
        format!(
            "cases: {}, errors: {}",
            summary.case_count, summary.error_count
        ),
        format!("hit rate: {:.4}", summary.hit_rate),
        format!("mean recall: {:.4}", summary.mean_recall),
        format!("mean reciprocal rank: {:.4}", summary.mean_reciprocal_rank),
        format!("freshness: {freshness}"),
        format!(
            "latency: p50 {} ms, p95 {} ms",
            summary.latency_p50_ms, summary.latency_p95_ms
        ),
        format!(
            "credits spent: {} of {planned} planned",
            summary.credits_spent
        ),
        format!("failed cases: {failed}"),
    ]);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(case: usize, hit: bool, error: Option<&str>) -> CaseScore {
        let mut score = CaseScore::default();
        score.case = case;
        score.query = "rust \"async\"".to_owned();
        score.tool = "search".to_owned();
        score.is_hit = hit;
        score.recall = if hit { 1.0 } else { 0.0 };
        score.reciprocal_rank = if hit { 0.5 } else { 0.0 };
        score.freshness = None;
        score.result_count = 10;
        score.elapsed_ms = 120;
        score.credits = 1;
        score.missing = if hit {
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

    fn code_and_message(result: anyhow::Result<()>) -> (u8, String) {
        let error = result.expect_err("refused");
        let command_exit = error.downcast_ref::<CommandExit>().expect("command exit");
        (
            command_exit.code,
            command_exit.message.clone().unwrap_or_default(),
        )
    }

    #[test]
    fn a_plan_over_the_credit_cap_is_refused_before_any_call() {
        assert_eq!(over_budget(3, 3, 3), None);
        let refusal = over_budget(4, 3, 2).expect("refused");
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
        let (code, message) = code_and_message(verdict(&run, &summary, 2, &unmet));
        assert_eq!(code, exit::FAILURE);
        assert!(
            message.starts_with("threshold not met: hit rate 0.5"),
            "{message}"
        );
        assert!(verdict(&run, &summary, 2, &[]).is_ok());
    }

    #[test]
    fn every_failed_case_exits_with_the_code_of_the_first_error() {
        let scores = vec![
            score(1, false, Some("ownserp.budget_refused")),
            score(2, false, Some("ownserp.upstream_failed")),
        ];
        let summary = ownserp_core::summarize(&scores);
        let failed = run_of(scores, None);
        let (code, message) = code_and_message(verdict(&failed, &summary, 2, &[]));
        assert_eq!(code, exit::REFUSED);
        assert!(message.contains("ownserp.budget_refused"), "{message}");
    }

    #[test]
    fn a_stop_signal_exits_with_its_code_and_counts_the_cases_that_ran() {
        let scores = vec![score(1, true, None)];
        let summary = ownserp_core::summarize(&scores);
        let stopped = run_of(scores, Some(143));
        let (code, message) = code_and_message(verdict(&stopped, &summary, 3, &[]));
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
        ];
        let summary = ownserp_core::summarize(&scores);
        let lines = report_lines(&scores, &summary, 2);
        let first = "PASS case 1 (search \"rust \\\"async\\\"\"): hit yes";
        assert!(lines[0].starts_with(first), "{lines:?}");
        assert!(lines[1].starts_with("FAIL case 2"), "{lines:?}");
        assert!(
            lines[1].contains("error ownserp.upstream_failed"),
            "{lines:?}"
        );
        assert!(lines[1].contains("missing [\"a.example\"]"), "{lines:?}");
        assert!(lines.contains(&"hit rate: 0.5000".to_owned()), "{lines:?}");
        assert!(lines.contains(&"freshness: n/a".to_owned()), "{lines:?}");
        assert!(
            lines.contains(&"credits spent: 2 of 2 planned".to_owned()),
            "{lines:?}"
        );
        assert!(lines.contains(&"failed cases: 2".to_owned()), "{lines:?}");
        let value = report_json(&scores, &summary, 2, 5, &["hit rate".to_owned()]);
        assert_eq!(value["summary"]["hitRate"], 0.5);
        assert_eq!(value["summary"]["creditsSpent"], 2);
        assert_eq!(value["plannedCredits"], 2);
        assert_eq!(value["maxCredits"], 5);
        assert_eq!(value["cases"][1]["error"], "ownserp.upstream_failed");
        assert_eq!(value["unmetThresholds"][0], "hit rate");
    }
}
