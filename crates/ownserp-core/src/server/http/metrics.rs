use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::auth::{Caller, current_view};
use super::readiness::{open_problems, problem_counts, readiness_problem};
use super::{HttpState, LogLimiter, full_path, refusal, request_id_of};
use crate::error::{Error, Result, code};
use crate::ledger::{BudgetView, ChainUse, Ledger, ReservationState, Totals};
use crate::numbers::settings_numbers;
use crate::server::rest;
use crate::sync::lock;
use crate::token_store::{StoreView, TokenStatus};

const BUDGET_VIEW_LOG: Duration = Duration::from_secs(60);
const LEDGER_REUSE: Duration = Duration::from_secs(1);
const METRICS_POLICY_REMEDY: &str = "/metrics lists every caller with its counters, so a bearer token whose caller has an entry in callers.json may not read it. Read /metrics with a token that has no entry there; only the operator can change callers.json.";

#[derive(Debug, Clone)]
struct LedgerRead {
    totals: Totals,
    chain: Option<ChainUse>,
    view: Option<BudgetView>,
    reservations: Option<ReservationState>,
    are_totals_stale: bool,
}

#[derive(Debug, Default)]
struct LedgerReuse(Mutex<Option<(Instant, LedgerRead)>>);

impl LedgerReuse {
    fn recent(&self, now: Instant) -> Option<LedgerRead> {
        lock(&self.0)
            .as_ref()
            .filter(|(read_at, _)| now.saturating_duration_since(*read_at) < LEDGER_REUSE)
            .map(|(_, read)| read.clone())
    }

    fn keep(&self, read_at: Instant, read: &LedgerRead) {
        if !read.are_totals_stale && read.view.is_some() {
            *lock(&self.0) = Some((read_at, read.clone()));
        }
    }
}

#[derive(Debug)]
struct BudgetViewLog(LogLimiter);

impl Default for BudgetViewLog {
    fn default() -> Self {
        Self(LogLimiter::new(BUDGET_VIEW_LOG))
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
pub(super) enum ConnectionRefusal {
    AllTaken,
    AddressFull,
    PrefixFull,
}

impl ConnectionRefusal {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::AllTaken => "overCap",
            Self::AddressFull => "perIpCap",
            Self::PrefixFull => "perPrefixCap",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::AllTaken => "this server already holds its limit of open connections",
            Self::AddressFull => "this address already holds its limit of open connections",
            Self::PrefixFull => "this IPv6 /48 already holds its limit of open connections",
        }
    }
}

#[derive(Debug, Default)]
pub(in crate::server) struct HttpMetrics {
    routes: Mutex<BTreeMap<String, RouteStats>>,
    informational: AtomicU64,
    success: AtomicU64,
    redirection: AtomicU64,
    client_error: AtomicU64,
    server_error: AtomicU64,
    refused_over_cap: AtomicU64,
    refused_per_ip: AtomicU64,
    refused_per_prefix: AtomicU64,
    refused_header_timeout: AtomicU64,
    refused_unanswered: AtomicU64,
    write_timeouts: AtomicU64,
    auth_failures: AtomicU64,
    auth_lockouts: AtomicU64,
    auth_locked_refusals: AtomicU64,
    auth_expired_tokens: AtomicU64,
    auth_revoked_tokens: AtomicU64,
    callers: Mutex<BTreeMap<String, CallerStats>>,
    budget_view_log: BudgetViewLog,
    ledger_reuse: LedgerReuse,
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

    pub(super) fn count_connection_refusal(&self, reason: ConnectionRefusal) {
        let counter = match reason {
            ConnectionRefusal::AllTaken => &self.refused_over_cap,
            ConnectionRefusal::AddressFull => &self.refused_per_ip,
            ConnectionRefusal::PrefixFull => &self.refused_per_prefix,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_header_timeout(&self) {
        self.refused_header_timeout.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_unanswered_refusal(&self) {
        self.refused_unanswered.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_write_timeout(&self) {
        self.write_timeouts.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_auth_failure(&self) {
        self.auth_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_lockout(&self) {
        self.auth_lockouts.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_locked_refusal(&self) {
        self.auth_locked_refusals.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn count_store_refusal(&self, status: TokenStatus) {
        let counter = match status {
            TokenStatus::Revoked => &self.auth_revoked_tokens,
            _ => &self.auth_expired_tokens,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn update_caller(&self, name: &str, update: impl FnOnce(&mut CallerStats)) {
        let mut callers = lock(&self.callers);
        update(callers.entry(name.to_owned()).or_default());
    }

    pub(super) fn count_caller_request(&self, name: &str) {
        self.update_caller(name, |stats| {
            stats.requests = stats.requests.saturating_add(1);
        });
    }

    pub(super) fn count_caller_refused(&self, name: &str) {
        self.update_caller(name, |stats| {
            stats.refused = stats.refused.saturating_add(1);
        });
    }

    pub(in crate::server) fn count_caller_tool_calls(&self, name: &str, calls: u64) {
        self.update_caller(name, |stats| {
            stats.tool_calls = stats.tool_calls.saturating_add(calls);
        });
    }

    pub(super) fn to_json(&self) -> Map<String, Value> {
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
                "perPrefixCap": load(&self.refused_per_prefix),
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
                "expiredTokens": load(&self.auth_expired_tokens),
                "revokedTokens": load(&self.auth_revoked_tokens),
            }),
        );
        body.insert("callers".to_owned(), Value::Object(callers));
        body
    }
}

fn route_label(path: &str) -> String {
    let unknown = || format!("{}/unknown", rest::REST_PREFIX);
    match path {
        rest::HEALTHZ_PATH
        | rest::STARTUPZ_PATH
        | rest::READYZ_PATH
        | rest::METRICS_PATH
        | rest::TOOLS_PATH
        | rest::OPENAPI_PATH
        | rest::CAPABILITIES_PATH
        | rest::SKILL_PATH => path.to_owned(),
        rest::REST_PREFIX => unknown(),
        _ if names_one_tool(path) => rest::TOOL_PATH.to_owned(),
        _ => {
            let name = path
                .strip_prefix(rest::REST_PREFIX)
                .and_then(|tail| tail.strip_prefix('/'));
            match (task_label(path), name) {
                (Some(label), _) => label.to_owned(),
                (None, Some(name)) => {
                    crate::tools::specs::find(name).map_or_else(unknown, |spec| spec.rest_path())
                }
                (None, None) => "mcp".to_owned(),
            }
        }
    }
}

fn task_label(path: &str) -> Option<&'static str> {
    let tail = path.strip_prefix(rest::TASK_PATH.strip_suffix("{taskId}")?)?;
    match tail.split_once('/') {
        None if !tail.is_empty() => Some(rest::TASK_PATH),
        Some((id, "cancel")) if !id.is_empty() => Some(rest::TASK_CANCEL_PATH),
        _ => None,
    }
}

fn names_one_tool(path: &str) -> bool {
    path.strip_prefix(rest::TOOLS_PATH)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

pub(super) async fn track_route(
    State(state): State<HttpState>,
    request: Request,
    next: Next,
) -> Response {
    let route = route_label(full_path(&request));
    let started = Instant::now();
    let response = next.run(request).await;
    state
        .http_metrics
        .record_route(route, response.status(), started.elapsed());
    response
}

pub(super) async fn metrics_handler(State(state): State<HttpState>, request: Request) -> Response {
    if let Some(caller) = request.extensions().get::<Caller>()
        && state.handler.callers.has_rule(caller.name())
    {
        let refused = Error::Refused {
            code: code::CALLER_REFUSED,
            message: format!(
                "the caller {} has an entry in callers.json, and /metrics lists every caller",
                caller.name()
            ),
            remedy: METRICS_POLICY_REMEDY,
        };
        state.handler.callers.note_refusal(&refused);
        return refusal(refused, request_id_of(&request).as_deref(), None);
    }
    let (calls, errors, running) = state.metrics.snapshot();
    let mut body = Map::new();
    body.insert("calls".to_owned(), json!(calls));
    body.insert("errors".to_owned(), json!(errors));
    body.insert("inflight".to_owned(), json!(running));
    body.insert("waitingRequests".to_owned(), json!(state.queue.waiting()));
    body.insert("byTool".to_owned(), json!(state.metrics.per_tool()));
    let (running_tasks, kept_tasks) = state.handler.task_counts();
    body.insert(
        "tasks".to_owned(),
        json!({
            "running": running_tasks,
            "kept": kept_tasks,
            "progressDropped": state.metrics.dropped_progress(),
        }),
    );
    body.extend(state.http_metrics.to_json());
    let view = current_view(&state.credentials, state.clock.now(), false).await;
    if let Some(Value::Object(auth)) = body.get_mut("auth") {
        auth.insert(
            "usableTokens".to_owned(),
            json!(state.credentials.usable_count(view.as_ref())),
        );
        auth.insert("tokenStore".to_owned(), token_store_metrics(view.as_ref()));
    }
    let problem = readiness_problem(&state).await;
    body.insert(
        "readiness".to_owned(),
        json!({ "ready": problem.is_none(), "problem": problem }),
    );
    body.insert(
        "openProblems".to_owned(),
        problem_counts(&open_problems(&state).await),
    );
    let read = current_ledger_read(&state).await;
    body.insert(
        "callerPolicy".to_owned(),
        caller_policy_metrics(&state, read.chain.as_ref()),
    );
    body.insert("ledger".to_owned(), ledger_metrics(&state, read));
    (StatusCode::OK, Json(Value::Object(body))).into_response()
}

fn caller_policy_metrics(state: &HttpState, chain: Option<&ChainUse>) -> Value {
    let now = state.clock.now();
    let policy = &state.handler.callers;
    let Some(health) = policy.health(now) else {
        return Value::Null;
    };
    let context = state.handler.context();
    let settings = &context.settings;
    let numbers: Map<String, Value> = policy
        .callers_with_numbers()
        .into_iter()
        .map(|caller| {
            let numbers = policy.numbers_with_use(settings, &caller, chain, now);
            (caller, json!(numbers))
        })
        .collect();
    json!({
        "reloadFailing": health.is_reload_failing,
        "lastGoodAgeSecs": health.last_good_age.map(|age| age.as_secs()),
        "refusedCalls": health.refused_calls,
        "referenceNumbers": numbers,
    })
}

fn token_store_metrics(view: Option<&StoreView>) -> Value {
    let Some(view) = view else {
        return Value::Null;
    };
    json!({
        "tokens": view.store.tokens().len(),
        "reloadFailing": view.is_reload_failing,
        "storeTokensRefused": view.should_refuse_store_tokens,
        "usableTokens": view.usable_store_tokens,
        "lastGoodAgeSecs": view.last_good_age.map(|age| age.as_secs()),
    })
}

async fn read_ledger(state: &HttpState, budget: Option<u64>) -> LedgerRead {
    let context = state.handler.context();
    let ledger = context.ledger.clone();
    let callers = state.handler.callers.callers_with_numbers();
    let read = tokio::task::spawn_blocking(move || {
        let totals = ledger.totals();
        let chain = ledger.chain_use(&callers).ok();
        let view = ledger.budget_view(budget);
        let reservations = Ledger::inspect_reservations(ledger.path());
        (totals, chain, view, reservations)
    })
    .await;
    let (totals, chain, view, reservations, are_totals_stale) = match read {
        Ok((Ok(totals), chain, view, reservations)) => (
            totals,
            chain,
            view_or_logged(view, state),
            Some(reservations),
            false,
        ),
        Ok((Err(error), chain, view, reservations)) => {
            tracing::warn!(
                %error,
                "the ledger totals could not be read; /metrics shows the in-memory totals"
            );
            (
                context.ledger.snapshot(),
                chain,
                view_or_logged(view, state),
                Some(reservations),
                true,
            )
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "the ledger totals task failed; /metrics shows the in-memory totals"
            );
            (context.ledger.snapshot(), None, None, None, true)
        }
    };
    LedgerRead {
        totals,
        chain,
        view,
        reservations,
        are_totals_stale,
    }
}

async fn current_ledger_read(state: &HttpState) -> LedgerRead {
    let now = state.clock.now();
    let reuse = &state.http_metrics.ledger_reuse;
    if let Some(read) = reuse.recent(now) {
        return read;
    }
    let read = read_ledger(state, budget_of(state)).await;
    reuse.keep(now, &read);
    read
}

fn budget_of(state: &HttpState) -> Option<u64> {
    let context = state.handler.context();
    let settings = &context.settings;
    settings.session_budget_credits().map(crate::Credits::get)
}

fn ledger_metrics(state: &HttpState, read: LedgerRead) -> Value {
    let context = state.handler.context();
    let budget = budget_of(state);
    let LedgerRead {
        totals,
        view,
        chain,
        reservations,
        are_totals_stale,
    } = read;
    let is_stale = are_totals_stale || view.is_none();
    let view = view.unwrap_or_else(|| context.ledger.last_known_budget_view(budget));
    let mut body = Map::new();
    body.insert("healthy".to_owned(), json!(context.ledger.healthy()));
    body.insert("stale".to_owned(), json!(is_stale));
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
    if let (Some(budget), Some(remaining)) = (view.budget, view.remaining) {
        body.insert("budgetCredits".to_owned(), json!(budget));
        body.insert("budgetRemaining".to_owned(), json!(remaining));
        body.insert("budgetHeldHere".to_owned(), json!(view.held_here));
        body.insert("budgetHeldElsewhere".to_owned(), json!(view.held_elsewhere));
    }
    let numbers = settings_numbers(&context.settings, None, chain.as_ref());
    if !numbers.is_empty() {
        body.insert("referenceNumbers".to_owned(), json!(numbers));
    }
    if let Some(reservations) = reservations {
        body.insert(
            "reservations".to_owned(),
            reservation_metrics(&reservations),
        );
    }
    Value::Object(body)
}

fn view_or_logged(view: Result<BudgetView>, state: &HttpState) -> Option<BudgetView> {
    let error = match view {
        Ok(view) => return Some(view),
        Err(error) => error,
    };
    if let Some(suppressed) = state.http_metrics.budget_view_log.0.admit(Instant::now()) {
        tracing::warn!(
            %error,
            suppressed,
            "the other processes' claims could not be read; /metrics shows this process's share and marks the ledger stale"
        );
    }
    None
}

fn reservation_metrics(state: &ReservationState) -> Value {
    let mut body = Map::new();
    body.insert("state".to_owned(), json!(state.as_str()));
    match state {
        ReservationState::Healthy {
            live_claims,
            live_credits,
            expired_claims,
            soonest_expiry_secs,
        } => {
            body.insert("liveClaims".to_owned(), json!(live_claims));
            body.insert("liveCredits".to_owned(), json!(live_credits));
            body.insert("expiredClaims".to_owned(), json!(expired_claims));
            body.insert("soonestExpirySecs".to_owned(), json!(soonest_expiry_secs));
        }
        ReservationState::Repairable { reason, .. } | ReservationState::Damaged { reason, .. } => {
            body.insert("reason".to_owned(), json!(reason));
            body.insert("nextStep".to_owned(), json!(state.next_step()));
        }
        ReservationState::Newer { version, .. } => {
            body.insert(
                "reason".to_owned(),
                json!(format!(
                    "the reservation file was written by a newer ownserp build (claim format {version})"
                )),
            );
            body.insert("nextStep".to_owned(), json!(state.next_step()));
        }
        ReservationState::Absent => {}
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::super::MAX_CONCURRENT_REQUESTS;
    use super::super::test_support::{
        ALPHA, BETA, ManualClock, full_app, get_with, json_of, state,
    };
    use super::*;
    use crate::ledger::CallRecord;
    use crate::scratch_dir::ScratchDir;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::header::AUTHORIZATION;
    use axum::routing::get;
    use std::sync::Arc;
    use tower::ServiceExt;

    const TWO_CALLERS: (&str, &str) = (
        "OWNSERP_BEARER_TOKENS",
        "alpha:alpha-token-0918273645akblcmdneofpgqhr,beta:beta-token-0918273645akblcmdneofpgqhri",
    );

    fn clocked_metrics(scratch: &ScratchDir) -> (Router, ManualClock, Arc<HttpMetrics>) {
        let clock = ManualClock::new();
        let mut state = state(scratch, &[("alpha", ALPHA)]);
        state.clock = clock.clock();
        let http_metrics = Arc::clone(&state.http_metrics);
        let router = Router::new()
            .route("/metrics", get(metrics_handler))
            .with_state(state);
        (router, clock, http_metrics)
    }

    async fn read_metrics(router: &Router) -> Value {
        let response = router
            .clone()
            .oneshot(get_with("/metrics", Some(ALPHA)))
            .await
            .expect("response");
        json_of(response).await
    }

    const NEWER_CLAIM: &[u8] = b"{\"v\":9,\"lane\":\"x\"}\n";

    #[tokio::test]
    async fn ledger_figures_are_reused_for_one_second_while_counters_stay_live() {
        let scratch = ScratchDir::new("metrics-ledger-reuse");
        let (router, clock, http_metrics) = clocked_metrics(&scratch);
        assert_eq!(read_metrics(&router).await["ledger"]["calls"], 0);
        let other =
            Ledger::open(crate::ledger::ledger_file_path(scratch.path())).expect("another handle");
        other
            .append(CallRecord {
                tool: "search".to_owned(),
                credits_estimated: 2,
                status: "ok".to_owned(),
                ..CallRecord::default()
            })
            .expect("append");
        http_metrics.count_auth_failure();
        clock.advance(Duration::from_millis(999));
        let reused = read_metrics(&router).await;
        assert_eq!(reused["ledger"]["calls"], 0, "{reused}");
        assert_eq!(reused["ledger"]["creditsSpent"], 0, "{reused}");
        assert_eq!(reused["auth"]["failures"], 1, "{reused}");
        clock.advance(Duration::from_millis(1));
        let fresh = read_metrics(&router).await;
        assert_eq!(fresh["ledger"]["calls"], 1, "{fresh}");
        assert_eq!(fresh["ledger"]["creditsSpent"], 2, "{fresh}");
    }

    #[tokio::test]
    async fn a_failed_ledger_read_is_read_again_on_the_next_call() {
        let scratch = ScratchDir::new("metrics-ledger-failed-read");
        let (router, _, _) = clocked_metrics(&scratch);
        let board = scratch.path().join("calls.reservations.jsonl");
        std::fs::write(&board, NEWER_CLAIM).expect("a newer claim");
        let failed = read_metrics(&router).await;
        assert_eq!(failed["ledger"]["stale"], true, "{failed}");
        assert_eq!(failed["ledger"]["reservations"]["state"], "newer");
        std::fs::remove_file(&board).expect("repair");
        let healed = read_metrics(&router).await;
        assert_eq!(healed["ledger"]["stale"], false, "{healed}");
        assert_ne!(healed["ledger"]["reservations"]["state"], "newer");
    }

    #[test]
    fn route_labels_stay_bounded() {
        assert_eq!(route_label("/healthz"), "/healthz");
        assert_eq!(route_label("/v1/tools"), "/v1/tools");
        assert_eq!(route_label("/v1/openapi.json"), "/v1/openapi.json");
        assert_eq!(route_label("/v1/search"), "/v1/search");
        assert_eq!(route_label("/v1"), "/v1/unknown");
        assert_eq!(route_label("/v1/no_such_tool"), "/v1/unknown");
        assert_eq!(route_label("/v1/a/b"), "/v1/unknown");
        assert_eq!(route_label("/mcp"), "mcp");
        assert_eq!(route_label("/anything"), "mcp");
        assert_eq!(route_label("/v1x"), "mcp");
        assert_eq!(route_label("/v1/tasks/abc123"), rest::TASK_PATH);
        assert_eq!(route_label("/v1/tasks/def456"), rest::TASK_PATH);
        assert_eq!(
            route_label("/v1/tasks/abc123/cancel"),
            rest::TASK_CANCEL_PATH
        );
        assert_eq!(route_label("/v1/tasks/"), "/v1/unknown");
        assert_eq!(route_label("/v1/tasks//cancel"), "/v1/unknown");
        assert_eq!(route_label("/v1/tasks/abc123/other"), "/v1/unknown");
        assert_eq!(route_label("/v1/tasks/a/b/cancel"), "/v1/unknown");
    }

    #[test]
    fn the_capability_skill_and_single_tool_routes_get_their_own_labels() {
        assert_eq!(route_label("/v1/capabilities"), "/v1/capabilities");
        assert_eq!(route_label("/v1/skill"), "/v1/skill");
        assert_eq!(route_label("/v1/tools/search"), "/v1/tools/{name}");
        assert_eq!(route_label("/v1/tools/no_such_tool"), "/v1/tools/{name}");
        assert_eq!(route_label("/v1/tools/"), "/v1/unknown");
        assert_eq!(route_label("/v1/tools/a/b"), "/v1/unknown");
    }

    #[tokio::test]
    async fn callers_are_counted_by_name_and_mcp_tool_calls_are_seen() {
        let scratch = ScratchDir::new("callers");
        let (router, _) = full_app(&scratch, &[TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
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
        let text = body.to_string();
        assert!(!text.contains(ALPHA), "{text}");
        assert!(!text.contains(BETA), "{text}");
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
        assert!(body["auth"]["tokenStore"].is_null(), "{body}");
        assert_eq!(body["auth"]["usableTokens"], 2, "{body}");
        for member in ["calls", "errors", "inflight", "byTool"] {
            assert!(body.get(member).is_some(), "{member}");
        }
        assert_eq!(body["tasks"]["running"], 0, "{body}");
        assert_eq!(body["tasks"]["kept"], 0, "{body}");
        assert_eq!(body["tasks"]["progressDropped"], 0, "{body}");
        for member in [
            "overCap",
            "perIpCap",
            "perPrefixCap",
            "headerTimeout",
            "unanswered",
            "writeTimeout",
        ] {
            assert!(body["refusedConnections"][member].is_u64(), "{member}");
        }
    }

    #[tokio::test]
    async fn a_token_store_that_cannot_be_read_shows_in_the_auth_metrics() {
        let scratch = ScratchDir::new("metrics-token-store");
        let path = scratch.join("config").join("tokens.json");
        crate::token_store::create_token(&path, "ci", None, 1, &[]).expect("create");
        std::fs::write(&path, "{broken").expect("damage");
        let store = path.display().to_string();
        let static_token = format!("alpha:{ALPHA}");
        let settings = crate::server::test_support::test_settings(
            &scratch,
            &[
                ("OWNSERP_TOKEN_STORE", &store),
                ("OWNSERP_BEARER_TOKENS", &static_token),
            ],
            false,
        );
        let handler = crate::server::OwnserpHandler::new(settings.clone()).expect("handler");
        let router = super::super::build_app(
            handler,
            &settings,
            super::super::Shared::new(MAX_CONCURRENT_REQUESTS),
        );
        let body = json_of(
            router
                .oneshot(get_with("/metrics", Some(ALPHA)))
                .await
                .expect("response"),
        )
        .await;
        let store = &body["auth"]["tokenStore"];
        assert_eq!(store["reloadFailing"], true, "{body}");
        assert_eq!(store["storeTokensRefused"], true, "{body}");
        assert!(store["lastGoodAgeSecs"].is_null(), "{body}");
        assert_eq!(store["tokens"], 0, "{body}");
        assert_eq!(store["usableTokens"], 0, "{body}");
        assert_eq!(body["auth"]["usableTokens"], 1, "{body}");
        assert!(!body.to_string().contains("tokens.json"), "{body}");
    }

    #[tokio::test]
    async fn the_budget_left_is_reported_when_a_budget_is_set() {
        let scratch = ScratchDir::new("budget-left");
        std::fs::write(scratch.profile(), "session_budget_credits = 40\n").expect("profile");
        let (router, _) = full_app(&scratch, &[TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
        let metrics = router
            .oneshot(get_with("/metrics", Some(ALPHA)))
            .await
            .expect("response");
        let body = json_of(metrics).await;
        assert_eq!(body["ledger"]["budgetCredits"], 40);
        assert_eq!(body["ledger"]["budgetRemaining"], 40);
        let number = &body["ledger"]["referenceNumbers"][0];
        assert_eq!(number["name"], "session_budget_credits", "{body}");
        assert_eq!(
            (&number["number"], &number["used"]),
            (&json!(40), &json!(0))
        );
        assert_eq!(body["ledger"]["reservations"]["state"], "absent");
    }

    #[tokio::test]
    async fn the_budget_left_counts_claims_held_by_other_processes() {
        let scratch = ScratchDir::new("budget-left-elsewhere");
        std::fs::write(scratch.profile(), "session_budget_credits = 40\n").expect("profile");
        let (router, _) = full_app(&scratch, &[TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
        let path = crate::ledger::ledger_file_path(scratch.path());
        let other = Ledger::open(&path).expect("another handle");
        let held = other
            .reserve(crate::Credits::new(15))
            .expect("reservation elsewhere");
        let metrics = router
            .oneshot(get_with("/metrics", Some(ALPHA)))
            .await
            .expect("response");
        let body = json_of(metrics).await;
        assert_eq!(body["ledger"]["budgetRemaining"], 25);
        assert_eq!(body["ledger"]["budgetHeldElsewhere"], 15);
        assert_eq!(body["ledger"]["reservations"]["state"], "healthy");
        assert_eq!(body["ledger"]["reservations"]["liveCredits"], 15);
        drop(held);
        drop(other);
    }

    #[test]
    fn a_newer_reservation_file_shows_its_format_and_no_path() {
        let state = ReservationState::Newer {
            version: 9,
            path: std::path::PathBuf::from("/private/ledger/calls.reservations.jsonl"),
        };
        let body = reservation_metrics(&state);
        assert_eq!(body["state"], "newer", "{body}");
        assert!(
            body["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("format 9")),
            "{body}"
        );
        assert!(!body.to_string().contains("/private/ledger"), "{body}");
        assert!(body["nextStep"].is_string(), "{body}");
    }

    #[tokio::test]
    async fn a_damaged_reservation_file_shows_in_the_ledger_metrics() {
        let scratch = ScratchDir::new("metrics-damaged-board");
        let (router, _) = full_app(&scratch, &[TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
        let board = scratch.path().join("calls.reservations.jsonl");
        std::fs::write(&board, b"{not a record}\n").expect("damage");
        let metrics = router
            .oneshot(get_with("/metrics", Some(ALPHA)))
            .await
            .expect("response");
        let body = json_of(metrics).await;
        let reservations = &body["ledger"]["reservations"];
        assert_eq!(reservations["state"], "repairable", "{body}");
        assert_eq!(body["ledger"]["stale"], false, "{body}");
        assert!(
            !body
                .to_string()
                .contains(&scratch.path().display().to_string()),
            "{body}"
        );
        assert!(
            reservations["nextStep"]
                .as_str()
                .is_some_and(|step| step.contains("Nothing to do by hand")),
            "{body}"
        );
    }

    #[tokio::test]
    async fn a_caller_with_a_policy_entry_may_not_read_metrics_and_the_refusal_is_counted() {
        let scratch = ScratchDir::new("metrics-policy");
        crate::caller_policy::write_policy(
            &scratch,
            r#"{"callers": {"alpha": {"tools": ["search"], "callsPerDay": 9}}}"#,
        );
        let store = scratch.join("tokens.json");
        let tokens = format!("alpha:{ALPHA},beta:{BETA}");
        let settings = crate::server::test_support::test_settings(
            &scratch,
            &[
                ("OWNSERP_BEARER_TOKENS", tokens.as_str()),
                ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
            ],
            false,
        );
        let callers = crate::caller_policy::CallerPolicy::load(&settings);
        let handler = crate::server::OwnserpHandler::new(settings.clone())
            .expect("handler")
            .with_callers(callers);
        let router = super::super::build_app(
            handler,
            &settings,
            super::super::Shared::new(MAX_CONCURRENT_REQUESTS),
        );
        let refused = router
            .clone()
            .oneshot(get_with("/metrics", Some(ALPHA)))
            .await
            .expect("response");
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert!(
            refused
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .is_none()
        );
        let problem = json_of(refused).await;
        assert_eq!(problem["code"], "ownserp.caller_refused");
        assert_eq!(problem["isRetryable"], false);
        assert!(!problem.to_string().contains("beta"), "{problem}");
        let allowed = router
            .oneshot(get_with("/metrics", Some(BETA)))
            .await
            .expect("response");
        assert_eq!(allowed.status(), StatusCode::OK);
        let body = json_of(allowed).await;
        let policy = &body["callerPolicy"];
        assert_eq!(policy["refusedCalls"], 1, "{body}");
        assert_eq!(
            policy["referenceNumbers"]["alpha"][0]["name"], "callsPerDay",
            "{body}"
        );
        assert_eq!(policy["referenceNumbers"]["alpha"][0]["number"], 9);
        assert_eq!(policy["referenceNumbers"]["alpha"][0]["used"], 0);
        assert_eq!(policy["reloadFailing"], false, "{body}");
        assert!(policy["lastGoodAgeSecs"].is_u64(), "{body}");
    }

    #[tokio::test]
    async fn the_caller_policy_block_is_null_without_a_policy_source() {
        let scratch = ScratchDir::new("metrics-no-policy");
        let (router, _) = full_app(&scratch, &[TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
        let body = json_of(
            router
                .oneshot(get_with("/metrics", Some(ALPHA)))
                .await
                .expect("response"),
        )
        .await;
        assert_eq!(body.get("callerPolicy"), Some(&Value::Null), "{body}");
    }
}
