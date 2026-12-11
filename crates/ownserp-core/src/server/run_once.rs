use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rmcp::model::{CallToolResult, ContentBlock};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::run_once_files::{Fault, Files, STORE_FILE, answer_label, is_claim_id};
use crate::error::{Error, code};
use crate::response::{Note, note};
use crate::sync::lock;
use crate::utc::millis;

const KEY_ARGUMENT: &str = crate::tools::RUN_ONCE_KEY;
const MIN_KEY_CHARS: usize = 8;
const MAX_KEY_CHARS: usize = 128;
const KEY_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ENTRIES: usize = 1024;
const MAX_STORED_BYTES: usize = 64 * 1024 * 1024;
const MAX_CALLER_ENTRIES: usize = MAX_ENTRIES / 4;
const MAX_CALLER_BYTES: usize = MAX_STORED_BYTES / 4;
const STORE_FORMAT: u64 = 1;
const CLAIM_ID_BYTES: usize = 16;
const FULL_RETRY_SECS: u64 = 2;
const CALLER_FULL_MESSAGE: &str =
    "this caller holds the most run-once keys kept for one caller, and each one still runs";
const STORE_FULL_MESSAGE: &str = "the run-once store is full of calls that are still running";
const FULL_REMEDY: &str = "Every run-once slot is held by a call that is still running, so nothing was sent or billed. Wait the seconds in retryAfterSecs and send the same call with the same runOnceKey.";
const IN_FLIGHT_REMEDY: &str = "The first call with this runOnceKey is still running. Wait the seconds in retryAfterSecs and send the same call with the same key: it returns that call's answer without paying again.";
const REUSED_REMEDY: &str = "This runOnceKey already belongs to a call with other arguments. Send a new key for new work, or the original arguments to get the stored answer.";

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

    fn is_live(&self, now_ms: u64) -> bool {
        let is_fresh = now_ms.saturating_sub(self.claimed_unix_ms) < millis(KEY_TTL);
        is_fresh
            && match self.settled {
                Settled::Running {
                    deadline_unix_ms, ..
                } => now_ms < deadline_unix_ms,
                Settled::Answered { .. } => true,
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
    is_settled: bool,
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Ticket")
            .field("scope", &self.scope)
            .field("is_settled", &self.is_settled)
            .finish_non_exhaustive()
    }
}

impl Ticket {
    fn owns(&self, entry: &Entry) -> bool {
        entry.claim_id == self.claim_id && entry.is_for(&self.scope) && entry.is_running()
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.is_settled {
            return;
        }
        if let Err(fault) = off_the_workers(|| self.shared.release(self)) {
            tracing::warn!(
                error = %fault.into_error(),
                "a run-once key could not be freed; it runs again once its claim passes its deadline"
            );
        }
    }
}

fn off_the_workers<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) if runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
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

fn replayed(result: CallToolResult) -> CallToolResult {
    let replay_note = Note::new(
        note::REPLAYED,
        "this is the stored answer of the first call with this runOnceKey; nothing was sent again, and this answer cost 0 credits",
        "send a new runOnceKey to run the call again",
    );
    let clause = replay_note.clause();
    rewrite_body(
        result,
        |body| {
            if let Some(Value::Object(cost)) = body.get_mut("cost") {
                cost.insert("credits".to_owned(), Value::from(0));
                cost.insert("usd".to_owned(), Value::from(0.0));
            }
            let notes = body
                .entry("notes".to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let (Value::Array(list), Ok(value)) = (notes, serde_json::to_value(&replay_note)) {
                list.push(value);
            }
        },
        Some(&clause),
    )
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

fn rewrite_body(
    mut result: CallToolResult,
    edit: impl FnOnce(&mut Map<String, Value>),
    summary_clause: Option<&str>,
) -> CallToolResult {
    let Some(Value::Object(body)) = result.structured_content.as_mut() else {
        return result;
    };
    let stored = Value::Object(body.clone());
    edit(body);
    let full_text = Value::Object(body.clone()).to_string();
    for block in &mut result.content {
        if let ContentBlock::Text(shown) = block {
            let is_full =
                serde_json::from_str::<Value>(&shown.text).is_ok_and(|text| text == stored);
            if is_full {
                shown.text.clone_from(&full_text);
            } else if let Some(clause) = summary_clause {
                shown.text.push_str(clause);
            }
        }
    }
    result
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
        off_the_workers(|| {
            let _turn = lock(&shared.turn);
            let _held = shared.files.lock().map_err(Fault::into_error)?;
            let mut entries = shared.load(now_ms).map_err(Fault::into_error)?;
            if let Some(entry) = entries.iter().find(|entry| entry.is_for(&scope)) {
                return shared.answer_held(entry, &fingerprint);
            }
            shared.make_slot(&mut entries, &scope.caller)?;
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
            Ok(Claim::Run(Ticket {
                shared: Arc::clone(shared),
                scope,
                claim_id,
                is_settled: false,
            }))
        })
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

    pub(crate) fn settle(&self, mut ticket: Ticket, result: &CallToolResult) {
        ticket.is_settled = true;
        if let Err(fault) = off_the_workers(|| self.shared.store(&ticket, result)) {
            tracing::warn!(
                error = %fault.into_error(),
                "a run-once answer could not be stored; its key runs again once its claim passes its deadline"
            );
        }
    }
}

impl Shared {
    fn load(&self, now_ms: u64) -> Result<Vec<Entry>, Fault> {
        let mut entries = match self.files.read_store()? {
            Some(text) => parse(&text)?,
            None => Vec::new(),
        };
        entries.retain(|entry| entry.is_live(now_ms));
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
            .filter(|entry| !entry.is_running())
            .map(|entry| entry.claim_id.as_str())
            .collect();
        self.files.sweep_answers(&kept);
        Ok(())
    }

    fn answer_held(&self, entry: &Entry, fingerprint: &str) -> Result<Claim, Error> {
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
                message: "the first call with this runOnceKey is still running".to_owned(),
                remedy: IN_FLIGHT_REMEDY,
            }),
            Settled::Answered { bytes, sha256, .. } => self
                .read_answer(&entry.claim_id, *bytes, sha256)
                .map(|result| Claim::Replay(replayed(result)))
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
            return Err(Fault::damaged(
                answer_label(claim_id),
                "it does not match the digest the store recorded",
            ));
        }
        serde_json::from_slice(&stored)
            .map_err(|_| Fault::damaged(answer_label(claim_id), "it is not a stored answer"))
    }

    fn make_slot(&self, entries: &mut Vec<Entry>, caller: &str) -> Result<(), Error> {
        let held_by_caller = entries
            .iter()
            .filter(|entry| entry.caller == caller)
            .count();
        if held_by_caller >= self.limits.caller_entries && !evict(entries, Some(caller), count_one)
        {
            return Err(store_full(CALLER_FULL_MESSAGE));
        }
        if entries.len() >= self.limits.entries && !evict(entries, None, count_one) {
            return Err(store_full(STORE_FULL_MESSAGE));
        }
        Ok(())
    }

    fn store(&self, ticket: &Ticket, result: &CallToolResult) -> Result<(), Fault> {
        let now_ms = unix_millis(SystemTime::now());
        let _turn = lock(&self.turn);
        let _held = self.files.lock()?;
        let mut entries = self.load(now_ms)?;
        if !entries.iter().any(|entry| ticket.owns(entry)) {
            return Ok(());
        }
        let encoded = if result.is_error == Some(true) {
            None
        } else {
            serde_json::to_vec(result).ok()
        };
        let Some(answer) = encoded.filter(|answer| answer.len() <= self.limits.caller_bytes) else {
            entries.retain(|entry| !ticket.owns(entry));
            return self.commit(&entries);
        };
        let bytes = answer.len();
        let caller = ticket.scope.caller.as_str();
        let fits = make_room(&mut entries, Some(caller), bytes, self.limits.caller_bytes)
            && make_room(&mut entries, None, bytes, self.limits.stored_bytes);
        if !fits {
            entries.retain(|entry| !ticket.owns(entry));
            return self.commit(&entries);
        }
        let sha256 = hex::encode(Sha256::digest(&answer));
        self.files.write_answer(&ticket.claim_id, &answer)?;
        if let Some(entry) = entries.iter_mut().find(|entry| ticket.owns(entry)) {
            entry.settled = Settled::Answered {
                answered_unix_ms: now_ms,
                bytes,
                sha256,
            };
        }
        self.commit(&entries)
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

fn newer_format(line: &str) -> Option<u64> {
    serde_json::from_str::<Value>(line)
        .ok()?
        .get("v")
        .and_then(Value::as_u64)
        .filter(|version| *version > STORE_FORMAT)
}

fn parse(text: &str) -> Result<Vec<Entry>, Fault> {
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(Fault::damaged(STORE_FILE, "it ends with a partial line"));
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut claim_ids: HashSet<String> = HashSet::new();
    let mut scopes: HashSet<(String, String, String)> = HashSet::new();
    for (index, line) in text.lines().enumerate() {
        let number = index.saturating_add(1);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(version) = newer_format(line) {
            return Err(Fault::Newer {
                line: number,
                version,
            });
        }
        let entry: Entry = serde_json::from_str(line).map_err(|_| {
            Fault::damaged(STORE_FILE, format!("line {number} is not a run-once entry"))
        })?;
        let is_new = is_claim_id(&entry.claim_id)
            && claim_ids.insert(entry.claim_id.clone())
            && scopes.insert((entry.caller.clone(), entry.tool.clone(), entry.key.clone()));
        if !is_new {
            return Err(Fault::damaged(
                STORE_FILE,
                format!("line {number} has a malformed claim id or repeats a key"),
            ));
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn store_full(message: &str) -> Error {
    Error::Busy {
        message: message.to_owned(),
        remedy: FULL_REMEDY,
        retry_after_secs: FULL_RETRY_SECS,
    }
}

const fn count_one(_: &Entry) -> usize {
    1
}

const fn answered_bytes(entry: &Entry) -> usize {
    match &entry.settled {
        Settled::Answered { bytes, .. } => *bytes,
        Settled::Running { .. } => 0,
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

fn make_room(entries: &mut Vec<Entry>, caller: Option<&str>, bytes: usize, cap: usize) -> bool {
    while held_bytes(entries, caller).saturating_add(bytes) > cap {
        if !evict(entries, caller, answered_bytes) {
            return false;
        }
    }
    true
}

fn evict(entries: &mut Vec<Entry>, caller: Option<&str>, weight: fn(&Entry) -> usize) -> bool {
    let Some(chosen) = victim(entries, caller, weight) else {
        return false;
    };
    let before = entries.len();
    entries.retain(|entry| entry.claim_id != chosen);
    entries.len() < before
}

// A Running entry is never a victim: dropping it would let a repeat pay again.
fn victim(entries: &[Entry], caller: Option<&str>, weight: fn(&Entry) -> usize) -> Option<String> {
    let mut held: HashMap<&str, usize> = HashMap::new();
    for entry in entries {
        let total = held.entry(entry.caller.as_str()).or_insert(0);
        *total = total.saturating_add(weight(entry));
    }
    entries
        .iter()
        .filter(|entry| !entry.is_running() && caller.is_none_or(|only| entry.caller == only))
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
        parse(&text).expect("the store parses")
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
    fn a_failed_call_frees_its_key_and_an_old_key_expires() {
        let scratch = ScratchDir::new("run-once-expiry");
        let store = store_in(&scratch);
        let now = SystemTime::now();
        let ticket = run(store.claim(None, "scrape", "key-0002", None, now, RUNNING_FOR));
        store.settle(
            ticket,
            &CallToolResult::structured_error(json!({"code": "x"})),
        );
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
        let held_by_b = entries.iter().filter(|entry| entry.caller == "b").count();
        assert!(held_by_b <= SMALL.caller_entries, "{held_by_b}");
        assert!(held_bytes(&entries, Some("b")) <= SMALL.caller_bytes);
        let answered = entries.iter().filter(|entry| !entry.is_running()).count();
        assert_eq!(answer_files(&scratch).len(), answered);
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
    fn a_ticket_dropped_without_settling_frees_its_key() {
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
    fn a_running_entry_past_its_deadline_is_abandoned_and_the_key_runs_again() {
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
        let fresh = run(second.claim(
            Some("reader"),
            "search",
            "orphan-0001",
            None,
            now + Duration::from_secs(31),
            running_for,
        ));
        first.settle(stale, &answer("late"));
        second.settle(fresh, &answer("fresh"));
        let body = replay(first.claim(
            Some("reader"),
            "search",
            "orphan-0001",
            None,
            now + Duration::from_secs(32),
            running_for,
        ));
        assert_eq!(body["answer"], "fresh");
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
    fn a_damaged_store_file_refuses_with_its_name() {
        let newer = format!(
            "{}\n",
            json!({"v": STORE_FORMAT + 1, "caller": "", "tool": "search"})
        );
        for damaged in ["not json\n", "{\"v\":1}", newer.as_str()] {
            let scratch = ScratchDir::new("run-once-damaged");
            std::fs::write(scratch.join(STORE_FILE), damaged).expect("damage");
            let refused = store_in(&scratch)
                .claim(
                    Some("reader"),
                    "search",
                    "damaged-0001",
                    None,
                    SystemTime::now(),
                    RUNNING_FOR,
                )
                .expect_err("a damaged store never runs or replays");
            assert_eq!(refused.code(), "ownserp.ledger_fault");
            assert!(!refused.is_retryable());
            assert!(refused.to_string().contains(STORE_FILE), "{refused}");
            assert!(refused.remedy().contains(STORE_FILE));
            assert_eq!(
                std::fs::read_to_string(scratch.join(STORE_FILE)).expect("kept"),
                damaged
            );
        }
    }

    #[test]
    fn a_damaged_stored_answer_refuses_with_its_name() {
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
        assert_eq!(refused.code(), "ownserp.ledger_fault");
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
    fn a_symbolic_link_in_place_of_the_store_is_refused() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("run-once-link");
        let target = scratch.join("elsewhere");
        std::fs::write(&target, "").expect("target");
        symlink(&target, scratch.join(STORE_FILE)).expect("link");
        let refused = store_in(&scratch)
            .claim(
                None,
                "search",
                "link-0001",
                None,
                SystemTime::now(),
                RUNNING_FOR,
            )
            .expect_err("a link is refused");
        assert_eq!(refused.code(), "ownserp.ledger_fault");
        assert!(
            refused.to_string().contains("not a regular file"),
            "{refused}"
        );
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
        same_fingerprint: bool,
        same_caller: bool,
        fresh: bool,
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
                Held::Absent if !self.same_fingerprint => Some(NO_FIRST_FINGERPRINT),
                Held::Absent if !self.same_caller => Some(NO_FIRST_CALLER),
                Held::Absent if !self.fresh => Some(NO_CLAIM_TO_AGE),
                Held::RunningLive if !self.fresh => Some(LIVE_PAST_TTL),
                _ => None,
            }
        }

        fn survives_load(self) -> bool {
            self.fresh && matches!(self.held, Held::RunningLive | Held::Answered)
        }

        fn expected(self) -> Outcome {
            if self.survives_load() && self.same_caller {
                return match (self.same_fingerprint, self.held) {
                    (false, _) => Outcome::Refused(code::RUN_ONCE_KEY_REUSED),
                    (true, Held::Answered) => Outcome::Replay,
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
            for same_fingerprint in [true, false] {
                for same_caller in [true, false] {
                    for fresh in [true, false] {
                        for room in [Room::Free, Room::CallerFull, Room::StoreFull] {
                            classes.push(Class {
                                held,
                                same_fingerprint,
                                same_caller,
                                fresh,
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
        let claimed_ms = if class.fresh {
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
        let owner = if class.same_caller {
            CLASS_CALLER
        } else {
            "owner"
        };
        let fingerprint = if class.same_fingerprint {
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
                SMALL.caller_entries - usize::from(class.survives_load() && class.same_caller)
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
