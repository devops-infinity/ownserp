#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

use ownserp_core::{Settings, serve_http};

mod live_server;

use live_server::{Reply, ScratchDir, TOKEN, exchange, request, serving_settings, start};

const OTHER_TOKEN: &str = "ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210zyxw";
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
    assert!(!reply.text().contains(OTHER_TOKEN));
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
