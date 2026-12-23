use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rmcp::model::CallToolResult;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::run_once_files::{
    FAILED_REMEDY, Fault, Files, NEWER_REMEDY, STORE_FILE, answer_label, is_claim_id,
};
use crate::error::{Error, MAY_BE_BILLED, code};
use crate::response::{Note, note, rewrite_body, with_added_note};
use crate::sync::{lock, off_the_workers};
use crate::text;
use crate::utc::millis;
use crate::work_states::{self, RUN_ONCE_DROPPED, RUN_ONCE_UNWRITTEN, Report};

const KEY_ARGUMENT: &str = crate::tools::RUN_ONCE_KEY;
const MIN_KEY_CHARS: usize = 8;
const MAX_KEY_CHARS: usize = 128;
const KEY_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ENTRIES: usize = 1024;
const MAX_STORED_BYTES: usize = 64 * 1024 * 1024;
const MAX_CALLER_ENTRIES: usize = MAX_ENTRIES / 4;
const MAX_CALLER_BYTES: usize = MAX_STORED_BYTES / 4;
const STORE_FORMAT: u64 = 2;
const FIRST_STORE_FORMAT: u64 = 1;
const CLAIM_ID_BYTES: usize = 16;
const FULL_RETRY_SECS: u64 = 2;
const CALLER_FULL_MESSAGE: &str = "this caller holds the most run-once keys kept for one caller, and each one still runs or has an unknown outcome";
const STORE_FULL_MESSAGE: &str =
    "the run-once store is full of calls that still run or whose outcome is unknown";
const FULL_REMEDY: &str = "Every run-once slot is held by a call that still runs or whose outcome is unknown, so nothing was sent or billed. Wait the seconds in retryAfterSecs and send the same call with the same runOnceKey.";
pub(super) const UNKNOWN_REMEDY: &str = "Send the call with a new runOnceKey only when its answer is worth paying for twice. The first call with this key may have been billed, so nothing was sent again: usage already counts it at its price, and Serper does not say whether it billed it. This key is held for 24 hours after its first call.";
const IN_FLIGHT_REMEDY: &str = "Wait the seconds in retryAfterSecs and send the same call with the same key: it returns the first call's answer without paying again. When the process of the first call has ended, no answer comes, and the code turns to ownserp.run_once_unknown once the time of that call is over.";
const REUSED_REMEDY: &str = "This runOnceKey already belongs to a call with other arguments. Send a new key for new work, or the original arguments to get the stored answer.";

const ANSWER_DROPPED: &str = "a stored answer was dropped before its 24 hours were over, because the run-once store was full";
const UNKNOWN_MESSAGE: &str =
    "the first call with this runOnceKey ended with no stored answer and may have been billed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limits {
    entries: usize,
    stored_bytes: usize,
    caller_entries: usize,
    caller_bytes: usize,
}

const STANDARD_LIMITS: Limits = Limits {
    entries: MAX_ENTRIES,
    stored_bytes: MAX_STORED_BYTES,
    caller_entries: MAX_CALLER_ENTRIES,
    caller_bytes: MAX_CALLER_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    caller: String,
    tool: String,
    key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Settled {
    Running {
        pid: u32,
        deadline_unix_ms: u64,
    },
    Unknown,
    Answered {
        answered_unix_ms: u64,
        bytes: usize,
        sha256: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    v: u64,
    caller: String,
    tool: String,
    key: String,
    fingerprint: String,
    claim_id: String,
    claimed_unix_ms: u64,
    settled: Settled,
}

impl Entry {
    fn is_for(&self, scope: &Scope) -> bool {
        self.caller == scope.caller && self.tool == scope.tool && self.key == scope.key
    }

    const fn is_running(&self) -> bool {
        matches!(self.settled, Settled::Running { .. })
    }

    const fn is_answered(&self) -> bool {
        matches!(self.settled, Settled::Answered { .. })
    }

    fn is_live(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.claimed_unix_ms) < millis(KEY_TTL)
    }

    const fn passed_its_deadline(&self, now_ms: u64) -> bool {
        match self.settled {
            Settled::Running {
                deadline_unix_ms, ..
            } => now_ms >= deadline_unix_ms,
            Settled::Unknown | Settled::Answered { .. } => false,
        }
    }
}

#[derive(Debug)]
struct Shared {
    files: Files,
    limits: Limits,
    turn: Mutex<()>,
}

/// The answers of keyed paid calls, kept in the ledger folder so every process on it and a restarted server replay a repeat instead of paying again.
#[derive(Debug)]
pub(crate) struct RunOnceStore {
    shared: Arc<Shared>,
}

#[derive(Debug)]
pub(crate) enum Claim {
    Run(Ticket),
    Replay(CallToolResult),
}

pub(crate) struct Ticket {
    shared: Arc<Shared>,
    scope: Scope,
    claim_id: String,
    has_started: bool,
    is_settled: bool,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Ticket")
            .field("scope", &self.scope)
            .field("has_started", &self.has_started)
            .field("is_settled", &self.is_settled)
            .finish_non_exhaustive()
    }
}

impl Ticket {
    /// From here on the call may be billed, so a ticket dropped without an answer holds its key.
    pub(crate) const fn start(&mut self) {
        self.has_started = true;
    }

    fn owns(&self, entry: &Entry) -> bool {
        entry.claim_id == self.claim_id && entry.is_for(&self.scope) && !entry.is_answered()
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.is_settled {
            return;
        }
        let outcome = off_the_workers(|| {
            if self.has_started {
                self.shared.hold(self)
            } else {
                self.shared.release(self)
            }
        });
        if let Err(fault) = outcome {
            tracing::warn!(
                error = %fault.into_error(),
                "a run-once key could not be settled; it is held for 24 hours after its first call"
            );
        }
    }
}

pub(crate) fn key_of(arguments: Option<&Map<String, Value>>) -> Result<Option<&str>, Error> {
    let Some(value) = arguments.and_then(|arguments| arguments.get(KEY_ARGUMENT)) else {
        return Ok(None);
    };
    let key = value.as_str().unwrap_or_default();
    let is_valid = (MIN_KEY_CHARS..=MAX_KEY_CHARS).contains(&key.chars().count())
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ".-_:".contains(character));
    if is_valid {
        Ok(Some(key))
    } else {
        Err(Error::InvalidField {
            message: format!(
                "runOnceKey must be {MIN_KEY_CHARS} to {MAX_KEY_CHARS} letters, digits, or . _ : -"
            ),
            pointer: format!("/{KEY_ARGUMENT}"),
        })
    }
}

fn fingerprint_of(arguments: Option<&Map<String, Value>>) -> String {
    let mut sorted: Vec<(&String, &Value)> = arguments
        .map(|arguments| {
            arguments
                .iter()
                .filter(|(name, _)| name.as_str() != KEY_ARGUMENT)
                .collect()
        })
        .unwrap_or_default();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    let canonical: Vec<Value> = sorted
        .into_iter()
        .map(|(name, value)| json!([name, canonical_form(value)]))
        .collect();
    hex::encode(Sha256::digest(
        Value::Array(canonical).to_string().as_bytes(),
    ))
}

fn canonical_form(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut sorted: Map<String, Value> = fields
                .iter()
                .map(|(name, field)| (name.clone(), canonical_form(field)))
                .collect();
            sorted.sort_keys();
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_form).collect()),
        other => other.clone(),
    }
}

fn replayed(result: CallToolResult, age_secs: u64) -> CallToolResult {
    let replay_note = Note::new(
        note::REPLAYED,
        format!(
            "this is the stored answer of the first call with this runOnceKey, {} old; nothing was sent again, and this answer cost 0 credits",
            text::age_text(age_secs)
        ),
        "send a new runOnceKey to run the call again",
    );
    with_added_note(result, &replay_note, |body| {
        if let Some(Value::Object(cost)) = body.get_mut("cost") {
            cost.insert("credits".to_owned(), Value::from(0));
            cost.insert("usd".to_owned(), Value::from(0.0));
        }
    })
}

pub(crate) fn with_session_cost(
    result: CallToolResult,
    session_credits: u64,
    session_usd: Option<f64>,
) -> CallToolResult {
    rewrite_body(
        result,
        |body| {
            if let Some(Value::Object(cost)) = body.get_mut("cost") {
                cost.insert("sessionCredits".to_owned(), Value::from(session_credits));
                match session_usd {
                    Some(usd) => cost.insert("sessionUsd".to_owned(), Value::from(usd)),
                    None => cost.remove("sessionUsd"),
                };
            }
        },
        None,
    )
}

fn unix_millis(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, millis)
}

fn new_claim_id() -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    let mut bytes = [0u8; CLAIM_ID_BYTES];
    if getrandom::fill(&mut bytes).is_ok() {
        return hex::encode(bytes);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let low_nanos = u64::try_from(nanos & u128::from(u64::MAX)).unwrap_or_default();
    let serial = FALLBACK.fetch_add(1, Ordering::Relaxed) & u64::from(u32::MAX);
    format!("{:08x}{low_nanos:016x}{serial:08x}", std::process::id())
}

impl RunOnceStore {
    pub(crate) fn in_ledger_dir(ledger_dir: &Path) -> Self {
        Self::with_limits(ledger_dir, STANDARD_LIMITS)
    }

    fn with_limits(ledger_dir: &Path, limits: Limits) -> Self {
        Self {
            shared: Arc::new(Shared {
                files: Files::new(ledger_dir),
                limits,
                turn: Mutex::new(()),
            }),
        }
    }

    /// Converts the store of an earlier release and moves a damaged one aside, before the first call needs it.
    pub(crate) fn prepare(&self) {
        let shared = &self.shared;
        if !shared.files.has_folder() || !shared.files.has_store() {
            return;
        }
        let _turn = lock(&shared.turn);
        let prepared = shared.files.lock().and_then(|_held| {
            shared
                .load(unix_millis(SystemTime::now()))
                .map(|_entries| ())
        });
        if let Err(fault) = prepared {
            tracing::warn!(error = %fault.into_error(), "the run-once store could not be checked at the start");
        }
    }

    pub(crate) fn claim(
        &self,
        caller: Option<&str>,
        tool: &str,
        key: &str,
        arguments: Option<&Map<String, Value>>,
        now: SystemTime,
        running_for: Duration,
    ) -> Result<Claim, Error> {
        let scope = Scope {
            caller: caller.unwrap_or_default().to_owned(),
            tool: tool.to_owned(),
            key: key.to_owned(),
        };
        let fingerprint = fingerprint_of(arguments);
        let now_ms = unix_millis(now);
        let shared = &self.shared;
        let _turn = lock(&shared.turn);
        let _held = shared.files.lock().map_err(Fault::into_error)?;
        let mut entries = shared.load(now_ms).map_err(Fault::into_error)?;
        if let Some(entry) = entries.iter().find(|entry| entry.is_for(&scope)) {
            return shared.answer_held(entry, &fingerprint, now_ms);
        }
        let dropped = shared.make_slot(&mut entries, &scope.caller, now_ms)?;
        let claim_id = new_claim_id();
        entries.push(Entry {
            v: STORE_FORMAT,
            caller: scope.caller.clone(),
            tool: scope.tool.clone(),
            key: scope.key.clone(),
            fingerprint,
            claim_id: claim_id.clone(),
            claimed_unix_ms: now_ms,
            settled: Settled::Running {
                pid: std::process::id(),
                deadline_unix_ms: now_ms.saturating_add(millis(running_for)),
            },
        });
        shared.commit(&entries).map_err(Fault::into_error)?;
        shared.tell_dropped(&dropped);
        Ok(Claim::Run(Ticket {
            shared: Arc::clone(shared),
            scope,
            claim_id,
            has_started: false,
            is_settled: false,
        }))
    }

    pub(crate) fn forget_caller(&self, caller: &str) -> Result<usize, Error> {
        let now_ms = unix_millis(SystemTime::now());
        let shared = &self.shared;
        off_the_workers(|| {
            let _turn = lock(&shared.turn);
            let _held = shared.files.lock().map_err(Fault::into_error)?;
            let mut entries = shared.load(now_ms).map_err(Fault::into_error)?;
            let before = entries.len();
            entries.retain(|entry| entry.caller != caller);
            let removed = before.saturating_sub(entries.len());
            if removed > 0 {
                shared.commit(&entries).map_err(Fault::into_error)?;
            }
            Ok(removed)
        })
    }

    /// Keeps the answer for a repeat; false says that this answer cannot be replayed.
    pub(crate) fn settle(&self, mut ticket: Ticket, result: &CallToolResult) -> bool {
        ticket.is_settled = true;
        let ledger_dir = self.shared.files.folder();
        let report = Report::new(&RUN_ONCE_UNWRITTEN, "storing the answer of a runOnceKey");
        match self.shared.store(&ticket, result) {
            Ok(is_stored) => {
                work_states::note_success(ledger_dir, &[report]);
                is_stored
            }
            Err(fault) => {
                work_states::note_failure(ledger_dir, &report, &fault.into_error().to_string());
                false
            }
        }
    }
}

/// What an answer says when it could not be stored for its runOnceKey.
pub(super) fn not_stored_note() -> Note {
    Note::new(
        note::ANSWER_NOT_STORED,
        "this answer was not stored, so its runOnceKey cannot replay it",
        "keep this answer; a repeat with the same key is refused, and one with a new key pays again",
    )
}

fn is_known_unbilled(result: &CallToolResult) -> bool {
    result.is_error == Some(true)
        && result
            .structured_content
            .as_ref()
            .and_then(|body| body.get(MAY_BE_BILLED))
            .and_then(Value::as_bool)
            == Some(false)
}

impl Shared {
    fn load(&self, now_ms: u64) -> Result<Vec<Entry>, Fault> {
        let ParsedStore {
            mut entries,
            damage,
        } = match self.files.read_store()? {
            Ok(text) => match in_the_current_format(&text) {
                Some(converted) => {
                    self.files.write_store(&converted)?;
                    tracing::info!("the run-once store of an earlier release was converted");
                    parse(&converted)?
                }
                None => parse(&text)?,
            },
            Err(damage) => ParsedStore {
                entries: Vec::new(),
                damage: Some(damage),
            },
        };
        if let Some(damage) = damage {
            self.files.move_store_aside(&damage)?;
            self.commit(&entries)?;
        }
        entries.retain(|entry| entry.is_live(now_ms));
        for entry in &mut entries {
            if entry.passed_its_deadline(now_ms) {
                entry.settled = Settled::Unknown;
            }
        }
        Ok(entries)
    }

    fn commit(&self, entries: &[Entry]) -> Result<(), Fault> {
        let mut text = String::new();
        for entry in entries {
            let line = serde_json::to_string(entry).map_err(|_| Fault::Failed {
                file: STORE_FILE.to_owned(),
                context: "encoding an entry",
                detail: "the entry is not JSON".to_owned(),
            })?;
            text.push_str(&line);
            text.push('\n');
        }
        self.files.write_store(&text)?;
        let kept: HashSet<&str> = entries
            .iter()
            .filter(|entry| entry.is_answered())
            .map(|entry| entry.claim_id.as_str())
            .collect();
        self.files.sweep_answers(&kept);
        Ok(())
    }

    fn answer_held(&self, entry: &Entry, fingerprint: &str, now_ms: u64) -> Result<Claim, Error> {
        if entry.fingerprint != fingerprint {
            return Err(Error::Refused {
                code: code::RUN_ONCE_KEY_REUSED,
                message: "this runOnceKey was first sent with other arguments".to_owned(),
                remedy: REUSED_REMEDY,
            });
        }
        match &entry.settled {
            Settled::Running { .. } => Err(Error::Refused {
                code: code::RUN_ONCE_IN_FLIGHT,
                message: "the first call with this runOnceKey has not answered yet".to_owned(),
                remedy: IN_FLIGHT_REMEDY,
            }),
            Settled::Unknown => Err(Error::Refused {
                code: code::RUN_ONCE_UNKNOWN,
                message: UNKNOWN_MESSAGE.to_owned(),
                remedy: UNKNOWN_REMEDY,
            }),
            Settled::Answered {
                answered_unix_ms,
                bytes,
                sha256,
            } => self
                .read_answer(&entry.claim_id, *bytes, sha256)
                .map(|result| {
                    let age_secs = now_ms.saturating_sub(*answered_unix_ms) / 1_000;
                    Claim::Replay(replayed(result, age_secs))
                })
                .map_err(Fault::into_error),
        }
    }

    fn read_answer(
        &self,
        claim_id: &str,
        bytes: usize,
        sha256: &str,
    ) -> Result<CallToolResult, Fault> {
        let cap = u64::try_from(bytes).unwrap_or(u64::MAX);
        let stored = self.files.read_answer(claim_id, cap)?;
        if stored.len() != bytes || hex::encode(Sha256::digest(&stored)) != sha256 {
            return Err(Fault::answer_lost(
                answer_label(claim_id),
                "it does not match the digest the store recorded",
            ));
        }
        serde_json::from_slice(&stored)
            .map_err(|_| Fault::answer_lost(answer_label(claim_id), "it is not a stored answer"))
    }

    /// Frees a slot, and returns the callers whose oldest stored answer had to go for it.
    fn make_slot(
        &self,
        entries: &mut Vec<Entry>,
        caller: &str,
        now_ms: u64,
    ) -> Result<Vec<String>, Error> {
        let mut dropped = Vec::new();
        let held_by_caller = entries
            .iter()
            .filter(|entry| entry.caller == caller)
            .count();
        if held_by_caller >= self.limits.caller_entries
            && !evict(entries, Some(caller), count_one, &mut dropped)
        {
            let wait = slot_wait(entries, Some(caller), now_ms);
            return Err(store_full(CALLER_FULL_MESSAGE, wait));
        }
        if entries.len() >= self.limits.entries && !evict(entries, None, count_one, &mut dropped) {
            let wait = slot_wait(entries, None, now_ms);
            return Err(store_full(STORE_FULL_MESSAGE, wait));
        }
        Ok(dropped)
    }

    /// Tells each caller that a stored answer went before its 24 hours were over.
    fn tell_dropped(&self, callers: &[String]) {
        for caller in callers {
            let owner = Some(caller.as_str()).filter(|name| !name.is_empty());
            work_states::note_event(
                self.files.folder(),
                &Report::new(&RUN_ONCE_DROPPED, "").of_caller(owner),
                ANSWER_DROPPED,
            );
        }
    }

    fn store(&self, ticket: &Ticket, result: &CallToolResult) -> Result<bool, Fault> {
        let now_ms = unix_millis(SystemTime::now());
        let _turn = lock(&self.turn);
        let _held = self.files.lock()?;
        let mut entries = self.load(now_ms)?;
        if !entries.iter().any(|entry| ticket.owns(entry)) {
            return Ok(false);
        }
        if is_known_unbilled(result) {
            entries.retain(|entry| !ticket.owns(entry));
            return self.commit(&entries).map(|()| false);
        }
        let encoded = if result.is_error == Some(true) {
            None
        } else {
            serde_json::to_vec(result).ok()
        };
        let Some(answer) = encoded.filter(|answer| answer.len() <= self.limits.caller_bytes) else {
            return self.commit_unknown(&mut entries, ticket).map(|()| false);
        };
        let mut dropped = Vec::new();
        let bytes = answer.len();
        let caller = ticket.scope.caller.as_str();
        let fits = make_room(
            &mut entries,
            Some(caller),
            bytes,
            self.limits.caller_bytes,
            &mut dropped,
        ) && make_room(
            &mut entries,
            None,
            bytes,
            self.limits.stored_bytes,
            &mut dropped,
        );
        if !fits {
            self.commit_unknown(&mut entries, ticket)?;
            self.tell_dropped(&dropped);
            return Ok(false);
        }
        let sha256 = hex::encode(Sha256::digest(&answer));
        if let Err(fault) = self.files.write_answer(&ticket.claim_id, &answer) {
            self.commit_unknown(&mut entries, ticket)?;
            self.tell_dropped(&dropped);
            return Err(fault);
        }
        if let Some(entry) = entries.iter_mut().find(|entry| ticket.owns(entry)) {
            entry.settled = Settled::Answered {
                answered_unix_ms: now_ms,
                bytes,
                sha256,
            };
        }
        self.commit(&entries)?;
        self.tell_dropped(&dropped);
        Ok(true)
    }

    fn commit_unknown(&self, entries: &mut [Entry], ticket: &Ticket) -> Result<(), Fault> {
        for entry in entries.iter_mut().filter(|entry| ticket.owns(entry)) {
            entry.settled = Settled::Unknown;
        }
        self.commit(entries)
    }

    fn hold(&self, ticket: &Ticket) -> Result<(), Fault> {
        let now_ms = unix_millis(SystemTime::now());
        let _turn = lock(&self.turn);
        let _held = self.files.lock()?;
        let mut entries = self.load(now_ms)?;
        self.commit_unknown(&mut entries, ticket)
    }

    fn release(&self, ticket: &Ticket) -> Result<(), Fault> {
        let now_ms = unix_millis(SystemTime::now());
        let _turn = lock(&self.turn);
        let _held = self.files.lock()?;
        let mut entries = self.load(now_ms)?;
        let before = entries.len();
        entries.retain(|entry| !ticket.owns(entry));
        if entries.len() == before {
            return Ok(());
        }
        self.commit(&entries)
    }
}

fn newer_version(line: &str) -> Option<u64> {
    serde_json::from_str::<Value>(line)
        .ok()?
        .get("v")
        .and_then(Value::as_u64)
        .filter(|version| *version > STORE_FORMAT)
}

/// The text with every entry of the first store format in the one of today, when it holds any.
fn in_the_current_format(text: &str) -> Option<String> {
    let mut has_changed = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let mut entry: Value = match serde_json::from_str(line) {
                Ok(entry) => entry,
                Err(_) => return line.to_owned(),
            };
            match entry.get_mut("v") {
                Some(version) if version.as_u64() == Some(FIRST_STORE_FORMAT) => {
                    *version = Value::from(STORE_FORMAT);
                    has_changed = true;
                    entry.to_string()
                }
                _ => line.to_owned(),
            }
        })
        .collect();
    has_changed.then(|| lines.join("\n") + "\n")
}

#[derive(Debug, Default)]
struct ParsedStore {
    entries: Vec<Entry>,
    damage: Option<String>,
}

fn parse(text: &str) -> Result<ParsedStore, Fault> {
    let mut found = ParsedStore::default();
    let mut claim_ids: HashSet<String> = HashSet::new();
    let mut scopes: HashSet<(String, String, String)> = HashSet::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index.saturating_add(1);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(version) = newer_version(line) {
            return Err(Fault::Newer {
                line: line_number,
                version,
            });
        }
        let entry = serde_json::from_str::<Entry>(line).ok();
        let Some(entry) = entry.filter(|entry| entry.v == STORE_FORMAT) else {
            found
                .damage
                .get_or_insert_with(|| format!("line {line_number} is not a run-once entry"));
            continue;
        };
        let is_new = is_claim_id(&entry.claim_id)
            && claim_ids.insert(entry.claim_id.clone())
            && scopes.insert((entry.caller.clone(), entry.tool.clone(), entry.key.clone()));
        if is_new {
            found.entries.push(entry);
        } else {
            found.damage.get_or_insert_with(|| {
                format!("line {line_number} has a malformed claim id or repeats a key")
            });
        }
    }
    Ok(found)
}

pub(crate) fn is_store_fault(error: &Error) -> bool {
    matches!(
        error,
        Error::Refused {
            remedy: NEWER_REMEDY | FAILED_REMEDY,
            ..
        }
    )
}

fn store_full(message: &str, retry_after_secs: u64) -> Error {
    Error::Busy {
        message: message.to_owned(),
        remedy: FULL_REMEDY,
        retry_after_secs,
    }
}

fn slot_wait(entries: &[Entry], caller: Option<&str>, now_ms: u64) -> u64 {
    let held = || {
        entries
            .iter()
            .filter(move |entry| caller.is_none_or(|only| entry.caller == only))
    };
    if held().any(Entry::is_running) {
        return FULL_RETRY_SECS;
    }
    held()
        .map(|entry| entry.claimed_unix_ms.saturating_add(millis(KEY_TTL)))
        .min()
        .map_or(FULL_RETRY_SECS, |expiry| {
            (expiry.saturating_sub(now_ms) / 1_000).saturating_add(1)
        })
}

const fn count_one(_: &Entry) -> usize {
    1
}

const fn answered_bytes(entry: &Entry) -> usize {
    match &entry.settled {
        Settled::Answered { bytes, .. } => *bytes,
        Settled::Running { .. } | Settled::Unknown => 0,
    }
}

fn held_bytes(entries: &[Entry], caller: Option<&str>) -> usize {
    let mut total: usize = 0;
    for entry in entries {
        if caller.is_none_or(|only| entry.caller == only) {
            total = total.saturating_add(answered_bytes(entry));
        }
    }
    total
}

fn make_room(
    entries: &mut Vec<Entry>,
    caller: Option<&str>,
    bytes: usize,
    cap: usize,
    dropped: &mut Vec<String>,
) -> bool {
    while held_bytes(entries, caller).saturating_add(bytes) > cap {
        if !evict(entries, caller, answered_bytes, dropped) {
            return false;
        }
    }
    true
}

fn evict(
    entries: &mut Vec<Entry>,
    caller: Option<&str>,
    weight: fn(&Entry) -> usize,
    dropped: &mut Vec<String>,
) -> bool {
    let chosen = victim(entries, caller, weight)
        .and_then(|chosen| entries.iter().position(|entry| entry.claim_id == chosen));
    let Some(index) = chosen else {
        return false;
    };
    dropped.push(entries.remove(index).caller);
    true
}

// Only an answered entry is a victim: dropping a running or unknown one would let a repeat pay again.
fn victim(entries: &[Entry], caller: Option<&str>, weight: fn(&Entry) -> usize) -> Option<String> {
    let mut held: HashMap<&str, usize> = HashMap::new();
    for entry in entries {
        let total = held.entry(entry.caller.as_str()).or_insert(0);
        *total = total.saturating_add(weight(entry));
    }
    entries
        .iter()
        .filter(|entry| entry.is_answered() && caller.is_none_or(|only| entry.caller == only))
        .max_by_key(|entry| {
            let owner_holds = held.get(entry.caller.as_str()).copied().unwrap_or(0);
            (owner_holds, Reverse(entry.claimed_unix_ms))
        })
        .map(|entry| entry.claim_id.clone())
}

#[cfg(test)]
mod tests {
    use super::super::run_once_files::{ANSWERS_DIR, LOCK_FILE, NEWER_REMEDY};
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use rmcp::model::ContentBlock;

    const RUNNING_FOR: Duration = Duration::from_secs(120);
    const SMALL: Limits = Limits {
        entries: 16,
        stored_bytes: 64 * 1024,
        caller_entries: 4,
        caller_bytes: 16 * 1024,
    };

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn answer(text: &str) -> CallToolResult {
        CallToolResult::structured(json!({"answer": text, "notes": []}))
    }

    fn store_in(scratch: &ScratchDir) -> RunOnceStore {
        RunOnceStore::in_ledger_dir(scratch.path())
    }

    fn small_store_in(scratch: &ScratchDir) -> RunOnceStore {
        RunOnceStore::with_limits(scratch.path(), SMALL)
    }

    fn stored_entries(scratch: &ScratchDir) -> Vec<Entry> {
        let text = std::fs::read_to_string(scratch.join(STORE_FILE)).unwrap_or_default();
        let parsed = parse(&text).expect("the store parses");
        assert_eq!(parsed.damage, None);
        parsed.entries
    }

    fn answer_files(scratch: &ScratchDir) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(scratch.join(ANSWERS_DIR))
            .map(|listing| listing.flatten().map(|found| found.path()).collect())
            .unwrap_or_default()
    }

    fn run(claimed: Result<Claim, Error>) -> Ticket {
        match claimed {
            Ok(Claim::Run(ticket)) => ticket,
            other => panic!("the call must run: {other:?}"),
        }
    }

    fn started(claimed: Result<Claim, Error>) -> Ticket {
        let mut ticket = run(claimed);
        ticket.start();
        ticket
    }

    fn failure(error: &Error) -> CallToolResult {
        CallToolResult::structured_error(error.to_json())
    }

    fn replay(claimed: Result<Claim, Error>) -> Value {
        replay_result(claimed).structured_content.expect("body")
    }

    fn replay_result(claimed: Result<Claim, Error>) -> CallToolResult {
        match claimed {
            Ok(Claim::Replay(result)) => result,
            other => panic!("the call must replay: {other:?}"),
        }
    }

    fn shown_text(result: &CallToolResult) -> String {
        result
            .content
            .first()
            .and_then(ContentBlock::as_text)
            .map(|shown| shown.text.clone())
            .expect("a text block")
    }

    fn paid_answer() -> CallToolResult {
        CallToolResult::structured(json!({
            "answer": "first",
            "cost": {"credits": 2, "usd": 0.002, "sessionCredits": 7},
            "notes": [],
        }))
    }

    #[test]
    fn a_stored_answer_that_goes_before_its_day_is_over_is_told_to_its_caller() {
        let scratch = ScratchDir::new("run-once-dropped");
        let store = small_store_in(&scratch);
        for index in 0..=SMALL.caller_entries {
            let key = format!("dropped-{index:04}");
            let ticket = started(store.claim(
                Some("reader"),
                "search",
                &key,
                None,
                SystemTime::now(),
                RUNNING_FOR,
            ));
            assert!(store.settle(ticket, &answer("kept")));
            let dropped = work_states::recorded_problems(scratch.path());
            assert_eq!(dropped.len(), usize::from(index == SMALL.caller_entries));
        }
        let told = |caller| {
            work_states::Sessions::default().take_news(scratch.path(), Some(caller), &|_| true)
        };
        assert!(told("writer").is_empty());
        let problems = told("reader");
        assert_eq!(problems[0].code, "run_once.answer_dropped");
        assert_eq!(problems[0].level, work_states::ProblemLevel::DataLost);
    }

    #[test]
    fn the_standard_limits_keep_their_values() {
        assert_eq!(KEY_TTL, Duration::from_secs(86_400));
        assert_eq!(
            STANDARD_LIMITS,
            Limits {
                entries: 1024,
                stored_bytes: 64 * 1024 * 1024,
                caller_entries: 256,
                caller_bytes: 16 * 1024 * 1024,
            }
        );
    }

    #[test]
    fn a_key_is_checked_before_anything_runs() {
        assert_eq!(key_of(None).expect("none"), None);
        let good = arguments(json!({"runOnceKey": "job-2026.12:a"}));
        assert_eq!(key_of(Some(&good)).expect("valid"), Some("job-2026.12:a"));
        for bad in [
            json!("short"),
            json!("has space here"),
            json!(7),
            json!("x".repeat(129)),
        ] {
            let refused = arguments(json!({ "runOnceKey": bad }));
            let error = key_of(Some(&refused)).expect_err("refused");
            assert_eq!(error.to_json()["pointer"], "/runOnceKey");
        }
    }

    #[test]
    fn a_repeat_replays_the_stored_answer_and_other_arguments_are_refused() {
        let scratch = ScratchDir::new("run-once-repeat");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let asked = arguments(json!({"q": "rust", "runOnceKey": "key-0001"}));
        let ticket = run(store.claim(
            Some("reader"),
            "search",
            "key-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        let in_flight = store
            .claim(
                Some("reader"),
                "search",
                "key-0001",
                Some(&asked),
                now,
                RUNNING_FOR,
            )
            .expect_err("still running");
        assert_eq!(in_flight.code(), "ownserp.run_once_in_flight");
        assert_eq!(in_flight.retry_after_secs(), Some(2));
        store.settle(ticket, &answer("first"));
        let body = replay(store.claim(
            Some("reader"),
            "search",
            "key-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        assert_eq!(body["answer"], "first");
        assert_eq!(body["notes"][0]["code"], "replayed");
        let other = arguments(json!({"q": "go", "runOnceKey": "key-0001"}));
        let reused = store
            .claim(
                Some("reader"),
                "search",
                "key-0001",
                Some(&other),
                now,
                RUNNING_FOR,
            )
            .expect_err("other arguments");
        assert_eq!(reused.code(), "ownserp.run_once_key_reused");
        assert!(!reused.is_retryable());
        drop(run(store.claim(
            Some("writer"),
            "search",
            "key-0001",
            Some(&other),
            now,
            RUNNING_FOR,
        )));
    }

    #[test]
    fn an_unbilled_failure_frees_its_key_and_an_old_key_expires() {
        let scratch = ScratchDir::new("run-once-expiry");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        for unbilled in [
            Error::connect_failed(std::io::Error::other("refused")),
            Error::RateLimited {
                message: String::new(),
            },
            Error::CallerRefused("scrape".to_owned()),
        ] {
            let ticket = started(store.claim(None, "scrape", "key-0002", None, now, RUNNING_FOR));
            store.settle(ticket, &failure(&unbilled));
        }
        let again = run(store.claim(None, "scrape", "key-0002", None, now, RUNNING_FOR));
        store.settle(again, &answer("kept a day"));
        let later = now + KEY_TTL + Duration::from_secs(1);
        drop(run(store.claim(
            None,
            "scrape",
            "key-0002",
            None,
            later,
            RUNNING_FOR,
        )));
    }

    fn refused_as_unknown(store: &RunOnceStore, key: &str, now: SystemTime) {
        let held = store
            .claim(None, "scrape", key, None, now, RUNNING_FOR)
            .expect_err("a key whose call may have been billed is held");
        assert_eq!(held.code(), "ownserp.run_once_unknown", "{key}");
        assert!(!held.is_retryable(), "{key}");
        assert_eq!(held.remedy(), UNKNOWN_REMEDY, "{key}");
    }

    #[test]
    fn a_failure_that_may_be_billed_holds_its_key_for_the_rest_of_the_day() {
        let scratch = ScratchDir::new("run-once-unknown");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let bad_gateway = Error::Upstream {
            status: 502,
            message: String::new(),
        };
        let bad_body = Error::Upstream {
            status: 200,
            message: "not JSON".to_owned(),
        };
        let uncertain = [
            (
                "lost-0001",
                Error::network(crate::error::CALLING_SERPER, std::io::Error::other("reset")),
            ),
            ("late-0001", Error::DeadlineExceeded),
            ("stop-0001", Error::Cancelled),
            ("gate-0001", bad_gateway),
            ("body-0001", bad_body),
            ("form-0001", Error::Projection("shape".to_owned())),
        ];
        for (key, error) in &uncertain {
            let ticket = started(store.claim(None, "scrape", key, None, now, RUNNING_FOR));
            store.settle(ticket, &failure(error));
            refused_as_unknown(&store, key, now);
            refused_as_unknown(&store, key, now + Duration::from_secs(23 * 60 * 60));
        }
        let unnamed = started(store.claim(None, "scrape", "bare-0001", None, now, RUNNING_FOR));
        store.settle(
            unnamed,
            &CallToolResult::structured_error(json!({"code": "x"})),
        );
        refused_as_unknown(&store, "bare-0001", now);
        let next_day = now + KEY_TTL + Duration::from_secs(1);
        drop(run(store.claim(
            None,
            "scrape",
            "lost-0001",
            None,
            next_day,
            RUNNING_FOR,
        )));
    }

    #[test]
    fn an_answer_that_cannot_be_written_holds_its_key() {
        let scratch = ScratchDir::new("run-once-unwritable");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        std::fs::write(scratch.join(ANSWERS_DIR), "a file in the folder's place").expect("block");
        let ticket = started(store.claim(None, "scrape", "disk-0001", None, now, RUNNING_FOR));
        store.settle(ticket, &answer("lost on the way to the disk"));
        refused_as_unknown(&store, "disk-0001", now);
        let entries = stored_entries(&scratch);
        assert!(
            matches!(entries[0].settled, Settled::Unknown),
            "{entries:?}"
        );
    }

    #[test]
    fn a_store_of_the_first_format_is_rewritten_in_the_present_one() {
        let scratch = ScratchDir::new("run-once-format-one");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let ticket = run(store.claim(None, "scrape", "old-0001", None, now, RUNNING_FOR));
        store.settle(ticket, &answer("kept"));
        let path = scratch.join(STORE_FILE);
        let written = std::fs::read_to_string(&path).expect("store");
        assert!(written.contains("\"v\":2"), "{written}");
        std::fs::write(&path, written.replace("\"v\":2", "\"v\":1")).expect("format 1");
        let body = replay(store.claim(None, "scrape", "old-0001", None, now, RUNNING_FOR));
        assert_eq!(body["answer"], "kept");
        drop(run(store.claim(
            None,
            "scrape",
            "new-0001",
            None,
            now,
            RUNNING_FOR,
        )));
        let migrated = std::fs::read_to_string(&path).expect("store");
        assert!(!migrated.contains("\"v\":1"), "{migrated}");
    }

    #[test]
    fn a_caller_full_of_unknown_keys_waits_for_the_oldest_to_expire() {
        let scratch = ScratchDir::new("run-once-full-unknown");
        let store = small_store_in(&scratch);
        let now = SystemTime::now();
        for index in 0..SMALL.caller_entries {
            let key = format!("held-{index:05}");
            drop(started(store.claim(
                Some("solo"),
                "search",
                &key,
                None,
                now,
                RUNNING_FOR,
            )));
        }
        let refused = store
            .claim(Some("solo"), "search", "held-over", None, now, RUNNING_FOR)
            .expect_err("an unknown key is never evicted");
        assert_eq!(refused.code(), "ownserp.busy");
        assert_eq!(refused.retry_after_secs(), Some(KEY_TTL.as_secs() + 1));
    }

    #[test]
    fn another_callers_flood_evicts_neither_a_running_key_nor_a_stored_answer() {
        let scratch = ScratchDir::new("run-once-flood");
        let store = small_store_in(&scratch);
        let now = SystemTime::now();
        let _running = run(store.claim(Some("a"), "search", "key-running", None, now, RUNNING_FOR));
        let answered =
            run(store.claim(Some("a"), "search", "key-answered", None, now, RUNNING_FOR));
        store.settle(answered, &answer("kept"));
        let large = "x".repeat(4096);
        for index in 0..SMALL.entries * 2 {
            let key = format!("flood-{index:05}");
            let ticket = run(store.claim(Some("b"), "search", &key, None, now, RUNNING_FOR));
            let text = if index % 2 == 0 {
                large.as_str()
            } else {
                "small"
            };
            store.settle(ticket, &answer(text));
        }
        let in_flight = store
            .claim(Some("a"), "search", "key-running", None, now, RUNNING_FOR)
            .expect_err("still running");
        assert_eq!(in_flight.code(), "ownserp.run_once_in_flight");
        let body = replay(store.claim(Some("a"), "search", "key-answered", None, now, RUNNING_FOR));
        assert_eq!(body["answer"], "kept");
        let entries = stored_entries(&scratch);
        let held_by_b_count = entries.iter().filter(|entry| entry.caller == "b").count();
        assert!(held_by_b_count <= SMALL.caller_entries, "{held_by_b_count}");
        assert!(held_bytes(&entries, Some("b")) <= SMALL.caller_bytes);
        let answered_count = entries.iter().filter(|entry| !entry.is_running()).count();
        assert_eq!(answer_files(&scratch).len(), answered_count);
    }

    #[test]
    fn a_store_full_of_running_calls_refuses_a_new_key_as_busy() {
        let scratch = ScratchDir::new("run-once-full");
        let store = small_store_in(&scratch);
        let now = SystemTime::now();
        let mut running = Vec::new();
        for index in 0..SMALL.entries {
            let caller = format!("caller-{}", index % 8);
            let key = format!("running-{index:05}");
            running.push(run(store.claim(
                Some(&caller),
                "search",
                &key,
                None,
                now,
                RUNNING_FOR,
            )));
        }
        let refused = store
            .claim(Some("late"), "search", "late-0001", None, now, RUNNING_FOR)
            .expect_err("full");
        assert_eq!(refused.code(), "ownserp.busy");
        assert!(refused.is_retryable());
        assert_eq!(refused.retry_after_secs(), Some(FULL_RETRY_SECS));
        assert_eq!(refused.remedy(), FULL_REMEDY);
        let other_scratch = ScratchDir::new("run-once-full-caller");
        let one_caller = small_store_in(&other_scratch);
        for index in 0..SMALL.caller_entries {
            let key = format!("solo-{index:05}");
            running.push(run(one_caller.claim(
                Some("solo"),
                "search",
                &key,
                None,
                now,
                RUNNING_FOR,
            )));
        }
        let capped = one_caller
            .claim(Some("solo"), "search", "solo-over", None, now, RUNNING_FOR)
            .expect_err("the caller cap");
        assert_eq!(capped.code(), "ownserp.busy");
        drop(run(one_caller.claim(
            Some("other"),
            "search",
            "other-0001",
            None,
            now,
            RUNNING_FOR,
        )));
    }

    #[test]
    fn a_ticket_dropped_before_its_call_starts_frees_its_key_and_after_it_holds_it() {
        let scratch = ScratchDir::new("run-once-drop");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let asked = arguments(json!({"url": "https://example.org", "runOnceKey": "drop-0001"}));
        let ticket = run(store.claim(
            Some("reader"),
            "scrape",
            "drop-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        let in_flight = store
            .claim(
                Some("reader"),
                "scrape",
                "drop-0001",
                Some(&asked),
                now,
                RUNNING_FOR,
            )
            .expect_err("still running");
        assert_eq!(in_flight.code(), "ownserp.run_once_in_flight");
        drop(ticket);
        assert!(stored_entries(&scratch).is_empty());
        let again = run(store.claim(
            Some("reader"),
            "scrape",
            "drop-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        store.settle(again, &answer("second"));
        replay(store.claim(
            Some("reader"),
            "scrape",
            "drop-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        drop(started(store.claim(
            None,
            "scrape",
            "drop-0002",
            None,
            now,
            RUNNING_FOR,
        )));
        refused_as_unknown(&store, "drop-0002", now);
    }

    #[test]
    fn an_answer_settled_in_one_handle_replays_in_another() {
        let scratch = ScratchDir::new("run-once-shared");
        let first = store_in(&scratch);
        let second = store_in(&scratch);
        let now = SystemTime::now();
        let asked = arguments(json!({"q": "rust", "runOnceKey": "shared-0001"}));
        let ticket = run(first.claim(
            Some("reader"),
            "search",
            "shared-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        let in_flight = second
            .claim(
                Some("reader"),
                "search",
                "shared-0001",
                Some(&asked),
                now,
                RUNNING_FOR,
            )
            .expect_err("the other handle's call still runs");
        assert_eq!(in_flight.code(), "ownserp.run_once_in_flight");
        first.settle(ticket, &answer("from the first"));
        let body = replay(second.claim(
            Some("reader"),
            "search",
            "shared-0001",
            Some(&asked),
            now,
            RUNNING_FOR,
        ));
        assert_eq!(body["answer"], "from the first");
        assert_eq!(body["notes"][0]["code"], "replayed");
    }

    #[test]
    fn a_store_reopened_after_drop_replays() {
        let scratch = ScratchDir::new("run-once-reopen");
        let now = SystemTime::now();
        {
            let store = store_in(&scratch);
            let ticket = run(store.claim(
                Some("reader"),
                "scrape",
                "restart-0001",
                None,
                now,
                RUNNING_FOR,
            ));
            store.settle(ticket, &answer("before the restart"));
        }
        let reopened = store_in(&scratch);
        let body = replay(reopened.claim(
            Some("reader"),
            "scrape",
            "restart-0001",
            None,
            now + Duration::from_secs(60),
            RUNNING_FOR,
        ));
        assert_eq!(body["answer"], "before the restart");
    }

    #[test]
    fn forgetting_a_caller_deletes_its_answers_and_keeps_the_others() {
        let scratch = ScratchDir::new("run-once-forget");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        for caller in ["gone", "gone", "kept"] {
            let key = format!("forget-{}", stored_entries(&scratch).len());
            let claimed = store.claim(Some(caller), "scrape", &key, None, now, RUNNING_FOR);
            store.settle(run(claimed), &answer(caller));
        }
        assert_eq!(answer_files(&scratch).len(), 3);
        assert_eq!(store.forget_caller("gone").expect("forgotten"), 2);
        let left = stored_entries(&scratch);
        assert_eq!(left.len(), 1);
        assert!(left.iter().all(|entry| entry.caller == "kept"));
        assert_eq!(answer_files(&scratch).len(), 1);
        let again = store.claim(Some("gone"), "scrape", "forget-0", None, now, RUNNING_FOR);
        drop(run(again));
        let kept = store.claim(Some("kept"), "scrape", "forget-2", None, now, RUNNING_FOR);
        assert_eq!(replay(kept)["answer"], "kept");
        assert_eq!(store.forget_caller("nobody").expect("nothing held"), 0);
    }

    #[test]
    fn a_running_entry_past_its_deadline_holds_its_key_until_a_late_answer_arrives() {
        let scratch = ScratchDir::new("run-once-abandoned");
        let first = store_in(&scratch);
        let second = store_in(&scratch);
        let now = SystemTime::now();
        let running_for = Duration::from_secs(30);
        let stale = run(first.claim(
            Some("reader"),
            "search",
            "orphan-0001",
            None,
            now,
            running_for,
        ));
        let entries = stored_entries(&scratch);
        let [entry] = entries.as_slice() else {
            panic!("one entry: {entries:?}");
        };
        assert!(matches!(
            entry.settled,
            Settled::Running { pid, deadline_unix_ms }
                if pid == std::process::id()
                    && deadline_unix_ms == unix_millis(now) + 30_000
        ));
        let in_flight = second
            .claim(
                Some("reader"),
                "search",
                "orphan-0001",
                None,
                now + Duration::from_secs(29),
                running_for,
            )
            .expect_err("still inside its deadline");
        assert_eq!(in_flight.code(), "ownserp.run_once_in_flight");
        assert!(
            in_flight.remedy().contains("run_once_unknown"),
            "nobody knows yet whether the first process still runs: {}",
            in_flight.remedy()
        );
        let abandoned = second
            .claim(
                Some("reader"),
                "search",
                "orphan-0001",
                None,
                now + Duration::from_secs(31),
                running_for,
            )
            .expect_err("nobody knows whether the first call was billed");
        assert_eq!(abandoned.code(), "ownserp.run_once_unknown");
        first.settle(stale, &answer("late"));
        let body = replay(first.claim(
            Some("reader"),
            "search",
            "orphan-0001",
            None,
            now + Duration::from_secs(32),
            running_for,
        ));
        assert_eq!(body["answer"], "late");
    }

    #[test]
    fn the_caps_hold_across_handles() {
        let scratch = ScratchDir::new("run-once-shared-caps");
        let first = small_store_in(&scratch);
        let second = small_store_in(&scratch);
        let now = SystemTime::now();
        let mut running = Vec::new();
        for index in 0..SMALL.caller_entries {
            let key = format!("solo-{index:05}");
            running.push(run(first.claim(
                Some("solo"),
                "search",
                &key,
                None,
                now,
                RUNNING_FOR,
            )));
        }
        let capped = second
            .claim(Some("solo"), "search", "solo-over", None, now, RUNNING_FOR)
            .expect_err("the caller cap counts the other handle's keys");
        assert_eq!(capped.code(), "ownserp.busy");
        assert!(capped.to_string().contains("one caller"), "{capped}");
        for index in SMALL.caller_entries..SMALL.entries {
            let caller = format!("caller-{index}");
            running.push(run(second.claim(
                Some(&caller),
                "search",
                "many-0001",
                None,
                now,
                RUNNING_FOR,
            )));
        }
        let full = first
            .claim(Some("late"), "search", "late-0001", None, now, RUNNING_FOR)
            .expect_err("the store cap counts both handles");
        assert_eq!(full.code(), "ownserp.busy");
        assert!(full.to_string().contains("store is full"), "{full}");
        assert_eq!(stored_entries(&scratch).len(), SMALL.entries);
    }

    #[test]
    fn a_damaged_store_is_moved_aside_and_the_keys_that_can_be_read_still_hold() {
        let scratch = ScratchDir::new("run-once-damaged");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let ticket = run(store.claim(None, "search", "kept-0001", None, now, RUNNING_FOR));
        store.settle(ticket, &answer("kept"));
        let good = std::fs::read_to_string(scratch.join(STORE_FILE)).expect("store");
        let damaged = format!("not json\n{good}{{\"v\":2}}");
        std::fs::write(scratch.join(STORE_FILE), &damaged).expect("damage");
        let body = replay(store.claim(None, "search", "kept-0001", None, now, RUNNING_FOR));
        assert_eq!(body["answer"], "kept", "nothing is paid again");
        run(store.claim(None, "search", "fresh-0001", None, now, RUNNING_FOR));
        let moved_files: Vec<std::path::PathBuf> = std::fs::read_dir(scratch.path())
            .expect("folder")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path.to_string_lossy().ends_with("-damaged.jsonl"))
            .collect();
        assert_eq!(moved_files.len(), 1, "{moved_files:?}");
        assert_eq!(
            std::fs::read_to_string(&moved_files[0]).expect("kept"),
            damaged
        );
    }

    #[test]
    fn a_lost_stored_answer_is_an_unknown_outcome_with_its_name() {
        let scratch = ScratchDir::new("run-once-damaged-answer");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let ticket = run(store.claim(None, "search", "tamper-0001", None, now, RUNNING_FOR));
        store.settle(ticket, &answer("genuine"));
        let files = answer_files(&scratch);
        let [stored] = files.as_slice() else {
            panic!("one answer file: {files:?}");
        };
        let tampered = serde_json::to_vec(&answer("forged")).expect("encode");
        std::fs::write(stored, tampered).expect("tamper");
        let refused = store
            .claim(None, "search", "tamper-0001", None, now, RUNNING_FOR)
            .expect_err("a tampered answer is never replayed");
        assert_eq!(refused.code(), "ownserp.run_once_unknown");
        assert!(refused.remedy().contains("new runOnceKey"));
        let name = stored
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");
        assert!(refused.to_string().contains(name), "{refused}");
        std::fs::remove_file(stored).expect("remove");
        let missing = store
            .claim(None, "search", "tamper-0001", None, now, RUNNING_FOR)
            .expect_err("a missing answer is never paid again");
        assert!(missing.to_string().contains("missing"), "{missing}");
    }

    #[test]
    fn an_unused_answer_file_is_swept_on_the_next_write() {
        let scratch = ScratchDir::new("run-once-sweep");
        let folder = scratch.join(ANSWERS_DIR);
        std::fs::create_dir_all(&folder).expect("folder");
        let orphan = folder.join(format!("{}.json", "a".repeat(32)));
        let foreign = folder.join("notes.txt");
        std::fs::write(&orphan, "{}").expect("orphan");
        std::fs::write(&foreign, "kept").expect("foreign");
        let store = store_in(&scratch);
        let ticket = run(store.claim(
            None,
            "search",
            "sweep-0001",
            None,
            SystemTime::now(),
            RUNNING_FOR,
        ));
        store.settle(ticket, &answer("swept"));
        assert!(!orphan.exists());
        assert!(foreign.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_store_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("run-once-modes");
        let store = store_in(&scratch);
        let ticket = run(store.claim(
            None,
            "search",
            "modes-0001",
            None,
            SystemTime::now(),
            RUNNING_FOR,
        ));
        store.settle(ticket, &answer("private"));
        let mode =
            |path: &Path| std::fs::metadata(path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode(&scratch.join(STORE_FILE)), 0o600);
        assert_eq!(mode(&scratch.join(LOCK_FILE)), 0o600);
        assert_eq!(mode(&scratch.join(ANSWERS_DIR)), 0o700);
        let files = answer_files(&scratch);
        assert_eq!(files.len(), 1, "{files:?}");
        for file in files {
            assert_eq!(mode(&file), 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_in_place_of_the_store_is_moved_aside_and_never_followed() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("run-once-link");
        let target = scratch.join("elsewhere");
        std::fs::write(&target, "").expect("target");
        symlink(&target, scratch.join(STORE_FILE)).expect("link");
        run(store_in(&scratch).claim(
            None,
            "search",
            "link-0001",
            None,
            SystemTime::now(),
            RUNNING_FOR,
        ));
        assert_eq!(std::fs::read(&target).expect("target"), b"");
        let found = std::fs::symlink_metadata(scratch.join(STORE_FILE)).expect("store");
        assert!(found.is_file());
    }

    #[test]
    fn a_replay_names_the_age_of_its_answer() {
        let scratch = ScratchDir::new("run-once-replay-age");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let ticket = run(store.claim(None, "search", "aged-0001", None, now, RUNNING_FOR));
        store.settle(ticket, &paid_answer());
        for (later, expected) in [
            (Duration::from_secs(30), "seconds old"),
            (Duration::from_secs(600), "minutes old"),
            (Duration::from_secs(5 * 3_600 + 60), "5 hours old"),
        ] {
            let body =
                replay(store.claim(None, "search", "aged-0001", None, now + later, RUNNING_FOR));
            let notes = body["notes"].to_string();
            assert!(notes.contains(expected), "{expected}: {notes}");
        }
    }

    #[test]
    fn a_replay_costs_nothing_and_says_so_in_both_contents() {
        let scratch = ScratchDir::new("run-once-replay-cost");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let summary_line = "1 results; cost: 2 credits ($0.002000); top: first";
        let mut summary = paid_answer();
        summary.content = vec![ContentBlock::text(summary_line)];
        for (key, settled, is_full) in [
            ("cost-full-0001", paid_answer(), true),
            ("cost-summary-0001", summary, false),
        ] {
            let ticket = run(store.claim(Some("reader"), "search", key, None, now, RUNNING_FOR));
            store.settle(ticket, &settled);
            let replayed =
                replay_result(store.claim(Some("reader"), "search", key, None, now, RUNNING_FOR));
            let body = replayed.structured_content.clone().expect("body");
            assert_eq!(body["answer"], "first");
            assert_eq!(body["cost"]["credits"], 0, "{body}");
            assert_eq!(body["cost"]["usd"], 0.0, "{body}");
            assert_eq!(body["notes"][0]["code"], "replayed");
            let replay_message = body["notes"][0]["message"].as_str().expect("message");
            let text = shown_text(&replayed);
            assert!(text.contains(replay_message), "{text}");
            if is_full {
                let shown: Value = serde_json::from_str(&text).expect("the full text is JSON");
                assert_eq!(shown, body);
            } else {
                assert!(text.starts_with(summary_line), "{text}");
            }
        }
    }

    #[test]
    fn a_store_line_from_a_newer_build_refuses_without_deletion_advice() {
        let scratch = ScratchDir::new("run-once-newer");
        let line = format!(
            "{}\n",
            json!({"v": 99, "caller": "", "tool": "search", "added": true})
        );
        std::fs::write(scratch.join(STORE_FILE), &line).expect("newer store");
        let refused = store_in(&scratch)
            .claim(
                Some("reader"),
                "search",
                "newer-0001",
                None,
                SystemTime::now(),
                RUNNING_FOR,
            )
            .expect_err("a newer store never runs or replays");
        assert_eq!(refused.code(), "ownserp.ledger_fault");
        assert!(!refused.is_retryable());
        assert_eq!(refused.retry_after_secs(), None);
        assert_eq!(refused.remedy(), NEWER_REMEDY);
        assert!(refused.remedy().contains("newest ownserp build"));
        assert!(!refused.remedy().to_lowercase().contains("delet"));
        assert!(refused.to_string().contains("format 99"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(scratch.join(STORE_FILE)).expect("kept"),
            line
        );
    }

    #[test]
    fn nested_argument_order_keeps_the_fingerprint_and_array_order_changes_it() {
        let fingerprint = |value: &Value| fingerprint_of(value.as_object());
        let sent = json!({"queries": [{"q": "a", "gl": "us"}]});
        let resent = json!({"queries": [{"gl": "us", "q": "a"}]});
        let keyed = json!({"runOnceKey": "nested-0001", "queries": [{"gl": "us", "q": "a"}]});
        let deep = json!({"angles": [{"q": "x", "at": {"b": 1, "a": [{"d": 1, "c": 2}]}}]});
        let deep_back = json!({"angles": [{"at": {"a": [{"c": 2, "d": 1}], "b": 1}, "q": "x"}]});
        let pair = json!({"queries": [{"q": "a"}, {"q": "b"}]});
        let swapped = json!({"queries": [{"q": "b"}, {"q": "a"}]});
        let first = fingerprint(&sent);
        assert_eq!(first, fingerprint(&resent));
        assert_eq!(first, fingerprint(&keyed));
        assert_eq!(fingerprint(&deep), fingerprint(&deep_back));
        assert_ne!(fingerprint(&pair), fingerprint(&swapped));
        let scratch = ScratchDir::new("run-once-nested");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let ticket = run(store.claim(
            Some("reader"),
            "batch",
            "nested-0002",
            sent.as_object(),
            now,
            RUNNING_FOR,
        ));
        store.settle(ticket, &answer("batched"));
        let body = replay(store.claim(
            Some("reader"),
            "batch",
            "nested-0002",
            resent.as_object(),
            now,
            RUNNING_FOR,
        ));
        assert_eq!(body["answer"], "batched");
    }

    const CLASS_CALLER: &str = "reader";
    const CLASS_KEY: &str = "class-key-0001";
    const NEXT_STEPS: [&str; 3] = ["Send ", "Wait ", "tell the operator"];
    const NO_FIRST_FINGERPRINT: &str = "with no entry there is no first fingerprint to differ from";
    const NO_FIRST_CALLER: &str = "with no entry there is no first caller to differ from";
    const NO_CLAIM_TO_AGE: &str = "with no entry there is no claim time to age";
    const LIVE_PAST_TTL: &str = "a claim's deadline is minutes away, so it passes before KEY_TTL";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Held {
        Absent,
        RunningLive,
        RunningPastDeadline,
        Answered,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Room {
        Free,
        CallerFull,
        StoreFull,
    }

    #[derive(Debug, Clone, Copy)]
    struct Class {
        held: Held,
        has_same_fingerprint: bool,
        has_same_caller: bool,
        is_fresh: bool,
        room: Room,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        Run,
        Replay,
        Refused(&'static str),
    }

    impl Class {
        fn impossible(self) -> Option<&'static str> {
            match self.held {
                Held::Absent if !self.has_same_fingerprint => Some(NO_FIRST_FINGERPRINT),
                Held::Absent if !self.has_same_caller => Some(NO_FIRST_CALLER),
                Held::Absent if !self.is_fresh => Some(NO_CLAIM_TO_AGE),
                Held::RunningLive if !self.is_fresh => Some(LIVE_PAST_TTL),
                _ => None,
            }
        }

        fn survives_load(self) -> bool {
            self.is_fresh && self.held != Held::Absent
        }

        fn expected(self) -> Outcome {
            if self.survives_load() && self.has_same_caller {
                return match (self.has_same_fingerprint, self.held) {
                    (false, _) => Outcome::Refused(code::RUN_ONCE_KEY_REUSED),
                    (true, Held::Answered) => Outcome::Replay,
                    (true, Held::RunningPastDeadline) => Outcome::Refused(code::RUN_ONCE_UNKNOWN),
                    (true, _) => Outcome::Refused(code::RUN_ONCE_IN_FLIGHT),
                };
            }
            let frees_an_answer = self.survives_load() && self.held == Held::Answered;
            match self.room {
                Room::Free => Outcome::Run,
                Room::StoreFull if frees_an_answer => Outcome::Run,
                Room::CallerFull | Room::StoreFull => Outcome::Refused(code::BUSY),
            }
        }
    }

    fn every_class() -> Vec<Class> {
        let mut classes = Vec::new();
        for held in [
            Held::Absent,
            Held::RunningLive,
            Held::RunningPastDeadline,
            Held::Answered,
        ] {
            for has_same_fingerprint in [true, false] {
                for has_same_caller in [true, false] {
                    for is_fresh in [true, false] {
                        for room in [Room::Free, Room::CallerFull, Room::StoreFull] {
                            classes.push(Class {
                                held,
                                has_same_fingerprint,
                                has_same_caller,
                                is_fresh,
                                room,
                            });
                        }
                    }
                }
            }
        }
        classes
    }

    fn class_entry(
        caller: &str,
        key: &str,
        fingerprint: String,
        at_ms: u64,
        settled: Settled,
    ) -> Entry {
        Entry {
            v: STORE_FORMAT,
            caller: caller.to_owned(),
            tool: "search".to_owned(),
            key: key.to_owned(),
            fingerprint,
            claim_id: new_claim_id(),
            claimed_unix_ms: at_ms,
            settled,
        }
    }

    fn running_until(deadline_unix_ms: u64) -> Settled {
        Settled::Running {
            pid: std::process::id(),
            deadline_unix_ms,
        }
    }

    fn held_entry(
        class: Class,
        asked: &Map<String, Value>,
        now_ms: u64,
    ) -> Option<(Entry, Vec<u8>)> {
        let claimed_ms = if class.is_fresh {
            now_ms.saturating_sub(1_000)
        } else {
            now_ms.saturating_sub(millis(KEY_TTL).saturating_add(1_000))
        };
        let stored = serde_json::to_vec(&paid_answer()).expect("encode");
        let settled = match class.held {
            Held::Absent => return None,
            Held::RunningLive => running_until(now_ms.saturating_add(millis(RUNNING_FOR))),
            Held::RunningPastDeadline => running_until(claimed_ms.saturating_add(500)),
            Held::Answered => Settled::Answered {
                answered_unix_ms: claimed_ms,
                bytes: stored.len(),
                sha256: hex::encode(Sha256::digest(&stored)),
            },
        };
        let owner = if class.has_same_caller {
            CLASS_CALLER
        } else {
            "owner"
        };
        let fingerprint = if class.has_same_fingerprint {
            fingerprint_of(Some(asked))
        } else {
            fingerprint_of(Some(&arguments(json!({"q": "other"}))))
        };
        let entry = class_entry(owner, CLASS_KEY, fingerprint, claimed_ms, settled);
        Some((entry, stored))
    }

    fn drive_into(
        class: Class,
        scratch: &ScratchDir,
        asked: &Map<String, Value>,
        now_ms: u64,
    ) -> RunOnceStore {
        let store = small_store_in(scratch);
        let lock = store.shared.files.lock().expect("lock");
        let mut entries = Vec::new();
        if let Some((entry, stored)) = held_entry(class, asked, now_ms) {
            if class.held == Held::Answered {
                store
                    .shared
                    .files
                    .write_answer(&entry.claim_id, &stored)
                    .expect("answer");
            }
            entries.push(entry);
        }
        let fillers = match class.room {
            Room::Free => 0,
            Room::CallerFull => {
                SMALL.caller_entries - usize::from(class.survives_load() && class.has_same_caller)
            }
            Room::StoreFull => SMALL.entries - usize::from(class.survives_load()),
        };
        for index in 0..fillers {
            let key = format!("filler-{index:05}");
            let caller = if class.room == Room::CallerFull {
                CLASS_CALLER.to_owned()
            } else {
                key.clone()
            };
            let settled = running_until(now_ms.saturating_add(millis(RUNNING_FOR)));
            let filler = class_entry(&caller, &key, fingerprint_of(None), now_ms, settled);
            entries.push(filler);
        }
        store.shared.commit(&entries).expect("commit");
        drop(lock);
        store
    }

    fn outcome_of(claimed: Result<Claim, Error>, class: Class) -> Outcome {
        match claimed {
            Ok(Claim::Run(_)) => Outcome::Run,
            Ok(Claim::Replay(result)) => {
                let body = result.structured_content.expect("a replay body");
                assert_eq!(body["cost"]["credits"], 0, "{class:?}: {body}");
                Outcome::Replay
            }
            Err(error) => {
                assert!(code::ALL.contains(&error.code()), "{class:?}: {error}");
                let remedy = error.remedy();
                let has_next_step = error.retry_after_secs().is_some()
                    || NEXT_STEPS.iter().any(|step| remedy.contains(step));
                assert!(has_next_step, "{class:?}: {remedy}");
                Outcome::Refused(error.code())
            }
        }
    }

    #[test]
    fn every_run_once_class_has_a_next_step() {
        let asked = arguments(json!({"q": "rust", "runOnceKey": CLASS_KEY}));
        let now = SystemTime::now();
        let now_ms = unix_millis(now);
        let classes = every_class();
        let mut checked = 0;
        for class in &classes {
            if class.impossible().is_some() {
                continue;
            }
            let scratch = ScratchDir::new("run-once-class");
            let store = drive_into(*class, &scratch, &asked, now_ms);
            let claimed = store.claim(
                Some(CLASS_CALLER),
                "search",
                CLASS_KEY,
                Some(&asked),
                now,
                RUNNING_FOR,
            );
            assert_eq!(outcome_of(claimed, *class), class.expected(), "{class:?}");
            checked += 1;
        }
        assert_eq!(classes.len(), 4 * 2 * 2 * 2 * 3);
        assert_eq!(checked, 63);
    }
}
