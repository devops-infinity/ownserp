use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Request};
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use rmcp::model::JsonObject;
use serde_json::{Map, Value, json};

use super::http::{BODY_DEADLINE_SECS, HttpState, MAX_BODY_BYTES};
use super::rest::{REST_PREFIX, schema_types, takes_query};
use super::rest_problem::{problem_with_errors, refused_request};
use crate::error::{Error, code};
use crate::tools::specs::{self, ToolKind};

pub(super) const UNREAD_PARAMETERS_HEADER: &str = "x-ownserp-ignored-parameters";
const USAGE_PARAMETER: &str = "live";
const MAX_NAMED_PARAMETERS: usize = 10;
const BODY_REMEDY: &str = "Send the tool arguments as an uncompressed JSON object with Content-Type: application/json, or send no body to call a tool with no arguments.";
pub(super) const JSON_BODY_REMEDY: &str = "Send the tool arguments as one complete JSON object, such as {\"q\": \"apple\"}, with Content-Type: application/json, or send no body to call a tool with no arguments.";
pub(super) const QUERY_REMEDY: &str = "Fix the query parameter that errors names and send the request again; GET /v1/tools/{name} lists each parameter and its type.";
pub(super) const BODY_TIMEOUT_REMEDY: &str = "Send the whole request body within 30 seconds of the request start; the server cuts off a body that is still arriving then. Send it again over a faster connection, or send a smaller body.";
const BROKEN_BODY_REMEDY: &str = "Send one complete JSON body whose length matches its Content-Length header, or whose chunked encoding ends with its last chunk, and send the request again.";
pub(super) const BODY_SIZE_REMEDY: &str =
    "Send a body of at most 1048576 bytes: lower num, or split a batch into several calls.";

#[derive(Debug)]
pub(super) struct BodyRefusal {
    status: StatusCode,
    message: String,
    remedy: &'static str,
}

impl BodyRefusal {
    pub(super) fn respond(self, instance: Option<&str>) -> Response {
        refused_request(self.status, self.message, self.remedy, instance)
    }
}

#[derive(Debug)]
pub(super) enum Refusal {
    Body(BodyRefusal),
    NotJson(String),
    Query { message: String, parameter: String },
    MediaType,
    Encoding,
}

impl Refusal {
    pub(super) fn respond(self, instance: Option<&str>) -> Response {
        match self {
            Self::Body(refused) => refused.respond(instance),
            Self::NotJson(message) => {
                refused_request(StatusCode::BAD_REQUEST, message, JSON_BODY_REMEDY, instance)
            }
            Self::Query { message, parameter } => {
                let entry = json!({ "detail": message, "parameter": parameter });
                let error = Error::Refused {
                    code: code::BAD_REQUEST,
                    message,
                    remedy: QUERY_REMEDY,
                }
                .to_json();
                problem_with_errors(StatusCode::BAD_REQUEST, error, entry, instance)
            }
            Self::MediaType => refused_request(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "the request body must be sent with Content-Type: application/json".to_owned(),
                BODY_REMEDY,
                instance,
            ),
            Self::Encoding => {
                let mut response = refused_request(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "the request body carries a Content-Encoding other than identity, and this route reads only an uncompressed body".to_owned(),
                    BODY_REMEDY,
                    instance,
                );
                response
                    .headers_mut()
                    .insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
                response
            }
        }
    }
}

pub(super) async fn read_limited_body(mut request: Request) -> Result<Bytes, BodyRefusal> {
    DefaultBodyLimit::max(MAX_BODY_BYTES).apply(&mut request);
    Bytes::from_request(request, &())
        .await
        .map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                body_too_large()
            } else if passed_the_body_deadline(&rejection) {
                BodyRefusal {
                    status: StatusCode::REQUEST_TIMEOUT,
                    message: format!(
                        "the request body did not arrive in full within {BODY_DEADLINE_SECS} seconds"
                    ),
                    remedy: BODY_TIMEOUT_REMEDY,
                }
            } else {
                BodyRefusal {
                    status: StatusCode::BAD_REQUEST,
                    message: format!(
                        "the request body could not be read: {}",
                        rejection.body_text()
                    ),
                    remedy: BROKEN_BODY_REMEDY,
                }
            }
        })
}

fn passed_the_body_deadline(rejection: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(rejection);
    while let Some(error) = current {
        if error.is::<tower_http::timeout::TimeoutError>() {
            return true;
        }
        current = error.source();
    }
    false
}

fn body_too_large() -> BodyRefusal {
    BodyRefusal {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        message: format!("the request body is larger than {MAX_BODY_BYTES} bytes"),
        remedy: BODY_SIZE_REMEDY,
    }
}

fn is_json_body(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn is_encoded_body(headers: &HeaderMap) -> bool {
    headers.get_all(CONTENT_ENCODING).iter().any(|value| {
        value.to_str().ok().is_none_or(|codings| {
            codings.split(',').any(|coding| {
                let coding = coding.trim();
                !coding.is_empty() && !coding.eq_ignore_ascii_case("identity")
            })
        })
    })
}

pub(super) async fn read_arguments(request: Request) -> Result<Map<String, Value>, Refusal> {
    let announced = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if announced.is_some_and(|length| length > MAX_BODY_BYTES) {
        return Err(Refusal::Body(body_too_large()));
    }
    let encoded = is_encoded_body(request.headers());
    let json_body = is_json_body(request.headers());
    let bytes = read_limited_body(request).await.map_err(Refusal::Body)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    if encoded {
        return Err(Refusal::Encoding);
    }
    if !json_body {
        return Err(Refusal::MediaType);
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(arguments)) => Ok(arguments),
        Ok(_) => Err(Refusal::NotJson(
            "the request body must be a JSON object of tool arguments".to_owned(),
        )),
        Err(error) => Err(Refusal::NotJson(format!(
            "the request body is not valid JSON: {error}"
        ))),
    }
}

/// Whether the GET route at this path does something with the query parameter, or refuses it by name.
fn reads_parameter(path: &str, name: &str) -> bool {
    let kind = path
        .strip_prefix(REST_PREFIX)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(specs::find)
        .map(|spec| spec.kind);
    match kind {
        Some(ToolKind::Locations | ToolKind::Resolve) => true,
        Some(ToolKind::Usage) => name == USAGE_PARAMETER,
        _ => false,
    }
}

fn unread_parameters(path: &str, query: &str) -> String {
    let mut names: Vec<String> = Vec::new();
    for (name, _) in url::form_urlencoded::parse(query.as_bytes()) {
        if reads_parameter(path, &name) {
            continue;
        }
        let label: String = crate::text::tool_label(&name)
            .chars()
            .map(|letter| if letter.is_ascii() { letter } else { '?' })
            .collect();
        if !label.is_empty() && !names.contains(&label) && names.len() < MAX_NAMED_PARAMETERS {
            names.push(label);
        }
    }
    names.join(", ")
}

/// Names each query parameter that a GET route does not read, so nobody takes its answer for a filtered one.
pub(super) async fn name_unread_parameters(request: Request, next: Next) -> Response {
    let unread = match request.uri().query() {
        Some(query) if matches!(*request.method(), Method::GET | Method::HEAD) => {
            unread_parameters(request.uri().path(), query)
        }
        _ => String::new(),
    };
    let mut response = next.run(request).await;
    if !unread.is_empty()
        && let Ok(names) = HeaderValue::from_str(&unread)
    {
        response
            .headers_mut()
            .insert(UNREAD_PARAMETERS_HEADER, names);
    }
    response
}

#[derive(Debug, PartialEq, Eq)]
struct QueryError {
    message: String,
    parameter: String,
}

pub(super) fn query_arguments(
    state: &HttpState,
    tool: &str,
    query: Option<&str>,
) -> Result<Option<Map<String, Value>>, Refusal> {
    if !takes_query(tool) {
        return Ok(None);
    }
    let tools = state.handler.tools();
    let schema = tools
        .iter()
        .find(|known| known.name == tool)
        .map(|known| known.input_schema.as_ref());
    let path = super::rest::rest_path(tool);
    query_object(schema, query.unwrap_or_default())
        .map(|mut arguments| {
            arguments.retain(|name, _| reads_parameter(&path, name));
            Some(arguments)
        })
        .map_err(|error| Refusal::Query {
            message: error.message,
            parameter: error.parameter,
        })
}

fn query_object(
    schema: Option<&JsonObject>,
    query: &str,
) -> Result<Map<String, Value>, QueryError> {
    let properties = schema
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object);
    let mut arguments = Map::new();
    for (name, raw) in url::form_urlencoded::parse(query.as_bytes()) {
        let key: &str = &name;
        let property = properties.and_then(|known| known.get(key));
        let types = property.map(schema_types).unwrap_or_default();
        if types.contains(&"array") {
            let item_types = property
                .and_then(|found| found.get("items"))
                .map(schema_types)
                .unwrap_or_default();
            let item = query_value(key, &raw, &item_types)?;
            if let Value::Array(items) = arguments
                .entry(name.into_owned())
                .or_insert_with(|| Value::Array(Vec::new()))
            {
                items.push(item);
            }
        } else if arguments.contains_key(key) {
            return Err(QueryError {
                message: format!(
                    "the query parameter {} is given more than once",
                    crate::text::tool_label(key)
                ),
                parameter: crate::text::tool_label(key),
            });
        } else {
            let value = query_value(key, &raw, &types)?;
            arguments.insert(name.into_owned(), value);
        }
    }
    Ok(arguments)
}

fn query_value(name: &str, raw: &str, types: &[&str]) -> Result<Value, QueryError> {
    let refused = |what: &str| QueryError {
        message: format!(
            "the query parameter {} must be {what}",
            crate::text::tool_label(name)
        ),
        parameter: crate::text::tool_label(name),
    };
    if types.contains(&"integer") {
        return raw
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| refused("a whole number"));
    }
    if types.contains(&"boolean") {
        return match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(refused("true or false")),
        };
    }
    Ok(Value::String(raw.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::server::test_support::test_settings;

    #[test]
    fn query_parameters_take_their_types_from_the_input_schema() {
        let scratch = ScratchDir::new("query-object");
        let settings = test_settings(&scratch, &[], false);
        let tools = crate::tools::definitions(&settings).expect("definitions");
        let schema = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .map(|tool| tool.input_schema.as_ref())
        };
        let links = query_object(
            schema("resolve"),
            "links=https%3A%2F%2Fwww.google.com%2Fgoto%3Furl%3Da&links=b",
        )
        .expect("resolve");
        assert_eq!(
            Value::Object(links),
            json!({ "links": ["https://www.google.com/goto?url=a", "b"] })
        );
        let lookup = query_object(schema("locations"), "q=Dhaka&limit=3").expect("locations");
        assert_eq!(Value::Object(lookup), json!({ "q": "Dhaka", "limit": 3 }));
        assert!(query_object(schema("locations"), "q=a&q=b").is_err());
        assert!(query_object(schema("locations"), "limit=many").is_err());
        let empty = query_object(schema("locations"), "").expect("empty");
        assert!(empty.is_empty());
        assert!(takes_query("locations") && takes_query("resolve"));
        assert!(takes_query("usage") && !takes_query("search") && !takes_query("status"));
        let usage = schema("usage").and_then(|schema| schema.get("properties"));
        let names: Vec<&String> = usage
            .and_then(Value::as_object)
            .map(|properties| properties.keys().collect())
            .unwrap_or_default();
        assert_eq!(unread_parameters("/v1/status", "live=true&live=1"), "live");
        assert_eq!(unread_parameters("/v1/locations", "q=a&bogus=1"), "");
        assert_eq!(
            names,
            [USAGE_PARAMETER],
            "GET /v1/usage takes what the tool takes"
        );
    }
}
