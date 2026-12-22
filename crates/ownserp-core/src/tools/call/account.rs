use rmcp::model::CallToolResult;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::record::{
    Attempt, Payload, args_hash, finish_free, hold_caller_call, measure, placeholder_cost,
    recorded_holding, shaped, tool_result,
};
use crate::caller_policy;
use crate::client::{AccountProbe, HEALTH_PATH, HealthProbe};
use crate::cost::usd_for_credits;
use crate::error::{Error, HEALTH_RETRY_REMEDY, Result, code};
use crate::ledger::{BudgetView, Totals};
use crate::projection::usd_text;
use crate::response::{
    LedgerHealth, Note, StatusOutput, ToolUsage, UsageOutput, note, note_clauses,
};
use crate::text::{self, LABEL_CHARS};
use crate::tools::args::{StatusArgs, UsageArgs};
use crate::tools::specs::STATUS_TOOL;
use crate::utc::SECONDS_PER_DAY;

pub(super) async fn status(
    context: &ToolContext,
    _args: StatusArgs,
    cancellation: &CancellationToken,
) -> Result<CallToolResult> {
    let hashed = args_hash(context, &Value::Object(Map::new()))?;
    let attempt = Attempt::new(STATUS_TOOL, HEALTH_PATH, &hashed, 0);
    let mut hold = hold_caller_call(context).await?;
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
    let health = recorded_holding(context, &attempt, &mut hold, outcome).await?;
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
        notes: Vec::new(),
    };
    let payload = Payload::measured(shaped(&output)?)?;
    finish_free(
        context,
        &attempt,
        hold,
        response_bytes as u64,
        payload,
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
    let budget = context
        .settings
        .session_budget_credits()
        .map(crate::Credits::get);
    let own = caller_policy::scoped_ruled_caller();
    let reads = read_totals(context, budget, own.clone()).await;
    let per_tool = tool_usage(&reads.totals);
    let (live_balance, live_balance_error) = match (args.live.unwrap_or(false), &own) {
        (false, _) => (None, None),
        (true, None) => live_balance(context, cancellation).await,
        (true, Some(caller)) => (
            None,
            Some(format!(
                "the account balance is the operator's, and the caller {caller} has an entry in callers.json"
            )),
        ),
    };
    let ledger = ledger_health(context, reads.is_stale());
    let lost = ledger.lost;
    let totals = &reads.totals;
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
        live_balance,
        live_balance_error,
        ledger: Some(ledger),
        notes: reads
            .moved_aside_ledger
            .as_deref()
            .map(moved_aside_note)
            .into_iter()
            .collect(),
    };
    let payload = shaped(&output)?;
    Ok(tool_result(payload, usage_text(&output, &reads, lost)))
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
    are_totals_stale: bool,
    is_own: bool,
    claims_unread: Option<String>,
    moved_aside_ledger: Option<String>,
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
    line.push_str(&budget_text(reads));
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
    line.push_str(&note_clauses(&output.notes));
    line
}

fn moved_aside_note(archive: &str) -> Note {
    Note::new(
        note::LEDGER_MOVED_ASIDE,
        format!(
            "the ledger was damaged in the last 24 hours, so it was moved aside as {archive} and a new chain carries the credits of every row that could still be read"
        ),
        "go on as usual; a call whose row could not be read is missing from these totals",
    )
}

fn budget_text(reads: &Reads) -> String {
    let view = &reads.view;
    let mut text = String::new();
    if let Some(remaining) = view.remaining {
        text.push_str(&format!("; {remaining} credits left in the budget"));
        if reads.claims_unread.is_some() {
            text.push_str(" by this process's count alone");
        }
    }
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
    let caps = caller_policy::scoped_caps();
    let is_own = own.is_some();
    let read = tokio::task::spawn_blocking(move || {
        let totals = match &own {
            Some(caller) => ledger.caller_totals(caller),
            None => ledger.totals(),
        };
        let view = ledger.budget_view_for(budget, caps.as_ref());
        let moved_aside_ledger =
            crate::ledger::newest_damaged_ledger_within(ledger.path(), SECONDS_PER_DAY);
        (totals, view, moved_aside_ledger)
    })
    .await;
    match read {
        Ok((totals, view, moved_aside_ledger)) => Reads {
            moved_aside_ledger,
            ..settle_reads(context, budget, totals, view, is_own)
        },
        Err(join_error) => {
            tracing::warn!(
                %join_error,
                "the ledger task failed; reporting the last known snapshot"
            );
            Reads {
                totals: last_known_totals(context, is_own),
                view: context.ledger.last_known_budget_view(budget),
                are_totals_stale: true,
                is_own,
                claims_unread: Some("the ledger task failed".to_owned()),
                moved_aside_ledger: None,
            }
        }
    }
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
                "the budget could not be read with the other processes' claims; reporting this process's share only"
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
        claims_unread,
        moved_aside_ledger: None,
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
        let policy =
            std::sync::Arc::new(caller_policy::CallerPolicy::load(&settings).expect("policy"));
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
    async fn usage_says_that_a_damaged_ledger_was_moved_aside_for_one_day() {
        use super::super::record::{Attempt, append_call_or_log};
        let (scratch, context) = budgeted("usage-moved-aside");
        let attempt = Attempt::new("search", "/search", "hash", 3);
        append_call_or_log(&context, attempt.success(Some(3), 0), None).await;
        let (_, clean) = usage_of(&context).await;
        assert!(clean["notes"].is_null(), "{clean}");
        let path = context.ledger.path().to_path_buf();
        let text = std::fs::read_to_string(&path).expect("ledger");
        std::fs::write(&path, format!("{text}{{broken}}\n")).expect("damage");
        let (text, body) = usage_of(&context).await;
        assert_eq!(body["credits"], 3, "{body}");
        assert_eq!(body["budgetRemaining"], 7, "{body}");
        assert_eq!(body["notes"][0]["code"], "ledger_moved_aside", "{body}");
        assert!(text.contains("-damaged.jsonl"), "{text}");
        assert!(
            !text.contains(&scratch.path().display().to_string()),
            "{text}"
        );
        let moved = crate::ledger::damaged_ledgers(&path);
        std::fs::rename(&moved[0], scratch.join("calls-1-damaged.jsonl")).expect("an old one");
        let (_, later) = usage_of(&context).await;
        assert!(later["notes"].is_null(), "{later}");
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
                context.ledger.budget_view_for(None, None),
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
                live_balance: None,
                live_balance_error: None,
                ledger: None,
                notes: Vec::new(),
            };
            usage_text(&output, &reads, 0)
        };
        assert!(line(true).contains("could not be read"), "{}", line(true));
        assert!(!line(true).contains("snapshot"), "{}", line(true));
        assert!(line(false).contains("last known snapshot"));
    }

    #[tokio::test]
    async fn usage_names_the_unread_claims_instead_of_a_silent_budget() {
        let (scratch, context) = budgeted("usage-claims-unread");
        let board = scratch.path().join("calls.reservations.jsonl");
        std::fs::write(&board, b"{\"v\":9,\"lane\":\"x\"}\n").expect("a newer claim");
        let (text, body) = usage_of(&context).await;
        assert!(
            text.contains("10 credits left in the budget by this process's count alone"),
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
            format!("{{\"owner\":\"killed\",\"credits\":2,\"ts_unix_ms\":{stamp}}}\n"),
        )
        .expect("plant an expired claim");
        drop(
            context
                .ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(10))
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
            format!("{{\"owner\":\"killed\",\"credits\":4,\"ts_unix_ms\":{stamp}}}\n"),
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
                .reserve(crate::Credits::new(1), crate::Credits::new(10))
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
