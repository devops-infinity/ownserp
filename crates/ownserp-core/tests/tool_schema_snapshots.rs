//! Snapshot tests for the tool schemas and the OpenAPI document.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

use ownserp_core::{SPECS, tool_catalog};
use serde_json::{Value, json};

mod common;
mod live_server;

use live_server::{TOKEN, exchange, request, start};

#[test]
fn every_tool_schema_matches_its_snapshot() {
    let tools = tool_catalog().expect("catalog");
    assert_eq!(tools.len(), SPECS.len(), "the catalog lists every spec");
    for tool in tools {
        let name = tool.name.to_string();
        let contract = json!({
            "inputSchema": Value::Object(tool.input_schema.as_ref().clone()),
            "outputSchema": tool
                .output_schema
                .as_ref()
                .map(|schema| Value::Object(schema.as_ref().clone())),
        });
        insta::assert_json_snapshot!(format!("tool_schema_{name}"), contract);
    }
}

#[tokio::test]
async fn the_openapi_document_matches_its_snapshot() {
    let server = start("openapi-snapshot", false, |name| {
        (name == "OWNSERP_BEARER_TOKENS").then(|| format!("snap:{TOKEN}"))
    })
    .await;
    let port = server.port;
    let bearer = format!("Bearer {TOKEN}");
    let reply = exchange(
        port,
        &request(
            port,
            "GET",
            "/v1/openapi.json",
            &[("Authorization", bearer.as_str())],
        ),
    )
    .await
    .expect("http exchange");
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(
        reply
            .header("content-type")
            .is_some_and(|value| value.starts_with("application/json")),
        "{:?}",
        reply.header("content-type")
    );
    let mut document = reply.json();
    assert_eq!(document["info"]["version"], ownserp_core::VERSION);
    document["info"]["version"] = json!("[version]");
    let text = document.to_string();
    assert!(!text.contains(TOKEN), "the token leaked into the document");
    assert!(
        !text.contains("127.0.0.1"),
        "the bind address leaked into the document"
    );
    insta::assert_json_snapshot!("openapi_document", document);
}
