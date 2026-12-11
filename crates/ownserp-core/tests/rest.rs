//! Tests for the REST routes and their problem responses.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

mod common;
mod live_server;

use live_server::{Reply, TOKEN, exchange, start_with_profile};

const PROBLEM: &str = "application/problem+json";

async fn serve(label: &str, tokens: bool) -> live_server::LiveServer {
    let profile = if tokens {
        ""
    } else {
        "require_token = false\n"
    };
    start_with_profile(label, false, profile, move |name| match name {
        "OWNSERP_BEARER_TOKENS" if tokens => Some(format!("rest:{TOKEN}")),
        _ => None,
    })
    .await
}

async fn send(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    exchange(port, &request).await.expect("http exchange")
}

async fn authorized(port: u16, method: &str, path: &str, body: &str) -> Reply {
    let bearer = format!("Bearer {TOKEN}");
    send(
        port,
        method,
        path,
        &[
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
        ],
        body,
    )
    .await
}

fn assert_problem(reply: &Reply, status: u16, code: &str) {
    assert_eq!(reply.status, status, "{}", reply.text());
    assert_eq!(reply.header("content-type"), Some(PROBLEM));
    let body = reply.json();
    assert_eq!(body["status"], status);
    assert_eq!(body["code"], code);
    let short = code.strip_prefix("ownserp.").expect("ownserp code");
    assert_eq!(body["type"], format!("tag:DevOps,2026:ownserp:{short}"));
    assert!(
        body["title"]
            .as_str()
            .is_some_and(|title| !title.is_empty())
    );
    assert!(body["detail"].is_string());
    assert!(body["message"].is_string());
    assert!(body["remedy"].is_string());
    assert_eq!(
        body["instance"].as_str().map(str::to_owned),
        reply
            .header("x-request-id")
            .map(|id| format!("urn:uuid:{id}")),
        "the instance names the request id"
    );
}

#[tokio::test]
async fn startupz_and_healthz_need_no_token() {
    let server = serve("startupz", true).await;
    for path in ["/startupz", "/healthz"] {
        let reply = send(server.port, "GET", path, &[], "").await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.text(), "ok", "{path}");
    }
}

#[tokio::test]
async fn readyz_is_open_but_metrics_need_the_token() {
    let server = serve("readyz", true).await;
    let port = server.port;
    let ready = send(port, "GET", "/readyz", &[], "").await;
    assert_eq!(ready.header("content-type"), Some(PROBLEM));
    assert_eq!(ready.status, 503, "{}", ready.text());
    let ready_body = ready.json();
    assert_eq!(ready_body["code"], "ownserp.auth_missing");
    for hidden in ["causes", "message", "remedy"] {
        assert!(
            ready_body.get(hidden).is_none(),
            "{hidden} leaked: {ready_body}"
        );
    }
    let metrics = send(port, "GET", "/metrics", &[], "").await;
    assert_problem(&metrics, 401, "ownserp.unauthorized");
    let authorized_metrics = authorized(port, "GET", "/metrics", "").await;
    assert_eq!(
        authorized_metrics.status,
        200,
        "{}",
        authorized_metrics.text()
    );
    let detail = authorized_metrics.json();
    assert!(detail["callers"]["rest"]["requests"].is_u64());
    assert_eq!(
        detail["readiness"]["problem"]["code"],
        "ownserp.auth_missing"
    );
    assert!(detail["readiness"]["problem"]["remedy"].is_string());
}

#[tokio::test]
async fn the_health_routes_name_a_request_id_and_refuse_other_methods_with_a_problem() {
    let server = serve("health-method", true).await;
    let port = server.port;
    for path in ["/healthz", "/startupz", "/readyz"] {
        let read = send(port, "GET", path, &[], "").await;
        assert!(read.header("x-request-id").is_some(), "{path}");
        let refused = send(port, "POST", path, &[], "").await;
        assert_problem(&refused, 405, "ownserp.bad_request");
        assert_eq!(refused.header("allow"), Some("GET, HEAD"), "{path}");
    }
    let metrics = authorized(port, "POST", "/metrics", "").await;
    assert_problem(&metrics, 405, "ownserp.bad_request");
    assert_eq!(metrics.header("allow"), Some("GET, HEAD"));
}

#[tokio::test]
async fn the_bare_rest_prefix_is_a_not_found_problem() {
    let server = serve("bare-prefix", true).await;
    for method in ["GET", "POST"] {
        for path in ["/v1", "/v1/"] {
            let reply = authorized(server.port, method, path, "").await;
            assert_problem(&reply, 404, "ownserp.tool_not_found");
        }
    }
}

#[tokio::test]
async fn a_missing_bearer_token_is_an_unauthorized_problem() {
    let server = serve("unauthorized", true).await;
    let reply = send(server.port, "POST", "/v1/search", &[], r#"{"q": "apple"}"#).await;
    assert_problem(&reply, 401, "ownserp.unauthorized");
    assert_eq!(reply.header("www-authenticate"), Some("Bearer"));
}

#[tokio::test]
async fn an_unknown_tool_is_a_not_found_problem() {
    let server = serve("unknown", true).await;
    let reply = authorized(server.port, "POST", "/v1/no_such_tool", "{}").await;
    assert_problem(&reply, 404, "ownserp.tool_not_found");
}

#[tokio::test]
async fn a_paid_call_without_an_api_key_is_a_service_unavailable_problem() {
    let server = serve("keyless", true).await;
    let reply = authorized(server.port, "POST", "/v1/search", r#"{"q": "apple"}"#).await;
    assert_problem(&reply, 503, "ownserp.auth_missing");
}

#[tokio::test]
async fn a_chunked_body_over_the_limit_is_a_payload_too_large_problem() {
    let server = serve("chunked", true).await;
    let port = server.port;
    let size = 1024 * 1024 + 1;
    // The chunk stays open, so the server has no unread bytes left when it answers and closes.
    let request = format!(
        "POST /v1/search HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{size:x}\r\n{}",
        "x".repeat(size)
    );
    let reply = exchange(port, &request).await.expect("http exchange");
    assert_problem(&reply, 413, "ownserp.bad_request");
    assert_eq!(reply.json()["title"], "Payload too large");
}

#[tokio::test]
async fn usage_answers_over_get_and_post_without_a_key() {
    let server = serve("usage", false).await;
    for method in ["GET", "POST"] {
        let reply = send(server.port, method, "/v1/usage", &[], "").await;
        assert_eq!(reply.status, 200, "{method}: {}", reply.text());
        assert!(reply.json().is_object(), "{method}");
    }
    let metrics = send(server.port, "GET", "/metrics", &[], "").await;
    assert_eq!(metrics.json()["byTool"]["usage"], 2);
}

#[tokio::test]
async fn the_tool_list_is_data_with_a_count_and_capabilities_name_no_version() {
    let server = serve("tool-list-shape", true).await;
    let listed = authorized(server.port, "GET", "/v1/tools", "").await;
    assert_eq!(listed.status, 200, "{}", listed.text());
    let body = listed.json();
    let tools = body["data"].as_array().expect("data");
    assert!(!tools.is_empty());
    assert_eq!(body["meta"]["count"], tools.len());
    assert!(body.get("tools").is_none());
    let capabilities = authorized(server.port, "GET", "/v1/capabilities", "").await;
    assert_eq!(capabilities.status, 200, "{}", capabilities.text());
    assert!(capabilities.json().get("version").is_none());
}

#[tokio::test]
async fn a_request_id_is_a_uuid_and_only_a_uuid_is_reused() {
    let server = serve("request-id-uuid", true).await;
    let given = "0199c1d2-7c3e-7b4a-9f10-5e2d8a4b6c01";
    let reused = send(
        server.port,
        "GET",
        "/healthz",
        &[("X-Request-Id", given)],
        "",
    )
    .await;
    assert_eq!(reused.header("x-request-id"), Some(given));
    let replaced = send(
        server.port,
        "GET",
        "/healthz",
        &[("X-Request-Id", "abc-1")],
        "",
    )
    .await;
    let minted = replaced.header("x-request-id").expect("an id");
    assert_ne!(minted, "abc-1");
    assert_eq!(minted.len(), 36, "{minted}");
    assert_eq!(minted.split('-').nth(2).map(|group| &group[..1]), Some("7"));
}

#[tokio::test]
async fn a_malformed_authorization_header_is_a_bad_request_and_a_wrong_token_an_invalid_token() {
    let server = serve("authorization-shapes", true).await;
    let port = server.port;
    let malformed = send(
        port,
        "GET",
        "/v1/tools",
        &[("Authorization", "Bearer two words")],
        "",
    )
    .await;
    assert_problem(&malformed, 400, "ownserp.bad_request");
    assert_eq!(
        malformed.header("www-authenticate"),
        Some("Bearer error=\"invalid_request\"")
    );
    let wrong = send(
        port,
        "GET",
        "/v1/tools",
        &[("Authorization", "Bearer wrong")],
        "",
    )
    .await;
    assert_problem(&wrong, 401, "ownserp.unauthorized");
    assert_eq!(
        wrong.header("www-authenticate"),
        Some("Bearer error=\"invalid_token\"")
    );
}
