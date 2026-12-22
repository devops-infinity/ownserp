use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, DetailedTask, JsonObject, Task, TaskPayload, TaskStatus};
use rmcp::task_manager::{TaskContext, TaskFuture, TaskManager, TaskOptions};
use serde_json::Value;

use crate::error::{Error, code};
use crate::sync::lock;
use crate::tools::specs;
use crate::utc::whole_seconds_up;

pub(super) const TASK_TTL: Duration = Duration::from_secs(3_600);
const TASK_POLL_INTERVAL_MS: u64 = 2_000;
const TASK_POLL_INTERVAL: Duration = Duration::from_millis(TASK_POLL_INTERVAL_MS);
const RUNNING_RETRY_SECS: u64 = TASK_POLL_INTERVAL_MS / 1_000;
const MAX_RUNNING_TASKS: usize = 64;
const MAX_RUNNING_TASKS_PER_CALLER: usize = MAX_RUNNING_TASKS / 4;
const MAX_KEPT_TASKS_PER_CALLER: usize = 512;
const MAX_ECHOED_ID_CHARS: usize = 64;
const OWN_RUNNING_REMEDY: &str = "Too many tasks are running. Wait the seconds in retryAfterSecs for one to finish, or cancel one of yours with tasks/cancel, then call again. The refused call was not sent and nothing was billed.";
const OTHERS_RUNNING_REMEDY: &str = "The server already runs as many tasks as it allows, none of them yours. Wait the seconds in retryAfterSecs and call again. The refused call was not sent and nothing was billed.";
const KEPT_REMEDY: &str = "The server keeps each finished task for 1 hour after it ends, and that place frees when the soonest one expires. Wait the seconds in retryAfterSecs and call again. The refused call was not sent and nothing was billed.";
pub(super) const UNKNOWN_TASK_REMEDY: &str = "If the earlier call carried a runOnceKey, send the same call with the same key and the same bearer token within 24 hours, to this or any ownserp process on the same ledger folder: it returns the stored answer at 0 credits, across restarts, or ownserp.run_once_unknown when the call ended with no stored answer and may have been billed. When it carried no key, start it again only if its answer is worth paying for twice: usage already counts the earlier call, and nothing says whether Serper billed it. The server keeps a finished task for 1 hour, forgets every task when it restarts, and lets only the caller that started a task read it.";
const FAILED_TASK_REMEDY: &str = "The task stopped inside the server before the call could answer, and the call may already have been billed: usage counts it, and Serper does not say whether it billed it. If the call carried a runOnceKey, send the same call with the same key: a stored answer comes back at 0 credits, and ownserp.run_once_unknown means that no answer was stored, so a new key pays again. Otherwise start the call again.";
const FAILED_TASK_MESSAGE: &str = "the task stopped inside the server before the call answered";
// rmcp fails a task that outlives its ttlMs with an internal error that starts with this text.
const EXPIRED_TASK_PREFIX: &str = "task expired";

pub(super) fn is_task_tool(name: &str) -> bool {
    specs::find(name).is_some_and(|spec| spec.runs_as_task)
}

pub(super) fn is_kept_refusal(error: &Error) -> bool {
    match error {
        Error::Busy { remedy, .. } => *remedy == KEPT_REMEDY,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskStage {
    Working,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStage {
    pub(super) const ALL: [Self; 4] = [
        Self::Working,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn from_status(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Completed => Self::Completed,
            TaskStatus::Failed => Self::Failed,
            TaskStatus::Cancelled => Self::Cancelled,
            _ => Self::Working,
        }
    }
}

#[derive(Debug)]
pub(super) enum TaskOutcome {
    Result(CallToolResult),
    Failed(Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CancelEffect {
    WasWorking,
    AlreadyEnded,
}

#[derive(Debug)]
pub(super) struct TaskSnapshot {
    pub(super) task_id: String,
    pub(super) status: TaskStage,
    pub(super) status_message: Option<String>,
    pub(super) created_at: String,
    pub(super) last_updated_at: String,
    pub(super) ttl_ms: Option<u64>,
    pub(super) poll_interval_ms: Option<u64>,
    pub(super) outcome: Option<TaskOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskAction {
    WaitAndPoll,
    Cancel,
    ReadResult,
    CallUsage,
    ResendWithSameKey,
    StartAgain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TaskFacts<'a> {
    pub(super) stage: Option<TaskStage>,
    pub(super) owner: Option<&'a str>,
    pub(super) reader: Option<&'a str>,
    pub(super) is_keyed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TaskDecision {
    pub(super) actions: &'static [TaskAction],
    pub(super) code: Option<&'static str>,
    pub(super) wait: Option<Duration>,
}

const UNKNOWN_TASK: TaskDecision = TaskDecision {
    actions: &[
        TaskAction::CallUsage,
        TaskAction::ResendWithSameKey,
        TaskAction::StartAgain,
    ],
    code: Some(code::BAD_REQUEST),
    wait: None,
};

const WORKING_TASK: TaskDecision = TaskDecision {
    actions: &[TaskAction::WaitAndPoll, TaskAction::Cancel],
    code: None,
    wait: Some(TASK_POLL_INTERVAL),
};

const COMPLETED_TASK: TaskDecision = TaskDecision {
    actions: &[TaskAction::ReadResult],
    code: None,
    wait: None,
};

const ENDED_KEYED_TASK: TaskDecision = TaskDecision {
    actions: &[TaskAction::CallUsage, TaskAction::ResendWithSameKey],
    code: None,
    wait: None,
};

const ENDED_TASK: TaskDecision = TaskDecision {
    actions: &[TaskAction::CallUsage, TaskAction::StartAgain],
    code: None,
    wait: None,
};

pub(super) fn decide(facts: TaskFacts<'_>) -> TaskDecision {
    let stage = match facts.stage {
        Some(stage) if facts.owner == facts.reader => stage,
        _ => return UNKNOWN_TASK,
    };
    match (stage, facts.is_keyed) {
        (TaskStage::Working, _) => WORKING_TASK,
        (TaskStage::Completed, _) => COMPLETED_TASK,
        (TaskStage::Failed | TaskStage::Cancelled, true) => ENDED_KEYED_TASK,
        (TaskStage::Failed | TaskStage::Cancelled, false) => ENDED_TASK,
    }
}

#[derive(Debug)]
struct Owner {
    caller: Option<String>,
    is_keyed: bool,
    created: Instant,
    ttl: Duration,
    ended: Arc<OnceLock<Instant>>,
}

impl Owner {
    fn expires_at(&self) -> Instant {
        let kept_until = self.created + self.ttl.saturating_mul(2);
        self.ended
            .get()
            .map_or(kept_until, |ended| kept_until.min(*ended + self.ttl))
    }

    fn is_kept(&self, now: Instant) -> bool {
        now < self.expires_at()
    }
}

#[derive(Debug, Default)]
struct Running {
    total: usize,
    by_caller: HashMap<String, usize>,
}

struct RunningSlot {
    running: Arc<Mutex<Running>>,
    caller: String,
    ended: Arc<OnceLock<Instant>>,
}

impl Drop for RunningSlot {
    fn drop(&mut self) {
        let _ = self.ended.set(Instant::now());
        let mut running = lock(&self.running);
        running.total = running.total.saturating_sub(1);
        if let Some(count) = running.by_caller.get_mut(&self.caller) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                running.by_caller.remove(&self.caller);
            }
        }
    }
}

/// A running task's place in the cap; the task holds it until its work, not only its future, ends.
pub(super) struct TaskSlot {
    _slot: RunningSlot,
}

impl std::fmt::Debug for TaskSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TaskSlot")
    }
}

#[derive(Default)]
pub(super) struct TaskHub {
    manager: TaskManager,
    owners: Mutex<HashMap<String, Owner>>,
    running: Arc<Mutex<Running>>,
}

impl std::fmt::Debug for TaskHub {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TaskHub")
            .field("owners", &lock(&self.owners).len())
            .field("running", &lock(&self.running).total)
            .finish()
    }
}

impl TaskHub {
    pub(super) fn start<F>(
        &self,
        caller: Option<&str>,
        ttl: Duration,
        is_keyed: bool,
        work: F,
    ) -> Result<Task, Error>
    where
        F: FnOnce(TaskContext, TaskSlot) -> TaskFuture,
    {
        let ttl = ttl.max(TASK_TTL);
        let now = Instant::now();
        let mut owners = lock(&self.owners);
        owners.retain(|_, owner| owner.is_kept(now));
        let ended = Arc::new(OnceLock::new());
        let slot = TaskSlot {
            _slot: self.take_slot(caller, Arc::clone(&ended))?,
        };
        check_kept(&owners, caller, now)?;
        let options = TaskOptions::new()
            .with_ttl_ms(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX))
            .with_poll_interval_ms(TASK_POLL_INTERVAL_MS);
        let task = self
            .manager
            .spawn(options, move |context| work(context, slot));
        owners.insert(
            task.task_id.clone(),
            Owner {
                caller: caller.map(str::to_owned),
                is_keyed,
                created: now,
                ttl,
                ended,
            },
        );
        drop(owners);
        tracing::info!(task = %task.task_id, ttl_secs = ttl.as_secs(), "task started");
        Ok(task)
    }

    fn take_slot(
        &self,
        caller: Option<&str>,
        ended: Arc<OnceLock<Instant>>,
    ) -> Result<RunningSlot, Error> {
        let key = caller.unwrap_or_default().to_owned();
        let mut running = lock(&self.running);
        let own = running.by_caller.get(&key).copied().unwrap_or_default();
        let message = if running.total >= MAX_RUNNING_TASKS {
            Some(format!(
                "{MAX_RUNNING_TASKS} tasks are already running on this server"
            ))
        } else if own >= MAX_RUNNING_TASKS_PER_CALLER {
            Some(format!(
                "this caller already runs {MAX_RUNNING_TASKS_PER_CALLER} tasks"
            ))
        } else {
            None
        };
        if let Some(message) = message {
            return Err(Error::Busy {
                message,
                remedy: if own > 0 {
                    OWN_RUNNING_REMEDY
                } else {
                    OTHERS_RUNNING_REMEDY
                },
                retry_after_secs: RUNNING_RETRY_SECS,
            });
        }
        running.total = running.total.saturating_add(1);
        let count = running.by_caller.entry(key.clone()).or_default();
        *count = count.saturating_add(1);
        drop(running);
        Ok(RunningSlot {
            running: Arc::clone(&self.running),
            caller: key,
            ended,
        })
    }

    pub(super) fn get(
        &self,
        caller: Option<&str>,
        task_id: &str,
    ) -> Result<DetailedTask, McpError> {
        self.inspect(caller, task_id)
            .map(|(detailed, _)| with_ownserp_failure(detailed))
            .map_err(|error| mcp_error(&error))
    }

    pub(super) fn snapshot(
        &self,
        caller: Option<&str>,
        task_id: &str,
    ) -> Result<TaskSnapshot, Error> {
        self.inspect(caller, task_id)
            .map(|(detailed, _)| snapshot_of(detailed))
    }

    pub(super) fn cancel_for(
        &self,
        caller: Option<&str>,
        task_id: &str,
    ) -> Result<(CancelEffect, TaskSnapshot), Error> {
        let effect = self.cancel_effect(caller, task_id)?;
        Ok((effect, self.snapshot(caller, task_id)?))
    }

    fn inspect(
        &self,
        caller: Option<&str>,
        task_id: &str,
    ) -> Result<(DetailedTask, TaskDecision), Error> {
        let known = lock(&self.owners)
            .get(task_id)
            .map(|owner| (owner.caller.clone(), owner.is_keyed));
        let detailed = known
            .as_ref()
            .and_then(|_| self.manager.get_task(task_id).ok());
        if known.is_some() && detailed.is_none() {
            lock(&self.owners).remove(task_id);
        }
        let (owner, is_keyed) = known.unwrap_or((None, false));
        let decision = decide(TaskFacts {
            stage: detailed
                .as_ref()
                .map(|task| TaskStage::from_status(task.status())),
            owner: owner.as_deref(),
            reader: caller,
            is_keyed,
        });
        match detailed {
            Some(mut detailed) if decision.code.is_none() => {
                detailed.task.poll_interval_ms = decision.wait.map(whole_millis);
                Ok((detailed, decision))
            }
            _ => Err(unknown_task(task_id)),
        }
    }

    fn cancel_effect(&self, caller: Option<&str>, task_id: &str) -> Result<CancelEffect, Error> {
        let (_, decision) = self.inspect(caller, task_id)?;
        if !decision.actions.contains(&TaskAction::Cancel) {
            return Ok(CancelEffect::AlreadyEnded);
        }
        tracing::info!(task = %task_id, "task cancel requested");
        if self.manager.cancel_task(task_id).is_err() {
            lock(&self.owners).remove(task_id);
            return Err(unknown_task(task_id));
        }
        Ok(CancelEffect::WasWorking)
    }

    pub(super) fn update(
        &self,
        caller: Option<&str>,
        task_id: &str,
        input_responses: impl IntoIterator<Item = (String, serde_json::Value)>,
    ) -> Result<(), McpError> {
        self.check_owner(caller, task_id)?;
        self.manager
            .update_task(task_id, input_responses)
            .map_err(|_| self.forget(task_id))
    }

    pub(super) fn cancel(&self, caller: Option<&str>, task_id: &str) -> Result<(), McpError> {
        self.cancel_effect(caller, task_id)
            .map(|_| ())
            .map_err(|error| mcp_error(&error))
    }

    #[cfg(test)]
    pub(super) fn keep_full(&self, caller: Option<&str>) {
        let mut owners = lock(&self.owners);
        for index in 0..MAX_KEPT_TASKS_PER_CALLER {
            owners.insert(
                format!("kept-{index}"),
                Owner {
                    caller: caller.map(str::to_owned),
                    is_keyed: false,
                    created: Instant::now(),
                    ttl: TASK_TTL,
                    ended: Arc::default(),
                },
            );
        }
    }

    pub(super) fn running_count(&self) -> usize {
        lock(&self.running).total
    }

    pub(super) fn kept_count(&self) -> usize {
        let now = Instant::now();
        lock(&self.owners)
            .values()
            .filter(|owner| owner.is_kept(now))
            .count()
    }

    fn forget(&self, task_id: &str) -> McpError {
        lock(&self.owners).remove(task_id);
        mcp_error(&unknown_task(task_id))
    }

    fn check_owner(&self, caller: Option<&str>, task_id: &str) -> Result<(), McpError> {
        let visible = lock(&self.owners)
            .get(task_id)
            .is_some_and(|owner| owner.caller.as_deref() == caller);
        if visible {
            Ok(())
        } else {
            Err(mcp_error(&unknown_task(task_id)))
        }
    }
}

fn check_kept(
    owners: &HashMap<String, Owner>,
    caller: Option<&str>,
    now: Instant,
) -> Result<(), Error> {
    let mut kept = owners
        .values()
        .filter(|owner| owner.caller.as_deref() == caller && owner.is_kept(now));
    let mut count = 0_usize;
    let mut soonest: Option<Instant> = None;
    for owner in kept.by_ref() {
        count = count.saturating_add(1);
        let expires = owner.expires_at();
        soonest = Some(soonest.map_or(expires, |held| held.min(expires)));
    }
    if count < MAX_KEPT_TASKS_PER_CALLER {
        return Ok(());
    }
    Err(Error::Busy {
        message: format!(
            "this caller holds {MAX_KEPT_TASKS_PER_CALLER} tasks, running or finished, that the server still keeps"
        ),
        remedy: KEPT_REMEDY,
        retry_after_secs: soonest.map_or(1, |moment| {
            whole_seconds_up(moment.saturating_duration_since(now))
        }),
    })
}

fn unknown_task(task_id: &str) -> Error {
    let echoed: String = task_id
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_ECHOED_ID_CHARS)
        .collect();
    Error::Refused {
        code: code::BAD_REQUEST,
        message: format!("No task has the id {echoed}"),
        remedy: UNKNOWN_TASK_REMEDY,
    }
}

fn whole_millis(wait: Duration) -> u64 {
    u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
}

fn mcp_error(error: &Error) -> McpError {
    McpError::invalid_params(error.to_string(), Some(error.to_json()))
}

fn failure_of(error: &JsonObject) -> Error {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message.starts_with(EXPIRED_TASK_PREFIX) {
        Error::DeadlineExceeded
    } else {
        Error::Refused {
            code: code::INTERNAL_ERROR,
            message: FAILED_TASK_MESSAGE.to_owned(),
            remedy: FAILED_TASK_REMEDY,
        }
    }
}

fn has_ownserp_code(error: &JsonObject) -> bool {
    error
        .get("data")
        .and_then(|data| data.get("code"))
        .and_then(Value::as_str)
        .is_some_and(|found| code::ALL.contains(&found))
}

fn with_ownserp_failure(detailed: DetailedTask) -> DetailedTask {
    let DetailedTask { task, payload, .. } = detailed;
    let payload = match payload {
        TaskPayload::Failed { error } if !has_ownserp_code(&error) => {
            let failure = failure_of(&error);
            let mapped = McpError::internal_error(failure.to_string(), Some(failure.to_json()));
            match serde_json::to_value(mapped) {
                Ok(Value::Object(object)) => TaskPayload::Failed { error: object },
                _ => TaskPayload::Failed { error },
            }
        }
        other => other,
    };
    DetailedTask::new(task, payload)
}

fn completed_outcome(result: JsonObject) -> TaskOutcome {
    match serde_json::from_value::<CallToolResult>(Value::Object(result)) {
        Ok(call_result) => TaskOutcome::Result(call_result),
        Err(source) => TaskOutcome::Failed(Error::Json {
            context: "reading a finished task's result",
            source,
        }),
    }
}

fn snapshot_of(detailed: DetailedTask) -> TaskSnapshot {
    let DetailedTask { task, payload, .. } = detailed;
    let outcome = match payload {
        TaskPayload::Completed { result } => Some(completed_outcome(result)),
        TaskPayload::Failed { error } => Some(TaskOutcome::Failed(failure_of(&error))),
        _ => None,
    };
    TaskSnapshot {
        task_id: task.task_id,
        status: TaskStage::from_status(task.status),
        status_message: task.status_message,
        created_at: task.created_at,
        last_updated_at: task.last_updated_at,
        ttl_ms: task.ttl_ms,
        poll_interval_ms: task.poll_interval_ms,
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::{CallToolResult, TaskStatus};
    use rmcp::task_manager::TaskExit;

    use super::*;

    fn finished_work() -> impl FnOnce(TaskContext, TaskSlot) -> TaskFuture {
        |_, _| Box::pin(async { Ok(CallToolResult::success(Vec::new())) })
    }

    fn waiting_work() -> impl FnOnce(TaskContext, TaskSlot) -> TaskFuture {
        |context, slot| {
            Box::pin(async move {
                let _held = slot;
                context.cancelled().await;
                Err(TaskExit::Cancelled)
            })
        }
    }

    async fn settled(hub: &TaskHub, caller: Option<&str>, id: &str) -> TaskStatus {
        for _ in 0..500 {
            let detailed = hub.get(caller, id).expect("known task");
            if !matches!(detailed.task.status, TaskStatus::Working) {
                return detailed.task.status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the task did not settle");
    }

    #[test]
    fn the_task_tools_come_from_the_registry() {
        let derived: std::collections::BTreeSet<&str> = specs::SPECS
            .iter()
            .filter(|spec| spec.runs_as_task)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            derived,
            std::collections::BTreeSet::from(["batch", "research", "resolve", "scrape"])
        );
        assert!(!is_task_tool("unknown"));
    }

    #[test]
    fn the_slow_tools_run_as_tasks_and_the_quick_ones_do_not() {
        for tool in ["batch", "scrape", "resolve", "research"] {
            assert!(is_task_tool(tool), "{tool}");
        }
        for tool in ["search", "news", "usage", "status", "locations"] {
            assert!(!is_task_tool(tool), "{tool}");
        }
    }

    #[tokio::test]
    async fn a_created_task_carries_its_keep_time_and_poll_interval_and_completes() {
        let hub = TaskHub::default();
        let task = hub
            .start(Some("reader"), TASK_TTL, false, finished_work())
            .expect("started");
        assert!(!task.task_id.is_empty());
        assert_eq!(task.ttl_ms, Some(3_600_000));
        assert_eq!(task.poll_interval_ms, Some(2_000));
        assert_eq!(
            settled(&hub, Some("reader"), &task.task_id).await,
            TaskStatus::Completed
        );
    }

    #[tokio::test]
    async fn a_task_keeps_at_least_its_tools_deadline() {
        let hub = TaskHub::default();
        let long = hub
            .start(
                Some("reader"),
                Duration::from_secs(7_300),
                false,
                finished_work(),
            )
            .expect("started");
        assert_eq!(long.ttl_ms, Some(7_300_000));
        let short = hub
            .start(
                Some("reader"),
                Duration::from_secs(5),
                false,
                finished_work(),
            )
            .expect("started");
        assert_eq!(short.ttl_ms, Some(3_600_000));
        assert!(hub.kept_count() >= 2);
    }

    #[tokio::test]
    async fn another_caller_cannot_read_update_or_cancel_the_task() {
        let hub = TaskHub::default();
        let task = hub
            .start(Some("reader"), TASK_TTL, false, waiting_work())
            .expect("started");
        for other in [Some("writer"), None] {
            let read = hub.get(other, &task.task_id).expect_err("foreign read");
            assert!(read.message.contains("No task has the id"), "{read:?}");
            assert!(hub.cancel(other, &task.task_id).is_err());
            assert!(hub.update(other, &task.task_id, Vec::new()).is_err());
        }
        assert!(hub.get(Some("reader"), &task.task_id).is_ok());
        hub.cancel(Some("reader"), &task.task_id)
            .expect("own cancel");
        assert_eq!(
            settled(&hub, Some("reader"), &task.task_id).await,
            TaskStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn a_task_without_an_owner_is_open_only_to_a_caller_without_an_identity() {
        let hub = TaskHub::default();
        let task = hub
            .start(None, TASK_TTL, false, waiting_work())
            .expect("started");
        assert!(hub.get(Some("anyone"), &task.task_id).is_err());
        assert!(hub.cancel(Some("anyone"), &task.task_id).is_err());
        assert!(
            hub.update(Some("anyone"), &task.task_id, Vec::new())
                .is_err()
        );
        assert!(hub.get(None, &task.task_id).is_ok());
        hub.cancel(None, &task.task_id).expect("own cancel");
        assert_eq!(
            settled(&hub, None, &task.task_id).await,
            TaskStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn a_named_caller_gets_the_same_answer_for_an_owner_less_task_as_for_an_unknown_id() {
        let hub = TaskHub::default();
        let task = hub
            .start(None, TASK_TTL, false, finished_work())
            .expect("started");
        let unknown_id = "no-such-task";
        let hidden = hub
            .get(Some("anyone"), &task.task_id)
            .expect_err("hidden task");
        let unknown = hub
            .get(Some("anyone"), unknown_id)
            .expect_err("unknown task");
        assert_eq!(hidden.code, unknown.code);
        assert_eq!(
            hidden.message.replace(&task.task_id, "<id>"),
            unknown.message.replace(unknown_id, "<id>")
        );
        let hidden_data = hidden.data.expect("hidden data");
        let unknown_data = unknown.data.expect("unknown data");
        assert_eq!(hidden_data["code"], unknown_data["code"]);
        assert_eq!(hidden_data["remedy"], unknown_data["remedy"]);
        assert_eq!(hidden_data["isRetryable"], unknown_data["isRetryable"]);
        let cancel = hub
            .cancel(Some("anyone"), &task.task_id)
            .expect_err("hidden cancel");
        assert_eq!(cancel.code, unknown.code);
    }

    #[tokio::test]
    async fn an_unknown_id_is_invalid_params_with_a_clean_short_echo_and_a_remedy() {
        let hub = TaskHub::default();
        let noisy = format!("bad\nid{}", "x".repeat(200));
        let error = hub.get(None, &noisy).expect_err("unknown");
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(!error.message.contains('\n'));
        assert!(error.message.len() < 100, "{}", error.message.len());
        let data = error.data.expect("data");
        assert_eq!(data["code"], "ownserp.bad_request");
        assert!(
            data["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("usage"))
        );
    }

    #[tokio::test]
    async fn one_caller_is_held_to_its_cap_and_a_slot_frees_when_a_task_ends() {
        let hub = TaskHub::default();
        let mut ids = Vec::new();
        for _ in 0..MAX_RUNNING_TASKS_PER_CALLER {
            ids.push(
                hub.start(Some("reader"), TASK_TTL, false, waiting_work())
                    .expect("under the cap")
                    .task_id,
            );
        }
        let refused = hub
            .start(Some("reader"), TASK_TTL, false, finished_work())
            .expect_err("over the caller cap");
        assert_eq!(refused.code(), "ownserp.busy");
        assert!(refused.is_retryable());
        assert!(refused.to_string().contains("this caller"), "{refused}");
        assert!(refused.remedy().contains("tasks/cancel"));
        assert_eq!(refused.retry_after_secs(), Some(2));
        assert!(
            hub.start(Some("writer"), TASK_TTL, false, finished_work())
                .is_ok()
        );
        hub.cancel(Some("reader"), &ids[0]).expect("cancel");
        let mut has_started = false;
        for _ in 0..200 {
            if hub
                .start(Some("reader"), TASK_TTL, false, finished_work())
                .is_ok()
            {
                has_started = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(has_started, "a slot frees once the task ends");
        for id in &ids {
            let _ = hub.cancel(Some("reader"), id);
        }
    }

    #[tokio::test]
    async fn a_caller_is_refused_its_seventeenth_running_task_while_another_still_starts() {
        assert_eq!(MAX_RUNNING_TASKS_PER_CALLER, 16);
        let hub = TaskHub::default();
        let mut ids = Vec::new();
        for _ in 0..16 {
            ids.push(
                hub.start(Some("greedy"), TASK_TTL, false, waiting_work())
                    .expect("under the caller cap")
                    .task_id,
            );
        }
        let refused = hub
            .start(Some("greedy"), TASK_TTL, false, waiting_work())
            .expect_err("the seventeenth task");
        assert_eq!(refused.code(), "ownserp.busy");
        assert!(
            refused
                .to_string()
                .contains("this caller already runs 16 tasks"),
            "{refused}"
        );
        let other = hub
            .start(Some("patient"), TASK_TTL, false, waiting_work())
            .expect("another caller still starts one");
        let _ = hub.cancel(Some("patient"), &other.task_id);
        for id in &ids {
            let _ = hub.cancel(Some("greedy"), id);
        }
    }

    #[tokio::test]
    async fn the_server_wide_cap_refuses_every_caller_when_every_slot_is_taken() {
        let hub = TaskHub::default();
        let mut ids = Vec::new();
        for index in 0..MAX_RUNNING_TASKS {
            let caller = format!("caller-{}", index % 4);
            let task = hub
                .start(Some(&caller), TASK_TTL, false, waiting_work())
                .expect("under both caps");
            ids.push((caller, task.task_id));
        }
        let refused = hub
            .start(Some("latecomer"), TASK_TTL, false, finished_work())
            .expect_err("over the server cap");
        assert_eq!(refused.code(), "ownserp.busy");
        assert!(refused.to_string().contains("on this server"), "{refused}");
        assert!(
            !refused.remedy().contains("tasks/cancel"),
            "{}",
            refused.remedy()
        );
        for (caller, id) in &ids {
            let _ = hub.cancel(Some(caller), id);
        }
    }

    #[tokio::test]
    async fn a_caller_that_keeps_too_many_tasks_is_refused() {
        let hub = TaskHub::default();
        {
            let mut owners = lock(&hub.owners);
            for index in 0..MAX_KEPT_TASKS_PER_CALLER {
                owners.insert(
                    format!("kept-{index}"),
                    Owner {
                        caller: Some("reader".to_owned()),
                        is_keyed: false,
                        created: Instant::now(),
                        ttl: TASK_TTL,
                        ended: Arc::default(),
                    },
                );
            }
        }
        let refused = hub
            .start(Some("reader"), TASK_TTL, false, finished_work())
            .expect_err("over the kept cap");
        assert_eq!(refused.code(), "ownserp.busy");
        assert!(refused.to_string().contains("still keeps"), "{refused}");
        let wait = refused.retry_after_secs().expect("a real wait");
        assert!((7_190..=7_200).contains(&wait), "{wait}");
        assert!(
            !refused.remedy().contains("tasks/get"),
            "{}",
            refused.remedy()
        );
        assert!(
            hub.start(Some("writer"), TASK_TTL, false, finished_work())
                .is_ok()
        );
        assert!(is_kept_refusal(&refused));
        let running = Error::Busy {
            message: String::new(),
            remedy: OWN_RUNNING_REMEDY,
            retry_after_secs: 2,
        };
        assert!(!is_kept_refusal(&running));
    }

    #[test]
    fn every_task_class_has_a_next_step() {
        let unknown = decide(TaskFacts {
            stage: None,
            owner: None,
            reader: None,
            is_keyed: false,
        });
        assert_eq!(unknown.code, Some("ownserp.bad_request"));
        assert!(!unknown.actions.is_empty());
        assert!(!unknown.actions.contains(&TaskAction::Cancel));
        for stage in TaskStage::ALL {
            for owner in [None, Some("a")] {
                for reader in [None, Some("a"), Some("b")] {
                    for is_keyed in [true, false] {
                        let decision = decide(TaskFacts {
                            stage: Some(stage),
                            owner,
                            reader,
                            is_keyed,
                        });
                        let class = format!("{stage:?} {owner:?} {reader:?} {is_keyed}");
                        let actions = decision.actions;
                        assert!(!actions.is_empty() || decision.wait.is_some(), "{class}");
                        assert!(is_bounded(decision.wait), "{class}");
                        if owner == reader {
                            assert_eq!(decision.code, None, "{class}");
                        } else {
                            assert_eq!(decision, unknown, "{class}");
                        }
                        let offers_cancel = owner == reader && stage == TaskStage::Working;
                        assert_eq!(
                            actions.contains(&TaskAction::Cancel),
                            offers_cancel,
                            "{class}"
                        );
                        let ended = matches!(stage, TaskStage::Failed | TaskStage::Cancelled);
                        if owner == reader && ended {
                            assert!(actions.contains(&TaskAction::CallUsage), "{class}");
                            let resends = actions.contains(&TaskAction::ResendWithSameKey);
                            assert_eq!(resends, is_keyed, "{class}");
                        }
                    }
                }
            }
        }
        assert_eq!(
            TaskStage::ALL.map(TaskStage::as_str),
            ["working", "completed", "failed", "cancelled"]
        );
    }

    fn is_bounded(wait: Option<Duration>) -> bool {
        match wait {
            Some(wait) => wait > Duration::ZERO && wait <= TASK_TTL,
            None => true,
        }
    }

    #[test]
    fn a_failed_payload_without_an_ownserp_code_maps_to_an_ownserp_error() {
        let expired = serde_json::json!({
            "code": -32_603,
            "message": "task expired: TTL elapsed before completion"
        });
        let expired = expired.as_object().expect("object");
        assert_eq!(failure_of(expired).code(), "ownserp.deadline_exceeded");
        let panicked = serde_json::json!({"code": -32_603, "message": "task operation panicked"});
        let panicked = failure_of(panicked.as_object().expect("object"));
        assert_eq!(panicked.code(), "ownserp.internal_error");
        assert!(panicked.remedy().contains("usage"));
        let task = Task::new("t-1", TaskStatus::Failed, "now", "now");
        let mapped = with_ownserp_failure(DetailedTask::new(
            task.clone(),
            TaskPayload::Failed {
                error: expired.clone(),
            },
        ));
        let TaskPayload::Failed { error } = mapped.payload else {
            panic!("still failed: {:?}", mapped.payload);
        };
        assert_eq!(error["code"], -32_603);
        assert_eq!(error["data"]["code"], "ownserp.deadline_exceeded");
        assert!(
            error["data"]["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("usage")),
            "{error:?}"
        );
        let coded = serde_json::json!({"code": -32_603, "data": {"code": "ownserp.busy"}});
        let coded = coded.as_object().expect("object").clone();
        let kept = with_ownserp_failure(DetailedTask::new(
            task,
            TaskPayload::Failed {
                error: coded.clone(),
            },
        ));
        assert_eq!(kept.payload, TaskPayload::Failed { error: coded });
    }

    #[tokio::test]
    async fn a_task_whose_work_panics_reads_as_an_ownserp_internal_error() {
        let hub = TaskHub::default();
        let task = hub
            .start(Some("reader"), TASK_TTL, false, |_, _| {
                Box::pin(async { panic!("the work broke") })
            })
            .expect("started");
        assert_eq!(
            settled(&hub, Some("reader"), &task.task_id).await,
            TaskStatus::Failed
        );
        let detailed = hub.get(Some("reader"), &task.task_id).expect("known");
        let TaskPayload::Failed { error } = detailed.payload else {
            panic!("failed: {:?}", detailed.payload);
        };
        assert_eq!(error["data"]["code"], "ownserp.internal_error", "{error:?}");
        assert_eq!(detailed.task.poll_interval_ms, None);
        let snapshot = hub
            .snapshot(Some("reader"), &task.task_id)
            .expect("snapshot");
        assert_eq!(snapshot.status, TaskStage::Failed);
        let Some(TaskOutcome::Failed(failure)) = snapshot.outcome else {
            panic!("a failure outcome: {:?}", snapshot.outcome);
        };
        assert_eq!(failure.code(), "ownserp.internal_error");
        assert_eq!(failure.remedy(), FAILED_TASK_REMEDY);
    }

    #[tokio::test]
    async fn a_snapshot_and_a_cancel_answer_only_the_owner() {
        let hub = TaskHub::default();
        let working = hub
            .start(Some("reader"), TASK_TTL, true, waiting_work())
            .expect("started");
        let snapshot = hub
            .snapshot(Some("reader"), &working.task_id)
            .expect("own task");
        assert_eq!(snapshot.task_id, working.task_id);
        assert_eq!(snapshot.status, TaskStage::Working);
        assert_eq!(snapshot.poll_interval_ms, Some(2_000));
        assert_eq!(snapshot.ttl_ms, Some(3_600_000));
        assert!(snapshot.outcome.is_none());
        let hidden = hub
            .snapshot(Some("writer"), &working.task_id)
            .expect_err("foreign task");
        let missing = hub
            .snapshot(Some("writer"), "no-such-task")
            .expect_err("unknown");
        assert_eq!(hidden.code(), "ownserp.bad_request");
        assert_eq!(hidden.remedy(), UNKNOWN_TASK_REMEDY);
        let shape = |error: &Error, id: &str| error.to_json().to_string().replace(id, "<id>");
        assert_eq!(
            shape(&hidden, &working.task_id),
            shape(&missing, "no-such-task")
        );
        assert!(hub.cancel_for(Some("writer"), &working.task_id).is_err());
        assert!(hub.cancel_for(None, &working.task_id).is_err());
        let (effect, _) = hub
            .cancel_for(Some("reader"), &working.task_id)
            .expect("own cancel");
        assert_eq!(effect, CancelEffect::WasWorking);
        assert_eq!(
            settled(&hub, Some("reader"), &working.task_id).await,
            TaskStatus::Cancelled
        );
        let (effect, ended) = hub
            .cancel_for(Some("reader"), &working.task_id)
            .expect("ended task");
        assert_eq!(effect, CancelEffect::AlreadyEnded);
        assert_eq!(ended.status, TaskStage::Cancelled);
        assert!(ended.outcome.is_none());
        assert_eq!(ended.poll_interval_ms, None);
    }
}
