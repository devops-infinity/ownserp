use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rmcp::ErrorData as McpError;
use rmcp::model::{DetailedTask, Task};
use rmcp::task_manager::{TaskContext, TaskFuture, TaskManager, TaskOptions};
use serde_json::json;

use super::lock;
use crate::error::{Error, code};

pub(super) const TASK_TOOLS: [&str; 4] = ["batch", "scrape", "resolve", "research"];
pub(super) const TASK_TTL: Duration = Duration::from_secs(3_600);
const TASK_POLL_INTERVAL_MS: u64 = 2_000;
const RUNNING_RETRY_SECS: u64 = TASK_POLL_INTERVAL_MS / 1_000;
const MAX_RUNNING_TASKS: usize = 64;
const MAX_RUNNING_TASKS_PER_CALLER: usize = 32;
const MAX_KEPT_TASKS_PER_CALLER: usize = 512;
const MAX_ECHOED_ID_CHARS: usize = 64;
const OWN_RUNNING_REMEDY: &str = "Too many tasks are running. Wait the seconds in retryAfterSecs for one to finish, or cancel one of yours with tasks/cancel, then call again. The refused call was not sent and nothing was billed.";
const OTHERS_RUNNING_REMEDY: &str = "The server already runs as many tasks as it allows, none of them yours. Wait the seconds in retryAfterSecs and call again. The refused call was not sent and nothing was billed.";
const KEPT_REMEDY: &str = "The server keeps each finished task for 1 hour after it ends, and that place frees when the soonest one expires. Wait the seconds in retryAfterSecs and call again. The refused call was not sent and nothing was billed.";
const UNKNOWN_TASK_REMEDY: &str = "Start the call again. The server keeps a finished task for 1 hour, forgets every task when it restarts, and lets only the caller that started a task read it. Call usage first: the ledger shows whether the earlier call was billed.";

pub(super) fn is_task_tool(name: &str) -> bool {
    TASK_TOOLS.contains(&name)
}

#[derive(Debug)]
struct Owner {
    caller: Option<String>,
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

fn seconds_until(moment: Instant, now: Instant) -> u64 {
    let wait = moment.saturating_duration_since(now);
    wait.as_secs()
        .saturating_add(u64::from(wait.subsec_nanos() > 0))
        .max(1)
}

impl TaskHub {
    pub(super) fn start<F>(
        &self,
        caller: Option<&str>,
        ttl: Duration,
        work: F,
    ) -> Result<Task, Error>
    where
        F: FnOnce(TaskContext, TaskSlot) -> TaskFuture,
    {
        let ttl = ttl.max(TASK_TTL);
        let now = Instant::now();
        let mut owners = lock(&self.owners);
        owners.retain(|_, owner| owner.is_kept(now));
        check_kept(&owners, caller, now)?;
        let ended = Arc::new(OnceLock::new());
        let slot = TaskSlot {
            _slot: self.take_slot(caller, Arc::clone(&ended))?,
        };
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
        self.check_owner(caller, task_id)?;
        self.manager
            .get_task(task_id)
            .map_err(|_| self.forget(task_id))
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
        self.check_owner(caller, task_id)?;
        tracing::info!(task = %task_id, "task cancel requested");
        self.manager
            .cancel_task(task_id)
            .map_err(|_| self.forget(task_id))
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
        unknown_task(task_id)
    }

    fn check_owner(&self, caller: Option<&str>, task_id: &str) -> Result<(), McpError> {
        let visible = lock(&self.owners).get(task_id).is_some_and(|owner| {
            owner
                .caller
                .as_deref()
                .is_none_or(|owner_name| Some(owner_name) == caller)
        });
        if visible {
            Ok(())
        } else {
            Err(unknown_task(task_id))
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
        retry_after_secs: soonest.map_or(1, |moment| seconds_until(moment, now)),
    })
}

fn unknown_task(task_id: &str) -> McpError {
    let echoed: String = task_id
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_ECHOED_ID_CHARS)
        .collect();
    McpError::invalid_params(
        format!("No task has the id {echoed}"),
        Some(json!({
            "code": code::BAD_REQUEST,
            "message": format!("No task has the id {echoed}"),
            "remedy": UNKNOWN_TASK_REMEDY,
            "isRetryable": false,
        })),
    )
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
            .start(Some("reader"), TASK_TTL, finished_work())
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
            .start(Some("reader"), Duration::from_secs(7_300), finished_work())
            .expect("started");
        assert_eq!(long.ttl_ms, Some(7_300_000));
        let short = hub
            .start(Some("reader"), Duration::from_secs(5), finished_work())
            .expect("started");
        assert_eq!(short.ttl_ms, Some(3_600_000));
        assert!(hub.kept_count() >= 2);
    }

    #[tokio::test]
    async fn another_caller_cannot_read_update_or_cancel_the_task() {
        let hub = TaskHub::default();
        let task = hub
            .start(Some("reader"), TASK_TTL, waiting_work())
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
    async fn a_task_without_an_owner_is_open_to_every_caller() {
        let hub = TaskHub::default();
        let task = hub.start(None, TASK_TTL, finished_work()).expect("started");
        assert!(hub.get(Some("anyone"), &task.task_id).is_ok());
        assert!(hub.get(None, &task.task_id).is_ok());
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
                hub.start(Some("reader"), TASK_TTL, waiting_work())
                    .expect("under the cap")
                    .task_id,
            );
        }
        let refused = hub
            .start(Some("reader"), TASK_TTL, finished_work())
            .expect_err("over the caller cap");
        assert_eq!(refused.code(), "ownserp.busy");
        assert!(refused.is_retryable());
        assert!(refused.to_string().contains("this caller"), "{refused}");
        assert!(refused.remedy().contains("tasks/cancel"));
        assert_eq!(refused.retry_after_secs(), Some(2));
        assert!(hub.start(Some("writer"), TASK_TTL, finished_work()).is_ok());
        hub.cancel(Some("reader"), &ids[0]).expect("cancel");
        let mut has_started = false;
        for _ in 0..200 {
            if hub.start(Some("reader"), TASK_TTL, finished_work()).is_ok() {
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
    async fn the_server_wide_cap_refuses_every_caller_when_every_slot_is_taken() {
        let hub = TaskHub::default();
        let mut ids = Vec::new();
        for index in 0..MAX_RUNNING_TASKS {
            let caller = format!("caller-{}", index % 4);
            let task = hub
                .start(Some(&caller), TASK_TTL, waiting_work())
                .expect("under both caps");
            ids.push((caller, task.task_id));
        }
        let refused = hub
            .start(Some("latecomer"), TASK_TTL, finished_work())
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
                        created: Instant::now(),
                        ttl: TASK_TTL,
                        ended: Arc::default(),
                    },
                );
            }
        }
        let refused = hub
            .start(Some("reader"), TASK_TTL, finished_work())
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
        assert!(hub.start(Some("writer"), TASK_TTL, finished_work()).is_ok());
    }
}
