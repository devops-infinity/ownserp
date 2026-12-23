#![expect(
    deprecated,
    reason = "a client on 2025-11-25 hears of a problem at once only through log messages"
)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use rmcp::RoleServer;
use rmcp::model::{
    CallToolResult, LoggingLevel, LoggingMessageNotificationParam, ServerNotification,
    ToolListChangedNotification,
};
use rmcp::service::Peer;
use serde_json::{Value, json};

use super::{APP_NAME, OwnserpHandler, is_cancelled};
use crate::audit::{CallIdentity, Surface};
use crate::response;
use crate::sync::lock;
use crate::tools::specs::USAGE_TOOL;
use crate::tools::{self, ToolContext};
use crate::work_states::{self, Listener, Problem, ProblemLevel, Sessions};

const SEND_WAIT: Duration = Duration::from_secs(1);
const MOST_ROUNDS: usize = 64;

/// The client of a stdio session, and what each caller heard of the problems.
#[derive(Debug, Default)]
pub(super) struct Audience {
    told: Sessions,
    messaged: Sessions,
    client: Mutex<Option<Peer<RoleServer>>>,
    least_level: AtomicU8,
    listed_tools: Mutex<Option<Vec<String>>>,
}

const fn weight(level: LoggingLevel) -> u8 {
    match level {
        LoggingLevel::Debug => 0,
        LoggingLevel::Info => 1,
        LoggingLevel::Notice => 2,
        LoggingLevel::Warning => 3,
        LoggingLevel::Error => 4,
        LoggingLevel::Critical => 5,
        LoggingLevel::Alert => 6,
        LoggingLevel::Emergency => 7,
    }
}

const fn logging_level(level: ProblemLevel) -> LoggingLevel {
    match level {
        ProblemLevel::DataLost | ProblemLevel::Damaged => LoggingLevel::Critical,
        ProblemLevel::Failed => LoggingLevel::Error,
        ProblemLevel::Reduced => LoggingLevel::Warning,
        ProblemLevel::Recovered => LoggingLevel::Notice,
    }
}

impl Audience {
    /// A client opened a session, which has heard nothing yet.
    pub(super) fn begin(&self, caller: Option<&str>) {
        self.told.begin(caller);
        self.messaged.begin(caller);
    }

    /// Keeps the client that takes messages at any time, which only a stdio session has.
    pub(super) fn follow(&self, client: Peer<RoleServer>) {
        *lock(&self.client) = Some(client);
    }

    pub(super) fn set_least_level(&self, level: LoggingLevel) {
        self.least_level.store(weight(level), Ordering::Relaxed);
    }

    fn client(&self) -> Option<Peer<RoleServer>> {
        let mut client = lock(&self.client);
        if client.as_ref().is_some_and(Peer::is_transport_closed) {
            *client = None;
        }
        client.clone()
    }
}

async fn send_problem(client: &Peer<RoleServer>, problem: &Problem, least_weight: u8) {
    let level = logging_level(problem.level);
    if weight(level) < least_weight {
        return;
    }
    let message = LoggingMessageNotificationParam::new(level, json!(problem)).with_logger(APP_NAME);
    let sent = tokio::time::timeout(SEND_WAIT, client.notify_logging_message(message)).await;
    if !matches!(sent, Ok(Ok(()))) {
        tracing::debug!("a problem was not sent as a log message; the next answer tells it");
    }
}

impl OwnserpHandler {
    /// Sends the client what is new since the last look: the problems, and that the tools changed.
    pub(super) async fn send_news(&self) {
        let Some(client) = self.audience.client() else {
            return;
        };
        let least = self.audience.least_level.load(Ordering::Relaxed);
        self.send_problems(&client, None, least).await;
        let names: Vec<String> = self
            .tools()
            .iter()
            .map(|tool| tool.name.to_string())
            .collect();
        let has_changed = {
            let mut listed = lock(&self.audience.listed_tools);
            let has_changed = listed.as_ref().is_some_and(|before| *before != names);
            *listed = Some(names);
            has_changed
        };
        if has_changed {
            let changed = ServerNotification::ToolListChangedNotification(
                ToolListChangedNotification::default(),
            );
            if !matches!(
                tokio::time::timeout(SEND_WAIT, client.send_notification(changed)).await,
                Ok(Ok(()))
            ) {
                tracing::debug!("the client was not told that the tools changed");
            }
        }
    }

    /// Sends one client the problems that this caller was not sent yet.
    pub(super) async fn send_problems(
        &self,
        client: &Peer<RoleServer>,
        caller: Option<&str>,
        least_weight: u8,
    ) {
        let handler = self.clone();
        let caller = caller.map(str::to_owned);
        let unsent = tokio::task::spawn_blocking(move || {
            let may_call = handler.may_call_for(caller.as_deref());
            let context = handler.context();
            let ledger_dir = context.settings.ledger_dir();
            handler
                .audience
                .messaged
                .take_messages(ledger_dir, caller.as_deref(), &may_call)
        });
        for problem in unsent.await.unwrap_or_default() {
            send_problem(client, &problem, least_weight).await;
        }
    }

    pub(super) async fn send_problems_of_call(
        &self,
        client: &Peer<RoleServer>,
        caller: Option<&str>,
        level: LoggingLevel,
    ) {
        self.send_problems(client, caller, weight(level)).await;
    }

    fn listener_of(&self, identity: &CallIdentity) -> Listener {
        if identity.surface() == Surface::Cli {
            Listener::Shell
        } else {
            Listener::Session(self.audience.told.clone())
        }
    }

    /// The problems for this answer: what the caller has not heard yet, and what every answer says while it lasts.
    pub(super) fn problems_for_answer(
        &self,
        identity: &CallIdentity,
        lists_all: bool,
    ) -> Vec<Problem> {
        let context = self.context();
        tools::note_conditions(&context);
        let ledger_dir = context.settings.ledger_dir();
        let may_call = self.may_call_for(identity.caller());
        let listener = self.listener_of(identity);
        let mut news = listener.take_news(ledger_dir, identity.caller(), &may_call);
        if lists_all {
            let mut all = Vec::new();
            for _ in 0..MOST_ROUNDS {
                if news.is_empty() {
                    break;
                }
                all.append(&mut news);
                news = listener.take_news(ledger_dir, identity.caller(), &may_call);
            }
            return all;
        }
        self.with_lasting(&context, news, &may_call)
    }

    /// Adds what every answer says while it lasts: rows that wait in memory, and settings that cannot be used.
    fn with_lasting(
        &self,
        context: &ToolContext,
        mut news: Vec<Problem>,
        may_call: &dyn Fn(&str) -> bool,
    ) -> Vec<Problem> {
        let ledger_dir = context.settings.ledger_dir();
        let mut lasting = Vec::new();
        if !context.ledger.healthy() {
            lasting.push(work_states::LEDGER_UNWRITTEN.code());
        }
        if self.live.is_closed() {
            lasting.push(work_states::SETTINGS_UNUSABLE.code());
        }
        for code in lasting {
            if news.iter().all(|problem| problem.code != code)
                && let Some(problem) = work_states::open_problem(ledger_dir, code, may_call)
            {
                news.push(problem);
            }
        }
        news
    }

    fn problems_to_repeat(&self, identity: &CallIdentity) -> Vec<Problem> {
        let context = self.context();
        tools::note_conditions(&context);
        let may_call = self.may_call_for(identity.caller());
        let ledger_dir = context.settings.ledger_dir();
        let news = self
            .audience
            .told
            .peek_news(ledger_dir, identity.caller(), &may_call);
        self.with_lasting(&context, news, &may_call)
    }

    /// Adds the problems to an answer or an error that goes to its caller now.
    pub(super) async fn with_problems(
        &self,
        identity: &CallIdentity,
        name: &str,
        call_result: CallToolResult,
    ) -> CallToolResult {
        let can_carry = call_result
            .structured_content
            .as_ref()
            .is_some_and(Value::is_object);
        // Nobody waits for the answer of a cancelled call, so its problems wait for the next one.
        let is_unread = is_cancelled(&call_result) && identity.surface() != Surface::Cli;
        if !can_carry || is_unread {
            return call_result;
        }
        let handler = self.clone();
        let identity = identity.clone();
        let lists_all = name == USAGE_TOOL && call_result.is_error != Some(true);
        let problems =
            tokio::task::spawn_blocking(move || handler.problems_for_answer(&identity, lists_all))
                .await;
        match problems {
            Ok(news) if lists_all => with_unlisted(call_result, news),
            problems => added(call_result, problems),
        }
    }

    /// The same for the answer of a task, which perhaps nobody asks for, so an answer tells them again.
    pub(super) async fn with_problems_unmarked(
        &self,
        identity: &CallIdentity,
        name: &str,
        call_result: CallToolResult,
    ) -> CallToolResult {
        if name == USAGE_TOOL {
            return call_result;
        }
        let handler = self.clone();
        let identity = identity.clone();
        let problems = tokio::task::spawn_blocking(move || handler.problems_to_repeat(&identity));
        added(call_result, problems.await)
    }
}

/// Adds to an answer that lists the open problems what it does not say: one that came up since then, and what is over.
fn with_unlisted(call_result: CallToolResult, news: Vec<Problem>) -> CallToolResult {
    let (open, over): (Vec<Problem>, Vec<Problem>) =
        news.into_iter().partition(|problem| problem.is_open);
    let body = call_result.structured_content.as_ref();
    let listed: Vec<Problem> = body
        .and_then(|body| body.get("problems"))
        .and_then(|listed| serde_json::from_value(listed.clone()).ok())
        .unwrap_or_default();
    let is_listed = |problem: &Problem| {
        listed
            .iter()
            .any(|known| known.code == problem.code && known.place == problem.place)
    };
    let unlisted: Vec<Problem> = open
        .into_iter()
        .filter(|problem| !is_listed(problem))
        .collect();
    let told = response::with_problems(call_result, &unlisted);
    response::with_problem_lines(told, &over)
}

fn added(
    call_result: CallToolResult,
    problems: std::result::Result<Vec<Problem>, tokio::task::JoinError>,
) -> CallToolResult {
    match problems {
        Ok(problems) => response::with_problems(call_result, &problems),
        Err(error) => {
            tracing::warn!(%error, "the task that reads the problem list failed");
            call_result
        }
    }
}
