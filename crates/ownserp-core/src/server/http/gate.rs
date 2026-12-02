use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::Value;
use tracing::Instrument;

use super::auth::{Caller, client_ip};
use super::{
    HttpState, MAX_BODY_BYTES, SHUTDOWN_GRACE_SECS, full_path, refusal, release_slot, take_slot,
    unix_nanos,
};
use crate::audit::CallIdentity;
use crate::error::{Error, code};
use crate::server::{lock, rest, valid_request_id};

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

fn is_unmetered_path(path: &str) -> bool {
    matches!(path, "/healthz" | "/startupz" | "/readyz" | "/metrics")
}

fn is_mcp_path(path: &str) -> bool {
    !(is_unmetered_path(path) || rest::is_rest_path(path))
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

pub(super) async fn gate_requests(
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

pub(super) async fn assign_request_id(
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

#[cfg(test)]
mod tests {
    use super::super::MAX_CONCURRENT_REQUESTS;
    use super::super::test_support::{KEY_ENV, full_app, get_with, json_of, probe_app, state};
    use super::*;
    use crate::server::test_support::ScratchDir;
    use axum::http::Request as HttpRequest;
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

    #[tokio::test]
    async fn the_request_id_is_echoed_when_valid() {
        let scratch = ScratchDir::new("request-id");
        let router = probe_app(state(&scratch, &[]));
        let response = router
            .clone()
            .oneshot(request_with_id("client-42"))
            .await
            .expect("response");
        assert_eq!(echoed_id(&response), Some("client-42"));
        let replaced = router
            .oneshot(request_with_id("client:42"))
            .await
            .expect("response");
        assert!(
            echoed_id(&replaced).is_some_and(|id| id != "client:42"),
            "an id outside the documented characters is replaced"
        );
    }

    #[tokio::test]
    async fn a_refusal_names_the_request_id_as_its_instance() {
        let scratch = ScratchDir::new("refusal-instance");
        let router = probe_app(state(&scratch, &[("ci", "secret")]));
        let response = router
            .oneshot(request_with_id("client-9"))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let value = json_of(response).await;
        assert_eq!(value["instance"], "client-9");
        assert_eq!(value["status"], 401);
    }

    #[tokio::test]
    async fn probes_and_metrics_skip_the_in_flight_gate() {
        let scratch = ScratchDir::new("gate-probes");
        let (router, _) = full_app(&scratch, &[KEY_ENV], 0);
        for path in ["/healthz", "/startupz", "/readyz", "/metrics"] {
            let response = router
                .clone()
                .oneshot(get_with(path, None))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
        let gated = router
            .oneshot(get_with(rest::TOOLS_PATH, None))
            .await
            .expect("response");
        assert_eq!(gated.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json_of(gated).await["code"], "ownserp.busy");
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
    fn only_paths_outside_the_probes_and_the_rest_routes_reach_mcp() {
        assert!(is_mcp_path("/mcp"));
        assert!(is_mcp_path("/v1x"));
        assert!(!is_mcp_path("/v1"));
        assert!(!is_mcp_path("/v1/search"));
        assert!(!is_mcp_path("/metrics"));
        assert!(!is_mcp_path("/healthz"));
    }
}
