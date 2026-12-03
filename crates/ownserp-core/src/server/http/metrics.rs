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

use super::{HttpState, LogLimiter, full_path, readiness_problem};
use crate::error::Result;
use crate::ledger::{BudgetView, Ledger, ReservationState};
use crate::server::{lock, rest};
use crate::token_store::TokenStatus;

const BUDGET_VIEW_LOG: Duration = Duration::from_secs(60);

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
    OverCap,
    PerIpCap,
}

impl ConnectionRefusal {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::OverCap => "overCap",
            Self::PerIpCap => "perIpCap",
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::OverCap => "this server already holds its limit of open connections",
            Self::PerIpCap => "this address already holds its limit of open connections",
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
    refused_header_timeout: AtomicU64,
    refused_unanswered: AtomicU64,
    write_timeouts: AtomicU64,
    auth_failures: AtomicU64,
    auth_lockouts: AtomicU64,
    auth_locked_refusals: AtomicU64,
    auth_expired_tokens: AtomicU64,
    auth_revoked_tokens: AtomicU64,
    rate_limited: AtomicU64,
    callers: Mutex<BTreeMap<String, CallerStats>>,
    budget_view_log: BudgetViewLog,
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
            ConnectionRefusal::OverCap => &self.refused_over_cap,
            ConnectionRefusal::PerIpCap => &self.refused_per_ip,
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

    pub(super) fn count_rate_limited(&self) {
        self.rate_limited.fetch_add(1, Ordering::Relaxed);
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
        body.insert("rateLimited".to_owned(), json!(load(&self.rate_limited)));
        body.insert("callers".to_owned(), Value::Object(callers));
        body
    }
}

fn route_label(path: &str) -> String {
    let unknown = || format!("{}/unknown", rest::REST_PREFIX);
    match path {
        "/healthz"
        | "/startupz"
        | "/readyz"
        | "/metrics"
        | rest::TOOLS_PATH
        | rest::OPENAPI_PATH => path.to_owned(),
        rest::REST_PREFIX => unknown(),
        _ => match path
            .strip_prefix(rest::REST_PREFIX)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            Some(name) => {
                crate::tools::specs::find(name).map_or_else(unknown, |spec| spec.rest_path())
            }
            None => "mcp".to_owned(),
        },
    }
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

pub(super) async fn metrics_handler(State(state): State<HttpState>) -> Response {
    let (calls, errors, inflight) = state.metrics.snapshot();
    let mut body = Map::new();
    body.insert("calls".to_owned(), json!(calls));
    body.insert("errors".to_owned(), json!(errors));
    body.insert("inflight".to_owned(), json!(inflight));
    body.insert("byTool".to_owned(), json!(state.metrics.per_tool()));
    body.extend(state.http_metrics.to_json());
    if let Some(Value::Object(auth)) = body.get_mut("auth") {
        auth.insert("tokenStore".to_owned(), token_store_metrics(&state));
    }
    let problem = readiness_problem(&state).await;
    body.insert(
        "readiness".to_owned(),
        json!({ "ready": problem.is_none(), "problem": problem }),
    );
    body.insert("ledger".to_owned(), ledger_metrics(&state).await);
    (StatusCode::OK, Json(Value::Object(body))).into_response()
}

fn token_store_metrics(state: &HttpState) -> Value {
    let Some(view) = state.credentials.store_view(state.clock.now()) else {
        return Value::Null;
    };
    json!({
        "tokens": view.store.tokens().len(),
        "reloadFailing": view.reload_failing,
        "storeTokensRefused": view.refuse_store_tokens,
        "lastGoodAgeSecs": view.last_good_age.map(|age| age.as_secs()),
    })
}

async fn ledger_metrics(state: &HttpState) -> Value {
    let context = &state.handler.context;
    let ledger = context.ledger.clone();
    let budget = context.settings.session_budget_credits();
    let read = tokio::task::spawn_blocking(move || {
        let totals = ledger.totals();
        let view = ledger.budget_view(budget);
        let reservations = Ledger::inspect_reservations(ledger.path());
        (totals, view, reservations)
    })
    .await;
    let (totals, view, reservations, totals_stale) = match read {
        Ok((Ok(totals), view, reservations)) => (
            totals,
            view_or_logged(view, state),
            Some(reservations),
            false,
        ),
        Ok((Err(error), view, reservations)) => {
            tracing::warn!(
                %error,
                "the ledger totals could not be read; /metrics shows the in-memory totals"
            );
            (
                context.ledger.snapshot(),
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
            (context.ledger.snapshot(), None, None, true)
        }
    };
    let stale = totals_stale || view.is_none();
    let view = view.unwrap_or_else(|| context.ledger.last_known_budget_view(budget));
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
    if let (Some(budget), Some(remaining)) = (view.budget, view.remaining) {
        body.insert("budgetCredits".to_owned(), json!(budget));
        body.insert("budgetRemaining".to_owned(), json!(remaining));
        body.insert("budgetHeldHere".to_owned(), json!(view.held_here));
        body.insert("budgetHeldElsewhere".to_owned(), json!(view.held_elsewhere));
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
            "the budget could not be read with the other processes' claims; /metrics shows this process's share and marks the ledger stale"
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
        ReservationState::Damaged { reason, .. } => {
            body.insert("reason".to_owned(), json!(reason));
            body.insert("nextStep".to_owned(), json!(state.next_step()));
        }
        ReservationState::Absent => {}
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::super::MAX_CONCURRENT_REQUESTS;
    use super::super::test_support::{ALPHA, BETA, full_app, get_with, json_of};
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::header::AUTHORIZATION;
    use tower::ServiceExt;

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
    }

    #[tokio::test]
    async fn callers_are_counted_by_name_and_mcp_tool_calls_are_seen() {
        let scratch = ScratchDir::new("callers");
        let (router, _) = full_app(
            &scratch,
            &[(
                "OWNSERP_BEARER_TOKENS",
                "alpha:alpha-token-0918273645akblcmdneofpgqhr,beta:beta-token-0918273645akblcmdneofpgqhri",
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
    async fn a_token_store_that_cannot_be_read_shows_in_the_auth_metrics() {
        let scratch = ScratchDir::new("metrics-token-store");
        let path = scratch.join("config").join("tokens.json");
        crate::token_store::create_token(&path, "ci", None, 1, &[]).expect("create");
        std::fs::write(&path, "{broken").expect("damage");
        let store = path.display().to_string();
        let settings = crate::server::test_support::test_settings(
            &scratch,
            &[("OWNSERP_TOKEN_STORE", &store)],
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
                .oneshot(get_with("/metrics", None))
                .await
                .expect("response"),
        )
        .await;
        let store = &body["auth"]["tokenStore"];
        assert_eq!(store["reloadFailing"], true, "{body}");
        assert_eq!(store["storeTokensRefused"], false, "{body}");
        assert!(store["lastGoodAgeSecs"].is_null(), "{body}");
        assert_eq!(store["tokens"], 0, "{body}");
        assert!(!body.to_string().contains("tokens.json"), "{body}");
    }

    #[tokio::test]
    async fn the_budget_left_is_reported_when_a_budget_is_set() {
        let scratch = ScratchDir::new("budget-left");
        let (router, _) = full_app(
            &scratch,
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
        assert_eq!(body["ledger"]["reservations"]["state"], "absent");
    }

    #[tokio::test]
    async fn the_budget_left_counts_claims_held_by_other_processes() {
        let scratch = ScratchDir::new("budget-left-elsewhere");
        let (router, _) = full_app(
            &scratch,
            &[("OWNSERP_SESSION_BUDGET_CREDITS", "40")],
            MAX_CONCURRENT_REQUESTS,
        );
        let path = crate::ledger::ledger_file_path(scratch.path());
        let other = Ledger::open(&path).expect("another handle");
        let held = other.reserve(15, 40).expect("reservation elsewhere");
        let metrics = router
            .oneshot(get_with("/metrics", None))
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

    #[tokio::test]
    async fn a_damaged_reservation_file_shows_in_the_ledger_metrics() {
        let scratch = ScratchDir::new("metrics-damaged-board");
        let (router, _) = full_app(&scratch, &[], MAX_CONCURRENT_REQUESTS);
        let board = scratch.path().join("calls.reservations.jsonl");
        std::fs::write(&board, b"{not a record}\n").expect("damage");
        let metrics = router
            .oneshot(get_with("/metrics", None))
            .await
            .expect("response");
        let body = json_of(metrics).await;
        let reservations = &body["ledger"]["reservations"];
        assert_eq!(reservations["state"], "damaged", "{body}");
        assert_eq!(
            body["ledger"]["stale"], true,
            "an unread budget view marks the ledger figures stale: {body}"
        );
        assert!(
            !body
                .to_string()
                .contains(&scratch.path().display().to_string()),
            "{body}"
        );
        assert!(
            reservations["nextStep"]
                .as_str()
                .is_some_and(|step| step.contains("clear-reservations")),
            "{body}"
        );
    }
}
