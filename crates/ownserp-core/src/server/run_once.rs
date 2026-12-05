use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rmcp::model::CallToolResult;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::lock;
use crate::error::{Error, code};
use crate::response::{Note, note};

const KEY_ARGUMENT: &str = crate::tools::RUN_ONCE_KEY;
const MIN_KEY_CHARS: usize = 8;
const MAX_KEY_CHARS: usize = 128;
const KEY_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ENTRIES: usize = 1024;
const MAX_STORED_BYTES: usize = 64 * 1024 * 1024;
const IN_FLIGHT_REMEDY: &str = "The first call with this runOnceKey is still running. Wait the seconds in retryAfterSecs and send the same call with the same key: it returns that call's answer without paying again.";
const REUSED_REMEDY: &str = "This runOnceKey already belongs to a call with other arguments. Send a new key for new work, or the original arguments to get the stored answer.";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Scope {
    caller: String,
    tool: String,
    key: String,
}

#[derive(Debug)]
enum Settled {
    Running,
    Answered {
        result: Box<CallToolResult>,
        bytes: usize,
    },
}

#[derive(Debug)]
struct Entry {
    fingerprint: String,
    claimed: Instant,
    settled: Settled,
}

/// The answers of keyed paid calls, kept so a repeat with the same key replays instead of paying again.
#[derive(Debug, Default)]
pub(crate) struct RunOnceStore {
    entries: Mutex<HashMap<Scope, Entry>>,
}

#[derive(Debug)]
pub(crate) enum Claim {
    Run(Ticket),
    Replay(CallToolResult),
}

#[derive(Debug)]
pub(crate) struct Ticket {
    scope: Scope,
    fingerprint: String,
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
        .map(|(name, value)| json!([name, value]))
        .collect();
    hex::encode(Sha256::digest(
        Value::Array(canonical).to_string().as_bytes(),
    ))
}

fn stored_size(result: &CallToolResult) -> usize {
    serde_json::to_vec(result).map_or(usize::MAX, |bytes| bytes.len())
}

fn replayed(mut result: CallToolResult) -> CallToolResult {
    let replay_note = Note::new(
        note::REPLAYED,
        "this is the stored answer of the first call with this runOnceKey; nothing was sent again, and this answer cost 0 credits",
        "send a new runOnceKey to run the call again",
    );
    if let Some(Value::Object(body)) = result.structured_content.as_mut() {
        let notes = body
            .entry("notes".to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let (Value::Array(list), Ok(value)) = (notes, serde_json::to_value(&replay_note)) {
            list.push(value);
        }
    }
    result
}

impl RunOnceStore {
    pub(crate) fn claim(
        &self,
        caller: Option<&str>,
        tool: &str,
        key: &str,
        arguments: Option<&Map<String, Value>>,
        now: Instant,
    ) -> Result<Claim, Error> {
        let scope = Scope {
            caller: caller.unwrap_or_default().to_owned(),
            tool: tool.to_owned(),
            key: key.to_owned(),
        };
        let fingerprint = fingerprint_of(arguments);
        let mut entries = lock(&self.entries);
        entries.retain(|_, entry| now.saturating_duration_since(entry.claimed) < KEY_TTL);
        if let Some(entry) = entries.get(&scope) {
            if entry.fingerprint != fingerprint {
                return Err(Error::Refused {
                    code: code::RUN_ONCE_KEY_REUSED,
                    message: "this runOnceKey was first sent with other arguments".to_owned(),
                    remedy: REUSED_REMEDY,
                });
            }
            return match &entry.settled {
                Settled::Running => Err(Error::Refused {
                    code: code::RUN_ONCE_IN_FLIGHT,
                    message: "the first call with this runOnceKey is still running".to_owned(),
                    remedy: IN_FLIGHT_REMEDY,
                }),
                Settled::Answered { result, .. } => {
                    Ok(Claim::Replay(replayed(result.as_ref().clone())))
                }
            };
        }
        if entries.len() >= MAX_ENTRIES {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.claimed)
                .map(|(scope, _)| scope.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        entries.insert(
            scope.clone(),
            Entry {
                fingerprint: fingerprint.clone(),
                claimed: now,
                settled: Settled::Running,
            },
        );
        Ok(Claim::Run(Ticket { scope, fingerprint }))
    }

    pub(crate) fn settle(&self, ticket: Ticket, result: &CallToolResult) {
        let mut entries = lock(&self.entries);
        let is_ours = entries
            .get(&ticket.scope)
            .is_some_and(|entry| entry.fingerprint == ticket.fingerprint);
        if !is_ours {
            return;
        }
        if result.is_error == Some(true) {
            entries.remove(&ticket.scope);
            return;
        }
        let bytes = stored_size(result);
        let held: usize = entries
            .values()
            .map(|entry| match &entry.settled {
                Settled::Answered { bytes, .. } => *bytes,
                Settled::Running => 0,
            })
            .sum();
        if held.saturating_add(bytes) > MAX_STORED_BYTES {
            entries.remove(&ticket.scope);
            return;
        }
        if let Some(entry) = entries.get_mut(&ticket.scope) {
            entry.settled = Settled::Answered {
                result: Box::new(result.clone()),
                bytes,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn answer(text: &str) -> CallToolResult {
        CallToolResult::structured(json!({"answer": text, "notes": []}))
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
        let store = RunOnceStore::default();
        let now = Instant::now();
        let asked = arguments(json!({"q": "rust", "runOnceKey": "key-0001"}));
        let Claim::Run(ticket) = store
            .claim(Some("reader"), "search", "key-0001", Some(&asked), now)
            .expect("first")
        else {
            panic!("the first call runs");
        };
        let in_flight = store
            .claim(Some("reader"), "search", "key-0001", Some(&asked), now)
            .expect_err("still running");
        assert_eq!(in_flight.code(), "ownserp.run_once_in_flight");
        assert_eq!(in_flight.retry_after_secs(), Some(2));
        store.settle(ticket, &answer("first"));
        let Claim::Replay(replay) = store
            .claim(Some("reader"), "search", "key-0001", Some(&asked), now)
            .expect("replay")
        else {
            panic!("a repeat replays");
        };
        let body = replay.structured_content.expect("body");
        assert_eq!(body["answer"], "first");
        assert_eq!(body["notes"][0]["code"], "replayed");
        let other = arguments(json!({"q": "go", "runOnceKey": "key-0001"}));
        let reused = store
            .claim(Some("reader"), "search", "key-0001", Some(&other), now)
            .expect_err("other arguments");
        assert_eq!(reused.code(), "ownserp.run_once_key_reused");
        assert!(!reused.is_retryable());
        assert!(matches!(
            store
                .claim(Some("writer"), "search", "key-0001", Some(&other), now)
                .expect("another caller has its own keys"),
            Claim::Run(_)
        ));
    }

    #[test]
    fn a_failed_call_frees_its_key_and_an_old_key_expires() {
        let store = RunOnceStore::default();
        let now = Instant::now();
        let Claim::Run(ticket) = store
            .claim(None, "scrape", "key-0002", None, now)
            .expect("first")
        else {
            panic!("runs");
        };
        store.settle(
            ticket,
            &CallToolResult::structured_error(json!({"code": "x"})),
        );
        assert!(matches!(
            store
                .claim(None, "scrape", "key-0002", None, now)
                .expect("again"),
            Claim::Run(_)
        ));
        let later = now + KEY_TTL + Duration::from_secs(1);
        assert!(matches!(
            store
                .claim(None, "scrape", "key-0002", None, later)
                .expect("expired"),
            Claim::Run(_)
        ));
    }
}
