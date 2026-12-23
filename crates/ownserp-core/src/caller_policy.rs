use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::config::{Settings, read_token_file_entries};
use crate::error::{Error, Result, code};
use crate::file_safety::read_private_text_retrying;
use crate::file_stamp::{FileStamp, stamp_of};
use crate::ledger::{ChainUse, Ledger, ledger_file_path};
use crate::numbers::{CallerNumbers, ReferenceNumber, shared_credits_number};
use crate::sync::lock;
use crate::text::{LABEL_CHARS, clean, tool_label};
use crate::token_store::TokenStore;
use crate::tools::specs;
use crate::work_states::{self, CALLER_POLICY, CALLER_POLICY_ENTRY, Report};

pub(crate) const POLICY_FILE: &str = "callers.json";
const MAX_POLICY_BYTES: u64 = 64 * 1024;
const MINUTE: Duration = Duration::from_secs(60);
const POLICY_SHAPE: &str = r#"{"callers": {"<token name>": {"tools": ["search"], "callsPerMinute": 60, "callsPerDay": 5000, "creditsPerDay": 2000, "powerCredits": 5000}}}"#;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    callers: Members<GivenEntry>,
}

/// The members of a JSON object in their order, so a name that is written twice is seen.
#[derive(Debug)]
struct Members<T>(Vec<(String, T)>);

struct MembersVisitor<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Members<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_map(MembersVisitor(PhantomData))
    }
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for MembersVisitor<T> {
    type Value = Members<T>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        mut entries: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut found = Vec::new();
        while let Some(member) = entries.next_entry()? {
            found.push(member);
        }
        Ok(Members(found))
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GivenEntry {
    Members(Members<Value>),
    Other(IgnoredAny),
}

/// What the `tools` of an entry say.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GivenTools {
    Unset,
    Names(Vec<String>),
    Unreadable,
}

impl GivenTools {
    fn narrowed_by(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unreadable, _) | (_, Self::Unreadable) => Self::Unreadable,
            (Self::Unset, found) | (found, Self::Unset) => found,
            (Self::Names(names), Self::Names(others)) => {
                Self::Names(kept_among(names, Some(&others)))
            }
        }
    }
}

fn kept_among(names: Vec<String>, allowed: Option<&Vec<String>>) -> Vec<String> {
    names
        .into_iter()
        .filter(|name| allowed.is_none_or(|allowed| allowed.contains(name)))
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CallerRule {
    tools: Option<Vec<String>>,
    numbers: CallerNumbers,
}

/// One caller's entries while they are read; `problems` make its tool list uncertain, `remarks` do not.
#[derive(Debug)]
struct EntryReader<'a> {
    caller: &'a str,
    tools: GivenTools,
    numbers: CallerNumbers,
    problems: Vec<String>,
    remarks: &'a mut Vec<String>,
}

impl EntryReader<'_> {
    fn read(&mut self, entry: GivenEntry) {
        let GivenEntry::Members(Members(members)) = entry else {
            self.problems.push("is not an object".to_owned());
            self.tools = GivenTools::Unreadable;
            return;
        };
        let mut found = GivenTools::Unset;
        let mut has_unknown_member = false;
        for (name, value) in members {
            match name.as_str() {
                "tools" => {
                    let given = self.tools_from(value);
                    if found != GivenTools::Unset {
                        self.problems.push("holds tools more than once".to_owned());
                    }
                    found = found.narrowed_by(given);
                }
                "callsPerMinute" => self.numbers.calls_per_minute = self.number(&name, &value),
                "callsPerDay" => self.numbers.calls_per_day = self.number(&name, &value),
                "creditsPerDay" => self.numbers.credits_per_day = self.number(&name, &value),
                "powerCredits" => self.numbers.power_credits = self.number(&name, &value),
                _ => {
                    has_unknown_member = true;
                    self.problems.push(format!(
                        "holds {}, which is not a member of an entry",
                        tool_label(&name)
                    ));
                }
            }
        }
        // The unknown member may be a misspelled tools, so no list does not mean every tool.
        if has_unknown_member && found == GivenTools::Unset {
            found = GivenTools::Unreadable;
        }
        self.tools = std::mem::replace(&mut self.tools, GivenTools::Unset).narrowed_by(found);
    }

    fn tools_from(&mut self, value: Value) -> GivenTools {
        let names = match value {
            Value::Null => return GivenTools::Unset,
            Value::Array(names) => names,
            _ => {
                self.problems
                    .push("holds tools that are not a list".to_owned());
                return GivenTools::Unreadable;
            }
        };
        if names.is_empty() {
            self.problems.push(
                "holds an empty tools list, so it allows no tool; leave tools out to allow every tool"
                    .to_owned(),
            );
        }
        let mut known = Vec::new();
        for name in names {
            match name.as_str().filter(|name| specs::find(name).is_some()) {
                Some(name) => known.push(name.to_owned()),
                None => self.problems.push(format!(
                    "lists {}, which is not a tool",
                    clean(name.as_str().unwrap_or(&name.to_string()), LABEL_CHARS)
                )),
            }
        }
        GivenTools::Names(known)
    }

    fn number(&mut self, name: &str, given: &Value) -> Option<u64> {
        if given.is_null() {
            return None;
        }
        let number = given.as_u64();
        if number.is_none() {
            self.remarks.push(format!(
                "{name} of {} is {}, which is not a whole number of 0 or more, so it is left out",
                tool_label(self.caller),
                clean(&given.to_string(), LABEL_CHARS)
            ));
        }
        number
    }

    // A broken entry never allows more than its last good version did, and without one only what it surely names.
    fn rule(self, last_good: Option<&CallerRule>) -> (CallerRule, Vec<String>) {
        let tools = match self.tools {
            GivenTools::Unset => None,
            GivenTools::Names(names) if self.problems.is_empty() => Some(names),
            GivenTools::Names(names) => Some(kept_among(
                names,
                last_good.and_then(|rule| rule.tools.as_ref()),
            )),
            GivenTools::Unreadable => {
                last_good.map_or_else(|| Some(Vec::new()), |rule| rule.tools.clone())
            }
        };
        let rule = CallerRule {
            tools,
            numbers: self.numbers,
        };
        (rule, self.problems)
    }
}

type Rules = BTreeMap<String, CallerRule>;

#[derive(Debug, Default)]
struct ReadPolicy {
    rules: Rules,
    broken_entries: BTreeMap<String, String>,
    remarks: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct MinuteWindow {
    started: Instant,
    calls: u64,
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

#[derive(Debug, Default)]
struct PolicyState {
    rules: Arc<Rules>,
    last_good_rules: Rules,
    broken_entries: BTreeMap<String, String>,
    file_problem: Option<String>,
    known_callers: BTreeSet<String>,
    stamps: Stamps,
    is_missing: bool,
    confirmed_at: Option<Instant>,
    minutes: HashMap<String, MinuteWindow>,
}

impl PolicyState {
    // While the file cannot be read, a caller that is newer than its last good version may have an entry in it.
    fn is_unknown(&self, caller: &str) -> bool {
        self.file_problem.is_some()
            && !self.rules.contains_key(caller)
            && !self.known_callers.contains(caller)
    }

    fn tools_of(&self, caller: &str) -> Option<Vec<String>> {
        if self.is_unknown(caller) {
            return Some(Vec::new());
        }
        self.rules.get(caller).and_then(|rule| rule.tools.clone())
    }
}

#[derive(Debug)]
struct PolicySource {
    path: PathBuf,
    store: PathBuf,
    ledger_dir: PathBuf,
}

/// When the policy and the two files that name the callers changed last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Stamps {
    policy: Option<FileStamp>,
    token_store: Option<FileStamp>,
    token_file: Option<FileStamp>,
}

impl PolicySource {
    fn from_settings(settings: &Settings) -> Option<Self> {
        let store = settings.token_store()?;
        Some(Self {
            path: policy_path(store)?,
            store: store.to_path_buf(),
            ledger_dir: settings.ledger_dir().to_path_buf(),
        })
    }

    fn label(&self) -> String {
        policy_label(&self.path)
    }

    fn stamps(&self, settings: &Settings) -> Result<Stamps> {
        let stamp = |path: &Path| stamp_of(path).map_err(|error| unreadable(path, &error));
        Ok(Stamps {
            policy: stamp(&self.path)?,
            token_store: stamp(&self.store)?,
            token_file: match settings.bearer_token_file() {
                Some(path) => stamp(path)?,
                None => None,
            },
        })
    }

    fn read(&self, settings: &Settings, last_good: &Rules) -> Result<ReadPolicy> {
        if let Err(error) = std::fs::symlink_metadata(&self.path)
            && error.kind() == std::io::ErrorKind::NotFound
        {
            return Ok(ReadPolicy::default());
        }
        let file = read_policy_file(&self.path, &self.label())?;
        let mut entries: BTreeMap<String, Vec<GivenEntry>> = BTreeMap::new();
        for (caller, entry) in file.callers.0 {
            entries.entry(caller).or_default().push(entry);
        }
        let mut read = ReadPolicy::default();
        for (caller, given) in entries {
            let mut reader = EntryReader {
                caller: &caller,
                tools: GivenTools::Unset,
                numbers: CallerNumbers::default(),
                problems: Vec::new(),
                remarks: &mut read.remarks,
            };
            if given.len() > 1 {
                reader
                    .problems
                    .push("stands in the file more than once".to_owned());
            }
            for entry in given {
                reader.read(entry);
            }
            let (rule, problems) = reader.rule(last_good.get(&caller));
            read.remarks
                .extend(turned_off_remark(settings, &caller, &rule));
            if !problems.is_empty() {
                let allowed = rule.tools.as_ref().map_or_else(
                    || "every tool".to_owned(),
                    |tools| {
                        if tools.is_empty() {
                            "no tool".to_owned()
                        } else {
                            tools.join(", ")
                        }
                    },
                );
                read.broken_entries.insert(
                    caller.clone(),
                    format!(
                        "it {}; until it is fixed it allows {allowed}",
                        problems.join(" and ")
                    ),
                );
            }
            read.rules.insert(caller, rule);
        }
        Ok(read)
    }

    // The entries stay loaded, so a token made later never answers one call without its tool list.
    fn callers_without_token(rules: &Rules, names: &BTreeSet<String>) -> Vec<String> {
        rules
            .keys()
            .filter(|caller| !names.contains(*caller))
            .map(|caller| tool_label(caller))
            .collect()
    }

    fn caller_names(&self, settings: &Settings) -> Option<BTreeSet<String>> {
        let store = TokenStore::load(&self.store).ok()?;
        let mut names: BTreeSet<String> = store
            .tokens()
            .iter()
            .map(|token| token.name().to_owned())
            .collect();
        names.extend(match settings.bearer_token_file() {
            Some(path) => read_token_file_entries(path)
                .ok()?
                .0
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
            None => settings.static_token_names(),
        });
        Some(names)
    }

    fn warn_about(&self, read: &ReadPolicy, names: Option<&BTreeSet<String>>) {
        let label = self.label();
        for remark in &read.remarks {
            tracing::warn!("{label}: {remark}");
        }
        let callers_without_token = names.map_or_else(Vec::new, |names| {
            Self::callers_without_token(&read.rules, names)
        });
        if !callers_without_token.is_empty() {
            tracing::warn!(
                callers = %callers_without_token.join(", "),
                "{label} has entries for callers no bearer token names, so those entries change nothing until a token with that name exists"
            );
        }
    }

    fn note_file(&self, problem: Option<&str>) {
        let report = Report::new(&CALLER_POLICY, "reading the caller policy callers.json");
        match problem {
            Some(problem) => work_states::note_failure(&self.ledger_dir, &report, problem),
            None => work_states::note_success(&self.ledger_dir, &[report]),
        }
    }

    fn note_entries(&self, broken: &BTreeMap<String, String>, known: &BTreeMap<String, String>) {
        for (caller, problem) in broken {
            if known.get(caller) != Some(problem) {
                work_states::note_failure(&self.ledger_dir, &Report::caller_entry(caller), problem);
            }
        }
        let still_broken: Vec<Report> = broken
            .keys()
            .map(|caller| Report::caller_entry(caller))
            .collect();
        work_states::note_success_except(&self.ledger_dir, &CALLER_POLICY_ENTRY, &still_broken);
    }
}

fn turned_off_remark(settings: &Settings, caller: &str, rule: &CallerRule) -> Option<String> {
    let turned_off: Vec<&str> = rule
        .tools
        .iter()
        .flatten()
        .map(String::as_str)
        .filter(|tool| specs::find(tool).is_some_and(|spec| !specs::enabled(spec, settings)))
        .collect();
    (!turned_off.is_empty()).then(|| {
        format!(
            "the entry of {} lists {}, which allowed_tools or enable_batch turns off on this server, so that caller cannot call it",
            tool_label(caller),
            turned_off.join(", ")
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PolicyHealth {
    pub(crate) is_reload_failing: bool,
    pub(crate) last_good_age: Option<Duration>,
    pub(crate) refused_calls: u64,
}

#[derive(Debug, Default)]
pub(crate) struct CallerPolicy {
    source: Option<PolicySource>,
    state: Mutex<PolicyState>,
    refused_calls: AtomicU64,
}

impl CallerPolicy {
    /// Reads the policy; an entry or a file that cannot be read stops nothing and allows only what is certain.
    pub(crate) fn load(settings: &Settings) -> Self {
        let policy = Self {
            source: PolicySource::from_settings(settings),
            ..Self::default()
        };
        if let Some(source) = &policy.source {
            let now = Instant::now();
            policy.reread(source, settings, source.stamps(settings), now);
            let state = lock(&policy.state);
            source.note_file(state.file_problem.as_deref());
            source.note_entries(&state.broken_entries, &BTreeMap::new());
        }
        policy
    }

    pub(crate) fn has_rule(&self, caller: &str) -> bool {
        let state = lock(&self.state);
        state.rules.contains_key(caller) || state.is_unknown(caller)
    }

    pub(crate) fn tools_of(&self, caller: Option<&str>) -> Option<Vec<String>> {
        lock(&self.state).tools_of(caller?)
    }

    pub(crate) fn tool_refusal(&self, caller: Option<&str>, tool: &str) -> Option<Error> {
        let caller = caller?;
        let state = lock(&self.state);
        let tools = state.tools_of(caller)?;
        if tools.iter().any(|allowed| allowed == tool) {
            return None;
        }
        let is_uncertain = state.is_unknown(caller) || state.broken_entries.contains_key(caller);
        Some(refused(caller, tool, &tools, is_uncertain))
    }

    pub(crate) fn note_refusal(&self, error: &Error) {
        if error.code() == code::CALLER_REFUSED {
            self.refused_calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Refuses a tool outside the caller's list, and counts the call in the caller's minute.
    pub(crate) fn admit(&self, caller: Option<&str>, tool: &str, now: Instant) -> Result<()> {
        if let Some(refusal) = self.tool_refusal(caller, tool) {
            self.note_refusal(&refusal);
            return Err(refusal);
        }
        let Some(caller) = caller else {
            return Ok(());
        };
        let rules = self.rules();
        if rules
            .get(caller)
            .is_some_and(|rule| rule.numbers.calls_per_minute.is_some())
        {
            let mut state = lock(&self.state);
            let window = state
                .minutes
                .entry(caller.to_owned())
                .or_insert_with(|| MinuteWindow::starting(now));
            window.roll(now);
            window.calls = window.calls.saturating_add(1);
        }
        Ok(())
    }

    fn numbers_of(&self, caller: &str) -> CallerNumbers {
        self.rules()
            .get(caller)
            .map(|rule| rule.numbers.clone())
            .unwrap_or_default()
    }

    fn minute_calls(&self, caller: &str, now: Instant) -> u64 {
        lock(&self.state)
            .minutes
            .get(caller)
            .copied()
            .map_or(0, |mut window| {
                window.roll(now);
                window.calls
            })
    }

    pub(crate) fn callers_with_numbers(&self) -> Vec<String> {
        self.rules()
            .iter()
            .filter(|(_, rule)| rule.numbers != CallerNumbers::default())
            .map(|(caller, _)| caller.clone())
            .collect()
    }

    pub(crate) fn numbers_with_use(
        &self,
        settings: &Settings,
        caller: &str,
        chain: Option<&ChainUse>,
        now: Instant,
    ) -> Vec<ReferenceNumber> {
        let numbers = self.numbers_of(caller);
        let minute_calls = Some(self.minute_calls(caller, now));
        numbers_in_chain(settings, &numbers, minute_calls, caller, chain)
    }

    fn rules(&self) -> Arc<Rules> {
        Arc::clone(&lock(&self.state).rules)
    }

    pub(crate) fn refresh(&self, now: Instant, settings: &Settings) {
        let Some(source) = &self.source else {
            return;
        };
        let stamps = source.stamps(settings);
        let (known_problem, known_entries) = {
            let mut state = lock(&self.state);
            if let Ok(stamps) = &stamps {
                if state.file_problem.is_none() && *stamps == state.stamps {
                    state.confirmed_at = Some(now);
                    state.is_missing = false;
                    return;
                }
                // An editor can take the file away for a moment while it saves, and that is no edit.
                let has_vanished = stamps.policy.is_none() && state.stamps.policy.is_some();
                if has_vanished && !std::mem::replace(&mut state.is_missing, true) {
                    return;
                }
            }
            state.is_missing = false;
            (state.file_problem.clone(), state.broken_entries.clone())
        };
        self.reread(source, settings, stamps, now);
        let state = lock(&self.state);
        if state.file_problem != known_problem {
            source.note_file(state.file_problem.as_deref());
        }
        if state.broken_entries != known_entries {
            source.note_entries(&state.broken_entries, &known_entries);
        }
    }

    fn reread(
        &self,
        source: &PolicySource,
        settings: &Settings,
        stamps: Result<Stamps>,
        now: Instant,
    ) {
        let last_good = lock(&self.state).last_good_rules.clone();
        let read = stamps.and_then(|stamps| Ok((source.read(settings, &last_good)?, stamps)));
        let names = source.caller_names(settings);
        if let Ok((read, _)) = &read {
            source.warn_about(read, names.as_ref());
        }
        let mut state = lock(&self.state);
        match read {
            Ok((read, stamps)) => {
                let ReadPolicy {
                    rules,
                    broken_entries,
                    ..
                } = read;
                state
                    .last_good_rules
                    .retain(|caller, _| rules.contains_key(caller));
                for (caller, rule) in &rules {
                    if !broken_entries.contains_key(caller) {
                        state.last_good_rules.insert(caller.clone(), rule.clone());
                    }
                }
                state.rules = Arc::new(rules);
                state.broken_entries = broken_entries;
                state.known_callers = names.unwrap_or_default();
                state.stamps = stamps;
                state.file_problem = None;
                state.confirmed_at = Some(now);
                tracing::info!(callers = state.rules.len(), "read the caller policy");
            }
            Err(error) => state.file_problem = Some(error.problem_text()),
        }
    }

    pub(crate) fn health(&self, now: Instant) -> Option<PolicyHealth> {
        self.source.as_ref()?;
        let state = lock(&self.state);
        Some(PolicyHealth {
            is_reload_failing: state.file_problem.is_some(),
            last_good_age: state
                .confirmed_at
                .map(|confirmed| now.saturating_duration_since(confirmed)),
            refused_calls: self.refused_calls.load(Ordering::Relaxed),
        })
    }
}

fn numbers_in_chain(
    settings: &Settings,
    numbers: &CallerNumbers,
    minute_calls: Option<u64>,
    caller: &str,
    chain: Option<&ChainUse>,
) -> Vec<ReferenceNumber> {
    let day = chain.and_then(|chain| chain.days.get(caller).copied());
    let mut found = numbers.with_use(minute_calls, day);
    found.extend(numbers.power_credits.and_then(|power| {
        shared_credits_number(settings, Some(power), chain.map(|chain| chain.credits))
    }));
    found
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

/// The calling token's name, its numbers from callers.json, and its calls in this minute.
#[derive(Debug, Clone)]
pub(crate) struct ScopedNumbers {
    pub(crate) caller: String,
    pub(crate) numbers: CallerNumbers,
    pub(crate) minute_calls: u64,
}

pub(crate) fn scoped_numbers() -> Option<ScopedNumbers> {
    CALLER_SCOPE
        .try_with(|scope| ScopedNumbers {
            caller: scope.caller.clone(),
            numbers: scope.policy.numbers_of(&scope.caller),
            minute_calls: scope.policy.minute_calls(&scope.caller, Instant::now()),
        })
        .ok()
}

pub(crate) fn chain_use_on_disk(settings: &Settings, callers: &[String]) -> Option<ChainUse> {
    let ledger = ledger_file_path(settings.ledger_dir());
    match ledger.try_exists() {
        Ok(false) => Some(ChainUse::unspent(callers)),
        _ => Ledger::read_chain_use(&ledger, callers),
    }
}

/// One line that says where the caller policy file is and what it holds, or why it cannot be read.
pub fn caller_policy_note(settings: &Settings) -> Result<String> {
    let Some(source) = PolicySource::from_settings(settings) else {
        return Ok(format!(
            "caller policy: none, because no config directory resolves; set OWNSERP_TOKEN_STORE to an absolute path, and {POLICY_FILE} in its folder applies"
        ));
    };
    if !source.path.exists() {
        return Ok(format!(
            "{}: not present; every bearer token may call every enabled tool with no reference numbers",
            source.label()
        ));
    }
    let ReadPolicy { rules, remarks, .. } = source.read(settings, &Rules::new())?;
    let callers: Vec<&str> = rules.keys().map(String::as_str).collect();
    let callers_without_token = source
        .caller_names(settings)
        .map_or_else(Vec::new, |names| {
            PolicySource::callers_without_token(&rules, &names)
        });
    let unused_entries_clause = if callers_without_token.is_empty() {
        String::new()
    } else {
        format!(
            "; no bearer token is named {}, so that entry changes nothing until one is",
            callers_without_token.join(" or ")
        )
    };
    let mut text = format!(
        "{}: rules for {} ({}){unused_entries_clause}",
        source.label(),
        callers.len(),
        callers.join(", ")
    );
    for remark in remarks {
        text.push_str(&format!("; {remark}"));
    }
    let names: Vec<String> = rules.keys().cloned().collect();
    let chain = chain_use_on_disk(settings, &names);
    for (caller, rule) in &rules {
        for number in numbers_in_chain(settings, &rule.numbers, None, caller, chain.as_ref()) {
            text.push_str(&format!("; for {}, {}", tool_label(caller), number.text()));
        }
    }
    Ok(text)
}

/// One line for each entry of the caller policy that cannot be used as written, with what it allows until it is fixed.
pub fn caller_policy_problems(settings: &Settings) -> Vec<String> {
    PolicySource::from_settings(settings)
        .and_then(|source| source.read(settings, &Rules::new()).ok())
        .map(|read| read.broken_entries)
        .unwrap_or_default()
        .into_iter()
        .map(|(caller, problem)| {
            format!(
                "the entry of {} in callers.json: {problem}; a running server never allows more than the last good version of the entry did",
                tool_label(&caller)
            )
        })
        .collect()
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
    let has_entry = file.callers.0.iter().any(|(name, _)| name == caller);
    Ok(has_entry.then_some(path))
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
            "{label} is not valid caller policy JSON ({error}); write it as {POLICY_SHAPE}, leaving out what a caller does not need, or remove the file"
        ))
    })
}

fn refused(caller: &str, tool: &str, tools: &[String], is_uncertain: bool) -> Error {
    let tool = tool_label(tool);
    let allowed = if tools.is_empty() {
        "no tool".to_owned()
    } else {
        format!("only these tools: {}", tools.join(", "))
    };
    Error::CallerRefused(if is_uncertain {
        format!(
            "the caller {caller} may not call {tool} now: what callers.json says about it cannot be read as written, so until the operator fixes it this server allows it {allowed}"
        )
    } else {
        format!("the caller {caller} may not call {tool}; this server allows it {allowed}")
    })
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
    use super::*;
    use crate::config::test_support::settings_in;
    use crate::scratch_dir::ScratchDir;

    const ALPHA: &str = "alpha-token-0918273645akblcmdneofpgqhr";
    const SECOND: Duration = Duration::from_secs(1);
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

    fn loaded(label: &str, body: &str) -> (CallerPolicy, ScratchDir) {
        let scratch = ScratchDir::new(label);
        let settings = settings_with_policy(&scratch, Some(body));
        (CallerPolicy::load(&settings), scratch)
    }

    #[test]
    fn a_missing_file_refuses_no_caller() {
        let scratch = ScratchDir::new("policy-missing");
        let settings = settings_with_policy(&scratch, None);
        let policy = CallerPolicy::load(&settings);
        let now = Instant::now();
        assert!(policy.tool_refusal(Some("alpha"), "news").is_none());
        for _ in 0..5 {
            policy.admit(Some("alpha"), "news", now).expect("admitted");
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
        let now = Instant::now();
        assert_eq!(
            policy.tools_of(Some("alpha")),
            Some(vec!["search".to_owned()])
        );
        assert_eq!(policy.tools_of(Some("beta")), None);
        assert_eq!(policy.tools_of(None), None);
        policy
            .admit(Some("alpha"), "search", now)
            .expect("search is allowed");
        let error = policy
            .admit(Some("alpha"), "news", now)
            .expect_err("news is refused");
        assert_eq!(error.code(), "ownserp.caller_refused");
        assert!(error.to_string().contains("search"), "{error}");
        assert!(policy.tool_refusal(Some("alpha"), "news").is_some());
        policy
            .admit(Some("beta"), "news", now)
            .expect("beta has no rule");
        policy
            .admit(None, "news", now)
            .expect("stdio has no caller");
    }

    #[test]
    fn calls_past_the_minute_number_run_and_are_counted_until_the_minute_ends() {
        let (policy, _scratch) = loaded(
            "policy-minute",
            r#"{"callers": {"alpha": {"callsPerMinute": 2}}}"#,
        );
        let start = Instant::now();
        for calls in 1..=5 {
            policy
                .admit(Some("alpha"), "news", start)
                .expect("no call is refused for a number");
            assert_eq!(policy.minute_calls("alpha", start), calls);
        }
        assert_eq!(policy.minute_calls("alpha", start + MINUTE), 0);
        assert_eq!(policy.minute_calls("beta", start), 0);
    }

    #[test]
    fn numbers_load_and_show_what_was_used() {
        let scratch = ScratchDir::new("policy-numbers");
        let body = r#"{"callers": {"alpha": {"powerCredits": 500, "creditsPerDay": 40, "callsPerDay": 1, "callsPerMinute": 0}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings);
        assert_eq!(policy.callers_with_numbers(), ["alpha"]);
        let now = Instant::now();
        policy.admit(Some("alpha"), "search", now).expect("runs");
        let day = crate::ledger::DayUse {
            calls: 2,
            credits: 7,
        };
        let chain = ChainUse {
            credits: 9,
            costliest_call: 5,
            days: BTreeMap::from([("alpha".to_owned(), day)]),
        };
        let shown = |chain: Option<&ChainUse>| -> Vec<(String, u64, Option<u64>, bool)> {
            policy
                .numbers_with_use(&settings, "alpha", chain, now)
                .into_iter()
                .map(|found| {
                    let is_passed = found.is_passed();
                    (found.name, found.number, found.used, is_passed)
                })
                .collect()
        };
        let row = |name: &str, number, used, is_passed| (name.to_owned(), number, used, is_passed);
        assert_eq!(
            shown(Some(&chain)),
            [
                row("callsPerMinute", 0, Some(1), true),
                row("callsPerDay", 1, Some(2), true),
                row("creditsPerDay", 40, Some(7), false),
                row("powerCredits", 500, Some(9), false),
            ]
        );
        assert_eq!(shown(None)[1], row("callsPerDay", 1, None, false));
        assert!(
            policy
                .numbers_with_use(&settings, "beta", None, now)
                .is_empty()
        );
    }

    #[test]
    fn a_number_that_cannot_be_used_is_named_and_stops_no_start() {
        let scratch = ScratchDir::new("policy-bad-numbers");
        let body = r#"{"callers": {"alpha": {"tools": ["search"], "powerCredits": "many", "callsPerDay": -1, "creditsPerDay": 99999999999}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let warnings = crate::audit::capture::warnings_during(|| {
            let policy = CallerPolicy::load(&settings);
            let now = Instant::now();
            assert!(policy.admit(Some("alpha"), "news", now).is_err());
            assert_eq!(
                policy.numbers_of("alpha").credits_per_day,
                Some(99_999_999_999)
            );
            assert_eq!(policy.numbers_of("alpha").power_credits, None);
        });
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        let note = caller_policy_note(&settings).expect("note");
        for part in [
            "powerCredits of alpha is \"many\", which is not a whole number",
            "callsPerDay of alpha is -1",
            "for alpha, creditsPerDay is 99999999999, with 0 used",
        ] {
            assert!(note.contains(part), "{part}: {note}");
        }
    }

    #[test]
    fn an_entry_for_a_caller_no_token_names_is_warned_once_and_the_others_hold() {
        let warnings = crate::audit::capture::warnings_during(|| {
            let (policy, _scratch) = loaded(
                "policy-unknown-caller",
                r#"{"callers": {"gamma": {"callsPerDay": 5}, "alpha": {"tools": ["search"]}}}"#,
            );
            let now = Instant::now();
            assert!(policy.admit(Some("alpha"), "news", now).is_err());
            assert!(policy.admit(Some("alpha"), "search", now).is_ok());
        });
        let named_callers: Vec<_> = warnings
            .iter()
            .filter_map(|warning| warning.get("callers"))
            .collect();
        assert_eq!(named_callers, ["gamma"], "{warnings:?}");
    }

    fn tools_after_start(label: &str, body: &str) -> (Option<Vec<String>>, CallerPolicy) {
        let (policy, _scratch) = loaded(label, body);
        (policy.tools_of(Some("alpha")), policy)
    }

    #[test]
    fn a_broken_entry_stops_no_start_and_allows_only_what_it_surely_names() {
        for (index, (entry, expected)) in [
            (r#"{"tools": ["search", "crawl"]}"#, vec!["search"]),
            (
                r#"{"tools": ["search"], "callsPerHour": 5}"#,
                vec!["search"],
            ),
            (r#"{"toolz": ["search"]}"#, vec![]),
            (r#"{"tools": "search"}"#, vec![]),
            (r#"{"tools": []}"#, vec![]),
            (
                r#"{"tools": ["search"], "tools": ["search", "news"]}"#,
                vec!["search"],
            ),
            (r#"["search"]"#, vec![]),
        ]
        .into_iter()
        .enumerate()
        {
            let body =
                format!(r#"{{"callers": {{"alpha": {entry}, "beta": {{"tools": ["news"]}}}}}}"#);
            let (tools, policy) = tools_after_start(&format!("policy-entry-{index}"), &body);
            let expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
            assert_eq!(tools, Some(expected), "{entry}");
            assert_eq!(policy.tools_of(Some("beta")), Some(vec!["news".to_owned()]));
            assert!(policy.has_rule("alpha"));
            let refusal = policy
                .tool_refusal(Some("alpha"), "images")
                .expect("refused");
            assert!(
                refusal.to_string().contains("cannot be read as written"),
                "{refusal}"
            );
        }
        let twice = r#"{"callers": {"alpha": {"tools": ["search"]}, "alpha": {}}}"#;
        let (tools, _) = tools_after_start("policy-entry-twice", twice);
        assert_eq!(
            tools,
            Some(vec!["search".to_owned()]),
            "the wider twin adds nothing"
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_at_the_start_lets_the_server_start_and_allows_no_tool() {
        let scratch = ScratchDir::new("policy-file-start");
        let settings = settings_with_policy(&scratch, Some("{"));
        let policy = CallerPolicy::load(&settings);
        for caller in ["alpha", "beta"] {
            assert_eq!(policy.tools_of(Some(caller)), Some(Vec::new()));
            assert!(policy.has_rule(caller));
        }
        assert_eq!(policy.tools_of(None), None, "stdio has no caller");
        let error = caller_policy_note(&settings).expect_err("doctor names it");
        assert!(
            error.to_string().contains("not valid caller policy JSON"),
            "{error}"
        );
        write_policy(&scratch, r#"{"callers": {"alpha": {"tools": ["search"]}}}"#);
        policy.refresh(Instant::now(), &settings);
        assert_eq!(
            policy.tools_of(Some("alpha")),
            Some(vec!["search".to_owned()])
        );
        assert_eq!(policy.tools_of(Some("beta")), None);
    }

    #[test]
    fn a_broken_edit_never_allows_more_than_the_last_good_version_did() {
        let scratch = ScratchDir::new("policy-broken-edit");
        let entry = |tools: &str| format!(r#"{{"callers": {{"alpha": {tools}}}}}"#);
        let good = entry(r#"{"tools": ["search", "news"]}"#);
        let settings = settings_with_policy(&scratch, Some(&good));
        let policy = CallerPolicy::load(&settings);
        let mut now = Instant::now();
        let mut after = |body: &str| {
            write_policy(&scratch, body);
            now += SECOND;
            policy.refresh(now, &settings);
            policy.tools_of(Some("alpha")).map(|tools| tools.join(" "))
        };
        let shown = |tools: &str| Some(tools.to_owned());
        assert_eq!(
            after(&entry(r#"{"tools": ["search", "images", "nope"]}"#)),
            shown("search")
        );
        assert_eq!(after(&entry(r#"{"tools": 5}"#)), shown("search news"));
        assert_eq!(after("{"), shown("search news"));
        assert_eq!(after(&entry(r#"{"tools": ["images"]}"#)), shown("images"));
        assert_eq!(
            after(r#"{"callers": {}}"#),
            None,
            "a removed entry is an edit too"
        );
    }

    #[test]
    fn a_caller_newer_than_the_last_good_version_gets_no_tool_while_the_file_is_broken() {
        let scratch = ScratchDir::new("policy-new-caller");
        let settings = settings_with_policy(&scratch, Some(r#"{"callers": {}}"#));
        let policy = CallerPolicy::load(&settings);
        write_policy(&scratch, "{");
        policy.refresh(Instant::now() + SECOND, &settings);
        assert_eq!(policy.tools_of(Some("alpha")), None, "it was known before");
        assert_eq!(policy.tools_of(Some("gamma")), Some(Vec::new()));
    }

    #[test]
    fn a_file_that_vanishes_for_a_moment_keeps_its_rules_and_a_removed_one_ends_them() {
        let scratch = ScratchDir::new("policy-vanishes");
        let body = r#"{"callers": {"alpha": {"tools": ["search"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings);
        let start = Instant::now();
        std::fs::remove_file(scratch.join(POLICY_FILE)).expect("remove");
        policy.refresh(start + SECOND, &settings);
        assert!(policy.has_rule("alpha"));
        policy.refresh(start + SECOND * 2, &settings);
        assert!(!policy.has_rule("alpha"));
    }

    #[test]
    fn a_broken_entry_is_told_to_its_caller_only_and_again_when_it_works() {
        let scratch = ScratchDir::new("policy-told");
        let settings = settings_with_policy(
            &scratch,
            Some(r#"{"callers": {"alpha": {"tools": ["search", "crawl"]}}}"#),
        );
        let policy = CallerPolicy::load(&settings);
        let ledger_dir = settings.ledger_dir();
        let sessions = work_states::Sessions::default();
        let told = |caller: &str| sessions.take_news(ledger_dir, Some(caller), &|_| true);
        assert!(told("beta").is_empty());
        let notes = told("alpha");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].code, "caller_policy.entry_unusable");
        assert!(
            notes[0].message.contains("crawl, which is not a tool"),
            "{notes:?}"
        );
        assert!(told("alpha").is_empty(), "once");
        let problems = caller_policy_problems(&settings);
        assert!(
            problems[0].contains("until it is fixed it allows search"),
            "{problems:?}"
        );
        write_policy(&scratch, r#"{"callers": {"alpha": {"tools": ["search"]}}}"#);
        policy.refresh(Instant::now() + SECOND, &settings);
        assert!(told("beta").is_empty());
        assert_eq!(told("alpha")[0].level, work_states::ProblemLevel::Recovered);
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
        let policy = CallerPolicy::load(&settings);
        assert!(policy.has_rule("alpha"));
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_changed_file_is_read_again_and_a_broken_one_keeps_the_last_good_copy() {
        let scratch = ScratchDir::new("policy-reload");
        let body = r#"{"callers": {"alpha": {"tools": ["search"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings);
        let start = Instant::now();
        assert!(policy.admit(Some("alpha"), "news", start).is_err());
        write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"tools": ["search", "news"]}}}"#,
        );
        assert!(
            policy.admit(Some("alpha"), "news", start).is_err(),
            "a call reads only the copy in memory"
        );
        let later = start + SECOND;
        policy.refresh(later, &settings);
        policy
            .admit(Some("alpha"), "news", later)
            .expect("news is allowed now");
        let healthy = policy.health(later).expect("a policy source");
        assert!(!healthy.is_reload_failing);
        assert_eq!(healthy.last_good_age, Some(Duration::ZERO));
        write_policy(&scratch, "{");
        let broken = later + SECOND;
        policy.refresh(broken, &settings);
        policy
            .admit(Some("alpha"), "news", broken)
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
        let healed = broken + SECOND;
        policy.refresh(healed, &settings);
        let health = policy.health(healed).expect("a policy source");
        assert!(!health.is_reload_failing);
        assert!(policy.admit(Some("alpha"), "news", healed).is_err());
    }

    #[test]
    fn a_removed_store_token_that_the_policy_names_stops_no_start_and_keeps_its_tool_list_for_a_new_one()
     {
        let scratch = ScratchDir::new("policy-store-change");
        let store = scratch.join("tokens.json");
        crate::token_store::create_token(&store, "gamma", None, 1_800_000_000, &[])
            .expect("create");
        let body = r#"{"callers": {"gamma": {"tools": ["search"]}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let policy = CallerPolicy::load(&settings);
        assert_eq!(
            caller_policy_naming(&store, "gamma").expect("readable"),
            Some(scratch.join(POLICY_FILE))
        );
        assert_eq!(
            caller_policy_naming(&store, "alpha").expect("readable"),
            None
        );
        crate::token_store::remove_token(&store, "gamma").expect("remove");
        let now = Instant::now() + SECOND;
        policy.refresh(now, &settings);
        let health = policy.health(now).expect("a policy source");
        assert!(!health.is_reload_failing);
        let restarted = CallerPolicy::load(&settings);
        let note = caller_policy_note(&settings).expect("note");
        assert!(note.contains("no bearer token is named gamma"), "{note}");
        crate::token_store::create_token(&store, "gamma", None, 1_800_000_000, &[])
            .expect("create again");
        for policy in [policy, restarted] {
            assert!(
                policy.admit(Some("gamma"), "news", now).is_err(),
                "a token made later never answers a call without its tool list"
            );
        }
    }

    #[test]
    fn a_policy_without_a_source_reports_no_health_and_naming_without_a_file_is_none() {
        let policy = CallerPolicy::default();
        assert!(policy.health(Instant::now()).is_none());
        policy.refresh(
            Instant::now(),
            &settings_in(&ScratchDir::new("policy-none"), &[], |overrides| overrides),
        );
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
    fn tool_refusals_are_counted() {
        let (policy, _scratch) = loaded(
            "policy-counts",
            r#"{"callers": {"alpha": {"tools": ["search"], "callsPerMinute": 1}}}"#,
        );
        let now = Instant::now();
        assert!(policy.admit(Some("alpha"), "news", now).is_err());
        for _ in 0..2 {
            policy.admit(Some("alpha"), "search", now).expect("runs");
        }
        let outside = policy
            .tool_refusal(Some("alpha"), "news")
            .expect("a refusal made over MCP");
        policy.note_refusal(&outside);
        policy.note_refusal(&Error::Cancelled);
        let health = policy.health(now).expect("a policy source");
        assert_eq!(health.refused_calls, 2);
        assert!(policy.has_rule("alpha"));
        assert!(!policy.has_rule("beta"));
    }

    #[test]
    fn the_note_names_the_callers_and_their_numbers() {
        let scratch = ScratchDir::new("policy-note");
        let body = r#"{"callers": {"alpha": {"tools": ["search"]}, "beta": {"callsPerDay": 9, "callsPerMinute": 3}}}"#;
        let settings = settings_with_policy(&scratch, Some(body));
        let note = caller_policy_note(&settings).expect("note");
        assert!(note.contains("alpha, beta"), "{note}");
        assert!(
            note.contains("for beta, callsPerDay is 9, with 0 used"),
            "{note}"
        );
        assert!(
            note.contains("callsPerMinute is 3, and what was used is not known here"),
            "{note}"
        );
        assert!(!note.contains("for alpha"), "{note}");
    }
}
