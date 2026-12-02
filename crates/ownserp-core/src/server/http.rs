use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::hash::Hash;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, OriginalUri, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header::AUTHORIZATION};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::{Listener, ListenerExt};
use axum::{Router, middleware};
use rmcp::transport::StreamableHttpServerConfig;
use rmcp::transport::StreamableHttpService;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower_http::timeout::RequestBodyDeadlineLayer;
use tracing::Instrument;

use super::{Metrics, OwnserpHandler, shutdown_signal};
use crate::audit::CallIdentity;
use crate::client::call_deadline;
use crate::config::{IpNetwork, Settings, bind_host, bind_is_loopback};
use crate::error::{Error, Result, code};

use super::rest;

pub(super) const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_REQUEST_ID: usize = 128;
const HEADER_READ_SECS: u64 = 10;
const MAX_CONNECTIONS: usize = 256;
const MAX_CONNECTIONS_PER_IP: usize = 16;
const MAX_CONCURRENT_REQUESTS: usize = 128;
const BODY_DEADLINE_SECS: u64 = 30;
const READY_DRAIN_SECS: u64 = 3;
const SHUTDOWN_GRACE_SECS: u64 = 10;
const SHUTDOWN_CLOSE_SECS: u64 = 3;
const IDLE_POLL_MS: u64 = 50;
const WRITE_IDLE_SECS: u64 = 30;
const REFUSAL_LOG_SECS: u64 = 10;
const READINESS_LOG_SECS: u64 = 60;
const FAILED_AUTH_LIMIT: u32 = 5;
const FAILED_AUTH_WINDOW_SECS: u64 = 60;
const LOCKOUT_SECS: u64 = 30;
const MAX_FAILED_AUTH_ENTRIES: usize = 1024;
const MAX_PENDING_REFUSALS: usize = 256;
const REFUSAL_WRITE_SECS: u64 = 1;
const REFUSAL_DRAIN_MS: u64 = 200;
const INTERIM_STATUS_PREFIX: &[u8] = b"HTTP/1.1 1";
const H2_PRIOR_KNOWLEDGE: &[u8] = b"PRI * HTTP/2.0";
const LOCKOUT_REMEDY: &str = "Wait the number of seconds in Retry-After, then send the token part of an entry in OWNSERP_BEARER_TOKENS, or in the file named by --bearer-token-file or OWNSERP_BEARER_TOKEN_FILE, as an Authorization: Bearer header.";
const UNAUTHORIZED_REMEDY: &str = "Send the token part of an entry in OWNSERP_BEARER_TOKENS, or in the file named by --bearer-token-file or OWNSERP_BEARER_TOKEN_FILE, as an Authorization: Bearer header.";
const HOST_REMEDY: &str = "The operator must add this Host to OWNSERP_ALLOWED_HOSTS or the profile's allowed_hosts and restart the server.";

#[derive(Clone)]
pub(super) struct HttpState {
    tokens: Arc<Vec<NamedToken>>,
    metrics: Arc<Metrics>,
    pub(super) http_metrics: Arc<HttpMetrics>,
    failed_auth: Arc<FailedAuth>,
    gate: Arc<Semaphore>,
    caller_gate: Option<Arc<CallerGate>>,
    trusted_proxies: Arc<Vec<IpNetwork>>,
    request_seq: Arc<AtomicU64>,
    readiness_failure: Option<Arc<Value>>,
    readiness_log: Arc<LogLimiter>,
    draining: Arc<AtomicBool>,
    allowed_hosts: Arc<Vec<String>>,
    request_deadline: Duration,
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

struct NamedToken {
    name: Arc<str>,
    secret: SecretString,
}

#[derive(Debug, Clone)]
pub(super) struct Caller(Arc<str>);

impl Caller {
    pub(super) fn name(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone)]
struct RequestId(String);

pub(super) fn request_id_of(request: &Request) -> Option<String> {
    request
        .extensions()
        .get::<RequestId>()
        .map(|id| id.0.clone())
}

fn full_path(request: &Request) -> &str {
    request
        .extensions()
        .get::<OriginalUri>()
        .map_or_else(|| request.uri().path(), |uri| uri.path())
}

fn refusal(error: Error, instance: Option<&str>, retry_after: Option<&str>) -> Response {
    rest::problem(&error.to_json(), instance, retry_after)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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

#[derive(Debug, Default, Clone, Copy)]
struct RouteStats {
    requests: u64,
    latency_ms_sum: u64,
    latency_ms_max: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct CallerStats {
    requests: u64,
    refused: u64,
    tool_calls: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionRefusal {
    OverCap,
    PerIpCap,
}

impl ConnectionRefusal {
    fn label(self) -> &'static str {
        match self {
            Self::OverCap => "overCap",
            Self::PerIpCap => "perIpCap",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::OverCap => "this server already holds its limit of open connections",
            Self::PerIpCap => "this address already holds its limit of open connections",
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct HttpMetrics {
    routes: Mutex<BTreeMap<String, RouteStats>>,
    informational: AtomicU64,
    success: AtomicU64,
    redirection: AtomicU64,
    client_error: AtomicU64,
    server_error: AtomicU64,
    refused_over_cap: AtomicU64,
    refused_per_ip: AtomicU64,
    refused_header_timeout: AtomicU64,
    refused_unanswered: AtomicU64,
    write_timeouts: AtomicU64,
    auth_failures: AtomicU64,
    auth_lockouts: AtomicU64,
    auth_locked_refusals: AtomicU64,
    callers: Mutex<BTreeMap<String, CallerStats>>,
}

impl HttpMetrics {
    fn record_route(&self, route: String, status: StatusCode, elapsed: Duration) {
        let class = match status.as_u16() / 100 {
            1 => &self.informational,
            2 => &self.success,
            3 => &self.redirection,
            4 => &self.client_error,
            _ => &self.server_error,
        };
        class.fetch_add(1, Ordering::Relaxed);
        let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let mut routes = lock(&self.routes);
        let stats = routes.entry(route).or_default();
        stats.requests = stats.requests.saturating_add(1);
        stats.latency_ms_sum = stats.latency_ms_sum.saturating_add(millis);
        stats.latency_ms_max = stats.latency_ms_max.max(millis);
    }

    fn count_connection_refusal(&self, reason: ConnectionRefusal) {
        let counter = match reason {
            ConnectionRefusal::OverCap => &self.refused_over_cap,
            ConnectionRefusal::PerIpCap => &self.refused_per_ip,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn count_header_timeout(&self) {
        self.refused_header_timeout.fetch_add(1, Ordering::Relaxed);
    }

    fn count_unanswered_refusal(&self) {
        self.refused_unanswered.fetch_add(1, Ordering::Relaxed);
    }

    fn count_write_timeout(&self) {
        self.write_timeouts.fetch_add(1, Ordering::Relaxed);
    }

    fn count_auth_failure(&self) {
        self.auth_failures.fetch_add(1, Ordering::Relaxed);
    }

    fn count_lockout(&self) {
        self.auth_lockouts.fetch_add(1, Ordering::Relaxed);
    }

    fn count_locked_refusal(&self) {
        self.auth_locked_refusals.fetch_add(1, Ordering::Relaxed);
    }

    fn update_caller(&self, name: &str, update: impl FnOnce(&mut CallerStats)) {
        let mut callers = lock(&self.callers);
        update(callers.entry(name.to_owned()).or_default());
    }

    fn count_caller_request(&self, name: &str) {
        self.update_caller(name, |stats| {
            stats.requests = stats.requests.saturating_add(1);
        });
    }

    fn count_caller_refused(&self, name: &str) {
        self.update_caller(name, |stats| {
            stats.refused = stats.refused.saturating_add(1);
        });
    }

    pub(super) fn count_caller_tool_calls(&self, name: &str, calls: u64) {
        self.update_caller(name, |stats| {
            stats.tool_calls = stats.tool_calls.saturating_add(calls);
        });
    }

    fn to_json(&self) -> Map<String, Value> {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let routes: Map<String, Value> = lock(&self.routes)
            .iter()
            .map(|(route, stats)| {
                (
                    route.clone(),
                    json!({
                        "requests": stats.requests,
                        "latencyMsSum": stats.latency_ms_sum,
                        "latencyMsMax": stats.latency_ms_max,
                    }),
                )
            })
            .collect();
        let callers: Map<String, Value> = lock(&self.callers)
            .iter()
            .map(|(name, stats)| {
                (
                    name.clone(),
                    json!({
                        "requests": stats.requests,
                        "refused": stats.refused,
                        "toolCalls": stats.tool_calls,
                    }),
                )
            })
            .collect();
        let mut body = Map::new();
        body.insert("routes".to_owned(), Value::Object(routes));
        body.insert(
            "statusClasses".to_owned(),
            json!({
                "1xx": load(&self.informational),
                "2xx": load(&self.success),
                "3xx": load(&self.redirection),
                "4xx": load(&self.client_error),
                "5xx": load(&self.server_error),
            }),
        );
        body.insert(
            "refusedConnections".to_owned(),
            json!({
                "overCap": load(&self.refused_over_cap),
                "perIpCap": load(&self.refused_per_ip),
                "headerTimeout": load(&self.refused_header_timeout),
                "unanswered": load(&self.refused_unanswered),
                "writeTimeout": load(&self.write_timeouts),
            }),
        );
        body.insert(
            "auth".to_owned(),
            json!({
                "failures": load(&self.auth_failures),
                "lockouts": load(&self.auth_lockouts),
                "lockedRefusals": load(&self.auth_locked_refusals),
            }),
        );
        body.insert("callers".to_owned(), Value::Object(callers));
        body
    }
}

#[derive(Debug, Clone, Copy)]
struct Attempts {
    count: u32,
    first: Instant,
    last: Instant,
}

impl Attempts {
    fn kept_for(&self) -> Duration {
        Duration::from_secs(if self.count >= FAILED_AUTH_LIMIT {
            LOCKOUT_SECS
        } else {
            FAILED_AUTH_WINDOW_SECS
        })
    }

    fn is_live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last) < self.kept_for()
    }

    fn lock_remaining(&self, now: Instant) -> Option<u64> {
        if self.count < FAILED_AUTH_LIMIT {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.last);
        (elapsed < Duration::from_secs(LOCKOUT_SECS))
            .then(|| LOCKOUT_SECS.saturating_sub(elapsed.as_secs()).max(1))
    }
}

#[derive(Debug, Default)]
struct FailedAuth {
    entries: Mutex<HashMap<IpAddr, Attempts>>,
}

impl FailedAuth {
    fn locked_for(&self, address: IpAddr, now: Instant) -> Option<u64> {
        let mut entries = lock(&self.entries);
        entries.retain(|_, attempts| attempts.is_live(now));
        entries
            .get(&lockout_key(address))
            .and_then(|attempts| attempts.lock_remaining(now))
    }

    fn note_failure(&self, address: IpAddr, now: Instant) -> bool {
        let key = lockout_key(address);
        let mut entries = lock(&self.entries);
        if !entries.contains_key(&key) && entries.len() >= MAX_FAILED_AUTH_ENTRIES {
            entries.retain(|_, attempts| attempts.is_live(now));
            while entries.len() >= MAX_FAILED_AUTH_ENTRIES {
                let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, attempts)| attempts.last)
                    .map(|(address, _)| *address)
                else {
                    break;
                };
                entries.remove(&oldest);
            }
        }
        let attempts = entries.entry(key).or_insert(Attempts {
            count: 0,
            first: now,
            last: now,
        });
        if now.saturating_duration_since(attempts.first)
            > Duration::from_secs(FAILED_AUTH_WINDOW_SECS)
        {
            *attempts = Attempts {
                count: 1,
                first: now,
                last: now,
            };
        } else {
            attempts.count = attempts.count.saturating_add(1);
            attempts.last = now;
        }
        attempts.count == FAILED_AUTH_LIMIT
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.entries).len()
    }
}

fn lockout_key(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !(u128::from(u64::MAX)))),
        v4 => v4,
    }
}

struct CallerGate {
    held: Mutex<HashMap<String, usize>>,
    per_caller: usize,
}

struct CallerHold {
    gate: Arc<CallerGate>,
    name: String,
}

impl CallerGate {
    fn new(max_concurrent_requests: usize) -> Self {
        Self {
            held: Mutex::new(HashMap::new()),
            per_caller: max_concurrent_requests
                .saturating_sub(max_concurrent_requests / 8)
                .max(1),
        }
    }

    fn try_enter(self: &Arc<Self>, name: &str) -> Option<CallerHold> {
        take_slot(&mut lock(&self.held), name.to_owned(), self.per_caller).then(|| CallerHold {
            gate: Arc::clone(self),
            name: name.to_owned(),
        })
    }
}

impl Drop for CallerHold {
    fn drop(&mut self) {
        release_slot(&mut lock(&self.gate.held), &self.name);
    }
}

fn is_trusted(trusted: &[IpNetwork], address: IpAddr) -> bool {
    trusted.iter().any(|network| network.contains(address))
}

fn client_address(headers: &HeaderMap, peer: IpAddr, trusted: &[IpNetwork]) -> IpAddr {
    let peer = peer.to_canonical();
    if !is_trusted(trusted, peer) {
        return peer;
    }
    let mut hops = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        let Ok(text) = value.to_str() else {
            return peer;
        };
        hops.extend(text.split(','));
    }
    for hop in hops.iter().rev() {
        let Some(address) = parse_hop(hop) else {
            return peer;
        };
        if !is_trusted(trusted, address) {
            return address;
        }
    }
    peer
}

fn parse_hop(hop: &str) -> Option<IpAddr> {
    let hop = hop.trim();
    hop.parse::<IpAddr>()
        .ok()
        .or_else(|| hop.parse::<SocketAddr>().ok().map(|address| address.ip()))
        .map(|address| address.to_canonical())
}

fn client_ip(state: &HttpState, request: &Request) -> Option<IpAddr> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()?
        .0
        .ip();
    Some(client_address(
        request.headers(),
        peer,
        &state.trusted_proxies,
    ))
}

#[cfg(test)]
pub(super) fn app(handler: OwnserpHandler, settings: &Settings) -> Router {
    build_app(handler, settings, Shared::new(MAX_CONCURRENT_REQUESTS))
}

fn build_app(handler: OwnserpHandler, settings: &Settings, shared: Shared) -> Router {
    let readiness_failure = settings.api_key().is_none().then(|| {
        Arc::new(
            Error::MissingApiKey {
                cause: settings.api_key_error().map(str::to_owned),
            }
            .to_json(),
        )
    });
    let allowed_hosts = allowed_hosts(settings.bind(), settings.allowed_hosts());
    let request_deadline = longest_call_deadline(settings);
    let metrics = handler.metrics();
    let mut config = StreamableHttpServerConfig::default();
    config.json_response = true;
    config.legacy_session_mode = false;
    config = config.enforce_origin_validation();
    config.max_request_body_bytes = MAX_BODY_BYTES;
    config.allowed_hosts = allowed_hosts.clone();
    let service_handler = handler.clone();
    let service = StreamableHttpService::new(
        move || Ok(service_handler.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    let tokens: Vec<NamedToken> = settings
        .bearer_tokens()
        .iter()
        .map(|(name, secret)| NamedToken {
            name: Arc::from(name.as_str()),
            secret: secret.clone(),
        })
        .collect();
    let caller_gate = (tokens.len() > 1).then(|| Arc::new(CallerGate::new(shared.gate_capacity)));
    let state = HttpState {
        tokens: Arc::new(tokens),
        metrics,
        http_metrics: shared.http_metrics,
        failed_auth: Arc::new(FailedAuth::default()),
        gate: shared.gate,
        caller_gate,
        trusted_proxies: Arc::new(settings.trusted_proxies().to_vec()),
        request_seq: Arc::new(AtomicU64::new(0)),
        readiness_failure,
        readiness_log: Arc::new(LogLimiter::new(Duration::from_secs(READINESS_LOG_SECS))),
        draining: shared.draining,
        allowed_hosts: Arc::new(allowed_hosts),
        request_deadline,
        handler,
    };
    let protected = Router::new()
        .route("/metrics", get(metrics_handler))
        .nest("/v1", rest::router())
        .fallback_service(service)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            count_mcp_tool_calls,
        ))
        .layer(middleware::from_fn_with_state(state.clone(), gate_requests))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer,
        ))
        .layer(middleware::from_fn_with_state(state.clone(), require_host))
        .layer(middleware::from_fn(reject_origin))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            assign_request_id,
        ))
        .layer(RequestBodyDeadlineLayer::new(Duration::from_secs(
            BODY_DEADLINE_SECS,
        )))
        .with_state(state.clone());
    Router::<HttpState>::new()
        .route("/healthz", get(healthz))
        .route("/startupz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(state.clone())
        .merge(protected)
        .layer(middleware::from_fn_with_state(state, track_route))
        .layer(middleware::from_fn(security_headers))
}

pub async fn serve_http(settings: Settings) -> Result<()> {
    if let Some(refusal) = settings.http_refusals().into_iter().next() {
        return Err(refusal);
    }
    let request_deadline = call_deadline(settings.request_timeout_secs());
    let handler = OwnserpHandler::start(settings.clone(), request_deadline).await?;
    let listener = TcpListener::bind(settings.bind())
        .await
        .map_err(|error| Error::Io {
            context: "binding the HTTP listener",
            source: error,
        })?;
    serve_listener(
        listener,
        handler,
        &settings,
        ShutdownTiming::default(),
        shutdown_signal(),
    )
    .await
}

fn listener_is_loopback(listener: &TcpListener) -> bool {
    listener
        .local_addr()
        .is_ok_and(|address| bind_is_loopback(&address.to_string()))
}

fn announce_startup(settings: &Settings) {
    let bind = settings.bind();
    if settings.bearer_tokens().is_empty() {
        tracing::warn!(
            bind = %bind,
            "serving HTTP without a bearer token; anything that can reach this port, including a tunnel or proxy, can spend credits"
        );
    }
    if !settings.spending_is_capped() {
        tracing::warn!(
            bind = %bind,
            "spending is not capped; set session_budget_credits and per_call_credit_ceiling"
        );
    }
    let trusted_proxies = settings.trusted_proxies();
    if !trusted_proxies.is_empty() {
        let listed: Vec<String> = trusted_proxies.iter().map(ToString::to_string).collect();
        tracing::info!(
            trusted_proxies = %listed.join(","),
            "X-Forwarded-For is read from these proxies only"
        );
    }
}

async fn serve_listener(
    listener: TcpListener,
    handler: OwnserpHandler,
    settings: &Settings,
    timing: ShutdownTiming,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    if settings.bearer_tokens().is_empty() && !listener_is_loopback(&listener) {
        return Err(Error::Config(format!(
            "{} resolved to a non-loopback address; set OWNSERP_BEARER_TOKENS, OWNSERP_BEARER_TOKEN_FILE, or serve --bearer-token-file before serving beyond this machine",
            settings.bind()
        )));
    }
    announce_startup(settings);
    let cancel = handler.cancellation_token();
    let shared = Shared::new(MAX_CONCURRENT_REQUESTS);
    let in_flight = InFlight {
        gate: Arc::clone(&shared.gate),
        gate_capacity: shared.gate_capacity,
        calls: handler.metrics(),
    };
    let handler_for_flush = handler.clone();
    let app = build_app(handler, settings, shared.clone());
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let listener = LimitedListener::new(
        listener,
        Duration::from_secs(HEADER_READ_SECS),
        ListenerLimits::default(),
        Arc::new(settings.trusted_proxies().to_vec()),
        Arc::clone(&shared.http_metrics),
    )
    // axum implements Connected for SocketAddr only on TcpListener and TapIo.
    .tap_io(|_| {});
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = stop_rx.changed().await;
    });
    let flusher = handler_for_flush;
    let mut handle = tokio::spawn(async move { server.await });
    let outcome = tokio::select! {
        result = &mut handle => http_result(result),
        () = shutdown => {
            begin_shutdown(&shared.draining, timing.drain, &stop_tx).await;
            if !wait_for_idle(&in_flight, timing.grace).await {
                tracing::warn!(
                    grace_secs = timing.grace.as_secs(),
                    requests = in_flight.requests(),
                    calls = in_flight.calls.snapshot().2,
                    "shutdown grace period elapsed with work still running; cancelling it"
                );
            }
            cancel.cancel();
            match tokio::time::timeout(timing.close, &mut handle).await {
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
    };
    flusher.flush_ledger().await;
    outcome
}

async fn begin_shutdown(
    draining: &AtomicBool,
    drain: Duration,
    stop: &tokio::sync::watch::Sender<bool>,
) {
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

#[derive(Debug, Clone, Copy)]
struct ListenerLimits {
    max_connections: usize,
    max_per_ip: usize,
    exempt_loopback: bool,
    write_idle: Duration,
}

impl Default for ListenerLimits {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            max_per_ip: MAX_CONNECTIONS_PER_IP,
            exempt_loopback: true,
            write_idle: Duration::from_secs(WRITE_IDLE_SECS),
        }
    }
}

type OpenByAddress = Arc<Mutex<HashMap<IpAddr, usize>>>;

struct LimitedListener {
    inner: TcpListener,
    connections: Arc<Semaphore>,
    refusals: Arc<Semaphore>,
    open_by_address: OpenByAddress,
    header_wait: Duration,
    limits: ListenerLimits,
    trusted_proxies: Arc<Vec<IpNetwork>>,
    metrics: Arc<HttpMetrics>,
    refusal_log: LogLimiter,
}

struct AddressHold {
    open_by_address: OpenByAddress,
    address: IpAddr,
}

impl Drop for AddressHold {
    fn drop(&mut self) {
        release_slot(&mut lock(&self.open_by_address), &self.address);
    }
}

struct LimitedStream {
    inner: TcpStream,
    _permit: OwnedSemaphorePermit,
    _address_hold: Option<AddressHold>,
    metrics: Arc<HttpMetrics>,
    header_wait: Duration,
    header_timer: Pin<Box<tokio::time::Sleep>>,
    header_done: bool,
    response_started: bool,
    served_any: bool,
    partial_header: bool,
    timed_out: bool,
    header_tail: Vec<u8>,
    request_started: bool,
    request_head: Vec<u8>,
    interim_unsent: usize,
    write_idle: Duration,
    write_timer: Pin<Box<tokio::time::Sleep>>,
    write_stalled: bool,
}

impl LimitedListener {
    fn new(
        inner: TcpListener,
        header_wait: Duration,
        limits: ListenerLimits,
        trusted_proxies: Arc<Vec<IpNetwork>>,
        metrics: Arc<HttpMetrics>,
    ) -> Self {
        Self {
            inner,
            connections: Arc::new(Semaphore::new(limits.max_connections)),
            refusals: Arc::new(Semaphore::new(MAX_PENDING_REFUSALS)),
            open_by_address: Arc::new(Mutex::new(HashMap::new())),
            header_wait,
            limits,
            trusted_proxies,
            metrics,
            refusal_log: LogLimiter::new(Duration::from_secs(REFUSAL_LOG_SECS)),
        }
    }

    fn exempt_from_address_cap(&self, address: IpAddr) -> bool {
        (self.limits.exempt_loopback && address.is_loopback())
            || is_trusted(&self.trusted_proxies, address)
    }

    fn hold_client(&self, client: IpAddr) -> Option<AddressHold> {
        let address = lockout_key(client);
        take_slot(
            &mut lock(&self.open_by_address),
            address,
            self.limits.max_per_ip,
        )
        .then(|| AddressHold {
            open_by_address: Arc::clone(&self.open_by_address),
            address,
        })
    }

    fn refuse(&self, stream: TcpStream, address: IpAddr, reason: ConnectionRefusal) {
        self.metrics.count_connection_refusal(reason);
        if let Some(suppressed) = self.refusal_log.admit(Instant::now()) {
            tracing::warn!(
                %address,
                reason = reason.label(),
                suppressed,
                "connection refused with 503; further refusals in the next {REFUSAL_LOG_SECS} seconds are counted in /metrics, not logged"
            );
        }
        let Ok(permit) = Arc::clone(&self.refusals).try_acquire_owned() else {
            self.metrics.count_unanswered_refusal();
            return;
        };
        let bytes = busy_refusal(reason.message());
        tokio::spawn(async move {
            write_refusal(stream, bytes).await;
            drop(permit);
        });
    }
}

fn busy_refusal(message: &str) -> Vec<u8> {
    let instance = format!("{:x}-c", unix_nanos());
    let error = Error::Refused {
        code: code::BUSY,
        message: message.to_owned(),
        remedy: "Retry after one second.",
    }
    .to_json();
    let body = rest::problem_body(
        StatusCode::SERVICE_UNAVAILABLE,
        "Server busy",
        &error,
        Some(&instance),
    )
    .to_string();
    format!(
        "HTTP/1.1 503 Service Unavailable\r\ncontent-type: {}\r\nretry-after: 1\r\ncache-control: no-store\r\nx-content-type-options: nosniff\r\nx-frame-options: DENY\r\nreferrer-policy: no-referrer\r\nx-request-id: {instance}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
        rest::PROBLEM_CONTENT_TYPE,
        body.len()
    )
    .into_bytes()
}

async fn write_refusal(mut stream: TcpStream, bytes: Vec<u8>) {
    let _ = tokio::time::timeout(Duration::from_secs(REFUSAL_WRITE_SECS), async {
        if stream.write_all(&bytes).await.is_err() {
            return;
        }
        let _ = stream.shutdown().await;
        let mut sink = [0u8; 1024];
        let drain = async {
            while let Ok(read) = stream.read(&mut sink).await {
                if read == 0 {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(REFUSAL_DRAIN_MS), drain).await;
    })
    .await;
}

impl Listener for LimitedListener {
    type Io = LimitedStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, address) = match self.inner.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            let ip = address.ip().to_canonical();
            let Ok(permit) = Arc::clone(&self.connections).try_acquire_owned() else {
                self.refuse(stream, ip, ConnectionRefusal::OverCap);
                continue;
            };
            let address_hold = if self.exempt_from_address_cap(ip) {
                None
            } else {
                let Some(hold) = self.hold_client(ip) else {
                    drop(permit);
                    self.refuse(stream, ip, ConnectionRefusal::PerIpCap);
                    continue;
                };
                Some(hold)
            };
            return (
                LimitedStream {
                    inner: stream,
                    _permit: permit,
                    _address_hold: address_hold,
                    metrics: Arc::clone(&self.metrics),
                    header_wait: self.header_wait,
                    header_timer: Box::pin(tokio::time::sleep(self.header_wait)),
                    header_done: false,
                    response_started: false,
                    served_any: false,
                    partial_header: false,
                    timed_out: false,
                    header_tail: Vec::with_capacity(4),
                    request_started: false,
                    request_head: Vec::with_capacity(H2_PRIOR_KNOWLEDGE.len()),
                    interim_unsent: 0,
                    write_idle: self.limits.write_idle,
                    write_timer: Box::pin(tokio::time::sleep(self.limits.write_idle)),
                    write_stalled: false,
                },
                address,
            );
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

impl LimitedStream {
    fn restart_header_clock(&mut self) {
        self.header_done = false;
        self.response_started = false;
        self.served_any = true;
        self.partial_header = false;
        self.header_tail.clear();
        self.request_started = false;
        self.request_head.clear();
        self.reset_header_timer();
    }

    fn reset_header_timer(&mut self) {
        self.header_timer
            .as_mut()
            .reset(tokio::time::Instant::now() + self.header_wait);
    }

    fn header_timeout(&mut self) -> std::io::Error {
        if !self.timed_out {
            self.timed_out = true;
            if !self.served_any || self.partial_header {
                self.metrics.count_header_timeout();
            }
        }
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the request header did not arrive in time",
        )
    }

    fn note_header_bytes(&mut self, fresh: &[u8]) {
        let fresh = if self.request_started {
            fresh
        } else {
            match fresh.iter().position(|byte| !matches!(byte, b'\r' | b'\n')) {
                Some(start) => {
                    self.request_started = true;
                    fresh.get(start..).unwrap_or_default()
                }
                None => return,
            }
        };
        if fresh.is_empty() {
            return;
        }
        self.partial_header = true;
        let room = H2_PRIOR_KNOWLEDGE
            .len()
            .saturating_sub(self.request_head.len())
            .min(fresh.len());
        self.request_head
            .extend_from_slice(fresh.get(..room).unwrap_or_default());
        if header_terminator_seen(&self.header_tail, fresh)
            && !self.request_head.starts_with(H2_PRIOR_KNOWLEDGE)
        {
            self.header_done = true;
            self.header_tail.clear();
            return;
        }
        let mut joined = std::mem::take(&mut self.header_tail);
        joined.extend_from_slice(fresh);
        let start = joined.len().saturating_sub(3);
        self.header_tail = joined.split_off(start);
    }

    fn offers_interim_response(&self, first_buffer: &[u8], total_bytes: usize) -> bool {
        total_bytes > 0
            && first_buffer.len() == total_bytes
            && (total_bytes == self.interim_unsent || is_interim_response(first_buffer))
    }

    fn note_write_offered(&mut self, interim: bool) {
        if !interim {
            self.response_started = self.header_done;
        }
    }

    fn note_write_progress(
        &mut self,
        outcome: &Poll<std::io::Result<usize>>,
        interim: bool,
        total_bytes: usize,
        context: &mut Context<'_>,
    ) {
        let Poll::Ready(Ok(written)) = outcome else {
            return;
        };
        if interim {
            self.interim_unsent = total_bytes.saturating_sub(*written);
            return;
        }
        self.interim_unsent = 0;
        if *written > 0 && !self.header_done {
            self.reset_header_timer();
            let _ = self.header_timer.as_mut().poll(context);
        }
    }

    fn guard_write<T>(
        &mut self,
        outcome: Poll<std::io::Result<T>>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<T>> {
        if outcome.is_ready() {
            self.write_stalled = false;
            return outcome;
        }
        if !self.write_stalled {
            self.write_stalled = true;
            self.write_timer
                .as_mut()
                .reset(tokio::time::Instant::now() + self.write_idle);
        }
        match self.write_timer.as_mut().poll(context) {
            Poll::Ready(()) => {
                self.metrics.count_write_timeout();
                Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the client stopped reading the response",
                )))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

fn is_interim_response(bytes: &[u8]) -> bool {
    bytes.starts_with(INTERIM_STATUS_PREFIX)
        && bytes
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .is_some_and(|end| end + 4 == bytes.len())
}

fn header_terminator_seen(tail: &[u8], fresh: &[u8]) -> bool {
    let ends_headers = |slice: &[u8]| {
        slice.windows(4).any(|window| window == b"\r\n\r\n")
            || slice.windows(2).any(|window| window == b"\n\n")
    };
    if ends_headers(fresh) {
        return true;
    }
    if tail.is_empty() {
        return false;
    }
    let mut joined = Vec::with_capacity(tail.len() + 4);
    joined.extend_from_slice(tail);
    joined.extend_from_slice(fresh.get(..fresh.len().min(4)).unwrap_or_default());
    ends_headers(&joined)
}

impl AsyncRead for LimitedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.header_done && this.response_started {
            this.restart_header_clock();
        }
        if this.header_done {
            return Pin::new(&mut this.inner).poll_read(context, buffer);
        }
        if this.header_timer.is_elapsed() {
            return Poll::Ready(Err(this.header_timeout()));
        }
        let before = buffer.filled().len();
        match Pin::new(&mut this.inner).poll_read(context, buffer) {
            Poll::Ready(Ok(())) => {
                let fresh = buffer.filled().get(before..).unwrap_or_default();
                this.note_header_bytes(fresh);
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => match this.header_timer.as_mut().poll(context) {
                Poll::Ready(()) => Poll::Ready(Err(this.header_timeout())),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl AsyncWrite for LimitedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let interim = this.offers_interim_response(buffer, buffer.len());
        this.note_write_offered(interim);
        let outcome = Pin::new(&mut this.inner).poll_write(context, buffer);
        this.note_write_progress(&outcome, interim, buffer.len(), context);
        this.guard_write(outcome, context)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let outcome = Pin::new(&mut this.inner).poll_flush(context);
        if matches!(outcome, Poll::Ready(Ok(()))) && this.header_done && this.response_started {
            this.restart_header_clock();
            let _ = this.header_timer.as_mut().poll(context);
        }
        this.guard_write(outcome, context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(context)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffers: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let total_bytes: usize = buffers.iter().map(|buffer| buffer.len()).sum();
        let first_buffer = buffers
            .iter()
            .find(|buffer| !buffer.is_empty())
            .map_or_else(<&[u8]>::default, |buffer| &**buffer);
        let interim = this.offers_interim_response(first_buffer, total_bytes);
        this.note_write_offered(interim);
        let outcome = Pin::new(&mut this.inner).poll_write_vectored(context, buffers);
        this.note_write_progress(&outcome, interim, total_bytes, context);
        this.guard_write(outcome, context)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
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

fn route_label(path: &str) -> String {
    match path {
        "/healthz" | "/startupz" | "/readyz" | "/metrics" | "/v1/tools" | "/v1/openapi.json" => {
            path.to_owned()
        }
        "/v1" => "/v1/unknown".to_owned(),
        _ => match path.strip_prefix("/v1/") {
            Some(name) => crate::tools::specs::find(name)
                .map_or_else(|| "/v1/unknown".to_owned(), |spec| spec.rest_path()),
            None => "mcp".to_owned(),
        },
    }
}

fn is_unmetered_path(path: &str) -> bool {
    matches!(path, "/healthz" | "/startupz" | "/readyz" | "/metrics")
}

fn is_mcp_path(path: &str) -> bool {
    !(is_unmetered_path(path) || path == "/v1" || path.starts_with("/v1/"))
}

async fn track_route(State(state): State<HttpState>, request: Request, next: Next) -> Response {
    let route = route_label(full_path(&request));
    let started = Instant::now();
    let response = next.run(request).await;
    state
        .http_metrics
        .record_route(route, response.status(), started.elapsed());
    response
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn readiness_problem(state: &HttpState) -> Option<Value> {
    if state.draining.load(Ordering::SeqCst) {
        return Some(
            Error::Refused {
                code: code::SHUTTING_DOWN,
                message: "the server is shutting down and takes no new work".to_owned(),
                remedy: "Send new requests to another instance; this one stops accepting connections in a few seconds.",
            }
            .to_json(),
        );
    }
    if let Some(body) = &state.readiness_failure {
        return Some(body.as_ref().clone());
    }
    if state.handler.context.ledger.healthy() {
        return None;
    }
    let ledger = state.handler.context.ledger.clone();
    let healthy = tokio::task::spawn_blocking(move || {
        let _ = ledger.recover_if_unhealthy();
        ledger.healthy()
    })
    .await
    .unwrap_or(false);
    (!healthy).then(|| {
        let message = state.handler.context.ledger.last_fault().map_or_else(
            || "the call ledger failed its last write".to_owned(),
            |fault| format!("the call ledger failed its last write: {fault}"),
        );
        Error::Refused {
            code: code::LEDGER_FAULT,
            message,
            remedy: "Check free space and permissions in the ledger directory; `ownserp doctor` names the path. Readiness returns once the ledger writes again.",
        }
        .to_json()
    })
}

fn minimal_problem(problem: &Value) -> Response {
    let code = problem
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(code::INTERNAL_ERROR);
    rest::problem(&json!({ "code": code }), None, None)
}

async fn readyz(State(state): State<HttpState>) -> Response {
    let Some(problem) = readiness_problem(&state).await else {
        return (StatusCode::OK, "ready").into_response();
    };
    if let Some(suppressed) = state.readiness_log.admit(Instant::now()) {
        tracing::warn!(
            %problem,
            suppressed,
            "/readyz answered 503; the detail is logged at most once a minute and shown in /metrics"
        );
    }
    minimal_problem(&problem)
}

async fn metrics_handler(State(state): State<HttpState>) -> Response {
    let (calls, errors, inflight) = state.metrics.snapshot();
    let mut body = Map::new();
    body.insert("calls".to_owned(), json!(calls));
    body.insert("errors".to_owned(), json!(errors));
    body.insert("inflight".to_owned(), json!(inflight));
    body.insert("byTool".to_owned(), json!(state.metrics.per_tool()));
    body.extend(state.http_metrics.to_json());
    let problem = readiness_problem(&state).await;
    body.insert(
        "readiness".to_owned(),
        json!({ "ready": problem.is_none(), "problem": problem }),
    );
    body.insert("ledger".to_owned(), ledger_metrics(&state).await);
    (StatusCode::OK, Json(Value::Object(body))).into_response()
}

async fn ledger_metrics(state: &HttpState) -> Value {
    let context = &state.handler.context;
    let ledger = context.ledger.clone();
    let read =
        tokio::task::spawn_blocking(move || (ledger.totals(), ledger.committed_credits())).await;
    let (totals, committed, stale) = match read {
        Ok((Ok(totals), committed)) => (totals, committed, false),
        Ok((Err(_), committed)) => (context.ledger.snapshot(), committed, true),
        Err(_) => (
            context.ledger.snapshot(),
            context.ledger.committed_credits(),
            true,
        ),
    };
    let mut body = Map::new();
    body.insert("healthy".to_owned(), json!(context.ledger.healthy()));
    body.insert("stale".to_owned(), json!(stale));
    body.insert("calls".to_owned(), json!(totals.calls));
    body.insert("creditsSpent".to_owned(), json!(totals.credits));
    body.insert("tokensServed".to_owned(), json!(totals.tokens));
    body.insert("tokensSaved".to_owned(), json!(totals.tokens_saved));
    body.insert("cacheHits".to_owned(), json!(totals.cache_hits));
    body.insert("queued".to_owned(), json!(context.ledger.queued()));
    body.insert(
        "queuedOldestSecs".to_owned(),
        json!(context.ledger.queued_oldest_secs()),
    );
    body.insert("lost".to_owned(), json!(context.ledger.lost()));
    body.insert(
        "lostCredits".to_owned(),
        json!(context.ledger.lost_credits()),
    );
    if let Some(budget) = context.settings.session_budget_credits() {
        body.insert("budgetCredits".to_owned(), json!(budget));
        body.insert(
            "budgetRemaining".to_owned(),
            json!(budget.saturating_sub(committed)),
        );
    }
    Value::Object(body)
}

async fn reject_origin(request: Request, next: Next) -> Response {
    if request.headers().contains_key(axum::http::header::ORIGIN) {
        return refusal(
            Error::Refused {
                code: code::ORIGIN_REFUSED,
                message: "this server refuses requests that carry an Origin header".to_owned(),
                remedy: "Connect over stdio, or call the server from a non-browser client that sends no Origin header.",
            },
            request_id_of(&request).as_deref(),
            None,
        );
    }
    next.run(request).await
}

fn busy(message: &str, instance: Option<&str>) -> Response {
    refusal(
        Error::Refused {
            code: code::BUSY,
            message: message.to_owned(),
            remedy: "Retry after one second.",
        },
        instance,
        Some("1"),
    )
}

async fn gate_requests(
    State(state): State<HttpState>,
    mut request: Request,
    next: Next,
) -> Response {
    if is_unmetered_path(full_path(&request)) {
        return next.run(request).await;
    }
    let instance = request_id_of(&request);
    let Ok(_permit) = state.gate.clone().try_acquire_owned() else {
        return busy(
            "too many requests are already in flight on this server",
            instance.as_deref(),
        );
    };
    let _caller_hold = match (&state.caller_gate, request.extensions().get::<Caller>()) {
        (Some(gate), Some(caller)) => match gate.try_enter(caller.name()) {
            Some(hold) => Some(hold),
            None => {
                return busy(
                    "this caller already holds its share of the in-flight requests",
                    instance.as_deref(),
                );
            }
        },
        _ => None,
    };
    let identity = CallIdentity::http()
        .with_caller(request.extensions().get::<Caller>().map(Caller::name))
        .with_request_id(instance.as_deref());
    request.extensions_mut().insert(identity);
    let backstop = state
        .request_deadline
        .saturating_add(Duration::from_secs(SHUTDOWN_GRACE_SECS));
    match tokio::time::timeout(backstop, next.run(request)).await {
        Ok(response) => response,
        Err(_) => refusal(Error::DeadlineExceeded, instance.as_deref(), None),
    }
}

fn mcp_tool_calls(message: &Value) -> u64 {
    match message {
        Value::Object(members) => {
            u64::from(members.get("method").and_then(Value::as_str) == Some("tools/call"))
        }
        Value::Array(messages) => messages.iter().map(mcp_tool_calls).sum(),
        _ => 0,
    }
}

async fn count_mcp_tool_calls(
    State(state): State<HttpState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(caller) = request.extensions().get::<Caller>().cloned() else {
        return next.run(request).await;
    };
    let announced = request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if request.method() != Method::POST
        || !is_mcp_path(full_path(&request))
        || announced.is_some_and(|length| length > MAX_BODY_BYTES)
    {
        return next.run(request).await;
    }
    let instance = request_id_of(&request);
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return rest::bad_request(
                StatusCode::BAD_REQUEST,
                format!(
                    "the request body could not be read within {MAX_BODY_BYTES} bytes: {error}"
                ),
                instance.as_deref(),
            );
        }
    };
    let calls =
        serde_json::from_slice::<Value>(&bytes).map_or(0, |message| mcp_tool_calls(&message));
    if calls > 0 {
        state
            .http_metrics
            .count_caller_tool_calls(caller.name(), calls);
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn assign_request_id(
    State(state): State<HttpState>,
    mut request: Request,
    next: Next,
) -> Response {
    let incoming = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| valid_request_id(value));
    let id = incoming.map_or_else(
        || {
            format!(
                "{:x}-{:x}",
                unix_nanos(),
                state.request_seq.fetch_add(1, Ordering::Relaxed)
            )
        },
        str::to_owned,
    );
    let span = tracing::info_span!(
        "http_request",
        request_id = %id,
        method = %request.method(),
        path = %request.uri().path(),
        client = tracing::field::Empty,
        caller = tracing::field::Empty,
    );
    if let Some(client) = client_ip(&state, &request) {
        span.record("client", tracing::field::display(client));
    }
    request.extensions_mut().insert(RequestId(id.clone()));
    let mut response = next.run(request).instrument(span.clone()).await;
    span.in_scope(|| {
        tracing::debug!(status = %response.status().as_u16(), "http request completed");
    });
    if let Ok(value) = HeaderValue::from_str(&id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}

fn host_refusal(message: &str, request: &Request) -> Response {
    refusal(
        Error::Refused {
            code: code::HOST_REFUSED,
            message: message.to_owned(),
            remedy: HOST_REMEDY,
        },
        request_id_of(request).as_deref(),
        None,
    )
}

async fn require_host(State(state): State<HttpState>, request: Request, next: Next) -> Response {
    let mut values = request.headers().get_all(axum::http::header::HOST).iter();
    let first = values.next();
    if values.next().is_some() {
        return host_refusal("the request carries more than one Host header", &request);
    }
    let host = match first {
        Some(value) => value.to_str().ok().and_then(parse_host),
        None => request
            .uri()
            .authority()
            .and_then(|authority| parse_host(authority.as_str())),
    };
    let Some(host) = host else {
        return host_refusal("the Host header is missing or malformed", &request);
    };
    let accepted = state
        .allowed_hosts
        .iter()
        .filter_map(|allowed| parse_host(allowed))
        .any(|allowed| host_matches(&host, &allowed));
    if accepted {
        next.run(request).await
    } else {
        host_refusal(
            "the Host header is not in this server's allowed list",
            &request,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostIdentity {
    host: String,
    port: Option<u16>,
}

fn parse_host(value: &str) -> Option<HostIdentity> {
    let authority: axum::http::uri::Authority = value.parse().ok()?;
    if authority.as_str().contains('@') {
        return None;
    }
    let raw = authority.host();
    let host = raw
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(raw);
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(HostIdentity {
        host,
        port: authority.port_u16(),
    })
}

fn host_matches(request: &HostIdentity, allowed: &HostIdentity) -> bool {
    request.host == allowed.host
        && match allowed.port {
            Some(port) => request.port == Some(port),
            None => true,
        }
}

fn matching_token<'a>(tokens: &'a [NamedToken], presented: &str) -> Option<&'a NamedToken> {
    tokens.iter().fold(None, |matched, token| {
        let is_match = token_matches(presented, token.secret.expose_secret());
        matched.or(is_match.then_some(token))
    })
}

async fn require_bearer(
    State(state): State<HttpState>,
    mut request: Request,
    next: Next,
) -> Response {
    if state.tokens.is_empty() {
        return next.run(request).await;
    }
    let caller = bearer_token(&request)
        .and_then(|token| matching_token(&state.tokens, token))
        .map(|token| Caller(Arc::clone(&token.name)));
    if let Some(caller) = caller {
        tracing::Span::current().record("caller", caller.name());
        state.http_metrics.count_caller_request(caller.name());
        request.extensions_mut().insert(caller.clone());
        let response = next.run(request).await;
        if matches!(
            response.status(),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ) {
            state.http_metrics.count_caller_refused(caller.name());
        }
        return response;
    }
    let instance = request_id_of(&request);
    let client = client_ip(&state, &request);
    let now = Instant::now();
    if let Some(remaining) = client.and_then(|address| state.failed_auth.locked_for(address, now)) {
        state.http_metrics.count_locked_refusal();
        return refusal(
            Error::Refused {
                code: code::AUTH_RATE_LIMITED,
                message: "too many failed authentication attempts from this address".to_owned(),
                remedy: LOCKOUT_REMEDY,
            },
            instance.as_deref(),
            Some(&remaining.to_string()),
        );
    }
    state.http_metrics.count_auth_failure();
    if request.headers().contains_key(AUTHORIZATION)
        && let Some(address) = client
        && state.failed_auth.note_failure(address, now)
    {
        state.http_metrics.count_lockout();
        tracing::warn!(
            client = %address,
            lock_secs = LOCKOUT_SECS,
            "address locked after repeated failed authentication"
        );
    }
    let mut response = refusal(
        Error::Refused {
            code: code::UNAUTHORIZED,
            message: "the bearer token is missing or wrong".to_owned(),
            remedy: UNAUTHORIZED_REMEDY,
        },
        instance.as_deref(),
        None,
    );
    response.headers_mut().insert(
        axum::http::header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer"),
    );
    response
}

fn bearer_token(request: &Request) -> Option<&str> {
    let value = request.headers().get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0)
}

fn token_matches(presented: &str, expected: &str) -> bool {
    let left = Sha256::digest(presented.as_bytes());
    let right = Sha256::digest(expected.as_bytes());
    constant_time_eq(&left, &right)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

fn allowed_hosts(bind: &str, configured: Option<&[String]>) -> Vec<String> {
    if let Some(hosts) = configured
        && !hosts.is_empty()
    {
        return hosts.to_vec();
    }
    let host = bind_host(bind);
    if unspecified_bind(bind) {
        tracing::warn!(
            bind = %bind,
            "the bind address is unspecified and no allowed hosts are configured; requests will be rejected as host not allowed until OWNSERP_ALLOWED_HOSTS names the Host a client sends"
        );
    }
    let authority_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let mut hosts = vec![
        authority_host.clone(),
        bind.to_owned(),
        format!("{authority_host}:443"),
    ];
    if bind_is_loopback(bind) {
        for alias in ["localhost", "127.0.0.1", "[::1]"] {
            if !hosts.iter().any(|entry| entry == alias) {
                hosts.push(alias.to_owned());
            }
        }
    }
    hosts
}

fn unspecified_bind(bind: &str) -> bool {
    bind_host(bind)
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_unspecified())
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
pub(super) mod tests {
    use super::*;
    use axum::http::Request as HttpRequest;
    use axum::http::header::RETRY_AFTER;
    use tower::ServiceExt;

    static SETTINGS_SERIAL: AtomicU64 = AtomicU64::new(0);

    pub(in crate::server) fn test_settings(
        label: &str,
        env: &[(&'static str, &'static str)],
        enable_batch: bool,
    ) -> Settings {
        let serial = SETTINGS_SERIAL.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ownserp-http-{}-{label}-{serial}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let env = env.to_vec();
        Settings::load_with_keychain(
            crate::config::Overrides {
                profile: Some(profile),
                ledger_dir: Some(dir),
                cache_ttl_secs: Some(0),
                enable_batch: Some(enable_batch),
                ..crate::config::Overrides::default()
            },
            move |name| {
                env.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            },
            || Ok(None),
        )
        .expect("settings load")
    }

    fn state(tokens: &[(&str, &str)]) -> HttpState {
        HttpState {
            tokens: Arc::new(
                tokens
                    .iter()
                    .map(|(name, token)| NamedToken {
                        name: Arc::from(*name),
                        secret: SecretString::from(*token),
                    })
                    .collect(),
            ),
            metrics: Arc::new(Metrics::default()),
            http_metrics: Arc::new(HttpMetrics::default()),
            failed_auth: Arc::new(FailedAuth::default()),
            gate: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
            caller_gate: None,
            trusted_proxies: Arc::new(Vec::new()),
            request_seq: Arc::new(AtomicU64::new(0)),
            readiness_failure: None,
            readiness_log: Arc::new(LogLimiter::new(Duration::from_secs(READINESS_LOG_SECS))),
            draining: Arc::new(AtomicBool::new(false)),
            allowed_hosts: Arc::new(vec!["localhost".to_owned()]),
            request_deadline: Duration::from_secs(30),
            handler: OwnserpHandler::new(test_settings("state", &[], false)).expect("handler"),
        }
    }

    fn app(state: HttpState) -> Router {
        Router::new()
            .route("/probe", get(|| async { "ok" }))
            .route("/readyz", get(|| async { "ready" }))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                require_bearer,
            ))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                assign_request_id,
            ))
            .with_state(state)
    }

    fn host_app(state: HttpState) -> Router {
        Router::new()
            .route("/probe", get(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(state.clone(), require_host))
            .with_state(state)
    }

    fn probe() -> HttpRequest<Body> {
        HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .body(Body::empty())
            .expect("request")
    }

    fn probe_with_token(token: &str) -> HttpRequest<Body> {
        HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request")
    }

    fn peer(mut request: HttpRequest<Body>, address: SocketAddr) -> HttpRequest<Body> {
        request.extensions_mut().insert(ConnectInfo(address));
        request
    }

    async fn json_of(response: Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body");
        serde_json::from_slice(&body).expect("json body")
    }

    #[tokio::test]
    async fn the_bearer_gate_rejects_then_accepts() {
        let router = app(state(&[("ci", "secret")]));
        let denied = router.clone().oneshot(probe()).await.expect("response");
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            denied
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer")
        );
        let allowed = router
            .oneshot(probe_with_token("secret"))
            .await
            .expect("response");
        assert_eq!(allowed.status(), StatusCode::OK);
        assert!(allowed.headers().contains_key("x-request-id"));
    }

    #[tokio::test]
    async fn an_open_router_needs_no_token() {
        let router = app(state(&[]));
        let response = router.oneshot(probe()).await.expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn the_request_id_is_echoed_when_valid() {
        let router = app(state(&[]));
        let request = HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .header("x-request-id", "client-42")
            .body(Body::empty())
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(
            response
                .headers()
                .get("x-request-id")
                .and_then(|value| value.to_str().ok()),
            Some("client-42")
        );
    }

    #[tokio::test]
    async fn wrong_tokens_lock_the_address_across_source_ports() {
        let state = state(&[("ci", "secret")]);
        let http_metrics = Arc::clone(&state.http_metrics);
        let router = app(state);
        for port in 0..FAILED_AUTH_LIMIT {
            let address = SocketAddr::from(([127, 0, 0, 1], 4000 + port as u16));
            let response = router
                .clone()
                .oneshot(peer(probe_with_token("wrong"), address))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let refused = router
            .clone()
            .oneshot(peer(
                probe_with_token("wrong"),
                SocketAddr::from(([127, 0, 0, 1], 5999)),
            ))
            .await
            .expect("response");
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry_after: u64 = refused
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .expect("retry-after");
        assert!((1..=LOCKOUT_SECS).contains(&retry_after));
        assert_eq!(json_of(refused).await["code"], "ownserp.auth_rate_limited");
        let missing = router
            .clone()
            .oneshot(peer(probe(), SocketAddr::from(([127, 0, 0, 1], 6000))))
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::TOO_MANY_REQUESTS);
        let other_address = router
            .clone()
            .oneshot(peer(
                probe_with_token("wrong"),
                SocketAddr::from(([127, 0, 0, 2], 4000)),
            ))
            .await
            .expect("response");
        assert_eq!(other_address.status(), StatusCode::UNAUTHORIZED);
        let admitted = router
            .oneshot(peer(
                probe_with_token("secret"),
                SocketAddr::from(([127, 0, 0, 1], 6001)),
            ))
            .await
            .expect("response");
        assert_eq!(admitted.status(), StatusCode::OK);
        let counts = http_metrics.to_json();
        assert_eq!(counts["auth"]["lockouts"], 1);
        assert_eq!(counts["auth"]["lockedRefusals"], 2);
        assert_eq!(counts["auth"]["failures"], 6);
    }

    #[test]
    fn a_lock_ends_thirty_seconds_after_the_last_failure() {
        let failed = FailedAuth::default();
        let address: IpAddr = "198.51.100.7".parse().expect("ip");
        let start = Instant::now();
        for _ in 1..FAILED_AUTH_LIMIT {
            assert!(!failed.note_failure(address, start));
        }
        assert!(failed.locked_for(address, start).is_none());
        assert!(failed.note_failure(address, start));
        assert_eq!(failed.locked_for(address, start), Some(LOCKOUT_SECS));
        let later = start + Duration::from_secs(LOCKOUT_SECS - 1);
        assert_eq!(failed.locked_for(address, later), Some(1));
        let after = start + Duration::from_secs(LOCKOUT_SECS + 1);
        assert_eq!(failed.locked_for(address, after), None);
        assert_eq!(failed.len(), 0);
    }

    #[test]
    fn failures_older_than_the_window_start_a_new_count() {
        let failed = FailedAuth::default();
        let address: IpAddr = "198.51.100.8".parse().expect("ip");
        let start = Instant::now();
        for _ in 1..FAILED_AUTH_LIMIT {
            failed.note_failure(address, start);
        }
        let later = start + Duration::from_secs(FAILED_AUTH_WINDOW_SECS + 1);
        assert!(!failed.note_failure(address, later));
        assert!(failed.locked_for(address, later).is_none());
    }

    #[test]
    fn the_failed_auth_map_evicts_the_oldest_key_at_its_cap() {
        let failed = FailedAuth::default();
        let start = Instant::now();
        for index in 0..MAX_FAILED_AUTH_ENTRIES {
            let index = u32::try_from(index).expect("index");
            let address = IpAddr::V4(std::net::Ipv4Addr::from(0x0a00_0000 + index));
            failed.note_failure(address, start + Duration::from_millis(u64::from(index)));
        }
        assert_eq!(failed.len(), MAX_FAILED_AUTH_ENTRIES);
        let newest: IpAddr = "192.0.2.1".parse().expect("ip");
        let now = start + Duration::from_secs(2);
        failed.note_failure(newest, now);
        assert_eq!(failed.len(), MAX_FAILED_AUTH_ENTRIES);
        let entries = lock(&failed.entries);
        assert!(entries.contains_key(&newest));
        assert!(!entries.contains_key(&"10.0.0.0".parse::<IpAddr>().expect("ip")));
        assert!(entries.contains_key(&"10.0.0.1".parse::<IpAddr>().expect("ip")));
    }

    #[test]
    fn ipv6_addresses_share_one_key_per_64_prefix() {
        let one: IpAddr = "2001:db8:1:2:aaaa::1".parse().expect("ip");
        let two: IpAddr = "2001:db8:1:2:bbbb::9".parse().expect("ip");
        let other: IpAddr = "2001:db8:1:3::1".parse().expect("ip");
        assert_eq!(lockout_key(one), lockout_key(two));
        assert_ne!(lockout_key(one), lockout_key(other));
        let mapped: IpAddr = "::ffff:192.0.2.4".parse().expect("ip");
        assert_eq!(
            lockout_key(mapped),
            "192.0.2.4".parse::<IpAddr>().expect("ip")
        );
    }

    fn networks(entries: &[&str]) -> Vec<IpNetwork> {
        entries
            .iter()
            .map(|entry| IpNetwork::parse(entry).expect("network"))
            .collect()
    }

    fn forwarded(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(
                "x-forwarded-for",
                HeaderValue::from_str(value).expect("header"),
            );
        }
        headers
    }

    #[test]
    fn an_untrusted_peer_cannot_name_its_own_address() {
        let peer: IpAddr = "203.0.113.9".parse().expect("ip");
        let headers = forwarded(&["198.51.100.1"]);
        assert_eq!(client_address(&headers, peer, &[]), peer);
        assert_eq!(
            client_address(&headers, peer, &networks(&["10.0.0.0/8"])),
            peer
        );
    }

    #[test]
    fn a_trusted_proxy_chain_is_walked_from_the_right() {
        let trusted = networks(&["10.0.0.0/8", "192.0.2.10"]);
        let peer: IpAddr = "10.1.1.1".parse().expect("ip");
        let headers = forwarded(&["198.51.100.66, 203.0.113.5", "192.0.2.10, 10.2.2.2"]);
        assert_eq!(
            client_address(&headers, peer, &trusted),
            "203.0.113.5".parse::<IpAddr>().expect("ip")
        );
        let all_trusted = forwarded(&["10.3.3.3"]);
        assert_eq!(client_address(&all_trusted, peer, &trusted), peer);
        let broken = forwarded(&["203.0.113.5, not-an-address"]);
        assert_eq!(client_address(&broken, peer, &trusted), peer);
        let with_port = forwarded(&["[2001:db8::7]:4431"]);
        assert_eq!(
            client_address(&with_port, peer, &trusted),
            "2001:db8::7".parse::<IpAddr>().expect("ip")
        );
        assert_eq!(client_address(&HeaderMap::new(), peer, &trusted), peer);
    }

    #[tokio::test]
    async fn clients_behind_a_trusted_proxy_are_locked_separately() {
        let mut state = state(&[("ci", "secret")]);
        state.trusted_proxies = Arc::new(networks(&["127.0.0.1"]));
        let router = app(state);
        let proxy = SocketAddr::from(([127, 0, 0, 1], 7000));
        let from = |client: &str| {
            let mut request = probe_with_token("wrong");
            request.headers_mut().insert(
                "x-forwarded-for",
                HeaderValue::from_str(client).expect("header"),
            );
            peer(request, proxy)
        };
        for _ in 0..FAILED_AUTH_LIMIT {
            let response = router
                .clone()
                .oneshot(from("198.51.100.20"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let locked = router
            .clone()
            .oneshot(from("198.51.100.20"))
            .await
            .expect("response");
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
        let neighbor = router
            .oneshot(from("198.51.100.21"))
            .await
            .expect("response");
        assert_eq!(neighbor.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn one_caller_holds_at_most_seven_eighths_of_the_slots() {
        let gate = Arc::new(CallerGate::new(8));
        let holds: Vec<CallerHold> = (0..7)
            .map(|_| gate.try_enter("alpha").expect("hold"))
            .collect();
        assert!(gate.try_enter("alpha").is_none());
        let other = gate.try_enter("beta").expect("another caller still enters");
        drop(holds);
        drop(other);
        assert!(lock(&gate.held).is_empty());
        assert!(gate.try_enter("alpha").is_some());
        assert_eq!(CallerGate::new(MAX_CONCURRENT_REQUESTS).per_caller, 112);
    }

    #[test]
    fn mcp_tool_calls_are_counted_in_single_and_batched_messages() {
        assert_eq!(
            mcp_tool_calls(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call"})),
            1
        );
        assert_eq!(
            mcp_tool_calls(&json!([
                {"method": "tools/call"},
                {"method": "tools/list"},
                {"method": "tools/call"}
            ])),
            2
        );
        assert_eq!(mcp_tool_calls(&json!({"method": "initialize"})), 0);
        assert_eq!(mcp_tool_calls(&json!("tools/call")), 0);
    }

    #[test]
    fn route_labels_stay_bounded() {
        assert_eq!(route_label("/healthz"), "/healthz");
        assert_eq!(route_label("/v1/search"), "/v1/search");
        assert_eq!(route_label("/v1/no_such_tool"), "/v1/unknown");
        assert_eq!(route_label("/v1/a/b"), "/v1/unknown");
        assert_eq!(route_label("/mcp"), "mcp");
        assert_eq!(route_label("/anything"), "mcp");
        assert!(is_mcp_path("/mcp"));
        assert!(!is_mcp_path("/v1/search"));
        assert!(!is_mcp_path("/metrics"));
    }

    #[tokio::test]
    async fn the_bearer_scheme_is_case_insensitive() {
        let router = app(state(&[("ci", "secret")]));
        for scheme in ["bearer", "BEARER", "BeArEr"] {
            let request = HttpRequest::builder()
                .uri("/probe")
                .header(axum::http::header::HOST, "localhost")
                .header(AUTHORIZATION, format!("{scheme} secret"))
                .body(Body::empty())
                .expect("request");
            let response = router.clone().oneshot(request).await.expect("response");
            assert_eq!(response.status(), StatusCode::OK, "scheme {scheme}");
        }
    }

    #[tokio::test]
    async fn an_origin_header_is_rejected() {
        let router = Router::new()
            .route("/probe", get(|| async { "ok" }))
            .layer(middleware::from_fn(reject_origin));
        let request = HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::ORIGIN, "https://example.org")
            .body(Body::empty())
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    async fn host_status(allowed: &str, uri: &str, host_header: Option<&str>) -> StatusCode {
        let mut state = state(&[]);
        state.allowed_hosts = Arc::new(vec![allowed.to_owned()]);
        let mut builder = HttpRequest::builder().uri(uri);
        if let Some(host) = host_header {
            builder = builder.header(axum::http::header::HOST, host);
        }
        let request = builder.body(Body::empty()).expect("request");
        host_app(state)
            .oneshot(request)
            .await
            .expect("response")
            .status()
    }

    #[tokio::test]
    async fn an_http2_style_authority_counts_as_the_host() {
        assert_eq!(
            host_status("localhost", "http://localhost/probe", None).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_repeated_host_header_is_refused() {
        let router = host_app(state(&[]));
        let mut request = probe();
        request.headers_mut().append(
            axum::http::header::HOST,
            HeaderValue::from_static("localhost"),
        );
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = json_of(response).await;
        assert_eq!(body["code"], "ownserp.host_refused");
        assert!(
            body["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("more than one"))
        );
    }

    #[test]
    fn bearer_comparison_matches_only_equal_bytes() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"tokeN"));
        assert!(!constant_time_eq(b"token", b"tokens"));
    }

    #[test]
    fn request_id_validation_accepts_the_common_shape() {
        assert!(valid_request_id("d1f2-3a4b"));
        assert!(valid_request_id("req.123_ABC"));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("has space"));
        assert!(!valid_request_id(&"a".repeat(MAX_REQUEST_ID + 1)));
    }

    fn matches_entry(allowed: &str, host: &str) -> bool {
        host_matches(
            &parse_host(host).expect("host"),
            &parse_host(allowed).expect("allowed"),
        )
    }

    #[test]
    fn a_host_entry_with_a_port_must_match_the_port() {
        assert!(matches_entry("example.com:443", "example.com:443"));
        assert!(!matches_entry("example.com:443", "example.com:8080"));
    }

    #[test]
    fn host_matching_ignores_case_and_refuses_a_trailing_dot() {
        assert!(matches_entry("example.com", "Example.COM"));
        assert!(!matches_entry("example.com", "Example.COM."));
    }

    #[test]
    fn the_host_parser_keeps_ipv6_and_rejects_a_bare_colon() {
        assert_eq!(
            parse_host("[::1]:8777").expect("ipv6").host,
            "::1".to_owned()
        );
        assert_eq!(parse_host("127.0.0.1:8777").expect("ipv4").port, Some(8777));
        assert!(parse_host("::1").is_none());
        assert!(parse_host(":443").is_none());
        assert!(parse_host("has space").is_none());
    }

    #[tokio::test]
    async fn a_host_entry_with_a_port_rejects_another_port() {
        assert_eq!(
            host_status("example.com:443", "/probe", Some("example.com:8080")).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn an_invalid_host_header_is_rejected_instead_of_using_the_uri() {
        assert_eq!(
            host_status("localhost", "http://localhost/probe", Some("bad host")).await,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn a_loopback_bind_accepts_every_loopback_spelling() {
        let hosts = allowed_hosts("127.0.0.1:8777", None);
        assert!(hosts.iter().any(|host| host == "localhost"));
        assert!(hosts.iter().any(|host| host == "127.0.0.1"));
        assert!(hosts.iter().any(|host| host == "[::1]"));
    }

    #[test]
    fn an_ipv6_bind_formats_its_entries_with_brackets() {
        let hosts = allowed_hosts("[::1]:8777", None);
        assert!(hosts.iter().any(|host| host == "[::1]:443"));
        assert!(!hosts.iter().any(|host| host == "::1:443"));
    }

    #[test]
    fn an_unspecified_bind_is_recognized() {
        assert!(unspecified_bind("0.0.0.0:8777"));
        assert!(unspecified_bind("[::]:8777"));
        assert!(!unspecified_bind("127.0.0.1:8777"));
        assert!(!unspecified_bind("localhost:8777"));
    }

    #[tokio::test]
    async fn a_transport_refusal_carries_the_error_contract() {
        let response = refusal(
            Error::Refused {
                code: "ownserp.origin_refused",
                message: "no origin".to_owned(),
                remedy: "Connect over stdio.",
            },
            Some("req-7"),
            Some("1"),
        );
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("1"))
        );
        assert_eq!(
            response.headers().get(axum::http::header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/problem+json"))
        );
        let value = json_of(response).await;
        assert_eq!(value["type"], "tag:DevOps,2026:ownserp:origin_refused");
        assert_eq!(value["status"], 403);
        assert_eq!(value["detail"], "no origin");
        assert_eq!(value["instance"], "req-7");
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
    async fn a_refusal_names_the_request_id_as_its_instance() {
        let router = app(state(&[("ci", "secret")]));
        let request = HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .header("x-request-id", "client-9")
            .body(Body::empty())
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let value = json_of(response).await;
        assert_eq!(value["instance"], "client-9");
        assert_eq!(value["status"], 401);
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
    async fn a_bare_colon_host_does_not_pass_the_ipv6_allowlist() {
        assert_eq!(
            host_status("::1", "/probe", Some(":443")).await,
            StatusCode::FORBIDDEN
        );
    }

    const ALPHA: &str = "alpha-token-0123456789abcdefghijklmnop";
    const BETA: &str = "beta-token-0123456789abcdefghijklmnopq";

    fn full_app(env: &[(&'static str, &'static str)], max_concurrent: usize) -> (Router, Shared) {
        let settings = test_settings("full", env, false);
        let handler = OwnserpHandler::new(settings.clone()).expect("handler");
        let shared = Shared::new(max_concurrent);
        (build_app(handler, &settings, shared.clone()), shared)
    }

    fn get_with(path: &str, token: Option<&str>) -> HttpRequest<Body> {
        let mut builder = HttpRequest::builder()
            .uri(path)
            .header(axum::http::header::HOST, "localhost");
        if let Some(token) = token {
            builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
        }
        builder.body(Body::empty()).expect("request")
    }

    #[tokio::test]
    async fn probes_and_metrics_skip_the_in_flight_gate() {
        let (router, _) = full_app(&[("SERPER_API_KEY", "test-key")], 0);
        for path in ["/healthz", "/startupz", "/readyz", "/metrics"] {
            let response = router
                .clone()
                .oneshot(get_with(path, None))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
        let gated = router
            .oneshot(get_with("/v1/tools", None))
            .await
            .expect("response");
        assert_eq!(gated.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json_of(gated).await["code"], "ownserp.busy");
    }

    #[tokio::test]
    async fn readyz_is_open_and_answers_only_a_minimal_problem() {
        let (router, shared) = full_app(
            &[(
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0123456789abcdefghijklmnop",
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
            Some(&HeaderValue::from_static(rest::PROBLEM_CONTENT_TYPE))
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

    #[tokio::test]
    async fn every_response_carries_the_security_headers() {
        let (router, _) = full_app(&[], MAX_CONCURRENT_REQUESTS);
        for path in ["/healthz", "/readyz", "/metrics", "/v1/nope"] {
            let response = router
                .clone()
                .oneshot(get_with(path, None))
                .await
                .expect("response");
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
    async fn callers_are_counted_by_name_and_mcp_tool_calls_are_seen() {
        let (router, _) = full_app(
            &[(
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0123456789abcdefghijklmnop,beta:beta-token-0123456789abcdefghijklmnopq",
            )],
            MAX_CONCURRENT_REQUESTS,
        );
        let usage = router
            .clone()
            .oneshot(get_with("/v1/usage", Some(ALPHA)))
            .await
            .expect("response");
        assert_eq!(usage.status(), StatusCode::OK);
        let mcp = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header(axum::http::header::HOST, "localhost")
            .header(AUTHORIZATION, format!("Bearer {ALPHA}"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header(axum::http::header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"usage","arguments":{}}}"#,
            ))
            .expect("request");
        let _ = router.clone().oneshot(mcp).await.expect("response");
        let metrics = router
            .oneshot(get_with("/metrics", Some(BETA)))
            .await
            .expect("response");
        assert_eq!(metrics.status(), StatusCode::OK);
        let body = json_of(metrics).await;
        assert_eq!(body["callers"]["alpha"]["requests"], 2);
        assert_eq!(body["callers"]["alpha"]["toolCalls"], 2);
        assert_eq!(body["callers"]["beta"]["requests"], 1);
        assert_eq!(body["callers"]["beta"]["toolCalls"], 0);
        assert_eq!(body["routes"]["/v1/usage"]["requests"], 1);
        assert_eq!(body["routes"]["mcp"]["requests"], 1);
        assert!(body["ledger"]["healthy"].as_bool().is_some());
        assert!(body["ledger"]["creditsSpent"].is_u64());
        assert!(body["ledger"]["tokensServed"].is_u64());
        assert!(body["ledger"]["tokensSaved"].is_u64());
        assert!(body["ledger"]["cacheHits"].is_u64());
        assert!(body["ledger"]["queuedOldestSecs"].is_null());
        assert_eq!(body["ledger"]["lostCredits"], 0);
        assert!(body["ledger"].get("budgetRemaining").is_none());
        assert_eq!(body["readiness"]["ready"], false);
        for member in ["calls", "errors", "inflight", "byTool"] {
            assert!(body.get(member).is_some(), "{member}");
        }
        for member in [
            "overCap",
            "perIpCap",
            "headerTimeout",
            "unanswered",
            "writeTimeout",
        ] {
            assert!(body["refusedConnections"][member].is_u64(), "{member}");
        }
    }

    #[tokio::test]
    async fn the_budget_left_is_reported_when_a_budget_is_set() {
        let (router, _) = full_app(
            &[("OWNSERP_SESSION_BUDGET_CREDITS", "40")],
            MAX_CONCURRENT_REQUESTS,
        );
        let metrics = router
            .oneshot(get_with("/metrics", None))
            .await
            .expect("response");
        let body = json_of(metrics).await;
        assert_eq!(body["ledger"]["budgetCredits"], 40);
        assert_eq!(body["ledger"]["budgetRemaining"], 40);
    }

    #[tokio::test]
    async fn the_shutdown_turns_readiness_off_before_it_stops_the_server() {
        let draining = AtomicBool::new(false);
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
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
        assert!(!test_settings("uncapped", &[], false).spending_is_capped());
        let budget = test_settings("budget", &[("OWNSERP_SESSION_BUDGET_CREDITS", "40")], false);
        assert!(budget.spending_is_capped());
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
    fn the_token_remedies_name_the_token_file_too() {
        for remedy in [UNAUTHORIZED_REMEDY, LOCKOUT_REMEDY] {
            assert!(remedy.contains("OWNSERP_BEARER_TOKENS"), "{remedy}");
            assert!(remedy.contains("--bearer-token-file"), "{remedy}");
            assert!(remedy.contains("OWNSERP_BEARER_TOKEN_FILE"), "{remedy}");
        }
    }

    async fn serve_limited(
        header_wait: Duration,
        limits: ListenerLimits,
    ) -> (SocketAddr, Arc<HttpMetrics>) {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = tcp.local_addr().expect("address");
        let metrics = Arc::new(HttpMetrics::default());
        let listener = LimitedListener::new(
            tcp,
            header_wait,
            limits,
            Arc::new(Vec::new()),
            Arc::clone(&metrics),
        )
        .tap_io(|_| {});
        let router = Router::new().route("/healthz", get(healthz));
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        (address, metrics)
    }

    async fn read_until_closed(stream: &mut TcpStream, limit: Duration) -> Option<Vec<u8>> {
        let mut received = Vec::new();
        match tokio::time::timeout(limit, stream.read_to_end(&mut received)).await {
            Ok(_) => Some(received),
            Err(_) => None,
        }
    }

    #[tokio::test]
    async fn a_silent_connection_is_closed_at_the_header_deadline() {
        let wait = Duration::from_millis(300);
        let (address, metrics) = serve_limited(wait, ListenerLimits::default()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let started = Instant::now();
        let closed = read_until_closed(&mut stream, Duration::from_secs(5)).await;
        assert!(closed.is_some(), "the server must end a silent connection");
        assert!(started.elapsed() >= Duration::from_millis(250));
        assert_eq!(metrics.to_json()["refusedConnections"]["headerTimeout"], 1);
    }

    #[tokio::test]
    async fn a_half_sent_header_is_closed_at_the_deadline() {
        let wait = Duration::from_millis(300);
        let (address, metrics) = serve_limited(wait, ListenerLimits::default()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n")
            .await
            .expect("write");
        let closed = read_until_closed(&mut stream, Duration::from_secs(5)).await;
        assert!(closed.is_some(), "the server must end a slow header");
        assert_eq!(metrics.to_json()["refusedConnections"]["headerTimeout"], 1);
    }

    #[tokio::test]
    async fn an_idle_keep_alive_connection_is_closed_after_its_answer() {
        let wait = Duration::from_millis(300);
        let (address, metrics) = serve_limited(wait, ListenerLimits::default()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(
            &mut stream,
            b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["headerTimeout"], 0);
    }

    const CLOSING_HEALTHZ: &[u8] =
        b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

    async fn answer_to(stream: &mut TcpStream, request: &[u8]) -> String {
        stream.write_all(request).await.expect("write");
        let received = read_until_closed(stream, Duration::from_secs(5))
            .await
            .expect("the server must close the connection after its answer");
        String::from_utf8_lossy(&received).into_owned()
    }

    async fn busy_answer(address: SocketAddr) -> String {
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let received = read_until_closed(&mut stream, Duration::from_secs(5))
            .await
            .expect("the refusal must close the connection");
        String::from_utf8_lossy(&received).into_owned()
    }

    #[tokio::test]
    async fn a_connection_past_the_cap_gets_a_503_problem() {
        let limits = ListenerLimits {
            max_connections: 1,
            ..ListenerLimits::default()
        };
        let (address, metrics) = serve_limited(Duration::from_secs(5), limits).await;
        let _held = TcpStream::connect(address).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let text = busy_answer(address).await;
        assert!(text.starts_with("HTTP/1.1 503"), "{text}");
        assert!(text.contains("retry-after: 1"), "{text}");
        assert!(text.contains("application/problem+json"), "{text}");
        assert!(text.contains("\"code\":\"ownserp.busy\""), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["overCap"], 1);
    }

    #[tokio::test]
    async fn one_address_is_capped_and_a_closed_connection_frees_its_slot() {
        let limits = ListenerLimits {
            max_per_ip: 1,
            exempt_loopback: false,
            ..ListenerLimits::default()
        };
        let (address, metrics) = serve_limited(Duration::from_secs(5), limits).await;
        let held = TcpStream::connect(address).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let text = busy_answer(address).await;
        assert!(text.starts_with("HTTP/1.1 503"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["perIpCap"], 1);
        drop(held);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut stream, CLOSING_HEALTHZ).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    }

    #[tokio::test]
    async fn blank_lines_before_a_request_do_not_satisfy_the_header_clock() {
        let wait = Duration::from_millis(300);
        let (address, metrics) = serve_limited(wait, ListenerLimits::default()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream.write_all(b"\r\n\r\n").await.expect("write");
        let started = Instant::now();
        let closed = read_until_closed(&mut stream, Duration::from_secs(5)).await;
        assert!(
            closed.is_some(),
            "the server must end a connection that sent only blank lines"
        );
        assert!(started.elapsed() >= Duration::from_millis(250));
        assert_eq!(metrics.to_json()["refusedConnections"]["headerTimeout"], 1);
    }

    #[tokio::test]
    async fn an_http2_preface_never_satisfies_the_header_clock() {
        let wait = Duration::from_millis(300);
        let (address, _) = serve_limited(wait, ListenerLimits::default()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
            .await
            .expect("write");
        let closed = read_until_closed(&mut stream, Duration::from_secs(5)).await;
        assert!(
            closed.is_some(),
            "a stalled HTTP/2 preface must not hold the connection open"
        );
    }

    #[tokio::test]
    async fn the_address_cap_counts_one_ipv6_64_as_one_client() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let listener = LimitedListener::new(
            tcp,
            Duration::from_secs(5),
            ListenerLimits {
                max_per_ip: 1,
                exempt_loopback: false,
                ..ListenerLimits::default()
            },
            Arc::new(Vec::new()),
            Arc::new(HttpMetrics::default()),
        );
        let first: IpAddr = "2001:db8:1:2::1".parse().expect("ip");
        let neighbor: IpAddr = "2001:db8:1:2:ffff::9".parse().expect("ip");
        let elsewhere: IpAddr = "2001:db8:1:3::1".parse().expect("ip");
        let held = listener
            .hold_client(first)
            .expect("the first connection is admitted");
        assert!(listener.hold_client(neighbor).is_none());
        let other = listener
            .hold_client(elsewhere)
            .expect("another /64 is another client");
        drop(held);
        assert!(listener.hold_client(neighbor).is_some());
        drop(other);
    }

    #[tokio::test]
    async fn a_client_that_stops_reading_loses_its_connection_slot() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = tcp.local_addr().expect("address");
        let metrics = Arc::new(HttpMetrics::default());
        let listener = LimitedListener::new(
            tcp,
            Duration::from_secs(5),
            ListenerLimits {
                max_connections: 1,
                write_idle: Duration::from_millis(300),
                ..ListenerLimits::default()
            },
            Arc::new(Vec::new()),
            Arc::clone(&metrics),
        )
        .tap_io(|_| {});
        let router = Router::new()
            .route("/healthz", get(healthz))
            .route("/big", get(|| async { vec![b'x'; 32 * 1024 * 1024] }));
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        let mut stalled = TcpStream::connect(address).await.expect("connect");
        stalled
            .write_all(b"GET /big HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .expect("write");
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let mut next = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut next, CLOSING_HEALTHZ).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["writeTimeout"], 1);
        drop(stalled);
    }

    fn handler_against(label: &str, upstream: &str) -> (OwnserpHandler, Settings) {
        let settings = test_settings(label, &[("SERPER_API_KEY", "test-key")], false);
        let mut context = crate::tools::ToolContext::new(settings.clone()).expect("context");
        context.client =
            crate::client::SerperClient::with_base_url(&settings, upstream).expect("client");
        (
            OwnserpHandler::from_context(context, None).expect("handler"),
            settings,
        )
    }

    async fn delayed_upstream(delay: Duration) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"organic": []}))
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        server
    }

    fn ledger_rows(path: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn search_request() -> String {
        let body = r#"{"q": "apple"}"#;
        format!(
            "POST /v1/search HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    async fn upstream_count(upstream: &wiremock::MockServer) -> usize {
        upstream
            .received_requests()
            .await
            .map_or(0, |seen| seen.len())
    }

    #[tokio::test]
    async fn a_client_that_hangs_up_mid_call_still_leaves_one_ledger_row() {
        let upstream = delayed_upstream(Duration::from_millis(300)).await;
        let (handler, settings) = handler_against("hangup", &upstream.uri());
        let ledger = settings.ledger_dir().join("calls.jsonl");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            serve_listener(
                listener,
                handler,
                &settings,
                ShutdownTiming::default(),
                std::future::pending(),
            )
            .await
        });
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(search_request().as_bytes())
            .await
            .expect("write");
        let sent = Instant::now();
        while upstream_count(&upstream).await == 0 && sent.elapsed() < Duration::from_millis(250) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50).saturating_sub(sent.elapsed())).await;
        drop(stream);
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(upstream_count(&upstream).await, 1);
        let rows = ledger_rows(&ledger);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["status"], "error:ownserp.cancelled");
        assert!(rows[0]["credits_actual"].is_null(), "{rows:?}");
        server.abort();
    }

    #[tokio::test]
    async fn a_shutdown_lets_a_running_call_finish_before_it_cancels() {
        let upstream = delayed_upstream(Duration::from_secs(1)).await;
        let (handler, settings) = handler_against("drain", &upstream.uri());
        let ledger = settings.ledger_dir().join("calls.jsonl");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let timing = ShutdownTiming {
            drain: Duration::from_millis(100),
            grace: Duration::from_secs(5),
            close: Duration::from_secs(3),
        };
        let server = tokio::spawn(async move {
            serve_listener(
                listener,
                handler,
                &settings,
                timing,
                tokio::time::sleep(Duration::from_millis(200)),
            )
            .await
        });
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
    async fn loopback_peers_are_exempt_from_the_address_cap_by_default() {
        let limits = ListenerLimits {
            max_per_ip: 1,
            ..ListenerLimits::default()
        };
        let (address, metrics) = serve_limited(Duration::from_secs(5), limits).await;
        let _first = TcpStream::connect(address).await.expect("connect");
        let mut second = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut second, CLOSING_HEALTHZ).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["perIpCap"], 0);
    }
}

#[cfg(test)]
mod gap_tests {
    use super::tests::test_settings;
    use super::*;
    use axum::http::Request as HttpRequest;
    use tower::ServiceExt;

    const CORRUPT_ROW: &[u8] = b"{not a row}\n";
    const MINIMAL_PROBLEM_KEYS: [&str; 5] = ["code", "detail", "status", "title", "type"];
    const KEY_ENV: (&str, &str) = ("SERPER_API_KEY", "test-key");
    const BUDGET_ENV: (&str, &str) = ("OWNSERP_SESSION_BUDGET_CREDITS", "1000");
    const QUICK_STOP: ShutdownTiming = ShutdownTiming {
        drain: Duration::ZERO,
        grace: Duration::from_secs(10),
        close: Duration::from_secs(3),
    };

    struct Answer {
        status: u16,
        content_type: Option<String>,
        body: String,
    }

    impl Answer {
        fn json(&self) -> Value {
            serde_json::from_str(&self.body).expect("json body")
        }
    }

    fn ledger_file(settings: &Settings) -> std::path::PathBuf {
        settings.ledger_dir().join("calls.jsonl")
    }

    fn corrupt_tail(path: &std::path::Path) -> u64 {
        let length = std::fs::metadata(path).expect("ledger metadata").len();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open the ledger");
        std::io::Write::write_all(&mut file, CORRUPT_ROW).expect("corrupt the ledger");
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

    fn ledger_rows(path: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn assert_minimal_problem(answer: &Answer, code: &str, hidden: &[&str]) {
        assert_eq!(answer.status, 503, "{}", answer.body);
        assert_eq!(
            answer.content_type.as_deref(),
            Some(rest::PROBLEM_CONTENT_TYPE)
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
        let lowered = answer.body.to_lowercase();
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

    async fn ask(router: &Router, path: &str) -> Answer {
        let request = HttpRequest::builder()
            .uri(path)
            .header(axum::http::header::HOST, "localhost")
            .body(Body::empty())
            .expect("request");
        let response = router.clone().oneshot(request).await.expect("response");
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
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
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

    fn handler_against(
        label: &str,
        env: &[(&'static str, &'static str)],
        upstream: &str,
    ) -> (OwnserpHandler, Settings) {
        let settings = test_settings(label, env, false);
        let mut context = crate::tools::ToolContext::new(settings.clone()).expect("context");
        context.client =
            crate::client::SerperClient::with_base_url(&settings, upstream).expect("client");
        (
            OwnserpHandler::from_context(context, None).expect("handler"),
            settings,
        )
    }

    async fn upstream(delay: Duration) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"organic": []}))
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        server
    }

    async fn upstream_count(upstream: &wiremock::MockServer) -> usize {
        upstream
            .received_requests()
            .await
            .map_or(0, |seen| seen.len())
    }

    async fn start(
        handler: OwnserpHandler,
        settings: Settings,
        shutdown: tokio::sync::oneshot::Receiver<()>,
        timing: ShutdownTiming,
    ) -> (SocketAddr, tokio::task::JoinHandle<Result<()>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            serve_listener(listener, handler, &settings, timing, async move {
                let _ = shutdown.await;
            })
            .await
        });
        (address, server)
    }

    fn expected_readiness(draining: bool, key: bool, healthy: bool) -> Option<&'static str> {
        if draining {
            Some(code::SHUTTING_DOWN)
        } else if !key {
            Some(code::AUTH_MISSING)
        } else if !healthy {
            Some(code::LEDGER_FAULT)
        } else {
            None
        }
    }

    #[tokio::test]
    async fn every_readiness_class_answers_its_own_status_and_body() {
        for draining in [false, true] {
            for key in [false, true] {
                for healthy in [false, true] {
                    let class = format!("draining={draining} key={key} healthy={healthy}");
                    let env: &[(&'static str, &'static str)] = if key { &[KEY_ENV] } else { &[] };
                    let settings = test_settings("ready-class", env, false);
                    let handler = OwnserpHandler::new(settings.clone()).expect("handler");
                    let shared = Shared::new(MAX_CONCURRENT_REQUESTS);
                    let router = build_app(handler.clone(), &settings, shared.clone());
                    let ledger = ledger_file(&settings);
                    if !healthy {
                        corrupt_tail(&ledger);
                        assert!(handler.context.ledger.reserve(1, 100).is_err(), "{class}");
                        assert!(!handler.context.ledger.healthy(), "{class}");
                    }
                    shared.draining.store(draining, Ordering::SeqCst);
                    let ready = ask(&router, "/readyz").await;
                    let metrics = ask(&router, "/metrics").await.json();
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
    async fn readiness_drops_on_a_damaged_ledger_and_returns_once_it_is_repaired() {
        let upstream = upstream(Duration::ZERO).await;
        let (handler, settings) =
            handler_against("ready-heal", &[KEY_ENV, BUDGET_ENV], &upstream.uri());
        let ledger = ledger_file(&settings);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let (address, server) = start(handler, settings, stop_rx, QUICK_STOP).await;
        let search = r#"{"q": "apple"}"#;

        assert_eq!(exchange(address, "GET", "/readyz", "").await.status, 200);
        let first = exchange(address, "POST", "/v1/search", search).await;
        assert_eq!(first.status, 200, "{}", first.body);
        assert_eq!(ledger_rows(&ledger).len(), 1);

        let length = corrupt_tail(&ledger);
        let refused = exchange(address, "POST", "/v1/search", search).await;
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

        let again = exchange(address, "POST", "/v1/search", search).await;
        assert_eq!(again.status, 200, "{}", again.body);
        assert_eq!(upstream_count(&upstream).await, 2);
        assert!(crate::ledger::verify(&ledger).expect("the chain verifies") >= 2);
        let _ = stop_tx.send(());
        let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    }

    #[tokio::test]
    async fn an_mcp_client_that_hangs_up_mid_call_leaves_one_row_and_no_held_slot() {
        let upstream = upstream(Duration::from_millis(500)).await;
        let (handler, settings) = handler_against("mcp-hangup", &[KEY_ENV], &upstream.uri());
        let ledger = ledger_file(&settings);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let (address, server) = start(handler, settings, stop_rx, QUICK_STOP).await;
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "search", "arguments": { "q": "apple" } },
        })
        .to_string();
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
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
        let mut inflight = Value::Null;
        while closed.elapsed() < Duration::from_secs(5) {
            inflight = exchange(address, "GET", "/metrics", "").await.json()["inflight"].clone();
            if inflight == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(inflight, 0, "the call slot was not released");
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
}
