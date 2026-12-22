mod auth;
mod gate;
mod hosts;
mod listener;
mod metrics;
mod readiness;
#[cfg(test)]
mod test_support;
mod watchdog;

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{OriginalUri, Request};
use axum::http::header::{ALLOW, CONTENT_TYPE, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Router, middleware};
use rmcp::transport::StreamableHttpServerConfig;
use rmcp::transport::StreamableHttpService;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tower_http::timeout::RequestBodyDeadlineLayer;

use super::signals::StopRequests;
use super::{Metrics, OwnserpHandler, PROTOCOL_VERSIONS, rest, rest_problem};
use crate::caller_policy::CallerPolicy;
use crate::client::call_deadline;
use crate::config::{Settings, bind_is_loopback};
use crate::error::{Error, Result, code};
use crate::sync::lock;
use crate::utc::unix_now;

use auth::{AuthLog, Credentials, FailedAuth};
use gate::{CallerGate, RateLimiter};
use listener::{LimitedListener, ListenerLimits, connection_service};
use metrics::HttpMetrics;
use readiness::readyz;

pub(super) use auth::Caller;
pub(super) use gate::request_id_of;

pub(super) const MAX_BODY_BYTES: usize = 1024 * 1024;
const HEADER_READ_SECS: u64 = 10;
pub(super) const MAX_CONCURRENT_REQUESTS: usize = 128;
pub(super) const BODY_DEADLINE_SECS: u64 = 30;
const READY_DRAIN_SECS: u64 = 3;
const SHUTDOWN_GRACE_SECS: u64 = 10;
const SHUTDOWN_CLOSE_SECS: u64 = 3;
const IDLE_POLL_MS: u64 = 50;
const READINESS_LOG_SECS: u64 = 60;
const TOKEN_STORE_UNREADABLE_MESSAGE: &str = "the token store has not been read for over 60 seconds, so store tokens are refused; static tokens still work";
const TOKEN_STORE_UNREADABLE_REMEDY: &str = "The operator runs `ownserp doctor` on the server host: it names why the token store does not read. Check that the store file is owner-only (chmod 600), owned by the user that runs the server, in a folder only that user can write (chmod 700), and holds valid token store JSON, and that no store token has the name of a static token in OWNSERP_BEARER_TOKENS or the bearer token file. The server rereads the store every second, and /readyz answers 200 again once it reads; static tokens keep working meanwhile.";
const PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";
const PROTOCOL_VERSION_REMEDY: &str = "Send one of the versions in supportedVersions as the MCP-Protocol-Version header, or leave the header out and let initialize agree on a version.";
const PROTOCOL_BODY_REMEDY: &str = "Send one complete JSON-RPC 2.0 message as the body with POST, and send MCP-Protocol-Version only with a version this server supports.";
const PROTOCOL_METHOD_REMEDY: &str = "Send MCP messages to this endpoint with POST.";
const PROTOCOL_ACCEPT_REMEDY: &str =
    "Send Accept: application/json, text/event-stream with every MCP request.";
const PROTOCOL_MEDIA_REMEDY: &str =
    "Send the JSON-RPC message with Content-Type: application/json.";
const PROTOCOL_OTHER_REMEDY: &str = "Fix the request the message names and send it again.";
const INTERNAL_REMEDY: &str = "The server failed while handling this request. Send it again later, and quote the id in instance when you report it to the operator.";
const PROTOCOL_DETAIL_CHARS: usize = 300;
const STALL_EXIT_SECS: u64 = 60;
static REQUEST_ID_FALLBACK: AtomicU64 = AtomicU64::new(0);

type McpService = StreamableHttpService<OwnserpHandler, NeverSessionManager>;

#[derive(Clone)]
struct Clock {
    instant: Arc<dyn Fn() -> Instant + Send + Sync>,
    unix: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl Clock {
    fn system() -> Self {
        Self {
            instant: Arc::new(Instant::now),
            unix: Arc::new(unix_now),
        }
    }

    fn now(&self) -> Instant {
        (self.instant)()
    }

    fn unix_secs(&self) -> u64 {
        (self.unix)()
    }
}

#[derive(Clone)]
pub(super) struct HttpState {
    credentials: Arc<Credentials>,
    metrics: Arc<Metrics>,
    pub(super) http_metrics: Arc<HttpMetrics>,
    failed_auth: Arc<FailedAuth>,
    auth_log: Arc<AuthLog>,
    gate: Arc<Semaphore>,
    caller_gate: Option<Arc<CallerGate>>,
    rate_limiter: Option<Arc<RateLimiter>>,
    clock: Clock,
    readiness_log: Arc<LogLimiter>,
    draining: Arc<AtomicBool>,
    accepted_hosts: Arc<hosts::AcceptedHosts>,
    request_deadline: Duration,
    body_deadline: Duration,
    pub(super) handler: OwnserpHandler,
}

#[derive(Clone)]
struct Shared {
    http_metrics: Arc<HttpMetrics>,
    draining: Arc<AtomicBool>,
    gate: Arc<Semaphore>,
    gate_capacity: usize,
}

impl Shared {
    fn new(max_concurrent_requests: usize) -> Self {
        Self {
            http_metrics: Arc::default(),
            draining: Arc::default(),
            gate: Arc::new(Semaphore::new(max_concurrent_requests)),
            gate_capacity: max_concurrent_requests,
        }
    }
}

struct InFlight {
    gate: Arc<Semaphore>,
    gate_capacity: usize,
    calls: Arc<Metrics>,
}

impl InFlight {
    fn idle(&self) -> bool {
        self.gate.available_permits() >= self.gate_capacity && self.calls.snapshot().2 <= 0
    }

    fn requests(&self) -> usize {
        self.gate_capacity
            .saturating_sub(self.gate.available_permits())
    }
}

#[derive(Debug, Clone, Copy)]
struct ShutdownTiming {
    drain: Duration,
    grace: Duration,
    close: Duration,
}

impl Default for ShutdownTiming {
    fn default() -> Self {
        Self {
            drain: Duration::from_secs(READY_DRAIN_SECS),
            grace: Duration::from_secs(SHUTDOWN_GRACE_SECS),
            close: Duration::from_secs(SHUTDOWN_CLOSE_SECS),
        }
    }
}

impl ShutdownTiming {
    const fn for_load(self, is_idle_on_loopback: bool) -> Self {
        if is_idle_on_loopback {
            Self {
                drain: Duration::ZERO,
                ..self
            }
        } else {
            self
        }
    }
}

#[derive(Debug, Default)]
struct LogWindow {
    last: Option<Instant>,
    suppressed: u64,
}

#[derive(Debug)]
struct LogLimiter {
    interval: Duration,
    window: Mutex<LogWindow>,
}

impl LogLimiter {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            window: Mutex::new(LogWindow::default()),
        }
    }

    fn admit(&self, now: Instant) -> Option<u64> {
        let mut window = lock(&self.window);
        let open = window
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval);
        if open {
            let suppressed = window.suppressed;
            window.last = Some(now);
            window.suppressed = 0;
            Some(suppressed)
        } else {
            window.suppressed = window.suppressed.saturating_add(1);
            None
        }
    }
}

fn full_path(request: &Request) -> &str {
    request
        .extensions()
        .get::<OriginalUri>()
        .map_or_else(|| request.uri().path(), |uri| uri.path())
}

fn refusal(error: Error, instance: Option<&str>, retry_after_secs: Option<u64>) -> Response {
    let mut body = error.to_json();
    if let (Some(seconds), Value::Object(members)) = (retry_after_secs, &mut body) {
        members.insert("retryAfterSecs".to_owned(), json!(seconds));
    }
    rest_problem::problem(&body, instance)
}

async fn refuse_method(request: Request) -> Response {
    rest::method_refused("GET, HEAD", request_id_of(&request).as_deref())
}

fn take_slot<K: Eq + Hash>(held: &mut HashMap<K, usize>, key: K, limit: usize) -> bool {
    let count = held.entry(key).or_insert(0);
    if *count >= limit {
        return false;
    }
    *count = count.saturating_add(1);
    true
}

fn release_slot<K: Eq + Hash>(held: &mut HashMap<K, usize>, key: &K) {
    if let Some(count) = held.get_mut(key) {
        *count = count.saturating_sub(1);
        if *count == 0 {
            held.remove(key);
        }
    }
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0)
}

pub(super) fn mint_request_id() -> String {
    let mut bytes = [0_u8; 16];
    let random = if getrandom::fill(&mut bytes).is_ok() {
        u128::from_be_bytes(bytes)
    } else {
        let sequence = REQUEST_ID_FALLBACK.fetch_add(1, Ordering::Relaxed);
        (unix_nanos() << 64) ^ u128::from(sequence)
    };
    uuid_v7(unix_nanos() / 1_000_000, random)
}

fn uuid_v7(unix_millis: u128, random: u128) -> String {
    const MILLIS: u128 = 0xFFFF_FFFF_FFFF;
    const RAND_A: u128 = 0xFFF;
    const RAND_B: u128 = (1 << 62) - 1;
    let value = ((unix_millis & MILLIS) << 80)
        | (0x7 << 76)
        | (((random >> 64) & RAND_A) << 64)
        | (0b10 << 62)
        | (random & RAND_B);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        value >> 96,
        (value >> 80) & 0xFFFF,
        (value >> 64) & 0xFFFF,
        (value >> 48) & 0xFFFF,
        value & MILLIS
    )
}

pub(super) fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.char_indices().all(|(index, character)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                character == '-'
            } else {
                character.is_ascii_hexdigit()
            }
        })
}

fn token_store_refusal() -> Error {
    Error::Refused {
        code: code::TOKEN_STORE_UNREADABLE,
        message: TOKEN_STORE_UNREADABLE_MESSAGE.to_owned(),
        remedy: TOKEN_STORE_UNREADABLE_REMEDY,
    }
}

#[cfg(test)]
pub(super) fn app(handler: OwnserpHandler, settings: &Settings) -> Router {
    build_app(handler, settings, Shared::new(MAX_CONCURRENT_REQUESTS))
}

fn build_app(handler: OwnserpHandler, settings: &Settings, shared: Shared) -> Router {
    let state = build_state(settings, handler, shared);
    let service = mcp_service(&state);
    Router::<HttpState>::new()
        .route(rest::HEALTHZ_PATH, get(healthz).fallback(refuse_method))
        .route(rest::STARTUPZ_PATH, get(healthz).fallback(refuse_method))
        .route(rest::READYZ_PATH, get(readyz).fallback(refuse_method))
        .with_state(state.clone())
        .merge(protected_router(state.clone(), service))
        .layer(middleware::from_fn(problem_fallback))
        .layer(middleware::from_fn(gate::assign_request_id))
        .layer(middleware::from_fn_with_state(state, metrics::track_route))
        .layer(middleware::from_fn(security_headers))
}

fn build_state(settings: &Settings, handler: OwnserpHandler, shared: Shared) -> HttpState {
    let credentials = Credentials::from_settings(settings);
    let caller_gate = credentials
        .may_name_several_callers()
        .then(|| Arc::new(CallerGate::new(shared.gate_capacity)));
    HttpState {
        credentials: Arc::new(credentials),
        metrics: handler.metrics(),
        http_metrics: shared.http_metrics,
        failed_auth: Arc::new(FailedAuth::default()),
        auth_log: Arc::default(),
        gate: shared.gate,
        caller_gate,
        rate_limiter: RateLimiter::new(settings.rate_limit_per_minute()).map(Arc::new),
        clock: Clock::system(),
        readiness_log: Arc::new(LogLimiter::new(Duration::from_secs(READINESS_LOG_SECS))),
        draining: shared.draining,
        accepted_hosts: Arc::new(hosts::AcceptedHosts::new(
            settings.bind(),
            settings.allowed_hosts(),
        )),
        request_deadline: longest_call_deadline(settings),
        body_deadline: Duration::from_secs(BODY_DEADLINE_SECS),
        handler,
    }
}

fn mcp_service(state: &HttpState) -> McpService {
    let mut config = StreamableHttpServerConfig::default();
    config.json_response = true;
    config.legacy_session_mode = false;
    config.max_request_body_bytes = MAX_BODY_BYTES;
    // require_host and reject_origin already checked every request that reaches this service.
    config.allowed_hosts = Vec::new();
    let handler = state.handler.clone();
    StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

fn protected_router(state: HttpState, service: McpService) -> Router {
    Router::new()
        .route(
            rest::METRICS_PATH,
            get(metrics::metrics_handler).fallback(refuse_method),
        )
        .nest(rest::REST_PREFIX, rest::router())
        .route(rest::REST_ROOT_SLASH_PATH, any(rest::no_route))
        .fallback_service(service)
        .layer(middleware::from_fn(require_protocol_version))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            gate::count_mcp_tool_calls,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            gate::gate_requests,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_bearer,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            hosts::require_host,
        ))
        .layer(middleware::from_fn(hosts::reject_origin))
        .layer(RequestBodyDeadlineLayer::new(state.body_deadline))
        .with_state(state)
}

/// Serves MCP over Streamable HTTP, plus the REST routes, on the configured address until shutdown.
pub async fn serve_http(settings: Settings) -> Result<()> {
    let bind = settings.bind().to_owned();
    serve_until_stopped(settings, async move {
        TcpListener::bind(bind).await.map_err(|error| Error::Io {
            context: "binding the HTTP listener",
            source: error,
        })
    })
    .await
}

#[doc(hidden)]
pub async fn serve_http_on(listener: TcpListener, settings: Settings) -> Result<()> {
    serve_until_stopped(settings, std::future::ready(Ok(listener))).await
}

async fn serve_until_stopped(
    settings: Settings,
    listener: impl Future<Output = Result<TcpListener>>,
) -> Result<()> {
    let stops = StopRequests::listen();
    let handler = tokio::select! {
        handler = start_handler(&settings) => handler?,
        () = stops.first.cancelled() => return Ok(()),
    };
    serve_listener(
        listener.await?,
        handler,
        &settings,
        ShutdownTiming::default(),
        stops.first.cancelled(),
        stops.second.cancelled(),
    )
    .await
}

async fn start_handler(settings: &Settings) -> Result<OwnserpHandler> {
    if let Some(refusal) = joined_refusal(settings.http_refusals()) {
        return Err(refusal);
    }
    let loading = settings.clone();
    let callers = tokio::task::spawn_blocking(move || CallerPolicy::load(&loading))
        .await
        .map_err(|error| Error::Io {
            context: "loading the caller policy",
            source: std::io::Error::other(error),
        })??;
    let request_deadline = call_deadline(settings.request_timeout_secs());
    let handler = OwnserpHandler::start(settings.clone(), request_deadline)
        .await?
        .with_callers(callers);
    crate::caller_policy::keep_fresh(&handler.callers);
    Ok(handler)
}

fn joined_refusal(refusals: Vec<Error>) -> Option<Error> {
    if refusals.is_empty() {
        return None;
    }
    let messages: Vec<String> = refusals
        .into_iter()
        .map(|refusal| match refusal {
            Error::Config(message) => message,
            other => other.to_string(),
        })
        .collect();
    Some(Error::Config(messages.join("; ")))
}

fn listener_is_loopback(listener: &TcpListener) -> bool {
    listener
        .local_addr()
        .is_ok_and(|address| bind_is_loopback(&address.to_string()))
}

fn warn_about_open_spending(settings: &Settings) {
    if !settings.spending_is_capped() {
        tracing::warn!(bind = %settings.bind(), "{}", Settings::UNCAPPED_SPEND_WARNING);
    }
}

async fn serve_listener(
    listener: TcpListener,
    handler: OwnserpHandler,
    settings: &Settings,
    timing: ShutdownTiming,
    shutdown: impl Future<Output = ()>,
    second_shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let is_loopback = listener_is_loopback(&listener);
    warn_about_open_spending(settings);
    let cancel = handler.cancellation_token();
    let shared = Shared::new(MAX_CONCURRENT_REQUESTS);
    let in_flight = InFlight {
        gate: Arc::clone(&shared.gate),
        gate_capacity: shared.gate_capacity,
        calls: handler.metrics(),
    };
    let flusher = handler.clone();
    let _watchdog = watchdog::Watchdog::start(Duration::from_secs(STALL_EXIT_SECS));
    let app = build_app(handler, settings, shared.clone());
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let listener = LimitedListener::new(
        listener,
        Duration::from_secs(HEADER_READ_SECS),
        ListenerLimits::default(),
        Arc::clone(&shared.http_metrics),
    );
    let server =
        axum::serve(listener, connection_service(app)).with_graceful_shutdown(async move {
            let _ = stop_rx.changed().await;
        });
    let mut handle = tokio::spawn(async move { server.await });
    let outcome = tokio::select! {
        result = &mut handle => http_result(result),
        () = shutdown => {
            let timing = timing.for_load(is_loopback && in_flight.idle());
            let stopped = tokio::select! {
                stopped = drain_and_stop(&mut handle, &shared, &in_flight, timing, &cancel, &stop_tx) => {
                    Some(stopped)
                }
                () = second_shutdown => None,
            };
            match stopped {
                Some(stopped) => stopped,
                None => {
                    stop_now(&mut handle, &cancel).await;
                    Ok(())
                }
            }
        }
    };
    flusher.flush_ledger().await;
    outcome
}

async fn stop_now(handle: &mut JoinHandle<std::io::Result<()>>, cancel: &CancellationToken) {
    tracing::warn!("{}", super::SECOND_STOP_NOTICE);
    cancel.cancel();
    handle.abort();
    let _ = handle.await;
}

async fn drain_and_stop(
    handle: &mut JoinHandle<std::io::Result<()>>,
    shared: &Shared,
    in_flight: &InFlight,
    timing: ShutdownTiming,
    cancel: &CancellationToken,
    stop: &watch::Sender<bool>,
) -> Result<()> {
    begin_shutdown(&shared.draining, timing.drain, stop).await;
    if !wait_for_idle(in_flight, timing.grace).await {
        tracing::warn!(
            grace_secs = timing.grace.as_secs(),
            requests = in_flight.requests(),
            calls = in_flight.calls.snapshot().2,
            "shutdown grace period elapsed with work still running; cancelling it"
        );
    }
    cancel.cancel();
    match tokio::time::timeout(timing.close, &mut *handle).await {
        Ok(result) => http_result(result),
        Err(_) => {
            tracing::warn!(
                close_secs = timing.close.as_secs(),
                "connections were still open after the calls were cancelled; closing them"
            );
            handle.abort();
            let _ = handle.await;
            Ok(())
        }
    }
}

async fn begin_shutdown(draining: &AtomicBool, drain: Duration, stop: &watch::Sender<bool>) {
    draining.store(true, Ordering::SeqCst);
    tracing::info!(
        drain_secs = drain.as_secs(),
        "shutting down: /readyz now answers 503; new connections are accepted until the drain ends, then running calls get the grace period to finish"
    );
    tokio::time::sleep(drain).await;
    let _ = stop.send(true);
}

async fn wait_for_idle(in_flight: &InFlight, grace: Duration) -> bool {
    let settled = async {
        while !in_flight.idle() {
            tokio::time::sleep(Duration::from_millis(IDLE_POLL_MS)).await;
        }
    };
    tokio::time::timeout(grace, settled).await.is_ok()
}

fn http_result(
    result: std::result::Result<std::io::Result<()>, tokio::task::JoinError>,
) -> Result<()> {
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(Error::Io {
            context: "serving HTTP",
            source: error,
        }),
        Err(error) => Err(Error::Io {
            context: "waiting for the HTTP server task",
            source: std::io::Error::other(error),
        }),
    }
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        axum::http::header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn require_protocol_version(request: Request, next: Next) -> Response {
    if !gate::is_mcp_path(full_path(&request)) {
        return next.run(request).await;
    }
    let Some(value) = request.headers().get(PROTOCOL_VERSION_HEADER) else {
        return next.run(request).await;
    };
    let requested = value.to_str().ok();
    let served = requested.is_some_and(|requested| {
        PROTOCOL_VERSIONS
            .iter()
            .any(|version| version.as_str() == requested)
    });
    if served {
        return next.run(request).await;
    }
    unsupported_protocol_version(requested, request_id_of(&request).as_deref())
}

fn unsupported_protocol_version(requested: Option<&str>, instance: Option<&str>) -> Response {
    let supported: Vec<&str> = PROTOCOL_VERSIONS
        .iter()
        .map(rmcp::model::ProtocolVersion::as_str)
        .collect();
    let named = requested.map_or_else(
        || "a value that is not text".to_owned(),
        |requested| crate::text::clean(requested, 64),
    );
    let mut body = Error::Refused {
        code: code::BAD_REQUEST,
        message: format!(
            "the MCP-Protocol-Version header names {named}, which this server does not serve; it serves {}",
            supported.join(", ")
        ),
        remedy: PROTOCOL_VERSION_REMEDY,
    }
    .to_json();
    if let Value::Object(members) = &mut body {
        members.insert("supportedVersions".to_owned(), json!(supported));
    }
    rest_problem::problem_with_status(StatusCode::BAD_REQUEST, "Bad request", &body, instance)
}

async fn problem_fallback(request: Request, next: Next) -> Response {
    let instance = request_id_of(&request);
    let response = next.run(request).await;
    let status = response.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return response;
    }
    let media = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if media == rest_problem::PROBLEM_CONTENT_TYPE || media == "application/json" {
        return response;
    }
    protocol_problem(response, instance.as_deref()).await
}

async fn protocol_problem(answer: Response, instance: Option<&str>) -> Response {
    let status = answer.status();
    let (parts, body) = answer.into_parts();
    let bytes = axum::body::to_bytes(body, 2048).await.unwrap_or_default();
    let said = crate::text::clean(
        String::from_utf8_lossy(&bytes).trim(),
        PROTOCOL_DETAIL_CHARS,
    );
    let (code, title, remedy) = protocol_refusal(status, &said);
    let message = if said.is_empty() || status.is_server_error() {
        title.to_ascii_lowercase()
    } else {
        said
    };
    let error = Error::Refused {
        code,
        message,
        remedy,
    };
    let mut rewritten =
        rest_problem::problem_with_status(status, title, &error.to_json(), instance);
    for name in [ALLOW, RETRY_AFTER, WWW_AUTHENTICATE] {
        for value in parts.headers.get_all(&name) {
            rewritten.headers_mut().append(name.clone(), value.clone());
        }
    }
    rewritten
}

fn protocol_refusal(status: StatusCode, said: &str) -> (&'static str, &'static str, &'static str) {
    if status.is_server_error() {
        return (code::INTERNAL_ERROR, "Internal error", INTERNAL_REMEDY);
    }
    if status == StatusCode::FORBIDDEN {
        return if said.to_ascii_lowercase().contains("origin") {
            (code::ORIGIN_REFUSED, "Origin refused", hosts::ORIGIN_REMEDY)
        } else {
            (code::HOST_REFUSED, "Host refused", hosts::HOST_REMEDY)
        };
    }
    let remedy = match status {
        StatusCode::BAD_REQUEST => PROTOCOL_BODY_REMEDY,
        StatusCode::METHOD_NOT_ALLOWED => PROTOCOL_METHOD_REMEDY,
        StatusCode::NOT_ACCEPTABLE => PROTOCOL_ACCEPT_REMEDY,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => PROTOCOL_MEDIA_REMEDY,
        _ => PROTOCOL_OTHER_REMEDY,
    };
    (
        code::BAD_REQUEST,
        rest_problem::request_title(status),
        remedy,
    )
}

fn longest_call_deadline(settings: &Settings) -> Duration {
    crate::tools::specs::enabled_specs(settings)
        .into_iter()
        .map(|spec| spec.call_deadline(settings))
        .fold(
            call_deadline(settings.request_timeout_secs()),
            Duration::max,
        )
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        ALPHA, KEY_ENV, answer_to, full_app, get_with, handler_against, json_of, ledger_rows,
        read_until_closed, upstream_count, wait_until,
    };
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::server::test_support::test_settings;
    use crate::test_upstream::delayed_search_upstream;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::header::RETRY_AFTER;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tower::ServiceExt;

    const NEWER_ROW: &[u8] = b"{\"v\":9,\"lane\":\"x\"}\n";
    const PROBE_ID: &str = "0199c1d2-7c3e-7b4a-9f10-5e2d8a4b6c01";
    const MINIMAL_PROBLEM_KEYS: [&str; 5] = ["code", "detail", "status", "title", "type"];
    const BUDGET_PROFILE: &str = "session_budget_credits = 1000\n";
    pub(super) const SPEND_CAP_TOKENS: (&str, &str) = (
        "OWNSERP_BEARER_TOKENS",
        "alpha:alpha-token-0918273645akblcmdneofpgqhr",
    );
    const QUICK_STOP: ShutdownTiming = ShutdownTiming {
        drain: Duration::ZERO,
        grace: Duration::from_secs(10),
        close: Duration::from_secs(3),
    };

    pub(super) struct Answer {
        pub(super) status: u16,
        content_type: Option<String>,
        pub(super) body: String,
    }

    impl Answer {
        fn json(&self) -> Value {
            serde_json::from_str(&self.body).expect("json body")
        }
    }

    fn ledger_file(settings: &Settings) -> std::path::PathBuf {
        settings.ledger_dir().join("calls.jsonl")
    }

    fn add_a_newer_row(path: &std::path::Path) -> u64 {
        let length = std::fs::metadata(path).expect("ledger metadata").len();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open the ledger");
        std::io::Write::write_all(&mut file, NEWER_ROW).expect("write a newer row");
        length
    }

    fn repair_tail(path: &std::path::Path, length: u64) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open the ledger")
            .set_len(length)
            .expect("repair the ledger");
    }

    pub(super) fn assert_minimal_problem(answer: &Answer, code: &str, hidden: &[&str]) {
        assert_eq!(answer.status, 503, "{}", answer.body);
        assert_eq!(
            answer.content_type.as_deref(),
            Some(rest_problem::PROBLEM_CONTENT_TYPE)
        );
        let body = answer.json();
        assert_eq!(body["code"], code, "{body}");
        assert_eq!(body["status"], 503);
        assert_eq!(
            body["detail"], body["title"],
            "the detail is only the title"
        );
        let mut keys: Vec<&str> = body
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, MINIMAL_PROBLEM_KEYS, "{body}");
        let title = body["title"].as_str().unwrap_or_default();
        let name = code.trim_start_matches("ownserp.");
        let lowered = answer
            .body
            .replace(name, "")
            .replace(title, "")
            .to_lowercase();
        for text in hidden
            .iter()
            .chain(&["keychain", "hash chain", "unreadable"])
        {
            assert!(
                !lowered.contains(&text.to_lowercase()),
                "{text} leaked: {}",
                answer.body
            );
        }
    }

    pub(super) async fn ask(router: &Router, path: &str) -> Answer {
        ask_as(router, path, None).await
    }

    async fn ask_as(router: &Router, path: &str, token: Option<&str>) -> Answer {
        let response = router
            .clone()
            .oneshot(get_with(path, token))
            .await
            .expect("response");
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY_BYTES)
            .await
            .expect("body");
        Answer {
            status,
            content_type,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn exchange(address: SocketAddr, method: &str, path: &str, body: &str) -> Answer {
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {ALPHA}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(raw.as_bytes()).await.expect("write");
        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut received))
            .await
            .expect("the answer took too long")
            .expect("read");
        let text = String::from_utf8_lossy(&received).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").expect("header terminator");
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status line");
        let content_type = head.lines().find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.trim().to_owned())
        });
        Answer {
            status,
            content_type,
            body: body.to_owned(),
        }
    }

    async fn start(
        handler: OwnserpHandler,
        settings: Settings,
        shutdown: impl Future<Output = ()> + Send + 'static,
        timing: ShutdownTiming,
    ) -> (SocketAddr, JoinHandle<Result<()>>) {
        start_with_two_signals(handler, settings, shutdown, std::future::pending(), timing).await
    }

    async fn start_with_two_signals(
        handler: OwnserpHandler,
        settings: Settings,
        first: impl Future<Output = ()> + Send + 'static,
        second: impl Future<Output = ()> + Send + 'static,
        timing: ShutdownTiming,
    ) -> (SocketAddr, JoinHandle<Result<()>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            serve_listener(listener, handler, &settings, timing, first, second).await
        });
        (address, server)
    }

    fn search_request() -> String {
        let body = r#"{"q": "apple"}"#;
        format!(
            "POST {}/search HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {ALPHA}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            rest::REST_PREFIX,
            body.len()
        )
    }

    fn expected_readiness(
        is_draining: bool,
        has_key: bool,
        is_healthy: bool,
    ) -> Option<&'static str> {
        if is_draining {
            Some(code::SHUTTING_DOWN)
        } else if !has_key {
            Some(code::AUTH_MISSING)
        } else if !is_healthy {
            Some(code::LEDGER_FAULT)
        } else {
            None
        }
    }

    #[tokio::test]
    async fn readyz_is_open_and_answers_only_a_minimal_problem() {
        let scratch = ScratchDir::new("readyz");
        let (router, shared) = full_app(
            &scratch,
            &[(
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0918273645akblcmdneofpgqhr",
            )],
            MAX_CONCURRENT_REQUESTS,
        );
        let keyless = router
            .clone()
            .oneshot(get_with("/readyz", None))
            .await
            .expect("response");
        assert_eq!(keyless.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            keyless.headers().get(axum::http::header::CONTENT_TYPE),
            Some(&HeaderValue::from_static(
                rest_problem::PROBLEM_CONTENT_TYPE
            ))
        );
        let body = json_of(keyless).await;
        assert_eq!(body["code"], "ownserp.auth_missing");
        assert_eq!(body["title"], "API key missing");
        for hidden in ["causes", "message", "remedy", "isRetryable"] {
            assert!(body.get(hidden).is_none(), "{hidden} leaked: {body}");
        }
        let metrics = router
            .clone()
            .oneshot(get_with("/metrics", None))
            .await
            .expect("response");
        assert_eq!(metrics.status(), StatusCode::UNAUTHORIZED);
        let detailed = router
            .clone()
            .oneshot(get_with("/metrics", Some(ALPHA)))
            .await
            .expect("response");
        let detailed = json_of(detailed).await;
        assert_eq!(detailed["readiness"]["ready"], false);
        assert_eq!(
            detailed["readiness"]["problem"]["code"],
            "ownserp.auth_missing"
        );
        assert!(detailed["readiness"]["problem"]["remedy"].is_string());
        shared.draining.store(true, Ordering::SeqCst);
        let draining = router
            .oneshot(get_with("/readyz", None))
            .await
            .expect("response");
        assert_eq!(draining.status(), StatusCode::SERVICE_UNAVAILABLE);
        let draining = json_of(draining).await;
        assert_eq!(draining["code"], "ownserp.shutting_down");
        assert!(draining.get("message").is_none(), "{draining}");
    }

    #[test]
    fn the_openapi_minimal_problem_requires_exactly_the_members_readyz_sends() {
        let document = crate::server::openapi::document(&[]);
        let schema = &document["components"]["schemas"]["MinimalProblem"];
        let mut required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        required.sort_unstable();
        assert_eq!(required, MINIMAL_PROBLEM_KEYS);
        let refusal = &document["paths"]["/readyz"]["get"]["responses"]["503"]["$ref"];
        assert_eq!(refusal, "#/components/responses/MinimalProblem");
    }

    #[tokio::test]
    async fn every_response_carries_the_security_headers() {
        let scratch = ScratchDir::new("security-headers");
        let (router, _) = full_app(
            &scratch,
            &[
                KEY_ENV,
                (
                    "OWNSERP_BEARER_TOKENS",
                    "alpha:alpha-token-0918273645akblcmdneofpgqhr",
                ),
            ],
            MAX_CONCURRENT_REQUESTS,
        );
        let expected_status = [
            ("/healthz", StatusCode::OK),
            ("/startupz", StatusCode::OK),
            ("/readyz", StatusCode::OK),
            ("/metrics", StatusCode::UNAUTHORIZED),
            ("/v1/nope", StatusCode::UNAUTHORIZED),
        ];
        for (path, status) in expected_status {
            let response = router
                .clone()
                .oneshot(get_with(path, None))
                .await
                .expect("response");
            assert_eq!(response.status(), status, "{path}");
            let headers = response.headers();
            assert_eq!(
                headers.get("x-frame-options"),
                Some(&HeaderValue::from_static("DENY")),
                "{path}"
            );
            assert_eq!(
                headers.get(axum::http::header::REFERRER_POLICY),
                Some(&HeaderValue::from_static("no-referrer")),
                "{path}"
            );
            assert_eq!(
                headers.get("x-content-type-options"),
                Some(&HeaderValue::from_static("nosniff")),
                "{path}"
            );
            assert_eq!(
                headers.get(axum::http::header::CACHE_CONTROL),
                Some(&HeaderValue::from_static("no-store")),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn every_refusal_of_a_protected_route_is_a_documented_status() {
        let scratch = ScratchDir::new("documented-statuses");
        let (router, _) = full_app(
            &scratch,
            &[KEY_ENV, SPEND_CAP_TOKENS],
            MAX_CONCURRENT_REQUESTS,
        );
        let document = crate::server::openapi::document(&[]);
        let refusals = [
            (rest::METRICS_PATH, "get", vec![401, 403, 405]),
            (rest::TASK_PATH, "get", vec![401, 403, 404, 405]),
            (
                rest::TASK_CANCEL_PATH,
                "post",
                vec![401, 403, 405, 413, 422],
            ),
            (
                rest::MCP_PATH,
                "post",
                vec![202, 401, 403, 405, 406, 413, 415],
            ),
        ];
        for (path, method, expected) in refusals {
            let answers = &document["paths"][path][method]["responses"];
            let uri = path.replace("{taskId}", PROBE_ID);
            let method = method.to_ascii_uppercase();
            let mut seen = std::collections::BTreeSet::new();
            let oversized = " ".repeat(MAX_BODY_BYTES + 1);
            for (method, host, token, media, body) in [
                (
                    method.as_str(),
                    "localhost",
                    Some(ALPHA),
                    "application/json",
                    oversized.as_str(),
                ),
                (method.as_str(), "localhost", None, "application/json", "{}"),
                (
                    method.as_str(),
                    "evil.example",
                    Some(ALPHA),
                    "application/json",
                    "{}",
                ),
                ("PUT", "localhost", Some(ALPHA), "application/json", "{}"),
                (
                    method.as_str(),
                    "localhost",
                    Some(ALPHA),
                    "text/plain",
                    "[1]",
                ),
                (
                    method.as_str(),
                    "localhost",
                    Some(ALPHA),
                    "application/json",
                    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                ),
            ] {
                for (accept, length) in [
                    ("application/json, text/event-stream", None),
                    ("image/png", None),
                    ("application/json", Some("99999999")),
                ] {
                    let mut request = HttpRequest::builder()
                        .method(method)
                        .uri(&uri)
                        .header(axum::http::header::HOST, host)
                        .header(axum::http::header::ACCEPT, accept)
                        .header(axum::http::header::CONTENT_TYPE, media);
                    if let Some(token) = token {
                        request = request
                            .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"));
                    }
                    if let Some(length) = length {
                        request = request.header(axum::http::header::CONTENT_LENGTH, length);
                    }
                    let request = request.body(Body::from(body.to_owned())).expect("request");
                    let response = router.clone().oneshot(request).await.expect("response");
                    let status = response.status().as_u16();
                    assert!(
                        answers[status.to_string()].is_object(),
                        "{method} {path} answers {status}, which the document does not name"
                    );
                    seen.insert(status);
                }
            }
            for status in expected {
                assert!(
                    seen.contains(&status),
                    "{path} never answered {status}: {seen:?}"
                );
            }
        }
    }

    fn probe_request(method: &str, path: &str, request_id: Option<&str>) -> HttpRequest<Body> {
        let mut builder = HttpRequest::builder()
            .method(method)
            .uri(path)
            .header(axum::http::header::HOST, "localhost");
        if let Some(id) = request_id {
            builder = builder.header("x-request-id", id);
        }
        builder.body(Body::empty()).expect("request")
    }

    #[tokio::test]
    async fn every_health_answer_carries_a_request_id() {
        let scratch = ScratchDir::new("health-request-id");
        let (router, _) = full_app(&scratch, &[], MAX_CONCURRENT_REQUESTS);
        for (path, status) in [
            ("/healthz", StatusCode::OK),
            ("/startupz", StatusCode::OK),
            ("/readyz", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let echoed = router
                .clone()
                .oneshot(probe_request("GET", path, Some(PROBE_ID)))
                .await
                .expect("response");
            assert_eq!(echoed.status(), status, "{path}");
            assert_eq!(
                echoed.headers().get("x-request-id"),
                Some(&HeaderValue::from_static(PROBE_ID)),
                "{path}"
            );
            for sent in [None, Some("probe-7")] {
                let assigned = router
                    .clone()
                    .oneshot(probe_request("GET", path, sent))
                    .await
                    .expect("response");
                assert!(
                    assigned
                        .headers()
                        .get("x-request-id")
                        .and_then(|id| id.to_str().ok())
                        .is_some_and(is_uuid),
                    "{path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_wrong_method_on_an_operations_route_is_a_problem_that_names_the_allowed_ones() {
        let scratch = ScratchDir::new("operations-method");
        let (router, _) = full_app(
            &scratch,
            &[KEY_ENV, SPEND_CAP_TOKENS],
            MAX_CONCURRENT_REQUESTS,
        );
        for path in ["/healthz", "/startupz", "/readyz", "/metrics"] {
            let mut request = probe_request("POST", path, Some(PROBE_ID));
            request.headers_mut().insert(
                axum::http::header::AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {ALPHA}")).expect("header"),
            );
            let response = router.clone().oneshot(request).await.expect("response");
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
            assert_eq!(
                response.headers().get(axum::http::header::ALLOW),
                Some(&HeaderValue::from_static("GET, HEAD")),
                "{path}"
            );
            assert_eq!(
                response.headers().get(axum::http::header::CONTENT_TYPE),
                Some(&HeaderValue::from_static(
                    rest_problem::PROBLEM_CONTENT_TYPE
                )),
                "{path}"
            );
            let body = json_of(response).await;
            assert_eq!(body["status"], 405, "{path}");
            assert_eq!(body["title"], "Method not allowed", "{path}");
            assert_eq!(body["code"], code::BAD_REQUEST, "{path}");
            assert_eq!(
                body["message"], "invalid arguments: this route answers GET, HEAD only",
                "{path}"
            );
            assert_eq!(body["instance"], format!("urn:uuid:{PROBE_ID}"), "{path}");
        }
    }

    #[tokio::test]
    async fn the_shutdown_turns_readiness_off_before_it_stops_the_server() {
        let draining = AtomicBool::new(false);
        let (stop_tx, stop_rx) = watch::channel(false);
        let drain = Duration::from_millis(150);
        let shutdown = begin_shutdown(&draining, drain, &stop_tx);
        tokio::pin!(shutdown);
        let early = tokio::time::timeout(Duration::from_millis(50), &mut shutdown).await;
        assert!(early.is_err(), "the drain must wait");
        assert!(draining.load(Ordering::SeqCst));
        assert!(!*stop_rx.borrow());
        shutdown.await;
        assert!(*stop_rx.borrow());
    }

    #[tokio::test]
    async fn the_idle_wait_ends_when_the_last_request_and_call_end() {
        let gate = Arc::new(Semaphore::new(2));
        let calls = Arc::new(Metrics::default());
        let in_flight = InFlight {
            gate: Arc::clone(&gate),
            gate_capacity: 2,
            calls: Arc::clone(&calls),
        };
        assert!(in_flight.idle());
        let permit = Arc::clone(&gate).try_acquire_owned().expect("permit");
        let call = calls.begin_call();
        assert!(!in_flight.idle());
        assert_eq!(in_flight.requests(), 1);
        assert!(!wait_for_idle(&in_flight, Duration::from_millis(120)).await);
        drop(permit);
        assert!(!in_flight.idle(), "a detached call still counts");
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(call);
        });
        assert!(wait_for_idle(&in_flight, Duration::from_secs(5)).await);
        release.await.expect("release");
    }

    #[test]
    fn the_log_limiter_admits_one_line_per_interval_and_counts_the_rest() {
        let limiter = LogLimiter::new(Duration::from_secs(10));
        let start = Instant::now();
        assert_eq!(limiter.admit(start), Some(0));
        assert_eq!(limiter.admit(start + Duration::from_secs(1)), None);
        assert_eq!(limiter.admit(start + Duration::from_secs(9)), None);
        assert_eq!(limiter.admit(start + Duration::from_secs(10)), Some(2));
        assert_eq!(limiter.admit(start + Duration::from_secs(11)), None);
    }

    #[test]
    fn spending_is_uncapped_only_without_a_budget_and_a_ceiling() {
        let scratch = ScratchDir::new("uncapped");
        assert!(!test_settings(&scratch, &[], false).spending_is_capped());
        let scratch = ScratchDir::new("budget");
        std::fs::write(scratch.profile(), "session_budget_credits = 40\n").expect("profile");
        let budget = test_settings(&scratch, &[], false);
        assert!(budget.spending_is_capped());
    }

    #[test]
    fn spend_cap_every_startup_refusal_is_joined_into_one_error() {
        assert!(joined_refusal(Vec::new()).is_none());
        let joined = joined_refusal(vec![
            Error::Config("first".to_owned()),
            Error::Config("second".to_owned()),
        ])
        .expect("refusal");
        assert_eq!(joined.to_string(), "configuration: first; second");
    }

    #[tokio::test]
    async fn the_loopback_rule_reads_the_resolved_listener_address() {
        let loopback = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        assert!(listener_is_loopback(&loopback));
        if let Ok(ipv6) = TcpListener::bind("[::1]:0").await {
            assert!(listener_is_loopback(&ipv6));
        }
    }

    #[test]
    fn a_transport_failure_is_an_io_error_not_a_config_error() {
        let error = http_result(Ok(Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "address already in use",
        ))))
        .expect_err("must fail");
        assert_eq!(error.code(), "ownserp.internal_error");
    }

    #[tokio::test]
    async fn a_transport_refusal_carries_the_error_contract() {
        let response = refusal(
            Error::Refused {
                code: "ownserp.origin_refused",
                message: "no origin".to_owned(),
                remedy: "Connect over stdio.",
            },
            Some(PROBE_ID),
            Some(7),
        );
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("7"))
        );
        assert_eq!(
            response.headers().get(axum::http::header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/problem+json"))
        );
        let value = json_of(response).await;
        assert_eq!(value["retryAfterSecs"], 7);
        assert_eq!(value["type"], "tag:DevOps,2026:ownserp:origin_refused");
        assert_eq!(value["status"], 403);
        assert_eq!(value["detail"], "no origin");
        assert_eq!(value["instance"], format!("urn:uuid:{PROBE_ID}"));
        assert!(
            value["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty())
        );
        assert_eq!(value["code"], "ownserp.origin_refused");
        assert_eq!(value["message"], "no origin");
        assert_eq!(value["remedy"], "Connect over stdio.");
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_mid_call_still_leaves_one_ledger_row() {
        let scratch = ScratchDir::new("hangup");
        let upstream = delayed_search_upstream(Duration::from_millis(500), 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let ledger = ledger_file(&settings);
        let (address, server) = start(
            handler,
            settings,
            std::future::pending(),
            ShutdownTiming::default(),
        )
        .await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(search_request().as_bytes())
            .await
            .expect("write");
        let sent = Instant::now();
        while upstream_count(&upstream).await == 0 && sent.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            upstream_count(&upstream).await,
            1,
            "the call reached upstream"
        );
        drop(stream);
        wait_until(Duration::from_secs(5), || !ledger_rows(&ledger).is_empty()).await;
        assert_eq!(upstream_count(&upstream).await, 1);
        let rows = ledger_rows(&ledger);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "error:ownserp.cancelled");
        assert!(rows[0]["credits_actual"].is_null(), "{rows:?}");
        server.abort();
    }

    #[tokio::test]
    async fn an_idle_server_on_loopback_stops_without_the_drain() {
        let scratch = ScratchDir::new("idle-stop");
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], "http://127.0.0.1:9");
        let slow = ShutdownTiming {
            drain: Duration::from_secs(60),
            ..QUICK_STOP
        };
        assert_eq!(slow.for_load(false).drain, Duration::from_secs(60));
        let first = tokio::time::sleep(Duration::from_millis(50));
        let (_address, server) = start(handler, settings, first, slow).await;
        let stopped = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("nothing to drain")
            .expect("server task");
        assert!(stopped.is_ok(), "{stopped:?}");
    }

    #[tokio::test]
    async fn a_second_signal_cancels_the_running_call_and_still_books_it() {
        let scratch = ScratchDir::new("second-signal");
        let upstream = delayed_search_upstream(Duration::from_secs(60), 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let ledger = ledger_file(&settings);
        let slow = ShutdownTiming {
            drain: Duration::from_secs(60),
            grace: Duration::from_secs(60),
            close: Duration::from_secs(60),
        };
        let first = Arc::new(tokio::sync::Notify::new());
        let second = Arc::new(tokio::sync::Notify::new());
        let (first_seen, second_seen) = (Arc::clone(&first), Arc::clone(&second));
        let (address, server) = start_with_two_signals(
            handler,
            settings,
            async move { first_seen.notified().await },
            async move { second_seen.notified().await },
            slow,
        )
        .await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(search_request().as_bytes())
            .await
            .expect("write");
        let sent_since = Instant::now();
        while upstream_count(&upstream).await == 0 {
            assert!(sent_since.elapsed() < Duration::from_secs(5), "never sent");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        first.notify_one();
        second.notify_one();
        let stopped = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("the second signal ends the wait")
            .expect("server task");
        assert!(stopped.is_ok(), "{stopped:?}");
        let rows = ledger_rows(&ledger);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "error:ownserp.cancelled", "{rows:?}");
    }

    #[tokio::test]
    async fn a_shutdown_lets_a_running_call_finish_before_it_cancels() {
        let scratch = ScratchDir::new("drain");
        let upstream = delayed_search_upstream(Duration::from_secs(1), 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let ledger = ledger_file(&settings);
        let timing = ShutdownTiming {
            drain: Duration::from_millis(100),
            grace: Duration::from_secs(5),
            close: Duration::from_secs(3),
        };
        let (address, server) = start(
            handler,
            settings,
            tokio::time::sleep(Duration::from_millis(200)),
            timing,
        )
        .await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut stream, search_request().as_bytes()).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        let stopped = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("the server must stop after the call")
            .expect("server task");
        assert!(stopped.is_ok(), "{stopped:?}");
        let rows = ledger_rows(&ledger);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "ok");
    }

    #[tokio::test]
    async fn every_readiness_class_answers_its_own_status_and_body() {
        for draining in [false, true] {
            for key in [false, true] {
                for healthy in [false, true] {
                    let class = format!("draining={draining} key={key} healthy={healthy}");
                    let env: &[(&'static str, &'static str)] = if key {
                        &[KEY_ENV, SPEND_CAP_TOKENS]
                    } else {
                        &[SPEND_CAP_TOKENS]
                    };
                    let scratch = ScratchDir::new("ready-class");
                    let settings = test_settings(&scratch, env, false);
                    let handler = OwnserpHandler::new(settings.clone()).expect("handler");
                    let shared = Shared::new(MAX_CONCURRENT_REQUESTS);
                    let router = build_app(handler.clone(), &settings, shared.clone());
                    let ledger = ledger_file(&settings);
                    if !healthy {
                        add_a_newer_row(&ledger);
                        assert!(
                            handler
                                .context
                                .ledger
                                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                                .is_err(),
                            "{class}"
                        );
                        assert!(!handler.context.ledger.healthy(), "{class}");
                    }
                    shared.draining.store(draining, Ordering::SeqCst);
                    let ready = ask(&router, "/readyz").await;
                    let metrics = ask_as(&router, "/metrics", Some(ALPHA)).await.json();
                    match expected_readiness(draining, key, healthy) {
                        None => {
                            assert_eq!(ready.status, 200, "{class}: {}", ready.body);
                            assert_eq!(ready.body, "ready", "{class}");
                            assert_eq!(metrics["readiness"]["ready"], true, "{class}");
                            assert!(metrics["readiness"]["problem"].is_null(), "{class}");
                        }
                        Some(expected) => {
                            let ledger_path = ledger.display().to_string();
                            assert_minimal_problem(
                                &ready,
                                expected,
                                &[ledger_path.as_str(), "calls.jsonl", "SERPER_API_KEY"],
                            );
                            assert_eq!(metrics["readiness"]["ready"], false, "{class}");
                            assert_eq!(
                                metrics["readiness"]["problem"]["code"], expected,
                                "{class}"
                            );
                            assert!(
                                metrics["readiness"]["problem"]["remedy"].is_string(),
                                "{class}"
                            );
                        }
                    }
                    assert_eq!(metrics["ledger"]["healthy"], healthy, "{class}: {metrics}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_valid_token_never_passes_a_foreign_host_or_an_origin() {
        let scratch = ScratchDir::new("router-host-origin");
        let upstream = delayed_search_upstream(Duration::ZERO, 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let router = build_app(handler, &settings, Shared::new(MAX_CONCURRENT_REQUESTS));
        let request = |method: &str, path: &str, host: &str, origin: Option<&str>| {
            let mut builder = HttpRequest::builder()
                .method(method)
                .uri(path)
                .header(axum::http::header::HOST, host)
                .header(axum::http::header::AUTHORIZATION, format!("Bearer {ALPHA}"))
                .header(axum::http::header::CONTENT_TYPE, "application/json");
            if let Some(origin) = origin {
                builder = builder.header(axum::http::header::ORIGIN, origin);
            }
            builder
                .body(Body::from(r#"{"q": "apple"}"#))
                .expect("request")
        };
        let search = format!("{}/search", rest::REST_PREFIX);
        for (method, path) in [("POST", search.as_str()), ("GET", "/metrics")] {
            for (host, origin, expected) in [
                ("evil.example", None, "ownserp.host_refused"),
                (
                    "localhost",
                    Some("https://evil.example"),
                    "ownserp.origin_refused",
                ),
            ] {
                let response = router
                    .clone()
                    .oneshot(request(method, path, host, origin))
                    .await
                    .expect("response");
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path} {host}");
                assert_eq!(json_of(response).await["code"], expected, "{path} {host}");
            }
        }
        assert_eq!(upstream_count(&upstream).await, 0);
        let allowed = router
            .oneshot(request("POST", &search, "localhost", None))
            .await
            .expect("response");
        assert_eq!(allowed.status(), StatusCode::OK);
        assert_eq!(upstream_count(&upstream).await, 1);
    }

    #[tokio::test]
    async fn a_client_on_the_local_network_reaches_every_surface_with_nothing_set() {
        let scratch = ScratchDir::new("router-local-host");
        let upstream = delayed_search_upstream(Duration::ZERO, 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let router = build_app(handler, &settings, Shared::new(MAX_CONCURRENT_REQUESTS));
        let tools = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string();
        let search = format!("{}/search", rest::REST_PREFIX);
        let surfaces = [
            ("POST", "/mcp", tools.as_str()),
            ("POST", search.as_str(), r#"{"q": "apple"}"#),
            ("GET", "/metrics", ""),
        ];
        for (method, path, body) in surfaces {
            for (host, origin, token, expected) in [
                ("192.168.1.5:8777", None, Some(ALPHA), StatusCode::OK),
                ("[fd00::1]:8777", None, Some(ALPHA), StatusCode::OK),
                ("nas.lan:8777", None, Some(ALPHA), StatusCode::OK),
                (
                    "192.168.1.5:8777",
                    Some("http://192.168.1.9:3000"),
                    Some(ALPHA),
                    StatusCode::OK,
                ),
                ("192.168.1.5:8777", None, None, StatusCode::UNAUTHORIZED),
                ("evil.example", None, Some(ALPHA), StatusCode::FORBIDDEN),
                (
                    "192.168.1.5:8777",
                    Some("https://evil.example"),
                    Some(ALPHA),
                    StatusCode::FORBIDDEN,
                ),
            ] {
                let mut builder = HttpRequest::builder()
                    .method(method)
                    .uri(path)
                    .header(axum::http::header::HOST, host)
                    .header(
                        axum::http::header::ACCEPT,
                        "application/json, text/event-stream",
                    )
                    .header(axum::http::header::CONTENT_TYPE, "application/json");
                if let Some(origin) = origin {
                    builder = builder.header(axum::http::header::ORIGIN, origin);
                }
                if let Some(token) = token {
                    builder = builder
                        .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"));
                }
                let request = builder.body(Body::from(body.to_owned())).expect("request");
                let response = router.clone().oneshot(request).await.expect("response");
                assert_eq!(
                    response.status(),
                    expected,
                    "{path} {host} {origin:?} {token:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_stalled_request_body_is_cut_at_the_body_deadline_and_frees_its_permit() {
        let scratch = ScratchDir::new("stalled-body");
        let upstream = delayed_search_upstream(Duration::ZERO, 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let shared = Shared::new(MAX_CONCURRENT_REQUESTS);
        let mut state = build_state(&settings, handler, shared.clone());
        assert_eq!(state.body_deadline, Duration::from_secs(BODY_DEADLINE_SECS));
        state.body_deadline = Duration::from_secs(1);
        let service = mcp_service(&state);
        let router = protected_router(state, service);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let partial = format!(
            "POST {}/search HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {ALPHA}\r\nContent-Type: application/json\r\nContent-Length: 64\r\nConnection: close\r\n\r\n{{\"q\":",
            rest::REST_PREFIX
        );
        stream.write_all(partial.as_bytes()).await.expect("write");
        wait_until(Duration::from_secs(5), || {
            shared.gate.available_permits() == MAX_CONCURRENT_REQUESTS - 1
        })
        .await;
        let received = read_until_closed(&mut stream, Duration::from_secs(5))
            .await
            .expect("the body deadline must end the request");
        let text = String::from_utf8_lossy(&received);
        assert!(text.starts_with("HTTP/1.1 408"), "{text}");
        assert!(text.contains("ownserp.bad_request"), "{text}");
        assert!(text.contains("Request timeout"), "{text}");
        assert!(text.contains("within 30 seconds"), "{text}");
        wait_until(Duration::from_secs(5), || {
            shared.gate.available_permits() == MAX_CONCURRENT_REQUESTS
        })
        .await;
        assert_eq!(upstream_count(&upstream).await, 0);
        server.abort();
    }

    #[tokio::test]
    async fn a_body_cut_off_mid_frame_is_a_bad_request_that_asks_for_a_complete_body() {
        let scratch = ScratchDir::new("broken-body");
        let upstream = delayed_search_upstream(Duration::ZERO, 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let (address, server) = start(
            handler,
            settings,
            std::future::pending(),
            ShutdownTiming::default(),
        )
        .await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let partial = format!(
            "POST {}/search HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {ALPHA}\r\nContent-Type: application/json\r\nContent-Length: 64\r\nConnection: close\r\n\r\n{{\"q\":",
            rest::REST_PREFIX
        );
        stream.write_all(partial.as_bytes()).await.expect("write");
        stream.shutdown().await.expect("half close");
        let received = read_until_closed(&mut stream, Duration::from_secs(5))
            .await
            .expect("the server must answer a cut-off body");
        let text = String::from_utf8_lossy(&received);
        assert!(text.starts_with("HTTP/1.1 400"), "{text}");
        assert!(text.contains("complete JSON body"), "{text}");
        assert_eq!(upstream_count(&upstream).await, 0);
        server.abort();
    }

    fn mcp_post(headers: &[(&str, &str)], body: &str) -> HttpRequest<Body> {
        let mut builder = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {ALPHA}"))
            .header(axum::http::header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::from(body.to_owned())).expect("request")
    }

    #[tokio::test]
    async fn a_plain_transport_refusal_becomes_a_problem_and_a_json_rpc_error_stays() {
        let scratch = ScratchDir::new("mcp-problem-fallback");
        let (router, _) = full_app(
            &scratch,
            &[KEY_ENV, SPEND_CAP_TOKENS],
            MAX_CONCURRENT_REQUESTS,
        );
        let ping = r#"{"jsonrpc": "2.0", "id": 1, "method": "ping"}"#;
        let refused = router
            .clone()
            .oneshot(mcp_post(&[("accept", "text/html")], ping))
            .await
            .expect("response");
        assert_eq!(refused.status(), StatusCode::NOT_ACCEPTABLE);
        assert_eq!(
            refused.headers().get(CONTENT_TYPE),
            Some(&HeaderValue::from_static(
                rest_problem::PROBLEM_CONTENT_TYPE
            ))
        );
        let id = refused
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .expect("a request id");
        let body = json_of(refused).await;
        assert_eq!(body["code"], code::BAD_REQUEST, "{body}");
        assert_eq!(body["title"], "Not acceptable", "{body}");
        assert_eq!(body["remedy"], PROTOCOL_ACCEPT_REMEDY, "{body}");
        assert_eq!(body["instance"], format!("urn:uuid:{id}"), "{body}");
        let unknown = router
            .oneshot(mcp_post(
                &[("accept", "application/json, text/event-stream")],
                r#"{"jsonrpc": "2.0", "id": 2, "method": "no/such/method"}"#,
            ))
            .await
            .expect("response");
        let media = unknown
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        assert!(media.starts_with("application/json"), "{media}");
        assert_eq!(json_of(unknown).await["jsonrpc"], "2.0");
    }

    #[tokio::test]
    async fn an_unsupported_protocol_version_header_is_refused_with_the_supported_versions() {
        let scratch = ScratchDir::new("mcp-protocol-version");
        let (router, _) = full_app(
            &scratch,
            &[KEY_ENV, SPEND_CAP_TOKENS],
            MAX_CONCURRENT_REQUESTS,
        );
        let ping = r#"{"jsonrpc": "2.0", "id": 1, "method": "ping"}"#;
        let refused = router
            .clone()
            .oneshot(mcp_post(
                &[
                    ("accept", "application/json, text/event-stream"),
                    ("mcp-protocol-version", "1999-01-01"),
                ],
                ping,
            ))
            .await
            .expect("response");
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let body = json_of(refused).await;
        assert_eq!(body["code"], code::BAD_REQUEST, "{body}");
        let supported: Vec<&str> = PROTOCOL_VERSIONS
            .iter()
            .map(rmcp::model::ProtocolVersion::as_str)
            .collect();
        assert_eq!(body["supportedVersions"], json!(supported), "{body}");
        assert!(
            body["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("1999-01-01")),
            "{body}"
        );
        let rest_route = router
            .oneshot(
                HttpRequest::builder()
                    .uri("/v1/usage")
                    .header(axum::http::header::HOST, "localhost")
                    .header(axum::http::header::AUTHORIZATION, format!("Bearer {ALPHA}"))
                    .header("mcp-protocol-version", "1999-01-01")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(
            rest_route.status(),
            StatusCode::OK,
            "only the MCP path reads the header"
        );
    }

    #[tokio::test]
    async fn the_served_caller_policy_rereads_its_file_off_the_request_path() {
        let scratch = ScratchDir::new("policy-keep-fresh");
        crate::caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"tools": ["search"]}}}"#,
        );
        let store = scratch.join("tokens.json");
        let tokens = format!("alpha:{ALPHA}");
        let env = [
            ("OWNSERP_BEARER_TOKENS", tokens.as_str()),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = test_settings(&scratch, &env, false);
        let handler = start_handler(&settings).await.expect("handler");
        assert_eq!(handler.tools_for(Some("alpha")).len(), 1);
        crate::caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"tools": ["search", "news"]}}}"#,
        );
        let changed = Instant::now();
        while handler.tools_for(Some("alpha")).len() != 2 {
            assert!(
                changed.elapsed() < Duration::from_secs(5),
                "the background reload never ran"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn the_readiness_remedy_follows_the_fault_it_reports() {
        for board in [true, false] {
            let scratch = ScratchDir::new("ready-remedy");
            let settings = test_settings(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], false);
            let handler = OwnserpHandler::new(settings.clone()).expect("handler");
            let router = build_app(
                handler.clone(),
                &settings,
                Shared::new(MAX_CONCURRENT_REQUESTS),
            );
            let ledger = ledger_file(&settings);
            if board {
                let reservations = ledger.with_file_name("calls.reservations.jsonl");
                std::fs::write(&reservations, NEWER_ROW).expect("a newer claim");
            } else {
                add_a_newer_row(&ledger);
            }
            assert!(
                handler
                    .context
                    .ledger
                    .reserve(crate::Credits::new(1), crate::Credits::new(100))
                    .is_err()
            );
            let metrics = ask_as(&router, "/metrics", Some(ALPHA)).await.json();
            let remedy = metrics["readiness"]["problem"]["remedy"]
                .as_str()
                .expect("remedy")
                .to_owned();
            assert!(!remedy.contains("free space and permissions"), "{remedy}");
            if board {
                assert!(remedy.contains("audit clear-reservations"), "{remedy}");
                assert_eq!(metrics["ledger"]["reservations"]["state"], "newer");
            } else {
                assert!(remedy.contains("audit verify"), "{remedy}");
            }
        }
    }

    #[tokio::test]
    async fn readiness_drops_on_a_newer_ledger_row_and_returns_once_it_is_gone() {
        let scratch = ScratchDir::new("ready-heal");
        std::fs::write(scratch.profile(), BUDGET_PROFILE).expect("profile");
        let upstream = delayed_search_upstream(Duration::ZERO, 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let ledger = ledger_file(&settings);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let (address, server) = start(
            handler,
            settings,
            async move {
                let _ = stop_rx.await;
            },
            QUICK_STOP,
        )
        .await;
        let search = r#"{"q": "apple"}"#;
        let search_path = format!("{}/search", rest::REST_PREFIX);

        assert_eq!(exchange(address, "GET", "/readyz", "").await.status, 200);
        let first = exchange(address, "POST", &search_path, search).await;
        assert_eq!(first.status, 200, "{}", first.body);
        assert_eq!(ledger_rows(&ledger).len(), 1);

        let length = add_a_newer_row(&ledger);
        let refused = exchange(address, "POST", &search_path, search).await;
        assert_eq!(refused.status, 503, "{}", refused.body);
        assert_eq!(refused.json()["code"], code::LEDGER_FAULT);
        assert_eq!(upstream_count(&upstream).await, 1, "no upstream call");

        let ledger_path = ledger.display().to_string();
        let unready = exchange(address, "GET", "/readyz", "").await;
        assert_minimal_problem(
            &unready,
            code::LEDGER_FAULT,
            &[ledger_path.as_str(), "calls.jsonl", "SERPER_API_KEY"],
        );

        repair_tail(&ledger, length);
        let repaired = Instant::now();
        let mut last = exchange(address, "GET", "/readyz", "").await;
        while last.status != 200 && repaired.elapsed() < Duration::from_secs(8) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            last = exchange(address, "GET", "/readyz", "").await;
        }
        assert_eq!(last.status, 200, "no heal without a restart: {}", last.body);
        assert_eq!(last.body, "ready");

        let again = exchange(address, "POST", &search_path, search).await;
        assert_eq!(again.status, 200, "{}", again.body);
        assert_eq!(upstream_count(&upstream).await, 2);
        assert!(crate::ledger::verify(&ledger).expect("the chain verifies") >= 2);
        let _ = stop_tx.send(());
        let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    }

    #[tokio::test]
    async fn an_mcp_client_that_hangs_up_mid_call_leaves_one_row_and_no_held_slot() {
        let scratch = ScratchDir::new("mcp-hangup");
        let upstream = delayed_search_upstream(Duration::from_millis(500), 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let ledger = ledger_file(&settings);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let (address, server) = start(
            handler,
            settings,
            async move {
                let _ = stop_rx.await;
            },
            QUICK_STOP,
        )
        .await;
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "search", "arguments": { "q": "apple" } },
        })
        .to_string();
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {ALPHA}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(raw.as_bytes()).await.expect("write");
        let sent = Instant::now();
        while upstream_count(&upstream).await == 0 && sent.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            upstream_count(&upstream).await,
            1,
            "the call reached upstream"
        );
        drop(stream);

        let closed = Instant::now();
        let mut running = Value::Null;
        while closed.elapsed() < Duration::from_secs(5) {
            running = exchange(address, "GET", "/metrics", "").await.json()["inflight"].clone();
            if running == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(running, 0, "the call slot was not released");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(
            upstream_count(&upstream).await,
            1,
            "exactly one upstream call"
        );
        let rows = ledger_rows(&ledger);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["tool"], "search", "{rows:?}");

        let stopping = Instant::now();
        let _ = stop_tx.send(());
        let stopped = tokio::time::timeout(Duration::from_secs(20), server)
            .await
            .expect("the server must stop")
            .expect("server task");
        assert!(stopped.is_ok(), "{stopped:?}");
        assert!(
            stopping.elapsed() < Duration::from_secs(5),
            "a held request permit kept the server busy for {:?}",
            stopping.elapsed()
        );
        assert_eq!(ledger_rows(&ledger).len(), 1);
    }

    #[tokio::test]
    async fn a_caller_policy_naming_an_unknown_caller_starts_and_the_other_rules_hold() {
        let scratch = ScratchDir::new("policy-startup");
        let policy =
            r#"{"callers": {"gamma": {"callsPerDay": 5}, "alpha": {"tools": ["search"]}}}"#;
        crate::caller_policy::write_policy(&scratch, policy);
        let store = scratch.join("tokens.json");
        let tokens = format!("alpha:{ALPHA}");
        let env = [
            ("OWNSERP_BEARER_TOKENS", tokens.as_str()),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = test_settings(&scratch, &env, false);
        let handler = start_handler(&settings).await.expect("the server starts");
        assert_eq!(handler.tools_for(Some("alpha")).len(), 1);
    }

    #[tokio::test]
    async fn mcp_and_rest_share_run_once_keys_budget_and_ledger_per_caller() {
        let scratch = ScratchDir::new("mcp-rest-run-once");
        let upstream = delayed_search_upstream(Duration::ZERO, 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, SPEND_CAP_TOKENS], &upstream.uri());
        let ledger = ledger_file(&settings);
        let router = app(handler, &settings);
        let arguments = json!({"q": "apple", "runOnceKey": "mcp-rest-shared-0001"});
        let call = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "search", "arguments": arguments },
        })
        .to_string();
        let accept = [("accept", "application/json, text/event-stream")];
        let mcp = router
            .clone()
            .oneshot(mcp_post(&accept, &call))
            .await
            .expect("response");
        assert_eq!(mcp.status(), StatusCode::OK);
        let answered = json_of(mcp).await;
        let result = &answered["result"];
        assert_ne!(result["isError"], true, "{answered}");
        let credits = result["structuredContent"]["cost"]["credits"]
            .as_u64()
            .expect("the call's credits");
        assert!(credits > 0, "{answered}");
        let rest_call = HttpRequest::builder()
            .method("POST")
            .uri(format!("{}/search", rest::REST_PREFIX))
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {ALPHA}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(arguments.to_string()))
            .expect("request");
        let replay = router.clone().oneshot(rest_call).await.expect("response");
        assert_eq!(replay.status(), StatusCode::OK);
        let replayed = json_of(replay).await;
        let notes = replayed["notes"].as_array().expect("notes");
        assert!(
            notes.iter().any(|note| note["code"] == "replayed"),
            "{replayed}"
        );
        assert_eq!(upstream_count(&upstream).await, 1, "one upstream request");
        let rows = ledger_rows(&ledger);
        let alpha_rows = rows.iter().filter(|row| row["caller"] == "alpha").count();
        assert_eq!((rows.len(), alpha_rows), (1, 1), "{rows:?}");
        let usage = router
            .oneshot(get_with("/v1/usage", Some(ALPHA)))
            .await
            .expect("response");
        assert_eq!(usage.status(), StatusCode::OK);
        let used = json_of(usage).await;
        assert_eq!(used["calls"], 1, "{used}");
        assert_eq!(used["credits"], credits, "{used}");
    }
}
