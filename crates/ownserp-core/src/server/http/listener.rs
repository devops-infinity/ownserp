use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::serve::Listener;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::auth::{is_trusted, lockout_key};
use super::metrics::{ConnectionRefusal, HttpMetrics};
use super::{LogLimiter, release_slot, take_slot, unix_nanos};
use crate::config::IpNetwork;
use crate::error::{Error, code};
use crate::server::{lock, rest};

const MAX_CONNECTIONS: usize = 256;
const MAX_CONNECTIONS_PER_IP: usize = 16;
const WRITE_IDLE_SECS: u64 = 30;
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

pub(super) struct LimitedListener {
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

pub(super) struct LimitedStream {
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
    pub(super) fn new(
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

#[cfg(test)]
mod tests {
    use super::super::healthz;
    use super::super::test_support::{CLOSING_HEALTHZ, answer_to, read_until_closed, wait_until};
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use axum::serve::ListenerExt;

    async fn serve_limited(
        header_wait: Duration,
        limits: ListenerLimits,
        router: Router,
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
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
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
            exempt_loopback: false,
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
