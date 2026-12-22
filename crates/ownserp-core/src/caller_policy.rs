use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::config::Settings;
use crate::error::{Error, HELD_RETRY_SECS, Result, code};
use crate::file_safety::read_private_text_retrying;
use crate::file_stamp::{FileStamp, stamp_of};
use crate::holds::{least_hold, scrape_tool, worst_hold};
use crate::ledger::CallerUse;
use crate::sync::lock;
use crate::text::{counted, tool_label};
use crate::token_store::TokenStore;
use crate::tools::specs::{self, ToolKind};
use crate::utc::whole_seconds_up;

pub(crate) const POLICY_FILE: &str = "callers.json";
const MAX_POLICY_BYTES: u64 = 64 * 1024;
const MAX_CALLS_PER_MINUTE: u32 = 100_000;
const MAX_CALLS_PER_DAY: u32 = 10_000_000;
const MAX_CREDITS_PER_DAY: u64 = 1_000_000_000;
const MAX_POWER_CREDITS: u64 = 1_000_000_000;
const MINUTE: Duration = Duration::from_secs(60);
const RECHECK_EVERY: Duration = Duration::from_secs(1);
const WARN_EVERY: Duration = Duration::from_secs(60);
const NEVER_FITS_REMEDY: &str = "This call reserves more credits than creditsPerDay lets this caller spend in a whole 24-hour window, so waiting does not help and sending it again fails the same way. Send a cheaper call instead, as the message names. Only the operator can raise creditsPerDay for this caller in callers.json, in the folder of tokens.json; the server reads a changed file within a second.";
const POLICY_SHAPE: &str = r#"{"callers": {"<token name>": {"tools": ["search"], "callsPerMinute": 60, "callsPerDay": 5000, "creditsPerDay": 2000, "powerCredits": 5000}}}"#;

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
    power_credits: Option<u64>,
}

impl CallerRule {
    fn allows(&self, tool: &str) -> bool {
        self.tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|allowed| allowed == tool))
    }

    const fn counts_minute(&self) -> bool {
        self.calls_per_minute.is_some()
    }
}

#[derive(Debug, Clone, Copy)]
struct MinuteWindow {
    started: Instant,
    calls: u32,
}

impl MinuteWindow {
    const fn starting(now: Instant) -> Self {
        Self {
            started: now,
            calls: 0,
        }
    }

    fn roll(&mut self, now: Instant) {
        if now.saturating_duration_since(self.started) >= MINUTE {
            self.started = now;
            self.calls = 0;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallerCaps {
    pub(crate) name: String,
    calls_per_day: Option<u32>,
    credits_per_day: Option<u64>,
    pub(crate) power_credits: Option<u64>,
}

impl CallerCaps {
    fn from_rule(caller: &str, rule: Option<&CallerRule>) -> Self {
        Self {
            name: caller.to_owned(),
            calls_per_day: rule.and_then(|rule| rule.calls_per_day),
            credits_per_day: rule.and_then(|rule| rule.credits_per_day),
            power_credits: rule.and_then(|rule| rule.power_credits),
        }
    }

    #[cfg(test)]
    pub(crate) fn limited_to(
        caller: &str,
        calls_per_day: Option<u32>,
        credits_per_day: Option<u64>,
        power_credits: Option<u64>,
    ) -> Self {
        Self {
            name: caller.to_owned(),
            calls_per_day,
            credits_per_day,
            power_credits,
        }
    }

    pub(crate) const fn counts_day(&self) -> bool {
        self.calls_per_day.is_some() || self.credits_per_day.is_some()
    }

    pub(crate) const fn limits_spend(&self) -> bool {
        self.counts_day() || self.power_credits.is_some()
    }

    pub(crate) fn refusal(&self, usage: &CallerUse, hold: u64) -> Option<Error> {
        if let Some(limit) = self.calls_per_day
            && let Some(error) = calls_refusal(&self.name, usage, u64::from(limit))
        {
            return Some(error);
        }
        let limit = self.credits_per_day.filter(|_| hold > 0)?;
        let committed = usage.day_credits().saturating_add(usage.held.credits);
        (committed.saturating_add(hold) > limit)
            .then(|| credits_refusal(&self.name, usage, hold, limit))
    }
}

#[derive(Debug, Default)]
struct PolicyState {
    rules: Arc<BTreeMap<String, CallerRule>>,
    stamp: Option<FileStamp>,
    store_stamp: Option<FileStamp>,
    confirmed_at: Option<Instant>,
    failing_since: Option<Instant>,
    warned_at: Option<Instant>,
    minutes: HashMap<String, MinuteWindow>,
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
            path: policy_path(store)?,
            store: store.to_path_buf(),
            static_names: settings.static_token_names(),
            enabled_tools: specs::enabled_specs(settings)
                .into_iter()
                .map(|spec| spec.name)
                .collect(),
        })
    }

    fn label(&self) -> String {
        policy_label(&self.path)
    }

    fn stamps(&self) -> Result<(Option<FileStamp>, Option<FileStamp>)> {
        let stamp = stamp_of(&self.path).map_err(|error| unreadable(&self.path, &error))?;
        let store = stamp_of(&self.store).map_err(|error| unreadable(&self.store, &error))?;
        Ok((stamp, store))
    }

    fn read(&self) -> Result<BTreeMap<String, CallerRule>> {
        if let Err(error) = std::fs::symlink_metadata(&self.path)
            && error.kind() == std::io::ErrorKind::NotFound
        {
            return Ok(BTreeMap::new());
        }
        let label = self.label();
        let file = read_policy_file(&self.path, &label)?;
        for (caller, rule) in &file.callers {
            self.check_rule(&label, caller, rule)?;
        }
        let callers_without_token = self.callers_without_token(&file.callers);
        if !callers_without_token.is_empty() {
            tracing::warn!(
                callers = %callers_without_token.join(", "),
                "{label} has entries for callers no bearer token names, so those entries change nothing until a token with that name exists"
            );
        }
        Ok(file.callers)
    }

    // The entries stay loaded, so a token made later never answers one call without its limits.
    fn callers_without_token(&self, rules: &BTreeMap<String, CallerRule>) -> Vec<String> {
        let Ok(names) = self.caller_names() else {
            return Vec::new();
        };
        rules
            .keys()
            .filter(|caller| !names.contains(caller))
            .map(|caller| tool_label(caller))
            .collect()
    }

    fn caller_names(&self) -> Result<Vec<String>> {
        let store = TokenStore::load(&self.store)?;
        let mut names = self.static_names.clone();
        names.extend(store.tokens().iter().map(|token| token.name().to_owned()));
        Ok(names)
    }

    fn check_rule(&self, label: &str, caller: &str, rule: &CallerRule) -> Result<()> {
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
        )?;
        check_bound(
            label,
            caller,
            "powerCredits",
            rule.power_credits,
            MAX_POWER_CREDITS,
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
struct RefusalCounts {
    refused: AtomicU64,
    rate_limited: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PolicyHealth {
    pub(crate) is_reload_failing: bool,
    pub(crate) last_good_age: Option<Duration>,
    pub(crate) refused_calls: u64,
    pub(crate) rate_limited_calls: u64,
}

#[derive(Debug, Default)]
pub(crate) struct CallerPolicy {
    source: Option<PolicySource>,
    state: Mutex<PolicyState>,
    refusals: RefusalCounts,
    is_scrape_off: bool,
}

impl CallerPolicy {
    pub(crate) fn load(settings: &Settings) -> Result<Self> {
        let is_scrape_off = specs::SPECS
            .iter()
            .filter(|spec| spec.kind == ToolKind::Scrape)
            .all(|spec| {
                settings
                    .disabled_by(spec.name, specs::switch(spec))
                    .is_some()
            });
        let Some(source) = PolicySource::from_settings(settings) else {
            return Ok(Self {
                is_scrape_off,
                ..Self::default()
            });
        };
        let (stamp, store_stamp) = source.stamps()?;
        let rules = source.read()?;
        Ok(Self {
            state: Mutex::new(PolicyState {
                rules: Arc::new(rules),
                stamp,
                store_stamp,
                confirmed_at: Some(Instant::now()),
                ..PolicyState::default()
            }),
            source: Some(source),
            refusals: RefusalCounts::default(),
            is_scrape_off,
        })
    }

    pub(crate) fn has_rule(&self, caller: &str) -> bool {
        self.rules().contains_key(caller)
    }

    pub(crate) fn tools_of(&self, caller: Option<&str>) -> Option<Vec<String>> {
        let caller = caller?;
        self.rules().get(caller).and_then(|rule| rule.tools.clone())
    }

    pub(crate) fn tool_refusal(&self, caller: Option<&str>, tool: &str) -> Option<Error> {
        let caller = caller?;
        let rules = self.rules();
        let rule = rules.get(caller)?;
        let tools = rule.tools.as_ref()?;
        if rule.allows(tool) {
            return None;
        }
        Some(refused(caller, tool, tools))
    }

    pub(crate) fn can_ever_fit(&self, caller: Option<&str>, tool: &str) -> bool {
        let Some(caller) = caller else {
            return true;
        };
        let rules = self.rules();
        let Some(limit) = rules.get(caller).and_then(|rule| rule.credits_per_day) else {
            return true;
        };
        least_hold(tool) <= limit
    }

    fn caps_of(&self, caller: &str) -> CallerCaps {
        CallerCaps::from_rule(caller, self.rules().get(caller))
    }

    pub(crate) fn credits_to_hold(
        &self,
        caller: Option<&str>,
        name: &str,
        arguments: Option<&Map<String, Value>>,
    ) -> u64 {
        let Some(caller) = caller else {
            return 0;
        };
        let can_read_pages = !self.is_scrape_off
            && self
                .rules()
                .get(caller)
                .is_none_or(|rule| scrape_tool().is_some_and(|scrape| rule.allows(scrape)));
        worst_hold(name, arguments, can_read_pages)
    }

    pub(crate) fn note_refusal(&self, error: &Error) {
        let counter = match error.code() {
            code::CALLER_REFUSED => &self.refusals.refused,
            code::CALLER_RATE_LIMITED => &self.refusals.rate_limited,
            _ => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn count_refusal(&self, error: Error) -> Error {
        self.note_refusal(&error);
        error
    }

    pub(crate) fn check_admit(
        &self,
        caller: Option<&str>,
        tool: &str,
        worst: u64,
        now: Instant,
    ) -> Result<()> {
        let Some(caller) = caller else {
            return Ok(());
        };
        let rules = self.rules();
        let Some(rule) = rules.get(caller) else {
            return Ok(());
        };
        let mut window = lock(&self.state)
            .minutes
            .get(caller)
            .copied()
            .unwrap_or_else(|| MinuteWindow::starting(now));
        window.roll(now);
        check(caller, rule, tool, worst, &window, now).map_err(|error| self.count_refusal(error))
    }

    pub(crate) fn admit(
        &self,
        caller: Option<&str>,
        tool: &str,
        hold: u64,
        now: Instant,
    ) -> Result<()> {
        let Some(caller) = caller else {
            return Ok(());
        };
        let rules = self.rules();
        let Some(rule) = rules.get(caller) else {
            return Ok(());
        };
        if !rule.counts_minute() {
            return check(caller, rule, tool, hold, &MinuteWindow::starting(now), now)
                .map_err(|error| self.count_refusal(error));
        }
        let mut state = lock(&self.state);
        let window = state
            .minutes
            .entry(caller.to_owned())
            .or_insert_with(|| MinuteWindow::starting(now));
        window.roll(now);
        if let Err(error) = check(caller, rule, tool, hold, window, now) {
            drop(state);
            return Err(self.count_refusal(error));
        }
        window.calls = window.calls.saturating_add(1);
        Ok(())
    }

    fn rules(&self) -> Arc<BTreeMap<String, CallerRule>> {
        Arc::clone(&lock(&self.state).rules)
    }

    pub(crate) fn refresh(&self, now: Instant) {
        let Some(source) = &self.source else {
            return;
        };
        let (known, known_store, failing) = {
            let state = lock(&self.state);
            (
                state.stamp.clone(),
                state.store_stamp.clone(),
                state.failing_since.is_some(),
            )
        };
        let reloaded = match source.stamps() {
            Ok((stamp, store)) if !failing && stamp == known && store == known_store => None,
            Ok((stamp, store)) => Some(source.read().map(|rules| (rules, stamp, store))),
            Err(error) => Some(Err(error)),
        };
        let mut state = lock(&self.state);
        match reloaded {
            None => state.confirmed_at = Some(now),
            Some(Ok((rules, stamp, store))) => {
                let has_changed = state.rules.as_ref() != &rules || failing;
                state.rules = Arc::new(rules);
                state.stamp = stamp;
                state.store_stamp = store;
                state.confirmed_at = Some(now);
                state.failing_since = None;
                if has_changed {
                    tracing::info!(callers = state.rules.len(), "reloaded the caller policy");
                }
            }
            Some(Err(error)) => {
                if state.failing_since.is_none() {
                    state.failing_since = Some(now);
                }
                let quiet = state
                    .warned_at
                    .is_some_and(|last| now.saturating_duration_since(last) < WARN_EVERY);
                if !quiet {
                    state.warned_at = Some(now);
                    tracing::warn!(
                        %error,
                        "the caller policy could not be reloaded, so the last good copy stays in use and serve --http refuses to start with this file; /metrics shows callerPolicy.reloadFailing; this warning repeats at most once a minute"
                    );
                }
            }
        }
    }

    pub(crate) fn health(&self, now: Instant) -> Option<PolicyHealth> {
        self.source.as_ref()?;
        let state = lock(&self.state);
        Some(PolicyHealth {
            is_reload_failing: state.failing_since.is_some(),
            last_good_age: state
                .confirmed_at
                .map(|confirmed| now.saturating_duration_since(confirmed)),
            refused_calls: self.refusals.refused.load(Ordering::Relaxed),
            rate_limited_calls: self.refusals.rate_limited.load(Ordering::Relaxed),
        })
    }
}

pub(crate) fn keep_fresh(policy: &Arc<CallerPolicy>) {
    if policy.source.is_none() {
        return;
    }
    let watched = Arc::downgrade(policy);
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(RECHECK_EVERY);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let Some(policy) = watched.upgrade() else {
                break;
            };
            let reread = tokio::task::spawn_blocking(move || policy.refresh(Instant::now()));
            if let Err(error) = reread.await {
                tracing::warn!(
                    %error,
                    "the caller policy reload task failed; the last good copy stays in use"
                );
            }
        }
    });
}

fn check(
    caller: &str,
    rule: &CallerRule,
    tool: &str,
    hold: u64,
    window: &MinuteWindow,
    now: Instant,
) -> Result<()> {
    if let Some(tools) = &rule.tools
        && !rule.allows(tool)
    {
        return Err(refused(caller, tool, tools));
    }
    if let Some(limit) = rule.credits_per_day
        && hold > limit
    {
        return Err(never_fits(caller, tool, hold, limit));
    }
    if let Some(limit) = rule.calls_per_minute
        && window.calls >= limit
    {
        let wait = wait_secs(window.started, MINUTE, now);
        return Err(limited(
            caller,
            &format!("used all {limit} calls that callsPerMinute allows in this minute"),
            wait,
        ));
    }
    Ok(())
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

pub(crate) fn scoped_caller() -> Option<String> {
    CALLER_SCOPE.try_with(|scope| scope.caller.clone()).ok()
}

pub(crate) fn scoped_ruled_caller() -> Option<String> {
    CALLER_SCOPE
        .try_with(|scope| {
            scope
                .policy
                .has_rule(&scope.caller)
                .then(|| scope.caller.clone())
        })
        .ok()
        .flatten()
}

pub(crate) fn scoped_caps() -> Option<CallerCaps> {
    CALLER_SCOPE
        .try_with(|scope| scope.policy.caps_of(&scope.caller))
        .ok()
}

pub(crate) fn scoped_hold(tool: &str, arguments: Option<&Map<String, Value>>) -> u64 {
    CALLER_SCOPE
        .try_with(|scope| {
            scope
                .policy
                .credits_to_hold(Some(&scope.caller), tool, arguments)
        })
        .unwrap_or(0)
}

pub(crate) fn scoped_note_refusal(error: &Error) {
    let _ = CALLER_SCOPE.try_with(|scope| scope.policy.note_refusal(error));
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
    let callers_without_token = source.callers_without_token(&rules);
    let unused_entries_clause = if callers_without_token.is_empty() {
        String::new()
    } else {
        format!(
            "; no bearer token is named {}, so that entry changes nothing until one is",
            callers_without_token.join(" or ")
        )
    };
    Ok(format!(
        "{}: rules for {} ({}){unused_entries_clause}; callsPerDay and creditsPerDay count the caller's rows and calls in flight in the shared ledger over the last 24 hours, across every process and restart, and each server process counts callsPerMinute in memory",
        source.label(),
        callers.len(),
        callers.join(", ")
    ))
}

/// The caller policy file beside the token store when it holds an entry for the named caller.
pub fn caller_policy_naming(token_store: &Path, caller: &str) -> Result<Option<PathBuf>> {
    let Some(path) = policy_path(token_store) else {
        return Ok(None);
    };
    if let Err(error) = std::fs::symlink_metadata(&path)
        && error.kind() == std::io::ErrorKind::NotFound
    {
        return Ok(None);
    }
    let file = read_policy_file(&path, &policy_label(&path))?;
    Ok(file.callers.contains_key(caller).then_some(path))
}

fn policy_path(token_store: &Path) -> Option<PathBuf> {
    token_store.parent().map(|folder| folder.join(POLICY_FILE))
}

fn policy_label(path: &Path) -> String {
    format!("caller policy {}", path.display())
}

fn read_policy_file(path: &Path, label: &str) -> Result<PolicyFile> {
    let raw = read_private_text_retrying(path, label, MAX_POLICY_BYTES)?;
    serde_json::from_str(&raw).map_err(|error| {
        Error::Config(format!(
            "{label} is not valid caller policy JSON ({error}); write it as {POLICY_SHAPE}, leaving out any limit a caller does not need, or remove the file"
        ))
    })
}

fn refused(caller: &str, tool: &str, tools: &[String]) -> Error {
    Error::CallerRefused(format!(
        "the caller {caller} may not call {}; this server allows it only these tools: {}",
        tool_label(tool),
        tools.join(", ")
    ))
}

fn never_fits(caller: &str, tool: &str, hold: u64, limit: u64) -> Error {
    let cheaper = match specs::find(tool).map(|spec| spec.kind) {
        Some(ToolKind::Research) => {
            "research with maxPages 0 reserves only its search angles, and fewer angles or isPlanOnly cost less"
        }
        Some(ToolKind::Scrape) => {
            "scrape always reserves 10 credits, so this caller cannot scrape a page at this limit"
        }
        Some(ToolKind::Batch) => "a batch with fewer queries or a lower num reserves less",
        _ => "a lower num or a cheaper tool reserves less",
    };
    Error::Refused {
        code: code::CALLER_REFUSED,
        message: format!(
            "the caller {caller} may spend {} in a whole window (creditsPerDay), and this {} call reserves {}, so it can never fit; {cheaper}",
            counted(limit, "credit", "credits"),
            tool_label(tool),
            counted(hold.max(1), "credit", "credits")
        ),
        remedy: NEVER_FITS_REMEDY,
    }
}

fn limited(caller: &str, spent: &str, retry_after_secs: u64) -> Error {
    let retry_after_secs = retry_after_secs.max(1);
    Error::CallerRateLimited {
        message: format!(
            "the caller {caller} {spent}, and room opens again in {}",
            counted(retry_after_secs, "second", "seconds")
        ),
        retry_after_secs,
    }
}

fn calls_refusal(caller: &str, usage: &CallerUse, limit: u64) -> Option<Error> {
    let recorded = usage.day_calls();
    if recorded.saturating_add(usage.held.calls) < limit {
        return None;
    }
    if recorded >= limit {
        return Some(limited(
            caller,
            &format!("used all {limit} calls that callsPerDay allows in the last 24 hours"),
            usage.secs_until_calls_below(limit),
        ));
    }
    Some(Error::CallerRateLimited {
        message: format!(
            "the caller {caller} made {} in the last 24 hours and has {} still running in this or another ownserp process, which reach callsPerDay {limit} until a running call ends; try again in {}",
            counted(recorded, "call", "calls"),
            counted(usage.held.calls, "call", "calls"),
            counted(HELD_RETRY_SECS, "second", "seconds")
        ),
        retry_after_secs: HELD_RETRY_SECS,
    })
}

fn credits_refusal(caller: &str, usage: &CallerUse, hold: u64, limit: u64) -> Error {
    let day_credits = usage.day_credits();
    let spent = counted(day_credits, "credit", "credits");
    if day_credits.saturating_add(hold) > limit {
        let wait = usage.secs_until_credits_at_most(limit.saturating_sub(hold));
        let reason = format!(
            "has spent {spent} in the last 24 hours, and this call may cost up to {}, more than creditsPerDay {limit} leaves",
            counted(hold, "credit", "credits")
        );
        return limited(caller, &reason, wait);
    }
    Error::CallerRateLimited {
        message: format!(
            "the caller {caller} has spent {spent} in the last 24 hours and holds {} for calls still running in this or another ownserp process, so this call, which may cost up to {}, does not fit creditsPerDay {limit} until a running call ends; try again in {}",
            counted(usage.held.credits, "credit", "credits"),
            counted(hold, "credit", "credits"),
            counted(HELD_RETRY_SECS, "second", "seconds")
        ),
        retry_after_secs: HELD_RETRY_SECS,
    }
}

fn wait_secs(window_started: Instant, window: Duration, now: Instant) -> u64 {
    let remaining = window.saturating_sub(now.saturating_duration_since(window_started));
    whole_seconds_up(remaining)
}

fn unreadable(path: &Path, error: &std::io::Error) -> Error {
    Error::Config(format!(
        "{} cannot be read: {}; fix its permissions or remove it",
        path.display(),
        error.kind()
    ))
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
    use crate::ledger::callers::{Held, Spend};
    use crate::scratch_dir::ScratchDir;
    use crate::tools::specs::ToolSpec;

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
        settings_in(scratch, &pairs, |overrides| crate::config::Overrides {
            enable_batch: Some(false),
            ..overrides
        })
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

    fn spent_at(ts_unix: u64, credits: u64) -> Spend {
        Spend {
            ts_unix,
            credits,
            calls: 1,
        }
    }

    fn day_use(now_unix: u64, recent: Vec<Spend>, held: Held) -> CallerUse {
        CallerUse {
            now_unix,
            recent,
            held,
        }
    }

    #[test]
    fn calls_past_the_day_window_are_refused_until_the_oldest_ages_out() {
        let (policy, _scratch) = loaded(
            "policy-day",
            r#"{"callers": {"alpha": {"callsPerDay": 1}}}"#,
        );
        let caps = policy.expect("policy").caps_of("alpha");
        let now = 1_000_000;
        let fresh = day_use(now, Vec::new(), Held::default());
        assert!(caps.refusal(&fresh, 0).is_none());
        let used = day_use(now, vec![spent_at(now - 3600, 0)], Held::default());
        let error = caps.refusal(&used, 0).expect("second call in the day");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert_eq!(error.retry_after_secs(), Some(82_800));
        let running = caps
            .refusal(&day_use(now, Vec::new(), Held::one_call(0)), 0)
            .expect("a call in flight in another process counts");
        assert_eq!(running.retry_after_secs(), Some(HELD_RETRY_SECS));
        assert!(running.to_string().contains("still running"), "{running}");
    }

    #[test]
    fn the_credits_a_call_charged_count_against_credits_per_day() {
        let (policy, _scratch) = loaded(
            "policy-credits",
            r#"{"callers": {"alpha": {"creditsPerDay": 3}}}"#,
        );
        let policy = policy.expect("policy");
        let caps = policy.caps_of("alpha");
        let now = 1_000_000;
        let spent = day_use(now, vec![spent_at(now - 20, 2)], Held::default());
        assert!(caps.refusal(&spent, 1).is_none(), "one credit left");
        let full = day_use(
            now,
            vec![spent_at(now - 20, 2), spent_at(now - 10, 1)],
            Held::default(),
        );
        let error = caps.refusal(&full, 1).expect("the day's credits are spent");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert!(error.to_string().contains("creditsPerDay 3"), "{error}");
        assert!(error.retry_after_secs().is_some_and(|secs| secs > 0));
        let beta = policy.caps_of("beta");
        assert!(!beta.counts_day(), "beta has no rule");
        assert!(beta.refusal(&full, 50).is_none());
    }

    #[test]
    fn two_scrape_calls_running_at_once_cannot_both_hold_a_ten_credit_day() {
        let (policy, _scratch) = loaded(
            "policy-held",
            r#"{"callers": {"alpha": {"creditsPerDay": 10}}}"#,
        );
        let policy = policy.expect("policy");
        let page = json!({"url": "https://example.com"});
        let hold = policy.credits_to_hold(Some("alpha"), "scrape", page.as_object());
        assert_eq!(hold, 10);
        let caps = policy.caps_of("alpha");
        let now = 1_000_000;
        let fresh = day_use(now, Vec::new(), Held::default());
        assert!(caps.refusal(&fresh, hold).is_none());
        let error = caps
            .refusal(&day_use(now, Vec::new(), Held::one_call(hold)), hold)
            .expect("the second read would pass the day");
        assert_eq!(error.code(), "ownserp.caller_rate_limited");
        assert!(error.to_string().contains("calls still running"), "{error}");
        assert_eq!(error.retry_after_secs(), Some(HELD_RETRY_SECS));
        let settled = day_use(now, vec![spent_at(now, 2)], Held::default());
        assert!(
            caps.refusal(&settled, 8).is_none(),
            "the settled read freed its hold"
        );
        let error = caps
            .refusal(&settled, hold)
            .expect("two credits spent leave no room for a ten-credit hold");
        assert!(error.to_string().contains("has spent 2 credits"), "{error}");
        assert!(error.retry_after_secs().is_some_and(|secs| secs > 60));
    }

    #[test]
    fn power_credits_load_with_the_other_limits_and_reach_the_caps() {
        let (policy, _scratch) = loaded(
            "policy-power",
            r#"{"callers": {"alpha": {"powerCredits": 500, "creditsPerDay": 40}}}"#,
        );
        let policy = policy.expect("policy");
        let caps = policy.caps_of("alpha");
        assert_eq!(caps.power_credits, Some(500));
        assert!(caps.limits_spend());
        assert_eq!(policy.caps_of("beta").power_credits, None);
        assert!(!policy.caps_of("beta").limits_spend());
    }

    #[test]
    fn an_invalid_power_credits_refuses_the_load_and_names_the_field() {
        for (label, power) in [
            ("policy-power-zero", "0"),
            ("policy-power-high", "1000000001"),
        ] {
            let (policy, _scratch) = loaded(
                label,
                &format!(r#"{{"callers": {{"alpha": {{"powerCredits": {power}}}}}}}"#),
            );
            let message = config_message(policy);
            assert!(
                message.contains(&format!("powerCredits of alpha is {power}")),
                "{label}: {message}"
            );
        }
        let (policy, _scratch) = loaded(
            "policy-power-text",
            r#"{"callers": {"alpha": {"powerCredits": "many"}}}"#,
        );
        let message = config_message(policy);
        assert!(
            message.contains("not valid caller policy JSON"),
            "{message}"
        );
    }

    #[test]
    fn an_entry_for_a_caller_no_token_names_is_warned_once_and_the_others_hold() {
        let warnings = crate::audit::capture::warnings_during(|| {
            let (policy, _scratch) = loaded(
                "policy-unknown-caller",
                r#"{"callers": {"gamma": {"callsPerDay": 5}, "alpha": {"tools": ["search"]}}}"#,
            );
            let policy = policy.expect("the server starts");
            let now = Instant::now();
            assert!(policy.admit(Some("alpha"), "news", 1, now).is_err());
            assert!(policy.admit(Some("alpha"), "search", 1, now).is_ok());
        });
        let named_callers: Vec<_> = warnings
            .iter()
            .filter_map(|warning| warning.get("callers"))
            .collect();
        assert_eq!(named_callers, ["gamma"], "{warnings:?}");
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
    fn a_policy_others_can_read_is_closed_and_its_rules_hold() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("policy-shared");
        let body = r#"{"callers": {"alpha": {"tools": ["search"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let path = scratch.join(POLICY_FILE);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let policy = CallerPolicy::load(&settings).expect("policy");
        assert!(policy.has_rule("alpha"));
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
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
        assert!(
            policy.admit(Some("alpha"), "news", 0, start).is_err(),
            "a call reads only the copy in memory"
        );
        let later = start + RECHECK_EVERY;
        policy.refresh(later);
        policy
            .admit(Some("alpha"), "news", 0, later)
            .expect("news is allowed now");
        let healthy = policy.health(later).expect("a policy source");
        assert!(!healthy.is_reload_failing);
        assert_eq!(healthy.last_good_age, Some(Duration::ZERO));
        write_policy(&scratch, r#"{"callers": {"alpha": {"tools": ["crawl"]}}}"#);
        let broken = later + RECHECK_EVERY;
        policy.refresh(broken);
        policy
            .admit(Some("alpha"), "news", 0, broken)
            .expect("the last good copy stays in use");
        assert_eq!(
            policy.tools_of(Some("alpha")),
            Some(vec!["search".to_owned(), "news".to_owned()])
        );
        let failing = policy
            .health(broken + Duration::from_secs(30))
            .expect("a policy source");
        assert!(failing.is_reload_failing);
        assert_eq!(failing.last_good_age, Some(Duration::from_secs(31)));
        write_policy(&scratch, body);
        let healed = broken + RECHECK_EVERY;
        policy.refresh(healed);
        let health = policy.health(healed).expect("a policy source");
        assert!(!health.is_reload_failing);
        assert!(policy.admit(Some("alpha"), "news", 0, healed).is_err());
    }

    #[test]
    fn a_removed_store_token_that_the_policy_names_stops_no_start_and_keeps_its_limits_for_a_new_one()
     {
        let scratch = ScratchDir::new("policy-store-change");
        let store = scratch.join("tokens.json");
        crate::token_store::create_token(&store, "gamma", None, 1_800_000_000, &[])
            .expect("create");
        let body = r#"{"callers": {"gamma": {"tools": ["search"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings).expect("policy");
        assert_eq!(
            caller_policy_naming(&store, "gamma").expect("readable"),
            Some(scratch.join(POLICY_FILE))
        );
        assert_eq!(
            caller_policy_naming(&store, "alpha").expect("readable"),
            None
        );
        crate::token_store::remove_token(&store, "gamma").expect("remove");
        let now = Instant::now() + RECHECK_EVERY;
        policy.refresh(now);
        let health = policy.health(now).expect("a policy source");
        assert!(!health.is_reload_failing);
        let restarted = CallerPolicy::load(&settings).expect("a restart works");
        let note = caller_policy_note(&settings).expect("note");
        assert!(note.contains("no bearer token is named gamma"), "{note}");
        crate::token_store::create_token(&store, "gamma", None, 1_800_000_000, &[])
            .expect("create again");
        for policy in [policy, restarted] {
            assert!(
                policy.admit(Some("gamma"), "news", 0, now).is_err(),
                "a token made later never answers a call without its limits"
            );
        }
    }

    #[test]
    fn a_policy_without_a_source_reports_no_health_and_naming_without_a_file_is_none() {
        let policy = CallerPolicy::default();
        assert!(policy.health(Instant::now()).is_none());
        policy.refresh(Instant::now());
        let scratch = ScratchDir::new("policy-naming-absent");
        assert_eq!(
            caller_policy_naming(&scratch.join("tokens.json"), "alpha").expect("absent"),
            None
        );
    }

    #[test]
    fn a_truncated_policy_file_is_a_config_error_that_names_the_file() {
        let scratch = ScratchDir::new("policy-naming-truncated");
        write_policy(&scratch, r#"{"callers": {"alpha": {"tools": ["sea"#);
        let error = caller_policy_naming(&scratch.join("tokens.json"), "alpha")
            .expect_err("a truncated file is refused");
        assert_eq!(error.code(), "ownserp.config_error");
        let message = error.to_string();
        assert!(
            message.contains(&scratch.join(POLICY_FILE).display().to_string()),
            "{message}"
        );
        assert!(
            message.contains("not valid caller policy JSON"),
            "{message}"
        );
    }

    #[test]
    fn refusals_are_counted_by_kind() {
        let (policy, _scratch) = loaded(
            "policy-counts",
            r#"{"callers": {"alpha": {"tools": ["search"], "callsPerMinute": 1}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        assert!(policy.admit(Some("alpha"), "news", 0, now).is_err());
        policy
            .admit(Some("alpha"), "search", 0, now)
            .expect("first");
        assert!(policy.admit(Some("alpha"), "search", 0, now).is_err());
        let outside = policy
            .tool_refusal(Some("alpha"), "news")
            .expect("a refusal made over MCP");
        policy.note_refusal(&outside);
        policy.note_refusal(&Error::Cancelled);
        let health = policy.health(now).expect("a policy source");
        assert_eq!(health.refused_calls, 2);
        assert_eq!(health.rate_limited_calls, 1);
        assert!(policy.has_rule("alpha"));
        assert!(!policy.has_rule("beta"));
    }

    #[test]
    fn a_check_runs_the_same_rules_but_holds_and_counts_nothing() {
        let (policy, _scratch) = loaded(
            "policy-check",
            r#"{"callers": {"alpha": {"callsPerMinute": 1, "creditsPerDay": 5}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        for _ in 0..3 {
            policy
                .check_admit(Some("alpha"), "search", 1, now)
                .expect("a check takes no call from the window");
        }
        let never = policy
            .check_admit(Some("alpha"), "scrape", 10, now)
            .expect_err("a ten-credit hold never fits five");
        assert_eq!(never.code(), "ownserp.caller_refused");
        policy
            .admit(Some("alpha"), "search", 1, now)
            .expect("the real admit");
        let limited = policy
            .check_admit(Some("alpha"), "search", 1, now)
            .expect_err("the minute window is used");
        assert_eq!(limited.code(), "ownserp.caller_rate_limited");
        policy
            .check_admit(None, "search", 1, now)
            .expect("stdio has no caller");
        policy
            .check_admit(Some("beta"), "search", 1, now)
            .expect("beta has no rule");
    }

    #[test]
    fn research_reserves_no_page_reads_for_a_caller_that_may_not_scrape() {
        let (policy, _scratch) = loaded(
            "policy-research-reads",
            r#"{"callers": {"alpha": {"tools": ["research", "search"], "creditsPerDay": 10}}}"#,
        );
        let policy = policy.expect("policy");
        let question = json!({"question": "tides"});
        assert_eq!(
            policy.credits_to_hold(Some("alpha"), "research", question.as_object()),
            2
        );
        assert_eq!(
            policy.credits_to_hold(Some("beta"), "research", question.as_object()),
            2 + 6 * 10
        );
        assert_eq!(
            policy.credits_to_hold(None, "research", question.as_object()),
            0
        );
        policy
            .admit(Some("alpha"), "research", 2, Instant::now())
            .expect("two credits fit a ten-credit window");
    }

    #[test]
    fn research_reserves_no_page_reads_when_allowed_tools_leaves_scrape_out() {
        let scratch = ScratchDir::new("policy-research-allowed");
        std::fs::write(scratch.profile(), "allowed_tools = [\"research\"]\n").expect("profile");
        let body = r#"{"callers": {"alpha": {"tools": ["research", "scrape"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings).expect("policy");
        let question = json!({"question": "tides"});
        for caller in ["alpha", "beta"] {
            let hold = policy.credits_to_hold(Some(caller), "research", question.as_object());
            assert_eq!(hold, 2, "{caller}");
        }
        let (open, _open_scratch) = loaded("policy-research-open", body);
        let open = open.expect("policy");
        let hold = open.credits_to_hold(Some("alpha"), "research", question.as_object());
        assert_eq!(hold, 2 + 6 * 10);
    }

    #[test]
    fn a_call_whose_hold_passes_credits_per_day_is_refused_for_good_with_a_cheaper_call() {
        let (policy, _scratch) = loaded(
            "policy-never-fits",
            r#"{"callers": {"alpha": {"creditsPerDay": 9}}}"#,
        );
        let policy = policy.expect("policy");
        let now = Instant::now();
        let error = policy
            .admit(Some("alpha"), "scrape", 10, now)
            .expect_err("a scrape reserves ten credits");
        assert_eq!(error.code(), "ownserp.caller_refused");
        assert!(!error.is_retryable());
        assert!(error.retry_after_secs().is_none());
        let text = error.to_string();
        assert!(text.contains("reserves 10 credits"), "{text}");
        assert!(text.contains("9 credits"), "{text}");
        assert!(error.remedy().contains("operator"), "{}", error.remedy());
        let research = policy
            .admit(Some("alpha"), "research", 62, now)
            .expect_err("default research reserves 62 credits");
        assert!(research.to_string().contains("maxPages 0"), "{research}");
        assert!(!policy.can_ever_fit(Some("alpha"), "scrape"));
        for fits in ["research", "search", "maps", "status", "batch"] {
            assert!(policy.can_ever_fit(Some("alpha"), fits), "{fits}");
        }
        assert!(policy.can_ever_fit(Some("beta"), "scrape"));
        assert!(policy.can_ever_fit(None, "scrape"));
    }

    #[test]
    fn every_tool_and_window_either_never_fits_or_admits_after_the_named_wait() {
        let scratch = ScratchDir::new("policy-cross-product");
        let settings = settings_with_policy(&scratch, None);
        let tools: Vec<&'static ToolSpec> = specs::enabled_specs(&settings);
        assert!(!tools.is_empty());
        for limit in [1u64, 2, 3, 9, 10, 11, 61, 62, 63, 1000] {
            write_policy(
                &scratch,
                &format!(
                    r#"{{"callers": {{"alpha": {{"callsPerMinute": 3, "callsPerDay": 50, "creditsPerDay": {limit}}}}}}}"#
                ),
            );
            let policy = CallerPolicy::load(&settings).expect("policy");
            let caps = policy.caps_of("alpha");
            for spec in &tools {
                let mut cases: Vec<Value> = vec![json!({})];
                cases.extend(serde_json::from_str::<Value>(spec.example).ok());
                if spec.kind == ToolKind::Research {
                    cases.push(json!({"question": "tides"}));
                }
                for arguments in &cases {
                    let worst =
                        policy.credits_to_hold(Some("alpha"), spec.name, arguments.as_object());
                    let label = format!("{} limit={limit} worst={worst}", spec.name);
                    for calls in [0, 3] {
                        let minute = MinuteWindow {
                            calls,
                            ..MinuteWindow::starting(Instant::now())
                        };
                        assert_wait_then_admit(&policy, spec.name, worst, limit, minute, &label);
                    }
                    if worst <= limit {
                        for usage in day_states(limit, 1_000_000) {
                            assert_day_wait_then_fits(&caps, worst, usage, &label);
                        }
                    }
                }
                let least_fits = least_hold(spec.name) <= limit;
                assert_eq!(policy.can_ever_fit(Some("alpha"), spec.name), least_fits);
            }
        }
    }

    #[test]
    fn a_free_tool_works_when_the_day_credits_are_spent_and_still_counts_as_a_call() {
        let now = 1_000_000;
        let spent = |calls: usize| day_use(now, vec![spent_at(now, 5); calls], Held::default());
        let caps = CallerCaps::limited_to("alpha", Some(3), Some(5), None);
        assert!(caps.refusal(&spent(1), 0).is_none(), "status costs nothing");
        assert!(caps.refusal(&spent(1), 1).is_some(), "a paid call waits");
        let calls = caps.refusal(&spent(3), 0).expect("callsPerDay still holds");
        assert!(calls.to_string().contains("callsPerDay"), "{calls}");
    }

    fn day_states(limit: u64, now: u64) -> Vec<CallerUse> {
        let mut busy = vec![spent_at(now, limit - 1)];
        busy.extend((1..50).map(|_| spent_at(now, 0)));
        let running = Held {
            credits: limit,
            calls: 0,
        };
        vec![
            day_use(now, Vec::new(), Held::default()),
            day_use(now, vec![spent_at(now, limit / 2)], Held::default()),
            day_use(now, vec![spent_at(now, limit)], Held::default()),
            day_use(now, Vec::new(), running),
            day_use(now, busy, Held::default()),
        ]
    }

    fn assert_day_wait_then_fits(caps: &CallerCaps, worst: u64, mut usage: CallerUse, label: &str) {
        let mut waits = 0;
        while let Some(error) = caps.refusal(&usage, worst) {
            let wait = error
                .retry_after_secs()
                .unwrap_or_else(|| panic!("{label}: a day refusal names its wait: {error}"));
            assert!(error.is_retryable(), "{label}");
            assert_eq!(error.code(), "ownserp.caller_rate_limited", "{label}");
            waits += 1;
            assert!(waits <= 3, "{label}: still refused after {waits} waits");
            usage.held = Held::default();
            usage.now_unix += wait;
        }
    }

    fn assert_wait_then_admit(
        policy: &CallerPolicy,
        tool: &str,
        worst: u64,
        limit: u64,
        minute: MinuteWindow,
        label: &str,
    ) {
        lock(&policy.state).minutes = HashMap::from([("alpha".to_owned(), minute)]);
        let mut now = minute.started;
        let mut waits = 0;
        loop {
            match policy.admit(Some("alpha"), tool, worst, now) {
                Ok(()) => {
                    assert!(worst <= limit, "{label}: admitted past the limit");
                    return;
                }
                Err(error) => match error.retry_after_secs() {
                    None => {
                        assert_eq!(error.code(), "ownserp.caller_refused", "{label}");
                        assert!(!error.is_retryable(), "{label}");
                        assert!(worst > limit, "{label}: {error}");
                        return;
                    }
                    Some(wait) => {
                        assert!(error.is_retryable(), "{label}");
                        assert!(worst <= limit, "{label}: {error}");
                        waits += 1;
                        assert!(waits <= 3, "{label}: still refused after {waits} waits");
                        now += Duration::from_secs(wait);
                    }
                },
            }
        }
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
