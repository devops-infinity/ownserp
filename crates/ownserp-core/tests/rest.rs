#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use ownserp_core::{SPECS, Settings};

mod live_server;

use live_server::{Reply, TOKEN, exchange, free_port, serve, serving_settings};

const PROBLEM: &str = "application/problem+json";

fn settings(label: &str, port: u16, tokens: bool) -> Settings {
    serving_settings(label, port, move |name| {
        (tokens && name == "OWNSERP_BEARER_TOKENS").then(|| format!("rest:{TOKEN}"))
    })
    .expect("settings load")
}

async fn start(label: &str, tokens: bool) -> u16 {
    let port = free_port();
    serve(settings(label, port, tokens), port).await;
    port
}

async fn send(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Reply {
    try_send(port, method, path, headers, body)
        .await
        .expect("http exchange")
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

async fn try_send(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> std::io::Result<Reply> {
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    exchange(port, &request).await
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
        body["instance"].as_str(),
        reply.header("x-request-id"),
        "the instance names the request id"
    );
}

#[tokio::test]
async fn startupz_and_healthz_need_no_token() {
    let port = start("startupz", true).await;
    for path in ["/startupz", "/healthz"] {
        let reply = send(port, "GET", path, &[], "").await;
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.text(), "ok", "{path}");
    }
}

#[tokio::test]
async fn readyz_is_open_but_metrics_need_the_token() {
    let port = start("readyz", true).await;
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
async fn a_wrong_method_and_an_oversized_body_carry_their_own_titles() {
    let port = start("titles", true).await;
    let wrong_method = authorized(port, "GET", "/v1/search", "").await;
    assert_problem(&wrong_method, 405, "ownserp.bad_request");
    assert_eq!(wrong_method.json()["title"], "Method not allowed");
    assert_eq!(wrong_method.header("allow"), Some("POST"));
    let oversized = format!(
        "POST /v1/search HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{{}}",
        2 * 1024 * 1024
    );
    let too_large = exchange(port, &oversized).await.expect("http exchange");
    assert_problem(&too_large, 413, "ownserp.bad_request");
    assert_eq!(too_large.json()["title"], "Payload too large");
}

#[tokio::test]
async fn a_missing_bearer_token_is_an_unauthorized_problem() {
    let port = start("unauthorized", true).await;
    let reply = send(port, "POST", "/v1/search", &[], r#"{"q": "apple"}"#).await;
    assert_problem(&reply, 401, "ownserp.unauthorized");
    assert_eq!(reply.header("www-authenticate"), Some("Bearer"));
}

#[tokio::test]
async fn an_unknown_tool_is_a_not_found_problem() {
    let port = start("unknown", true).await;
    let reply = authorized(port, "POST", "/v1/no_such_tool", "{}").await;
    assert_problem(&reply, 404, "ownserp.tool_not_found");
}

#[tokio::test]
async fn a_disabled_batch_tool_is_a_forbidden_problem() {
    let port = start("batch", true).await;
    let reply = authorized(port, "POST", "/v1/batch", "{}").await;
    assert_problem(&reply, 403, "ownserp.tool_disabled");
    assert!(reply.text().contains("enable_batch"));
}

#[tokio::test]
async fn a_body_that_is_not_an_object_is_a_bad_request_problem() {
    let port = start("array", true).await;
    let reply = authorized(port, "POST", "/v1/search", "[1, 2]").await;
    assert_problem(&reply, 400, "ownserp.bad_request");
}

#[tokio::test]
async fn a_paid_call_without_an_api_key_is_a_service_unavailable_problem() {
    let port = start("keyless", true).await;
    let reply = authorized(port, "POST", "/v1/search", r#"{"q": "apple"}"#).await;
    assert_problem(&reply, 503, "ownserp.auth_missing");
}

#[tokio::test]
async fn usage_answers_over_get_and_post_without_a_key() {
    let port = start("usage", false).await;
    for method in ["GET", "POST"] {
        let reply = send(port, method, "/v1/usage", &[], "").await;
        assert_eq!(reply.status, 200, "{method}: {}", reply.text());
        assert!(reply.json().is_object(), "{method}");
    }
    let metrics = send(port, "GET", "/metrics", &[], "").await;
    assert_eq!(metrics.json()["byTool"]["usage"], 2);
}

#[tokio::test]
async fn the_openapi_document_has_a_path_for_every_enabled_tool() {
    let port = start("openapi", true).await;
    let reply = authorized(port, "GET", "/v1/openapi.json", "").await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let document = reply.json();
    assert!(
        document["openapi"]
            .as_str()
            .is_some_and(|version| version.starts_with("3.1"))
    );
    let paths = document["paths"].as_object().expect("paths");
    for spec in SPECS {
        let path = spec.rest_path();
        if spec.name == "batch" {
            assert!(!paths.contains_key(&path), "batch is disabled");
        } else {
            assert!(paths[&path]["post"].is_object(), "{path} has no POST");
        }
    }
    assert!(paths["/v1/status"]["get"].is_object());
    assert!(paths["/v1/usage"]["get"].is_object());
    assert_eq!(
        document["components"]["securitySchemes"]["bearerAuth"]["scheme"],
        "bearer"
    );
}

#[tokio::test]
async fn the_tool_list_carries_rest_paths_and_schemas() {
    let port = start("tools", true).await;
    let reply = authorized(port, "GET", "/v1/tools", "").await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let body = reply.json();
    let tools = body["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), SPECS.len() - 1, "every tool but batch");
    for tool in tools {
        let name = tool["name"].as_str().expect("name");
        assert_eq!(tool["restPath"], format!("/v1/{name}"));
        assert!(tool["inputSchema"].is_object(), "{name}");
        assert!(tool["annotations"].is_object(), "{name}");
    }
}
