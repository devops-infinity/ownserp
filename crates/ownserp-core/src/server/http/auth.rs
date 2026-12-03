use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use super::{HttpState, refusal, request_id_of};
use crate::config::IpNetwork;
use crate::error::{Error, code};
use crate::server::lock;

const FAILED_AUTH_LIMIT: u32 = 5;
const FAILED_AUTH_WINDOW_SECS: u64 = 60;
const LOCKOUT_SECS: u64 = 30;
const LOCKED_GUESS_INTERVAL: Duration = Duration::from_secs(1);
const MAX_FAILED_AUTH_ENTRIES: usize = 1024;
const LOCKOUT_REMEDY: &str = "Wait the number of seconds in Retry-After, then send the token part of an entry in OWNSERP_BEARER_TOKENS, or in the file named by --bearer-token-file or OWNSERP_BEARER_TOKEN_FILE, as an Authorization: Bearer header.";
const UNAUTHORIZED_REMEDY: &str = "Send the token part of an entry in OWNSERP_BEARER_TOKENS, or in the file named by --bearer-token-file or OWNSERP_BEARER_TOKEN_FILE, as an Authorization: Bearer header.";

pub(super) struct NamedToken {
    name: Arc<str>,
    secret: SecretString,
}

impl NamedToken {
    pub(super) fn new(name: &str, secret: SecretString) -> Self {
        Self {
            name: Arc::from(name),
            secret,
        }
    }
}

#[derive(Debug, Clone)]
pub(in crate::server) struct Caller(Arc<str>);

impl Caller {
    pub(in crate::server) fn name(&self) -> &str {
        &self.0
    }

    pub(super) fn shared_name(&self) -> Arc<str> {
        Arc::clone(&self.0)
    }
}

#[derive(Debug, Clone, Copy)]
struct Attempts {
    count: u32,
    first: Instant,
    last: Instant,
    last_locked_guess: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Lock {
    remaining: u64,
    may_guess: bool,
}

impl Attempts {
    fn new(now: Instant) -> Self {
        Self {
            count: 0,
            first: now,
            last: now,
            last_locked_guess: None,
        }
    }

    fn claim_locked_guess(&mut self, now: Instant) -> bool {
        let open = self
            .last_locked_guess
            .is_none_or(|last| now.saturating_duration_since(last) >= LOCKED_GUESS_INTERVAL);
        if open {
            self.last_locked_guess = Some(now);
        }
        open
    }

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
pub(super) struct FailedAuth {
    entries: Mutex<HashMap<IpAddr, Attempts>>,
}

impl FailedAuth {
    fn lock_state(&self, address: IpAddr, now: Instant, presents_token: bool) -> Option<Lock> {
        let mut entries = lock(&self.entries);
        entries.retain(|_, attempts| attempts.is_live(now));
        let attempts = entries.get_mut(&lockout_key(address))?;
        let remaining = attempts.lock_remaining(now)?;
        Some(Lock {
            remaining,
            may_guess: presents_token && attempts.claim_locked_guess(now),
        })
    }

    #[cfg(test)]
    fn locked_for(&self, address: IpAddr, now: Instant) -> Option<u64> {
        self.lock_state(address, now, false)
            .map(|state| state.remaining)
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
        let attempts = entries.entry(key).or_insert_with(|| Attempts::new(now));
        if now.saturating_duration_since(attempts.first)
            > Duration::from_secs(FAILED_AUTH_WINDOW_SECS)
        {
            *attempts = Attempts {
                count: 1,
                ..Attempts::new(now)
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

pub(super) fn lockout_key(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !(u128::from(u64::MAX)))),
        v4 => v4,
    }
}

pub(super) fn is_trusted(trusted: &[IpNetwork], address: IpAddr) -> bool {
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

pub(super) fn client_ip(state: &HttpState, request: &Request) -> Option<IpAddr> {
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

fn matching_token<'a>(tokens: &'a [NamedToken], presented: &str) -> Option<&'a NamedToken> {
    tokens.iter().fold(None, |matched, token| {
        let is_match = token_matches(presented, token.secret.expose_secret());
        matched.or(is_match.then_some(token))
    })
}

pub(super) async fn require_bearer(
    State(state): State<HttpState>,
    mut request: Request,
    next: Next,
) -> Response {
    if state.tokens.is_empty() {
        return next.run(request).await;
    }
    let instance = request_id_of(&request);
    let client = client_ip(&state, &request);
    let now = state.clock.now();
    let presents_token = bearer_token(&request).is_some();
    let locked =
        client.and_then(|address| state.failed_auth.lock_state(address, now, presents_token));
    if let Some(Lock {
        remaining,
        may_guess: false,
    }) = locked
    {
        return refuse_locked(&state, instance.as_deref(), remaining);
    }
    let caller = bearer_token(&request)
        .and_then(|token| matching_token(&state.tokens, token))
        .map(|token| Caller(Arc::clone(&token.name)));
    if let Some(caller) = caller {
        request.extensions_mut().insert(caller.clone());
        return admit(&state, request, next, &caller).await;
    }
    if let Some(Lock { remaining, .. }) = locked {
        return refuse_locked(&state, instance.as_deref(), remaining);
    }
    note_bad_credentials(&state, &request, client, now);
    unauthorized(instance.as_deref())
}

async fn admit(state: &HttpState, request: Request, next: Next, caller: &Caller) -> Response {
    tracing::Span::current().record("caller", caller.name());
    state.http_metrics.count_caller_request(caller.name());
    let response = next.run(request).await;
    if matches!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) {
        state.http_metrics.count_caller_refused(caller.name());
    }
    response
}

fn refuse_locked(state: &HttpState, instance: Option<&str>, remaining: u64) -> Response {
    state.http_metrics.count_locked_refusal();
    refusal(
        Error::Refused {
            code: code::AUTH_RATE_LIMITED,
            message: "too many failed authentication attempts from this address".to_owned(),
            remedy: LOCKOUT_REMEDY,
        },
        instance,
        Some(&remaining.to_string()),
    )
}

fn note_bad_credentials(
    state: &HttpState,
    request: &Request,
    client: Option<IpAddr>,
    now: Instant,
) {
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
}

fn unauthorized(instance: Option<&str>) -> Response {
    let mut response = refusal(
        Error::Refused {
            code: code::UNAUTHORIZED,
            message: "the bearer token is missing or wrong".to_owned(),
            remedy: UNAUTHORIZED_REMEDY,
        },
        instance,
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

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        ManualClock, json_of, peer, probe, probe_app, probe_with_token, state,
    };
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::header::RETRY_AFTER;
    use tower::ServiceExt;

    #[tokio::test]
    async fn the_bearer_gate_rejects_then_accepts() {
        let scratch = ScratchDir::new("bearer-gate");
        let router = probe_app(state(&scratch, &[("ci", "secret")]));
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
        let scratch = ScratchDir::new("open-router");
        let router = probe_app(state(&scratch, &[]));
        let response = router.oneshot(probe()).await.expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn wrong_tokens_lock_the_address_across_source_ports_and_forwarded_headers() {
        let scratch = ScratchDir::new("lockout");
        let clock = ManualClock::new();
        let mut state = state(&scratch, &[("ci", "secret")]);
        state.clock = clock.clock();
        let http_metrics = Arc::clone(&state.http_metrics);
        let router = probe_app(state);
        for port in 0..FAILED_AUTH_LIMIT {
            let address = SocketAddr::from(([127, 0, 0, 1], 4000 + port as u16));
            let mut request = probe_with_token("wrong");
            request.headers_mut().insert(
                "x-forwarded-for",
                HeaderValue::from_str(&format!("198.51.100.{port}")).expect("header"),
            );
            let response = router
                .clone()
                .oneshot(peer(request, address))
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
        let unevaluated = router
            .clone()
            .oneshot(peer(
                probe_with_token("secret"),
                SocketAddr::from(([127, 0, 0, 1], 6001)),
            ))
            .await
            .expect("response");
        assert_eq!(
            unevaluated.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "the second guess in one second is not compared"
        );
        clock.advance(LOCKED_GUESS_INTERVAL);
        let admitted = router
            .oneshot(peer(
                probe_with_token("secret"),
                SocketAddr::from(([127, 0, 0, 1], 6002)),
            ))
            .await
            .expect("response");
        assert_eq!(admitted.status(), StatusCode::OK);
        let counts = http_metrics.to_json();
        assert_eq!(counts["auth"]["lockouts"], 1);
        assert_eq!(counts["auth"]["lockedRefusals"], 3);
        assert_eq!(counts["auth"]["failures"], 6);
    }

    async fn locked_router(scratch: &ScratchDir) -> (Router, ManualClock, SocketAddr) {
        let clock = ManualClock::new();
        let mut state = state(scratch, &[("ci", "secret")]);
        state.clock = clock.clock();
        let router = probe_app(state);
        let address = SocketAddr::from(([198, 51, 100, 30], 4000));
        for _ in 0..FAILED_AUTH_LIMIT {
            let response = router
                .clone()
                .oneshot(peer(probe_with_token("wrong"), address))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        (router, clock, address)
    }

    async fn status_of(router: &Router, token: &str, address: SocketAddr) -> StatusCode {
        router
            .clone()
            .oneshot(peer(probe_with_token(token), address))
            .await
            .expect("response")
            .status()
    }

    #[tokio::test]
    async fn a_locked_address_has_one_guess_evaluated_per_second() {
        let scratch = ScratchDir::new("locked-guesses");
        let (router, clock, address) = locked_router(&scratch).await;
        for _ in 0..50 {
            assert_eq!(
                status_of(&router, "wrong", address).await,
                StatusCode::TOO_MANY_REQUESTS
            );
        }
        assert_eq!(
            status_of(&router, "secret", address).await,
            StatusCode::TOO_MANY_REQUESTS,
            "the one guess of this second was spent on the first wrong token"
        );
        clock.advance(Duration::from_millis(999));
        assert_eq!(
            status_of(&router, "secret", address).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        clock.advance(Duration::from_millis(1));
        assert_eq!(
            status_of(&router, "secret", address).await,
            StatusCode::OK,
            "the correct token passes on the next evaluated guess"
        );
    }

    #[tokio::test]
    async fn a_correct_first_guess_during_a_lock_still_passes() {
        let scratch = ScratchDir::new("locked-first-guess");
        let (router, clock, address) = locked_router(&scratch).await;
        clock.advance(Duration::from_secs(5));
        assert_eq!(status_of(&router, "secret", address).await, StatusCode::OK);
        assert_eq!(
            status_of(&router, "secret", address).await,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[test]
    fn many_guesses_in_one_second_during_a_lock_evaluate_exactly_one() {
        let failed = FailedAuth::default();
        let address: IpAddr = "198.51.100.40".parse().expect("ip");
        let start = Instant::now();
        for _ in 0..FAILED_AUTH_LIMIT {
            failed.note_failure(address, start);
        }
        let mut evaluated = 0;
        for step in 0..100u64 {
            let now = start + Duration::from_millis(step * 9);
            let state = failed.lock_state(address, now, true).expect("locked");
            evaluated += u32::from(state.may_guess);
        }
        assert_eq!(evaluated, 1);
        let unclaimed = failed
            .lock_state(address, start + Duration::from_millis(999), false)
            .expect("locked");
        assert!(
            !unclaimed.may_guess,
            "a request without a token takes no guess"
        );
        let next = failed
            .lock_state(address, start + LOCKED_GUESS_INTERVAL, true)
            .expect("locked");
        assert!(next.may_guess);
    }

    #[test]
    fn the_failure_count_stays_bounded_through_a_whole_lock() {
        let failed = FailedAuth::default();
        let address: IpAddr = "2001:db8:5::1".parse().expect("ip");
        let start = Instant::now();
        for _ in 0..FAILED_AUTH_LIMIT {
            failed.note_failure(address, start);
        }
        let mut evaluated = 0;
        for second in 0..LOCKOUT_SECS {
            for step in 0..20u64 {
                let now = start + Duration::from_secs(second) + Duration::from_millis(step * 40);
                if let Some(state) = failed.lock_state(address, now, true) {
                    evaluated += u64::from(state.may_guess);
                }
            }
        }
        assert_eq!(evaluated, LOCKOUT_SECS);
        assert_eq!(failed.len(), 1);
        let attempts = lock(&failed.entries)
            .get(&lockout_key(address))
            .copied()
            .expect("entry");
        assert_eq!(attempts.count, FAILED_AUTH_LIMIT);
        let after = start + Duration::from_secs(LOCKOUT_SECS + 1);
        assert!(failed.lock_state(address, after, true).is_none());
        assert_eq!(failed.len(), 0);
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
        let scratch = ScratchDir::new("trusted-proxy");
        let mut state = state(&scratch, &[("ci", "secret")]);
        state.trusted_proxies = Arc::new(networks(&["127.0.0.1"]));
        let router = probe_app(state);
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

    #[tokio::test]
    async fn the_bearer_scheme_is_case_insensitive() {
        let scratch = ScratchDir::new("bearer-case");
        let router = probe_app(state(&scratch, &[("ci", "secret")]));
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

    #[test]
    fn bearer_comparison_matches_only_equal_bytes() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"tokeN"));
        assert!(!constant_time_eq(b"token", b"tokens"));
    }

    #[test]
    fn the_token_remedies_name_the_token_file_too() {
        for remedy in [UNAUTHORIZED_REMEDY, LOCKOUT_REMEDY] {
            assert!(remedy.contains("OWNSERP_BEARER_TOKENS"), "{remedy}");
            assert!(remedy.contains("--bearer-token-file"), "{remedy}");
            assert!(remedy.contains("OWNSERP_BEARER_TOKEN_FILE"), "{remedy}");
        }
    }
}
