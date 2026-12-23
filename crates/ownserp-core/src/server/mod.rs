mod broken_start;
mod delivery;
mod http;
mod identity;
mod instructions;
mod live_serving;
mod openapi;
mod problem_news;
mod program_file;
mod rest;
mod rest_arguments;
mod rest_negotiation;
mod rest_problem;
pub(crate) mod run_once;
mod run_once_files;
pub(crate) mod signals;
mod skills;
mod start_fault;
mod stdio;
mod tasks;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod told_tests;

pub use http::{serve_http, serve_http_on};
pub use program_file::{program_file, watch_program_file};
pub use start_fault::StartFault;
pub use stdio::{serve_io, serve_stdio};

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
    CompleteRequestParams, CompleteResult, CreateTaskResult, CustomRequest, CustomResult,
    DiscoverResult, ErrorCode, GetPromptRequestParams, GetPromptResponse, GetSkillRequestParams,
    GetSkillResult, GetTaskParams, GetTaskResult, Implementation, InitializeRequestParams,
    ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListSkillsResult,
    ListToolsResult, Notification, PaginatedRequestParams, ProgressNotificationParam,
    ProgressToken, ProtocolVersion, ReadResourceDirectoryRequestParams,
    ReadResourceDirectoryResult, ReadResourceRequestParams, ReadResourceResponse,
    ServerCapabilities, ServerConfig, ServerNotification, Tool, UpdateTaskParams,
};
use rmcp::service::RequestContext;
use rmcp::task_manager::{TaskContext, TaskExit, TaskFuture};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Map, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::audit::{self, AuditEntry, CallIdentity, Surface};
use crate::caller_policy::{self, CallerPolicy};
use crate::config::Settings;
use crate::error::{CREDITS_AT_RISK, Error, MAY_BE_BILLED, RUNNING_TOOL_CALL, Result};
use crate::response::{rewrite_body, with_fitted_note};
use crate::sync::lock;
use crate::tools::progress::{Progress, ProgressSink};
use crate::tools::{self, ToolContext};
use crate::work_states::{self, CallEnd, PaidCall, opening_problems};
use crate::{APP_NAME, VERSION};

use delivery::Delivery;
use identity::{echo_trace, identity_of};
use instructions::{instructions, server_icon};
use live_serving::LiveServing;
use tasks::{CancelEffect, TaskSnapshot};

const CACHE_TTL_MS: u64 = 60_000;
const CANCELLED_CALL_GRACE: Duration = Duration::from_secs(2);
const PROGRESS_FLUSH_GRACE: Duration = Duration::from_secs(2);
const PROGRESS_BACKLOG: usize = 128;
const CALL_DRAIN_WAIT: Duration = Duration::from_secs(3);
const KEYED_DRAIN_CAP: Duration = Duration::from_secs(300);
const SECOND_STOP_NOTICE: &str =
    "a second stop signal: running calls are cancelled and the ledger is written";
const DISPATCH_SETTLE: Duration = Duration::from_millis(100);
const TASK_TTL_MARGIN: Duration = Duration::from_secs(60);
const MAX_ECHOED_METHOD_CHARS: usize = 64;
const MAX_KEYED_CALLS: usize = http::MAX_CONCURRENT_REQUESTS;
const BUSY_REMEDY: &str = "Retry after one second.";

const PROTOCOL_VERSIONS: &[ProtocolVersion] =
    &[ProtocolVersion::V_2026_07_28, ProtocolVersion::V_2025_11_25];
const SERVED_METHODS: [&str; 17] = [
    "completion/complete",
    "initialize",
    "ping",
    "prompts/get",
    "prompts/list",
    "resources/directory/read",
    "resources/list",
    "resources/read",
    "resources/templates/list",
    "server/discover",
    "skills/get",
    "skills/list",
    "tasks/cancel",
    "tasks/get",
    "tasks/update",
    "tools/call",
    "tools/list",
];

/// Call counters for the metrics route.
#[derive(Debug, Default)]
pub struct Metrics {
    calls: AtomicU64,
    errors: AtomicU64,
    running_calls: AtomicI64,
    progress_dropped: AtomicU64,
    per_tool: Mutex<BTreeMap<String, u64>>,
}

#[derive(Debug)]
pub(crate) struct CallGuard {
    metrics: Arc<Metrics>,
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        self.metrics.running_calls.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Metrics {
    pub(crate) fn begin_call(self: &Arc<Self>) -> CallGuard {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.running_calls.fetch_add(1, Ordering::Relaxed);
        CallGuard {
            metrics: Arc::clone(self),
        }
    }

    pub(crate) fn count_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn count_tool_call(&self, tool: &str) {
        let mut counts = lock(&self.per_tool);
        let count = counts.entry(tool.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Total calls, failed calls, and calls in flight.
    pub fn snapshot(&self) -> (u64, u64, i64) {
        (
            self.calls.load(Ordering::Relaxed),
            self.errors.load(Ordering::Relaxed),
            self.running_calls.load(Ordering::Relaxed),
        )
    }

    pub(crate) fn per_tool(&self) -> BTreeMap<String, u64> {
        lock(&self.per_tool).clone()
    }

    pub(crate) fn count_dropped_progress(&self) {
        self.progress_dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dropped_progress(&self) -> u64 {
        self.progress_dropped.load(Ordering::Relaxed)
    }
}

/// MCP server handler that lists the tools and runs each call.
#[derive(Clone)]
pub struct OwnserpHandler {
    live: Arc<LiveServing>,
    metrics: Arc<Metrics>,
    shutdown: CancellationToken,
    client_gone: CancellationToken,
    call_deadline: Option<Duration>,
    tasks: Arc<tasks::TaskHub>,
    callers: Arc<CallerPolicy>,
    calls: TaskTracker,
    keyed_running: TaskTracker,
    audience: Arc<problem_news::Audience>,
    keyed_calls: Arc<Semaphore>,
    #[cfg(test)]
    deadline_cap: Option<Duration>,
}

impl OwnserpHandler {
    /// Builds a handler from the settings; each call is limited by its tool's own deadline.
    pub fn new(settings: Settings) -> Result<Self> {
        Self::with_deadline(settings, None)
    }

    pub(crate) fn with_deadline(
        settings: Settings,
        call_deadline: Option<Duration>,
    ) -> Result<Self> {
        let tools = tools::definitions(&settings)?;
        Ok(Self::assemble(
            ToolContext::new(settings)?,
            tools,
            call_deadline,
        ))
    }

    pub(crate) async fn start(settings: Settings, call_deadline: Duration) -> Result<Self> {
        let start = move || {
            let tools = tools::definitions(&settings)?;
            let context = ToolContext::for_server(settings)?;
            work_states::make_own_mark(context.settings.ledger_dir());
            let handler = Self::assemble(context, tools, Some(call_deadline));
            tools::note_conditions(&handler.context());
            Ok(handler)
        };
        tokio::task::spawn_blocking(start)
            .await
            .map_err(|error| Error::Io {
                context: "starting the server",
                source: std::io::Error::other(error),
            })?
    }

    pub(crate) async fn flush_ledger(&self) {
        self.drain_calls().await;
        let ledger = self.context().ledger.clone();
        match tokio::task::spawn_blocking(move || ledger.flush()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "queued ledger rows could not be written at shutdown");
            }
            Err(error) => {
                tracing::warn!(%error, "the ledger flush task failed at shutdown");
            }
        }
    }

    /// Stops the calls without a run-once key, and waits for the keyed ones up to their own deadlines.
    pub(crate) async fn finish_keyed_calls(&self) {
        // A request read just before the end of the input starts its call on the next turns of the runtime.
        tokio::time::sleep(DISPATCH_SETTLE).await;
        self.client_gone.cancel();
        self.keyed_running.close();
        if self.keyed_running.is_empty() {
            return;
        }
        tracing::info!(
            running = self.keyed_running.len(),
            "the client is gone; waiting for the calls with a runOnceKey, so their answers are stored"
        );
        if tokio::time::timeout(KEYED_DRAIN_CAP, self.keyed_running.wait())
            .await
            .is_err()
        {
            tracing::warn!(
                cap_secs = KEYED_DRAIN_CAP.as_secs(),
                "calls with a runOnceKey still ran at the end of the wait and are cancelled"
            );
        }
    }

    async fn drain_calls(&self) {
        self.shutdown.cancel();
        self.calls.close();
        if tokio::time::timeout(CALL_DRAIN_WAIT, self.calls.wait())
            .await
            .is_err()
        {
            tracing::warn!(
                running = self.calls.len(),
                "tool calls were still running when the ledger was flushed at shutdown"
            );
        }
    }

    pub(crate) fn task_counts(&self) -> (usize, usize) {
        (self.tasks.running_count(), self.tasks.kept_count())
    }

    async fn task_snapshot(&self, caller: Option<&str>, task_id: &str) -> Result<TaskSnapshot> {
        self.tasks.snapshot(caller, task_id)
    }

    async fn cancel_task_for(
        &self,
        caller: Option<&str>,
        task_id: &str,
    ) -> Result<(CancelEffect, TaskSnapshot)> {
        self.tasks.cancel_for(caller, task_id)
    }

    #[doc(hidden)]
    pub fn from_context(context: ToolContext, call_deadline: Option<Duration>) -> Result<Self> {
        let tools = tools::definitions(&context.settings)?;
        Ok(Self::assemble(context, tools, call_deadline))
    }

    fn assemble(context: ToolContext, tools: Vec<Tool>, call_deadline: Option<Duration>) -> Self {
        let shutdown = CancellationToken::new();
        Self {
            live: Arc::new(LiveServing::new(context, tools)),
            metrics: Arc::new(Metrics::default()),
            client_gone: shutdown.child_token(),
            shutdown,
            call_deadline,
            tasks: Arc::default(),
            callers: Arc::default(),
            calls: TaskTracker::new(),
            keyed_running: TaskTracker::new(),
            audience: Arc::default(),
            keyed_calls: Arc::new(Semaphore::new(MAX_KEYED_CALLS)),
            #[cfg(test)]
            deadline_cap: None,
        }
    }

    /// Keeps the paid tools closed until the settings can be used.
    pub(crate) fn with_start_fault(self, fault: StartFault) -> Self {
        self.live.close(fault);
        self
    }

    pub(crate) fn with_callers(mut self, callers: CallerPolicy) -> Self {
        self.callers = Arc::new(callers);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_deadline_cap(mut self, cap: Duration) -> Self {
        self.deadline_cap = Some(cap);
        self
    }

    fn floored_deadline(&self, name: &str) -> Option<Duration> {
        let own = tools::specs::find(name).map(|spec| spec.call_deadline(&self.context().settings));
        match (own, self.call_deadline) {
            (Some(own), Some(floor)) => Some(own.max(floor)),
            (own, floor) => own.or(floor),
        }
    }

    #[cfg(not(test))]
    pub(in crate::server) fn deadline_for(&self, name: &str) -> Option<Duration> {
        self.floored_deadline(name)
    }

    #[cfg(test)]
    pub(in crate::server) fn deadline_for(&self, name: &str) -> Option<Duration> {
        match (self.floored_deadline(name), self.deadline_cap) {
            (Some(deadline), Some(cap)) => Some(deadline.min(cap)),
            (deadline, _) => deadline,
        }
    }

    fn running_for(&self, name: &str) -> Duration {
        self.deadline_for(name).map_or(tasks::TASK_TTL, |deadline| {
            deadline
                .saturating_add(CANCELLED_CALL_GRACE)
                .saturating_add(TASK_TTL_MARGIN)
        })
    }

    fn refusal(&self, name: &str) -> Option<Error> {
        if self.tools().iter().any(|tool| tool.name == name) {
            return None;
        }
        let context = self.context();
        let settings = &context.settings;
        let switch = tools::specs::find(name)
            .and_then(|spec| settings.disabled_by(spec.name, tools::specs::switch(spec)));
        Some(match switch {
            Some(switch) => Error::ToolDisabled {
                name: crate::text::tool_label(name),
                switch,
            },
            None => Error::UnknownTool {
                name: crate::text::tool_label(name),
            },
        })
    }

    pub(crate) fn context(&self) -> Arc<ToolContext> {
        self.live.current().context
    }

    /// Tools this handler serves now; an edit of the profile can change them.
    pub fn tools(&self) -> Arc<Vec<Tool>> {
        self.live.current().tools
    }

    pub(crate) fn tools_for(&self, caller: Option<&str>) -> Vec<Tool> {
        let allowed = self.callers.tools_of(caller);
        self.tools()
            .iter()
            .filter(|tool| {
                allowed
                    .as_ref()
                    .is_none_or(|names| names.iter().any(|name| tool.name == name.as_str()))
            })
            .cloned()
            .collect()
    }

    fn may_call_for(&self, caller: Option<&str>) -> impl Fn(&str) -> bool + use<> {
        let allowed: Vec<String> = self
            .tools_for(caller)
            .iter()
            .map(|tool| tool.name.to_string())
            .collect();
        move |tool: &str| allowed.iter().any(|name| name == tool)
    }

    #[expect(
        deprecated,
        reason = "clients on 2025-11-25 take log messages only from a server that declares them"
    )]
    fn info_for(&self, caller: Option<&str>) -> ServerConfig {
        let mut server_config = ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_logging()
                .enable_resources()
                .enable_prompts()
                .enable_completions()
                .enable_tasks()
                .enable_skills_with_directory_read()
                .build(),
        );
        server_config.protocol_version = ProtocolVersion::LATEST;
        server_config.server_info = Implementation::new(APP_NAME, VERSION)
            .with_title("OwnSERP")
            .with_description("Serper.dev search tools for MCP clients, with credit accounting")
            .with_website_url("https://github.com/devops-infinity/ownserp")
            .with_icons(vec![server_icon()]);
        let may_call = self.may_call_for(caller);
        let context = self.context();
        let usual = instructions(&context.settings, &may_call);
        let opening = opening_problems(context.settings.ledger_dir(), caller, &may_call);
        server_config.instructions = Some(match opening {
            Some(problems) => format!("{problems}\n{usual}"),
            None => usual,
        });
        server_config
    }

    #[cfg(test)]
    fn get_info_text(&self) -> String {
        self.info_for(None).instructions.expect("instructions")
    }

    /// Shared call counters.
    pub fn metrics(&self) -> Arc<Metrics> {
        Arc::clone(&self.metrics)
    }

    pub(crate) fn cancellation_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }
}

impl std::fmt::Debug for OwnserpHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("OwnserpHandler");
        debug
            .field("context", &self.context())
            .field("tools", &self.tools().len())
            .field("metrics", &self.metrics)
            .field("shutdown", &self.shutdown)
            .field("client_gone", &self.client_gone)
            .field("call_deadline", &self.call_deadline)
            .field("tasks", &self.tasks)
            .field("callers", &self.callers)
            .field("calls", &self.calls.len())
            .field("keyed_slots", &self.keyed_calls.available_permits());
        #[cfg(test)]
        debug.field("deadline_cap", &self.deadline_cap);
        debug.finish()
    }
}

impl ServerHandler for OwnserpHandler {
    fn get_info(&self) -> ServerConfig {
        self.info_for(None)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ServerConfig, McpError> {
        context.peer.set_peer_info(request.clone());
        let mut server_config = self.negotiate_initialize(&request)?;
        let identity = identity_of(&context);
        self.audience.begin(identity.caller());
        if identity.surface() == Surface::Stdio {
            self.audience.follow(context.peer.clone());
        }
        server_config.instructions = self.info_for(identity.caller()).instructions;
        Ok(server_config)
    }

    #[expect(
        deprecated,
        reason = "clients on 2025-11-25 choose the level of the log messages with it"
    )]
    async fn set_level(
        &self,
        request: rmcp::model::SetLevelRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<(), McpError> {
        if identity_of(&context).surface() == Surface::Stdio {
            self.audience.set_least_level(request.level);
        }
        Ok(())
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(PROTOCOL_VERSIONS)
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CustomResult, McpError> {
        Err(custom_request_error(&request.method))
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<DiscoverResult, McpError> {
        let identity = identity_of(&context);
        self.audience.begin(identity.caller());
        let server_config = self.info_for(identity.caller());
        Ok(
            DiscoverResult::from_server_info(PROTOCOL_VERSIONS.to_vec(), server_config)
                .with_ttl_ms(CACHE_TTL_MS),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        let identity = identity_of(&context);
        Ok(
            ListToolsResult::with_all_items(self.tools_for(identity.caller()))
                .with_ttl_ms(CACHE_TTL_MS)
                .with_cache_scope(CacheScope::Private),
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, McpError> {
        Ok(
            ListResourcesResult::with_all_items(crate::skill::skill_resources())
                .with_ttl_ms(CACHE_TTL_MS)
                .with_cache_scope(CacheScope::Private),
        )
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, McpError> {
        crate::skill::read_skill_resource(&request.uri)
            .map(|read_result| {
                read_result
                    .with_ttl_ms(CACHE_TTL_MS)
                    .with_cache_scope(CacheScope::Private)
                    .into()
            })
            .map_err(|error| McpError::resource_not_found(error.message, error.data))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(Vec::new())
            .with_ttl_ms(CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Private))
    }

    async fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListSkillsResult, McpError> {
        Ok(ListSkillsResult::with_all_items(skills::skills())
            .with_ttl_ms(CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Private))
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetSkillResult, McpError> {
        let Some(skill) = skills::skill_at(&request.uri) else {
            return Err(McpError::invalid_params(
                format!(
                    "no skill is served at {}; the only skill is {}",
                    skills::echoed_uri(&request.uri),
                    crate::skill::SKILL_URI
                ),
                None,
            ));
        };
        Ok(GetSkillResult::new(skill)
            .with_ttl_ms(CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Private))
    }

    async fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceDirectoryResult, McpError> {
        let Some(children) = skills::directory_children(&request.uri) else {
            return Err(McpError::invalid_params(
                format!(
                    "{} is not a directory resource of this server",
                    skills::echoed_uri(&request.uri)
                ),
                None,
            ));
        };
        Ok(ReadResourceDirectoryResult::with_all_items(children)
            .with_ttl_ms(CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Private))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools().iter().find(|tool| tool.name == name).cloned()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        let CallToolRequestParams {
            name, arguments, ..
        } = request;
        let identity = identity_of(&context);
        let span_id = identity.trace().map(|_| crate::trace::new_span_id());
        if let Some(error) = self.refusal(&name) {
            let refused = CallToolResult::structured_error(error.to_json());
            let told = self.with_problems(&identity, &name, refused).await;
            let body = told.structured_content.unwrap_or_default();
            record_call(
                &identity,
                &name,
                arguments.as_ref(),
                error.code(),
                Instant::now(),
                span_id.as_deref(),
            );
            let message = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown tool")
                .to_owned();
            return Err(McpError::invalid_params(message, Some(body)));
        }
        let name = name.into_owned();
        let (name, arguments) = if tasks::is_task_tool(&name) && client_declared_tasks(&context) {
            let started = self
                .start_task(identity.clone(), name, arguments, span_id.clone())
                .await;
            match started {
                TaskStart::Answered(response) => return Ok(*response),
                TaskStart::RunNow { name, arguments } => (name, arguments),
            }
        } else {
            (name, arguments)
        };
        let (progress, forwarder) = progress_for(&context, &self.metrics);
        let call_result = self
            .invoke_call(
                identity.clone(),
                name,
                arguments,
                &context.ct,
                progress,
                span_id.clone(),
            )
            .await;
        if let Some(mut forwarder) = forwarder
            && tokio::time::timeout(PROGRESS_FLUSH_GRACE, &mut forwarder)
                .await
                .is_err()
        {
            forwarder.abort();
        }
        if let Some(level) = context.meta.log_level() {
            self.send_problems_of_call(&context.peer, identity.caller(), level)
                .await;
        }
        Ok(echo_trace(&identity, span_id.as_deref(), call_result).into())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, McpError> {
        let may_call = self.may_call_for(identity_of(&context).caller());
        Ok(
            ListPromptsResult::with_all_items(crate::prompts::list_for(&may_call))
                .with_ttl_ms(CACHE_TTL_MS)
                .with_cache_scope(CacheScope::Private),
        )
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, McpError> {
        let may_call = self.may_call_for(identity_of(&context).caller());
        crate::prompts::get_for(&request.name, request.arguments.as_ref(), &may_call)
            .map(Into::into)
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CompleteResult, McpError> {
        Ok(CompleteResult::new(crate::prompts::complete(
            &request.r#ref,
            &request.argument,
        )))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<GetTaskResult, McpError> {
        self.tasks
            .get(identity_of(&context).caller(), &request.task_id)
            .map(GetTaskResult::new)
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<(), McpError> {
        self.tasks.update(
            identity_of(&context).caller(),
            &request.task_id,
            request.input_responses,
        )
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<(), McpError> {
        self.tasks
            .cancel(identity_of(&context).caller(), &request.task_id)
    }
}

impl OwnserpHandler {
    /// Runs a tool call with no caller identity and returns the MCP result.
    pub async fn invoke(
        &self,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        cancellation: &CancellationToken,
    ) -> CallToolResult {
        self.invoke_with(&CallIdentity::default(), name, arguments, cancellation)
            .await
    }

    /// Runs a tool call and writes an audit record for the caller.
    pub async fn invoke_with(
        &self,
        identity: &CallIdentity,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        cancellation: &CancellationToken,
    ) -> CallToolResult {
        let span_id = identity.trace().map(|_| crate::trace::new_span_id());
        let call_result = self
            .invoke_recorded(
                identity,
                name,
                arguments,
                cancellation,
                Progress::silent(),
                span_id.as_deref(),
            )
            .await;
        self.with_problems(identity, name, call_result).await
    }

    /// Runs a tool call as `invoke_with` does, and reports each finished part of it to `sink`.
    pub async fn invoke_reporting(
        &self,
        identity: &CallIdentity,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        cancellation: &CancellationToken,
        sink: ProgressSink,
    ) -> CallToolResult {
        let span_id = identity.trace().map(|_| crate::trace::new_span_id());
        let call_result = self
            .invoke_recorded(
                identity,
                name,
                arguments,
                cancellation,
                Progress::reporting_to(sink),
                span_id.as_deref(),
            )
            .await;
        self.with_problems(identity, name, call_result).await
    }

    async fn invoke_recorded(
        &self,
        identity: &CallIdentity,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
        span_id: Option<&str>,
    ) -> CallToolResult {
        match self.screen(identity, name, arguments, span_id).await {
            Screened::Run(ticket) => {
                self.run_screened(
                    identity,
                    name,
                    arguments,
                    cancellation,
                    progress,
                    span_id,
                    ticket,
                )
                .await
            }
            Screened::Answered(call_result) => call_result,
        }
    }

    async fn screen(
        &self,
        identity: &CallIdentity,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        span_id: Option<&str>,
    ) -> Screened {
        let started = Instant::now();
        if let Some(error) = self.closed_tool(name).await {
            record_call(identity, name, arguments, error.code(), started, span_id);
            let refused = self.refused_result(identity.caller(), name, arguments, &error);
            return Screened::Answered(refused);
        }
        if let Some(error) = self.callers.tool_refusal(identity.caller(), name) {
            self.callers.note_refusal(&error);
            record_call(identity, name, arguments, error.code(), started, span_id);
            let refused = self.refused_result(identity.caller(), name, arguments, &error);
            return Screened::Answered(refused);
        }
        let claimed = self
            .claim_run_once(identity.caller(), name, arguments)
            .await;
        match claimed {
            Ok(RunOnce::Run(ticket)) => Screened::Run(ticket),
            Ok(RunOnce::Replay(call_result)) => {
                record_call(identity, name, arguments, "replayed", started, span_id);
                Screened::Answered(call_result)
            }
            Err(error) => {
                let refused = self.refused_result(identity.caller(), name, arguments, &error);
                record_call(identity, name, arguments, error.code(), started, span_id);
                Screened::Answered(refused)
            }
        }
    }

    async fn run_screened(
        &self,
        identity: &CallIdentity,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
        span_id: Option<&str>,
        mut ticket: Option<run_once::Ticket>,
    ) -> CallToolResult {
        let started = Instant::now();
        let call_result = match self.admit_caller(identity, name, started) {
            Err(error) => self.refused_result(identity.caller(), name, arguments, &error),
            Ok(()) => {
                if let Some(ticket) = ticket.as_mut() {
                    ticket.start();
                }
                let run = self.run_tool(identity, name, arguments, cancellation, progress);
                let call_result = audit::on_surface(identity.surface(), run).await;
                self.callable_next_calls(identity.caller(), name, call_result)
            }
        };
        let call_result = match ticket {
            Some(ticket) => self.settle_run_once(ticket, call_result).await,
            None => call_result,
        };
        record_call(
            identity,
            name,
            arguments,
            &audit::outcome_of(&call_result),
            started,
            span_id,
        );
        call_result
    }

    async fn closed_tool(&self, name: &str) -> Option<Error> {
        if !self.live.is_closed() {
            return None;
        }
        let live = Arc::clone(&self.live);
        let tool = name.to_owned();
        tokio::task::spawn_blocking(move || live.closed_tool(&tool))
            .await
            .unwrap_or_else(|error| {
                Some(Error::Io {
                    context: "reading the settings again",
                    source: std::io::Error::other(error),
                })
            })
    }

    /// Stores the answer for a repeat, and says so in the answer when it could not be stored.
    async fn settle_run_once(
        &self,
        ticket: run_once::Ticket,
        call_result: CallToolResult,
    ) -> CallToolResult {
        let store = self.live.current().run_once;
        let answer = call_result.clone();
        let settled = tokio::task::spawn_blocking(move || store.settle(ticket, &answer)).await;
        let is_stored = settled.unwrap_or_else(|error| {
            tracing::warn!(%error, "the task that stores a run-once answer failed");
            false
        });
        if is_stored || call_result.is_error == Some(true) {
            call_result
        } else {
            with_fitted_note(call_result, &run_once::not_stored_note())
        }
    }

    async fn claim_run_once(
        &self,
        caller: Option<&str>,
        name: &str,
        arguments: Option<&Map<String, Value>>,
    ) -> Result<RunOnce> {
        let Some(key) = run_once::key_of(arguments)?.filter(|_| is_paid(name)) else {
            return Ok(RunOnce::Run(None));
        };
        let running_for = self.running_for(name);
        let store = self.live.current().run_once;
        let (caller, name, key, arguments) = (
            caller.map(str::to_owned),
            name.to_owned(),
            key.to_owned(),
            arguments.cloned(),
        );
        let claimed = tokio::task::spawn_blocking(move || {
            store.claim(
                caller.as_deref(),
                &name,
                &key,
                arguments.as_ref(),
                SystemTime::now(),
                running_for,
            )
        })
        .await
        .map_err(|error| Error::Io {
            context: "claiming a run-once key",
            source: std::io::Error::other(error),
        })??;
        Ok(match claimed {
            run_once::Claim::Run(ticket) => RunOnce::Run(Some(ticket)),
            run_once::Claim::Replay(call_result) => {
                let context = self.context();
                let session = context.ledger.committed_credits();
                let settings = &context.settings;
                let usd =
                    crate::cost::usd_for_credits(session, settings.pack(), settings.usd_per_1k());
                RunOnce::Replay(run_once::with_session_cost(call_result, session, usd))
            }
        })
    }

    pub(crate) async fn invoke_detached(
        &self,
        identity: CallIdentity,
        name: String,
        arguments: Option<Map<String, Value>>,
        cancellation: &CancellationToken,
    ) -> CallToolResult {
        let span_id = identity.trace().map(|_| crate::trace::new_span_id());
        self.invoke_call(
            identity,
            name,
            arguments,
            cancellation,
            Progress::silent(),
            span_id,
        )
        .await
    }

    async fn invoke_call(
        &self,
        identity: CallIdentity,
        name: String,
        arguments: Option<Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
        span_id: Option<String>,
    ) -> CallToolResult {
        let (caller, tool) = (identity.clone(), name.clone());
        let answered = self.answer_call(identity, name, arguments, cancellation, progress, span_id);
        let call_result = answered.await;
        self.with_problems(&caller, &tool, call_result).await
    }

    async fn answer_call(
        &self,
        identity: CallIdentity,
        name: String,
        arguments: Option<Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
        span_id: Option<String>,
    ) -> CallToolResult {
        let slot = match self.keyed_slot(&name, arguments.as_ref()) {
            Ok(Some(slot)) => slot,
            Ok(None) => {
                return self
                    .invoke_detached_with(
                        identity,
                        name,
                        arguments,
                        cancellation,
                        progress,
                        span_id,
                    )
                    .await;
            }
            Err(error) => {
                record_call(
                    &identity,
                    &name,
                    arguments.as_ref(),
                    error.code(),
                    Instant::now(),
                    span_id.as_deref(),
                );
                return self.refused_result(identity.caller(), &name, arguments.as_ref(), &error);
            }
        };
        let handler = self.clone();
        let survives_disconnect = self.shutdown.child_token();
        let ledger_dir = self.context().settings.ledger_dir().to_path_buf();
        let delivery = Delivery::new(ledger_dir, &name, identity.caller());
        let waiting = delivery.waiting();
        let client = cancellation.clone();
        let call_result = self
            .calls
            .spawn(async move {
                let _slot = slot;
                let call_result = handler
                    .invoke_detached_with(
                        identity,
                        name,
                        arguments,
                        &survives_disconnect,
                        progress,
                        span_id,
                    )
                    .await;
                let has_left = client.is_cancelled() || handler.client_gone.is_cancelled();
                delivery.end(&call_result, has_left);
                call_result
            })
            .await
            .unwrap_or_else(|_| CallToolResult::structured_error(Error::Cancelled.to_json()));
        waiting.hand_over();
        call_result
    }

    fn keyed_slot(
        &self,
        name: &str,
        arguments: Option<&Map<String, Value>>,
    ) -> Result<Option<OwnedSemaphorePermit>> {
        if !is_keyed(name, arguments) {
            return Ok(None);
        }
        Arc::clone(&self.keyed_calls)
            .try_acquire_owned()
            .map(Some)
            .map_err(|_| Error::Refused {
                code: crate::error::code::BUSY,
                message: format!("{MAX_KEYED_CALLS} calls with a runOnceKey already run"),
                remedy: BUSY_REMEDY,
            })
    }

    async fn invoke_detached_with(
        &self,
        identity: CallIdentity,
        name: String,
        arguments: Option<Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
        span_id: Option<String>,
    ) -> CallToolResult {
        self.invoke_detached_holding(
            identity,
            name,
            arguments,
            cancellation,
            progress,
            span_id,
            None,
        )
        .await
    }

    async fn invoke_detached_holding(
        &self,
        identity: CallIdentity,
        name: String,
        arguments: Option<Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
        span_id: Option<String>,
        hold: Option<TaskHold>,
    ) -> CallToolResult {
        let call_token = cancellation.child_token();
        let _cancel_when_dropped = call_token.clone().drop_guard();
        let handler = self.clone();
        let running = is_keyed(&name, arguments.as_ref()).then(|| self.keyed_running.token());
        let started = Instant::now();
        let audit = (
            identity.clone(),
            name.clone(),
            arguments.clone(),
            span_id.clone(),
        );
        let task = self.calls.spawn(async move {
            let _running = running;
            let Some(hold) = hold else {
                return handler
                    .invoke_recorded(
                        &identity,
                        &name,
                        arguments.as_ref(),
                        &call_token,
                        progress,
                        span_id.as_deref(),
                    )
                    .await;
            };
            let TaskHold {
                slot: _slot,
                ticket,
                keyed: _keyed,
            } = hold;
            handler
                .run_screened(
                    &identity,
                    &name,
                    arguments.as_ref(),
                    &call_token,
                    progress,
                    span_id.as_deref(),
                    ticket,
                )
                .await
        });
        let (identity, name, arguments, span_id) = audit;
        let error = match task.await {
            Ok(call_result) => return call_result,
            Err(error) if error.is_cancelled() => Error::Cancelled,
            Err(error) => Error::Io {
                context: RUNNING_TOOL_CALL,
                source: std::io::Error::other(error.to_string()),
            },
        };
        record_call(
            &identity,
            &name,
            arguments.as_ref(),
            error.code(),
            started,
            span_id.as_deref(),
        );
        CallToolResult::structured_error(tools::error_body(&name, arguments.as_ref(), &error))
    }

    fn refused_result(
        &self,
        caller: Option<&str>,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        error: &Error,
    ) -> CallToolResult {
        let refused = CallToolResult::structured_error(tools::error_body(name, arguments, error));
        self.callable_next_calls(caller, name, refused)
    }

    async fn refused_response(
        &self,
        identity: &CallIdentity,
        span_id: Option<&str>,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        error: &Error,
    ) -> CallToolResponse {
        record_call(
            identity,
            name,
            arguments,
            error.code(),
            Instant::now(),
            span_id,
        );
        let refused = self.refused_result(identity.caller(), name, arguments, error);
        let told = self.with_problems(identity, name, refused).await;
        echo_trace(identity, span_id, told).into()
    }

    fn callable_next_calls(
        &self,
        caller: Option<&str>,
        name: &str,
        call_result: CallToolResult,
    ) -> CallToolResult {
        if call_result.is_error != Some(true) {
            return call_result;
        }
        let Some(mut body) = call_result.structured_content.clone() else {
            return call_result;
        };
        let before = body.get("nextCalls").cloned();
        tools::drop_refused_calls(&mut body, name, |tool| {
            self.refusal(tool).is_none() && self.callers.tool_refusal(caller, tool).is_none()
        });
        if body.get("nextCalls") == before.as_ref() {
            return call_result;
        }
        CallToolResult::structured_error(body)
    }

    fn admit_caller(&self, identity: &CallIdentity, name: &str, now: Instant) -> Result<()> {
        let caller = identity.caller().filter(|_| self.refusal(name).is_none());
        self.callers.admit(caller, name, now)
    }

    async fn run_tool(
        &self,
        identity: &CallIdentity,
        name: &str,
        arguments: Option<&Map<String, Value>>,
        cancellation: &CancellationToken,
        progress: Progress,
    ) -> CallToolResult {
        if let Some(error) = self.refusal(name) {
            return CallToolResult::structured_error(error.to_json());
        }
        let guard = self.metrics.begin_call();
        self.metrics.count_tool_call(name);
        let context = self.context();
        let paid_call = PaidCall::new(context.settings.ledger_dir(), name, identity.caller());
        let call = tools::progress::reporting(
            progress,
            caller_policy::acting_for(
                &self.callers,
                identity.caller(),
                Arc::clone(&paid_call).scope(Box::pin(tools::call(
                    &context,
                    name,
                    arguments,
                    cancellation,
                ))),
            ),
        );
        let stop = if is_keyed(name, arguments) {
            &self.shutdown
        } else {
            &self.client_gone
        };
        let call_result = with_next_calls(
            name,
            arguments,
            run_call(call, cancellation, stop, self.deadline_for(name)).await,
        );
        let call_result = if call_result.is_error.unwrap_or(false) {
            self.metrics.count_error();
            with_credits_at_risk(call_result, paid_call.at_risk())
        } else {
            call_result
        };
        let end = self.end_of(identity, &call_result);
        let ended = tokio::task::spawn_blocking(move || paid_call.end(end)).await;
        if let Err(error) = ended {
            tracing::warn!(%error, "the task that ends the state of a paid call failed");
        }
        drop(guard);
        call_result
    }

    // The command line tells its user about a stop itself, so only a cut off server call waits for a notice.
    fn end_of(&self, identity: &CallIdentity, call_result: &CallToolResult) -> CallEnd {
        if !is_cancelled(call_result) || identity.surface() == Surface::Cli {
            CallEnd::Answered
        } else if self.shutdown.is_cancelled() {
            CallEnd::CutOff("the server stopped before its answer was ready,")
        } else {
            CallEnd::CutOff("it was cancelled, or its client left, before its answer was ready,")
        }
    }

    async fn start_task(
        &self,
        identity: CallIdentity,
        name: String,
        arguments: Option<Map<String, Value>>,
        span_id: Option<String>,
    ) -> TaskStart {
        if let Err(error) = tools::check_arguments(&name, arguments.as_ref()) {
            let started = Instant::now();
            record_call(
                &identity,
                &name,
                arguments.as_ref(),
                error.code(),
                started,
                span_id.as_deref(),
            );
            let refused = self.refused_result(identity.caller(), &name, arguments.as_ref(), &error);
            let told = self.with_problems(&identity, &name, refused).await;
            let answered = echo_trace(&identity, span_id.as_deref(), told);
            return TaskStart::Answered(Box::new(answered.into()));
        }
        let screened = self
            .screen(&identity, &name, arguments.as_ref(), span_id.as_deref())
            .await;
        let ticket = match screened {
            Screened::Run(ticket) => ticket,
            Screened::Answered(call_result) => {
                let told = self.with_problems(&identity, &name, call_result).await;
                let answered = echo_trace(&identity, span_id.as_deref(), told);
                return TaskStart::Answered(Box::new(answered.into()));
            }
        };
        let run = self
            .keyed_slot(&name, arguments.as_ref())
            .map(|keyed| TaskRun {
                identity: identity.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
                span_id: span_id.clone(),
                ticket,
                keyed,
            });
        match run.and_then(|run| self.start_run(run)) {
            Ok(task) => TaskStart::Answered(Box::new(CreateTaskResult::new(task).into())),
            Err(error) if tasks::is_kept_refusal(&error) => TaskStart::RunNow { name, arguments },
            Err(error) => {
                let refused = self.refused_response(
                    &identity,
                    span_id.as_deref(),
                    &name,
                    arguments.as_ref(),
                    &error,
                );
                let refused = refused.await;
                TaskStart::Answered(Box::new(refused))
            }
        }
    }

    fn start_run(&self, run: TaskRun) -> Result<rmcp::model::Task> {
        let ttl = self
            .deadline_for(&run.name)
            .map_or(tasks::TASK_TTL, |deadline| {
                deadline + CANCELLED_CALL_GRACE + TASK_TTL_MARGIN
            });
        let caller = run.identity.caller().map(str::to_owned);
        let has_key = run.ticket.is_some();
        let handler = self.clone();
        let work = move |task_context: TaskContext, slot: tasks::TaskSlot| -> TaskFuture {
            Box::pin(handler.run_task(run, task_context, slot))
        };
        self.tasks.start(caller.as_deref(), ttl, has_key, work)
    }

    async fn run_task(
        self,
        run: TaskRun,
        task_context: TaskContext,
        slot: tasks::TaskSlot,
    ) -> std::result::Result<CallToolResult, TaskExit> {
        let TaskRun {
            identity,
            name,
            arguments,
            span_id,
            ticket,
            keyed,
        } = run;
        let tool = name.clone();
        let cancellation = self.shutdown.child_token();
        let status = task_context.clone();
        let sink: ProgressSink = Arc::new(move |progress, total, message: &str| {
            let line = match total {
                Some(total) => format!("{progress} of {total}: {message}"),
                None => message.to_owned(),
            };
            status.set_status_message(line);
        });
        let hold = TaskHold {
            slot,
            ticket,
            keyed,
        };
        let call = self.invoke_detached_holding(
            identity.clone(),
            name,
            arguments,
            &cancellation,
            Progress::reporting_to(sink),
            span_id.clone(),
            Some(hold),
        );
        let mut call = std::pin::pin!(call);
        let call_result = tokio::select! {
            call_result = &mut call => call_result,
            () = task_context.cancelled() => {
                cancellation.cancel();
                match tokio::time::timeout(CANCELLED_CALL_GRACE, call.as_mut()).await {
                    Ok(call_result) if !is_cancelled(&call_result) => call_result,
                    _ => return Err(cancelled_task(&task_context)),
                }
            }
        };
        if is_cancelled(&call_result) && self.client_gone.is_cancelled() {
            return Err(cancelled_task(&task_context));
        }
        let told = self
            .with_problems_unmarked(&identity, &tool, call_result)
            .await;
        Ok(echo_trace(&identity, span_id.as_deref(), told))
    }
}

#[derive(Debug)]
enum RunOnce {
    Run(Option<run_once::Ticket>),
    Replay(CallToolResult),
}

#[derive(Debug)]
enum Screened {
    Run(Option<run_once::Ticket>),
    Answered(CallToolResult),
}

#[derive(Debug)]
enum TaskStart {
    Answered(Box<CallToolResponse>),
    RunNow {
        name: String,
        arguments: Option<Map<String, Value>>,
    },
}

#[derive(Debug)]
struct TaskRun {
    identity: CallIdentity,
    name: String,
    arguments: Option<Map<String, Value>>,
    span_id: Option<String>,
    ticket: Option<run_once::Ticket>,
    keyed: Option<OwnedSemaphorePermit>,
}

#[derive(Debug)]
struct TaskHold {
    slot: tasks::TaskSlot,
    ticket: Option<run_once::Ticket>,
    keyed: Option<OwnedSemaphorePermit>,
}

const CANCELLED_TASK_STATUS: &str = "cancelled; the call may already have been billed: usage counts it at its price, and Serper does not say whether it billed it, so start it again only if the work is still needed";

fn is_paid(name: &str) -> bool {
    tools::specs::find(name).is_some_and(|spec| !tools::specs::free(spec))
}

fn is_keyed(name: &str, arguments: Option<&Map<String, Value>>) -> bool {
    is_paid(name) && arguments.is_some_and(|given| given.contains_key(tools::RUN_ONCE_KEY))
}

fn cancelled_task(task_context: &TaskContext) -> TaskExit {
    task_context.set_status_message(CANCELLED_TASK_STATUS);
    TaskExit::Cancelled
}

fn with_next_calls(
    name: &str,
    arguments: Option<&Map<String, Value>>,
    call_result: CallToolResult,
) -> CallToolResult {
    let content = call_result.structured_content.as_ref();
    let is_complete = content.is_some_and(|body| {
        body.get("nextCalls").is_some()
            || body.get(MAY_BE_BILLED).and_then(Value::as_bool) == Some(false)
    });
    if is_complete {
        return call_result;
    }
    let error = match content
        .and_then(|body| body.get("code"))
        .and_then(Value::as_str)
    {
        Some(code) if code == Error::Cancelled.code() => Error::Cancelled,
        Some(code) if code == Error::DeadlineExceeded.code() => Error::DeadlineExceeded,
        _ => return call_result,
    };
    CallToolResult::structured_error(tools::error_body(name, arguments, &error))
}

/// Says in a failed answer how many credits it can have cost, also when only an earlier part of it was billed.
fn with_credits_at_risk(call_result: CallToolResult, credits: u64) -> CallToolResult {
    if credits == 0 {
        return call_result;
    }
    rewrite_body(
        call_result,
        |body| {
            body.insert(MAY_BE_BILLED.to_owned(), Value::Bool(true));
            body.insert(CREDITS_AT_RISK.to_owned(), Value::from(credits));
        },
        None,
    )
}

fn is_cancelled(call_result: &CallToolResult) -> bool {
    call_result.is_error == Some(true)
        && call_result
            .structured_content
            .as_ref()
            .and_then(|content| content.get("code"))
            .and_then(Value::as_str)
            == Some(Error::Cancelled.code())
}

fn client_declared_tasks(context: &RequestContext<RoleServer>) -> bool {
    context
        .client_capabilities()
        .is_some_and(|capabilities| capabilities.supports_tasks())
}

fn progress_for(
    context: &RequestContext<RoleServer>,
    metrics: &Arc<Metrics>,
) -> (Progress, Option<tokio::task::JoinHandle<()>>) {
    let Some(token) = context.meta.get_progress_token() else {
        return (Progress::silent(), None);
    };
    let (sender, mut receiver) =
        tokio::sync::mpsc::channel::<(f64, Option<f64>, String)>(PROGRESS_BACKLOG);
    let peer = context.peer.clone();
    let forwarder = tokio::spawn(async move {
        while let Some((progress, total, message)) = receiver.recv().await {
            let notification = progress_notification(token.clone(), progress, total, message);
            if let Err(error) = peer.send_notification(notification).await {
                tracing::debug!(%error, "a progress notification could not be sent");
            }
        }
    });
    let metrics = Arc::clone(metrics);
    let sink: ProgressSink = Arc::new(move |progress, total, message: &str| {
        if sender
            .try_send((progress, total, message.to_owned()))
            .is_err()
        {
            metrics.count_dropped_progress();
        }
    });
    (Progress::reporting_to(sink), Some(forwarder))
}

fn progress_notification(
    token: ProgressToken,
    progress: f64,
    total: Option<f64>,
    message: String,
) -> ServerNotification {
    let mut params = ProgressNotificationParam::new(token, progress).with_message(message);
    if let Some(total) = total {
        params = params.with_total(total);
    }
    ServerNotification::ProgressNotification(Notification::new(params))
}

fn custom_request_error(method: &str) -> McpError {
    let shown = crate::text::clean(method, MAX_ECHOED_METHOD_CHARS);
    if SERVED_METHODS.contains(&method) {
        return McpError::invalid_params(
            format!("the params of {shown} are missing or have the wrong shape"),
            None,
        );
    }
    McpError::new(
        ErrorCode::METHOD_NOT_FOUND,
        format!("Method not found: {shown}"),
        None,
    )
}

fn record_call(
    identity: &CallIdentity,
    name: &str,
    arguments: Option<&Map<String, Value>>,
    outcome: &str,
    started: Instant,
    span_id: Option<&str>,
) {
    audit::record(&AuditEntry {
        identity,
        tool: &crate::text::tool_label(name),
        arguments,
        outcome,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        span_id,
    });
}

async fn run_call<F>(
    call: F,
    cancellation: &CancellationToken,
    shutdown: &CancellationToken,
    deadline: Option<Duration>,
) -> rmcp::model::CallToolResult
where
    F: Future<Output = rmcp::model::CallToolResult>,
{
    let mut call = std::pin::pin!(call);
    let deadline = async {
        match deadline {
            Some(limit) => tokio::time::sleep(limit).await,
            None => std::future::pending::<()>().await,
        }
    };
    let fallback = tokio::select! {
        result = &mut call => return result,
        () = shutdown.cancelled() => Error::Cancelled,
        () = deadline => Error::DeadlineExceeded,
    };
    let deadline_hit = matches!(fallback, Error::DeadlineExceeded);
    cancellation.cancel();
    let call_result = cancel_wait(&mut call, fallback).await;
    if deadline_hit {
        report_deadline(call_result)
    } else {
        call_result
    }
}

fn report_deadline(call_result: CallToolResult) -> CallToolResult {
    if is_cancelled(&call_result) {
        CallToolResult::structured_error(Error::DeadlineExceeded.to_json())
    } else {
        call_result
    }
}

async fn cancel_wait<F>(
    call: &mut Pin<&mut F>,
    fallback: crate::error::Error,
) -> rmcp::model::CallToolResult
where
    F: Future<Output = rmcp::model::CallToolResult>,
{
    match tokio::time::timeout(CANCELLED_CALL_GRACE, call.as_mut()).await {
        Ok(result) => result,
        Err(_) => rmcp::model::CallToolResult::structured_error(fallback.to_json()),
    }
}

#[cfg(test)]
mod tests {
    use super::instructions::percent_encoded;
    use super::test_support::{McpClient, test_settings};
    use super::*;
    use crate::scratch_dir::ScratchDir;

    fn cancelled_result() -> rmcp::model::CallToolResult {
        rmcp::model::CallToolResult::structured_error(crate::error::Error::Cancelled.to_json())
    }

    #[tokio::test]
    async fn a_shutdown_cancels_the_in_flight_call() {
        let cancellation = CancellationToken::new();
        let shutdown = CancellationToken::new();
        let call = {
            let cancellation = cancellation.clone();
            async move {
                cancellation.cancelled().await;
                cancelled_result()
            }
        };
        let trigger = {
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                shutdown.cancel();
            })
        };
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            run_call(call, &cancellation, &shutdown, None),
        )
        .await
        .expect("a shutdown must end the call");
        trigger.await.expect("trigger");
        assert!(cancellation.is_cancelled());
        assert_eq!(result.is_error, Some(true));
    }

    fn code_of(call_result: &CallToolResult) -> Option<&str> {
        call_result
            .structured_content
            .as_ref()
            .and_then(|content| content.get("code"))
            .and_then(Value::as_str)
    }

    #[tokio::test]
    async fn a_shutdown_reports_cancelled_and_a_deadline_reports_deadline_exceeded() {
        let ends_when_cancelled = |cancellation: &CancellationToken| {
            let cancellation = cancellation.clone();
            async move {
                cancellation.cancelled().await;
                cancelled_result()
            }
        };
        let shutdown = CancellationToken::new();
        shutdown.cancel();
        let cancellation = CancellationToken::new();
        let stopped = run_call(
            ends_when_cancelled(&cancellation),
            &cancellation,
            &shutdown,
            None,
        );
        let stopped = tokio::time::timeout(Duration::from_secs(5), stopped)
            .await
            .expect("the shutdown must end the call");
        assert_eq!(code_of(&stopped), Some("ownserp.cancelled"));
        let cancellation = CancellationToken::new();
        let call = ends_when_cancelled(&cancellation);
        let timed_out = run_call(
            call,
            &cancellation,
            &CancellationToken::new(),
            Some(Duration::from_millis(10)),
        )
        .await;
        assert_eq!(code_of(&timed_out), Some("ownserp.deadline_exceeded"));
        let body = timed_out.structured_content.expect("structured error");
        assert!(
            body["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("billed")),
            "{body}"
        );
    }

    pub(super) async fn upstream_received(server: &wiremock::MockServer, count: usize) {
        let waiting_since = Instant::now();
        while server
            .received_requests()
            .await
            .map_or(0, |seen| seen.len())
            < count
        {
            assert!(
                waiting_since.elapsed() < Duration::from_secs(5),
                "the upstream never received {count} request(s)"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_dropped_caller_does_not_drop_the_detached_call() {
        let server =
            crate::test_upstream::delayed_search_upstream(Duration::from_secs(30), 200).await;
        let (handler, scratch) = handler_at("detached", &server.uri());
        let arguments = serde_json::json!({"q": "dropped"}).as_object().cloned();
        let cancellation = CancellationToken::new();
        let mut caller = Box::pin(handler.invoke_detached(
            CallIdentity::rest(),
            "search".to_owned(),
            arguments,
            &cancellation,
        ));
        tokio::select! {
            finished = &mut caller => panic!("the caller must still be waiting: {finished:?}"),
            () = upstream_received(&server, 1) => {}
        }
        drop(caller);
        let ledger = scratch.path().join("calls.jsonl");
        let read_rows = || -> Vec<Value> {
            std::fs::read_to_string(&ledger)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        };
        let dropped_at = Instant::now();
        while read_rows().is_empty() || handler.metrics.snapshot().2 != 0 {
            assert!(
                dropped_at.elapsed() < Duration::from_secs(5),
                "the detached call never finished"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            server.received_requests().await.map(|seen| seen.len()),
            Some(1)
        );
        let rows = read_rows();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "error:ownserp.cancelled");
        assert!(rows[0]["credits_actual"].is_null());
    }

    #[tokio::test]
    async fn a_deadline_cancels_the_call_and_reports_the_deadline() {
        let cancellation = CancellationToken::new();
        let shutdown = CancellationToken::new();
        let call = {
            let cancellation = cancellation.clone();
            async move {
                cancellation.cancelled().await;
                cancelled_result()
            }
        };
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            run_call(
                call,
                &cancellation,
                &shutdown,
                Some(Duration::from_millis(10)),
            ),
        )
        .await
        .expect("the deadline must end the call");
        assert!(cancellation.is_cancelled());
        assert_eq!(result.is_error, Some(true));
        assert_eq!(code_of(&result), Some("ownserp.deadline_exceeded"));
    }

    #[tokio::test]
    async fn a_keyed_call_past_the_keyed_call_limit_is_busy_and_sends_nothing() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"organic": []})),
            )
            .mount(&server)
            .await;
        let (handler, _scratch) = handler_at("keyed-busy", &server.uri());
        let slots = u32::try_from(MAX_KEYED_CALLS).expect("slot count");
        let held = Arc::clone(&handler.keyed_calls)
            .try_acquire_many_owned(slots)
            .expect("every slot");
        let arguments = serde_json::json!({"q": "keyed", "runOnceKey": "busy-key-0001"})
            .as_object()
            .cloned();
        let cancellation = CancellationToken::new();
        let refused = handler
            .invoke_detached(
                CallIdentity::rest(),
                "search".to_owned(),
                arguments.clone(),
                &cancellation,
            )
            .await;
        assert_eq!(code_of(&refused), Some("ownserp.busy"), "{refused:?}");
        let body = refused.structured_content.as_ref().expect("body");
        assert_eq!(body["retryAfterSecs"], 1, "{body}");
        assert_eq!(
            server.received_requests().await.map(|seen| seen.len()),
            Some(0)
        );
        drop(held);
        let answered = handler
            .invoke_detached(
                CallIdentity::rest(),
                "search".to_owned(),
                arguments,
                &cancellation,
            )
            .await;
        assert_ne!(answered.is_error, Some(true), "{answered:?}");
        assert_eq!(
            server.received_requests().await.map(|seen| seen.len()),
            Some(1)
        );
        assert_eq!(handler.keyed_calls.available_permits(), MAX_KEYED_CALLS);
    }

    #[tokio::test]
    async fn a_free_call_with_a_run_once_key_holds_no_keyed_slot() {
        let server = wiremock::MockServer::start().await;
        let (handler, _scratch) = handler_at("keyed-free", &server.uri());
        let slots = u32::try_from(MAX_KEYED_CALLS).expect("slot count");
        let _held = Arc::clone(&handler.keyed_calls)
            .try_acquire_many_owned(slots)
            .expect("every slot");
        let arguments = serde_json::json!({"runOnceKey": "free-key-0001"})
            .as_object()
            .cloned();
        assert!(
            handler
                .keyed_slot("usage", arguments.as_ref())
                .expect("a free tool is not refused")
                .is_none()
        );
        let refused = handler
            .keyed_slot("search", arguments.as_ref())
            .expect_err("a paid tool waits for a slot");
        assert_eq!(refused.code(), "ownserp.busy");
    }

    pub(super) const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01";

    fn handler_at(label: &str, base_url: &str) -> (OwnserpHandler, ScratchDir) {
        let scratch = ScratchDir::new(label);
        let settings = test_settings(&scratch, &[("SERPER_API_KEY", "test-key")], false);
        let context = ToolContext::with_base_url(settings, base_url).expect("context");
        (
            OwnserpHandler::from_context(context, None).expect("handler"),
            scratch,
        )
    }

    #[test]
    fn a_poisoned_counter_keeps_counting() {
        let metrics = Arc::new(Metrics::default());
        let poisoner = Arc::clone(&metrics);
        let _ = std::thread::spawn(move || {
            let _held = poisoner.per_tool.lock();
            panic!("poison the per-tool counter");
        })
        .join();
        assert!(metrics.per_tool.is_poisoned());
        metrics.count_tool_call("search");
        assert_eq!(metrics.per_tool().get("search"), Some(&1));
    }

    #[test]
    fn each_tool_gets_its_own_deadline_with_the_constructor_value_as_a_floor() {
        let (handler, _scratch) = handler_at("deadline-rule", "http://127.0.0.1:9");
        let search = handler.deadline_for("search").expect("search deadline");
        let resolve = handler.deadline_for("resolve").expect("resolve deadline");
        assert!(
            resolve > search,
            "resolve {resolve:?} must outlast search {search:?}"
        );
        let floor = Duration::from_secs(3_600);
        let floored = OwnserpHandler {
            call_deadline: Some(floor),
            ..handler.clone()
        };
        assert_eq!(floored.deadline_for("search"), Some(floor));
        let low_floor = OwnserpHandler {
            call_deadline: Some(Duration::from_millis(1)),
            ..handler.clone()
        };
        assert_eq!(low_floor.deadline_for("resolve"), Some(resolve));
        let capped = handler.with_deadline_cap(Duration::from_millis(50));
        assert_eq!(
            capped.deadline_for("resolve"),
            Some(Duration::from_millis(50))
        );
    }

    #[tokio::test]
    async fn a_short_deadline_ends_a_slow_upstream_call_promptly() {
        let server =
            crate::test_upstream::delayed_search_upstream(Duration::from_secs(30), 200).await;
        let (handler, _scratch) = handler_at("short-deadline", &server.uri());
        let handler = handler.with_deadline_cap(Duration::from_millis(100));
        let arguments = serde_json::json!({"q": "slow"})
            .as_object()
            .cloned()
            .expect("object");
        let started = Instant::now();
        let call_result = tokio::time::timeout(
            Duration::from_secs(5),
            handler.invoke_with(
                &CallIdentity::rest(),
                "search",
                Some(&arguments),
                &CancellationToken::new(),
            ),
        )
        .await
        .expect("the deadline must end the call");
        assert_eq!(call_result.is_error, Some(true));
        assert_eq!(code_of(&call_result), Some("ownserp.deadline_exceeded"));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn every_call_writes_one_audit_event_including_refused_ones() {
        let (handler, _scratch) = handler_at("audit", "http://127.0.0.1:9");
        let events = crate::audit::capture::Events::default();
        let _subscriber = tracing::subscriber::set_default(crate::audit::capture::AuditCapture(
            Arc::clone(&events),
        ));
        let identity = CallIdentity::rest()
            .with_caller(Some("ops"))
            .with_request_id(Some("req-7"))
            .with_traceparent(Some(TRACEPARENT));
        let arguments = serde_json::json!({"live": false})
            .as_object()
            .cloned()
            .expect("object");
        let cancellation = CancellationToken::new();
        let refused = handler
            .invoke_with(&identity, "no_such_tool", Some(&arguments), &cancellation)
            .await;
        assert_eq!(refused.is_error, Some(true));
        let usage = handler
            .invoke_with(&identity, "usage", Some(&arguments), &cancellation)
            .await;
        assert_ne!(usage.is_error, Some(true));
        let events = events.lock().expect("lock").clone();
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0]["outcome"], "ownserp.tool_not_found");
        assert_eq!(events[0]["tool"], "no_such_tool");
        assert_eq!(events[1]["outcome"], "ok");
        assert_eq!(events[1]["tool"], "usage");
        for event in &events {
            assert_eq!(event["surface"], "rest");
            assert_eq!(event["caller"], "ops");
            assert_eq!(event["request_id"], "req-7");
            assert_eq!(event["arguments"], "live");
            assert_eq!(event["trace_id"], "0af7651916cd43dd8448eb211c80319c");
            assert_eq!(event["span_id"].len(), 16);
            assert_ne!(event["span_id"], "00f067aa0ba902b7");
        }
    }

    fn ledger_rows(scratch: &ScratchDir) -> Vec<Value> {
        std::fs::read_to_string(scratch.path().join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    async fn wait_for_rows(handler: &OwnserpHandler, scratch: &ScratchDir) -> Vec<Value> {
        let waiting_since = Instant::now();
        loop {
            let rows = ledger_rows(scratch);
            if !rows.is_empty() && handler.metrics.snapshot().2 == 0 {
                return rows;
            }
            assert!(
                waiting_since.elapsed() < Duration::from_secs(10),
                "no ledger row was written"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn settled_status(
        handler: &OwnserpHandler,
        caller: Option<&str>,
        task_id: &str,
    ) -> rmcp::model::TaskStatus {
        for _ in 0..500 {
            let detailed = handler.tasks.get(caller, task_id).expect("known task");
            if detailed.task.status != rmcp::model::TaskStatus::Working {
                return detailed.task.status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the task did not settle");
    }

    fn task_of(start: TaskStart) -> rmcp::model::Task {
        match start {
            TaskStart::Answered(response) => match *response {
                CallToolResponse::Task(created) => created.task,
                other => panic!("not a task: {other:?}"),
            },
            TaskStart::RunNow { name, .. } => panic!("{name} was sent back to run now"),
        }
    }

    fn answered(start: TaskStart) -> CallToolResult {
        match start {
            TaskStart::Answered(response) => match *response {
                CallToolResponse::Complete(call_result) => call_result,
                other => panic!("not a direct answer: {other:?}"),
            },
            TaskStart::RunNow { name, .. } => panic!("{name} was sent back to run now"),
        }
    }

    const ALPHA_TOKENS: &str = "alpha:alpha-token-0918273645akblcmdneofpgqhr";
    const ONE_CALL_A_MINUTE: &str = r#"{"callers": {"alpha": {"callsPerMinute": 1}}}"#;
    const SEARCH_ONLY: &str = r#"{"callers": {"alpha": {"tools": ["search"]}}}"#;

    fn handler_with_policy(label: &str, policy: &str) -> (OwnserpHandler, ScratchDir) {
        let scratch = ScratchDir::new(label);
        crate::caller_policy::write_policy(&scratch, policy);
        let store = scratch.join("tokens.json");
        let env = [
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BEARER_TOKENS", ALPHA_TOKENS),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = test_settings(&scratch, &env, false);
        let callers = CallerPolicy::load(&settings);
        let context = ToolContext::with_base_url(settings, "http://127.0.0.1:9").expect("context");
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        (handler.with_callers(callers), scratch)
    }

    fn keyed_scrape(key: &str) -> Option<Map<String, Value>> {
        serde_json::json!({"url": "https://example.org/a", "runOnceKey": key})
            .as_object()
            .cloned()
    }

    fn claim_key(handler: &OwnserpHandler, caller: &str, key: &str) -> run_once::Ticket {
        let arguments = keyed_scrape(key);
        let claimed = handler.live.current().run_once.claim(
            Some(caller),
            "scrape",
            key,
            arguments.as_ref(),
            SystemTime::now(),
            handler.running_for("scrape"),
        );
        match claimed {
            Ok(run_once::Claim::Run(ticket)) => ticket,
            other => panic!("the key must be free: {other:?}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_held_run_once_lock_does_not_stall_the_other_calls_of_a_stdio_server() {
        let (handler, scratch) = handler_at("run-once-lock", "http://127.0.0.1:9");
        drop(claim_key(&handler, "reader", "lock-0001"));
        let lock_file = scratch.join(crate::ledger::RUN_ONCE_LOCK_FILE);
        let releaser = crate::ledger::testing::Releaser::start(
            crate::ledger::testing::exclusive_holder(&lock_file),
            Duration::from_millis(300),
        );
        let ticks = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&ticks);
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
        let arguments = keyed_scrape("lock-0002");
        let claimed = handler
            .claim_run_once(Some("reader"), "scrape", arguments.as_ref())
            .await;
        let observed = ticks.load(Ordering::Relaxed);
        ticker.abort();
        releaser.finish();
        assert!(matches!(claimed, Ok(RunOnce::Run(Some(_)))));
        assert!(
            observed >= 5,
            "the one thread of the server stalled while the lock was held: {observed} ticks"
        );
    }

    #[tokio::test]
    async fn allowed_tools_lists_and_runs_only_the_named_tools() {
        let scratch = ScratchDir::new("allowed-tools");
        std::fs::write(
            scratch.profile(),
            "allowed_tools = [\"search\", \"usage\"]\n",
        )
        .expect("profile");
        let settings = test_settings(&scratch, &[], true);
        let handler = OwnserpHandler::new(settings.clone()).expect("handler");
        let tools = handler.tools();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(names, ["search", "usage"]);
        let text = instructions(&settings, &|_| true);
        assert!(text.contains("search: "), "{text}");
        assert!(!text.contains("news: "), "{text}");
        assert!(!text.contains("batch: "), "{text}");
        let refused = handler
            .invoke("news", None, &CancellationToken::new())
            .await;
        assert_eq!(code_of(&refused), Some("ownserp.tool_disabled"));
        let usage = handler
            .invoke("usage", None, &CancellationToken::new())
            .await;
        assert_ne!(usage.is_error, Some(true), "{usage:?}");
    }

    #[test]
    fn the_server_info_carries_an_icon_and_declares_the_extensions() {
        let (handler, _scratch) = handler_at("server-info", "http://127.0.0.1:9");
        let info = handler.get_info();
        let icons = info.server_info.icons.clone().expect("icons");
        let icon = icons.first().expect("one icon");
        assert!(
            icon.src.starts_with("data:image/svg+xml,%3Csvg%20"),
            "{}",
            icon.src
        );
        assert!(
            !icon.src.contains(['<', '>', '"', '#', ' ']),
            "{}",
            icon.src
        );
        assert_eq!(icon.mime_type.as_deref(), Some("image/svg+xml"));
        assert!(info.capabilities.completions.is_some());
        assert!(info.capabilities.supports_tasks());
        assert!(info.capabilities.supports_directory_read());
        assert_eq!(percent_encoded("<a b#>"), "%3Ca%20b%23%3E");
    }

    #[test]
    fn an_unknown_custom_method_is_method_not_found_and_a_known_one_names_its_params() {
        let unknown = custom_request_error("vendor/do\u{7}thing");
        assert_eq!(unknown.code, ErrorCode::METHOD_NOT_FOUND);
        assert_eq!(unknown.message, "Method not found: vendor/dothing");
        let known = custom_request_error("tasks/get");
        assert_eq!(known.code, ErrorCode::INVALID_PARAMS);
        assert!(known.message.contains("tasks/get"), "{}", known.message);
        let long = custom_request_error(&"m".repeat(500));
        assert!(long.message.len() < 100, "{}", long.message);
    }

    #[tokio::test]
    async fn a_stdio_tool_result_echoes_the_trace_with_the_audit_span() {
        let events = crate::audit::capture::Events::default();
        let _subscriber = tracing::subscriber::set_default(crate::audit::capture::AuditCapture(
            Arc::clone(&events),
        ));
        let mut client = McpClient::open("trace-echo", false).await;
        let answer = client
            .request(
                1,
                "tools/call",
                serde_json::json!({
                    "name": "usage",
                    "arguments": {},
                    "_meta": {"traceparent": TRACEPARENT}
                }),
            )
            .await;
        let echoed = answer["result"]["_meta"]["traceparent"]
            .as_str()
            .expect("an echoed traceparent");
        let parts: Vec<&str> = echoed.split('-').collect();
        assert_eq!(parts.len(), 4, "{echoed}");
        assert_eq!(parts[1], "0af7651916cd43dd8448eb211c80319c");
        assert_ne!(parts[2], "00f067aa0ba902b7");
        assert_eq!(parts[3], "01");
        let audited = events.lock().expect("lock").clone();
        let event = audited
            .iter()
            .find(|event| event["tool"] == "usage")
            .expect("an audit event");
        assert_eq!(event["span_id"], parts[2]);
        let plain = client
            .request(
                2,
                "tools/call",
                serde_json::json!({"name": "usage", "arguments": {}}),
            )
            .await;
        assert!(plain["result"]["_meta"]["traceparent"].is_null(), "{plain}");
    }

    #[tokio::test]
    async fn a_batch_with_a_progress_token_sends_one_notification_per_finished_query() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                    {"searchParameters": {"q": "a"}, "organic": []},
                    {"searchParameters": {"q": "b"}, "organic": []},
                    {"searchParameters": {"q": "c"}, "organic": []}
                ])),
            )
            .mount(&server)
            .await;
        let mut client =
            McpClient::open_with("batch-progress", &server.uri(), true, serde_json::json!({}))
                .await;
        let answer = client
            .request(
                1,
                "tools/call",
                serde_json::json!({
                    "name": "batch",
                    "arguments": {"kind": "search", "queries": [{"q": "a"}, {"q": "b"}, {"q": "c"}]},
                    "_meta": {"progressToken": "batch-1"}
                }),
            )
            .await;
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        let progress: Vec<&Value> = client
            .skipped_messages
            .iter()
            .filter(|message| message["method"] == "notifications/progress")
            .collect();
        assert_eq!(progress.len(), 3, "{:?}", client.skipped_messages);
        for (index, notification) in progress.iter().enumerate() {
            let params = &notification["params"];
            assert_eq!(params["progressToken"], "batch-1");
            assert_eq!(params["progress"], serde_json::json!(index as f64 + 1.0));
            assert_eq!(params["total"], serde_json::json!(3.0));
        }
        let quiet = client
            .request(
                2,
                "tools/call",
                serde_json::json!({
                    "name": "batch",
                    "arguments": {"kind": "search", "queries": [{"q": "a"}]}
                }),
            )
            .await;
        assert!(quiet.get("result").is_some(), "{quiet}");
        let progress_count = client
            .skipped_messages
            .iter()
            .filter(|message| message["method"] == "notifications/progress")
            .count();
        assert_eq!(
            progress_count, 3,
            "a call without a token sends no progress"
        );
    }

    #[tokio::test]
    async fn a_task_call_writes_its_ledger_row_even_when_nobody_polls() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"organic": []}))
                    .set_delay(Duration::from_millis(100)),
            )
            .mount(&server)
            .await;
        let (handler, scratch) = handler_at("task-ledger", &server.uri());
        let identity = CallIdentity::rest().with_caller(Some("reader"));
        let task = task_of(
            handler
                .start_task(
                    identity,
                    "search".to_owned(),
                    serde_json::json!({"q": "task"}).as_object().cloned(),
                    None,
                )
                .await,
        );
        assert_eq!(task.poll_interval_ms, Some(2_000));
        let rows = wait_for_rows(&handler, &scratch).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "ok", "{rows:?}");
        assert_eq!(
            settled_status(&handler, Some("reader"), &task.task_id).await,
            rmcp::model::TaskStatus::Completed
        );
        assert!(handler.tasks.get(Some("writer"), &task.task_id).is_err());
    }

    #[tokio::test]
    async fn cancelling_a_task_stops_the_call_and_still_writes_its_row() {
        let server =
            crate::test_upstream::delayed_search_upstream(Duration::from_secs(30), 200).await;
        let (handler, scratch) = handler_at("task-cancel", &server.uri());
        let task = task_of(
            handler
                .start_task(
                    CallIdentity::rest(),
                    "search".to_owned(),
                    serde_json::json!({"q": "slow"}).as_object().cloned(),
                    None,
                )
                .await,
        );
        let sent_since = Instant::now();
        while server
            .received_requests()
            .await
            .map_or(0, |seen| seen.len())
            == 0
        {
            assert!(sent_since.elapsed() < Duration::from_secs(5), "never sent");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        handler.tasks.cancel(None, &task.task_id).expect("cancel");
        assert_eq!(
            settled_status(&handler, None, &task.task_id).await,
            rmcp::model::TaskStatus::Cancelled
        );
        let rows = wait_for_rows(&handler, &scratch).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "error:ownserp.cancelled", "{rows:?}");
    }

    #[tokio::test]
    async fn a_task_stopped_by_shutdown_ends_cancelled() {
        let server =
            crate::test_upstream::delayed_search_upstream(Duration::from_secs(30), 200).await;
        let (handler, _scratch) = handler_at("task-shutdown", &server.uri());
        let task = task_of(
            handler
                .start_task(
                    CallIdentity::rest(),
                    "search".to_owned(),
                    serde_json::json!({"q": "slow"}).as_object().cloned(),
                    None,
                )
                .await,
        );
        upstream_received(&server, 1).await;
        handler.shutdown.cancel();
        assert_eq!(
            settled_status(&handler, None, &task.task_id).await,
            rmcp::model::TaskStatus::Cancelled
        );
        let snapshot = handler
            .task_snapshot(None, &task.task_id)
            .await
            .expect("snapshot");
        let message = snapshot.status_message.unwrap_or_default();
        assert_eq!(message, CANCELLED_TASK_STATUS);
    }

    #[tokio::test]
    async fn a_task_call_runs_now_when_the_caller_keeps_too_many_tasks() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": "page", "markdown": "page"})),
            )
            .mount(&server)
            .await;
        let tasks = serde_json::json!({"extensions": {"io.modelcontextprotocol/tasks": {}}});
        let mut client = McpClient::open_with("kept-full", &server.uri(), false, tasks).await;
        client.handler.tasks.keep_full(None);
        let answer = client
            .request(
                1,
                "tools/call",
                serde_json::json!({"name": "scrape", "arguments": {"url": "https://example.org/a"}}),
            )
            .await;
        assert_ne!(answer["result"]["resultType"], "task", "{answer}");
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        assert!(
            answer["result"]["structuredContent"].is_object(),
            "{answer}"
        );
        assert_eq!(client.handler.task_counts().0, 0);
        upstream_received(&server, 1).await;
    }

    #[tokio::test]
    async fn a_keyed_task_call_whose_key_is_in_flight_answers_now_and_starts_no_task() {
        let (handler, _scratch) = handler_at("task-key-in-flight", "http://127.0.0.1:9");
        let _first = claim_key(&handler, "reader", "flight-0001");
        let identity = CallIdentity::rest().with_caller(Some("reader"));
        let in_flight = answered(
            handler
                .start_task(
                    identity,
                    "scrape".to_owned(),
                    keyed_scrape("flight-0001"),
                    None,
                )
                .await,
        );
        assert_eq!(code_of(&in_flight), Some("ownserp.run_once_in_flight"));
        assert_eq!(handler.task_counts(), (0, 0));
    }

    #[tokio::test]
    async fn a_task_call_with_bad_arguments_answers_now_and_starts_no_task() {
        let (handler, _scratch) = handler_at("task-bad-arguments", "http://127.0.0.1:9");
        for (tool, arguments) in [
            (
                "resolve",
                serde_json::json!({"links": ["https://example.org/page"]}),
            ),
            ("scrape", serde_json::json!({"url": "not a url"})),
            ("research", serde_json::json!({"notAnArgument": 1})),
            (
                "batch",
                serde_json::json!({"kind": "search", "queries": [{"q": 5}]}),
            ),
        ] {
            let identity = CallIdentity::rest().with_caller(Some("reader"));
            let Value::Object(arguments) = arguments else {
                panic!("arguments are an object");
            };
            let refused = answered(
                handler
                    .start_task(identity, tool.to_owned(), Some(arguments), None)
                    .await,
            );
            assert_eq!(code_of(&refused), Some("ownserp.bad_request"), "{tool}");
        }
        assert_eq!(handler.task_counts(), (0, 0));
    }

    #[tokio::test]
    async fn a_stored_answer_replays_and_a_fresh_task_starts_past_calls_per_minute() {
        let (handler, _scratch) = handler_with_policy("task-replay", ONE_CALL_A_MINUTE);
        let ticket = claim_key(&handler, "alpha", "stored-0001");
        let stored = serde_json::json!({"answer": "stored", "notes": []});
        let store = handler.live.current().run_once;
        assert!(store.settle(ticket, &CallToolResult::structured(stored)));
        let now = Instant::now();
        for _ in 0..2 {
            let counted = handler.callers.admit(Some("alpha"), "search", now);
            counted.expect("a call past callsPerMinute runs");
        }
        let replay = answered(
            handler
                .start_task(
                    CallIdentity::rest().with_caller(Some("alpha")),
                    "scrape".to_owned(),
                    keyed_scrape("stored-0001"),
                    None,
                )
                .await,
        );
        assert_ne!(replay.is_error, Some(true), "{replay:?}");
        let body = replay.structured_content.expect("body");
        assert_eq!(body["answer"], "stored");
        assert_eq!(body["notes"][0]["code"], "replayed");
        let fresh = handler
            .start_task(
                CallIdentity::rest().with_caller(Some("alpha")),
                "scrape".to_owned(),
                keyed_scrape("fresh-0001"),
                None,
            )
            .await;
        let TaskStart::Answered(started) = fresh else {
            panic!("the task was sent back to run now");
        };
        assert!(matches!(*started, CallToolResponse::Task(_)), "{started:?}");
    }

    #[tokio::test]
    async fn a_refused_tool_is_counted_and_claims_no_run_once_key() {
        let (handler, _scratch) = handler_with_policy("tool-refused", SEARCH_ONLY);
        let identity = CallIdentity::rest().with_caller(Some("alpha"));
        let arguments = keyed_scrape("refused-0001");
        let cancellation = CancellationToken::new();
        let refused = handler
            .invoke_with(&identity, "scrape", arguments.as_ref(), &cancellation)
            .await;
        assert_eq!(code_of(&refused), Some("ownserp.caller_refused"));
        let health = handler
            .callers
            .health(Instant::now())
            .expect("a policy source");
        assert_eq!(health.refused_calls, 1);
        drop(claim_key(&handler, "alpha", "refused-0001"));
    }

    #[test]
    fn the_instructions_and_prompts_follow_the_caller_rule() {
        let (handler, _scratch) = handler_with_policy("caller-prompts", SEARCH_ONLY);
        let named = |text: &str, tool: &str| {
            let prefix = format!("{tool}: ");
            text.lines().any(|line| line.starts_with(&prefix))
        };
        let alpha = handler.info_for(Some("alpha")).instructions.expect("text");
        assert!(named(&alpha, "search"), "{alpha}");
        for hidden in ["news", "scrape", "usage"] {
            assert!(!named(&alpha, hidden), "{hidden}: {alpha}");
        }
        let open = handler.get_info().instructions.expect("text");
        assert!(named(&open, "news") && named(&open, "usage"), "{open}");
        let topic = serde_json::json!({"topic": "tides"}).as_object().cloned();
        let may_call = handler.may_call_for(Some("alpha"));
        for prompt in [crate::prompts::FIND_SOURCES, crate::prompts::CHECK_BUDGET] {
            let refused = crate::prompts::get_for(prompt, topic.as_ref(), &may_call);
            assert!(refused.is_err(), "{prompt}");
        }
        let anyone = handler.may_call_for(None);
        let budget = crate::prompts::get_for(crate::prompts::CHECK_BUDGET, None, &anyone);
        assert!(budget.is_ok(), "{budget:?}");
    }

    #[test]
    fn allowed_tools_refuses_a_prompt_whose_tool_the_server_turned_off() {
        let scratch = ScratchDir::new("allowed-prompts");
        std::fs::write(
            scratch.profile(),
            "allowed_tools = [\"search\", \"usage\"]\n",
        )
        .expect("profile");
        let settings = test_settings(&scratch, &[], false);
        let handler = OwnserpHandler::new(settings).expect("handler");
        let topic = serde_json::json!({"topic": "tides"}).as_object().cloned();
        let may_call = handler.may_call_for(None);
        let prompt = crate::prompts::FIND_SOURCES;
        let refused = crate::prompts::get_for(prompt, topic.as_ref(), &may_call);
        let message = refused.expect_err("scrape is off").message.to_string();
        assert!(message.contains("needs the scrape tool"), "{message}");
        let text = handler.get_info().instructions.expect("text");
        assert!(!text.contains("scrape: "), "{text}");
    }

    #[tokio::test]
    async fn a_stored_answer_survives_a_restart_on_the_same_ledger_folder() {
        let (handler, scratch) = handler_at("run-once-restart", "http://127.0.0.1:9");
        let ticket = claim_key(&handler, "reader", "restart-0001");
        let stored = serde_json::json!({"answer": "before", "notes": []});
        let store = handler.live.current().run_once;
        assert!(store.settle(ticket, &CallToolResult::structured(stored)));
        handler.flush_ledger().await;
        drop(handler);
        let settings = test_settings(&scratch, &[("SERPER_API_KEY", "test-key")], false);
        let context = ToolContext::with_base_url(settings, "http://127.0.0.1:9").expect("context");
        let restarted = OwnserpHandler::from_context(context, None).expect("handler");
        let replay = restarted
            .invoke_with(
                &CallIdentity::rest().with_caller(Some("reader")),
                "scrape",
                keyed_scrape("restart-0001").as_ref(),
                &CancellationToken::new(),
            )
            .await;
        assert_ne!(replay.is_error, Some(true), "{replay:?}");
        let body = replay.structured_content.expect("body");
        assert_eq!(body["answer"], "before");
        assert_eq!(body["notes"][0]["code"], "replayed");
    }

    async fn search_then_hang_up(label: &str, delay: Duration, arguments: &Value) -> McpClient {
        let server = crate::test_upstream::delayed_search_upstream(delay, 200).await;
        let mut client =
            McpClient::open_with(label, &server.uri(), false, serde_json::json!({})).await;
        client
            .send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "search", "arguments": arguments}
            }))
            .await;
        upstream_received(&server, 1).await;
        client.close_input().await;
        let ended =
            tokio::time::timeout(Duration::from_secs(10), client.handler.shutdown.cancelled());
        ended.await.expect("the session ends");
        client
    }

    #[tokio::test]
    async fn a_keyed_call_over_stdio_stores_its_answer_after_the_client_closes() {
        let arguments = serde_json::json!({"q": "apple", "runOnceKey": "hang-up-0001"});
        let client =
            search_then_hang_up("stdio-hang-up", Duration::from_millis(700), &arguments).await;
        let replay = client
            .handler
            .invoke("search", arguments.as_object(), &CancellationToken::new())
            .await;
        assert_ne!(replay.is_error, Some(true), "{replay:?}");
        let body = replay.structured_content.expect("body");
        assert_eq!(body["results"][0]["title"], "first", "{body}");
        assert_eq!(body["cost"]["credits"], 0, "{body}");
        let rows = wait_for_rows(&client.handler, &client.scratch).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "ok", "{rows:?}");
    }

    #[tokio::test]
    async fn an_unkeyed_call_over_stdio_is_cancelled_and_booked_when_the_client_closes() {
        let arguments = serde_json::json!({"q": "apple"});
        let client =
            search_then_hang_up("stdio-one-shot", Duration::from_secs(30), &arguments).await;
        let rows = wait_for_rows(&client.handler, &client.scratch).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "error:ownserp.cancelled", "{rows:?}");
    }

    #[test]
    fn a_failed_call_is_a_warning_for_a_server_and_silent_on_the_command_line() {
        let (handler, _scratch) = handler_at("failure-level", "http://127.0.0.1:9");
        let arguments = serde_json::json!({"q": "apple", "notAnArgument": 1});
        let warnings_for = |identity: CallIdentity| {
            crate::audit::capture::warnings_during(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                let cancellation = CancellationToken::new();
                let call =
                    handler.invoke_with(&identity, "search", arguments.as_object(), &cancellation);
                let refused = runtime.block_on(call);
                assert_eq!(code_of(&refused), Some("ownserp.bad_request"));
            })
            .len()
        };
        assert_eq!(warnings_for(CallIdentity::rest()), 1);
        assert_eq!(warnings_for(CallIdentity::cli()), 0);
    }

    #[tokio::test]
    async fn a_cancel_after_the_request_left_holds_the_run_once_key() {
        let server =
            crate::test_upstream::delayed_search_upstream(Duration::from_secs(30), 200).await;
        let (handler, _scratch) = handler_at("run-once-cancel", &server.uri());
        let arguments = serde_json::json!({"q": "apple", "runOnceKey": "cancel-0001"});
        let cancellation = CancellationToken::new();
        let running = {
            let (handler, cancellation, arguments) =
                (handler.clone(), cancellation.clone(), arguments.clone());
            tokio::spawn(async move {
                handler
                    .invoke("search", arguments.as_object(), &cancellation)
                    .await
            })
        };
        upstream_received(&server, 1).await;
        cancellation.cancel();
        let stopped = running.await.expect("the call ends");
        assert_eq!(code_of(&stopped), Some("ownserp.cancelled"));
        let repeat = handler
            .invoke("search", arguments.as_object(), &CancellationToken::new())
            .await;
        assert_eq!(code_of(&repeat), Some("ownserp.run_once_unknown"));
        let sent = server.received_requests().await.unwrap_or_default();
        assert_eq!(sent.len(), 1, "the repeat sent nothing");
    }

    #[tokio::test]
    async fn the_task_snapshot_and_cancel_answer_the_owner_and_hide_the_task_from_others() {
        let server =
            crate::test_upstream::delayed_search_upstream(Duration::from_secs(30), 200).await;
        let (handler, _scratch) = handler_at("task-snapshot", &server.uri());
        let reader = CallIdentity::rest().with_caller(Some("reader"));
        let working = task_of(
            handler
                .start_task(
                    reader.clone(),
                    "search".to_owned(),
                    serde_json::json!({"q": "slow"}).as_object().cloned(),
                    None,
                )
                .await,
        );
        let snapshot = handler
            .task_snapshot(Some("reader"), &working.task_id)
            .await
            .expect("own task");
        assert_eq!(snapshot.status, tasks::TaskStage::Working);
        assert_eq!(snapshot.poll_interval_ms, Some(2_000));
        assert!(snapshot.outcome.is_none());
        for other in [Some("writer"), None] {
            let hidden = handler
                .task_snapshot(other, &working.task_id)
                .await
                .expect_err("a foreign task");
            assert_eq!(hidden.code(), "ownserp.bad_request");
            assert_eq!(hidden.remedy(), tasks::UNKNOWN_TASK_REMEDY);
            let refused = handler.cancel_task_for(other, &working.task_id).await;
            assert!(refused.is_err());
        }
        let missing = handler
            .task_snapshot(Some("reader"), "no-such-task")
            .await
            .expect_err("an unknown id");
        assert_eq!(missing.code(), "ownserp.bad_request");
        assert_eq!(missing.remedy(), tasks::UNKNOWN_TASK_REMEDY);
        let (effect, _) = handler
            .cancel_task_for(Some("reader"), &working.task_id)
            .await
            .expect("own cancel");
        assert_eq!(effect, CancelEffect::WasWorking);
        assert_eq!(
            settled_status(&handler, Some("reader"), &working.task_id).await,
            rmcp::model::TaskStatus::Cancelled
        );
        let (effect, ended) = handler
            .cancel_task_for(Some("reader"), &working.task_id)
            .await
            .expect("an ended task");
        assert_eq!(effect, CancelEffect::AlreadyEnded);
        assert_eq!(ended.status, tasks::TaskStage::Cancelled);
        assert_eq!(
            ended.status_message.unwrap_or_default(),
            CANCELLED_TASK_STATUS
        );
        let finished = task_of(
            handler
                .start_task(reader, "usage".to_owned(), None, None)
                .await,
        );
        assert_eq!(
            settled_status(&handler, Some("reader"), &finished.task_id).await,
            rmcp::model::TaskStatus::Completed
        );
        let (effect, ended) = handler
            .cancel_task_for(Some("reader"), &finished.task_id)
            .await
            .expect("a finished task");
        assert_eq!(effect, CancelEffect::AlreadyEnded);
        assert_eq!(ended.status, tasks::TaskStage::Completed);
        assert_eq!(ended.poll_interval_ms, None);
        let Some(tasks::TaskOutcome::Result(call_result)) = ended.outcome else {
            panic!("a result outcome: {:?}", ended.outcome);
        };
        assert_ne!(call_result.is_error, Some(true), "{call_result:?}");
    }

    #[tokio::test]
    async fn a_client_that_declares_tasks_gets_a_task_for_a_slow_tool_and_polls_it() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": "page", "markdown": "page"})),
            )
            .mount(&server)
            .await;
        let tasks = serde_json::json!({"extensions": {"io.modelcontextprotocol/tasks": {}}});
        let mut client = McpClient::open_with("task-protocol", &server.uri(), false, tasks).await;
        let created = client
            .request(
                1,
                "tools/call",
                serde_json::json!({"name": "scrape", "arguments": {"url": "https://example.org/a"}}),
            )
            .await;
        assert_eq!(created["result"]["resultType"], "task", "{created}");
        let task_id = created["result"]["taskId"]
            .as_str()
            .expect("taskId")
            .to_owned();
        assert_eq!(created["result"]["pollIntervalMs"], 2_000);
        assert_eq!(created["result"]["ttlMs"], 3_600_000);
        let mut polled = Value::Null;
        for id in 2..500 {
            polled = client
                .request(id, "tasks/get", serde_json::json!({"taskId": task_id}))
                .await;
            if polled["result"]["status"] != "working" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(polled["result"]["status"], "completed", "{polled}");
        assert!(polled["result"]["result"].is_object(), "{polled}");
        let rows = wait_for_rows(&client.handler, &client.scratch).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        let quick = client
            .request(
                900,
                "tools/call",
                serde_json::json!({"name": "usage", "arguments": {}}),
            )
            .await;
        assert!(quick["result"]["structuredContent"].is_object(), "{quick}");
        let unknown = client
            .request(901, "tasks/get", serde_json::json!({"taskId": "missing"}))
            .await;
        assert_eq!(unknown["error"]["code"], -32_602, "{unknown}");
    }

    #[tokio::test]
    async fn the_skills_extension_serves_the_embedded_skill_and_no_templates() {
        let mut client = McpClient::open("skills", false).await;
        let listed = client
            .request(1, "skills/list", serde_json::json!({}))
            .await;
        let skill = &listed["result"]["skills"][0];
        assert_eq!(skill["uri"], crate::skill::SKILL_URI, "{listed}");
        assert_eq!(skill["frontmatter"]["name"], crate::skill::SKILL_NAME);
        let got = client
            .request(
                2,
                "skills/get",
                serde_json::json!({"uri": crate::skill::SKILL_URI}),
            )
            .await;
        let file = &got["result"]["skill"]["resources"][0];
        assert_eq!(file["uri"], crate::skill::SKILL_URI, "{got}");
        assert_eq!(
            file["digest"],
            rmcp::model::sha256_digest(crate::skill::skill_markdown().as_bytes())
        );
        let read = client
            .request(3, "resources/read", serde_json::json!({"uri": file["uri"]}))
            .await;
        assert_eq!(
            read["result"]["contents"][0]["text"].as_str(),
            Some(crate::skill::skill_markdown())
        );
        let missing = client
            .request(
                4,
                "skills/get",
                serde_json::json!({"uri": "skill://other/SKILL.md"}),
            )
            .await;
        assert_eq!(missing["error"]["code"], -32_602, "{missing}");
        let folder = client
            .request(
                5,
                "resources/directory/read",
                serde_json::json!({"uri": "skill://ownserp"}),
            )
            .await;
        assert_eq!(
            folder["result"]["resources"][0]["uri"],
            crate::skill::SKILL_URI,
            "{folder}"
        );
        let templates = client
            .request(6, "resources/templates/list", serde_json::json!({}))
            .await;
        assert_eq!(
            templates["result"]["resourceTemplates"],
            serde_json::json!([]),
            "{templates}"
        );
    }

    #[tokio::test]
    async fn an_unknown_resource_is_resource_not_found() {
        let mut client = McpClient::open("resource-missing", false).await;
        let missing = client
            .request(
                1,
                "resources/read",
                serde_json::json!({"uri": "skill://ownserp/other.md"}),
            )
            .await;
        assert_eq!(missing["error"]["code"], -32_002, "{missing}");
        assert!(
            missing["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("skill://ownserp/other.md")),
            "{missing}"
        );
    }

    #[tokio::test]
    async fn completion_returns_the_search_families_that_match_the_prefix() {
        let mut client = McpClient::open("complete", false).await;
        let answer = client
            .request(
                1,
                "completion/complete",
                serde_json::json!({
                    "ref": {"type": "ref/prompt", "name": "find_sources"},
                    "argument": {"name": "family", "value": "n"}
                }),
            )
            .await;
        assert_eq!(
            answer["result"]["completion"]["values"],
            serde_json::json!(["news"]),
            "{answer}"
        );
    }

    fn problems_in(call_result: &CallToolResult) -> Vec<(String, String)> {
        let word = |problem: &Value, key: &str| problem[key].as_str().expect("a word").to_owned();
        call_result
            .structured_content
            .as_ref()
            .and_then(|body| body.get("problems"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|problem| (word(problem, "level"), word(problem, "code")))
            .collect()
    }

    fn query(words: &str) -> Map<String, Value> {
        serde_json::json!({"q": words})
            .as_object()
            .cloned()
            .expect("object")
    }

    #[tokio::test]
    async fn a_call_its_client_left_is_told_in_the_next_answer_of_that_caller_once() {
        let upstream =
            crate::test_upstream::delayed_search_upstream(Duration::from_millis(400), 200).await;
        let (handler, _scratch) = handler_at("told-cut-off", &upstream.uri());
        let alpha = CallIdentity::http().with_caller(Some("alpha"));
        let beta = CallIdentity::http().with_caller(Some("beta"));
        let cancellation = CancellationToken::new();
        let leaving = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            cancellation.cancel();
        };
        let first = query("first");
        let (left, ()) = tokio::join!(
            handler.invoke_with(&alpha, "search", Some(&first), &cancellation),
            leaving
        );
        assert_eq!(left.is_error, Some(true));
        let ask = async |identity: &CallIdentity, words: &str| {
            let given = query(words);
            handler
                .invoke_with(identity, "search", Some(&given), &CancellationToken::new())
                .await
        };
        assert!(problems_in(&ask(&beta, "second").await).is_empty());
        let told = ask(&alpha, "third").await;
        assert_eq!(
            problems_in(&told),
            [("failed".to_owned(), "call.cut_off".to_owned())]
        );
        let body = told.structured_content.expect("body");
        let problem = &body["problems"][0];
        let message = problem["message"].as_str().expect("message");
        assert!(message.contains("after 1 paid request"), "{message}");
        assert_eq!(problem["nextCall"]["tool"], "usage");
        assert!(problems_in(&ask(&alpha, "fourth").await).is_empty());
        let row = handler.context().ledger.totals().expect("totals");
        assert_eq!(row.credits, 4, "the cut off call is counted once");
    }

    #[tokio::test]
    async fn a_refused_key_and_an_empty_account_are_told_until_a_call_works_again() {
        for (status, message, code) in [
            (401, "Unauthorized.", "api_key.refused"),
            (400, "Not enough credits", "serper.no_credits"),
        ] {
            let upstream = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::path("/search"))
                .respond_with(
                    wiremock::ResponseTemplate::new(status)
                        .set_body_json(serde_json::json!({"message": message})),
                )
                .up_to_n_times(1)
                .mount(&upstream)
                .await;
            let (handler, _scratch) = handler_at("told-account", &upstream.uri());
            let identity = CallIdentity::default();
            let ask = async |words: &str| {
                let given = query(words);
                handler
                    .invoke_with(&identity, "search", Some(&given), &CancellationToken::new())
                    .await
            };
            assert_eq!(ask("first").await.is_error, Some(true));
            let usage = handler
                .invoke_with(&identity, "usage", None, &CancellationToken::new())
                .await;
            let body = usage.structured_content.expect("body");
            let problem = &body["problems"][0];
            assert_eq!(problem["level"], "failed", "{body}");
            assert_eq!(problem["code"], code, "{body}");
            wiremock::Mock::given(wiremock::matchers::path("/search"))
                .respond_with(
                    wiremock::ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"organic": []})),
                )
                .mount(&upstream)
                .await;
            let healed = ask("second").await;
            assert!(
                problems_in(&healed).contains(&("recovered".to_owned(), code.to_owned())),
                "{healed:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_ledger_that_cannot_be_written_is_told_and_its_end_too() {
        let (handler, _scratch) = handler_at("told-ledger", "http://127.0.0.1:9");
        let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
        let blocked = ledger_dir.join("calls.reservations.jsonl.tmp");
        std::fs::create_dir(&blocked).expect("a folder where the claim copy goes");
        let context = handler.context();
        assert!(context.ledger.reserve(crate::Credits::new(1)).is_err());
        tools::note_conditions(&context);
        let session = work_states::Sessions::default();
        let told = |caller| session.take_news(&ledger_dir, caller, &|_| true);
        let notes = told(None);
        assert_eq!(notes[0].code, "ledger.unwritten", "{notes:?}");
        assert!(notes[0].message.contains("writing the ledger fails: "));
        std::fs::remove_dir(&blocked).expect("free again");
        drop(
            context
                .ledger
                .reserve(crate::Credits::new(1))
                .expect("a claim"),
        );
        let record = crate::ledger::CallRecord::default();
        context.ledger.append(record).expect("a row");
        tools::note_conditions(&context);
        assert_eq!(told(None)[0].level, work_states::ProblemLevel::Recovered);
    }
}
