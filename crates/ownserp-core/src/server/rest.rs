use axum::Json;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{OriginalUri, Path, Request, State};
use axum::http::header::{ALLOW, CONTENT_TYPE, LOCATION, RETRY_AFTER, VARY};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rmcp::model::{CallToolResult, Tool};
use serde_json::{Map, Value, json};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

use super::OwnserpHandler;
use super::http::{Caller, HttpState, MAX_BODY_BYTES, request_id_of};
use super::openapi;
use super::rest_arguments::{QUERY_REMEDY, query_arguments, read_arguments, read_limited_body};
use super::rest_negotiation::{MARKDOWN_CONTENT_TYPE, Representation, negotiate, not_acceptable};
use super::rest_problem::{
    problem, problem_document, problem_with_errors, problem_with_status, refused_request,
    request_title, status_of,
};
use super::tasks::{CancelEffect, TaskOutcome, TaskSnapshot, TaskStage};
use crate::APP_NAME;
use crate::audit::{AuditEntry, CallIdentity};
use crate::error::{Error, code};
use crate::tools::args::{
    MAX_BATCH_QUERIES, MAX_IDENTIFIER_CHARS, MAX_QUERY_CHARS, MAX_RESOLVE_LINKS, MAX_RESULT_NUM,
    MAX_URL_CHARS, MIN_RESULT_NUM,
};
use crate::tools::specs::{self, ToolKind, ToolSpec};

pub(super) const REST_PREFIX: &str = "/v1";
pub(super) const TOOLS_PATH: &str = "/v1/tools";
pub(super) const TOOL_PATH: &str = "/v1/tools/{name}";
pub(super) const OPENAPI_PATH: &str = "/v1/openapi.json";
pub(super) const CAPABILITIES_PATH: &str = "/v1/capabilities";
pub(super) const SKILL_PATH: &str = "/v1/skill";
pub(super) const TASK_PATH: &str = "/v1/tasks/{taskId}";
pub(super) const TASK_CANCEL_PATH: &str = "/v1/tasks/{taskId}/cancel";
pub(super) const HEALTHZ_PATH: &str = "/healthz";
pub(super) const STARTUPZ_PATH: &str = "/startupz";
pub(super) const READYZ_PATH: &str = "/readyz";
pub(super) const METRICS_PATH: &str = "/metrics";
pub(super) const MCP_PATH: &str = "/mcp";
const PROBE_PATHS: [&str; 3] = [HEALTHZ_PATH, STARTUPZ_PATH, READYZ_PATH];
// Nesting under the prefix does not match its trailing-slash form, so the outer router names it.
pub(super) const REST_ROOT_SLASH_PATH: &str = "/v1/";
const TOOL_LIST_REMEDY: &str = "GET /v1/tools lists every tool route this server answers.";
const ARGUMENT_REMEDY: &str = "Fix the field that errors names and send the request again; GET /v1/tools/{name} lists each argument, its type, and its bounds.";
const CANCEL_BODY_REMEDY: &str =
    "Send POST /v1/tasks/{taskId}/cancel with no body or with {}; the route takes no arguments.";
const TASK_RETRY_SECS: u64 = 2;

pub(super) const STATUS_TABLE: &[(&str, StatusCode, &str)] = &[
    (code::BAD_REQUEST, StatusCode::BAD_REQUEST, "Bad request"),
    (code::UNAUTHORIZED, StatusCode::UNAUTHORIZED, "Unauthorized"),
    (code::TOOL_DISABLED, StatusCode::FORBIDDEN, "Tool disabled"),
    (
        code::CALLER_REFUSED,
        StatusCode::FORBIDDEN,
        "Caller refused",
    ),
    (
        code::ORIGIN_REFUSED,
        StatusCode::FORBIDDEN,
        "Origin refused",
    ),
    (code::HOST_REFUSED, StatusCode::FORBIDDEN, "Host refused"),
    (code::TOOL_NOT_FOUND, StatusCode::NOT_FOUND, "Not found"),
    (
        code::RUN_ONCE_IN_FLIGHT,
        StatusCode::CONFLICT,
        "Run-once key in flight",
    ),
    (
        code::RUN_ONCE_KEY_REUSED,
        StatusCode::UNPROCESSABLE_ENTITY,
        "Run-once key reused",
    ),
    (
        code::RUN_ONCE_UNKNOWN,
        StatusCode::CONFLICT,
        "Run-once outcome unknown",
    ),
    (
        code::BUDGET_REFUSED,
        StatusCode::TOO_MANY_REQUESTS,
        "Budget refused",
    ),
    (
        code::RATE_LIMITED,
        StatusCode::TOO_MANY_REQUESTS,
        "Rate limited",
    ),
    (
        code::CALLER_RATE_LIMITED,
        StatusCode::TOO_MANY_REQUESTS,
        "Caller rate limited",
    ),
    (
        code::AUTH_RATE_LIMITED,
        StatusCode::TOO_MANY_REQUESTS,
        "Too many failed authentication attempts",
    ),
    (
        code::UPDATE_RATE_LIMITED,
        StatusCode::TOO_MANY_REQUESTS,
        "Update check rate limited",
    ),
    (code::BUSY, StatusCode::SERVICE_UNAVAILABLE, "Server busy"),
    (
        code::SHUTTING_DOWN,
        StatusCode::SERVICE_UNAVAILABLE,
        "Shutting down",
    ),
    (
        code::AUTH_MISSING,
        StatusCode::SERVICE_UNAVAILABLE,
        "API key missing",
    ),
    (
        code::LEDGER_FAULT,
        StatusCode::SERVICE_UNAVAILABLE,
        "Ledger fault",
    ),
    (
        code::LEDGER_BUSY,
        StatusCode::SERVICE_UNAVAILABLE,
        "Ledger busy",
    ),
    (
        code::TOKEN_STORE_UNREADABLE,
        StatusCode::SERVICE_UNAVAILABLE,
        "Token store unreadable",
    ),
    (
        code::CANCELLED,
        StatusCode::SERVICE_UNAVAILABLE,
        "Call cancelled",
    ),
    (
        code::AUTH_FAILED,
        StatusCode::BAD_GATEWAY,
        "Upstream authentication failed",
    ),
    (
        code::CREDITS_EXHAUSTED,
        StatusCode::BAD_GATEWAY,
        "Upstream credits exhausted",
    ),
    (
        code::UPSTREAM_FAILED,
        StatusCode::BAD_GATEWAY,
        "Upstream failed",
    ),
    (
        code::DEADLINE_EXCEEDED,
        StatusCode::GATEWAY_TIMEOUT,
        "Deadline exceeded",
    ),
    (
        code::CONFIG_ERROR,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Configuration error",
    ),
    (
        code::KEYCHAIN_ERROR,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Keychain error",
    ),
    (
        code::INTERNAL_ERROR,
        StatusCode::INTERNAL_SERVER_ERROR,
        "Internal error",
    ),
];

pub(super) fn status_for(code: &str) -> Option<(StatusCode, &'static str)> {
    STATUS_TABLE
        .iter()
        .find(|(known, _, _)| *known == code)
        .map(|(_, status, title)| (*status, *title))
}

pub(super) fn takes_query(name: &str) -> bool {
    specs::find(name)
        .is_some_and(|spec| matches!(spec.kind, ToolKind::Locations | ToolKind::Resolve))
}

pub(super) fn reads_by_get(name: &str) -> bool {
    tool_methods(name).contains(&"GET")
}

fn tool_methods(name: &str) -> &'static [&'static str] {
    const POST_ONLY: &[&str] = &["POST"];
    specs::find(name).map_or(POST_ONLY, ToolSpec::rest_methods)
}

pub(super) fn rest_path(name: &str) -> String {
    specs::find(name).map_or_else(|| format!("{REST_PREFIX}/{name}"), ToolSpec::rest_path)
}

pub(super) fn is_rest_path(path: &str) -> bool {
    path.strip_prefix(REST_PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub(super) fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(single)) => vec![single.as_str()],
        Some(Value::Array(several)) => several.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn nested(path: &'static str) -> &'static str {
    path.strip_prefix(REST_PREFIX).unwrap_or(path)
}

pub(super) fn router() -> Router<HttpState> {
    Router::new()
        .route(nested(TOOLS_PATH), any(list_tools))
        .route(nested(TOOL_PATH), any(describe_tool))
        .route(nested(OPENAPI_PATH), any(openapi_document))
        .route(nested(CAPABILITIES_PATH), any(capabilities))
        .route(nested(SKILL_PATH), any(skill_document))
        .route(nested(TASK_PATH), any(read_task))
        .route(nested(TASK_CANCEL_PATH), any(cancel_task))
        .route("/{tool}", any(dispatch))
        .fallback(no_route)
}

fn bad_request(status: StatusCode, message: String, instance: Option<&str>) -> Response {
    problem_with_status(
        status,
        request_title(status),
        &Error::InvalidArgs(message).to_json(),
        instance,
    )
}

pub(super) fn method_refused(allow: &'static str, instance: Option<&str>) -> Response {
    let mut response = bad_request(
        StatusCode::METHOD_NOT_ALLOWED,
        format!("this route answers {allow} only"),
        instance,
    );
    response
        .headers_mut()
        .insert(ALLOW, HeaderValue::from_static(allow));
    response
}

fn is_read(method: &Method) -> bool {
    method == Method::GET || method == Method::HEAD
}

fn tool_entry(tool: &Tool) -> Value {
    let name = tool.name.as_ref();
    let mut entry = Map::new();
    entry.insert("name".to_owned(), json!(name));
    entry.insert("title".to_owned(), json!(tool.title));
    entry.insert("description".to_owned(), json!(tool.description));
    entry.insert("restPath".to_owned(), json!(rest_path(name)));
    entry.insert("restMethods".to_owned(), json!(tool_methods(name)));
    entry.insert(
        "inputSchema".to_owned(),
        Value::Object(tool.input_schema.as_ref().clone()),
    );
    if let Some(output) = &tool.output_schema {
        entry.insert(
            "outputSchema".to_owned(),
            Value::Object(output.as_ref().clone()),
        );
    }
    if let Some(annotations) = &tool.annotations
        && let Ok(value) = serde_json::to_value(annotations)
    {
        entry.insert("annotations".to_owned(), value);
    }
    Value::Object(entry)
}

async fn list_tools(State(state): State<HttpState>, request: Request) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    let tools: Vec<Value> = state
        .handler
        .tools_for(caller_of(&request))
        .iter()
        .map(tool_entry)
        .collect();
    let count = tools.len();
    (
        StatusCode::OK,
        Json(json!({ "data": tools, "meta": { "count": count } })),
    )
        .into_response()
}

fn caller_of(request: &Request) -> Option<&str> {
    request.extensions().get::<Caller>().map(Caller::name)
}

async fn describe_tool(
    State(state): State<HttpState>,
    name: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    let Ok(Path(name)) = name else {
        return no_route(request).await;
    };
    let caller = caller_of(&request);
    if let Some(tool) = state
        .handler
        .tools_for(caller)
        .iter()
        .find(|tool| tool.name == name.as_str())
    {
        return (StatusCode::OK, Json(tool_entry(tool))).into_response();
    }
    let refusal =
        policy_refusal(&state.handler, caller, &name).unwrap_or_else(|| unknown_tool(&name));
    problem(&refusal.to_json(), request_id_of(&request).as_deref())
}

fn unknown_tool(name: &str) -> Error {
    Error::Refused {
        code: code::TOOL_NOT_FOUND,
        message: format!("no enabled tool is named {}", crate::text::tool_label(name)),
        remedy: TOOL_LIST_REMEDY,
    }
}

fn policy_refusal(handler: &OwnserpHandler, caller: Option<&str>, tool: &str) -> Option<Error> {
    if !handler.tools().iter().any(|known| known.name == tool) {
        return None;
    }
    if let Some(refused) = handler.callers.tool_refusal(caller, tool) {
        return Some(refused);
    }
    let worst = handler.callers.credits_to_hold(caller, tool, None);
    handler
        .callers
        .check_admit(caller, tool, worst, Instant::now())
        .err()
}

async fn openapi_document(State(state): State<HttpState>, request: Request) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    let tools = state.handler.tools_for(caller_of(&request));
    let document = openapi::document(&tools);
    (StatusCode::OK, Json(document)).into_response()
}

async fn capabilities(State(state): State<HttpState>, request: Request) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    let tools = state.handler.tools_for(caller_of(&request));
    let body = capabilities_body(&state, &tools);
    (StatusCode::OK, Json(body)).into_response()
}

fn capabilities_body(state: &HttpState, tools: &[Tool]) -> Value {
    let settings = &state.handler.context.settings;
    let prices: Map<String, Value> = tools
        .iter()
        .filter_map(|tool| specs::find(tool.name.as_ref()))
        .map(|spec| (spec.name.to_owned(), price(spec)))
        .collect();
    json!({
        "name": APP_NAME,
        "prices": prices,
        "limits": {
            "sessionBudgetCredits": settings.session_budget_credits(),
            "perCallCreditCeiling": settings.per_call_credit_ceiling(),
            "rateLimitPerMinute": settings.rate_limit_per_minute(),
            "maxBodyBytes": MAX_BODY_BYTES,
        },
        "argumentBounds": argument_bounds(),
        "auth": { "bearerRequired": true },
        "routes": route_map(tools),
    })
}

fn price(spec: &ToolSpec) -> Value {
    json!({
        "credits": spec.estimated_credits(),
        "free": specs::free(spec),
        "pricing": spec.price(),
    })
}

fn argument_bounds() -> Value {
    json!({
        "num": { "min": 1, "max": MAX_RESULT_NUM, "raisedTo": MIN_RESULT_NUM },
        "q": { "minChars": 1, "maxChars": MAX_QUERY_CHARS },
        "url": { "minChars": 1, "maxChars": MAX_URL_CHARS },
        "identifier": { "minChars": 1, "maxChars": MAX_IDENTIFIER_CHARS },
        "batchQueries": { "min": 1, "max": MAX_BATCH_QUERIES },
        "resolveLinks": { "min": 1, "max": MAX_RESOLVE_LINKS },
    })
}

fn route_map(tools: &[Tool]) -> Vec<Value> {
    const READ: &[&str] = &["GET", "HEAD"];
    let route = |path: &str, methods: &[&str], protected: bool| json!({ "path": path, "methods": methods, "protected": protected });
    let mut routes: Vec<Value> = PROBE_PATHS
        .into_iter()
        .map(|path| route(path, READ, false))
        .collect();
    routes.push(route(METRICS_PATH, READ, true));
    routes.push(route(MCP_PATH, &["POST"], true));
    for path in [
        TOOLS_PATH,
        TOOL_PATH,
        OPENAPI_PATH,
        CAPABILITIES_PATH,
        SKILL_PATH,
    ] {
        routes.push(route(path, READ, true));
    }
    routes.push(route(TASK_PATH, READ, true));
    routes.push(route(TASK_CANCEL_PATH, &["POST"], true));
    for tool in tools {
        let name = tool.name.as_ref();
        routes.push(route(&rest_path(name), tool_methods(name), true));
    }
    routes
}

async fn skill_document(request: Request) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    (
        StatusCode::OK,
        [(CONTENT_TYPE, MARKDOWN_CONTENT_TYPE)],
        crate::skill::skill_markdown(),
    )
        .into_response()
}

async fn read_task(
    State(state): State<HttpState>,
    task_id: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    let instance = request_id_of(&request);
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", instance.as_deref());
    }
    let Ok(Path(task_id)) = task_id else {
        return no_route(request).await;
    };
    let caller = request.extensions().get::<Caller>().cloned();
    match state
        .handler
        .task_snapshot(caller.as_ref().map(Caller::name), &task_id)
        .await
    {
        Ok(snapshot) => {
            let is_working = matches!(snapshot.status, TaskStage::Working);
            task_answer(StatusCode::OK, snapshot, is_working, instance.as_deref())
        }
        Err(error) => task_refusal(&error, instance.as_deref()),
    }
}

async fn cancel_task(
    State(state): State<HttpState>,
    task_id: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    let instance = request_id_of(&request);
    if *request.method() != Method::POST {
        return method_refused("POST", instance.as_deref());
    }
    let Ok(Path(task_id)) = task_id else {
        return no_route(request).await;
    };
    let caller = request.extensions().get::<Caller>().cloned();
    match read_limited_body(request).await {
        Ok(body) if is_empty_cancel_body(&body) => {}
        Ok(_) => {
            return refused_request(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the cancel route takes no arguments; send no body or {}".to_owned(),
                CANCEL_BODY_REMEDY,
                instance.as_deref(),
            );
        }
        Err(refusal) => return refusal.respond(instance.as_deref()),
    }
    match state
        .handler
        .cancel_task_for(caller.as_ref().map(Caller::name), &task_id)
        .await
    {
        Ok((CancelEffect::WasWorking, snapshot)) => {
            let location = format!("{REST_PREFIX}/tasks/{}", snapshot.task_id);
            let mut response =
                task_answer(StatusCode::ACCEPTED, snapshot, true, instance.as_deref());
            if let Ok(location) = HeaderValue::from_str(&location) {
                response.headers_mut().insert(LOCATION, location);
            }
            response
        }
        Ok((CancelEffect::AlreadyEnded, snapshot)) => {
            task_answer(StatusCode::OK, snapshot, false, instance.as_deref())
        }
        Err(error) => task_refusal(&error, instance.as_deref()),
    }
}

fn is_empty_cancel_body(body: &[u8]) -> bool {
    body.iter().all(u8::is_ascii_whitespace)
        || serde_json::from_slice::<Value>(body)
            .is_ok_and(|value| value.as_object().is_some_and(Map::is_empty))
}

fn task_answer(
    status: StatusCode,
    snapshot: TaskSnapshot,
    is_working: bool,
    instance: Option<&str>,
) -> Response {
    let mut response = (status, Json(task_body(snapshot, instance))).into_response();
    if is_working {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(TASK_RETRY_SECS));
    }
    response
}

fn task_body(snapshot: TaskSnapshot, instance: Option<&str>) -> Value {
    let mut body = Map::new();
    body.insert("taskId".to_owned(), json!(snapshot.task_id));
    body.insert("status".to_owned(), json!(snapshot.status.as_str()));
    if let Some(message) = snapshot.status_message {
        body.insert("statusMessage".to_owned(), json!(message));
    }
    body.insert("createdAt".to_owned(), json!(snapshot.created_at));
    body.insert("lastUpdatedAt".to_owned(), json!(snapshot.last_updated_at));
    if let Some(ttl) = snapshot.ttl_ms {
        body.insert("ttlMs".to_owned(), json!(ttl));
    }
    if let Some(interval) = snapshot.poll_interval_ms {
        body.insert("pollIntervalMs".to_owned(), json!(interval));
    }
    match snapshot.outcome {
        Some(TaskOutcome::Result(result)) if result.is_error.unwrap_or(false) => {
            body.insert(
                "error".to_owned(),
                coded_problem(&failure_of(result), instance),
            );
        }
        Some(TaskOutcome::Result(result)) => {
            body.insert("result".to_owned(), success_of(result));
        }
        Some(TaskOutcome::Failed(error)) => {
            body.insert(
                "error".to_owned(),
                coded_problem(&error.to_json(), instance),
            );
        }
        None => {}
    }
    Value::Object(body)
}

fn coded_problem(error: &Value, instance: Option<&str>) -> Value {
    let (status, title) = status_of(error);
    problem_document(status, title, error, instance).0
}

fn task_refusal(error: &Error, instance: Option<&str>) -> Response {
    let body = error.to_json();
    if error.code() == code::BAD_REQUEST {
        return problem_with_status(
            StatusCode::NOT_FOUND,
            request_title(StatusCode::NOT_FOUND),
            &body,
            instance,
        );
    }
    problem(&body, instance)
}

pub(super) async fn no_route(request: Request) -> Response {
    let path = request.extensions().get::<OriginalUri>().map_or_else(
        || request.uri().path().to_owned(),
        |uri| uri.path().to_owned(),
    );
    problem(
        &Error::Refused {
            code: code::TOOL_NOT_FOUND,
            message: format!("no REST route matches {path}"),
            remedy: TOOL_LIST_REMEDY,
        }
        .to_json(),
        request_id_of(&request).as_deref(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgumentSource {
    None,
    Body,
    Query,
}

async fn dispatch(
    State(state): State<HttpState>,
    tool: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    let Ok(Path(tool)) = tool else {
        return no_route(request).await;
    };
    let mut response = answer_tool(&state, &tool, request).await;
    response
        .headers_mut()
        .insert(VARY, HeaderValue::from_static("accept"));
    response
}

async fn answer_tool(state: &HttpState, tool: &str, request: Request) -> Response {
    let started = Instant::now();
    let instance = request_id_of(&request);
    let identity = CallIdentity::rest()
        .with_caller(request.extensions().get::<Caller>().map(Caller::name))
        .with_request_id(instance.as_deref())
        .with_traceparent(
            request
                .headers()
                .get("traceparent")
                .and_then(|value| value.to_str().ok()),
        );
    let is_enabled = state.handler.tools().iter().any(|known| known.name == tool);
    if !is_enabled {
        let call = RestCall {
            tool,
            arguments: None,
            source: ArgumentSource::None,
            representation: Representation::Json,
        };
        return run(state, call, instance.as_deref(), identity).await;
    }
    let by_get = is_read(request.method()) && reads_by_get(tool);
    if *request.method() != Method::POST && !by_get {
        let allow = if reads_by_get(tool) {
            "GET, HEAD, POST"
        } else {
            "POST"
        };
        audit_refusal(&identity, tool, started);
        return method_refused(allow, instance.as_deref());
    }
    let Some(representation) = negotiate(request.headers()) else {
        audit_refusal(&identity, tool, started);
        return not_acceptable(instance.as_deref());
    };
    let caller = request.extensions().get::<Caller>().cloned();
    let (arguments, source) = if by_get {
        let source = if takes_query(tool) {
            ArgumentSource::Query
        } else {
            ArgumentSource::None
        };
        (query_arguments(state, tool, request.uri().query()), source)
    } else {
        (
            read_arguments(request).await.map(Some),
            ArgumentSource::Body,
        )
    };
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(refusal) => {
            audit_refusal(&identity, tool, started);
            return refusal.respond(instance.as_deref());
        }
    };
    if let Some(caller) = &caller {
        state.http_metrics.count_caller_tool_calls(caller.name(), 1);
    }
    let call = RestCall {
        tool,
        arguments,
        source,
        representation,
    };
    run(state, call, instance.as_deref(), identity).await
}

fn audit_refusal(identity: &CallIdentity, tool: &str, started: Instant) {
    crate::audit::record(&AuditEntry {
        identity,
        tool: &crate::text::tool_label(tool),
        arguments: None,
        outcome: code::BAD_REQUEST,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        span_id: None,
    });
}

#[derive(Debug)]
struct RestCall<'a> {
    tool: &'a str,
    arguments: Option<Map<String, Value>>,
    source: ArgumentSource,
    representation: Representation,
}

async fn run(
    state: &HttpState,
    call: RestCall<'_>,
    instance: Option<&str>,
    identity: CallIdentity,
) -> Response {
    let result = state
        .handler
        .invoke_detached(
            identity,
            call.tool.to_owned(),
            call.arguments,
            &CancellationToken::new(),
        )
        .await;
    tool_response(result, instance, call.representation, call.source)
}

fn tool_response(
    result: CallToolResult,
    instance: Option<&str>,
    representation: Representation,
    source: ArgumentSource,
) -> Response {
    if result.is_error.unwrap_or(false) {
        return error_response(failure_of(result), source, instance);
    }
    if let Some(content_type) = representation.text_content_type() {
        return (
            StatusCode::OK,
            [(CONTENT_TYPE, content_type)],
            content_text(&result.content),
        )
            .into_response();
    }
    (StatusCode::OK, Json(success_of(result))).into_response()
}

fn failure_of(result: CallToolResult) -> Value {
    result
        .structured_content
        .filter(Value::is_object)
        .unwrap_or_else(|| Error::Projection(content_text(&result.content)).to_json())
}

fn success_of(result: CallToolResult) -> Value {
    result
        .structured_content
        .unwrap_or_else(|| json!({ "content": result.content }))
}

fn error_response(error: Value, source: ArgumentSource, instance: Option<&str>) -> Response {
    let is_argument_error = error.get("code").and_then(Value::as_str) == Some(code::BAD_REQUEST)
        && error.get("upstreamStatus").is_none();
    if !is_argument_error || source == ArgumentSource::None {
        return problem(&error, instance);
    }
    let detail = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("an argument is invalid")
        .to_owned();
    let pointer = error
        .get("pointer")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut error = error;
    if let Value::Object(members) = &mut error {
        members.insert(
            "remedy".to_owned(),
            json!(if source == ArgumentSource::Body {
                ARGUMENT_REMEDY
            } else {
                QUERY_REMEDY
            }),
        );
    }
    if source == ArgumentSource::Body {
        let entry = json!({ "detail": detail, "pointer": pointer_fragment(&pointer) });
        return problem_with_errors(StatusCode::UNPROCESSABLE_ENTITY, error, entry, instance);
    }
    let mut entry = Map::new();
    entry.insert("detail".to_owned(), json!(detail));
    if let Some(parameter) = first_segment(&pointer) {
        entry.insert("parameter".to_owned(), json!(parameter));
    }
    problem_with_errors(
        StatusCode::BAD_REQUEST,
        error,
        Value::Object(entry),
        instance,
    )
}

fn pointer_fragment(pointer: &str) -> String {
    let mut fragment = String::from("#");
    for byte in pointer.bytes() {
        let is_kept = byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&byte);
        if is_kept {
            fragment.push(char::from(byte));
        } else {
            fragment.push_str(&format!("%{byte:02X}"));
        }
    }
    fragment
}

fn first_segment(pointer: &str) -> Option<String> {
    let segment = pointer.strip_prefix('/')?.split('/').next()?;
    (!segment.is_empty()).then(|| segment.replace("~1", "/").replace("~0", "~"))
}

fn content_text<T: serde::Serialize>(content: &T) -> String {
    serde_json::to_value(content)
        .ok()
        .and_then(|value| {
            value.as_array().map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_LENGTH, RETRY_AFTER};
    use tower::ServiceExt;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::http::BODY_DEADLINE_SECS;
    use super::super::rest_arguments::{BODY_SIZE_REMEDY, BODY_TIMEOUT_REMEDY, JSON_BODY_REMEDY};
    use super::super::rest_problem::{CODE_PREFIX, PROBLEM_CONTENT_TYPE, PROBLEM_TYPE_PREFIX};
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::server::OwnserpHandler;
    use crate::server::test_support::test_settings;

    const TOKEN: &str = "0918273645akblcmdneofpgqhrAKBLCMDNEOFPGQ";
    const NAMED_TOKEN: &str = concat!("rest:", "0918273645akblcmdneofpgqhrAKBLCMDNEOFPGQ");

    fn every_error() -> Vec<Error> {
        vec![
            Error::MissingApiKey { cause: None },
            Error::InvalidArgs(String::new()),
            Error::InvalidField {
                message: String::new(),
                pointer: "/num".to_owned(),
            },
            Error::Upstream {
                status: 400,
                message: String::new(),
            },
            Error::Upstream {
                status: 401,
                message: String::new(),
            },
            Error::Upstream {
                status: 429,
                message: String::new(),
            },
            Error::Upstream {
                status: 500,
                message: String::new(),
            },
            Error::RateLimited {
                message: String::new(),
            },
            Error::CreditsExhausted {
                message: String::new(),
            },
            Error::budget(crate::error::BudgetCause::Spent, ""),
            Error::network("probing", std::io::Error::other("reset")),
            Error::Config(String::new()),
            Error::keychain("reading", std::io::Error::other("locked")),
            Error::Ledger(String::new()),
            Error::LedgerBusy(String::new()),
            Error::Io {
                context: "probing",
                source: std::io::Error::other("disk"),
            },
            crate::error::json("probing")(
                serde_json::from_str::<Value>("{").expect_err("invalid json"),
            ),
            Error::Projection(String::new()),
            Error::UnknownTool {
                name: String::new(),
            },
            Error::ToolDisabled {
                name: String::new(),
                switch: "enable_batch",
            },
            Error::CallerRefused(String::new()),
            Error::CallerRateLimited {
                message: String::new(),
                retry_after_secs: 1,
            },
            Error::Cancelled,
            Error::DeadlineExceeded,
            Error::connect_failed(std::io::Error::other("refused")),
            Error::Busy {
                message: String::new(),
                remedy: "Retry.",
                retry_after_secs: 1,
            },
        ]
    }

    fn sampled(error: &Error) -> bool {
        match error {
            Error::MissingApiKey { .. }
            | Error::InvalidArgs(_)
            | Error::InvalidField { .. }
            | Error::Upstream { .. }
            | Error::RateLimited { .. }
            | Error::CreditsExhausted { .. }
            | Error::BudgetRefused { .. }
            | Error::Network { .. }
            | Error::Config(_)
            | Error::Keychain { .. }
            | Error::Ledger(_)
            | Error::LedgerBusy(_)
            | Error::Io { .. }
            | Error::Json { .. }
            | Error::Projection(_)
            | Error::UnknownTool { .. }
            | Error::ToolDisabled { .. }
            | Error::CallerRefused(_)
            | Error::CallerRateLimited { .. }
            | Error::Cancelled
            | Error::DeadlineExceeded
            | Error::ConnectFailed { .. }
            | Error::Busy { .. } => true,
            Error::Refused { .. } => false,
        }
    }

    #[test]
    fn every_error_code_maps_to_a_status() {
        let mut checked = 0;
        for error in every_error() {
            assert!(sampled(&error));
            let code = error.code();
            assert!(status_for(code).is_some(), "{code} has no HTTP status");
            checked += 1;
        }
        for known in code::ALL {
            assert!(status_for(known).is_some(), "{known} has no HTTP status");
        }
        for (listed, _, _) in STATUS_TABLE {
            assert!(
                code::ALL.contains(listed),
                "{listed} is not in the code registry"
            );
        }
        assert!(checked > 0);
    }

    #[test]
    fn the_status_table_follows_the_contract() {
        let expect = [
            ("ownserp.bad_request", 400),
            ("ownserp.unauthorized", 401),
            ("ownserp.tool_disabled", 403),
            ("ownserp.caller_refused", 403),
            ("ownserp.origin_refused", 403),
            ("ownserp.host_refused", 403),
            ("ownserp.tool_not_found", 404),
            ("ownserp.run_once_in_flight", 409),
            ("ownserp.run_once_key_reused", 422),
            ("ownserp.run_once_unknown", 409),
            ("ownserp.budget_refused", 429),
            ("ownserp.rate_limited", 429),
            ("ownserp.caller_rate_limited", 429),
            ("ownserp.auth_rate_limited", 429),
            ("ownserp.update_rate_limited", 429),
            ("ownserp.busy", 503),
            ("ownserp.shutting_down", 503),
            ("ownserp.auth_missing", 503),
            ("ownserp.ledger_fault", 503),
            ("ownserp.ledger_busy", 503),
            ("ownserp.token_store_unreadable", 503),
            ("ownserp.cancelled", 503),
            ("ownserp.auth_failed", 502),
            ("ownserp.credits_exhausted", 502),
            ("ownserp.upstream_failed", 502),
            ("ownserp.deadline_exceeded", 504),
            ("ownserp.config_error", 500),
            ("ownserp.keychain_error", 500),
            ("ownserp.internal_error", 500),
        ];
        assert_eq!(expect.len(), crate::error::ERROR_CODES.len());
        assert_eq!(STATUS_TABLE.len(), expect.len());
        for (code, status) in expect {
            assert!(crate::error::ERROR_CODES.contains(&code), "{code}");
            assert_eq!(
                status_for(code).map(|(found, _)| found.as_u16()),
                Some(status),
                "{code}"
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        for (code, _, _) in STATUS_TABLE {
            assert!(seen.insert(*code), "{code} is listed twice");
        }
    }

    struct Served {
        router: Router,
        _scratch: ScratchDir,
    }

    fn router_against(label: &str, upstream: &str) -> Served {
        router_with(label, upstream, None)
    }

    fn router_with(
        label: &str,
        upstream: &str,
        deadline_cap: Option<std::time::Duration>,
    ) -> Served {
        served(label, upstream, deadline_cap, "")
    }

    fn served(
        label: &str,
        upstream: &str,
        deadline_cap: Option<std::time::Duration>,
        profile: &str,
    ) -> Served {
        let scratch = ScratchDir::new(label);
        std::fs::write(scratch.profile(), profile).expect("profile");
        let env = [
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BEARER_TOKENS", NAMED_TOKEN),
        ];
        let settings = test_settings(&scratch, &env, false);
        let context =
            crate::tools::ToolContext::with_base_url(settings.clone(), upstream).expect("context");
        let mut handler = OwnserpHandler::new(settings.clone()).expect("handler");
        handler.context = Arc::new(context);
        if let Some(cap) = deadline_cap {
            handler = handler.with_deadline_cap(cap);
        }
        Served {
            router: super::super::http::app(handler, &settings),
            _scratch: scratch,
        }
    }

    async fn assert_problem(response: Response, status: StatusCode, code: &str) -> Value {
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers().get(CONTENT_TYPE),
            Some(&HeaderValue::from_static(PROBLEM_CONTENT_TYPE))
        );
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = json_body(response).await;
        assert_eq!(body["status"], status.as_u16(), "{body}");
        assert_eq!(body["code"], code, "{body}");
        let short = code.strip_prefix(CODE_PREFIX).expect("ownserp code");
        assert_eq!(body["type"], format!("{PROBLEM_TYPE_PREFIX}{short}"));
        assert!(
            body["title"]
                .as_str()
                .is_some_and(|title| !title.is_empty()),
            "{body}"
        );
        for member in ["detail", "message", "remedy"] {
            assert!(body[member].is_string(), "{member}: {body}");
        }
        assert_eq!(
            body["instance"].as_str().map(str::to_owned),
            request_id.map(|id| format!("urn:uuid:{id}")),
            "the instance names the request id"
        );
        body
    }

    fn request(method: &str, uri: &str, body: &str) -> HttpRequest<Body> {
        HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .expect("request")
    }

    async fn json_body(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json body")
    }

    #[tokio::test]
    async fn a_search_answers_with_its_structured_content() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "organic": [
                    {"title": "Apple", "link": "https://www.apple.com", "snippet": "Phones.", "position": 1},
                    {"title": "Apple Inc.", "link": "https://en.wikipedia.org/wiki/Apple_Inc.", "snippet": "A company.", "position": 2}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let Served { router, _scratch } = router_against("search", &server.uri());
        let response = router
            .clone()
            .oneshot(request("POST", "/v1/search", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(
            body.get("results").and_then(Value::as_array).map(Vec::len),
            Some(2),
            "{body}"
        );
        let metrics = router
            .oneshot(request("GET", "/metrics", ""))
            .await
            .expect("response");
        let counts = json_body(metrics).await;
        assert_eq!(counts.pointer("/byTool/search"), Some(&json!(1)));
        assert_eq!(counts.pointer("/callers/rest/toolCalls"), Some(&json!(1)));
        assert_eq!(counts.pointer("/callers/rest/requests"), Some(&json!(2)));
        assert_eq!(
            counts.pointer("/routes/~1v1~1search/requests"),
            Some(&json!(1))
        );
        assert_eq!(counts.pointer("/statusClasses/2xx"), Some(&json!(1)));
    }

    #[tokio::test]
    async fn an_empty_body_counts_as_no_arguments() {
        let Served { router, _scratch } = router_against("empty", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("POST", "/v1/usage", ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_free_read_answers_over_get() {
        let Served { router, _scratch } = router_against("get", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("GET", "/v1/usage", ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_body_that_is_not_an_object_is_a_bad_request() {
        let Served { router, _scratch } = router_against("array", "http://127.0.0.1:9");
        for body in ["[1]", "\"q\"", "{"] {
            let response = router
                .clone()
                .oneshot(request("POST", "/v1/search", body))
                .await
                .expect("response");
            assert_problem(response, StatusCode::BAD_REQUEST, code::BAD_REQUEST).await;
        }
    }

    #[tokio::test]
    async fn a_paid_tool_refuses_get_and_names_the_allowed_method() {
        let Served { router, _scratch } = router_against("method", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("GET", "/v1/search", ""))
            .await
            .expect("response");
        assert_eq!(
            response.headers().get(ALLOW),
            Some(&HeaderValue::from_static("POST"))
        );
        let problem =
            assert_problem(response, StatusCode::METHOD_NOT_ALLOWED, code::BAD_REQUEST).await;
        assert_eq!(problem["title"], "Method not allowed");
    }

    #[tokio::test]
    async fn an_oversized_body_is_a_payload_too_large_problem() {
        let Served { router, _scratch } = router_against("too-large", "http://127.0.0.1:9");
        let mut oversized = request("POST", "/v1/search", "{}");
        oversized.headers_mut().insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&(MAX_BODY_BYTES + 1).to_string()).expect("length"),
        );
        let response = router.oneshot(oversized).await.expect("response");
        let problem =
            assert_problem(response, StatusCode::PAYLOAD_TOO_LARGE, code::BAD_REQUEST).await;
        assert_eq!(problem["title"], "Payload too large");
    }

    #[tokio::test]
    async fn a_call_past_its_deadline_is_a_gateway_timeout_that_warns_about_billing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"organic": []}))
                    .set_delay(std::time::Duration::from_secs(30)),
            )
            .mount(&server)
            .await;
        let Served { router, _scratch } = router_with(
            "deadline",
            &server.uri(),
            Some(std::time::Duration::from_millis(100)),
        );
        let response = router
            .oneshot(request("POST", "/v1/search", r#"{"q": "slow"}"#))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        let problem = json_body(response).await;
        assert_eq!(problem["code"], "ownserp.deadline_exceeded");
        assert!(
            problem["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("billed")),
            "{problem}"
        );
    }

    #[tokio::test]
    async fn a_keyed_call_keeps_running_after_a_hang_up_and_its_retry_replays() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"organic": []}))
                    .set_delay(std::time::Duration::from_millis(500)),
            )
            .mount(&server)
            .await;
        let Served { router, _scratch } = router_against("keyed-hang-up", &server.uri());
        let body = r#"{"q": "hang up", "runOnceKey": "rest-hang-up-0001"}"#;
        let mut first = Box::pin(router.clone().oneshot(request("POST", "/v1/search", body)));
        tokio::select! {
            answered = &mut first => panic!("the first call must still run: {answered:?}"),
            () = crate::server::tests::upstream_received(&server, 1) => {}
        }
        drop(first);
        let waiting_since = Instant::now();
        let replay = loop {
            let response = router
                .clone()
                .oneshot(request("POST", "/v1/search", body))
                .await
                .expect("response");
            if response.status() != StatusCode::CONFLICT {
                break response;
            }
            assert!(
                waiting_since.elapsed() < std::time::Duration::from_secs(5),
                "the first call never settled"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        assert_eq!(replay.status(), StatusCode::OK);
        let answer = json_body(replay).await;
        let notes = answer["notes"].as_array().expect("notes");
        assert!(
            notes.iter().any(|note| note["code"] == "replayed"),
            "{answer}"
        );
        assert_eq!(
            server.received_requests().await.map(|seen| seen.len()),
            Some(1)
        );
    }

    #[tokio::test]
    async fn an_unknown_route_under_v1_is_a_not_found_problem() {
        let Served { router, _scratch } = router_against("nested", "http://127.0.0.1:9");
        for method in ["GET", "POST"] {
            for uri in ["/v1", "/v1/", "/v1/nope", "/v1/a/b"] {
                let response = router
                    .clone()
                    .oneshot(request(method, uri, "{}"))
                    .await
                    .expect("response");
                assert_problem(response, StatusCode::NOT_FOUND, code::TOOL_NOT_FOUND).await;
            }
        }
    }

    #[tokio::test]
    async fn a_disabled_tool_is_a_forbidden_problem() {
        let Served { router, _scratch } = router_against("disabled", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("POST", "/v1/batch", "{}"))
            .await
            .expect("response");
        let problem = assert_problem(response, StatusCode::FORBIDDEN, code::TOOL_DISABLED).await;
        assert!(problem.to_string().contains("enable_batch"), "{problem}");
    }

    #[tokio::test]
    async fn the_tool_list_names_every_enabled_tool() {
        let Served { router, _scratch } = router_against("list", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("GET", TOOLS_PATH, ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        let tools = body["data"].as_array().expect("tools");
        assert_eq!(tools.len(), specs::SPECS.len() - 1, "every tool but batch");
        assert_eq!(body["meta"]["count"], json!(tools.len()));
        assert!(body.get("tools").is_none(), "{body}");
        for tool in tools {
            let name = tool["name"].as_str().expect("name");
            assert_eq!(tool["restPath"], format!("{REST_PREFIX}/{name}"));
            assert!(tool["inputSchema"].is_object(), "{name}");
            assert!(tool["annotations"].is_object(), "{name}");
        }
        let search = tools
            .iter()
            .find(|tool| tool["name"] == "search")
            .expect("search");
        assert_eq!(search["restPath"], "/v1/search");
        assert!(search["outputSchema"].is_object());
        assert!(!tools.iter().any(|tool| tool["name"] == "batch"));
    }

    #[tokio::test]
    async fn the_openapi_route_documents_every_enabled_tool() {
        let Served { router, _scratch } = router_against("openapi-route", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("GET", OPENAPI_PATH, ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let document = json_body(response).await;
        assert!(
            document["openapi"]
                .as_str()
                .is_some_and(|version| version.starts_with("3.1"))
        );
        let paths = document["paths"].as_object().expect("paths");
        for spec in specs::SPECS {
            let path = spec.rest_path();
            if spec.name == "batch" {
                assert!(!paths.contains_key(&path), "batch is disabled");
            } else {
                assert!(paths[&path]["post"].is_object(), "{path} has no POST");
            }
        }
        assert!(paths[TOOLS_PATH]["get"].is_object());
        assert!(paths[OPENAPI_PATH]["get"].is_object());
        assert!(paths["/v1/status"]["get"].is_object());
        assert!(paths["/v1/usage"]["get"].is_object());
        assert_eq!(
            document["components"]["securitySchemes"]["bearerAuth"]["scheme"],
            "bearer"
        );
    }

    fn request_with(
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> HttpRequest<Body> {
        let mut builder = HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::from(body.to_owned())).expect("request")
    }

    fn header_text(response: &Response, name: axum::http::HeaderName) -> Option<String> {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    async fn text_body(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("body");
        String::from_utf8(bytes.to_vec()).expect("utf-8 body")
    }

    async fn search_upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "organic": [
                    {"title": "Apple", "link": "https://www.apple.com", "snippet": "Phones.", "position": 1},
                    {"title": "Apple Inc.", "link": "https://en.wikipedia.org/wiki/Apple_Inc.", "snippet": "A company.", "position": 2}
                ]
            })))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn capabilities_name_a_price_per_enabled_tool_and_the_limits_but_no_version() {
        let Served { router, _scratch } = served(
            "capabilities",
            "http://127.0.0.1:9",
            None,
            "session_budget_credits = 500\nper_call_credit_ceiling = 20\nrate_limit_per_minute = 120\n",
        );
        let response = router
            .oneshot(request("GET", CAPABILITIES_PATH, ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert!(body.get("version").is_none(), "{body}");
        assert_eq!(body["name"], APP_NAME);
        let prices = body["prices"].as_object().expect("prices");
        assert_eq!(prices.len(), specs::SPECS.len() - 1, "every tool but batch");
        for spec in specs::SPECS
            .iter()
            .filter(|spec| spec.name != specs::BATCH_TOOL)
        {
            assert_eq!(
                prices[spec.name]["credits"],
                serde_json::json!(spec.estimated_credits()),
                "{}",
                spec.name
            );
            assert!(prices[spec.name]["pricing"].is_string(), "{}", spec.name);
        }
        assert_eq!(prices["search"]["credits"], 1);
        assert_eq!(prices["maps"]["credits"], 3);
        assert!(
            prices["research"]["credits"].is_null(),
            "research has no single price"
        );
        assert_eq!(prices["locations"]["credits"], 0);
        assert_eq!(prices["locations"]["free"], true);
        let limits = &body["limits"];
        assert_eq!(limits["sessionBudgetCredits"], 500);
        assert_eq!(limits["perCallCreditCeiling"], 20);
        assert_eq!(limits["rateLimitPerMinute"], 120);
        assert_eq!(body["argumentBounds"]["num"]["min"], 1);
        assert_eq!(body["argumentBounds"]["num"]["max"], 100);
        assert_eq!(body["argumentBounds"]["resolveLinks"]["max"], 100);
        assert_eq!(body["auth"]["bearerRequired"], true);
        let routes = body["routes"].as_array().expect("routes");
        let route = |path: &str| {
            routes
                .iter()
                .find(|route| route["path"] == path)
                .cloned()
                .unwrap_or_else(|| panic!("{path} is not in the route map"))
        };
        assert_eq!(route("/healthz")["protected"], false);
        assert_eq!(route("/v1/search")["methods"], json!(["POST"]));
        assert_eq!(route("/v1/locations")["methods"], json!(["GET", "POST"]));
        assert_eq!(route(TASK_PATH)["methods"], json!(["GET", "HEAD"]));
        assert_eq!(route(TASK_CANCEL_PATH)["methods"], json!(["POST"]));
        for path in [
            CAPABILITIES_PATH,
            SKILL_PATH,
            TOOL_PATH,
            TASK_PATH,
            TASK_CANCEL_PATH,
            MCP_PATH,
            METRICS_PATH,
        ] {
            assert_eq!(route(path)["protected"], true, "{path}");
        }
    }

    #[tokio::test]
    async fn one_tool_route_answers_the_entry_the_tool_list_builds() {
        let Served { router, _scratch } = router_against("describe", "http://127.0.0.1:9");
        let listed = router
            .clone()
            .oneshot(request("GET", TOOLS_PATH, ""))
            .await
            .expect("response");
        let listed = json_body(listed).await;
        let search = listed["data"]
            .as_array()
            .expect("tools")
            .iter()
            .find(|tool| tool["name"] == "search")
            .cloned()
            .expect("search");
        let single = router
            .clone()
            .oneshot(request("GET", "/v1/tools/search", ""))
            .await
            .expect("response");
        assert_eq!(single.status(), StatusCode::OK);
        assert_eq!(json_body(single).await, search);
        let written = router
            .oneshot(request("POST", "/v1/tools/search", "{}"))
            .await
            .expect("response");
        assert_problem(written, StatusCode::METHOD_NOT_ALLOWED, code::BAD_REQUEST).await;
    }

    #[tokio::test]
    async fn an_unknown_or_disabled_tool_name_is_a_not_found_problem() {
        let Served { router, _scratch } = router_against("describe-missing", "http://127.0.0.1:9");
        for name in ["nope", "batch"] {
            let response = router
                .clone()
                .oneshot(request("GET", &format!("{TOOLS_PATH}/{name}"), ""))
                .await
                .expect("response");
            let problem =
                assert_problem(response, StatusCode::NOT_FOUND, code::TOOL_NOT_FOUND).await;
            assert!(
                problem["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains(name)),
                "{problem}"
            );
        }
    }

    #[tokio::test]
    async fn a_rate_limited_problem_waits_as_long_as_its_retry_call() {
        let server = MockServer::start().await;
        let limited = ResponseTemplate::new(429).set_body_json(json!({"message": "slow down"}));
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(limited)
            .mount(&server)
            .await;
        let Served { router, _scratch } = router_against("rate-limited-wait", &server.uri());
        let response = router
            .oneshot(request("POST", "/v1/search", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        let header = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let problem =
            assert_problem(response, StatusCode::TOO_MANY_REQUESTS, code::RATE_LIMITED).await;
        assert_eq!(
            header,
            problem["nextCalls"][0]["afterSecs"].as_u64(),
            "{problem}"
        );
        assert_eq!(header, problem["retryAfterSecs"].as_u64(), "{problem}");
        assert_eq!(header, Some(60), "{problem}");
    }

    #[tokio::test]
    async fn a_text_accept_answers_the_summary_with_that_content_type() {
        let server = search_upstream().await;
        let Served { router, _scratch } = router_against("accept-text", &server.uri());
        for (accept, content_type, query) in [
            ("text/plain", "text/plain; charset=utf-8", "apple"),
            (
                "text/markdown, application/json;q=0.5",
                "text/markdown; charset=utf-8",
                "apple pie",
            ),
        ] {
            let body = json!({ "q": query }).to_string();
            let response = router
                .clone()
                .oneshot(request_with(
                    "POST",
                    "/v1/search",
                    &[("content-type", "application/json"), ("accept", accept)],
                    &body,
                ))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{accept}");
            assert_eq!(
                header_text(&response, CONTENT_TYPE).as_deref(),
                Some(content_type)
            );
            assert_eq!(header_text(&response, VARY).as_deref(), Some("accept"));
            let text = text_body(response).await;
            assert!(text.starts_with("2 results;"), "{text}");
            assert!(text.contains("top: Apple"), "{text}");
        }
        let structured = router
            .oneshot(request("POST", "/v1/search", r#"{"q": "apple tart"}"#))
            .await
            .expect("response");
        assert_eq!(
            header_text(&structured, CONTENT_TYPE).as_deref(),
            Some("application/json")
        );
        assert_eq!(header_text(&structured, VARY).as_deref(), Some("accept"));
        assert!(json_body(structured).await["results"].is_array());
    }

    #[tokio::test]
    async fn an_accept_header_with_no_type_this_route_sends_is_not_acceptable() {
        let server = MockServer::start().await;
        let Served { router, _scratch } = router_against("accept-none", &server.uri());
        for accept in ["image/png", "application/json;q=0, text/*;q=0"] {
            let response = router
                .clone()
                .oneshot(request_with(
                    "POST",
                    "/v1/search",
                    &[("content-type", "application/json"), ("accept", accept)],
                    r#"{"q": "apple"}"#,
                ))
                .await
                .expect("response");
            assert_eq!(header_text(&response, VARY).as_deref(), Some("accept"));
            let problem =
                assert_problem(response, StatusCode::NOT_ACCEPTABLE, code::BAD_REQUEST).await;
            assert_eq!(problem["title"], "Not acceptable");
            assert!(
                problem["remedy"]
                    .as_str()
                    .is_some_and(|remedy| remedy.contains("text/markdown")),
                "{problem}"
            );
        }
        let sent = server.received_requests().await.unwrap_or_default();
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[tokio::test]
    async fn a_body_that_is_not_uncompressed_json_is_an_unsupported_media_type() {
        let server = MockServer::start().await;
        let Served { router, _scratch } = router_against("media-type", &server.uri());
        let search = r#"{"q": "apple"}"#;
        for content_type in [Some("text/plain"), None] {
            let headers: Vec<(&str, &str)> = content_type
                .map(|value| ("content-type", value))
                .into_iter()
                .collect();
            let response = router
                .clone()
                .oneshot(request_with("POST", "/v1/search", &headers, search))
                .await
                .expect("response");
            let problem = assert_problem(
                response,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                code::BAD_REQUEST,
            )
            .await;
            assert_eq!(problem["title"], "Unsupported media type");
            assert!(
                problem["remedy"]
                    .as_str()
                    .is_some_and(|remedy| remedy.contains("application/json")),
                "{problem}"
            );
        }
        let compressed = router
            .clone()
            .oneshot(request_with(
                "POST",
                "/v1/search",
                &[
                    ("content-type", "application/json"),
                    ("content-encoding", "gzip"),
                ],
                search,
            ))
            .await
            .expect("response");
        assert_eq!(
            header_text(&compressed, ACCEPT_ENCODING).as_deref(),
            Some("identity")
        );
        let problem = assert_problem(
            compressed,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            code::BAD_REQUEST,
        )
        .await;
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("Content-Encoding")),
            "{problem}"
        );
        let plain_headers: &[(&str, &str)] = &[
            ("content-type", "application/json; charset=utf-8"),
            ("content-encoding", "identity"),
        ];
        let no_headers: &[(&str, &str)] = &[];
        for (headers, body) in [(no_headers, ""), (plain_headers, "{}")] {
            let response = router
                .clone()
                .oneshot(request_with("POST", "/v1/usage", headers, body))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK, "{headers:?}");
        }
        let sent = server.received_requests().await.unwrap_or_default();
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[tokio::test]
    async fn a_free_lookup_reads_its_arguments_from_the_query() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/locations"))
            .and(query_param("q", "Dhaka"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "name": "Dhaka, Bangladesh",
                "canonicalName": "Dhaka,Bangladesh",
                "googleId": "ChIJL6wWn9nKVTcR",
                "countryCode": "BD",
                "targetType": "City"
            }])))
            .expect(1)
            .mount(&server)
            .await;
        let Served { router, _scratch } = router_against("query", &server.uri());
        let response = router
            .clone()
            .oneshot(request("GET", "/v1/locations?q=Dhaka", ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(
            body.pointer("/results/0/canonicalName")
                .and_then(Value::as_str),
            Some("Dhaka,Bangladesh"),
            "{body}"
        );
        for uri in ["/v1/locations?q=a&q=b", "/v1/locations?q=a&limit=many"] {
            let refused = router
                .clone()
                .oneshot(request("GET", uri, ""))
                .await
                .expect("response");
            assert_problem(refused, StatusCode::BAD_REQUEST, code::BAD_REQUEST).await;
        }
        let paid = router
            .oneshot(request("GET", "/v1/search?q=apple", ""))
            .await
            .expect("response");
        assert_eq!(paid.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn the_skill_route_serves_the_markdown_behind_the_token() {
        let Served { router, _scratch } = router_against("skill", "http://127.0.0.1:9");
        let response = router
            .clone()
            .oneshot(request("GET", SKILL_PATH, ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            header_text(&response, CONTENT_TYPE).as_deref(),
            Some("text/markdown; charset=utf-8")
        );
        assert_eq!(text_body(response).await, crate::skill::skill_markdown());
        let anonymous = HttpRequest::builder()
            .uri(SKILL_PATH)
            .header(axum::http::header::HOST, "localhost")
            .body(Body::empty())
            .expect("request");
        let refused = router.oneshot(anonymous).await.expect("response");
        assert_problem(refused, StatusCode::UNAUTHORIZED, code::UNAUTHORIZED).await;
    }

    #[tokio::test]
    async fn the_openapi_document_always_requires_the_bearer_token() {
        let Served { router, _scratch } = router_against("openapi-auth", "http://127.0.0.1:9");
        let response = router
            .oneshot(request("GET", OPENAPI_PATH, ""))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await["security"],
            json!([{ "bearerAuth": [] }])
        );
    }

    const SEARCHER_TOKEN: &str = "7q2w9e4r1t8y3u6i0o5pzxcvbnmlkjhgf";

    fn served_with_policy(label: &str, upstream: &str, policy: &str) -> Served {
        served_with_handler(label, upstream, policy).0
    }

    fn served_with_handler(label: &str, upstream: &str, policy: &str) -> (Served, OwnserpHandler) {
        let scratch = ScratchDir::new(label);
        crate::caller_policy::write_policy(&scratch, policy);
        let store = scratch.join("tokens.json");
        let tokens = format!("{NAMED_TOKEN},searcher:{SEARCHER_TOKEN}");
        let env = [
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BEARER_TOKENS", tokens.as_str()),
            ("OWNSERP_TOKEN_STORE", store.to_str().expect("utf-8 path")),
        ];
        let settings = test_settings(&scratch, &env, false);
        let context =
            crate::tools::ToolContext::with_base_url(settings.clone(), upstream).expect("context");
        let callers =
            crate::caller_policy::CallerPolicy::load(&settings).expect("the caller policy loads");
        let mut handler = OwnserpHandler::new(settings.clone())
            .expect("handler")
            .with_callers(callers);
        handler.context = Arc::new(context);
        let served = Served {
            router: super::super::http::app(handler.clone(), &settings),
            _scratch: scratch,
        };
        (served, handler)
    }

    fn as_searcher(method: &str, uri: &str, body: &str) -> HttpRequest<Body> {
        HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header(axum::http::header::HOST, "localhost")
            .header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {SEARCHER_TOKEN}"),
            )
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(Body::from(body.to_owned()))
            .expect("request")
    }

    fn listed_names(tools: &Value) -> Vec<String> {
        tools
            .as_array()
            .expect("a tool array")
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect()
    }

    #[tokio::test]
    async fn a_caller_limited_to_search_sees_only_search_and_is_refused_other_tools() {
        let Served { router, _scratch } = served_with_policy(
            "caller-search-only",
            "http://127.0.0.1:9",
            r#"{"callers": {"searcher": {"tools": ["search"]}}}"#,
        );
        let listed = router
            .clone()
            .oneshot(as_searcher("GET", TOOLS_PATH, ""))
            .await
            .expect("response");
        assert_eq!(listed.status(), StatusCode::OK);
        assert_eq!(listed_names(&json_body(listed).await["data"]), ["search"]);
        let unlimited = router
            .clone()
            .oneshot(request("GET", TOOLS_PATH, ""))
            .await
            .expect("response");
        let everything = listed_names(&json_body(unlimited).await["data"]);
        assert!(
            everything.iter().any(|name| name == "news"),
            "{everything:?}"
        );
        let mcp_list = router
            .clone()
            .oneshot(as_searcher(
                "POST",
                MCP_PATH,
                r#"{"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}"#,
            ))
            .await
            .expect("response");
        assert_eq!(mcp_list.status(), StatusCode::OK);
        let answer = json_body(mcp_list).await;
        assert_eq!(
            listed_names(&answer["result"]["tools"]),
            ["search"],
            "{answer}"
        );
        let hidden = router
            .clone()
            .oneshot(as_searcher("GET", "/v1/tools/news", ""))
            .await
            .expect("response");
        assert_problem(hidden, StatusCode::FORBIDDEN, code::CALLER_REFUSED).await;
        let shown = router
            .clone()
            .oneshot(as_searcher("GET", "/v1/tools/search", ""))
            .await
            .expect("response");
        assert_eq!(shown.status(), StatusCode::OK);
        let capabilities = router
            .clone()
            .oneshot(as_searcher("GET", CAPABILITIES_PATH, ""))
            .await
            .expect("response");
        let body = json_body(capabilities).await;
        let priced: Vec<&String> = body["prices"].as_object().expect("prices").keys().collect();
        assert_eq!(priced, ["search"], "{body}");
        let document = router
            .clone()
            .oneshot(as_searcher("GET", OPENAPI_PATH, ""))
            .await
            .expect("response");
        let paths = json_body(document).await["paths"].clone();
        assert!(paths.get("/v1/search").is_some(), "{paths}");
        assert!(paths.get("/v1/news").is_none(), "{paths}");
        let refused = router
            .oneshot(as_searcher("POST", "/v1/news", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        let problem = assert_problem(refused, StatusCode::FORBIDDEN, code::CALLER_REFUSED).await;
        assert!(problem.get("retryAfterSecs").is_none(), "{problem}");
    }

    #[tokio::test]
    async fn a_caller_past_calls_per_minute_gets_429_with_retry_after() {
        let Served { router, _scratch } = served_with_policy(
            "caller-minute",
            "http://127.0.0.1:9",
            r#"{"callers": {"searcher": {"callsPerMinute": 1}}}"#,
        );
        let first = router
            .clone()
            .oneshot(as_searcher("POST", "/v1/usage", "{}"))
            .await
            .expect("response");
        assert_eq!(first.status(), StatusCode::OK);
        let second = router
            .clone()
            .oneshot(as_searcher("POST", "/v1/usage", "{}"))
            .await
            .expect("response");
        assert!(second.headers().get(RETRY_AFTER).is_some());
        let problem = assert_problem(
            second,
            StatusCode::TOO_MANY_REQUESTS,
            code::CALLER_RATE_LIMITED,
        )
        .await;
        assert!(
            problem["retryAfterSecs"]
                .as_u64()
                .is_some_and(|secs| (1..=60).contains(&secs)),
            "{problem}"
        );
        assert!(
            problem["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("in memory"))
        );
        let other = router
            .oneshot(request("POST", "/v1/usage", "{}"))
            .await
            .expect("response");
        assert_eq!(
            other.status(),
            StatusCode::OK,
            "another caller has its own window"
        );
    }

    #[tokio::test]
    async fn a_caller_past_credits_per_day_gets_429_with_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "organic": [
                    {"title": "Apple", "link": "https://www.apple.com", "snippet": "Phones.", "position": 1}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let Served { router, _scratch } = served_with_policy(
            "caller-credits",
            &server.uri(),
            r#"{"callers": {"searcher": {"creditsPerDay": 1}}}"#,
        );
        let first = router
            .clone()
            .oneshot(as_searcher("POST", "/v1/search", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        assert_eq!(first.status(), StatusCode::OK);
        let body = json_body(first).await;
        assert_eq!(body["cost"]["credits"], 1, "{body}");
        let second = router
            .oneshot(as_searcher("POST", "/v1/search", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        let problem = assert_problem(
            second,
            StatusCode::TOO_MANY_REQUESTS,
            code::CALLER_RATE_LIMITED,
        )
        .await;
        assert!(
            problem["retryAfterSecs"]
                .as_u64()
                .is_some_and(|secs| secs > 60),
            "{problem}"
        );
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("creditsPerDay 1")),
            "{problem}"
        );
    }

    #[tokio::test]
    async fn a_billed_failure_counts_its_estimate_against_credits_per_day() {
        let server = MockServer::start().await;
        let gateway = ResponseTemplate::new(502).set_body_json(json!({"message": "bad gateway"}));
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(gateway)
            .expect(1)
            .mount(&server)
            .await;
        let Served { router, _scratch } = served_with_policy(
            "caller-billed-failure",
            &server.uri(),
            r#"{"callers": {"searcher": {"creditsPerDay": 1}}}"#,
        );
        let failed = router
            .clone()
            .oneshot(as_searcher("POST", "/v1/search", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        assert_problem(failed, StatusCode::BAD_GATEWAY, code::UPSTREAM_FAILED).await;
        let second = router
            .oneshot(as_searcher("POST", "/v1/search", r#"{"q": "apple"}"#))
            .await
            .expect("response");
        let problem = assert_problem(
            second,
            StatusCode::TOO_MANY_REQUESTS,
            code::CALLER_RATE_LIMITED,
        )
        .await;
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("has spent 1 credit")),
            "{problem}"
        );
    }

    async fn research_upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "organic": [
                    {"title": "Tides explained", "link": "https://tides.example/how", "snippet": "How tides work.", "position": 1}
                ]
            })))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_caller_limited_to_search_gets_research_without_other_angles_or_page_reads() {
        let server = research_upstream().await;
        let Served { router, _scratch } = served_with_policy(
            "caller-research-search",
            &server.uri(),
            r#"{"callers": {"searcher": {"tools": ["research", "search"]}}}"#,
        );
        let response = router
            .oneshot(as_searcher(
                "POST",
                "/v1/research",
                r#"{"question": "how do tides work"}"#,
            ))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        let angles = body["plan"]["angles"].as_array().expect("angles");
        assert_eq!(angles.len(), 1, "{body}");
        assert_eq!(angles[0]["endpoint"], "search", "{body}");
        let codes: Vec<&str> = body["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|note| note["code"].as_str())
            .collect();
        assert!(codes.contains(&"angles_not_allowed"), "{body}");
        assert!(codes.contains(&"reads_not_allowed"), "{body}");
        assert_eq!(body["coverage"]["pagesRead"], 0, "{body}");
        let requests = server.received_requests().await.expect("recording");
        assert!(
            requests.iter().all(|sent| sent.url.path() == "/search"),
            "{requests:?}"
        );
    }

    #[tokio::test]
    async fn a_caller_whose_tools_allow_no_research_angle_gets_the_caller_refusal() {
        let server = research_upstream().await;
        let Served { router, _scratch } = served_with_policy(
            "caller-research-none",
            &server.uri(),
            r#"{"callers": {"searcher": {"tools": ["research", "search"]}}}"#,
        );
        let response = router
            .oneshot(as_searcher(
                "POST",
                "/v1/research",
                r#"{"question": "how do tides work", "angles": ["news"]}"#,
            ))
            .await
            .expect("response");
        let problem = assert_problem(response, StatusCode::FORBIDDEN, code::CALLER_REFUSED).await;
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("news")),
            "{problem}"
        );
        let requests = server.received_requests().await.expect("recording");
        assert!(requests.is_empty(), "{requests:?}");
    }

    #[test]
    fn only_the_prefix_and_its_subpaths_are_rest_paths() {
        assert!(is_rest_path("/v1"));
        assert!(is_rest_path("/v1/search"));
        assert!(!is_rest_path("/v1x"));
        assert!(!is_rest_path("/mcp"));
        assert_eq!(nested(TOOLS_PATH), "/tools");
        assert_eq!(nested(OPENAPI_PATH), "/openapi.json");
    }

    #[tokio::test]
    async fn an_argument_the_tool_refuses_is_a_422_problem_with_an_errors_array() {
        let server = MockServer::start().await;
        let Served { router, _scratch } = router_against("unprocessable", &server.uri());
        let response = router
            .oneshot(request("POST", "/v1/search", r#"{"q": "apple", "num": 0}"#))
            .await
            .expect("response");
        let problem = assert_problem(
            response,
            StatusCode::UNPROCESSABLE_ENTITY,
            code::BAD_REQUEST,
        )
        .await;
        assert_eq!(problem["title"], "Unprocessable content");
        assert_eq!(problem["type"], format!("{PROBLEM_TYPE_PREFIX}bad_request"));
        let errors = problem["errors"].as_array().expect("errors");
        assert_eq!(errors.len(), 1, "{problem}");
        assert!(errors[0]["detail"].is_string(), "{problem}");
        assert!(
            errors[0]["pointer"]
                .as_str()
                .is_some_and(|pointer| pointer.starts_with('#')),
            "{problem}"
        );
        assert!(problem.get("pointer").is_none(), "{problem}");
        assert_eq!(problem["remedy"], ARGUMENT_REMEDY);
        let sent = server.received_requests().await.unwrap_or_default();
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[tokio::test]
    async fn a_pointer_becomes_a_fragment_for_a_body_and_a_parameter_for_a_query() {
        let invalid = json!({
            "code": code::BAD_REQUEST,
            "message": "invalid arguments: num 0 is outside 1..100",
            "remedy": "Fix the argument the message describes and call the tool again.",
            "isRetryable": false,
            "pointer": "/num",
        });
        let id = "0199c1d2-7c3e-7b4a-9f10-5e2d8a4b6c01";
        let body = error_response(invalid.clone(), ArgumentSource::Body, Some(id));
        assert_eq!(body.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = json_body(body).await;
        assert_eq!(body["errors"][0]["pointer"], "#/num");
        assert_eq!(body["errors"][0]["detail"], invalid["message"]);
        assert_eq!(body["instance"], format!("urn:uuid:{id}"));
        let query = error_response(invalid.clone(), ArgumentSource::Query, None);
        assert_eq!(query.status(), StatusCode::BAD_REQUEST);
        let query = json_body(query).await;
        assert_eq!(query["errors"][0]["parameter"], "num");
        assert!(query["errors"][0].get("pointer").is_none(), "{query}");
        assert_eq!(query["remedy"], QUERY_REMEDY);
        let unnamed = error_response(invalid.clone(), ArgumentSource::None, None);
        assert_eq!(unnamed.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(unnamed).await.get("errors").is_none());
        let upstream = json!({
            "code": code::BAD_REQUEST,
            "message": "upstream returned 400",
            "upstreamStatus": 400,
        });
        let refused = error_response(upstream, ArgumentSource::Body, None);
        assert_eq!(
            refused.status(),
            StatusCode::BAD_REQUEST,
            "Serper refused it"
        );
        let mut fieldless = invalid;
        if let Value::Object(members) = &mut fieldless {
            members.remove("pointer");
        }
        let whole = json_body(error_response(fieldless, ArgumentSource::Body, None)).await;
        assert_eq!(whole["errors"][0]["pointer"], "#");
        assert_eq!(pointer_fragment("/a b/~1x/%"), "#/a%20b/~1x/%25");
        assert_eq!(first_segment("/links/0").as_deref(), Some("links"));
        assert_eq!(first_segment("/a~1b").as_deref(), Some("a/b"));
        assert_eq!(first_segment(""), None);
    }

    #[tokio::test]
    async fn a_bad_query_parameter_is_a_400_that_names_the_parameter_in_errors() {
        let Served { router, _scratch } = router_against("query-errors", "http://127.0.0.1:9");
        for (uri, parameter) in [
            ("/v1/locations?q=a&q=b", "q"),
            ("/v1/locations?q=a&limit=many", "limit"),
        ] {
            let refused = router
                .clone()
                .oneshot(request("GET", uri, ""))
                .await
                .expect("response");
            let problem = assert_problem(refused, StatusCode::BAD_REQUEST, code::BAD_REQUEST).await;
            assert_eq!(problem["errors"][0]["parameter"], parameter, "{problem}");
            assert!(problem["errors"][0]["detail"].is_string(), "{problem}");
            assert_eq!(problem["remedy"], QUERY_REMEDY);
        }
    }

    #[tokio::test]
    async fn a_broken_json_body_names_its_own_remedy_not_an_argument_fix() {
        let Served { router, _scratch } = router_against("broken-json", "http://127.0.0.1:9");
        for body in ["{", "[1]"] {
            let response = router
                .clone()
                .oneshot(request("POST", "/v1/search", body))
                .await
                .expect("response");
            let problem =
                assert_problem(response, StatusCode::BAD_REQUEST, code::BAD_REQUEST).await;
            assert_eq!(problem["remedy"], JSON_BODY_REMEDY, "{body}");
        }
        assert!(BODY_SIZE_REMEDY.contains(&MAX_BODY_BYTES.to_string()));
        assert!(BODY_TIMEOUT_REMEDY.contains(&format!("{BODY_DEADLINE_SECS} seconds")));
    }

    #[tokio::test]
    async fn every_early_refusal_writes_an_audit_line_like_a_dispatched_call() {
        use crate::audit::capture::{AuditCapture, Events};
        let Served { router, _scratch } = router_against("early-audit", "http://127.0.0.1:9");
        let events = Events::default();
        let _guard = tracing::subscriber::set_default(AuditCapture(Events::clone(&events)));
        let refused = [
            request("GET", "/v1/search", ""),
            request_with(
                "POST",
                "/v1/search",
                &[
                    ("content-type", "application/json"),
                    ("accept", "image/png"),
                ],
                r#"{"q": "apple"}"#,
            ),
            request_with("POST", "/v1/search", &[("content-type", "text/plain")], "q"),
            request("POST", "/v1/search", "{"),
            request("GET", "/v1/locations?limit=many", ""),
        ];
        let count = refused.len();
        for refusal in refused {
            let response = router.clone().oneshot(refusal).await.expect("response");
            assert!(response.status().is_client_error());
        }
        let lines = events.lock().expect("events").clone();
        assert_eq!(lines.len(), count, "{lines:?}");
        for line in &lines {
            assert_eq!(line["outcome"], code::BAD_REQUEST, "{line:?}");
            assert_eq!(line["surface"], "rest", "{line:?}");
            assert_eq!(line["caller"], "rest", "{line:?}");
            assert!(!line["request_id"].is_empty(), "{line:?}");
        }
    }

    const OTHER_CALLER_POLICY: &str = r#"{"callers": {"searcher": {"callsPerMinute": 100}}}"#;

    async fn slow_search_upstream() -> MockServer {
        crate::test_upstream::delayed_search_upstream(std::time::Duration::from_secs(30), 200).await
    }

    async fn start_search_task(handler: &OwnserpHandler) -> String {
        let started = handler
            .start_task(
                CallIdentity::rest().with_caller(Some("rest")),
                "search".to_owned(),
                json!({"q": "slow"}).as_object().cloned(),
                None,
            )
            .await;
        let crate::server::TaskStart::Answered(response) = started else {
            panic!("the search was sent back to run now");
        };
        match *response {
            rmcp::model::CallToolResponse::Task(created) => created.task.task_id,
            other => panic!("not a task: {other:?}"),
        }
    }

    fn task_uri(task_id: &str) -> String {
        format!("{REST_PREFIX}/tasks/{task_id}")
    }

    fn cancel_uri(task_id: &str) -> String {
        format!("{REST_PREFIX}/tasks/{task_id}/cancel")
    }

    async fn unknown_task_shape(response: Response, task_id: &str) -> String {
        let mut body = assert_problem(response, StatusCode::NOT_FOUND, code::BAD_REQUEST).await;
        if let Value::Object(members) = &mut body {
            members.remove("instance");
        }
        body.to_string().replace(task_id, "<id>")
    }

    #[tokio::test]
    async fn the_owner_reads_its_task_and_every_other_reader_gets_the_unknown_task_answer() {
        let server = slow_search_upstream().await;
        let (Served { router, _scratch }, handler) =
            served_with_handler("task-read", &server.uri(), OTHER_CALLER_POLICY);
        let task_id = start_search_task(&handler).await;
        let read = router
            .clone()
            .oneshot(request("GET", &task_uri(&task_id), ""))
            .await
            .expect("response");
        assert_eq!(read.status(), StatusCode::OK);
        assert_eq!(header_text(&read, RETRY_AFTER).as_deref(), Some("2"));
        assert_eq!(
            header_text(&read, axum::http::header::CACHE_CONTROL).as_deref(),
            Some("no-store")
        );
        let body = json_body(read).await;
        assert_eq!(body["taskId"], task_id.as_str(), "{body}");
        assert_eq!(body["status"], "working", "{body}");
        assert!(body["createdAt"].is_string(), "{body}");
        assert!(body["lastUpdatedAt"].is_string(), "{body}");
        assert!(body.get("result").is_none(), "{body}");
        assert!(body.get("error").is_none(), "{body}");
        let head = router
            .clone()
            .oneshot(request("HEAD", &task_uri(&task_id), ""))
            .await
            .expect("response");
        assert_eq!(head.status(), StatusCode::OK);
        let other = router
            .clone()
            .oneshot(as_searcher("GET", &task_uri(&task_id), ""))
            .await
            .expect("response");
        assert_eq!(
            header_text(&other, axum::http::header::CACHE_CONTROL).as_deref(),
            Some("no-store")
        );
        let other = unknown_task_shape(other, &task_id).await;
        let missing_id = "0199c1d2-7c3e-7b4a-9f10-000000000000";
        let missing = router
            .clone()
            .oneshot(request("GET", &task_uri(missing_id), ""))
            .await
            .expect("response");
        let missing = unknown_task_shape(missing, missing_id).await;
        assert_eq!(other, missing);
        let cancelled_by_other = router
            .oneshot(as_searcher("POST", &cancel_uri(&task_id), ""))
            .await
            .expect("response");
        assert_eq!(
            unknown_task_shape(cancelled_by_other, &task_id).await,
            missing
        );
    }

    #[tokio::test]
    async fn cancelling_a_working_task_is_accepted_and_cancelling_an_ended_one_answers_its_state() {
        let server = slow_search_upstream().await;
        let (Served { router, _scratch }, handler) =
            served_with_handler("task-cancel", &server.uri(), OTHER_CALLER_POLICY);
        let task_id = start_search_task(&handler).await;
        let with_arguments = router
            .clone()
            .oneshot(request(
                "POST",
                &cancel_uri(&task_id),
                r#"{"reason": "done"}"#,
            ))
            .await
            .expect("response");
        assert_problem(
            with_arguments,
            StatusCode::UNPROCESSABLE_ENTITY,
            code::BAD_REQUEST,
        )
        .await;
        let accepted = router
            .clone()
            .oneshot(request("POST", &cancel_uri(&task_id), "{}"))
            .await
            .expect("response");
        assert_eq!(accepted.status(), StatusCode::ACCEPTED);
        assert_eq!(header_text(&accepted, LOCATION), Some(task_uri(&task_id)));
        assert_eq!(header_text(&accepted, RETRY_AFTER).as_deref(), Some("2"));
        assert_eq!(json_body(accepted).await["taskId"], task_id.as_str());
        let waiting_since = Instant::now();
        loop {
            let read = router
                .clone()
                .oneshot(request("GET", &task_uri(&task_id), ""))
                .await
                .expect("response");
            if json_body(read).await["status"] != "working" {
                break;
            }
            assert!(
                waiting_since.elapsed() < std::time::Duration::from_secs(10),
                "the cancelled task never ended"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let ended = router
            .oneshot(request("POST", &cancel_uri(&task_id), ""))
            .await
            .expect("response");
        assert_eq!(ended.status(), StatusCode::OK);
        assert!(ended.headers().get(LOCATION).is_none());
        assert!(ended.headers().get(RETRY_AFTER).is_none());
        let body = json_body(ended).await;
        assert_eq!(body["status"], "cancelled", "{body}");
    }

    #[tokio::test]
    async fn the_task_routes_name_their_methods_and_a_bare_task_path_is_not_found() {
        let Served { router, _scratch } = router_against("task-methods", "http://127.0.0.1:9");
        for (method, uri, allow) in [
            ("POST", task_uri("any"), "GET, HEAD"),
            ("DELETE", task_uri("any"), "GET, HEAD"),
            ("GET", cancel_uri("any"), "POST"),
        ] {
            let response = router
                .clone()
                .oneshot(request(method, &uri, ""))
                .await
                .expect("response");
            assert_eq!(
                header_text(&response, ALLOW).as_deref(),
                Some(allow),
                "{uri}"
            );
            assert_problem(response, StatusCode::METHOD_NOT_ALLOWED, code::BAD_REQUEST).await;
        }
        let bare = router
            .oneshot(request("GET", "/v1/tasks", ""))
            .await
            .expect("response");
        assert_eq!(bare.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_run_once_key_sent_again_with_other_arguments_is_unprocessable() {
        let server = search_upstream().await;
        let Served { router, _scratch } = router_against("key-reused", &server.uri());
        let first = router
            .clone()
            .oneshot(request(
                "POST",
                "/v1/search",
                r#"{"q": "apple", "runOnceKey": "rest-reused-0001"}"#,
            ))
            .await
            .expect("response");
        assert_eq!(first.status(), StatusCode::OK);
        let reused = router
            .oneshot(request(
                "POST",
                "/v1/search",
                r#"{"q": "pear", "runOnceKey": "rest-reused-0001"}"#,
            ))
            .await
            .expect("response");
        assert_problem(
            reused,
            StatusCode::UNPROCESSABLE_ENTITY,
            code::RUN_ONCE_KEY_REUSED,
        )
        .await;
    }

    #[tokio::test]
    async fn describing_a_tool_the_caller_may_never_afford_answers_the_policy_refusal() {
        let Served { router, _scratch } = served_with_policy(
            "describe-never-fits",
            "http://127.0.0.1:9",
            r#"{"callers": {"searcher": {"creditsPerDay": 1}}}"#,
        );
        let refused = router
            .clone()
            .oneshot(as_searcher("GET", "/v1/tools/maps", ""))
            .await
            .expect("response");
        let problem = assert_problem(refused, StatusCode::FORBIDDEN, code::CALLER_REFUSED).await;
        assert!(
            problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("creditsPerDay")),
            "{problem}"
        );
        let affordable = router
            .oneshot(as_searcher("GET", "/v1/tools/search", ""))
            .await
            .expect("response");
        assert_eq!(affordable.status(), StatusCode::OK);
    }
}
