use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request as HttpRequest;
use axum::http::header::AUTHORIZATION;
use axum::response::Response;
use axum::routing::get;
use axum::{Router, middleware};
use secrecy::SecretString;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

use super::auth::{Credentials, FailedAuth, NamedToken, require_bearer};
use super::gate::assign_request_id;
use super::metrics::HttpMetrics;
use super::{
    Clock, HttpState, LogLimiter, MAX_CONCURRENT_REQUESTS, READINESS_LOG_SECS, Shared, build_app,
};
use crate::config::Settings;
use crate::scratch_dir::ScratchDir;
use crate::server::test_support::test_settings;
use crate::server::{Metrics, OwnserpHandler, lock};

#[derive(Clone)]
pub(super) struct ManualClock(Arc<std::sync::Mutex<(Instant, u64)>>);

impl ManualClock {
    pub(super) fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new((
            Instant::now(),
            crate::utc::unix_now(),
        ))))
    }

    pub(super) fn advance(&self, by: Duration) {
        let mut now = lock(&self.0);
        now.0 += by;
        now.1 = now.1.saturating_add(by.as_secs());
    }

    pub(super) fn unix_secs(&self) -> u64 {
        lock(&self.0).1
    }

    pub(super) fn clock(&self) -> Clock {
        let instant = Arc::clone(&self.0);
        let unix = Arc::clone(&self.0);
        Clock {
            instant: Arc::new(move || lock(&instant).0),
            unix: Arc::new(move || lock(&unix).1),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct Warnings(Arc<std::sync::Mutex<Vec<String>>>);

impl Warnings {
    pub(super) fn capture(&self) -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(self.clone())
    }

    pub(super) fn matching(&self, text: &str) -> Vec<String> {
        lock(&self.0)
            .iter()
            .filter(|line| line.contains(text))
            .cloned()
            .collect()
    }
}

struct Line(String);

impl tracing::field::Visit for Line {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{}={value:?} ", field.name()));
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::WARN {
            let mut line = Line(String::new());
            event.record(&mut line);
            lock(&self.0).push(line.0);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

pub(super) const ALPHA: &str = "alpha-token-0918273645akblcmdneofpgqhr";
pub(super) const BETA: &str = "beta-token-0918273645akblcmdneofpgqhri";
pub(super) const KEY_ENV: (&str, &str) = ("SERPER_API_KEY", "test-key");
pub(super) const CLOSING_HEALTHZ: &[u8] =
    b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

pub(super) fn state(scratch: &ScratchDir, tokens: &[(&str, &str)]) -> HttpState {
    state_with(
        scratch,
        Credentials::new(
            tokens
                .iter()
                .map(|(name, token)| NamedToken::new(name, SecretString::from(*token)))
                .collect(),
            None,
            !tokens.is_empty(),
        ),
    )
}

pub(super) fn state_with(scratch: &ScratchDir, credentials: Credentials) -> HttpState {
    HttpState {
        credentials: Arc::new(credentials),
        metrics: Arc::new(Metrics::default()),
        http_metrics: Arc::new(HttpMetrics::default()),
        failed_auth: Arc::new(FailedAuth::default()),
        auth_log: Arc::default(),
        gate: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        caller_gate: None,
        rate_limiter: None,
        clock: Clock::system(),
        request_seq: Arc::new(AtomicU64::new(0)),
        readiness_failure: None,
        readiness_log: Arc::new(LogLimiter::new(Duration::from_secs(READINESS_LOG_SECS))),
        draining: Arc::new(AtomicBool::new(false)),
        allowed_hosts: Arc::new(vec!["localhost".to_owned()]),
        request_deadline: Duration::from_secs(30),
        body_deadline: Duration::from_secs(30),
        handler: OwnserpHandler::new(test_settings(scratch, &[], false)).expect("handler"),
    }
}

pub(super) fn probe_app(state: HttpState) -> Router {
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

pub(super) fn probe() -> HttpRequest<Body> {
    HttpRequest::builder()
        .uri("/probe")
        .header(axum::http::header::HOST, "localhost")
        .body(Body::empty())
        .expect("request")
}

pub(super) fn probe_with_token(token: &str) -> HttpRequest<Body> {
    HttpRequest::builder()
        .uri("/probe")
        .header(axum::http::header::HOST, "localhost")
        .header(AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request")
}

pub(super) fn peer(mut request: HttpRequest<Body>, address: SocketAddr) -> HttpRequest<Body> {
    request.extensions_mut().insert(ConnectInfo(address));
    request
}

pub(super) async fn json_of(response: Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    serde_json::from_slice(&body).expect("json body")
}

pub(super) fn full_app(
    scratch: &ScratchDir,
    env: &[(&'static str, &'static str)],
    max_concurrent: usize,
) -> (Router, Shared) {
    let settings = test_settings(scratch, env, false);
    let handler = OwnserpHandler::new(settings.clone()).expect("handler");
    let shared = Shared::new(max_concurrent);
    (build_app(handler, &settings, shared.clone()), shared)
}

pub(super) fn get_with(path: &str, token: Option<&str>) -> HttpRequest<Body> {
    let mut builder = HttpRequest::builder()
        .uri(path)
        .header(axum::http::header::HOST, "localhost");
    if let Some(token) = token {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).expect("request")
}

pub(super) fn handler_against(
    scratch: &ScratchDir,
    env: &[(&'static str, &'static str)],
    upstream: &str,
) -> (OwnserpHandler, Settings) {
    let settings = test_settings(scratch, env, false);
    let context =
        crate::tools::ToolContext::with_base_url(settings.clone(), upstream).expect("context");
    (
        OwnserpHandler::from_context(context, None).expect("handler"),
        settings,
    )
}

pub(super) async fn upstream_count(upstream: &wiremock::MockServer) -> usize {
    upstream
        .received_requests()
        .await
        .map_or(0, |seen| seen.len())
}

pub(super) fn ledger_rows(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

pub(super) async fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < limit,
            "the condition did not hold within {limit:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(super) async fn read_until_closed(stream: &mut TcpStream, limit: Duration) -> Option<Vec<u8>> {
    let mut received = Vec::new();
    match tokio::time::timeout(limit, stream.read_to_end(&mut received)).await {
        Ok(_) => Some(received),
        Err(_) => None,
    }
}

pub(super) async fn answer_to(stream: &mut TcpStream, request: &[u8]) -> String {
    stream.write_all(request).await.expect("write");
    let received = read_until_closed(stream, Duration::from_secs(5))
        .await
        .expect("the server must close the connection after its answer");
    String::from_utf8_lossy(&received).into_owned()
}
