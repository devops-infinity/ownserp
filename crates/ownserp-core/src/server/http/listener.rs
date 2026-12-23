use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::connect_info::{Connected, IntoMakeServiceWithConnectInfo};
use axum::extract::{ConnectInfo, Request};
use axum::http::header::CONNECTION;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant as TokioInstant;

use super::auth::lockout_key;
use super::metrics::{ConnectionRefusal, HttpMetrics};
use super::{LogLimiter, mint_request_id, release_slot, take_slot};
use crate::error::{Error, code};
use crate::server::{BUSY_REMEDY, rest_problem};
use crate::sync::lock;

// Twice the running requests and as many again that wait for a place, so a probe finds a connection.
const MAX_CONNECTIONS: usize = 512;
const MAX_CONNECTIONS_PER_IP: usize = 16;
const MAX_CONNECTIONS_PER_IPV6_48: usize = 64;
const WRITE_IDLE_SECS: u64 = 30;
const MAX_CONNECTION_AGE_SECS: u64 = 600;
const REFUSAL_LOG_SECS: u64 = 10;
const MAX_PENDING_REFUSALS: usize = 256;
const REFUSAL_WRITE_SECS: u64 = 1;
const REFUSAL_DRAIN_MS: u64 = 200;
const INTERIM_STATUS_PREFIX: &[u8] = b"HTTP/1.1 1";
const H2_PRIOR_KNOWLEDGE: &[u8] = b"PRI * HTTP/2.0";

#[derive(Debug, Clone, Copy)]
pub(super) struct ListenerLimits {
    max_connections: usize,
    max_per_ip: usize,
    max_per_prefix: usize,
    should_exempt_loopback: bool,
    write_idle: Duration,
    max_age: Duration,
}

impl Default for ListenerLimits {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            max_per_ip: MAX_CONNECTIONS_PER_IP,
            max_per_prefix: MAX_CONNECTIONS_PER_IPV6_48,
            should_exempt_loopback: true,
            write_idle: Duration::from_secs(WRITE_IDLE_SECS),
            max_age: Duration::from_secs(MAX_CONNECTION_AGE_SECS),
        }
    }
}

type OpenByAddress = Arc<Mutex<HashMap<IpAddr, usize>>>;

pub(super) struct LimitedListener {
    inner: TcpListener,
    connections: Arc<Semaphore>,
    refusals: Arc<Semaphore>,
    open_by_address: OpenByAddress,
    open_by_prefix: OpenByAddress,
    header_wait: Duration,
    limits: ListenerLimits,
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

struct ClientHolds {
    _address: AddressHold,
    _prefix: Option<AddressHold>,
}

fn ipv6_prefix_48(address: IpAddr) -> Option<IpAddr> {
    let IpAddr::V6(v6) = address.to_canonical() else {
        return None;
    };
    let prefix = u128::from(v6) & !(u128::MAX >> 48);
    Some(IpAddr::V6(Ipv6Addr::from(prefix)))
}

#[derive(Debug, Clone)]
pub(super) struct ConnectionInfo {
    peer: SocketAddr,
    retire_at: TokioInstant,
    requests_in_flight: Arc<AtomicUsize>,
}

impl Connected<IncomingStream<'_, LimitedListener>> for ConnectionInfo {
    fn connect_info(stream: IncomingStream<'_, LimitedListener>) -> Self {
        Self {
            peer: *stream.remote_addr(),
            retire_at: stream.io().retire_at,
            requests_in_flight: Arc::clone(&stream.io().requests_in_flight),
        }
    }
}

struct InFlightRequest(Arc<AtomicUsize>);

impl InFlightRequest {
    fn enter(count: Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for InFlightRequest {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn mark_in_flight(
    ConnectInfo(connection): ConnectInfo<ConnectionInfo>,
    mut request: Request,
    next: Next,
) -> Response {
    request
        .extensions_mut()
        .insert(ConnectInfo(connection.peer));
    let retire_at = connection.retire_at;
    let _in_flight = InFlightRequest::enter(connection.requests_in_flight);
    let mut response = next.run(request).await;
    if TokioInstant::now() >= retire_at {
        // axum::serve gives no per-connection handle; hyper sends this answer, then closes.
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

pub(super) fn connection_service(
    app: Router,
) -> IntoMakeServiceWithConnectInfo<Router, ConnectionInfo> {
    app.layer(middleware::from_fn(mark_in_flight))
        .into_make_service_with_connect_info::<ConnectionInfo>()
}

pub(super) struct LimitedStream {
    inner: TcpStream,
    requests_in_flight: Arc<AtomicUsize>,
    retire_at: TokioInstant,
    _permit: OwnedSemaphorePermit,
    _address_hold: Option<ClientHolds>,
    metrics: Arc<HttpMetrics>,
    header_wait: Duration,
    header_timer: Pin<Box<tokio::time::Sleep>>,
    is_header_done: bool,
    has_response_started: bool,
    has_served_any: bool,
    has_partial_header: bool,
    has_timed_out: bool,
    header_tail: Vec<u8>,
    has_request_started: bool,
    request_head: Vec<u8>,
    interim_unsent: usize,
    write_idle: Duration,
    write_timer: Pin<Box<tokio::time::Sleep>>,
    is_write_stalled: bool,
}

impl LimitedListener {
    pub(super) fn new(
        inner: TcpListener,
        header_wait: Duration,
        limits: ListenerLimits,
        metrics: Arc<HttpMetrics>,
    ) -> Self {
        Self {
            inner,
            connections: Arc::new(Semaphore::new(limits.max_connections)),
            refusals: Arc::new(Semaphore::new(MAX_PENDING_REFUSALS)),
            open_by_address: Arc::new(Mutex::new(HashMap::new())),
            open_by_prefix: Arc::new(Mutex::new(HashMap::new())),
            header_wait,
            limits,
            metrics,
            refusal_log: LogLimiter::new(Duration::from_secs(REFUSAL_LOG_SECS)),
        }
    }

    const fn exempt_from_address_cap(&self, address: IpAddr) -> bool {
        self.limits.should_exempt_loopback && address.is_loopback()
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

    fn hold_prefix(&self, prefix: IpAddr) -> Option<AddressHold> {
        take_slot(
            &mut lock(&self.open_by_prefix),
            prefix,
            self.limits.max_per_prefix,
        )
        .then(|| AddressHold {
            open_by_address: Arc::clone(&self.open_by_prefix),
            address: prefix,
        })
    }

    fn admit_client(&self, client: IpAddr) -> Result<ClientHolds, ConnectionRefusal> {
        let Some(address) = self.hold_client(client) else {
            return Err(ConnectionRefusal::AddressFull);
        };
        let prefix = match ipv6_prefix_48(client) {
            Some(prefix) => {
                let Some(hold) = self.hold_prefix(prefix) else {
                    return Err(ConnectionRefusal::PrefixFull);
                };
                Some(hold)
            }
            None => None,
        };
        Ok(ClientHolds {
            _address: address,
            _prefix: prefix,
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
    let instance = mint_request_id();
    let error = Error::Refused {
        code: code::BUSY,
        message: message.to_owned(),
        remedy: BUSY_REMEDY,
    }
    .to_json();
    let body = rest_problem::problem_body(
        StatusCode::SERVICE_UNAVAILABLE,
        "Server busy",
        &error,
        Some(&instance),
    )
    .to_string();
    format!(
        "HTTP/1.1 503 Service Unavailable\r\ncontent-type: {}\r\nretry-after: 1\r\ncache-control: no-store\r\nx-content-type-options: nosniff\r\nx-frame-options: DENY\r\nreferrer-policy: no-referrer\r\nx-request-id: {instance}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
        rest_problem::PROBLEM_CONTENT_TYPE,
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
                self.refuse(stream, ip, ConnectionRefusal::AllTaken);
                continue;
            };
            let address_hold = if self.exempt_from_address_cap(ip) {
                None
            } else {
                match self.admit_client(ip) {
                    Ok(holds) => Some(holds),
                    Err(reason) => {
                        drop(permit);
                        self.refuse(stream, ip, reason);
                        continue;
                    }
                }
            };
            return (
                LimitedStream {
                    inner: stream,
                    requests_in_flight: Arc::default(),
                    retire_at: TokioInstant::now() + self.limits.max_age,
                    _permit: permit,
                    _address_hold: address_hold,
                    metrics: Arc::clone(&self.metrics),
                    header_wait: self.header_wait,
                    header_timer: Box::pin(tokio::time::sleep(self.header_wait)),
                    is_header_done: false,
                    has_response_started: false,
                    has_served_any: false,
                    has_partial_header: false,
                    has_timed_out: false,
                    header_tail: Vec::with_capacity(4),
                    has_request_started: false,
                    request_head: Vec::with_capacity(H2_PRIOR_KNOWLEDGE.len()),
                    interim_unsent: 0,
                    write_idle: self.limits.write_idle,
                    write_timer: Box::pin(tokio::time::sleep(self.limits.write_idle)),
                    is_write_stalled: false,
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
        self.is_header_done = false;
        self.has_response_started = false;
        self.has_served_any = true;
        self.has_partial_header = false;
        self.header_tail.clear();
        self.has_request_started = false;
        self.request_head.clear();
        self.reset_header_timer();
    }

    fn reset_header_timer(&mut self) {
        self.header_timer
            .as_mut()
            .reset(tokio::time::Instant::now() + self.header_wait);
    }

    fn header_timeout(&mut self) -> std::io::Error {
        if !self.has_timed_out {
            self.has_timed_out = true;
            if !self.has_served_any || self.has_partial_header {
                self.metrics.count_header_timeout();
            }
        }
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the request header did not arrive in time",
        )
    }

    fn note_header_bytes(&mut self, fresh: &[u8]) {
        let fresh = if self.has_request_started {
            fresh
        } else {
            match fresh.iter().position(|byte| !matches!(byte, b'\r' | b'\n')) {
                Some(start) => {
                    self.has_request_started = true;
                    fresh.get(start..).unwrap_or_default()
                }
                None => return,
            }
        };
        if fresh.is_empty() {
            return;
        }
        self.has_partial_header = true;
        let room = H2_PRIOR_KNOWLEDGE
            .len()
            .saturating_sub(self.request_head.len())
            .min(fresh.len());
        self.request_head
            .extend_from_slice(fresh.get(..room).unwrap_or_default());
        if header_terminator_seen(&self.header_tail, fresh)
            && !self.request_head.starts_with(H2_PRIOR_KNOWLEDGE)
        {
            self.is_header_done = true;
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

    fn note_write_offered(&mut self, is_interim: bool) {
        if !is_interim {
            self.has_response_started = self.is_header_done;
        }
    }

    fn note_write_progress(
        &mut self,
        outcome: &Poll<std::io::Result<usize>>,
        is_interim: bool,
        total_bytes: usize,
        context: &mut Context<'_>,
    ) {
        let Poll::Ready(Ok(written)) = outcome else {
            return;
        };
        if is_interim {
            self.interim_unsent = total_bytes.saturating_sub(*written);
            return;
        }
        self.interim_unsent = 0;
        if *written > 0 && !self.is_header_done {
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
            self.is_write_stalled = false;
            return outcome;
        }
        if !self.is_write_stalled {
            self.is_write_stalled = true;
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
        if this.is_header_done && this.has_response_started {
            this.restart_header_clock();
        }
        // hyper also reads while a pipelined request runs, when no header is being awaited.
        if this.is_header_done || this.requests_in_flight.load(Ordering::SeqCst) > 0 {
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
        let is_interim = this.offers_interim_response(buffer, buffer.len());
        this.note_write_offered(is_interim);
        let outcome = Pin::new(&mut this.inner).poll_write(context, buffer);
        this.note_write_progress(&outcome, is_interim, buffer.len(), context);
        this.guard_write(outcome, context)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let outcome = Pin::new(&mut this.inner).poll_flush(context);
        if matches!(outcome, Poll::Ready(Ok(())))
            && this.is_header_done
            && this.has_response_started
        {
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
        let is_interim = this.offers_interim_response(first_buffer, total_bytes);
        this.note_write_offered(is_interim);
        let outcome = Pin::new(&mut this.inner).poll_write_vectored(context, buffers);
        this.note_write_progress(&outcome, is_interim, total_bytes, context);
        this.guard_write(outcome, context)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::super::healthz;
    use super::super::test_support::{CLOSING_HEALTHZ, answer_to, read_until_closed, wait_until};
    use super::*;
    use axum::routing::{get, post};

    async fn serve_limited(
        header_wait: Duration,
        limits: ListenerLimits,
        router: Router,
    ) -> (SocketAddr, Arc<HttpMetrics>) {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = tcp.local_addr().expect("address");
        let metrics = Arc::new(HttpMetrics::default());
        let listener = LimitedListener::new(tcp, header_wait, limits, Arc::clone(&metrics));
        tokio::spawn(async move { axum::serve(listener, connection_service(router)).await });
        (address, metrics)
    }

    fn healthz_router() -> Router {
        Router::new().route("/healthz", get(healthz))
    }

    async fn busy_answer(address: SocketAddr) -> String {
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let received = read_until_closed(&mut stream, Duration::from_secs(5))
            .await
            .expect("the refusal must close the connection");
        String::from_utf8_lossy(&received).into_owned()
    }

    async fn assert_closed_only_after_the_deadline(stream: &mut TcpStream, wait: Duration) {
        let early = read_until_closed(stream, wait / 3).await;
        assert!(early.is_none(), "the connection closed before its deadline");
        let closed = read_until_closed(stream, Duration::from_secs(5)).await;
        assert!(closed.is_some(), "the server must end the connection");
    }

    fn header_timeouts(metrics: &HttpMetrics) -> serde_json::Value {
        metrics.to_json()["refusedConnections"]["headerTimeout"].clone()
    }

    #[tokio::test]
    async fn a_silent_connection_is_closed_at_the_header_deadline() {
        let wait = Duration::from_millis(300);
        let (address, metrics) =
            serve_limited(wait, ListenerLimits::default(), healthz_router()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        assert_closed_only_after_the_deadline(&mut stream, wait).await;
        assert_eq!(header_timeouts(&metrics), 1);
    }

    #[tokio::test]
    async fn a_half_sent_header_is_closed_at_the_deadline() {
        let wait = Duration::from_millis(300);
        let (address, metrics) =
            serve_limited(wait, ListenerLimits::default(), healthz_router()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n")
            .await
            .expect("write");
        let closed = read_until_closed(&mut stream, Duration::from_secs(5)).await;
        assert!(closed.is_some(), "the server must end a slow header");
        assert_eq!(header_timeouts(&metrics), 1);
    }

    #[tokio::test]
    async fn an_idle_keep_alive_connection_is_closed_after_its_answer() {
        let wait = Duration::from_millis(300);
        let (address, metrics) =
            serve_limited(wait, ListenerLimits::default(), healthz_router()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(
            &mut stream,
            b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert_eq!(header_timeouts(&metrics), 0);
    }

    fn slow_router(delay: Duration) -> Router {
        healthz_router().route(
            "/slow",
            post(move |_body: String| async move {
                tokio::time::sleep(delay).await;
                "late"
            }),
        )
    }

    const PIPELINED_SLOW: &str = "GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\nPOST /slow HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}";

    #[tokio::test]
    async fn a_slow_pipelined_request_outlives_the_header_deadline() {
        let wait = Duration::from_millis(300);
        let (address, metrics) =
            serve_limited(wait, ListenerLimits::default(), slow_router(wait * 3)).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut stream, PIPELINED_SLOW.as_bytes()).await;
        assert_eq!(text.matches("HTTP/1.1 200").count(), 2, "{text}");
        assert!(text.ends_with("late"), "{text}");
        assert_eq!(header_timeouts(&metrics), 0);
    }

    #[tokio::test]
    async fn a_half_header_after_a_slow_pipelined_request_is_still_closed() {
        let wait = Duration::from_millis(300);
        let (address, _) =
            serve_limited(wait, ListenerLimits::default(), slow_router(wait * 3)).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let request = format!("{PIPELINED_SLOW}GET /healthz HTTP/1.1\r\nHost: localhost\r\n");
        let text = answer_to(&mut stream, request.as_bytes()).await;
        assert_eq!(text.matches("HTTP/1.1 200").count(), 2, "{text}");
        assert!(text.ends_with("late"), "{text}");
    }

    #[tokio::test]
    async fn a_connection_past_the_cap_gets_a_503_problem() {
        let limits = ListenerLimits {
            max_connections: 1,
            ..ListenerLimits::default()
        };
        let (address, metrics) =
            serve_limited(Duration::from_secs(5), limits, healthz_router()).await;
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
            should_exempt_loopback: false,
            ..ListenerLimits::default()
        };
        let (address, metrics) =
            serve_limited(Duration::from_secs(5), limits, healthz_router()).await;
        let held = TcpStream::connect(address).await.expect("connect");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let text = busy_answer(address).await;
        assert!(text.starts_with("HTTP/1.1 503"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["perIpCap"], 1);
        drop(held);
        let freed = Instant::now();
        let text = loop {
            let mut stream = TcpStream::connect(address).await.expect("connect");
            let text = answer_to(&mut stream, CLOSING_HEALTHZ).await;
            if text.starts_with("HTTP/1.1 200") || freed.elapsed() >= Duration::from_secs(5) {
                break text;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    }

    #[tokio::test]
    async fn blank_lines_before_a_request_do_not_satisfy_the_header_clock() {
        let wait = Duration::from_millis(300);
        let (address, metrics) =
            serve_limited(wait, ListenerLimits::default(), healthz_router()).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        stream.write_all(b"\r\n\r\n").await.expect("write");
        assert_closed_only_after_the_deadline(&mut stream, wait).await;
        assert_eq!(header_timeouts(&metrics), 1);
    }

    #[tokio::test]
    async fn an_http2_preface_never_satisfies_the_header_clock() {
        let wait = Duration::from_millis(300);
        let (address, _) = serve_limited(wait, ListenerLimits::default(), healthz_router()).await;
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
                should_exempt_loopback: false,
                ..ListenerLimits::default()
            },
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
    async fn one_ipv6_48_holds_at_most_a_quarter_of_the_connections() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let local = tcp.local_addr().expect("address");
        let metrics = Arc::new(HttpMetrics::default());
        let listener = LimitedListener::new(
            tcp,
            Duration::from_secs(5),
            ListenerLimits::default(),
            Arc::clone(&metrics),
        );
        let in_prefix =
            |subnet: u16| -> IpAddr { format!("2001:db8:1:{subnet:x}::1").parse().expect("ip") };
        let held: Vec<ClientHolds> = (0..64)
            .map(|subnet| {
                listener
                    .admit_client(in_prefix(subnet))
                    .expect("a /64 inside the /48 is admitted")
            })
            .collect();
        let crowded = in_prefix(64);
        assert_eq!(
            listener.admit_client(crowded).err(),
            Some(ConnectionRefusal::PrefixFull)
        );
        assert!(
            !lock(&listener.open_by_address).contains_key(&lockout_key(crowded)),
            "a refused connection frees its /64 slot"
        );
        let stream = TcpStream::connect(local).await.expect("connect");
        listener.refuse(stream, crowded, ConnectionRefusal::PrefixFull);
        assert_eq!(metrics.to_json()["refusedConnections"]["perPrefixCap"], 1);
        let elsewhere: IpAddr = "2001:db8:2::1".parse().expect("ip");
        assert!(
            listener.admit_client(elsewhere).is_ok(),
            "another /48 is admitted"
        );
        drop(held);
        assert!(listener.admit_client(crowded).is_ok());
        assert!(lock(&listener.open_by_prefix).is_empty());
    }

    #[tokio::test]
    async fn a_client_that_stops_reading_loses_its_connection_slot() {
        let limits = ListenerLimits {
            max_connections: 1,
            write_idle: Duration::from_millis(300),
            ..ListenerLimits::default()
        };
        let router = healthz_router().route("/big", get(|| async { vec![b'x'; 32 * 1024 * 1024] }));
        let (address, metrics) = serve_limited(Duration::from_secs(5), limits, router).await;
        let mut stalled = TcpStream::connect(address).await.expect("connect");
        stalled
            .write_all(b"GET /big HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .expect("write");
        wait_until(Duration::from_secs(10), || {
            metrics.to_json()["refusedConnections"]["writeTimeout"] == 1
        })
        .await;
        let mut next = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut next, CLOSING_HEALTHZ).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["writeTimeout"], 1);
        drop(stalled);
    }

    async fn one_healthz_on_a_kept_connection(stream: &mut TcpStream) -> String {
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .expect("write");
        let mut received = Vec::new();
        let mut chunk = [0u8; 512];
        tokio::time::timeout(Duration::from_secs(5), async {
            while !received.ends_with(b"ok") {
                let read = stream.read(&mut chunk).await.expect("read");
                assert!(read > 0, "the server closed before its answer ended");
                received.extend_from_slice(&chunk[..read]);
            }
        })
        .await
        .expect("the answer took too long");
        String::from_utf8_lossy(&received).into_owned()
    }

    #[tokio::test]
    async fn an_old_connection_closes_after_its_in_flight_answer() {
        let max_age = Duration::from_millis(300);
        let limits = ListenerLimits {
            max_age,
            ..ListenerLimits::default()
        };
        let (address, _) =
            serve_limited(Duration::from_secs(30), limits, slow_router(max_age * 3)).await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(
            &mut stream,
            b"POST /slow HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}",
        )
        .await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert!(text.contains("\r\nconnection: close\r\n"), "{text}");
        assert!(text.ends_with("late"), "{text}");
    }

    #[tokio::test]
    async fn a_young_connection_stays_open_for_the_next_request() {
        let (address, _) = serve_limited(
            Duration::from_secs(30),
            ListenerLimits::default(),
            healthz_router(),
        )
        .await;
        let mut stream = TcpStream::connect(address).await.expect("connect");
        let first = one_healthz_on_a_kept_connection(&mut stream).await;
        assert!(first.starts_with("HTTP/1.1 200"), "{first}");
        assert!(!first.contains("connection: close"), "{first}");
        let early = read_until_closed(&mut stream, Duration::from_millis(300)).await;
        assert!(early.is_none(), "a young connection must stay open");
        let second = answer_to(&mut stream, CLOSING_HEALTHZ).await;
        assert!(second.starts_with("HTTP/1.1 200"), "{second}");
    }

    #[test]
    fn a_connection_may_live_ten_minutes() {
        assert_eq!(ListenerLimits::default().max_age, Duration::from_secs(600));
    }

    #[tokio::test]
    async fn loopback_peers_are_exempt_from_the_address_cap_by_default() {
        let limits = ListenerLimits {
            max_per_ip: 1,
            ..ListenerLimits::default()
        };
        let (address, metrics) =
            serve_limited(Duration::from_secs(5), limits, healthz_router()).await;
        let _first = TcpStream::connect(address).await.expect("connect");
        let mut second = TcpStream::connect(address).await.expect("connect");
        let text = answer_to(&mut second, CLOSING_HEALTHZ).await;
        assert!(text.starts_with("HTTP/1.1 200"), "{text}");
        assert_eq!(metrics.to_json()["refusedConnections"]["perIpCap"], 0);
    }
}
