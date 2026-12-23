mod hearing;
mod kinds;
mod paid_call;
mod panics;
mod store;

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::VERSION;
use crate::redact::client_text;
use crate::response::NoteCall;
use crate::text::{MESSAGE_CHARS, counted};
use crate::tools::specs::{STATUS_TOOL, USAGE_TOOL};
use crate::utc::{SECONDS_PER_DAY, millis, rfc3339, unix_now};

pub(crate) use hearing::{Listener, Sessions, opening_problems};
pub(crate) use kinds::ProblemKind;
pub(crate) use kinds::{
    ARGS_KEY, CALL_CUT_OFF, CALL_FINISHED_LATE, CALLER_POLICY, CALLER_POLICY_ENTRY,
    FILE_WAS_SHARED, INTERNAL_ERROR, LEDGER_REPLACED, LEDGER_ROW_CUT, LEDGER_ROWS_LOST,
    LEDGER_UNROTATED, LEDGER_UNWRITTEN, PROFILE, PROGRAM_REPLACED, RUN_ONCE_DROPPED,
    RUN_ONCE_UNWRITTEN, SERPER_UNKNOWN_FORM, SERVER_HUNG, SETTINGS_UNUSABLE, SKILL_COPY,
    TOKEN_FILE, TOKEN_STORE,
};
pub use kinds::{PROBLEM_CODES, ProblemLevel, WhoCanFix};
pub(crate) use paid_call::{CallEnd, PaidCall, note_billed, note_paid_request};
pub(crate) use panics::keep_panics_in;
pub use panics::note_panic;
pub(crate) use store::{has_own_mark, make_own_mark};

use kinds::Lifetime;

/// The caller of stdio and of the command line, which have no bearer token name.
const OPERATOR: &str = "";
const WAITING_ROWS_KEY: &str = "rows:";

type States = BTreeMap<String, Entry>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum WorkState {
    /// It runs now, which is no problem.
    Running,
    /// It fails until the same thing works again.
    Failing,
    /// It happened and is over.
    Happened,
    /// What failed works again.
    Recovered,
}

/// One problem of ownserp itself, in the shape that every surface shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
#[schemars(description = "")]
pub struct Problem {
    /// The stable code, one of `PROBLEM_CODES`.
    pub code: String,
    /// How bad it is.
    pub level: ProblemLevel,
    /// The part of ownserp that it concerns.
    pub area: String,
    /// What happened.
    pub message: String,
    /// What it means for the caller.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effect: String,
    /// Whether it still counts.
    pub is_open: bool,
    /// When it began, as an RFC 3339 time.
    pub first_at: String,
    /// When it was seen last, as an RFC 3339 time.
    pub last_at: String,
    /// How often it was seen.
    pub count: u64,
    /// Who can solve it.
    pub who_can_fix: WhoCanFix,
    /// The step that solves it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remedy: String,
    /// The place in the code or the part of the work, for a developer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    /// The version of ownserp that saw it last.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub(crate) next_call: Option<NoteCall>,
}

impl Problem {
    /// The whole problem in one line, for a text that an AI or a person reads.
    #[must_use]
    pub fn line(&self) -> String {
        let message = self.message.trim_end_matches('.');
        let mut line = if self.level == ProblemLevel::Recovered {
            format!("{message} (recovered: {}).", self.code)
        } else {
            let times = if self.count > 1 {
                format!(", {} times", self.count)
            } else {
                String::new()
            };
            format!(
                "{message} ({}: {}, since {}{times}).",
                self.level.as_str(),
                self.code,
                self.first_at
            )
        };
        if !self.effect.is_empty() {
            line.push_str(&format!(" Effect: {}.", self.effect));
        }
        if !self.remedy.is_empty() {
            line.push_str(&format!(
                " Fix ({}): {}.",
                self.who_can_fix.as_str(),
                self.remedy.trim_end_matches('.')
            ));
        }
        if let Some(place) = &self.place {
            line.push_str(&format!(" Place: {place}."));
        }
        if let Some(call) = &self.next_call {
            line.push_str(&format!(" Next call: {}.", call.text()));
        }
        line
    }
}

/// A paid call that runs now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "")]
pub(crate) struct RunningCall {
    pub(crate) what: String,
    pub(crate) since: String,
}

/// What the code reports: which kind of problem it is, and what it concerns.
#[derive(Debug, Clone)]
pub(crate) struct Report {
    kind: &'static ProblemKind,
    key: String,
    subject: String,
    effect: String,
    remedy: String,
    place: Option<String>,
    caller: Option<String>,
    next_call: Option<NoteCall>,
    is_of_this_process: bool,
}

impl Report {
    /// `subject` fills "<subject> fails: <cause>"; an empty one makes the cause the whole message.
    pub(crate) fn new(kind: &'static ProblemKind, subject: &str) -> Self {
        Self {
            kind,
            key: kind.code.to_owned(),
            subject: subject.to_owned(),
            effect: kind.effect.to_owned(),
            remedy: kind.remedy.to_owned(),
            place: None,
            caller: None,
            next_call: None,
            is_of_this_process: false,
        }
    }

    pub(crate) fn at_place(self, place: &str) -> Self {
        Self {
            key: format!("{}@{place}", self.kind.code),
            place: Some(place.to_owned()),
            ..self
        }
    }

    pub(crate) fn of_caller(self, caller: Option<&str>) -> Self {
        let caller = caller.unwrap_or(OPERATOR);
        Self {
            key: format!("{}@{caller}", self.kind.code),
            caller: Some(caller.to_owned()),
            ..self
        }
    }

    /// Another process can be fine, so the problem never reaches the shared file.
    pub(crate) fn of_this_process(self) -> Self {
        Self {
            is_of_this_process: true,
            ..self
        }
    }

    pub(crate) fn with_effect(self, effect: &str) -> Self {
        Self {
            effect: effect.to_owned(),
            ..self
        }
    }

    fn offering(self, call: NoteCall) -> Self {
        Self {
            next_call: Some(call),
            ..self
        }
    }

    pub(crate) fn passage_model() -> Self {
        Self::new(&kinds::PASSAGE_MODEL, "the download of the passage model")
    }

    pub(crate) fn ledger() -> Self {
        Self::new(&kinds::LEDGER_UNWRITTEN, "writing the ledger")
    }

    pub(crate) fn ledger_busy() -> Self {
        Self::new(&kinds::LEDGER_BUSY, "").of_this_process()
    }

    pub(crate) fn direct_connection() -> Self {
        Self::new(
            &kinds::CONNECTION_PROXY,
            "the direct connection to the internet",
        )
    }

    pub(crate) fn refused_api_key() -> Self {
        Self::new(&kinds::API_KEY_REFUSED, "the Serper API key")
    }

    pub(crate) fn unusable_api_key() -> Self {
        Self::new(&kinds::API_KEY_UNUSABLE, "").of_this_process()
    }

    pub(crate) fn serper_credits() -> Self {
        Self::new(&kinds::SERPER_NO_CREDITS, "paying from the Serper account").offering(
            NoteCall::new(
                USAGE_TOOL,
                serde_json::json!({"live": true}),
                "it reads the balance of the account for free",
            ),
        )
    }

    pub(crate) fn serper() -> Self {
        Self::new(&kinds::SERPER_FAILING, "calling Serper").offering(NoteCall::new(
            STATUS_TOOL,
            serde_json::json!({}),
            "it says for free whether Serper is up",
        ))
    }

    pub(crate) fn setting(name: &str) -> Self {
        let report = Self::new(&kinds::SETTING_WITHOUT_EFFECT, "").of_this_process();
        Self {
            key: format!("{}@{name}", report.kind.code),
            ..report
        }
    }

    pub(crate) fn caller_entry(caller: &str) -> Self {
        let subject = format!("the entry of {caller} in callers.json");
        Self::new(&kinds::CALLER_POLICY_ENTRY, &subject).of_caller(Some(caller))
    }

    fn problem_list() -> Self {
        Self::new(&kinds::PROBLEM_LIST, "keeping the list of open problems").of_this_process()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    code: String,
    area: String,
    level: ProblemLevel,
    who_can_fix: WhoCanFix,
    state: WorkState,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    subject: String,
    cause: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    effect: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    remedy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<String>,
    version: String,
    first_at: u64,
    last_at: u64,
    // Grows with each change that is news, so a listener can tell what it heard.
    news_id: u64,
    count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open_until: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_told_once: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_call: Option<NoteCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    told: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shell: Option<hearing::ShellMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<String>,
}

fn cleaned(text: &str) -> String {
    client_text(text, MESSAGE_CHARS)
}

fn next_news_id(before: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, millis);
    now.max(before.saturating_add(1))
}

impl Entry {
    fn new(report: &Report, state: WorkState, cause: &str, now: u64) -> Self {
        Self {
            code: report.kind.code.to_owned(),
            area: report.kind.area.to_owned(),
            level: report.kind.level,
            who_can_fix: report.kind.who_can_fix,
            state,
            subject: report.subject.clone(),
            cause: cleaned(cause),
            effect: report.effect.clone(),
            remedy: report.remedy.clone(),
            place: report.place.clone(),
            version: VERSION.to_owned(),
            first_at: now,
            last_at: now,
            news_id: next_news_id(0),
            count: 1,
            open_until: None,
            is_told_once: report.kind.lifetime == Lifetime::ToldOnce,
            next_call: report.next_call.clone(),
            caller: report.caller.clone(),
            told: Vec::new(),
            shell: None,
            run: None,
        }
    }

    fn is_news(&mut self) {
        self.news_id = next_news_id(self.news_id);
        self.told.clear();
    }

    fn happen(&mut self, now: u64) {
        self.state = WorkState::Happened;
        self.open_until = (!self.is_told_once).then(|| now.saturating_add(SECONDS_PER_DAY));
        self.run = None;
    }

    fn cut_off(&mut self, why: &str) {
        let subject = std::mem::take(&mut self.subject);
        if !subject.is_empty() {
            self.cause = format!("{subject} was cut off, because {why}, {}", self.cause);
        }
        // Every reader works this out for itself until one saves it, so all must get the same id.
        self.news_id = self.news_id.saturating_add(1);
        self.told.clear();
        self.happen(self.last_at);
    }

    fn recover(&mut self, now: u64) {
        self.state = WorkState::Recovered;
        self.last_at = now;
        self.is_news();
    }

    fn is_open(&self, now: u64) -> bool {
        match self.state {
            WorkState::Failing => true,
            WorkState::Happened => self.open_until.is_some_and(|until| now < until),
            WorkState::Running | WorkState::Recovered => false,
        }
    }

    fn message(&self) -> String {
        let Self { subject, cause, .. } = self;
        match (self.state, subject.as_str()) {
            (WorkState::Recovered, "") => format!("this is over: {cause}"),
            (WorkState::Recovered, subject) => format!(
                "{subject} works again since {}, after {} from {}",
                rfc3339(self.last_at),
                counted(self.count, "failure", "failures"),
                rfc3339(self.first_at)
            ),
            (WorkState::Failing, subject) if !subject.is_empty() => {
                format!("{subject} fails: {cause}")
            }
            _ => cause.clone(),
        }
    }

    fn concerns(&self, caller: &str) -> bool {
        self.caller.as_deref().is_none_or(|owner| owner == caller)
    }

    fn problem(&self, may_call: &dyn Fn(&str) -> bool) -> Problem {
        let is_over = self.state == WorkState::Recovered;
        let unless_over = |text: &String| {
            if is_over { String::new() } else { text.clone() }
        };
        Problem {
            code: self.code.clone(),
            level: if is_over {
                ProblemLevel::Recovered
            } else {
                self.level
            },
            area: self.area.clone(),
            message: self.message(),
            effect: unless_over(&self.effect),
            is_open: self.is_open(unix_now()),
            first_at: rfc3339(self.first_at),
            last_at: rfc3339(self.last_at),
            count: self.count,
            who_can_fix: self.who_can_fix,
            remedy: unless_over(&self.remedy),
            place: self.place.clone(),
            version: self.version.clone(),
            next_call: self
                .next_call
                .clone()
                .filter(|call| !is_over && may_call(&call.tool)),
        }
    }
}

/// Counts a failure of something that should work, until `note_success` ends it.
pub(crate) fn note_failure(ledger_dir: &Path, report: &Report, cause: &str) {
    count_failure(ledger_dir, report, cause, unix_now());
}

/// Counts a failure that another process may have found, once for the time it happened.
pub(crate) fn note_failure_at(ledger_dir: &Path, report: &Report, cause: &str, failed_at: u64) {
    let is_known = store::current(ledger_dir)
        .get(&report.key)
        .is_some_and(|entry| entry.last_at >= failed_at);
    if !is_known && !store::is_too_old(failed_at) {
        count_failure(ledger_dir, report, cause, failed_at);
    }
}

/// Keeps a condition that is looked at again and again, and counts it only when it is new.
pub(crate) fn note_condition(ledger_dir: &Path, report: &Report, cause: &str) {
    let is_known = store::current(ledger_dir)
        .get(&report.key)
        .is_some_and(|entry| entry.state == WorkState::Failing && entry.cause == cleaned(cause));
    if !is_known {
        note_failure(ledger_dir, report, cause);
    }
}

fn count_failure(ledger_dir: &Path, report: &Report, cause: &str, now: u64) {
    let message = store::change(ledger_dir, report.is_of_this_process, |states| {
        let known = states
            .get_mut(&report.key)
            .filter(|entry| entry.state == WorkState::Failing);
        let (entry, is_news) = match known {
            Some(entry) => {
                let fresh = Entry::new(report, WorkState::Failing, cause, now);
                let is_news = entry.cause != fresh.cause;
                *entry = Entry {
                    first_at: entry.first_at,
                    news_id: entry.news_id,
                    count: entry.count.saturating_add(1),
                    told: std::mem::take(&mut entry.told),
                    shell: entry.shell,
                    ..fresh
                };
                if is_news {
                    entry.is_news();
                }
                (entry, is_news)
            }
            None => {
                let before = states.get(&report.key).map_or(0, |entry| entry.news_id);
                let mut fresh = Entry::new(report, WorkState::Failing, cause, now);
                fresh.news_id = next_news_id(before);
                states.insert(report.key.clone(), fresh);
                (states.get_mut(&report.key)?, true)
            }
        };
        Some(is_news.then(|| entry.message()))
    });
    if let Some(Some(message)) = message {
        tracing::warn!(code = report.kind.code, "{message}");
    }
}

/// Keeps something that happened and that nothing solves; `message` says it in a whole sentence.
pub(crate) fn note_event(ledger_dir: &Path, report: &Report, message: &str) {
    let now = unix_now();
    store::change(ledger_dir, report.is_of_this_process, |states| {
        let before = states.remove(&report.key);
        let mut entry = Entry::new(report, WorkState::Happened, message, now);
        if let Some(before) = before {
            entry.first_at = before.first_at;
            entry.count = before.count.saturating_add(1);
            entry.news_id = before.news_id;
        }
        entry.is_news();
        entry.happen(now);
        states.insert(report.key.clone(), entry);
        Some(())
    });
    if report.kind.level == ProblemLevel::Recovered {
        let effect = report.effect.as_str();
        tracing::info!(code = report.kind.code, effect, "{}", cleaned(message));
    } else {
        tracing::warn!(code = report.kind.code, "{}", cleaned(message));
    }
}

/// Ends each failure of these reports; only a listener that heard of one is told.
pub(crate) fn note_success(ledger_dir: &Path, reports: &[Report]) {
    recover_where(ledger_dir, |key| {
        reports.iter().any(|report| report.key == key)
    });
}

/// Ends the failures of one kind whose keys are not in `still_failing`.
pub(crate) fn note_success_except(ledger_dir: &Path, kind: &ProblemKind, still_failing: &[Report]) {
    recover_where(ledger_dir, |key| {
        key.split_once('@')
            .is_some_and(|(code, _)| code == kind.code)
            && !still_failing.iter().any(|report| report.key == key)
    });
}

fn recover_where(ledger_dir: &Path, is_meant: impl Fn(&str) -> bool) {
    let is_failing = |key: &str, entry: &Entry| is_meant(key) && entry.state == WorkState::Failing;
    for is_of_this_process in [false, true] {
        let has_failing = store::part(ledger_dir, is_of_this_process)
            .iter()
            .any(|(key, entry)| is_failing(key, entry));
        if !has_failing {
            continue;
        }
        let now = unix_now();
        let messages = store::change(ledger_dir, is_of_this_process, |states| {
            let messages: Vec<String> = states
                .iter_mut()
                .filter(|(key, entry)| is_failing(key, entry))
                .map(|(_, entry)| {
                    entry.recover(now);
                    entry.message()
                })
                .collect();
            (!messages.is_empty()).then_some(messages)
        });
        for message in messages.unwrap_or_default() {
            tracing::info!("{message}");
        }
    }
}

/// Keeps that a file was moved aside; `effect` says what goes on without it.
pub(crate) fn note_moved_file(ledger_dir: &Path, name: &str, kept: &str, effect: &str) {
    let report = Report::new(&kinds::FILE_MOVED_ASIDE, "")
        .at_place(kept)
        .with_effect(effect);
    let message = format!("{name} was damaged, so it was moved aside as {kept}");
    note_event(ledger_dir, &report, &message);
}

/// Keeps that a file of an earlier release was converted.
pub(crate) fn note_converted_file(ledger_dir: &Path, name: &str, kept: &str) {
    let report = Report::new(&kinds::FILE_CONVERTED, "").at_place(kept);
    let message = format!(
        "{name} had the form of an earlier release, so it was converted, and the old file is kept as {kept}"
    );
    note_event(ledger_dir, &report, &message);
}

/// Keeps that a settings file was brought into the form of this version; `effect` says why.
pub(crate) fn note_updated_settings(ledger_dir: &Path, message: &str, effect: &str) {
    let report = Report::new(&kinds::SETTINGS_UPDATED, "").with_effect(effect);
    note_event(ledger_dir, &report, message);
}

/// Keeps an error of ownserp itself with its place in the code, and nothing of what the user sent.
pub(crate) fn note_internal_error(ledger_dir: &Path, place: &str) {
    let report = Report::new(&INTERNAL_ERROR, "").at_place(place);
    note_event(
        ledger_dir,
        &report,
        "ownserp hit an error of its own, which is a bug",
    );
}

/// Keeps how many rows wait in the memory of this process, so a process that dies with them leaves a trace.
/// `waiting` gives the rows and their credits, and is asked under the lock of the list, so the last writer is right.
pub(crate) fn note_waiting_rows(ledger_dir: &Path, waiting: impl Fn() -> (u64, u64)) {
    let Some(run) = store::own_run(ledger_dir) else {
        return;
    };
    let key = format!("{WAITING_ROWS_KEY}{run}");
    store::change(ledger_dir, false, |states| {
        let (rows, credits) = waiting();
        if rows == 0 {
            return states.remove(&key).map(|_| ());
        }
        let cause = lost_rows_message(rows, credits, "because its process ended while they waited");
        if states.get(&key).is_some_and(|entry| entry.cause == cause) {
            return None;
        }
        let report = Report::new(&LEDGER_ROWS_LOST, "");
        let mut entry = Entry::new(&report, WorkState::Running, &cause, unix_now());
        entry.run = Some(run.clone());
        states.insert(key.clone(), entry);
        Some(())
    });
}

/// Keeps that finished calls will never reach the ledger.
pub(crate) fn note_lost_rows(ledger_dir: &Path, rows: u64, credits: u64, why: &str) {
    let report = Report::new(&LEDGER_ROWS_LOST, "");
    note_event(ledger_dir, &report, &lost_rows_message(rows, credits, why));
}

fn lost_rows_message(rows: u64, credits: u64, why: &str) -> String {
    format!(
        "missing from the ledger: {} with {}, {why}",
        counted(rows, "call", "calls"),
        counted(credits, "credit", "credits")
    )
}

/// Turns the running work of processes that are gone into problems, and names them in the log.
pub(crate) fn mark_cut_off_work(ledger_dir: &Path) {
    if store::has_cut_off_work(ledger_dir) {
        store::change::<()>(ledger_dir, false, |_| None);
    }
}

/// Keeps why the agent skill could not be written into a client folder; None ends that.
pub fn note_skill_copy(ledger_dir: &Path, problem: Option<&str>) {
    let report = Report::new(&SKILL_COPY, "writing the agent skill");
    match problem {
        Some(problem) => note_condition(ledger_dir, &report, problem),
        None => note_success(ledger_dir, &[report]),
    }
}

fn sorted(mut problems: Vec<Problem>) -> Vec<Problem> {
    problems.sort_by(|left, right| {
        (!left.is_open, left.level, &right.last_at).cmp(&(
            !right.is_open,
            right.level,
            &left.last_at,
        ))
    });
    problems
}

/// Every recorded problem that concerns this caller, open ones first; None is the operator, who sees all.
pub(crate) fn problems_for(
    ledger_dir: &Path,
    caller: Option<&str>,
    may_call: &dyn Fn(&str) -> bool,
) -> Vec<Problem> {
    sorted(
        store::current(ledger_dir)
            .values()
            .filter(|entry| entry.state != WorkState::Running)
            .filter(|entry| caller.is_none_or(|caller| entry.concerns(caller)))
            .map(|entry| entry.problem(may_call))
            .collect(),
    )
}

pub(crate) fn running_calls(ledger_dir: &Path, caller: Option<&str>) -> Vec<RunningCall> {
    store::current(ledger_dir)
        .iter()
        .filter(|(key, entry)| {
            entry.state == WorkState::Running
                && !key.starts_with(WAITING_ROWS_KEY)
                && caller.is_none_or(|caller| entry.concerns(caller))
        })
        .map(|(_, entry)| RunningCall {
            what: entry.subject.clone(),
            since: rfc3339(entry.first_at),
        })
        .collect()
}

/// The open problem with this code, for a caller that hears of it in every answer.
pub(crate) fn open_problem(
    ledger_dir: &Path,
    code: &str,
    may_call: &dyn Fn(&str) -> bool,
) -> Option<Problem> {
    let now = unix_now();
    store::current(ledger_dir)
        .values()
        .find(|entry| entry.code == code && entry.is_open(now))
        .map(|entry| entry.problem(may_call))
}

/// Every problem that the ledger folder records, open ones first.
pub fn recorded_problems(ledger_dir: &Path) -> Vec<Problem> {
    problems_for(ledger_dir, None, &|_| true)
}

#[cfg(test)]
mod tests;
