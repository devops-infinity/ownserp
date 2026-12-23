use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};

use super::{HttpState, LogLimiter, refusal, request_id_of, token_store_refusal};
use crate::config::Settings;
use crate::error::{Error, code};
use crate::static_tokens::{NamedToken, StaticTokens};
use crate::sync::lock;
use crate::token_store::{
    LiveTokens, StoreVerdict, StoreView, TokenStatus, constant_time_eq, looks_like_store_token,
};
use crate::work_states::{self, Report, TOKEN_FILE, TOKEN_STORE};

const FAILED_AUTH_LIMIT: u32 = 5;
const FAILED_AUTH_WINDOW_SECS: u64 = 60;
const LOCKOUT_SECS: u64 = 30;
const MAX_FAILED_AUTH_ENTRIES: usize = 1024;
const AUTH_LOG_SECS: u64 = 60;
const LOCKOUT_REMEDY: &str = "Send an active token that ownserp token create printed, or the token part of an entry in OWNSERP_BEARER_TOKENS or in the file named by --bearer-token-file or OWNSERP_BEARER_TOKEN_FILE, as an Authorization: Bearer header; a correct token of either kind is admitted during the lock, and every other request is refused until the seconds in Retry-After pass.";
const UNAUTHORIZED_REMEDY: &str = "Send an active token that ownserp token create printed, or the token part of an entry in OWNSERP_BEARER_TOKENS or in the file named by --bearer-token-file or OWNSERP_BEARER_TOKEN_FILE, as an Authorization: Bearer header. A token holder who believes the token should work asks the operator, who runs ownserp token list on the server host to see which store tokens are active.";
const AUTHORIZATION_HEADER_REMEDY: &str = "Send exactly one Authorization header of the form Bearer <token>, with the token as one word and nothing after it, where the token is one that ownserp token create printed or an entry of OWNSERP_BEARER_TOKENS; this refusal does not count toward the lock on failed attempts.";
const CHALLENGE: &str = "Bearer";

const INVALID_TOKEN_CHALLENGE: &str = "Bearer error=\"invalid_token\"";
const INVALID_REQUEST_CHALLENGE: &str = "Bearer error=\"invalid_request\"";

pub(super) struct Credentials {
    static_tokens: StaticTokens,
    store: Option<LiveTokens>,
    ledger_dir: Option<PathBuf>,
    told_problems: Mutex<Option<[Option<String>; 2]>>,
}

impl Credentials {
    pub(super) fn from_settings(settings: &Settings) -> Self {
        Self {
            static_tokens: StaticTokens::from_settings(settings),
            store: settings
                .token_store()
                .map(|path| LiveTokens::new(path, settings.static_token_names())),
            ledger_dir: Some(settings.ledger_dir().to_path_buf()),
            told_problems: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn new(static_tokens: Vec<NamedToken>, store: Option<LiveTokens>) -> Self {
        Self {
            static_tokens: StaticTokens::fixed(static_tokens),
            store,
            ledger_dir: None,
            told_problems: Mutex::default(),
        }
    }

    pub(super) fn may_name_several_callers(&self) -> bool {
        self.static_tokens.is_watched()
            || self.static_tokens.current().len() > 1
            || self.store.is_some()
    }

    pub(super) fn store_view(&self, now: Instant) -> Option<StoreView> {
        self.static_tokens.refresh();
        let view = self.store.as_ref().map(|live| {
            live.use_static_names(self.static_tokens.names());
            live.reread(now)
        });
        self.note_problems(view.as_ref());
        view
    }

    fn note_problems(&self, view: Option<&StoreView>) {
        let Some(ledger_dir) = &self.ledger_dir else {
            return;
        };
        let problems = [
            self.static_tokens.problem(),
            view.and_then(|view| view.problem.clone()),
        ];
        let mut told = lock(&self.told_problems);
        if told.as_ref() == Some(&problems) {
            return;
        }
        let reports = [
            Report::new(&TOKEN_FILE, "reading the bearer token file"),
            Report::new(&TOKEN_STORE, "reading the token store tokens.json"),
        ];
        for (report, problem) in reports.into_iter().zip(&problems) {
            match problem {
                Some(problem) => work_states::note_failure(ledger_dir, &report, problem),
                None => work_states::note_success(ledger_dir, &[report]),
            }
        }
        *told = Some(problems);
    }

    fn last_known_view(&self, now: Instant) -> Option<StoreView> {
        self.store.as_ref().map(|live| live.last_known(now))
    }

    pub(super) fn usable_count(&self, view: Option<&StoreView>) -> usize {
        self.static_tokens
            .current()
            .len()
            .saturating_add(view.map_or(0, |view| view.usable_store_tokens))
    }

    fn identify(&self, presented: &str, view: Option<&StoreView>, now: u64) -> StoreVerdict {
        let from_static = matching_token(&self.static_tokens.current(), presented)
            .map(|token| Arc::clone(&token.name));
        let from_store = view
            .filter(|view| !view.should_refuse_store_tokens)
            .map_or(StoreVerdict::Unknown, |view| {
                view.store.verify(presented, now)
            });
        match from_static {
            Some(name) => StoreVerdict::Accepted(name),
            None => from_store,
        }
    }
}

pub(super) async fn current_view(
    credentials: &Arc<Credentials>,
    now: Instant,
    is_token_sent: bool,
) -> Option<StoreView> {
    let cached = credentials.store.as_ref().map(|live| live.cached(now));
    // A sent token is judged by the files as they are now, so a removed one stops on its next request.
    let has_files = credentials.store.is_some() || credentials.static_tokens.is_watched();
    if !has_files {
        return None;
    }
    if let Some(Some(view)) = cached
        && !is_token_sent
    {
        return Some(view);
    }
    let reading = Arc::clone(credentials);
    match tokio::task::spawn_blocking(move || reading.store_view(now)).await {
        Ok(view) => view,
        Err(error) => {
            tracing::warn!(
                %error,
                "the token store reload task failed; this request uses the last known copy"
            );
            credentials.last_known_view(now)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Presented<'a> {
    Nothing,
    Malformed,
    Token(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Admit(Arc<str>),
    Refuse(Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Malformed,
    StoreUnreadable,
    Locked(u64),
    Unauthorized { token_sent: bool },
}

#[derive(Debug, Clone)]
pub(in crate::server) struct Caller(Arc<str>);

impl Caller {
    pub(in crate::server) fn name(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy)]
struct Attempts {
    count: u32,
    first: Instant,
    last: Instant,
}

impl Attempts {
    fn new(now: Instant) -> Self {
        Self {
            count: 0,
            first: now,
            last: now,
        }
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
    fn locked_for(&self, address: IpAddr, now: Instant) -> Option<u64> {
        let mut entries = lock(&self.entries);
        entries.retain(|_, attempts| attempts.is_live(now));
        entries.get(&lockout_key(address))?.lock_remaining(now)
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

#[derive(Debug)]
pub(super) struct AuthLog {
    bad_credentials: LogLimiter,
    store_refusals: Mutex<HashMap<String, LogLimiter>>,
}

impl Default for AuthLog {
    fn default() -> Self {
        Self {
            bad_credentials: LogLimiter::new(Duration::from_secs(AUTH_LOG_SECS)),
            store_refusals: Mutex::default(),
        }
    }
}

impl AuthLog {
    // Only a token whose secret matches the store reaches this map, so a stranger cannot grow it.
    fn admit_store_refusal(&self, id: &str, now: Instant) -> Option<u64> {
        lock(&self.store_refusals)
            .entry(id.to_owned())
            .or_insert_with(|| LogLimiter::new(Duration::from_secs(AUTH_LOG_SECS)))
            .admit(now)
    }
}

pub(super) fn lockout_key(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !(u128::from(u64::MAX)))),
        v4 => v4,
    }
}

pub(super) fn client_ip(request: &Request) -> Option<IpAddr> {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|connected| connected.0.ip().to_canonical())
}

fn matching_token<'a>(tokens: &'a [NamedToken], presented: &str) -> Option<&'a NamedToken> {
    tokens.iter().fold(None, |matched, token| {
        let is_match = token_matches(presented, token.secret.expose_secret());
        matched.or(is_match.then_some(token))
    })
}

fn store_shaped(presented: Presented<'_>) -> bool {
    matches!(presented, Presented::Token(token) if looks_like_store_token(token))
}

fn bearer_outcome(
    presented: Presented<'_>,
    verdict: Option<&StoreVerdict>,
    is_store_refusing: bool,
    locked: Option<u64>,
) -> Outcome {
    if presented == Presented::Malformed {
        return Outcome::Refuse(Refusal::Malformed);
    }
    if let Some(StoreVerdict::Accepted(name)) = verdict {
        return Outcome::Admit(Arc::clone(name));
    }
    let shaped = store_shaped(presented);
    if let Some(remaining) = locked.filter(|_| !shaped) {
        return Outcome::Refuse(Refusal::Locked(remaining));
    }
    if shaped && is_store_refusing {
        return Outcome::Refuse(Refusal::StoreUnreadable);
    }
    Outcome::Refuse(Refusal::Unauthorized {
        token_sent: matches!(presented, Presented::Token(_)),
    })
}

pub(super) async fn require_bearer(
    State(state): State<HttpState>,
    mut request: Request,
    next: Next,
) -> Response {
    let now = state.clock.now();
    let client = client_ip(&request);
    let presented = bearer_token(&request);
    let is_token_sent = matches!(presented, Presented::Token(_));
    let view = current_view(&state.credentials, now, is_token_sent).await;
    let shaped = store_shaped(presented);
    let unix = state.clock.unix_secs();
    let locked = client.and_then(|address| state.failed_auth.locked_for(address, now));
    let verdict = match presented {
        Presented::Token(token) => Some(state.credentials.identify(token, view.as_ref(), unix)),
        Presented::Nothing | Presented::Malformed => None,
    };
    let is_store_refusing = view
        .as_ref()
        .is_some_and(|view| view.should_refuse_store_tokens);
    let refused = match bearer_outcome(presented, verdict.as_ref(), is_store_refusing, locked) {
        Outcome::Admit(name) => {
            let caller = Caller(name);
            request.extensions_mut().insert(caller.clone());
            return admit(&state, request, next, &caller).await;
        }
        Outcome::Refuse(refused) => refused,
    };
    let store_refused = match &verdict {
        Some(StoreVerdict::Refused { id, status }) => {
            note_store_refusal(&state, id, *status, now);
            true
        }
        _ => false,
    };
    match refused {
        Refusal::Malformed => {
            state.http_metrics.count_auth_failure();
            log_bad_credentials(&state, client, now);
        }
        Refusal::StoreUnreadable => {}
        Refusal::Locked(_) => {
            state.http_metrics.count_locked_refusal();
            log_bad_credentials(&state, client, now);
        }
        Refusal::Unauthorized { .. } => {
            let counted_client = client.filter(|_| !shaped);
            let locked_now = note_bad_credentials(&state, &request, counted_client, now);
            if !locked_now && !store_refused {
                log_bad_credentials(&state, client, now);
            }
        }
    }
    refusal_response(refused, request_id_of(&request).as_deref())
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

fn note_store_refusal(state: &HttpState, id: &str, status: TokenStatus, now: Instant) {
    state.http_metrics.count_store_refusal(status);
    if let Some(suppressed) = state.auth_log.admit_store_refusal(id, now) {
        tracing::warn!(
            token_id = %id,
            status = status.label(),
            suppressed,
            "refused a store token that is no longer active; this line repeats at most once a minute for each token"
        );
    }
}

fn log_bad_credentials(state: &HttpState, client: Option<IpAddr>, now: Instant) {
    if let Some(suppressed) = state.auth_log.bad_credentials.admit(now) {
        let client = client.map_or_else(|| "unknown".to_owned(), |address| address.to_string());
        tracing::warn!(
            %client,
            suppressed,
            "refused a request with a missing or wrong bearer token; this line repeats at most once a minute"
        );
    }
}

fn note_bad_credentials(
    state: &HttpState,
    request: &Request,
    client: Option<IpAddr>,
    now: Instant,
) -> bool {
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
        return true;
    }
    false
}

fn refusal_response(refused: Refusal, instance: Option<&str>) -> Response {
    let (error, retry_after, challenge) = match refused {
        Refusal::Malformed => (
            Error::Refused {
                code: code::BAD_REQUEST,
                message: "the Authorization header is malformed or repeated".to_owned(),
                remedy: AUTHORIZATION_HEADER_REMEDY,
            },
            None,
            INVALID_REQUEST_CHALLENGE,
        ),
        Refusal::StoreUnreadable => (token_store_refusal(), None, CHALLENGE),
        Refusal::Locked(remaining) => (
            Error::Refused {
                code: code::AUTH_RATE_LIMITED,
                message: "too many failed authentication attempts from this address".to_owned(),
                remedy: LOCKOUT_REMEDY,
            },
            Some(remaining),
            CHALLENGE,
        ),
        Refusal::Unauthorized { token_sent } => (
            Error::Refused {
                code: code::UNAUTHORIZED,
                message: "the bearer token is missing or wrong".to_owned(),
                remedy: UNAUTHORIZED_REMEDY,
            },
            None,
            if token_sent {
                INVALID_TOKEN_CHALLENGE
            } else {
                CHALLENGE
            },
        ),
    };
    let mut response = refusal(error, instance, retry_after);
    response.headers_mut().insert(
        axum::http::header::WWW_AUTHENTICATE,
        HeaderValue::from_static(challenge),
    );
    response
}

fn bearer_token(request: &Request) -> Presented<'_> {
    let mut values = request.headers().get_all(AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return Presented::Nothing;
    };
    if values.next().is_some() {
        return Presented::Malformed;
    }
    let Ok(value) = value.to_str() else {
        return Presented::Malformed;
    };
    let (scheme, token) = value.split_once(' ').unwrap_or((value, ""));
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Presented::Nothing;
    }
    let token = token.trim();
    if token.is_empty() || token.contains(char::is_whitespace) {
        return Presented::Malformed;
    }
    Presented::Token(token)
}

fn token_matches(presented: &str, expected: &str) -> bool {
    let left = Sha256::digest(presented.as_bytes());
    let right = Sha256::digest(expected.as_bytes());
    constant_time_eq(&left, &right)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        ManualClock, Warnings, json_of, peer, probe, probe_app, probe_with_token, state, state_with,
    };
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::header::RETRY_AFTER;
    use secrecy::SecretString;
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
    async fn a_router_with_no_token_refuses_every_request() {
        let scratch = ScratchDir::new("tokenless-router");
        let router = probe_app(state(&scratch, &[]));
        let response = router.clone().oneshot(probe()).await.expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let guessed = router
            .oneshot(probe_with_token("any-guess-at-all"))
            .await
            .expect("response");
        assert_eq!(guessed.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn wrong_tokens_lock_the_peer_address_across_source_ports_and_forwarded_headers() {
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
        let valid = router
            .oneshot(peer(
                probe_with_token("secret"),
                SocketAddr::from(([127, 0, 0, 1], 6001)),
            ))
            .await
            .expect("response");
        assert_eq!(valid.status(), StatusCode::OK);
        let counts = http_metrics.to_json();
        assert_eq!(counts["auth"]["lockouts"], 1);
        assert_eq!(counts["auth"]["lockedRefusals"], 2);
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
    async fn a_correct_static_token_passes_a_lock_that_refuses_every_wrong_one() {
        let scratch = ScratchDir::new("locked-flood");
        let (router, clock, address) = locked_router(&scratch).await;
        for (token, expected) in [
            ("wrong", StatusCode::TOO_MANY_REQUESTS),
            ("secret", StatusCode::OK),
            ("wrong", StatusCode::TOO_MANY_REQUESTS),
        ] {
            assert_eq!(
                status_of(&router, token, address).await,
                expected,
                "{token}"
            );
        }
        let missing = router
            .clone()
            .oneshot(peer(probe(), address))
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(json_of(missing).await["code"], "ownserp.auth_rate_limited");
        clock.advance(Duration::from_secs(LOCKOUT_SECS));
        assert_eq!(status_of(&router, "secret", address).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_lockout_answer_names_the_same_wait_in_its_header_and_its_body() {
        let scratch = ScratchDir::new("locked-wait");
        let (router, clock, address) = locked_router(&scratch).await;
        for (advance, left) in [(0, LOCKOUT_SECS), (10, LOCKOUT_SECS - 10)] {
            clock.advance(Duration::from_secs(advance));
            let response = router
                .clone()
                .oneshot(peer(probe_with_token("wrong"), address))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                response.headers().get(RETRY_AFTER),
                Some(&HeaderValue::from(left))
            );
            assert_eq!(json_of(response).await["retryAfterSecs"], left);
        }
    }

    #[tokio::test]
    async fn tokens_sent_during_a_lock_leave_the_lock_and_its_end_unchanged() {
        let scratch = ScratchDir::new("locked-unchanged");
        let (router, clock, address) = locked_router(&scratch).await;
        clock.advance(Duration::from_secs(LOCKOUT_SECS - 1));
        assert_eq!(
            status_of(&router, "secret", address).await,
            StatusCode::OK,
            "a valid static token passes"
        );
        assert_eq!(
            status_of(&router, "wrong", address).await,
            StatusCode::TOO_MANY_REQUESTS,
            "and does not lift the lock for the others"
        );
        clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_of(&router, "wrong", address).await,
            StatusCode::UNAUTHORIZED,
            "a guess during the lock does not extend it"
        );
        assert_eq!(status_of(&router, "secret", address).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn wrong_guesses_during_a_lock_are_counted_and_logged_at_a_limited_rate() {
        let warnings = Warnings::default();
        let _subscriber = warnings.capture();
        let scratch = ScratchDir::new("locked-log");
        let clock = ManualClock::new();
        let mut state = state(&scratch, &[("ci", "secret")]);
        state.clock = clock.clock();
        let metrics = Arc::clone(&state.http_metrics);
        let router = probe_app(state);
        let address = SocketAddr::from(([198, 51, 100, 31], 4000));
        for _ in 0..FAILED_AUTH_LIMIT {
            assert_eq!(
                status_of(&router, "wrong", address).await,
                StatusCode::UNAUTHORIZED
            );
        }
        for _ in 0..3 {
            assert_eq!(
                status_of(&router, "locked-guess-value", address).await,
                StatusCode::TOO_MANY_REQUESTS
            );
        }
        assert_eq!(metrics.to_json()["auth"]["lockedRefusals"], 3);
        assert_eq!(warnings.matching("missing or wrong").len(), 1);
        clock.advance(Duration::from_secs(AUTH_LOG_SECS));
        assert_eq!(
            status_of(&router, "wrong", address).await,
            StatusCode::UNAUTHORIZED
        );
        let lines = warnings.matching("missing or wrong");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("suppressed=6 "), "{lines:?}");
        assert!(
            !lines.join("\n").contains("locked-guess-value"),
            "{lines:?}"
        );
    }

    #[test]
    fn the_failure_count_stays_bounded_through_a_whole_lock() {
        let failed = FailedAuth::default();
        let address: IpAddr = "2001:db8:5::1".parse().expect("ip");
        let start = Instant::now();
        for _ in 0..FAILED_AUTH_LIMIT {
            failed.note_failure(address, start);
        }
        for second in 0..LOCKOUT_SECS {
            let now = start + Duration::from_secs(second);
            assert_eq!(failed.locked_for(address, now), Some(LOCKOUT_SECS - second));
        }
        assert_eq!(failed.len(), 1);
        let attempts = lock(&failed.entries)
            .get(&lockout_key(address))
            .copied()
            .expect("entry");
        assert_eq!(attempts.count, FAILED_AUTH_LIMIT);
        let after = start + Duration::from_secs(LOCKOUT_SECS + 1);
        assert!(failed.locked_for(address, after).is_none());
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

    #[tokio::test]
    async fn a_forwarded_header_never_changes_the_lockout_key() {
        let scratch = ScratchDir::new("forwarded-ignored");
        let router = probe_app(state(&scratch, &[("ci", "secret")]));
        let address = SocketAddr::from(([198, 51, 100, 50], 4000));
        let spoofed = |client: &str| {
            let mut request = probe_with_token("wrong");
            for (name, value) in [
                ("x-forwarded-for", client.to_owned()),
                ("forwarded", format!("for={client}")),
                ("x-real-ip", client.to_owned()),
            ] {
                request
                    .headers_mut()
                    .insert(name, HeaderValue::from_str(&value).expect("header"));
            }
            peer(request, address)
        };
        assert_eq!(
            client_ip(&spoofed("203.0.113.1")),
            Some(address.ip()),
            "the TCP peer is the client address"
        );
        for index in 0..FAILED_AUTH_LIMIT {
            let response = router
                .clone()
                .oneshot(spoofed(&format!("203.0.113.{index}")))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        let locked = router
            .clone()
            .oneshot(spoofed("203.0.113.99"))
            .await
            .expect("response");
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
        let mapped = peer(
            probe(),
            SocketAddr::from((
                "::ffff:198.51.100.50"
                    .parse::<std::net::Ipv6Addr>()
                    .expect("ip"),
                4001,
            )),
        );
        assert_eq!(client_ip(&mapped), Some(address.ip()));
        assert_eq!(client_ip(&probe()), None);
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

    struct StoreRouter {
        router: Router,
        clock: ManualClock,
        path: std::path::PathBuf,
        metrics: Arc<super::super::metrics::HttpMetrics>,
    }

    fn store_router(scratch: &ScratchDir, statics: &[(&str, &str)]) -> StoreRouter {
        let path = scratch.join("config").join("tokens.json");
        let clock = ManualClock::new();
        let named = statics
            .iter()
            .map(|(name, token)| NamedToken::new(name, SecretString::from(*token)))
            .collect();
        let names = statics.iter().map(|(name, _)| (*name).to_owned()).collect();
        let credentials = Credentials::new(named, Some(LiveTokens::new(&path, names)));
        let mut state = state_with(scratch, credentials);
        state.clock = clock.clock();
        let metrics = Arc::clone(&state.http_metrics);
        StoreRouter {
            router: probe_app(state),
            clock,
            path,
            metrics,
        }
    }

    fn create_in(setup: &StoreRouter, name: &str, days: Option<u32>) -> String {
        crate::token_store::create_token(&setup.path, name, days, setup.clock.unix_secs(), &[])
            .expect("create")
            .token()
            .expose_secret()
            .to_owned()
    }

    async fn refusal_body(router: &Router, token: &str) -> serde_json::Value {
        let response = router
            .clone()
            .oneshot(probe_with_token(token))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some(INVALID_TOKEN_CHALLENGE)
        );
        let mut body = json_of(response).await;
        if let Some(members) = body.as_object_mut() {
            members.remove("instance");
        }
        body
    }

    #[tokio::test]
    async fn a_store_token_authenticates_and_names_its_caller() {
        let scratch = ScratchDir::new("store-auth");
        let setup = store_router(&scratch, &[]);
        let token = create_in(&setup, "ci", None);
        let response = setup
            .router
            .clone()
            .oneshot(probe_with_token(&token))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let counts = setup.metrics.to_json();
        assert_eq!(counts["callers"]["ci"]["requests"], 1, "{counts:?}");
    }

    #[tokio::test]
    async fn expired_and_revoked_store_tokens_get_the_same_401_as_a_wrong_token() {
        let scratch = ScratchDir::new("store-refusal");
        let setup = store_router(&scratch, &[]);
        let expiring = create_in(&setup, "short", Some(1));
        let revoked = create_in(&setup, "gone", None);
        crate::token_store::revoke_token(&setup.path, "gone", setup.clock.unix_secs())
            .expect("revoke");
        setup.clock.advance(Duration::from_secs(86_400));
        let wrong = refusal_body(&setup.router, "wrong-token").await;
        assert_eq!(wrong["code"], "ownserp.unauthorized");
        let malformed = format!("{}0", expiring);
        for token in [expiring.as_str(), revoked.as_str(), malformed.as_str()] {
            assert_eq!(refusal_body(&setup.router, token).await, wrong);
        }
        let counts = setup.metrics.to_json();
        assert_eq!(counts["auth"]["expiredTokens"], 1, "{counts:?}");
        assert_eq!(counts["auth"]["revokedTokens"], 1, "{counts:?}");
        assert_eq!(counts["auth"]["failures"], 4, "{counts:?}");
        let text = counts
            .iter()
            .map(|(key, value)| format!("{key}{value}"))
            .collect::<String>();
        assert!(!text.contains(&expiring), "{text}");
    }

    #[tokio::test]
    async fn a_running_server_sees_a_revocation_and_a_new_token_on_the_next_request() {
        let scratch = ScratchDir::new("store-live-auth");
        let setup = store_router(&scratch, &[]);
        let first = create_in(&setup, "first", None);
        let ok = |token: String| {
            let router = setup.router.clone();
            async move {
                router
                    .oneshot(probe_with_token(&token))
                    .await
                    .expect("response")
                    .status()
            }
        };
        assert_eq!(ok(first.clone()).await, StatusCode::OK);
        crate::token_store::revoke_token(&setup.path, "first", setup.clock.unix_secs())
            .expect("revoke");
        let second = create_in(&setup, "second", None);
        assert_eq!(ok(first).await, StatusCode::UNAUTHORIZED);
        assert_eq!(ok(second).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_static_token_still_works_beside_the_store_and_an_empty_store_still_requires_one() {
        let scratch = ScratchDir::new("store-static");
        let setup = store_router(&scratch, &[("deploy", "secret-static-token")]);
        let allowed = setup
            .router
            .clone()
            .oneshot(probe_with_token("secret-static-token"))
            .await
            .expect("response");
        assert_eq!(allowed.status(), StatusCode::OK);
        assert_eq!(setup.metrics.to_json()["callers"]["deploy"]["requests"], 1);
        let scratch = ScratchDir::new("store-empty-required");
        let empty = store_router(&scratch, &[]);
        let denied = empty
            .router
            .clone()
            .oneshot(probe())
            .await
            .expect("response");
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    }

    fn settings_router(scratch: &ScratchDir, bind: &str) -> StoreRouter {
        let path = scratch.join("config").join("tokens.json");
        let store = path.display().to_string();
        let settings = crate::server::test_support::test_settings(
            scratch,
            &[("OWNSERP_BIND", bind), ("OWNSERP_TOKEN_STORE", &store)],
            false,
        );
        let clock = ManualClock::new();
        let mut state = state_with(scratch, Credentials::from_settings(&settings));
        state.clock = clock.clock();
        let metrics = Arc::clone(&state.http_metrics);
        StoreRouter {
            router: probe_app(state),
            clock,
            path,
            metrics,
        }
    }

    async fn status_without_token(router: &Router) -> StatusCode {
        router
            .clone()
            .oneshot(probe())
            .await
            .expect("response")
            .status()
    }

    #[tokio::test]
    async fn a_server_beyond_this_machine_keeps_requiring_a_token_after_the_store_empties() {
        let scratch = ScratchDir::new("store-open-bind-emptied");
        let path = scratch.join("config").join("tokens.json");
        let token = crate::token_store::create_token(&path, "ci", None, 1, &[])
            .expect("create")
            .token()
            .expose_secret()
            .to_owned();
        let setup = settings_router(&scratch, "0.0.0.0:8777");
        let ok = status_of(
            &setup.router,
            &token,
            SocketAddr::from(([192, 0, 2, 9], 4000)),
        );
        assert_eq!(ok.await, StatusCode::OK);
        crate::token_store::remove_token(&setup.path, "ci").expect("remove");
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
        std::fs::remove_file(&setup.path).expect("delete");
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn a_loopback_server_requires_a_token_before_and_after_the_store_holds_one() {
        let scratch = ScratchDir::new("store-loopback-required");
        let setup = settings_router(&scratch, "127.0.0.1:8777");
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
        let token = create_in(&setup, "ci", None);
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_of(
                &setup.router,
                &token,
                SocketAddr::from(([127, 0, 0, 1], 4000))
            )
            .await,
            StatusCode::OK
        );
        crate::token_store::remove_token(&setup.path, "ci").expect("remove");
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED,
            "an emptied store admits nobody"
        );
    }

    async fn lock_peer(router: &Router, address: SocketAddr) {
        for _ in 0..FAILED_AUTH_LIMIT {
            assert_eq!(
                status_of(router, "wrong", address).await,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            status_of(router, "wrong", address).await,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    async fn a_locked_peer_still_authenticates_a_valid_store_token_every_time() {
        let scratch = ScratchDir::new("store-locked-peer");
        let setup = store_router(&scratch, &[]);
        let token = create_in(&setup, "ci", None);
        let address = SocketAddr::from(([198, 51, 100, 60], 4000));
        lock_peer(&setup.router, address).await;
        for _ in 0..5 {
            assert_eq!(
                status_of(&setup.router, &token, address).await,
                StatusCode::OK,
                "a shared NAT address does not starve a store token"
            );
        }
        assert_eq!(
            status_of(&setup.router, "wrong", address).await,
            StatusCode::TOO_MANY_REQUESTS,
            "other shapes stay locked"
        );
    }

    #[tokio::test]
    async fn a_wrong_well_formed_store_token_never_locks_the_peer() {
        let scratch = ScratchDir::new("store-wrong-shaped");
        let setup = store_router(&scratch, &[]);
        let token = create_in(&setup, "ci", None);
        let id = token
            .strip_prefix("ownserp_")
            .and_then(|rest| rest.split('_').next())
            .expect("id");
        let wrong = format!("ownserp_{id}_{}", "A".repeat(43));
        let unknown = format!("ownserp_00000000_{}", "B".repeat(43));
        let address = SocketAddr::from(([198, 51, 100, 61], 4000));
        for presented in std::iter::repeat_n([wrong.as_str(), unknown.as_str()], 10).flatten() {
            assert_eq!(
                status_of(&setup.router, presented, address).await,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            status_of(&setup.router, "wrong", address).await,
            StatusCode::UNAUTHORIZED,
            "the store-shaped failures counted nothing toward the lock"
        );
        let counts = setup.metrics.to_json();
        assert_eq!(counts["auth"]["lockouts"], 0, "{counts:?}");
        assert_eq!(counts["auth"]["failures"], 21, "{counts:?}");
        lock_peer(&setup.router, SocketAddr::from(([198, 51, 100, 62], 4000))).await;
    }

    #[tokio::test]
    async fn a_broken_store_keeps_its_last_good_version_and_after_a_start_only_static_tokens_work()
    {
        let scratch = ScratchDir::new("store-broken");
        let setup = store_router(&scratch, &[("deploy", "secret-static-token")]);
        let token = create_in(&setup, "ci", None);
        let address = SocketAddr::from(([198, 51, 100, 70], 4000));
        assert_eq!(
            status_of(&setup.router, &token, address).await,
            StatusCode::OK
        );
        std::fs::write(&setup.path, "{broken").expect("damage");
        setup.clock.advance(Duration::from_secs(3_600));
        assert_eq!(
            status_of(&setup.router, &token, address).await,
            StatusCode::OK,
            "the last good version serves while the store cannot be read"
        );
        let setup = store_router(&scratch, &[("deploy", "secret-static-token")]);
        let refused = setup
            .router
            .clone()
            .oneshot(peer(probe_with_token(&token), address))
            .await
            .expect("response");
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(refused.headers().contains_key(RETRY_AFTER));
        let refused = json_of(refused).await;
        assert_eq!(refused["code"], "ownserp.token_store_unreadable");
        assert_eq!(refused["isRetryable"], true);
        assert!(!refused.to_string().contains("tokens.json"), "{refused}");
        assert_eq!(
            status_of(&setup.router, "wrong", address).await,
            StatusCode::UNAUTHORIZED,
            "a token that is not store-shaped still gets the 401"
        );
        assert_eq!(
            status_of(&setup.router, "secret-static-token", address).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_malformed_or_repeated_authorization_header_is_a_bad_request_that_never_locks() {
        let scratch = ScratchDir::new("malformed-authorization");
        let clock = ManualClock::new();
        let mut state = state(&scratch, &[("ci", "secret")]);
        state.clock = clock.clock();
        let metrics = Arc::clone(&state.http_metrics);
        let router = probe_app(state);
        let address = SocketAddr::from(([198, 51, 100, 90], 4000));
        let malformed = |values: &[&[u8]]| {
            let mut request = probe();
            for value in values {
                request.headers_mut().append(
                    AUTHORIZATION,
                    HeaderValue::from_bytes(value).expect("header"),
                );
            }
            peer(request, address)
        };
        let shapes: [&[&[u8]]; 5] = [
            &[b"Bearer secret", b"Bearer secret"],
            &[b"Bearer"],
            &[b"Bearer  "],
            &[b"Bearer two words"],
            &[b"Bearer caf\xc3\xa9"],
        ];
        for _ in 0..3 {
            for shape in shapes {
                let response = router
                    .clone()
                    .oneshot(malformed(shape))
                    .await
                    .expect("response");
                assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{shape:?}");
                assert_eq!(
                    response
                        .headers()
                        .get(axum::http::header::WWW_AUTHENTICATE)
                        .and_then(|value| value.to_str().ok()),
                    Some(INVALID_REQUEST_CHALLENGE)
                );
                let body = json_of(response).await;
                assert_eq!(body["code"], "ownserp.bad_request");
                assert_eq!(body["remedy"], AUTHORIZATION_HEADER_REMEDY);
            }
        }
        assert_eq!(metrics.to_json()["auth"]["lockouts"], 0);
        assert_eq!(
            status_of(&router, "secret", address).await,
            StatusCode::OK,
            "fifteen malformed headers locked nothing"
        );
        let missing = router
            .clone()
            .oneshot(peer(probe(), address))
            .await
            .expect("response");
        assert_eq!(
            missing
                .headers()
                .get(axum::http::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some(CHALLENGE),
            "no token sent, so no invalid_token"
        );
    }

    #[test]
    fn the_unauthorized_remedy_names_the_operator_as_the_one_who_lists_tokens() {
        assert!(UNAUTHORIZED_REMEDY.contains("the operator, who runs ownserp token list"));
    }

    #[test]
    fn bearer_comparison_matches_only_equal_bytes() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"tokeN"));
        assert!(!constant_time_eq(b"token", b"tokens"));
    }

    #[test]
    fn the_token_remedies_name_the_token_file_too() {
        assert!(LOCKOUT_REMEDY.contains("a correct token of either kind is admitted"));
        for remedy in [UNAUTHORIZED_REMEDY, LOCKOUT_REMEDY] {
            assert!(remedy.contains("ownserp token create"), "{remedy}");
            assert!(remedy.contains("OWNSERP_BEARER_TOKENS"), "{remedy}");
            assert!(remedy.contains("--bearer-token-file"), "{remedy}");
            assert!(remedy.contains("OWNSERP_BEARER_TOKEN_FILE"), "{remedy}");
        }
    }

    #[tokio::test]
    async fn a_loopback_server_keeps_refusing_while_a_store_file_appears_that_cannot_be_read() {
        let scratch = ScratchDir::new("store-appears-broken");
        let setup = settings_router(&scratch, "127.0.0.1:8777");
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
        std::fs::create_dir_all(setup.path.parent().expect("folder")).expect("folder");
        std::fs::write(&setup.path, "{broken").expect("damage");
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
        std::fs::remove_file(&setup.path).expect("delete");
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED,
            "a token is required whatever the store holds"
        );
    }

    #[tokio::test]
    async fn a_store_that_is_unreadable_at_startup_requires_a_token() {
        let scratch = ScratchDir::new("store-broken-at-start");
        let path = scratch.join("config").join("tokens.json");
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        std::fs::write(&path, "{broken").expect("damage");
        let setup = settings_router(&scratch, "127.0.0.1:8777");
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
        std::fs::remove_file(&setup.path).expect("delete");
        setup.clock.advance(Duration::from_secs(1));
        assert_eq!(
            status_without_token(&setup.router).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn a_dead_store_token_logs_once_a_minute_per_token_and_counts_every_refusal() {
        let warnings = Warnings::default();
        let _subscriber = warnings.capture();
        let scratch = ScratchDir::new("store-refusal-log");
        let setup = store_router(&scratch, &[]);
        let first = create_in(&setup, "first", None);
        let second = create_in(&setup, "second", None);
        for name in ["first", "second"] {
            crate::token_store::revoke_token(&setup.path, name, setup.clock.unix_secs())
                .expect("revoke");
        }
        for token in [&first, &first, &first, &second] {
            refusal_body(&setup.router, token).await;
        }
        setup.clock.advance(Duration::from_secs(AUTH_LOG_SECS));
        refusal_body(&setup.router, &first).await;
        let lines = warnings.matching("no longer active");
        assert_eq!(lines.len(), 3, "{lines:?}");
        let id_of = |token: &str| token.split('_').nth(1).expect("id").to_owned();
        for (line, token, suppressed) in [
            (&lines[0], &first, "suppressed=0 "),
            (&lines[1], &second, "suppressed=0 "),
            (&lines[2], &first, "suppressed=2 "),
        ] {
            assert!(
                line.contains(&format!("token_id={} ", id_of(token))),
                "{line}"
            );
            assert!(line.contains(suppressed), "{line}");
            assert!(!line.contains(token.as_str()), "{line}");
        }
        assert!(warnings.matching("missing or wrong").is_empty());
        assert_eq!(setup.metrics.to_json()["auth"]["revokedTokens"], 5);
    }

    #[tokio::test]
    async fn refused_requests_below_the_lockout_leave_a_limited_line_without_the_token() {
        let warnings = Warnings::default();
        let _subscriber = warnings.capture();
        let scratch = ScratchDir::new("bad-credentials-log");
        let clock = ManualClock::new();
        let mut state = state(&scratch, &[("ci", "secret")]);
        state.clock = clock.clock();
        let router = probe_app(state);
        let address = SocketAddr::from(([198, 51, 100, 80], 4000));
        let shaped = format!("ownserp_00000000_{}", "B".repeat(43));
        for request in [
            probe(),
            probe_with_token("wrong-guess-value"),
            probe_with_token(&shaped),
        ] {
            let response = router
                .clone()
                .oneshot(peer(request, address))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert_eq!(warnings.matching("missing or wrong").len(), 1);
        clock.advance(Duration::from_secs(AUTH_LOG_SECS));
        assert_eq!(
            status_of(&router, &shaped, address).await,
            StatusCode::UNAUTHORIZED
        );
        let lines = warnings.matching("missing or wrong");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("client=198.51.100.80 "), "{lines:?}");
        assert!(lines[0].contains("suppressed=0 "), "{lines:?}");
        assert!(lines[1].contains("suppressed=2 "), "{lines:?}");
        let text = lines.join("\n");
        assert!(!text.contains("wrong-guess-value"), "{text}");
        assert!(!text.contains(&shaped), "{text}");
    }

    const STATIC_SECRET: &str = "static-token-0918273645akblcmdneofpgqhr";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Nothing,
        WrongScheme,
        Malformed,
        Static,
        StoreActive,
        StoreExpired,
        StoreRevoked,
        UnknownStoreShaped,
        UnknownPlain,
    }

    const KINDS: [Kind; 9] = [
        Kind::Nothing,
        Kind::WrongScheme,
        Kind::Malformed,
        Kind::Static,
        Kind::StoreActive,
        Kind::StoreExpired,
        Kind::StoreRevoked,
        Kind::UnknownStoreShaped,
        Kind::UnknownPlain,
    ];

    fn expected_outcome(kind: Kind, is_store_refusing: bool, locked: Option<u64>) -> Outcome {
        let unauthorized = |token_sent| Outcome::Refuse(Refusal::Unauthorized { token_sent });
        let guarded = |token_sent| {
            locked.map_or_else(
                || unauthorized(token_sent),
                |remaining| Outcome::Refuse(Refusal::Locked(remaining)),
            )
        };
        let store_shaped = |admitted: Option<&str>| match (is_store_refusing, admitted) {
            (true, _) => Outcome::Refuse(Refusal::StoreUnreadable),
            (false, Some(name)) => Outcome::Admit(Arc::from(name)),
            (false, None) => unauthorized(true),
        };
        match kind {
            Kind::Nothing | Kind::WrongScheme => guarded(false),
            Kind::Malformed => Outcome::Refuse(Refusal::Malformed),
            Kind::Static => Outcome::Admit(Arc::from("deploy")),
            Kind::StoreActive => store_shaped(Some("active")),
            Kind::StoreExpired | Kind::StoreRevoked | Kind::UnknownStoreShaped => {
                store_shaped(None)
            }
            Kind::UnknownPlain => guarded(true),
        }
    }

    #[tokio::test]
    async fn every_presented_kind_store_state_and_lock_ends_in_one_outcome_that_names_a_fix() {
        let scratch = ScratchDir::new("bearer-outcome");
        let path = scratch.join("config").join("tokens.json");
        let now = crate::utc::unix_now();
        let secret_of =
            |created: crate::token_store::CreatedToken| created.token().expose_secret().to_owned();
        let create = |name: &str, days: Option<u32>, at: u64| {
            crate::token_store::create_token(&path, name, days, at, &[]).expect("create")
        };
        let active = secret_of(create("active", None, now));
        let expired = secret_of(create("expired", Some(1), now.saturating_sub(2 * 86_400)));
        let revoked = secret_of(create("revoked", None, now));
        crate::token_store::revoke_token(&path, "revoked", now).expect("revoke");
        let credentials = Credentials::new(
            vec![NamedToken::new("deploy", SecretString::from(STATIC_SECRET))],
            Some(LiveTokens::new(&path, vec!["deploy".to_owned()])),
        );
        let shaped = format!("ownserp_00000000_{}", "B".repeat(43));
        let header_for = |kind: Kind| match kind {
            Kind::Nothing => None,
            Kind::WrongScheme => Some("Basic dXNlcjpwYXNzd29yZA==".to_owned()),
            Kind::Malformed => Some("Bearer two words".to_owned()),
            Kind::Static => Some(format!("Bearer {STATIC_SECRET}")),
            Kind::StoreActive => Some(format!("Bearer {active}")),
            Kind::StoreExpired => Some(format!("Bearer {expired}")),
            Kind::StoreRevoked => Some(format!("Bearer {revoked}")),
            Kind::UnknownStoreShaped => Some(format!("Bearer {shaped}")),
            Kind::UnknownPlain => Some("Bearer wrong-guess-value".to_owned()),
        };
        for kind in KINDS {
            for refusing in [false, true] {
                for locked in [None, Some(17)] {
                    let case = format!("{kind:?} refusing={refusing} locked={locked:?}");
                    let mut request = probe();
                    if let Some(value) = header_for(kind) {
                        request.headers_mut().insert(
                            AUTHORIZATION,
                            HeaderValue::from_str(&value).expect("header"),
                        );
                    }
                    let presented = bearer_token(&request);
                    let view = credentials.store_view(Instant::now()).map(|mut view| {
                        view.should_refuse_store_tokens = refusing;
                        view
                    });
                    let verdict = match presented {
                        Presented::Token(token) => {
                            Some(credentials.identify(token, view.as_ref(), now))
                        }
                        Presented::Nothing | Presented::Malformed => None,
                    };
                    let outcome = bearer_outcome(presented, verdict.as_ref(), refusing, locked);
                    assert_eq!(outcome, expected_outcome(kind, refusing, locked), "{case}");
                    let Outcome::Refuse(refused) = outcome else {
                        continue;
                    };
                    let response = refusal_response(refused, None);
                    assert!(!response.status().is_success(), "{case}");
                    let challenge = response
                        .headers()
                        .get(axum::http::header::WWW_AUTHENTICATE)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    assert!(challenge.starts_with("Bearer"), "{case}: {challenge}");
                    let body = json_of(response).await;
                    let code = body["code"].as_str().unwrap_or_default();
                    assert!(code.starts_with("ownserp."), "{case}: {body}");
                    let remedy = body["remedy"].as_str().unwrap_or_default();
                    assert!(
                        ["ownserp token create", "ownserp doctor", "Retry-After"]
                            .iter()
                            .any(|fix| remedy.contains(fix)),
                        "{case}: {remedy}"
                    );
                    assert!(
                        !body.to_string().contains("require_token"),
                        "{case}: {body}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_usable_count_adds_static_tokens_to_the_active_store_tokens_it_may_serve() {
        let scratch = ScratchDir::new("usable-count");
        let path = scratch.join("config").join("tokens.json");
        let now = crate::utc::unix_now();
        crate::token_store::create_token(&path, "ci", None, now, &[]).expect("create");
        crate::token_store::create_token(&path, "gone", None, now, &[]).expect("create");
        crate::token_store::revoke_token(&path, "gone", now).expect("revoke");
        let credentials = Credentials::new(
            vec![NamedToken::new("deploy", SecretString::from(STATIC_SECRET))],
            Some(LiveTokens::new(&path, vec!["deploy".to_owned()])),
        );
        let view = credentials.store_view(Instant::now());
        assert_eq!(credentials.usable_count(view.as_ref()), 2);
        assert_eq!(credentials.usable_count(None), 1);
        let empty = Credentials::new(Vec::new(), None);
        assert_eq!(empty.usable_count(None), 0);
    }
}
