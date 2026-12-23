use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rmcp::model::CallToolResult;
use serde_json::Value;

use crate::error::MAY_BE_BILLED;
use crate::response::note;
use crate::sync::{lock, off_the_workers};
use crate::text::tool_label;
use crate::work_states::{self, CALL_CUT_OFF, CALL_FINISHED_LATE, Report};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Answered,
    AnsweredAndUnstored,
    FailedAndBilled,
    NothingToTell,
}

impl Ending {
    fn of(call_result: &CallToolResult) -> Self {
        let body = call_result.structured_content.as_ref();
        if call_result.is_error != Some(true) {
            let is_unstored = body
                .and_then(|body| body.get("notes"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|found| found["code"] == note::ANSWER_NOT_STORED);
            return if is_unstored {
                Self::AnsweredAndUnstored
            } else {
                Self::Answered
            };
        }
        let may_be_billed = body
            .and_then(|body| body.get(MAY_BE_BILLED))
            .and_then(Value::as_bool);
        if may_be_billed == Some(true) {
            Self::FailedAndBilled
        } else {
            Self::NothingToTell
        }
    }
}

#[derive(Debug, Default)]
struct Progress {
    ending: Option<Ending>,
    has_left: bool,
    is_over: bool,
}

/// Tells the caller of a keyed call, which goes on without its client, how it ended when that client left.
#[derive(Debug, Clone)]
pub(super) struct Delivery {
    ledger_dir: PathBuf,
    tool: String,
    caller: Option<String>,
    progress: Arc<Mutex<Progress>>,
}

impl Delivery {
    pub(super) fn new(ledger_dir: PathBuf, tool: &str, caller: Option<&str>) -> Self {
        Self {
            ledger_dir,
            tool: tool_label(tool),
            caller: caller.map(str::to_owned),
            progress: Arc::default(),
        }
    }

    pub(super) fn waiting(&self) -> Waiting {
        Waiting {
            delivery: self.clone(),
        }
    }

    /// The call ended; `has_left` is true when its client is known to be gone.
    pub(super) fn end(&self, call_result: &CallToolResult, has_left: bool) {
        self.change(|progress| {
            progress.ending = Some(Ending::of(call_result));
            progress.has_left |= has_left;
        });
    }

    fn change(&self, change: impl FnOnce(&mut Progress)) {
        let ending = {
            let mut progress = lock(&self.progress);
            change(&mut progress);
            if progress.is_over || !progress.has_left {
                return;
            }
            let Some(ending) = progress.ending else {
                return;
            };
            progress.is_over = true;
            ending
        };
        off_the_workers(|| self.tell(ending));
    }

    fn tell(&self, ending: Ending) {
        let (kind, message) = match ending {
            Ending::Answered => (
                &CALL_FINISHED_LATE,
                format!("a call of {} finished after its client left", self.tool),
            ),
            Ending::AnsweredAndUnstored => (
                &CALL_CUT_OFF,
                format!(
                    "a call of {} finished after its client left, and its answer could not be stored",
                    self.tool
                ),
            ),
            Ending::FailedAndBilled => (
                &CALL_CUT_OFF,
                format!("a call of {} failed after its client left", self.tool),
            ),
            Ending::NothingToTell => return,
        };
        let report = Report::new(kind, "").of_caller(self.caller.as_deref());
        work_states::note_event(&self.ledger_dir, &report, &message);
    }
}

/// Held by the request that waits for the answer; dropping it early means that the client left.
#[derive(Debug)]
pub(super) struct Waiting {
    delivery: Delivery,
}

impl Waiting {
    /// The answer goes to the client now.
    pub(super) fn hand_over(self) {
        lock(&self.delivery.progress).is_over = true;
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.delivery.change(|progress| progress.has_left = true);
    }
}
