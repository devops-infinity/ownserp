use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::{Entry, OPERATOR, Report, WorkState, kinds, store};
use crate::response::NoteCall;
use crate::sync::{lock, off_the_workers};
use crate::text::{counted, tool_label};
use crate::tools::specs::USAGE_TOOL;
use crate::utc::unix_now;

const CALL_ID_BYTES: usize = 8;

tokio::task_local! {
    static PAID_CALL: Arc<PaidCall>;
}

/// How a paid call ended for the caller that sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallEnd {
    /// The caller got an answer or an error.
    Answered,
    /// Nobody waited for the answer any more.
    CutOff(&'static str),
}

#[derive(Debug, Default)]
struct Sent {
    key: Option<String>,
    requests: u64,
    credits: u64,
    is_over: bool,
}

/// A call that sends paid requests, kept as running from its first one, so a killed process leaves a trace of it.
#[derive(Debug)]
pub(crate) struct PaidCall {
    ledger_dir: PathBuf,
    tool: String,
    caller: String,
    sent: Mutex<Sent>,
}

impl PaidCall {
    pub(crate) fn new(ledger_dir: &Path, tool: &str, caller: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            ledger_dir: ledger_dir.to_path_buf(),
            tool: tool_label(tool),
            caller: caller.unwrap_or(OPERATOR).to_owned(),
            sent: Mutex::default(),
        })
    }

    pub(crate) async fn scope<F: Future>(self: Arc<Self>, call: F) -> F::Output {
        PAID_CALL.scope(self, call).await
    }

    fn report(&self) -> Report {
        Report::new(&kinds::CALL_CUT_OFF, &format!("a call of {}", self.tool))
            .of_caller(Some(&self.caller))
            .offering(NoteCall::new(
                USAGE_TOOL,
                serde_json::json!({}),
                "it shows for free what the ledger counts",
            ))
    }

    /// The most credits that the requests of this call can have cost so far.
    pub(crate) fn at_risk(&self) -> u64 {
        lock(&self.sent).credits
    }

    pub(super) fn settle(&self, estimated: u32, billed: u32) {
        let mut sent = lock(&self.sent);
        sent.credits = sent
            .credits
            .saturating_sub(u64::from(estimated))
            .saturating_add(u64::from(billed));
    }

    pub(super) fn send(&self, credits: u32) {
        let mut sent = lock(&self.sent);
        if sent.is_over {
            return;
        }
        sent.requests = sent.requests.saturating_add(1);
        sent.credits = sent.credits.saturating_add(u64::from(credits));
        let key = sent.key.get_or_insert_with(new_key).clone();
        let done = format!(
            "after {}; the ledger counts at most {} for it",
            counted(sent.requests, "paid request", "paid requests"),
            counted(sent.credits, "credit", "credits")
        );
        drop(sent);
        let now = unix_now();
        let run = store::own_run(&self.ledger_dir);
        store::change(&self.ledger_dir, false, |states| {
            // A call that ended while this write waited never sent the request.
            if lock(&self.sent).is_over {
                return None;
            }
            let entry = states
                .entry(key.clone())
                .or_insert_with(|| Entry::new(&self.report(), WorkState::Running, "", now));
            entry.last_at = now;
            entry.cause = done;
            entry.run = run;
            Some(())
        });
    }

    /// Ends the call: an answered one is forgotten, and a cut off one is told to its caller later.
    pub(crate) fn end(&self, end: CallEnd) {
        let (key, credits) = {
            let mut sent = lock(&self.sent);
            sent.is_over = true;
            (sent.key.take(), sent.credits)
        };
        let Some(key) = key else {
            return;
        };
        // A call that left before its request was sent cost nothing, so there is nothing to tell.
        let end = if credits == 0 { CallEnd::Answered } else { end };
        let message = store::change(&self.ledger_dir, false, |states| match end {
            CallEnd::Answered => states.remove(&key).map(|_| None),
            CallEnd::CutOff(cause) => {
                let entry = states.get_mut(&key)?;
                entry.cut_off(cause);
                Some(Some(entry.message()))
            }
        });
        if let Some(Some(message)) = message {
            tracing::warn!("{message}");
        }
    }
}

impl Drop for PaidCall {
    fn drop(&mut self) {
        if lock(&self.sent).key.is_some() {
            off_the_workers(|| {
                self.end(CallEnd::CutOff(
                    "it was dropped before its answer was ready",
                ));
            });
        }
    }
}

fn new_key() -> String {
    let mut bytes = [0u8; CALL_ID_BYTES];
    // Without random bytes the time still tells two calls apart.
    if getrandom::fill(&mut bytes).is_err() {
        bytes = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, crate::utc::millis)
            .to_be_bytes();
    }
    format!("call:{}", hex::encode(bytes))
}

/// Replaces the estimate of one sent request with what it cost, once that is known.
pub(crate) fn note_billed(estimated: u32, billed: u32) {
    let _ = PAID_CALL.try_with(|call| call.settle(estimated, billed));
}

/// The call that sends a paid request now, for a write on a thread that may block.
pub(crate) fn note_paid_request() -> Option<impl FnOnce(u32) + Send + 'static> {
    let call = PAID_CALL.try_with(Arc::clone).ok()?;
    Some(move |credits| call.send(credits))
}
