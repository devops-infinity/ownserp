use axum::Json;
use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{OriginalUri, Path, Request, State};
use axum::http::header::{ALLOW, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use rmcp::model::CallToolResult;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::http::{Caller, HttpState, MAX_BODY_BYTES, request_id_of};
use super::openapi;
use crate::audit::CallIdentity;
use crate::error::{Error, code};
use crate::tools::specs::{self, ToolKind};

pub(super) const REST_PREFIX: &str = "/v1";
pub(super) const TOOLS_PATH: &str = "/v1/tools";
pub(super) const OPENAPI_PATH: &str = "/v1/openapi.json";
pub(super) const PROBLEM_TYPE_PREFIX: &str = "tag:DevOps,2026:ownserp:";
pub(super) const PROBLEM_CONTENT_TYPE: &str = "application/problem+json";
const CODE_PREFIX: &str = "ownserp.";
const FALLBACK_CODE: &str = code::INTERNAL_ERROR;

pub(super) const STATUS_TABLE: &[(&str, StatusCode, &str)] = &[
    (code::BAD_REQUEST, StatusCode::BAD_REQUEST, "Bad request"),
    (code::UNAUTHORIZED, StatusCode::UNAUTHORIZED, "Unauthorized"),
    (code::TOOL_DISABLED, StatusCode::FORBIDDEN, "Tool disabled"),
    (
        code::ORIGIN_REFUSED,
        StatusCode::FORBIDDEN,
        "Origin refused",
    ),
    (code::HOST_REFUSED, StatusCode::FORBIDDEN, "Host refused"),
    (code::TOOL_NOT_FOUND, StatusCode::NOT_FOUND, "Not found"),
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

pub(super) fn problem(
    error: &Value,
    instance: Option<&str>,
    retry_after: Option<&str>,
) -> Response {
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(FALLBACK_CODE);
    let (status, title) =
        status_for(code).unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, "Internal error"));
    problem_with_status(status, title, error, instance, retry_after)
}

fn problem_with_status(
    status: StatusCode,
    title: &str,
    error: &Value,
    instance: Option<&str>,
    retry_after: Option<&str>,
) -> Response {
    let body = problem_body(status, title, error, instance);
    let code = body
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(FALLBACK_CODE);
    let retry_after = retry_after
        .map(str::to_owned)
        .or_else(|| known_retry_after(error))
        .or_else(|| (code == code::BUSY).then(|| "1".to_owned()));
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_CONTENT_TYPE));
    if let Some(value) = retry_after
        && let Ok(value) = HeaderValue::from_str(&value)
    {
        response.headers_mut().insert(RETRY_AFTER, value);
    }
    response
}

pub(super) fn problem_body(
    status: StatusCode,
    title: &str,
    error: &Value,
    instance: Option<&str>,
) -> Value {
    let members = error.as_object().cloned().unwrap_or_default();
    let code = members
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(FALLBACK_CODE)
        .to_owned();
    let detail = members
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or(title)
        .to_owned();
    let mut body = Map::new();
    body.insert(
        "type".to_owned(),
        json!(format!(
            "{PROBLEM_TYPE_PREFIX}{}",
            code.strip_prefix(CODE_PREFIX).unwrap_or(&code)
        )),
    );
    body.insert("title".to_owned(), json!(title));
    body.insert("status".to_owned(), json!(status.as_u16()));
    body.insert("detail".to_owned(), json!(detail));
    if let Some(instance) = instance {
        body.insert("instance".to_owned(), json!(instance));
    }
    body.insert("code".to_owned(), json!(code));
    for (key, value) in members {
        body.entry(key).or_insert(value);
    }
    Value::Object(body)
}

fn known_retry_after(error: &Value) -> Option<String> {
    ["retryAfterSecs", "retryAfter"]
        .iter()
        .find_map(|key| error.get(*key).and_then(Value::as_u64))
        .map(|seconds| seconds.to_string())
}

pub(super) fn reads_by_get(name: &str) -> bool {
    specs::find(name).is_some_and(|spec| matches!(spec.kind, ToolKind::Status | ToolKind::Usage))
}

pub(super) fn rest_path(name: &str) -> String {
    specs::find(name).map_or_else(
        || format!("{REST_PREFIX}/{name}"),
        specs::ToolSpec::rest_path,
    )
}

pub(super) fn is_rest_path(path: &str) -> bool {
    path.strip_prefix(REST_PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn nested(path: &'static str) -> &'static str {
    path.strip_prefix(REST_PREFIX).unwrap_or(path)
}

pub(super) fn router() -> Router<HttpState> {
    Router::new()
        .route(nested(TOOLS_PATH), any(list_tools))
        .route(nested(OPENAPI_PATH), any(openapi_document))
        .route("/{tool}", any(dispatch))
        .fallback(no_route)
}

pub(super) fn bad_request(status: StatusCode, message: String, instance: Option<&str>) -> Response {
    problem_with_status(
        status,
        request_title(status),
        &Error::InvalidArgs(message).to_json(),
        instance,
        None,
    )
}

fn request_title(status: StatusCode) -> &'static str {
    match status {
        StatusCode::METHOD_NOT_ALLOWED => "Method not allowed",
        StatusCode::PAYLOAD_TOO_LARGE => "Payload too large",
        _ => "Bad request",
    }
}

fn method_refused(allow: &'static str, instance: Option<&str>) -> Response {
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

async fn list_tools(State(state): State<HttpState>, request: Request) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    let tools: Vec<Value> = state
        .handler
        .tools()
        .iter()
        .map(|tool| {
            let name = tool.name.as_ref();
            let methods: &[&str] = if reads_by_get(name) {
                &["GET", "POST"]
            } else {
                &["POST"]
            };
            let mut entry = Map::new();
            entry.insert("name".to_owned(), json!(name));
            entry.insert("title".to_owned(), json!(tool.title));
            entry.insert("description".to_owned(), json!(tool.description));
            entry.insert("restPath".to_owned(), json!(rest_path(name)));
            entry.insert("restMethods".to_owned(), json!(methods));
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
        })
        .collect();
    (StatusCode::OK, Json(json!({ "tools": tools }))).into_response()
}

async fn openapi_document(State(state): State<HttpState>, request: Request) -> Response {
    if !is_read(request.method()) {
        return method_refused("GET, HEAD", request_id_of(&request).as_deref());
    }
    (
        StatusCode::OK,
        Json(openapi::document(state.handler.tools())),
    )
        .into_response()
}

async fn no_route(request: Request) -> Response {
    let path = request.extensions().get::<OriginalUri>().map_or_else(
        || request.uri().path().to_owned(),
        |uri| uri.path().to_owned(),
    );
    problem(
        &Error::Refused {
            code: code::TOOL_NOT_FOUND,
            message: format!("no REST route matches {path}"),
            remedy: "GET /v1/tools lists every tool route this server answers.",
        }
        .to_json(),
        request_id_of(&request).as_deref(),
        None,
    )
}

async fn dispatch(
    State(state): State<HttpState>,
    tool: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    let Ok(Path(tool)) = tool else {
        return no_route(request).await;
    };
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
    let enabled = state
        .handler
        .tools()
        .iter()
        .any(|known| known.name == tool.as_str());
    if !enabled {
        return run(&state, &tool, None, instance.as_deref(), identity).await;
    }
    let caller = request.extensions().get::<Caller>().cloned();
    let count_call = || {
        if let Some(caller) = &caller {
            state.http_metrics.count_caller_tool_calls(caller.name(), 1);
        }
    };
    let method = request.method().clone();
    if method == Method::POST {
        return match read_arguments(request).await {
            Ok(arguments) => {
                count_call();
                run(
                    &state,
                    &tool,
                    Some(arguments),
                    instance.as_deref(),
                    identity,
                )
                .await
            }
            Err((status, message)) => bad_request(status, message, instance.as_deref()),
        };
    }
    if is_read(&method) && reads_by_get(&tool) {
        count_call();
        return run(&state, &tool, None, instance.as_deref(), identity).await;
    }
    let allow = if reads_by_get(&tool) {
        "GET, HEAD, POST"
    } else {
        "POST"
    };
    method_refused(allow, instance.as_deref())
}

async fn read_arguments(request: Request) -> Result<Map<String, Value>, (StatusCode, String)> {
    let announced = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if announced.is_some_and(|length| length > MAX_BODY_BYTES) {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("the request body is larger than {MAX_BODY_BYTES} bytes"),
        ));
    }
    let bytes = axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                format!(
                    "the request body could not be read within {MAX_BODY_BYTES} bytes: {error}"
                ),
            )
        })?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(arguments)) => Ok(arguments),
        Ok(_) => Err((
            StatusCode::BAD_REQUEST,
            "the request body must be a JSON object of tool arguments".to_owned(),
        )),
        Err(error) => Err((
            StatusCode::BAD_REQUEST,
            format!("the request body is not valid JSON: {error}"),
        )),
    }
}

async fn run(
    state: &HttpState,
    tool: &str,
    arguments: Option<Map<String, Value>>,
    instance: Option<&str>,
    identity: CallIdentity,
) -> Response {
    let result = state
        .handler
        .invoke_detached(
            identity,
            tool.to_owned(),
            arguments,
            &CancellationToken::new(),
        )
        .await;
    tool_response(result, instance)
}

fn tool_response(result: CallToolResult, instance: Option<&str>) -> Response {
    if result.is_error.unwrap_or(false) {
        let error = result
            .structured_content
            .filter(Value::is_object)
            .unwrap_or_else(|| Error::Projection(content_text(&result.content)).to_json());
        return problem(&error, instance, None);
    }
    let body = result
        .structured_content
        .unwrap_or_else(|| json!({ "content": result.content }));
    (StatusCode::OK, Json(body)).into_response()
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
    use tower::ServiceExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
            Error::BudgetRefused(String::new()),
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
            Error::Cancelled,
            Error::DeadlineExceeded,
            Error::connect_failed(std::io::Error::other("refused")),
        ]
    }

    fn sampled(error: &Error) -> bool {
        match error {
            Error::MissingApiKey { .. }
            | Error::InvalidArgs(_)
            | Error::Upstream { .. }
            | Error::RateLimited { .. }
            | Error::CreditsExhausted { .. }
            | Error::BudgetRefused(_)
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
            | Error::Cancelled
            | Error::DeadlineExceeded
            | Error::ConnectFailed { .. } => true,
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
            ("ownserp.origin_refused", 403),
            ("ownserp.host_refused", 403),
            ("ownserp.tool_not_found", 404),
            ("ownserp.budget_refused", 429),
            ("ownserp.rate_limited", 429),
            ("ownserp.auth_rate_limited", 429),
            ("ownserp.update_rate_limited", 429),
            ("ownserp.busy", 503),
            ("ownserp.shutting_down", 503),
            ("ownserp.auth_missing", 503),
            ("ownserp.ledger_fault", 503),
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

    #[tokio::test]
    async fn a_busy_problem_carries_retry_after_one() {
        let response = problem(
            &Error::Refused {
                code: "ownserp.busy",
                message: "busy".to_owned(),
                remedy: "Retry.",
            }
            .to_json(),
            None,
            None,
        );
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("1"))
        );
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
        let scratch = ScratchDir::new(label);
        let settings = test_settings(
            &scratch,
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_BEARER_TOKENS", NAMED_TOKEN),
            ],
            false,
        );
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
            body["instance"].as_str(),
            request_id.as_deref(),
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
    async fn an_unknown_route_under_v1_is_a_not_found_problem() {
        let Served { router, _scratch } = router_against("nested", "http://127.0.0.1:9");
        for uri in ["/v1/nope", "/v1/a/b"] {
            let response = router
                .clone()
                .oneshot(request("POST", uri, "{}"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
            let problem = json_body(response).await;
            assert_eq!(problem["code"], "ownserp.tool_not_found", "{uri}");
            assert_eq!(problem["type"], "tag:DevOps,2026:ownserp:tool_not_found");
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
        let tools = body["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), specs::SPECS.len() - 1, "every tool but batch");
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

    #[test]
    fn only_the_prefix_and_its_subpaths_are_rest_paths() {
        assert!(is_rest_path("/v1"));
        assert!(is_rest_path("/v1/search"));
        assert!(!is_rest_path("/v1x"));
        assert!(!is_rest_path("/mcp"));
        assert_eq!(nested(TOOLS_PATH), "/tools");
        assert_eq!(nested(OPENAPI_PATH), "/openapi.json");
    }
}
