//! Tests for the HTTP server's metrics, rate limits, and operations routes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

use std::time::Duration;

use ownserp_core::{Settings, serve_http, serve_http_on};
use tokio::net::TcpListener;

mod common;
mod live_server;

use common::{ScratchDir, settings_in};
use live_server::{Reply, TOKEN, exchange, request, serving_settings, start, start_with_profile};

const OTHER_TOKEN: &str = "ZQYRXSWTVU9081726354zqyrxswtvuJAIBHCGDFE";
const UNBOUND_PORT: u16 = 0;

fn env_lookup(env: &[(&str, String)]) -> impl Fn(&str) -> Option<String> + use<> {
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    move |name| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }
}

fn load(scratch: &ScratchDir, env: &[(&str, String)]) -> ownserp_core::Result<Settings> {
    serving_settings(scratch, UNBOUND_PORT, false, env_lookup(env))
}

fn named_tokens() -> (&'static str, String) {
    (
        "OWNSERP_BEARER_TOKENS",
        format!("ci:{TOKEN},ops:{OTHER_TOKEN}"),
    )
}

async fn get(port: u16, path: &str, headers: &[(&str, &str)]) -> Reply {
    exchange(port, &request(port, "GET", path, headers))
        .await
        .expect("http exchange")
}

#[tokio::test]
async fn metrics_report_routes_status_classes_and_the_ledger() {
    let server = start("metrics", false, env_lookup(&[named_tokens()])).await;
    let port = server.port;
    let ops = format!("Bearer {OTHER_TOKEN}");
    assert_eq!(
        get(port, "/v1/usage", &[("Authorization", &ops)])
            .await
            .status,
        200
    );
    let reply = get(port, "/metrics", &[("Authorization", &ops)]).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        reply
            .header("content-type")
            .is_some_and(|value| value.starts_with("application/json")),
        "{:?}",
        reply.header("content-type")
    );
    let body = reply.json();
    for member in [
        "calls",
        "errors",
        "inflight",
        "byTool",
        "routes",
        "statusClasses",
        "refusedConnections",
        "auth",
        "rateLimited",
        "callers",
        "ledger",
    ] {
        assert!(body.get(member).is_some(), "{member} is missing");
    }
    assert_eq!(body["rateLimited"], 0);
    assert_eq!(body["routes"]["/v1/usage"]["requests"], 1);
    assert!(
        body["routes"]["/healthz"]["requests"]
            .as_u64()
            .is_some_and(|count| count >= 1)
    );
    assert!(
        body["statusClasses"]["2xx"]
            .as_u64()
            .is_some_and(|count| count >= 2)
    );
    assert_eq!(body["callers"]["ops"]["toolCalls"], 1);
    assert_eq!(body["ledger"]["healthy"], true);
    assert!(body["ledger"]["creditsSpent"].is_u64());
    assert!(!reply.text().contains(OTHER_TOKEN));
}

#[tokio::test]
async fn a_locked_address_cannot_test_a_static_token_until_the_lock_ends() {
    let server = start("lockout-valid-token", false, env_lookup(&[named_tokens()])).await;
    let port = server.port;
    let wrong = [("Authorization", "Bearer wrong")];
    for _ in 0..5 {
        assert_eq!(get(port, "/v1/usage", &wrong).await.status, 401);
    }
    let ci = format!("Bearer {TOKEN}");
    for _ in 0..3 {
        let refused = get(port, "/v1/usage", &wrong).await;
        assert_eq!(refused.status, 429, "{}", refused.text());
        assert_eq!(refused.json()["code"], "ownserp.auth_rate_limited");
        assert_eq!(
            refused.json()["retryAfterSecs"].as_u64(),
            refused
                .header("retry-after")
                .and_then(|value| value.parse().ok()),
            "the body and the header name one wait"
        );
        let valid = get(port, "/v1/usage", &[("Authorization", &ci)]).await;
        assert_eq!(valid.status, 429, "{}", valid.text());
        assert_eq!(valid.json()["code"], "ownserp.auth_rate_limited");
    }
    assert_eq!(get(port, "/v1/usage", &[]).await.status, 429);
}

#[tokio::test]
async fn a_weak_static_token_is_refused_on_loopback() {
    let scratch = ScratchDir::new("weak-loopback");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let settings = load(
        &scratch,
        &[("OWNSERP_BEARER_TOKENS", format!("ci:{}", "a".repeat(40)))],
    )
    .expect("settings load");
    let text = serve_http_on(listener, settings)
        .await
        .expect_err("must fail")
        .to_string();
    assert!(
        text.contains("bearer token ci has fewer than 10 distinct characters"),
        "{text}"
    );
}

#[tokio::test]
async fn a_caller_past_its_rate_limit_gets_429_with_retry_after() {
    let server = start_with_profile(
        "rate-limit",
        false,
        "rate_limit_per_minute = 1\n",
        env_lookup(&[named_tokens()]),
    )
    .await;
    let port = server.port;
    let ci = format!("Bearer {TOKEN}");
    let ops = format!("Bearer {OTHER_TOKEN}");
    for _ in 0..10 {
        let reply = get(port, "/v1/usage", &[("Authorization", &ci)]).await;
        assert_eq!(reply.status, 200, "{}", reply.text());
    }
    let refused = get(port, "/v1/usage", &[("Authorization", &ci)]).await;
    assert_eq!(refused.status, 429, "{}", refused.text());
    let retry_after: u64 = refused
        .header("retry-after")
        .and_then(|value| value.parse().ok())
        .expect("retry-after");
    assert!((1..=60).contains(&retry_after), "{retry_after}");
    assert_eq!(refused.json()["code"], "ownserp.rate_limited");
    assert_eq!(get(port, "/healthz", &[]).await.status, 200);
    let metrics = get(port, "/metrics", &[("Authorization", &ops)]).await;
    let body = metrics.json();
    assert_eq!(body["rateLimited"], 1);
    assert_eq!(body["callers"]["ci"]["refused"], 1);
}

#[test]
fn a_bare_bearer_token_is_refused_at_startup() {
    let scratch = ScratchDir::new("bare");
    let error = load(&scratch, &[("OWNSERP_BEARER_TOKENS", TOKEN.to_owned())])
        .expect_err("a token with no name must be refused");
    let text = error.to_string();
    assert!(text.contains("has no name"), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn a_short_named_token_is_refused_before_the_server_binds() {
    let scratch = ScratchDir::new("short");
    let settings = load(
        &scratch,
        &[("OWNSERP_BEARER_TOKENS", "ci:short".to_owned())],
    )
    .expect("settings load");
    let error = serve_http(settings).await.expect_err("must fail");
    let text = error.to_string();
    assert!(text.contains("bearer token ci"), "{text}");
    assert!(!text.contains("short;"), "{text}");
}

fn open_bind_settings(
    scratch: &ScratchDir,
    port: u16,
    env: &[(&str, String)],
) -> ownserp_core::Result<Settings> {
    settings_in(scratch, env_lookup(env), |overrides| {
        let mut built = overrides;
        built.http = Some(true);
        built.bind = Some(format!("0.0.0.0:{port}"));
        built
    })
}

async fn healthz_answers(port: u16) -> bool {
    for _ in 0..100 {
        if let Ok(reply) = exchange(port, &request(port, "GET", "/healthz", &[])).await
            && reply.status == 200
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn spend_cap_an_open_bind_without_a_budget_is_refused_before_the_server_binds() {
    let scratch = ScratchDir::new("spend-cap-open");
    let settings =
        open_bind_settings(&scratch, UNBOUND_PORT, &[named_tokens()]).expect("settings load");
    let text = serve_http(settings)
        .await
        .expect_err("must fail")
        .to_string();
    assert!(text.contains("needs a spending cap"), "{text}");
    assert!(
        text.contains("session_budget_credits profile key"),
        "{text}"
    );
    assert!(
        text.contains("per_call_credit_ceiling profile key"),
        "{text}"
    );
    assert!(!text.contains(TOKEN), "{text}");

    let settings = open_bind_settings(&scratch, UNBOUND_PORT, &[]).expect("settings load");
    let text = serve_http(settings)
        .await
        .expect_err("must fail")
        .to_string();
    assert!(
        text.contains("needs a bearer token on every bind"),
        "{text}"
    );
    assert!(text.contains("needs a spending cap"), "{text}");
}

#[tokio::test]
async fn spend_cap_an_open_bind_with_a_budget_starts() {
    let scratch = ScratchDir::new("spend-cap-budget");
    std::fs::write(scratch.profile(), "session_budget_credits = 500\n").expect("profile");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let settings = open_bind_settings(&scratch, port, &[named_tokens()]).expect("settings load");
    assert!(settings.serve_refusals().is_empty());
    let server = tokio::spawn(serve_http_on(listener, settings));
    assert!(
        healthz_answers(port).await,
        "the capped server did not start"
    );
    server.abort();
}

#[tokio::test]
async fn review_a_loopback_listener_with_an_outside_host_is_refused_without_a_budget() {
    let scratch = ScratchDir::new("review-outside-host-loopback");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let settings = load(
        &scratch,
        &[
            named_tokens(),
            ("OWNSERP_ALLOWED_HOSTS", "search.example.com".to_owned()),
        ],
    )
    .expect("settings load");
    let text = serve_http_on(listener, settings)
        .await
        .expect_err("must fail")
        .to_string();
    assert!(
        text.contains("OWNSERP_ALLOWED_HOSTS names the host search.example.com"),
        "{text}"
    );
    assert!(text.contains("needs a spending cap"), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn spend_cap_a_loopback_bind_without_a_budget_starts() {
    let scratch = ScratchDir::new("spend-cap-loopback");
    let settings = load(&scratch, &[named_tokens()]).expect("settings load");
    assert!(!settings.spending_is_capped());
    assert!(settings.serve_refusals().is_empty());
    let server = start(
        "spend-cap-loopback-live",
        false,
        env_lookup(&[named_tokens()]),
    )
    .await;
    assert_eq!(get(server.port, "/healthz", &[]).await.status, 200);
}

#[tokio::test]
async fn the_http_server_refuses_to_start_on_loopback_without_a_token_and_names_the_command() {
    let scratch = ScratchDir::new("require-default");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let settings = load(&scratch, &[]).expect("settings load");
    let text = serve_http_on(listener, settings)
        .await
        .expect_err("must fail")
        .to_string();
    for expected in [
        "serve --http needs a bearer token on every bind",
        "ownserp token create <name>",
        "the stdio transport (ownserp serve without --http) needs no token",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(!text.contains("require_token"), "{text}");
}

#[tokio::test]
async fn a_loopback_server_refuses_a_request_without_a_token() {
    let server = start("loopback-refuses", false, env_lookup(&[named_tokens()])).await;
    let refused = get(server.port, "/v1/usage", &[]).await;
    assert_eq!(refused.status, 401);
    assert_eq!(refused.json()["code"], "ownserp.unauthorized");
    assert_eq!(refused.header("www-authenticate"), Some("Bearer"));
    assert_eq!(get(server.port, "/healthz", &[]).await.status, 200);
}

fn mcp_list(port: u16, bearer: &str) -> String {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#;
    format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {bearer}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn a_store_token_opens_the_rest_and_mcp_routes_and_a_revoked_one_does_not() {
    let store_dir = ScratchDir::new("store-live-server");
    let store = store_dir.join("config").join("tokens.json");
    let now = ownserp_core::unix_now();
    let active = ownserp_core::create_token(&store, "agent", None, now, &[]).expect("create");
    let revoked = ownserp_core::create_token(&store, "old", None, now, &[]).expect("create");
    ownserp_core::revoke_token(&store, "old", now).expect("revoke");
    let active = secrecy_text(active.token());
    let revoked = secrecy_text(revoked.token());
    let server = start(
        "store-live-server",
        false,
        env_lookup(&[("OWNSERP_TOKEN_STORE", store.display().to_string())]),
    )
    .await;
    let port = server.port;
    let bearer = format!("Bearer {active}");
    assert_eq!(
        get(port, "/v1/usage", &[("Authorization", &bearer)])
            .await
            .status,
        200
    );
    let listed = exchange(port, &mcp_list(port, &active)).await.expect("mcp");
    assert_eq!(listed.status, 200, "{}", listed.text());
    assert!(listed.text().contains("\"tools\""), "{}", listed.text());
    let old = format!("Bearer {revoked}");
    let refused = get(port, "/v1/usage", &[("Authorization", &old)]).await;
    assert_eq!(refused.status, 401);
    assert_eq!(refused.json()["code"], "ownserp.unauthorized");
    let refused_mcp = exchange(port, &mcp_list(port, &revoked))
        .await
        .expect("mcp");
    assert_eq!(refused_mcp.status, 401);
    let metrics = get(port, "/metrics", &[("Authorization", &bearer)])
        .await
        .json();
    assert_eq!(metrics["callers"]["agent"]["requests"], 3, "{metrics}");
    assert_eq!(metrics["auth"]["revokedTokens"], 2, "{metrics}");
    assert!(!metrics.to_string().contains(&active));
}

fn secrecy_text(secret: &ownserp_core::SecretString) -> String {
    use secrecy::ExposeSecret;
    secret.expose_secret().to_owned()
}
