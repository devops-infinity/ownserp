use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::Value;
use tracing::Instrument;

use super::auth::{Caller, client_ip};
use super::{
    HttpState, MAX_BODY_BYTES, SHUTDOWN_GRACE_SECS, full_path, is_uuid, mint_request_id, refusal,
    release_slot, take_slot,
};
use crate::audit::CallIdentity;
use crate::error::{Error, code};
use crate::server::{BUSY_REMEDY, rest, rest_arguments};
use crate::sync::lock;

const MAX_LOGGED_CLIENT_ID_CHARS: usize = 128;

pub(super) struct CallerGate {
    held: Mutex<HashMap<String, usize>>,
    per_caller: usize,
}

struct CallerHold {
    gate: Arc<CallerGate>,
    name: String,
}

impl CallerGate {
    pub(super) fn new(max_concurrent_requests: usize) -> Self {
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

#[derive(Debug, Clone)]
struct RequestId(String);

pub(in crate::server) fn request_id_of(request: &Request) -> Option<String> {
    request
        .extensions()
        .get::<RequestId>()
        .map(|id| id.0.clone())
}

fn is_probe_path(path: &str) -> bool {
    matches!(
        path,
        rest::HEALTHZ_PATH | rest::STARTUPZ_PATH | rest::READYZ_PATH
    )
}

pub(super) fn is_mcp_path(path: &str) -> bool {
    !(is_probe_path(path) || path == rest::METRICS_PATH || rest::is_rest_path(path))
}

fn busy(message: &str, instance: Option<&str>) -> Response {
    refusal(
        Error::Refused {
            code: code::BUSY,
            message: message.to_owned(),
            remedy: BUSY_REMEDY,
        },
        instance,
        None,
    )
}

pub(super) async fn gate_requests(
    State(state): State<HttpState>,
    request: Request,
    next: Next,
) -> Response {
    let path = full_path(&request);
    if is_probe_path(path) || path == rest::METRICS_PATH {
        return next.run(request).await;
    }
    let instance = request_id_of(&request);
    hold_slot(&state, request, next, instance.as_deref()).await
}

async fn hold_slot(
    state: &HttpState,
    mut request: Request,
    next: Next,
    instance: Option<&str>,
) -> Response {
    let Ok(_permit) = state.gate.clone().try_acquire_owned() else {
        return busy(
            "too many requests are already in flight on this server",
            instance,
        );
    };
    let _caller_hold = match (&state.caller_gate, request.extensions().get::<Caller>()) {
        (Some(gate), Some(caller)) => match gate.try_enter(caller.name()) {
            Some(hold) => Some(hold),
            None => {
                return busy(
                    "this caller already holds its share of the running requests",
                    instance,
                );
            }
        },
        _ => None,
    };
    let identity = CallIdentity::http()
        .with_caller(request.extensions().get::<Caller>().map(Caller::name))
        .with_request_id(instance);
    request.extensions_mut().insert(identity);
    let backstop = state
        .request_deadline
        .saturating_add(Duration::from_secs(SHUTDOWN_GRACE_SECS));
    match tokio::time::timeout(backstop, next.run(request)).await {
        Ok(response) => response,
        Err(_) => refusal(Error::DeadlineExceeded, instance, None),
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

pub(super) async fn count_mcp_tool_calls(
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
    let bytes = match rest_arguments::read_limited_body(Request::new(body)).await {
        Ok(bytes) => bytes,
        Err(refused) => return refused.respond(instance.as_deref()),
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

pub(super) async fn assign_request_id(mut request: Request, next: Next) -> Response {
    let incoming = request
        .headers()
        .get("x-request-id")
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
    let reused = incoming
        .as_deref()
        .filter(|value| is_uuid(value))
        .map(str::to_ascii_lowercase);
    let id = reused.unwrap_or_else(mint_request_id);
    let span = tracing::info_span!(
        "http_request",
        request_id = %id,
        method = %request.method(),
        path = %request.uri().path(),
        client = tracing::field::Empty,
        caller = tracing::field::Empty,
        client_request_id = tracing::field::Empty,
    );
    if let Some(client) = client_ip(&request) {
        span.record("client", tracing::field::display(client));
    }
    if let Some(given) = incoming.filter(|value| !is_uuid(value)) {
        let logged = crate::text::clean(&given, MAX_LOGGED_CLIENT_ID_CHARS);
        span.record("client_request_id", logged.as_str());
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

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        ALPHA, BETA, KEY_ENV, full_app, get_with, handler_against, json_of, probe, probe_app,
        state, wait_until,
    };
    use super::super::{MAX_CONCURRENT_REQUESTS, Shared, build_app};
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::test_upstream::delayed_search_upstream;
    use axum::http::Request as HttpRequest;
    use axum::http::StatusCode;
    use serde_json::json;
    use tower::ServiceExt;

    fn request_with_id(id: &str) -> HttpRequest<Body> {
        HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .header("x-request-id", id)
            .body(Body::empty())
            .expect("request")
    }

    fn echoed_id(response: &Response) -> Option<&str> {
        response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
    }

    const CLIENT_ID: &str = "0199c1d2-7c3e-7b4a-9f10-5e2d8a4b6c01";

    #[tokio::test]
    async fn only_a_uuid_request_id_is_reused_and_any_other_is_replaced_by_a_uuid_v7() {
        let scratch = ScratchDir::new("request-id");
        let router = probe_app(state(&scratch, &[]));
        let response = router
            .clone()
            .oneshot(request_with_id(CLIENT_ID))
            .await
            .expect("response");
        assert_eq!(echoed_id(&response), Some(CLIENT_ID));
        let upper = CLIENT_ID.to_ascii_uppercase();
        let response = router
            .clone()
            .oneshot(request_with_id(&upper))
            .await
            .expect("response");
        assert_eq!(
            echoed_id(&response),
            Some(CLIENT_ID),
            "a reused id is lowercased"
        );
        for given in [
            "client-42",
            "client:42",
            "0199c1d2-7c3e-7b4a-9f10-5e2d8a4b6c0g",
        ] {
            let replaced = router
                .clone()
                .oneshot(request_with_id(given))
                .await
                .expect("response");
            let minted = echoed_id(&replaced).expect("an id").to_owned();
            assert_ne!(minted, given);
            assert_uuid_v7(&minted);
        }
        let assigned = router.oneshot(probe()).await.expect("response");
        assert_uuid_v7(echoed_id(&assigned).expect("an id"));
    }

    fn assert_uuid_v7(id: &str) {
        assert!(is_uuid(id), "{id}");
        let groups: Vec<&str> = id.split('-').collect();
        assert_eq!(groups.len(), 5, "{id}");
        assert!(groups[2].starts_with('7'), "version 7: {id}");
        assert!(
            groups[3].starts_with(['8', '9', 'a', 'b']),
            "RFC 9562 variant: {id}"
        );
    }

    #[test]
    fn minted_ids_are_distinct_uuid_v7_values_that_sort_by_time() {
        let first = mint_request_id();
        std::thread::sleep(Duration::from_millis(2));
        let second = mint_request_id();
        assert_ne!(first, second);
        assert_uuid_v7(&first);
        assert_uuid_v7(&second);
        assert!(first[..13] <= second[..13], "{first} {second}");
        assert!(!is_uuid("0199c1d27c3e7b4a9f105e2d8a4b6c01"));
        assert!(!is_uuid("0199c1d2-7c3e-7b4a-9f10-5e2d8a4b6c0"));
    }

    #[tokio::test]
    async fn a_refusal_names_the_request_id_as_its_urn_instance() {
        let scratch = ScratchDir::new("refusal-instance");
        let router = probe_app(state(&scratch, &[("ci", "secret")]));
        let response = router
            .oneshot(request_with_id(CLIENT_ID))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let value = json_of(response).await;
        assert_eq!(value["instance"], format!("urn:uuid:{CLIENT_ID}"));
        assert_eq!(value["status"], 401);
    }

    #[tokio::test]
    async fn probes_and_metrics_skip_the_in_flight_gate() {
        let scratch = ScratchDir::new("gate-probes");
        let (router, _) = full_app(&scratch, &[KEY_ENV, TWO_CALLERS], 0);
        for path in ["/healthz", "/startupz", "/readyz", "/metrics"] {
            let response = router
                .clone()
                .oneshot(get_with(path, Some(ALPHA)))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
        let gated = router
            .oneshot(get_with(rest::TOOLS_PATH, Some(ALPHA)))
            .await
            .expect("response");
        assert_eq!(gated.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json_of(gated).await["code"], "ownserp.busy");
    }

    const TWO_CALLERS: (&str, &str) = (
        "OWNSERP_BEARER_TOKENS",
        "alpha:alpha-token-0918273645akblcmdneofpgqhr,beta:beta-token-0918273645akblcmdneofpgqhri",
    );

    #[tokio::test]
    async fn permits_stay_held_while_a_request_runs() {
        let scratch = ScratchDir::new("gate-held");
        let upstream = delayed_search_upstream(Duration::from_secs(2), 200).await;
        let (handler, settings) =
            handler_against(&scratch, &[KEY_ENV, TWO_CALLERS], &upstream.uri());
        let shared = Shared::new(8);
        let router = build_app(handler, &settings, shared.clone());
        let slow = |token: &str, query: usize| {
            let request = HttpRequest::builder()
                .method("POST")
                .uri("/v1/search")
                .header(axum::http::header::HOST, "localhost")
                .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"q": "held {query}"}}"#)))
                .expect("request");
            tokio::spawn(router.clone().oneshot(request))
        };
        let ask = |token: &'static str| router.clone().oneshot(get_with("/v1/tools", Some(token)));
        let mut running: Vec<_> = (0..7).map(|query| slow(ALPHA, query)).collect();
        wait_until(Duration::from_secs(5), || {
            shared.gate.available_permits() == 1
        })
        .await;
        let own = ask(ALPHA).await.expect("response");
        assert_eq!(own.status(), StatusCode::SERVICE_UNAVAILABLE);
        let own = json_of(own).await;
        assert_eq!(own["code"], "ownserp.busy");
        assert!(
            own["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("this caller already holds")),
            "{own}"
        );
        let other = ask(BETA).await.expect("response");
        assert_eq!(other.status(), StatusCode::OK);
        running.push(slow(BETA, 7));
        wait_until(Duration::from_secs(5), || {
            shared.gate.available_permits() == 0
        })
        .await;
        let full = ask(BETA).await.expect("response");
        assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json_of(full).await["code"], "ownserp.busy");
        for call in running {
            let response = call.await.expect("task").expect("response");
            assert_eq!(response.status(), StatusCode::OK);
        }
        assert_eq!(shared.gate.available_permits(), 8);
    }

    #[tokio::test]
    async fn an_oversized_mcp_body_without_a_content_length_is_refused() {
        let scratch = ScratchDir::new("mcp-oversized");
        let (router, _) = full_app(&scratch, &[KEY_ENV, TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
        let request = HttpRequest::builder()
            .method("POST")
            .uri("/mcp")
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {ALPHA}"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(vec![b' '; MAX_BODY_BYTES + 1]))
            .expect("request");
        assert!(
            !request
                .headers()
                .contains_key(axum::http::header::CONTENT_LENGTH)
        );
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body = json_of(response).await;
        assert_eq!(body["code"], "ownserp.bad_request");
        assert_eq!(body["status"], 413, "{body}");
        assert!(
            body["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("larger than 1048576 bytes")),
            "{body}"
        );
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

    #[tokio::test]
    async fn no_number_of_requests_is_refused_and_a_left_over_limit_key_changes_nothing() {
        let scratch = ScratchDir::new("no-request-limit");
        std::fs::write(scratch.profile(), "rate_limit_per_minute = 1\n").expect("profile");
        let (router, _) = full_app(&scratch, &[TWO_CALLERS], MAX_CONCURRENT_REQUESTS);
        for _ in 0..200 {
            let response = router
                .clone()
                .oneshot(get_with("/v1/tools", Some(ALPHA)))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key("ratelimit-limit"));
        }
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
    fn only_paths_outside_the_probes_and_the_rest_routes_reach_mcp() {
        assert!(is_mcp_path("/mcp"));
        assert!(is_mcp_path("/v1x"));
        assert!(!is_mcp_path("/v1"));
        assert!(!is_mcp_path("/v1/search"));
        assert!(!is_mcp_path("/metrics"));
        assert!(!is_mcp_path("/healthz"));
    }
}
