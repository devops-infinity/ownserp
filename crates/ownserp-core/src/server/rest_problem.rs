use axum::Json;
use axum::http::header::{CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::rest::status_for;
use crate::error::{Error, code};

pub(super) const PROBLEM_TYPE_PREFIX: &str = "tag:DevOps,2026:ownserp:";
pub(super) const PROBLEM_CONTENT_TYPE: &str = "application/problem+json";
const INSTANCE_PREFIX: &str = "urn:uuid:";
pub(super) const CODE_PREFIX: &str = "ownserp.";
const FALLBACK_CODE: &str = code::INTERNAL_ERROR;
const DEFAULT_RETRY_SECS: u64 = 1;

pub(super) fn problem(error: &Value, instance: Option<&str>) -> Response {
    let (status, title) = status_of(error);
    problem_with_status(status, title, error, instance)
}

pub(super) fn status_of(error: &Value) -> (StatusCode, &'static str) {
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or(FALLBACK_CODE);
    status_for(code).unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

pub(super) fn problem_with_status(
    status: StatusCode,
    title: &str,
    error: &Value,
    instance: Option<&str>,
) -> Response {
    let (body, retry_after) = problem_document(status, title, error, instance);
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_CONTENT_TYPE));
    if let Some(seconds) = retry_after {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

pub(super) fn problem_document(
    status: StatusCode,
    title: &str,
    error: &Value,
    instance: Option<&str>,
) -> (Value, Option<u64>) {
    let mut body = problem_body(status, title, error, instance);
    let retry_after = retry_after_secs(status, &body);
    if let (Some(seconds), Value::Object(members)) = (retry_after, &mut body) {
        members.insert("retryAfterSecs".to_owned(), json!(seconds));
    }
    (body, retry_after)
}

fn retry_after_secs(status: StatusCode, body: &Value) -> Option<u64> {
    let known = body.get("retryAfterSecs").and_then(Value::as_u64);
    let waits = matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) && body.get("isRetryable").and_then(Value::as_bool) == Some(true);
    if !waits {
        return known;
    }
    Some(known.unwrap_or(DEFAULT_RETRY_SECS))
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
        body.insert(
            "instance".to_owned(),
            json!(format!("{INSTANCE_PREFIX}{instance}")),
        );
    }
    body.insert("code".to_owned(), json!(code));
    for (key, value) in members {
        body.entry(key).or_insert(value);
    }
    Value::Object(body)
}

pub(super) fn refused_request(
    status: StatusCode,
    message: String,
    remedy: &'static str,
    instance: Option<&str>,
) -> Response {
    problem_with_status(
        status,
        request_title(status),
        &Error::Refused {
            code: code::BAD_REQUEST,
            message,
            remedy,
        }
        .to_json(),
        instance,
    )
}

pub(super) fn request_title(status: StatusCode) -> &'static str {
    match status {
        StatusCode::NOT_FOUND => "Not found",
        StatusCode::METHOD_NOT_ALLOWED => "Method not allowed",
        StatusCode::NOT_ACCEPTABLE => "Not acceptable",
        StatusCode::REQUEST_TIMEOUT => "Request timeout",
        StatusCode::PAYLOAD_TOO_LARGE => "Payload too large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "Unsupported media type",
        StatusCode::UNPROCESSABLE_ENTITY => "Unprocessable content",
        StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE => "Request header fields too large",
        _ => "Bad request",
    }
}

pub(super) fn problem_with_errors(
    status: StatusCode,
    mut error: Value,
    entry: Value,
    instance: Option<&str>,
) -> Response {
    if let Value::Object(members) = &mut error {
        members.remove("pointer");
        members.insert("errors".to_owned(), Value::Array(vec![entry]));
    }
    problem_with_status(status, request_title(status), &error, instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn json_body(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json body")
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
        );
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("1"))
        );
    }

    #[tokio::test]
    async fn every_retryable_429_and_503_problem_names_a_wait() {
        let limited = problem(
            &Error::RateLimited {
                message: String::new(),
            }
            .to_json(),
            None,
        );
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            limited.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("60"))
        );
        assert_eq!(json_body(limited).await["retryAfterSecs"], 60);
        let ledger = problem(&Error::LedgerBusy(String::new()).to_json(), None);
        assert_eq!(ledger.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            ledger.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("1"))
        );
        assert_eq!(json_body(ledger).await["retryAfterSecs"], 1);
        let known = problem(
            &json!({"code": code::AUTH_RATE_LIMITED, "isRetryable": true, "retryAfterSecs": 42}),
            None,
        );
        assert_eq!(
            known.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from_static("42"))
        );
        for refused in [
            Error::budget(crate::error::BudgetCause::Spent, "").to_json(),
            json!({ "code": code::SHUTTING_DOWN }),
        ] {
            let response = problem(&refused, None);
            assert!(response.headers().get(RETRY_AFTER).is_none(), "{refused}");
        }
    }
}
