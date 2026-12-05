use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::config::{Settings, read_private_text_retrying};
use crate::cost::{Endpoint, SCRAPE_RESERVATION_CREDITS, research_credits};
use crate::error::{Error, Result};
use crate::server::lock;
use crate::text::tool_label;
use crate::token_store::TokenStore;
use crate::tools::args::{BatchArgs, RESEARCH_RESULT_COUNT, ResearchAngle, ResearchArgs};
use crate::tools::specs::{self, ToolKind};

pub(crate) const POLICY_FILE: &str = "callers.json";
const MAX_POLICY_BYTES: u64 = 64 * 1024;
const MAX_CALLS_PER_MINUTE: u32 = 100_000;
const MAX_CALLS_PER_DAY: u32 = 10_000_000;
const MAX_CREDITS_PER_DAY: u64 = 1_000_000_000;
const MINUTE: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(86_400);
const RECHECK_EVERY: Duration = Duration::from_secs(1);
const WARN_EVERY: Duration = Duration::from_secs(60);
const HELD_RETRY_SECS: u64 = 5;
const RESEARCH_ANGLES: [ResearchAngle; 5] = [
    ResearchAngle::Search,
    ResearchAngle::News,
    ResearchAngle::Scholar,
    ResearchAngle::Patents,
    ResearchAngle::Videos,
];
const POLICY_SHAPE: &str = r#"{"callers": {"<token name>": {"tools": ["search"], "callsPerMinute": 60, "callsPerDay": 5000, "creditsPerDay": 2000}}}"#;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PolicyFile {
    callers: BTreeMap<String, CallerRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CallerRule {
    tools: Option<Vec<String>>,
    calls_per_minute: Option<u32>,
    calls_per_day: Option<u32>,
    credits_per_day: Option<u64>,
}

impl CallerRule {
    fn allows(&self, tool: &str) -> bool {
        self.tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|allowed| allowed == tool))
    }

    const fn counts_calls(&self) -> bool {
        self.calls_per_minute.is_some()
            || self.calls_per_day.is_some()
            || self.credits_per_day.is_some()
    }
}

#[derive(Debug, Clone, Copy)]
struct Usage {
    minute_started: Instant,
    minute_calls: u32,
    day_started: Instant,
    day_calls: u32,
    day_credits: u64,
    held_credits: u64,
}

impl Usage {
    const fn starting(now: Instant) -> Self {
        Self {
            minute_started: now,
            minute_calls: 0,
            day_started: now,
            day_calls: 0,
            day_credits: 0,
            held_credits: 0,
        }
    }

    fn roll(&mut self, now: Instant) {
        if now.saturating_duration_since(self.minute_started) >= MINUTE {
            self.minute_started = now;
            self.minute_calls = 0;
        }
        if now.saturating_duration_since(self.day_started) >= DAY {
            self.day_started = now;
            self.day_calls = 0;
            self.day_credits = 0;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    length: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

#[derive(Debug, Default)]
struct PolicyState {
    rules: Arc<BTreeMap<String, CallerRule>>,
    stamp: Option<FileStamp>,
    checked_at: Option<Instant>,
    warned_at: Option<Instant>,
    usage: HashMap<String, Usage>,
}

#[derive(Debug)]
struct PolicySource {
    path: PathBuf,
    store: PathBuf,
    static_names: Vec<String>,
    enabled_tools: Vec<&'static str>,
}

impl PolicySource {
    fn from_settings(settings: &Settings) -> Option<Self> {
        let store = settings.token_store()?;
        Some(Self {
            path: store.parent()?.join(POLICY_FILE),
            store: store.to_path_buf(),
            static_names: settings.static_token_names(),
            enabled_tools: specs::enabled_specs(settings)
                .into_iter()
                .map(|spec| spec.name)
                .collect(),
        })
    }

    fn label(&self) -> String {
        format!("caller policy {}", self.path.display())
    }

    fn read(&self) -> Result<BTreeMap<String, CallerRule>> {
        if let Err(error) = std::fs::symlink_metadata(&self.path)
            && error.kind() == std::io::ErrorKind::NotFound
        {
            return Ok(BTreeMap::new());
        }
        let label = self.label();
        let raw = read_private_text_retrying(&self.path, &label, MAX_POLICY_BYTES)?;
        let file: PolicyFile = serde_json::from_str(&raw).map_err(|error| {
            Error::Config(format!(
                "{label} is not valid caller policy JSON ({error}); write it as {POLICY_SHAPE}, leaving out any limit a caller does not need, or remove the file"
            ))
        })?;
        let names = self.caller_names()?;
        for (caller, rule) in &file.callers {
            self.check_rule(&label, caller, rule, &names)?;
        }
        Ok(file.callers)
    }

    fn caller_names(&self) -> Result<Vec<String>> {
        let store = TokenStore::load(&self.store)?;
        let mut names = self.static_names.clone();
        names.extend(store.tokens().iter().map(|token| token.name().to_owned()));
        Ok(names)
    }

    fn check_rule(
        &self,
        label: &str,
        caller: &str,
        rule: &CallerRule,
        names: &[String],
    ) -> Result<()> {
        if !names.iter().any(|name| name == caller) {
            return Err(Error::Config(format!(
                "{label} names the caller {}, but no bearer token has that name; use a name that ownserp token list shows or that OWNSERP_BEARER_TOKENS or the bearer token file gives, or remove that entry",
                tool_label(caller)
            )));
        }
        if let Some(tools) = &rule.tools {
            self.check_tools(label, caller, tools)?;
        }
        check_bound(
            label,
            caller,
            "callsPerMinute",
            rule.calls_per_minute,
            MAX_CALLS_PER_MINUTE,
        )?;
        check_bound(
            label,
            caller,
            "callsPerDay",
            rule.calls_per_day,
            MAX_CALLS_PER_DAY,
        )?;
        check_bound(
            label,
            caller,
            "creditsPerDay",
            rule.credits_per_day,
            MAX_CREDITS_PER_DAY,
        )
    }

    fn check_tools(&self, label: &str, caller: &str, tools: &[String]) -> Result<()> {
        if tools.is_empty() {
            return Err(Error::Config(format!(
                "{label}: the tools list of {caller} is empty; name at least one tool, or leave tools out to allow every tool"
            )));
        }
        if let Some(unknown) = tools.iter().find(|tool| specs::find(tool).is_none()) {
            return Err(Error::Config(format!(
                "{label}: {caller} lists {}, which is not a tool; use names that GET /v1/tools or ownserp tools shows",
                tool_label(unknown)
            )));
        }
        let turned_off: Vec<&str> = tools
            .iter()
            .map(String::as_str)
            .filter(|tool| !self.enabled_tools.iter().any(|enabled| enabled == tool))
            .collect();
        if turned_off.len() == tools.len() {
            return Err(Error::Config(format!(
                "{label}: every tool listed for {caller} ({}) is off on this server through allowed_tools or enable_batch, so that caller could call nothing; list a tool this server serves, or turn those tools on",
                tools.join(", ")
            )));
        }
        if !turned_off.is_empty() {
            tracing::warn!(
                caller,
                turned_off = %turned_off.join(", "),
                "callers.json lists tools this server keeps off, so that caller cannot call them"
            );
        }
        Ok(())
    }
}

fn check_bound<T: PartialOrd + From<u8> + std::fmt::Display + Copy>(
    label: &str,
    caller: &str,
    field: &str,
    value: Option<T>,
    most: T,
) -> Result<()> {
    match value {
        Some(limit) if limit < T::from(1) || limit > most => Err(Error::Config(format!(
            "{label}: {field} of {caller} is {limit}, outside 1 to {most}; set it in that range, or leave it out for no limit"
        ))),
        _ => Ok(()),
    }
}

#[derive(Debug, Default)]
pub(crate) struct CallerPolicy {
    source: Option<PolicySource>,
    state: Mutex<PolicyState>,
}

impl CallerPolicy {
    pub(crate) fn load(settings: &Settings) -> Result<Self> {
        let Some(source) = PolicySource::from_settings(settings) else {
            return Ok(Self::default());
        };
        let stamp = stamp_of(&source.path)?;
        let rules = source.read()?;
        Ok(Self {
            state: Mutex::new(PolicyState {
                rules: Arc::new(rules),
                stamp,
                ..PolicyState::default()
            }),
            source: Some(source),
        })
    }

    pub(crate) fn tools_of(&self, caller: Option<&str>) -> Option<Vec<String>> {
        let caller = caller?;
        self.rules(Instant::now())
            .get(caller)
            .and_then(|rule| rule.tools.clone())
    }

    pub(crate) fn tool_refusal(&self, caller: Option<&str>, tool: &str) -> Option<Error> {
        let caller = caller?;
        let rules = self.rules(Instant::now());
        let rule = rules.get(caller)?;
        let tools = rule.tools.as_ref()?;
        if rule.allows(tool) {
            return None;
        }
        Some(refused(caller, tool, tools))
    }

    pub(crate) fn admit(
        &self,
        caller: Option<&str>,
        tool: &str,
        hold: u64,
        now: Instant,
    ) -> Result<CreditHold<'_>> {
        let nothing_held = CreditHold {
            policy: self,
            caller: None,
            held: 0,
        };
        let Some(caller) = caller else {
            return Ok(nothing_held);
        };
        let rules = self.rules(now);
        let Some(rule) = rules.get(caller) else {
            return Ok(nothing_held);
        };
        if let Some(tools) = &rule.tools
            && !rule.allows(tool)
        {
            return Err(refused(caller, tool, tools));
        }
        if !rule.counts_calls() {
            return Ok(nothing_held);
        }
        let mut state = lock(&self.state);
        let usage = state
            .usage
            .entry(caller.to_owned())
            .or_insert_with(|| Usage::starting(now));
        usage.roll(now);
        if let Some(limit) = rule.calls_per_minute
            && usage.minute_calls >= limit
        {
            let wait = wait_secs(usage.minute_started, MINUTE, now);
            return Err(limited(
                caller,
                &format!("used all {limit} calls per minute"),
                wait,
            ));
        }
        if let Some(limit) = rule.calls_per_day
            && usage.day_calls >= limit
        {
            let wait = wait_secs(usage.day_started, DAY, now);
            return Err(limited(
                caller,
                &format!("used all {limit} calls per day"),
                wait,
            ));
        }
        if let Some(limit) = rule.credits_per_day {
            let committed = usage.day_credits.saturating_add(usage.held_credits);
            if committed.saturating_add(hold.max(1)) > limit {
                return Err(credits_refusal(caller, usage, hold, limit, now));
            }
        }
        usage.minute_calls = usage.minute_calls.saturating_add(1);
        usage.day_calls = usage.day_calls.saturating_add(1);
        if rule.credits_per_day.is_none() {
            return Ok(nothing_held);
        }
        usage.held_credits = usage.held_credits.saturating_add(hold);
        Ok(CreditHold {
            policy: self,
            caller: Some(caller.to_owned()),
            held: hold,
        })
    }

    fn settle(&self, caller: &str, held: u64, credits: u64, now: Instant) {
        let counts_credits = self
            .rules(now)
            .get(caller)
            .is_some_and(|rule| rule.credits_per_day.is_some());
        if held == 0 && !(counts_credits && credits > 0) {
            return;
        }
        let mut state = lock(&self.state);
        let usage = state
            .usage
            .entry(caller.to_owned())
            .or_insert_with(|| Usage::starting(now));
        usage.roll(now);
        usage.held_credits = usage.held_credits.saturating_sub(held);
        if counts_credits {
            usage.day_credits = usage.day_credits.saturating_add(credits);
        }
    }

    fn rules(&self, now: Instant) -> Arc<BTreeMap<String, CallerRule>> {
        let Some(source) = &self.source else {
            return Arc::clone(&lock(&self.state).rules);
        };
        let known = {
            let mut state = lock(&self.state);
            let due = state
                .checked_at
                .is_none_or(|last| now.saturating_duration_since(last) >= RECHECK_EVERY);
            if !due {
                return Arc::clone(&state.rules);
            }
            state.checked_at = Some(now);
            state.stamp.clone()
        };
        let reloaded = match stamp_of(&source.path) {
            Ok(stamp) if stamp == known => None,
            Ok(stamp) => Some(source.read().map(|rules| (rules, stamp))),
            Err(error) => Some(Err(error)),
        };
        let mut state = lock(&self.state);
        match reloaded {
            None => {}
            Some(Ok((rules, stamp))) => {
                state.rules = Arc::new(rules);
                state.stamp = stamp;
                tracing::info!(callers = state.rules.len(), "reloaded the caller policy");
            }
            Some(Err(error)) => {
                let quiet = state
                    .warned_at
                    .is_some_and(|last| now.saturating_duration_since(last) < WARN_EVERY);
                if !quiet {
                    state.warned_at = Some(now);
                    tracing::warn!(
                        %error,
                        "the caller policy could not be reloaded, so the last good copy stays in use; this warning repeats at most once a minute"
                    );
                }
            }
        }
        Arc::clone(&state.rules)
    }
}

// Dropped unsettled, the hold counts in full, so an abandoned call never frees credits it may have spent.
#[derive(Debug)]
pub(crate) struct CreditHold<'a> {
    policy: &'a CallerPolicy,
    caller: Option<String>,
    held: u64,
}

impl CreditHold<'_> {
    pub(crate) fn settle(mut self, credits: u64, now: Instant) {
        if let Some(caller) = self.caller.take() {
            self.policy.settle(&caller, self.held, credits, now);
        }
    }
}

impl Drop for CreditHold<'_> {
    fn drop(&mut self) {
        if let Some(caller) = self.caller.take() {
            self.policy
                .settle(&caller, self.held, self.held, Instant::now());
        }
    }
}

// Lets a tool that makes sub-calls, such as research, check the same caller rule the dispatch did.
#[derive(Debug, Clone)]
pub(crate) struct CallerScope {
    policy: Arc<CallerPolicy>,
    caller: String,
}

tokio::task_local! {
    static CALLER_SCOPE: CallerScope;
}

pub(crate) async fn acting_for<F: Future>(
    policy: &Arc<CallerPolicy>,
    caller: Option<&str>,
    call: F,
) -> F::Output {
    match caller {
        Some(caller) => {
            let scope = CallerScope {
                policy: Arc::clone(policy),
                caller: caller.to_owned(),
            };
            CALLER_SCOPE.scope(scope, call).await
        }
        None => call.await,
    }
}

pub(crate) fn scoped_tool_refusal(tool: &str) -> Option<Error> {
    CALLER_SCOPE
        .try_with(|scope| scope.policy.tool_refusal(Some(&scope.caller), tool))
        .ok()
        .flatten()
}

pub(crate) fn credits_to_hold(name: &str, arguments: Option<&Map<String, Value>>) -> u64 {
    let Some(spec) = specs::find(name) else {
        return 0;
    };
    let held = match spec.kind {
        ToolKind::Scrape => Some(SCRAPE_RESERVATION_CREDITS),
        ToolKind::Batch => batch_hold(arguments),
        ToolKind::Research => research_hold(arguments),
        _ => spec.estimated_credits().map(|usual| {
            let num = arguments
                .and_then(|given| given.get("num"))
                .and_then(Value::as_u64)
                .and_then(|num| u8::try_from(num).ok());
            spec.endpoint
                .filter(|_| usual > 0)
                .map_or(usual, |endpoint| endpoint.estimated_cost(num).get())
        }),
    };
    u64::from(held.unwrap_or(0))
}

fn batch_hold(arguments: Option<&Map<String, Value>>) -> Option<u32> {
    let args: BatchArgs = parsed(arguments)?;
    let endpoint = args.kind.endpoint();
    Some(args.queries.iter().fold(0u32, |sum, query| {
        sum.saturating_add(endpoint.estimated_cost(query.num).get())
    }))
}

fn research_hold(arguments: Option<&Map<String, Value>>) -> Option<u32> {
    let args: ResearchArgs = parsed(arguments)?;
    if args.is_plan_only == Some(true) {
        return Some(0);
    }
    let pages = args.page_reads().ok()?.min(args.source_count().ok()?);
    let searches: Vec<Endpoint> = match args.asked_angles().ok()? {
        Some(angles) => angles.into_iter().map(ResearchAngle::endpoint).collect(),
        None => {
            let costliest = RESEARCH_ANGLES
                .into_iter()
                .map(ResearchAngle::endpoint)
                .max_by_key(|endpoint| {
                    endpoint.estimated_cost(Some(RESEARCH_RESULT_COUNT)).get()
                })?;
            vec![costliest; args.effort().angle_count()]
        }
    };
    Some(research_credits(&searches, RESEARCH_RESULT_COUNT, pages).1)
}

fn parsed<T: DeserializeOwned>(arguments: Option<&Map<String, Value>>) -> Option<T> {
    serde_json::from_value(Value::Object(arguments.cloned().unwrap_or_default())).ok()
}

/// One line that says where the caller policy file is and what it holds, or the problem that stops serve --http.
pub fn caller_policy_note(settings: &Settings) -> Result<String> {
    let Some(source) = PolicySource::from_settings(settings) else {
        return Ok(format!(
            "caller policy: none, because no config directory resolves; set OWNSERP_TOKEN_STORE to an absolute path, and {POLICY_FILE} in its folder applies"
        ));
    };
    if !source.path.exists() {
        return Ok(format!(
            "{}: not present; every bearer token may call every enabled tool with no per-caller window",
            source.label()
        ));
    }
    let rules = source.read()?;
    let callers: Vec<&str> = rules.keys().map(String::as_str).collect();
    Ok(format!(
        "{}: rules for {} ({}); each server process counts the windows in memory",
        source.label(),
        callers.len(),
        callers.join(", ")
    ))
}

fn refused(caller: &str, tool: &str, tools: &[String]) -> Error {
    Error::CallerRefused(format!(
        "the caller {caller} may not call {}; this server allows it only these tools: {}",
        tool_label(tool),
        tools.join(", ")
    ))
}

fn limited(caller: &str, spent: &str, retry_after_secs: u64) -> Error {
    Error::CallerRateLimited {
        message: format!(
            "the caller {caller} {spent}; the window opens again in {}",
            counted(retry_after_secs, "second", "seconds")
        ),
        retry_after_secs,
    }
}

fn credits_refusal(caller: &str, usage: &Usage, hold: u64, limit: u64, now: Instant) -> Error {
    let spent = counted(usage.day_credits, "credit", "credits");
    if usage.day_credits.saturating_add(hold.max(1)) > limit {
        let wait = wait_secs(usage.day_started, DAY, now);
        let reason = if hold == 0 {
            format!("spent {spent} today, and creditsPerDay is {limit}")
        } else {
            format!(
                "spent {spent} today and this call may cost up to {}, and creditsPerDay is {limit}",
                counted(hold, "credit", "credits")
            )
        };
        return limited(caller, &reason, wait);
    }
    let reason = format!(
        "spent {spent} today and holds {} for calls still running, and this call may cost up to {}, so creditsPerDay {limit} has no room until a running call ends",
        counted(usage.held_credits, "credit", "credits"),
        counted(hold, "credit", "credits")
    );
    limited(caller, &reason, HELD_RETRY_SECS)
}

fn counted(count: u64, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn wait_secs(window_started: Instant, window: Duration, now: Instant) -> u64 {
    let remaining = window.saturating_sub(now.saturating_duration_since(window_started));
    let whole = remaining.as_secs();
    let rounded_up = if remaining.subsec_nanos() > 0 {
        whole.saturating_add(1)
    } else {
        whole
    };
    rounded_up.max(1)
}

fn stamp_of(path: &Path) -> Result<Option<FileStamp>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(stamp_from(&metadata))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Config(format!(
            "caller policy {} cannot be read: {}; fix its permissions or remove it",
            path.display(),
            error.kind()
        ))),
    }
}

#[cfg(unix)]
fn stamp_from(metadata: &std::fs::Metadata) -> FileStamp {
    use std::os::unix::fs::MetadataExt;
    FileStamp {
        modified: metadata.modified().ok(),
        length: metadata.len(),
        identity: (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ),
    }
}

#[cfg(not(unix))]
fn stamp_from(metadata: &std::fs::Metadata) -> FileStamp {
    FileStamp {
        modified: metadata.modified().ok(),
        length: metadata.len(),
    }
}

#[cfg(test)]
pub(crate) fn write_policy(folder: &Path, body: &str) {
    let path = folder.join(POLICY_FILE);
    std::fs::write(&path, body).expect("policy");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("owner-only policy");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    const ALPHA: &str = "alpha-token-0918273645akblcmdneofpgqhr";
    const BETA: &str = "beta-token-0918273645akblcmdneofpgqhri";

    fn settings_with_policy(scratch: &ScratchDir, body: Option<&str>) -> Settings {
        if let Some(body) = body {
            write_policy(scratch, body);
        }
        let store = scratch.join("tokens.json");
        let store = store.to_str().expect("utf-8 path");
        let tokens = format!("alpha:{ALPHA},beta:{BETA}");
        let pairs = [
            ("OWNSERP_BEARER_TOKENS", tokens.as_str()),
            ("OWNSERP_TOKEN_STORE", store),
        ];
        settings_in(scratch, &pairs, |overrides| overrides)
    }

    fn loaded(label: &str, body: &str) -> (Result<CallerPolicy>, ScratchDir) {
        let scratch = ScratchDir::new(label);
        let settings = settings_with_policy(&scratch, Some(body));
        (CallerPolicy::load(&settings), scratch)
    }

    fn config_message(result: Result<CallerPolicy>) -> String {
        let error = result.expect_err("the policy must be refused");
        assert_eq!(error.code(), "ownserp.config_error");
        error.to_string()
    }

    #[test]
    fn a_missing_file_limits_no_caller() {
        let scratch = ScratchDir::new("policy-missing");
        let settings = settings_with_policy(&scratch, None);
        let policy = CallerPolicy::load(&settings).expect("policy");
        let now = Instant::now();
        assert!(policy.tool_refusal(Some("alpha"), "news").is_none());
        for _ in 0..5 {
            policy
                .admit(Some("alpha"), "news", 0, now)
                .expect("admitted");
        }
        let note = caller_policy_note(&settings).expect("note");
        assert!(note.contains("not present"), "{note}");
    }

    #[test]
    fn a_caller_limited_to_search_is_refused_every_other_tool() {
        let (policy, _scratch) = loaded(
            "policy-tools",
            r#"{"callers": {"alpha": {"tools": ["search"]}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        assert_eq!(
            policy.tools_of(Some("alpha")),
            Some(vec!["search".to_owned()])
        );
        assert_eq!(policy.tools_of(Some("beta")), None);
        assert_eq!(policy.tools_of(None), None);
        policy
            .admit(Some("alpha"), "search", 0, now)
            .expect("search is allowed");
        let error = policy
            .admit(Some("alpha"), "news", 0, now)
            .expect_err("news is refused");
        assert_eq!(error.code(), "ownserp.caller_refused");
        assert!(error.to_string().contains("search"), "{error}");
        assert!(policy.tool_refusal(Some("alpha"), "news").is_some());
        policy
            .admit(Some("beta"), "news", 0, now)
            .expect("beta has no rule");
        policy
            .admit(None, "news", 0, now)
            .expect("stdio has no caller");
    }

    #[test]
    fn calls_past_the_minute_window_wait_for_it_to_open() {
        let (policy, _scratch) = loaded(
            "policy-minute",
            r#"{"callers": {"alpha": {"callsPerMinute": 2}}}"#,
        );
        let policy = policy.expect("policy");
        let start = Instant::now();
        policy
            .admit(Some("alpha"), "news", 0, start)
            .expect("first");
        policy
            .admit(Some("alpha"), "search", 0, start)
            .expect("second");
        let later = start + Duration::from_secs(20);
        let error = policy
            .admit(Some("alpha"), "search", 0, later)
            .expect_err("third call in the minute");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert_eq!(error.retry_after_secs(), Some(40));
        policy
            .admit(Some("alpha"), "search", 0, start + MINUTE)
            .expect("the window opened again");
    }

    #[test]
    fn calls_past_the_day_window_are_refused_until_the_day_ends() {
        let (policy, _scratch) = loaded(
            "policy-day",
            r#"{"callers": {"alpha": {"callsPerDay": 1}}}"#,
        );
        let policy = policy.expect("policy");
        let start = Instant::now();
        policy
            .admit(Some("alpha"), "news", 0, start)
            .expect("first");
        let error = policy
            .admit(Some("alpha"), "news", 0, start + Duration::from_secs(3600))
            .expect_err("second call in the day");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert_eq!(error.retry_after_secs(), Some(82_800));
    }

    #[test]
    fn the_credits_a_call_charged_count_against_credits_per_day() {
        let (policy, _scratch) = loaded(
            "policy-credits",
            r#"{"callers": {"alpha": {"creditsPerDay": 3}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        policy
            .admit(Some("alpha"), "shopping", 2, now)
            .expect("first")
            .settle(2, now);
        policy
            .admit(Some("alpha"), "search", 1, now)
            .expect("one credit left")
            .settle(1, now);
        let error = policy
            .admit(Some("alpha"), "status", 0, now)
            .expect_err("the day's credits are spent");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert!(error.to_string().contains("creditsPerDay is 3"), "{error}");
        assert!(error.retry_after_secs().is_some_and(|secs| secs > 0));
        policy
            .admit(Some("beta"), "search", 50, now)
            .expect("beta has no rule")
            .settle(50, now);
        policy
            .admit(Some("beta"), "search", 1, now)
            .expect("beta has no rule");
    }

    #[test]
    fn two_scrape_calls_running_at_once_cannot_both_hold_a_ten_credit_day() {
        let (policy, _scratch) = loaded(
            "policy-held",
            r#"{"callers": {"alpha": {"creditsPerDay": 10}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        let page = json!({"url": "https://example.com"});
        let hold = credits_to_hold("scrape", page.as_object());
        assert_eq!(hold, 10);
        let running = policy
            .admit(Some("alpha"), "scrape", hold, now)
            .expect("the first read fits the day");
        let error = policy
            .admit(Some("alpha"), "scrape", hold, now)
            .expect_err("the second read would pass the day");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert!(error.to_string().contains("calls still running"), "{error}");
        assert_eq!(error.retry_after_secs(), Some(HELD_RETRY_SECS));
        running.settle(2, now);
        policy
            .admit(Some("alpha"), "scrape", 8, now)
            .expect("the settled read freed its hold")
            .settle(0, now);
        let error = policy
            .admit(Some("alpha"), "scrape", hold, now)
            .expect_err("two credits spent leave no room for a ten-credit hold");
        assert!(
            error.to_string().contains("spent 2 credits today"),
            "{error}"
        );
        assert!(error.retry_after_secs().is_some_and(|secs| secs > 60));
    }

    #[test]
    fn a_hold_dropped_without_settling_counts_in_full() {
        let (policy, _scratch) = loaded(
            "policy-dropped",
            r#"{"callers": {"alpha": {"creditsPerDay": 12}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        let abandoned = policy
            .admit(Some("alpha"), "scrape", 10, now)
            .expect("admitted");
        drop(abandoned);
        let error = policy
            .admit(Some("alpha"), "shopping", 3, now)
            .expect_err("ten of twelve credits count as spent");
        assert!(
            error.to_string().contains("spent 10 credits today"),
            "{error}"
        );
    }

    #[test]
    fn each_tool_holds_its_worst_price() {
        let hold = |name: &str, arguments: Value| credits_to_hold(name, arguments.as_object());
        assert_eq!(hold("search", json!({"q": "apple"})), 1);
        assert_eq!(hold("images", json!({"q": "cats", "num": 40})), 2);
        assert_eq!(hold("maps", json!({"q": "coffee"})), 3);
        assert_eq!(hold("status", json!({})), 0);
        assert_eq!(hold("scrape", json!({"url": "https://example.com"})), 10);
        let queries = json!({"kind": "images", "queries": [{"q": "a"}, {"q": "b", "num": 40}]});
        assert_eq!(hold("batch", queries), 3);
        assert_eq!(hold("research", json!({"question": "tides"})), 2 + 6 * 10);
        let named = json!({"question": "tides", "angles": ["news"], "maxPages": 1});
        assert_eq!(hold("research", named), 1 + 10);
        let plan = json!({"question": "tides", "isPlanOnly": true});
        assert_eq!(hold("research", plan), 0);
        assert_eq!(hold("nope", json!({})), 0);
    }

    #[test]
    fn an_unknown_caller_refuses_the_load_and_names_the_fix() {
        let (policy, _scratch) = loaded(
            "policy-unknown-caller",
            r#"{"callers": {"gamma": {"callsPerDay": 5}}}"#,
        );
        let message = config_message(policy);
        assert!(message.contains("gamma"), "{message}");
        assert!(message.contains("ownserp token list"), "{message}");
    }

    #[test]
    fn a_bad_file_refuses_the_load() {
        for (label, body, expected) in [
            ("policy-json", "{", "not valid caller policy JSON"),
            (
                "policy-field",
                r#"{"callers": {"alpha": {"callsPerHour": 5}}}"#,
                "not valid caller policy JSON",
            ),
            (
                "policy-tool",
                r#"{"callers": {"alpha": {"tools": ["crawl"]}}}"#,
                "crawl, which is not a tool",
            ),
            (
                "policy-empty-tools",
                r#"{"callers": {"alpha": {"tools": []}}}"#,
                "is empty",
            ),
            (
                "policy-off-tools",
                r#"{"callers": {"alpha": {"tools": ["batch"]}}}"#,
                "is off on this server",
            ),
            (
                "policy-zero",
                r#"{"callers": {"alpha": {"callsPerMinute": 0}}}"#,
                "callsPerMinute of alpha is 0",
            ),
        ] {
            let (policy, _scratch) = loaded(label, body);
            let message = config_message(policy);
            assert!(message.contains(expected), "{label}: {message}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_policy_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("policy-shared");
        let body = r#"{"callers": {"alpha": {"callsPerDay": 5}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let shared = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(scratch.join(POLICY_FILE), shared).expect("chmod");
        let message = config_message(CallerPolicy::load(&settings));
        assert!(message.contains("chmod 600"), "{message}");
    }

    #[test]
    fn a_changed_file_is_read_again_and_a_broken_one_keeps_the_last_good_copy() {
        let scratch = ScratchDir::new("policy-reload");
        let body = r#"{"callers": {"alpha": {"tools": ["search"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings).expect("policy");
        let start = Instant::now();
        assert!(policy.admit(Some("alpha"), "news", 0, start).is_err());
        write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"tools": ["search", "news"]}}}"#,
        );
        let later = start + RECHECK_EVERY;
        policy
            .admit(Some("alpha"), "news", 0, later)
            .expect("news is allowed now");
        write_policy(&scratch, r#"{"callers": {"gamma": {"tools": ["news"]}}}"#);
        policy
            .admit(Some("alpha"), "news", 0, later + RECHECK_EVERY)
            .expect("the last good copy stays in use");
        assert_eq!(
            policy.tools_of(Some("alpha")),
            Some(vec!["search".to_owned(), "news".to_owned()])
        );
    }

    #[test]
    fn the_note_names_the_callers_the_file_limits() {
        let scratch = ScratchDir::new("policy-note");
        let body = r#"{"callers": {"alpha": {"tools": ["search"]}, "beta": {"callsPerDay": 9}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let note = caller_policy_note(&settings).expect("note");
        assert!(note.contains("alpha, beta"), "{note}");
        assert!(note.contains("in memory"), "{note}");
    }
}
