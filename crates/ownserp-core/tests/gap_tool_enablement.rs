#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::atomic::{AtomicU32, Ordering};

use ownserp_core::{CancellationToken, Overrides, OwnserpHandler, Settings, tool_catalog};
use serde_json::{Map, Value, json};

mod live_server;

use live_server::{Reply, TOKEN, exchange, free_port, serve, serving_settings};

const DISABLED: &str = "ownserp.tool_disabled";
const UNKNOWN: &str = "ownserp.tool_not_found";
const UNKNOWN_TOOL: &str = "no_such_tool";
const PROBLEM: &str = "application/problem+json";

static SERIAL: AtomicU32 = AtomicU32::new(0);

fn tokens(name: &str) -> Option<String> {
    (name == "OWNSERP_BEARER_TOKENS").then(|| format!("gap:{TOKEN}"))
}

fn batch_enabled_settings(port: u16) -> Settings {
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ownserp-gap-enable-{}-{serial}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let profile = dir.join("profile.toml");
    std::fs::write(&profile, "").expect("profile");
    Settings::load_with_keychain(
        Overrides {
            http: Some(true),
            bind: Some(format!("127.0.0.1:{port}")),
            profile: Some(profile),
            ledger_dir: Some(dir),
            cache_ttl_secs: Some(0),
            enable_batch: Some(true),
            ..Overrides::default()
        },
        tokens,
        || Ok(None),
    )
    .expect("settings load")
}

fn settings_for(batch: bool, port: u16) -> Settings {
    if batch {
        batch_enabled_settings(port)
    } else {
        serving_settings("gap-disable", port, tokens).expect("settings load")
    }
}

async fn post(port: u16, path: &str, extra: &[(&str, &str)], body: &str) -> Reply {
    let mut raw = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    exchange(port, &raw).await.expect("http exchange")
}

async fn mcp(port: u16, id: u64, method: &str, params: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let reply = post(
        port,
        "/mcp",
        &[("Accept", "application/json, text/event-stream")],
        &body.to_string(),
    )
    .await;
    assert_eq!(reply.status, 200, "{method}: {}", reply.text());
    reply.json()
}

async fn mcp_call_code(port: u16, name: &str) -> Option<String> {
    let answer = mcp(
        port,
        7,
        "tools/call",
        json!({ "name": name, "arguments": {} }),
    )
    .await;
    if let Some(error) = answer.get("error") {
        return error["data"]["code"].as_str().map(str::to_owned);
    }
    answer["result"]["structuredContent"]["code"]
        .as_str()
        .map(str::to_owned)
}

async fn mcp_lists(port: u16, name: &str) -> bool {
    let answer = mcp(port, 3, "tools/list", json!({})).await;
    answer["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .any(|tool| tool["name"] == name)
}

async fn rest_code(port: u16, name: &str) -> (u16, Option<String>) {
    let reply = post(port, &format!("/v1/{name}"), &[], "{}").await;
    let code = (reply.header("content-type") == Some(PROBLEM))
        .then(|| reply.json()["code"].as_str().map(str::to_owned))
        .flatten();
    (reply.status, code)
}

async fn rest_lists(port: u16, name: &str) -> bool {
    let bearer = format!("Bearer {TOKEN}");
    let reply = exchange(
        port,
        &live_server::request(port, "GET", "/v1/tools", &[("Authorization", &bearer)]),
    )
    .await
    .expect("http exchange");
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply.json()["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .any(|tool| tool["name"] == name)
}

async fn cli_code(settings: Settings, name: &str) -> Option<String> {
    let handler = OwnserpHandler::new(settings).expect("handler");
    let result = handler
        .invoke(name, Some(&Map::new()), &CancellationToken::new())
        .await;
    let value = serde_json::to_value(&result).expect("result json");
    value["structuredContent"]["code"]
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn unknown_and_disabled_tools_answer_the_same_way_on_every_surface() {
    let catalog: Vec<String> = tool_catalog()
        .expect("catalog")
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert!(catalog.iter().any(|name| name == "batch"));
    assert!(!catalog.iter().any(|name| name == UNKNOWN_TOOL));
    for batch in [false, true] {
        let port = free_port();
        let settings = settings_for(batch, port);
        serve(settings.clone(), port).await;
        let class = if batch { "enabled" } else { "disabled" };

        assert_eq!(mcp_lists(port, "batch").await, batch, "mcp list, {class}");
        let mcp_batch = mcp_call_code(port, "batch").await;
        let mcp_unknown = mcp_call_code(port, UNKNOWN_TOOL).await;
        assert_eq!(mcp_unknown.as_deref(), Some(UNKNOWN), "mcp, {class}");

        assert_eq!(rest_lists(port, "batch").await, batch, "rest list, {class}");
        let (rest_batch_status, rest_batch) = rest_code(port, "batch").await;
        let (rest_unknown_status, rest_unknown) = rest_code(port, UNKNOWN_TOOL).await;
        assert_eq!(rest_unknown_status, 404, "rest, {class}");
        assert_eq!(rest_unknown.as_deref(), Some(UNKNOWN), "rest, {class}");

        let cli_batch = cli_code(settings.clone(), "batch").await;
        let cli_unknown = cli_code(settings, UNKNOWN_TOOL).await;
        assert_eq!(cli_unknown.as_deref(), Some(UNKNOWN), "cli, {class}");

        if batch {
            for (surface, code) in [
                ("mcp", &mcp_batch),
                ("rest", &rest_batch),
                ("cli", &cli_batch),
            ] {
                assert!(
                    code.is_some(),
                    "{surface}, {class}: an empty call is still refused"
                );
                assert_ne!(code.as_deref(), Some(DISABLED), "{surface}, {class}");
                assert_ne!(code.as_deref(), Some(UNKNOWN), "{surface}, {class}");
            }
            assert_ne!(rest_batch_status, 403, "rest, {class}");
            assert_ne!(rest_batch_status, 404, "rest, {class}");
        } else {
            for (surface, code) in [
                ("mcp", &mcp_batch),
                ("rest", &rest_batch),
                ("cli", &cli_batch),
            ] {
                assert_eq!(code.as_deref(), Some(DISABLED), "{surface}, {class}");
            }
            assert_eq!(rest_batch_status, 403, "rest, {class}");
        }
    }
}
