use std::path::Path;

use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::record::{
    Attempt, Payload, args_hash, finish_free, measure, placeholder_cost, recorded, shaped,
    tool_result,
};
use super::{ToolContext, sub_call_refusal};
use crate::caller_policy::{self, ScopedNumbers};
use crate::client::{AccountProbe, HEALTH_PATH, HealthProbe};
use crate::cost::usd_for_credits;
use crate::error::{Error, HEALTH_RETRY_REMEDY, Result, code};
use crate::ledger::{BudgetView, ChainUse, Totals};
use crate::numbers::{ReferenceNumber, settings_numbers};
use crate::projection::usd_text;
use crate::response::{LedgerHealth, StatusOutput, ToolUsage, UsageOutput};
use crate::text::{self, LABEL_CHARS};
use crate::tools::args::{StatusArgs, UsageArgs};
use crate::tools::specs::{STATUS_TOOL, USAGE_TOOL};
use crate::work_states::{self, Problem, RunningCall};

const MOST_OVER_SHOWN: usize = 10;

pub(super) async fn status(
    context: &ToolContext,
    _args: StatusArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let hashed = args_hash(context, &Value::Object(Map::new()))?;
    let attempt = Attempt::new(STATUS_TOOL, HEALTH_PATH, &hashed, 0);
    let outcome = match context.client.health(cancellation).await {
        HealthProbe::Answered(answer) => Ok(answer),
        HealthProbe::Cancelled => Err(Error::Cancelled),
        HealthProbe::Rejected { status } => Err(health_failure(format!(
            "api.serper.dev/health answered {status}"
        ))),
        HealthProbe::Failed { reason } => Err(health_failure(format!(
            "api.serper.dev/health did not answer: {reason}"
        ))),
    };
    let health = recorded(context, &attempt, outcome).await?;
    let service_status = health
        .get("status")
        .and_then(Value::as_str)
        .map(|raw| text::clean(raw, LABEL_CHARS));
    let info = health.get("info").cloned();
    let response_bytes = measure(&health)?;
    let output = StatusOutput {
        status: service_status.clone(),
        info,
        cost: placeholder_cost(),
        problems: Vec::new(),
        notes: Vec::new(),
    };
    let payload = Payload::measured(shaped(&output)?)?;
    finish_free(
        context,
        &attempt,
        response_bytes as u64,
        payload,
        Vec::new(),
        |_| {
            format!(
                "service status: {}",
                service_status.as_deref().unwrap_or("unknown")
            )
        },
    )
    .await
}

fn health_failure(message: String) -> Error {
    Error::Refused {
        code: code::UPSTREAM_FAILED,
        message,
        remedy: HEALTH_RETRY_REMEDY,
    }
}

pub(super) async fn usage(
    context: &ToolContext,
    args: UsageArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let scoped = caller_policy::scoped_numbers();
    let power_credits = scoped
        .as_ref()
        .and_then(|scoped| scoped.numbers.power_credits);
    let budget = power_credits.or_else(|| {
        context
            .settings
            .session_budget_credits()
            .map(crate::Credits::get)
    });
    let own = caller_policy::scoped_ruled_caller();
    let mut reads = read_totals(context, budget, own.clone()).await;
    let per_tool = tool_usage(&reads.totals);
    let (live_balance, live_balance_error) = match (args.live.unwrap_or(false), &own) {
        (false, _) => (None, None),
        (true, None) => live_balance(context, cancellation).await,
        (true, Some(caller)) => (
            None,
            Some(format!(
                "not read: the account balance is the operator's, and the caller {caller} has an entry in callers.json"
            )),
        ),
    };
    let ledger = ledger_health(context, reads.is_stale());
    let lost = ledger.lost;
    let totals = reads.totals.clone();
    let output = UsageOutput {
        version: crate::VERSION.to_owned(),
        calls: totals.calls,
        error_count: totals.errors,
        credits: totals.credits,
        usd: usd_for_credits(
            totals.credits,
            context.settings.pack(),
            context.settings.usd_per_1k(),
        ),
        tokens: totals.tokens,
        tokens_saved: totals.tokens_saved,
        cache_hits: totals.cache_hits,
        per_tool,
        budget_credits: reads.view.budget,
        budget_remaining: reads.view.remaining,
        reference_numbers: reference_numbers(context, scoped.as_ref(), reads.chain.as_ref()),
        live_balance,
        live_balance_error,
        ledger: Some(ledger),
        running_calls: std::mem::take(&mut reads.running_calls),
        problems: std::mem::take(&mut reads.problems),
    };
    let payload = shaped(&output)?;
    Ok(tool_result(payload, usage_text(&output, &reads, lost)))
}

fn reference_numbers(
    context: &ToolContext,
    scoped: Option<&ScopedNumbers>,
    chain: Option<&ChainUse>,
) -> Vec<ReferenceNumber> {
    let mut found = scoped.map_or_else(Vec::new, |scoped| {
        let day = chain.and_then(|chain| chain.days.get(&scoped.caller).copied());
        scoped.numbers.with_use(Some(scoped.minute_calls), day)
    });
    let power_credits = scoped.and_then(|scoped| scoped.numbers.power_credits);
    found.extend(settings_numbers(&context.settings, power_credits, chain));
    found
}

fn tool_usage(totals: &Totals) -> Vec<ToolUsage> {
    totals
        .per_tool
        .iter()
        .map(|(tool, entry)| ToolUsage {
            tool: text::clean(tool, LABEL_CHARS),
            calls: entry.calls,
            credits: entry.credits,
            tokens: entry.tokens,
            cache_hits: entry.cache_hits,
        })
        .collect()
}

#[derive(Debug)]
struct Reads {
    totals: Totals,
    view: BudgetView,
    chain: Option<ChainUse>,
    are_totals_stale: bool,
    is_own: bool,
    claims_unread: Option<String>,
    running_calls: Vec<RunningCall>,
    problems: Vec<Problem>,
    left_out_problems: usize,
}

impl Reads {
    const fn is_stale(&self) -> bool {
        self.are_totals_stale || self.claims_unread.is_some()
    }
}

fn usage_text(output: &UsageOutput, reads: &Reads, lost: u64) -> String {
    let mut line = format!(
        "{} calls; {} credits ({}); {} tokens, {} saved",
        output.calls,
        output.credits,
        usd_text(output.usd),
        output.tokens,
        output.tokens_saved
    );
    for number in &output.reference_numbers {
        line.push_str(&format!("; {}", number.text()));
    }
    if !output.reference_numbers.is_empty() && reads.chain.is_none() {
        line.push_str("; how much of these numbers is used could not be read from the ledger");
    }
    if let Some(credits) = output.live_balance {
        line.push_str(&format!("; the account holds {credits} credits"));
    }
    if let Some(reason) = &output.live_balance_error {
        line.push_str(&format!("; the account balance was {reason}"));
    }
    if let Some(ledger) = output.ledger.as_ref().filter(|ledger| !ledger.healthy) {
        line.push_str(&format!(
            "; the ledger cannot be written now, and {} rows wait in memory",
            ledger.queued
        ));
    }
    line.push_str(&held_text(reads));
    if reads.are_totals_stale {
        line.push_str(if reads.is_own {
            "; this caller's rows could not be read, so its figures show 0 here; call usage again in a moment"
        } else {
            "; the ledger totals are the last known snapshot"
        });
    }
    if lost > 0 {
        line.push_str(&format!("; {lost} earlier calls could not be recorded"));
    }
    if !output.running_calls.is_empty() {
        line.push_str(&format!(
            "; {} paid calls run now",
            output.running_calls.len()
        ));
    }
    let open = || output.problems.iter().filter(|problem| problem.is_open);
    if open().next().is_none() {
        line.push_str("; no open problems");
    }
    for problem in open() {
        line.push_str(&format!("\nOwnSERP problem: {}", problem.line()));
    }
    let over = output.problems.len().saturating_sub(open().count());
    if over > 0 {
        line.push_str(&format!(
            "\n{over} of the problems in the member problems are over"
        ));
        if reads.left_out_problems > 0 {
            line.push_str(&format!(
                ", and ownserp doctor --json holds {} older ones",
                reads.left_out_problems
            ));
        }
    }
    line
}

fn held_text(reads: &Reads) -> String {
    let view = &reads.view;
    let mut text = String::new();
    if let Some(reason) = &reads.claims_unread {
        text.push_str(&format!(
            "; other processes' claims could not be read: {reason}"
        ));
    }
    if view.held_elsewhere > 0 {
        text.push_str(&format!(
            "; {} credits held by other processes",
            view.held_elsewhere
        ));
    }
    if view.expired_elsewhere > 0 {
        text.push_str(&format!(
            "; {} credits in expired claims of stopped processes count too and become abandoned rows once a server has seen them unrenewed for 120 seconds",
            view.expired_elsewhere
        ));
    }
    if view.abandoned > 0 {
        text.push_str(&format!(
            "; {} of the recorded credits are abandoned rows from calls that never finished, cleared only by `ownserp audit rotate`",
            view.abandoned
        ));
    }
    text
}

async fn read_totals(context: &ToolContext, budget: Option<u64>, own: Option<String>) -> Reads {
    let ledger = context.ledger.clone();
    let callers: Vec<String> = caller_policy::scoped_caller().into_iter().collect();
    let is_own = own.is_some();
    let callable: Vec<&str> = [STATUS_TOOL, USAGE_TOOL]
        .into_iter()
        .filter(|tool| sub_call_refusal(context, tool).is_none())
        .collect();
    let read = tokio::task::spawn_blocking(move || {
        let totals = match &own {
            Some(caller) => ledger.caller_totals(caller),
            None => ledger.totals(),
        };
        let view = ledger.budget_view(budget);
        let chain = ledger.chain_use(&callers).ok();
        let caller = callers.first().map(String::as_str);
        let ledger_dir = ledger.path().parent().unwrap_or_else(|| Path::new(""));
        let problems =
            work_states::problems_for(ledger_dir, caller, &|tool| callable.contains(&tool));
        let running_calls = work_states::running_calls(ledger_dir, caller);
        (totals, view, chain, problems, running_calls)
    })
    .await;
    match read {
        Ok((totals, view, chain, problems, running_calls)) => {
            let (problems, left_out_problems) = open_and_latest(problems);
            Reads {
                problems,
                left_out_problems,
                running_calls,
                chain,
                ..settle_reads(context, budget, totals, view, is_own)
            }
        }
        Err(join_error) => {
            tracing::warn!(
                %join_error,
                "the ledger task failed; reporting the last known snapshot"
            );
            Reads {
                totals: last_known_totals(context, is_own),
                view: context.ledger.last_known_budget_view(budget),
                chain: None,
                are_totals_stale: true,
                is_own,
                claims_unread: Some("the ledger task failed".to_owned()),
                left_out_problems: 0,
                problems: Vec::new(),
                running_calls: Vec::new(),
            }
        }
    }
}

/// Every open problem and the latest ones that are over, with the count of the older ones, so the answer stays short.
fn open_and_latest(problems: Vec<Problem>) -> (Vec<Problem>, usize) {
    let (mut shown, mut over): (Vec<Problem>, Vec<Problem>) =
        problems.into_iter().partition(|problem| problem.is_open);
    over.sort_by(|left, right| right.last_at.cmp(&left.last_at));
    let left_out = over.len().saturating_sub(MOST_OVER_SHOWN);
    over.truncate(MOST_OVER_SHOWN);
    shown.extend(over);
    (shown, left_out)
}

fn settle_reads(
    context: &ToolContext,
    budget: Option<u64>,
    totals: Result<Totals>,
    view: Result<BudgetView>,
    is_own: bool,
) -> Reads {
    if let Err(error) = &totals {
        tracing::warn!(
            %error,
            is_own,
            "the ledger totals could not be caught up; usage shows the last known snapshot, or 0 for one caller's own figures"
        );
    }
    let (view, claims_unread) = match view {
        Ok(view) => (view, None),
        Err(error) => {
            tracing::warn!(
                %error,
                "the other processes' claims could not be read; reporting this process's share only"
            );
            (
                context.ledger.last_known_budget_view(budget),
                Some(error.to_string()),
            )
        }
    };
    Reads {
        are_totals_stale: totals.is_err(),
        is_own,
        totals: totals.unwrap_or_else(|_| last_known_totals(context, is_own)),
        view,
        chain: None,
        claims_unread,
        left_out_problems: 0,
        problems: Vec::new(),
        running_calls: Vec::new(),
    }
}

fn last_known_totals(context: &ToolContext, is_own: bool) -> Totals {
    if is_own {
        Totals::default()
    } else {
        context.ledger.snapshot()
    }
}

async fn live_balance(
    context: &ToolContext,
    cancellation: &CancellationToken,
) -> (Option<u64>, Option<String>) {
    let unread = match context.client.account_probe(cancellation).await {
        AccountProbe::Answered {
            credits: Some(credits),
            ..
        } => return (Some(credits), None),
        AccountProbe::NoKey => "no API key is attached to this client".to_owned(),
        AccountProbe::Cancelled => "the account probe was cancelled".to_owned(),
        AccountProbe::Failed { reason } => format!("the account probe failed: {reason}"),
        AccountProbe::Answered { status, .. } if !(200..300).contains(&status) => {
            format!("the account probe answered {status}")
        }
        AccountProbe::Answered { .. } => "the account probe carried no credit balance".to_owned(),
    };
    (None, Some(format!("not read: {unread}")))
}

fn ledger_health(context: &ToolContext, is_stale: bool) -> LedgerHealth {
    LedgerHealth {
        healthy: context.ledger.healthy(),
        queued: context.ledger.queued(),
        queued_oldest_secs: context.ledger.queued_oldest_secs(),
        lost: context.ledger.lost(),
        lost_credits: context.ledger.lost_credits(),
        credits_stale: is_stale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    async fn usage_of(context: &ToolContext) -> (String, Value) {
        let args: UsageArgs = serde_json::from_value(serde_json::json!({})).expect("args");
        let result = usage(context, args, &CancellationToken::new())
            .await
            .expect("usage");
        let body = serde_json::to_value(&result).expect("json");
        let text = body["content"][0]["text"]
            .as_str()
            .expect("text")
            .to_owned();
        (text, body["structuredContent"].clone())
    }

    fn booking(label: &str) -> (ScratchDir, ToolContext) {
        let (scratch, mut context) = budgeted(label);
        context.ledger = crate::ledger::testing::open_booking(context.ledger.path());
        (scratch, context)
    }

    fn budgeted(label: &str) -> (ScratchDir, ToolContext) {
        let scratch = ScratchDir::new(label);
        std::fs::write(scratch.profile(), "session_budget_credits = 10\n").expect("profile");
        let context =
            ToolContext::new(settings_in(&scratch, &[], |overrides| overrides)).expect("context");
        (scratch, context)
    }

    #[tokio::test]
    async fn a_caller_with_a_policy_entry_sees_only_its_own_usage_and_no_account_balance() {
        use super::super::record::{Attempt, append_call_or_log};
        let scratch = ScratchDir::new("usage-own-rows");
        caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"creditsPerDay": 100}}}"#,
        );
        let store = scratch.join("tokens.json");
        let pairs = [
            (
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0918273645akblcmdneofpgqhr,beta:beta-token-5647382910zyxwvutsrqponm",
            ),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = settings_in(&scratch, &pairs, |overrides| overrides);
        let policy = std::sync::Arc::new(caller_policy::CallerPolicy::load(&settings));
        let context = ToolContext::new(settings).expect("context");
        for (caller, credits) in [("alpha", 2), ("beta", 3)] {
            caller_policy::acting_for(&policy, Some(caller), async {
                let attempt = Attempt::new("search", "/search", caller, credits);
                append_call_or_log(&context, attempt.success(Some(credits), 0), None).await;
            })
            .await;
        }
        let usage_as = |caller: Option<&'static str>, live: bool| {
            let (context, policy) = (&context, &policy);
            async move {
                let args: UsageArgs =
                    serde_json::from_value(serde_json::json!({"live": live})).expect("args");
                let result = caller_policy::acting_for(
                    policy,
                    caller,
                    usage(context, args, &CancellationToken::new()),
                )
                .await
                .expect("usage");
                serde_json::to_value(&result).expect("json")["structuredContent"].clone()
            }
        };
        let own = usage_as(Some("alpha"), true).await;
        assert_eq!(
            (own["calls"].clone(), own["credits"].clone()),
            (1.into(), 2.into()),
            "{own}"
        );
        assert!(own["liveBalance"].is_null(), "{own}");
        assert!(
            own["liveBalanceError"]
                .as_str()
                .unwrap_or_default()
                .contains("callers.json"),
            "{own}"
        );
        for caller in [Some("beta"), None] {
            let all = usage_as(caller, false).await;
            assert_eq!(
                (all["calls"].clone(), all["credits"].clone()),
                (2.into(), 5.into()),
                "{all}"
            );
        }
    }

    #[tokio::test]
    async fn usage_lists_a_damaged_ledger_that_was_moved_aside() {
        use super::super::record::{Attempt, append_call_or_log};
        let (scratch, context) = budgeted("usage-moved-aside");
        let attempt = Attempt::new("search", "/search", "hash", 3);
        append_call_or_log(&context, attempt.success(Some(3), 0), None).await;
        let (_, clean) = usage_of(&context).await;
        assert!(clean["problems"].is_null(), "{clean}");
        let path = context.ledger.path().to_path_buf();
        let text = std::fs::read_to_string(&path).expect("ledger");
        std::fs::write(&path, format!("{text}{{broken}}\n")).expect("damage");
        let (text, body) = usage_of(&context).await;
        assert_eq!(body["credits"], 3, "{body}");
        assert_eq!(body["budgetRemaining"], 7, "{body}");
        let problem = &body["problems"][0];
        assert_eq!(problem["code"], "file.moved_aside", "{body}");
        assert_eq!(problem["level"], "damaged", "{body}");
        assert_eq!(problem["isOpen"], true, "{body}");
        assert!(text.contains("-damaged.jsonl"), "{text}");
        assert!(
            !text.contains(&scratch.path().display().to_string()),
            "{text}"
        );
    }

    #[test]
    fn a_callers_figures_that_could_not_be_read_are_not_called_a_snapshot() {
        let scratch = ScratchDir::new("usage-own-unread");
        let context =
            ToolContext::new(settings_in(&scratch, &[], |overrides| overrides)).expect("context");
        let line = |is_own: bool| {
            let reads = settle_reads(
                &context,
                None,
                Err(Error::LedgerBusy("held".to_owned())),
                context.ledger.budget_view(None),
                is_own,
            );
            let output = UsageOutput {
                version: String::new(),
                calls: 0,
                error_count: 0,
                credits: 0,
                usd: None,
                tokens: 0,
                tokens_saved: 0,
                cache_hits: 0,
                per_tool: Vec::new(),
                budget_credits: None,
                budget_remaining: None,
                reference_numbers: Vec::new(),
                live_balance: None,
                live_balance_error: None,
                ledger: None,
                running_calls: Vec::new(),
                problems: Vec::new(),
            };
            usage_text(&output, &reads, 0)
        };
        assert!(line(true).contains("could not be read"), "{}", line(true));
        assert!(!line(true).contains("snapshot"), "{}", line(true));
        assert!(line(false).contains("last known snapshot"));
    }

    #[tokio::test]
    async fn usage_names_the_unread_claims_instead_of_hiding_them() {
        let (scratch, context) = budgeted("usage-claims-unread");
        let board = scratch.path().join("calls.reservations.jsonl");
        std::fs::write(&board, b"{\"v\":9,\"lane\":\"x\"}\n").expect("a newer claim");
        let (text, body) = usage_of(&context).await;
        assert!(
            text.contains("session_budget_credits is 10, with 0 used"),
            "{text}"
        );
        assert!(
            text.contains("other processes' claims could not be read: ")
                && text.contains("calls.reservations.jsonl was written by a newer"),
            "{text}"
        );
        assert!(
            !text.contains(&scratch.path().display().to_string()),
            "{text}"
        );
        assert_eq!(body["ledger"]["creditsStale"], true, "{body}");
        std::fs::remove_file(&board).expect("repair");
        let (text, body) = usage_of(&context).await;
        assert!(!text.contains("could not be read"), "{text}");
        assert_eq!(body["ledger"]["creditsStale"], false, "{body}");
    }

    #[tokio::test]
    async fn usage_reports_the_version_and_the_failed_calls_but_not_bookkeeping_rows() {
        use super::super::record::{Attempt, append_call_or_log, append_failure};
        let (scratch, context) = booking("usage-errors");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis()
            - 700_000;
        std::fs::write(
            scratch.path().join("calls.reservations.jsonl"),
            format!("{{\"v\":1,\"owner\":\"killed\",\"credits\":2,\"ts_unix_ms\":{stamp}}}\n"),
        )
        .expect("plant an expired claim");
        drop(
            context
                .ledger
                .reserve(crate::Credits::new(1))
                .expect("the claim becomes an abandoned row"),
        );
        let attempt = Attempt::new("search", "/search", "hash", 1);
        append_failure(&context, &attempt, &Error::InvalidArgs("q".to_owned())).await;
        append_failure(
            &context,
            &attempt,
            &Error::Upstream {
                status: 502,
                message: String::new(),
            },
        )
        .await;
        append_call_or_log(&context, attempt.success(Some(1), 0), None).await;
        let (_, body) = usage_of(&context).await;
        assert_eq!(body["version"], crate::VERSION, "{body}");
        assert_eq!(body["errorCount"], 2, "{body}");
        assert_eq!(body["calls"], 3, "{body}");
    }

    #[tokio::test]
    async fn usage_names_abandoned_credits_and_counts_only_real_calls() {
        let (scratch, context) = booking("usage-abandoned");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis();
        let stamp = now - 700_000;
        std::fs::write(
            scratch.path().join("calls.reservations.jsonl"),
            format!("{{\"v\":1,\"owner\":\"killed\",\"credits\":4,\"ts_unix_ms\":{stamp}}}\n"),
        )
        .expect("plant an expired claim");
        let (text, _) = usage_of(&context).await;
        assert!(
            text.contains("4 credits in expired claims of stopped processes"),
            "{text}"
        );
        drop(
            context
                .ledger
                .reserve(crate::Credits::new(1))
                .expect("the reservation records the claim"),
        );
        let (text, body) = usage_of(&context).await;
        assert!(
            text.starts_with("0 calls; 4 credits"),
            "an abandoned row is not a call: {text}"
        );
        assert!(
            text.contains("4 of the recorded credits are abandoned rows"),
            "{text}"
        );
        assert!(text.contains("`ownserp audit rotate`"), "{text}");
        assert_eq!(body["budgetRemaining"], 6, "{body}");
    }
}
