#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use ownserp_core::{Settings, serve_http};

mod live_server;

use live_server::{Reply, TOKEN, exchange, free_port, request, serve, serving_settings};

const OTHER_TOKEN: &str = "ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210zyxw";
const WRONG_TOKEN: &str = "wrong-wrong-wrong-wrong-wrong-wrong-wrong";
const PROBLEM: &str = "application/problem+json";

fn load(label: &str, port: u16, env: &[(&str, String)]) -> ownserp_core::Result<Settings> {
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    serving_settings(label, port, move |name| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    })
}

async fn start(label: &str, env: &[(&str, String)]) -> u16 {
    let port = free_port();
    let settings = load(label, port, env).expect("settings load");
    serve(settings, port).await;
    port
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

fn assert_locked(reply: &Reply) {
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert_eq!(reply.header("content-type"), Some(PROBLEM));
    assert_eq!(reply.json()["code"], "ownserp.auth_rate_limited");
    let retry_after: u64 = reply
        .header("retry-after")
        .and_then(|value| value.parse().ok())
        .expect("retry-after");
    assert!((1..=30).contains(&retry_after), "{retry_after}");
}

#[tokio::test]
async fn wrong_tokens_from_fresh_connections_lock_the_address() {
    let port = start("lockout", &[named_tokens()]).await;
    let wrong = format!("Bearer {WRONG_TOKEN}");
    for attempt in 1..=5 {
        let reply = get(port, "/v1/tools", &[("Authorization", &wrong)]).await;
        assert_eq!(reply.status, 401, "attempt {attempt}: {}", reply.text());
    }
    assert_locked(&get(port, "/v1/tools", &[("Authorization", &wrong)]).await);
    assert_locked(&get(port, "/v1/tools", &[]).await);
    let right = format!("Bearer {TOKEN}");
    let admitted = get(port, "/v1/tools", &[("Authorization", &right)]).await;
    assert_eq!(admitted.status, 200, "{}", admitted.text());
    let metrics = get(port, "/metrics", &[("Authorization", &right)]).await;
    let body = metrics.json();
    assert_eq!(body["auth"]["lockouts"], 1);
    assert_eq!(body["auth"]["failures"], 5);
    assert_eq!(body["auth"]["lockedRefusals"], 2);
    assert_eq!(body["callers"]["ci"]["requests"], 2);
    assert!(!metrics.text().contains(TOKEN));
}

#[tokio::test]
async fn a_trusted_proxy_names_each_client_for_the_lockout() {
    let port = start(
        "trusted",
        &[
            named_tokens(),
            ("OWNSERP_TRUSTED_PROXIES", "127.0.0.1/32".to_owned()),
        ],
    )
    .await;
    let wrong = format!("Bearer {WRONG_TOKEN}");
    let headers = |client: &'static str| {
        [
            ("Authorization", wrong.as_str()),
            ("X-Forwarded-For", client),
        ]
    };
    for _ in 0..5 {
        let reply = get(port, "/v1/tools", &headers("198.51.100.20")).await;
        assert_eq!(reply.status, 401, "{}", reply.text());
    }
    assert_locked(&get(port, "/v1/tools", &headers("198.51.100.20")).await);
    let neighbor = get(port, "/v1/tools", &headers("198.51.100.21")).await;
    assert_eq!(neighbor.status, 401, "{}", neighbor.text());
}

#[tokio::test]
async fn a_forwarded_header_from_an_untrusted_peer_is_ignored() {
    let port = start("untrusted", &[named_tokens()]).await;
    let wrong = format!("Bearer {WRONG_TOKEN}");
    for index in 0..5 {
        let client = format!("198.51.100.{index}");
        let reply = get(
            port,
            "/v1/tools",
            &[("Authorization", &wrong), ("X-Forwarded-For", &client)],
        )
        .await;
        assert_eq!(reply.status, 401);
    }
    assert_locked(
        &get(
            port,
            "/v1/tools",
            &[
                ("Authorization", &wrong),
                ("X-Forwarded-For", "203.0.113.99"),
            ],
        )
        .await,
    );
}

#[tokio::test]
async fn probes_answer_without_a_token_and_carry_the_security_headers() {
    let port = start(
        "probes",
        &[named_tokens(), ("SERPER_API_KEY", "test-key".to_owned())],
    )
    .await;
    for path in ["/healthz", "/startupz", "/readyz"] {
        let reply = get(port, path, &[]).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        assert_eq!(reply.header("x-frame-options"), Some("DENY"), "{path}");
        assert_eq!(
            reply.header("referrer-policy"),
            Some("no-referrer"),
            "{path}"
        );
        assert_eq!(
            reply.header("x-content-type-options"),
            Some("nosniff"),
            "{path}"
        );
    }
    let refused = get(port, "/metrics", &[]).await;
    assert_eq!(refused.status, 401);
    assert_eq!(refused.header("x-frame-options"), Some("DENY"));
}

#[tokio::test]
async fn a_repeated_host_header_is_a_host_refused_problem() {
    let port = start("hosts", &[]).await;
    let raw = format!(
        "GET /v1/tools HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    let reply = exchange(port, &raw).await.expect("http exchange");
    assert_eq!(reply.status, 403, "{}", reply.text());
    assert_eq!(reply.json()["code"], "ownserp.host_refused");
}

#[tokio::test]
async fn metrics_report_routes_status_classes_and_the_ledger() {
    let port = start("metrics", &[named_tokens()]).await;
    let ops = format!("Bearer {OTHER_TOKEN}");
    assert_eq!(
        get(port, "/v1/usage", &[("Authorization", &ops)])
            .await
            .status,
        200
    );
    let reply = get(port, "/metrics", &[("Authorization", &ops)]).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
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
        "callers",
        "ledger",
    ] {
        assert!(body.get(member).is_some(), "{member} is missing");
    }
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
}

#[tokio::test]
async fn a_bare_bearer_token_is_refused_at_startup() {
    let error = load(
        "bare",
        free_port(),
        &[("OWNSERP_BEARER_TOKENS", TOKEN.to_owned())],
    )
    .expect_err("a token with no name must be refused");
    let text = error.to_string();
    assert!(text.contains("has no name"), "{text}");
    assert!(!text.contains(TOKEN), "{text}");
}

#[tokio::test]
async fn a_short_named_token_is_refused_before_the_server_binds() {
    let settings = load(
        "short",
        free_port(),
        &[("OWNSERP_BEARER_TOKENS", "ci:short".to_owned())],
    )
    .expect("settings load");
    let error = serve_http(settings).await.expect_err("must fail");
    let text = error.to_string();
    assert!(text.contains("bearer token ci"), "{text}");
    assert!(!text.contains("short;"), "{text}");
}
