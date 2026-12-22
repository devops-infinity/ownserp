//! Tests for the MCP handshake, the tool list, the resources, and the prompts.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

use std::sync::Arc;
use std::time::Duration;

mod common;

use common::{ScratchDir, settings_in};
use ownserp_core::{
    Metrics, OwnserpHandler, SKILL_URI, Settings, ToolContext, serve_io, skill_markdown,
    tool_definitions,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const ANSWER_WAIT: Duration = Duration::from_secs(20);
const STATELESS_VERSION: &str = "2026-07-28";
const CACHE_TTL_MS: u64 = 60_000;

struct Session {
    reader: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    metrics: Arc<Metrics>,
    settings: Settings,
    skipped_messages: Vec<Value>,
    server: tokio::task::JoinHandle<ownserp_core::Result<()>>,
    _scratch: ScratchDir,
}

impl Session {
    async fn open(label: &str, base_url: &str) -> (Self, Value) {
        let mut session = Self::connect(label, base_url);
        let initialized = session
            .request(
                0,
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "protocol-test", "version": "1"}
                }),
            )
            .await;
        session
            .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        (session, initialized)
    }

    fn connect(label: &str, base_url: &str) -> Self {
        let scratch = ScratchDir::new(label);
        let settings = settings_in(
            &scratch,
            |name| (name == "SERPER_API_KEY").then(|| "test-key".to_owned()),
            |overrides| {
                let mut built = overrides;
                built.enable_batch = Some(false);
                built
            },
        )
        .expect("settings");
        let context = ToolContext::with_base_url(settings.clone(), base_url).expect("context");
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        let metrics = handler.metrics();
        let (client_side, server_side) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(server_side);
        let server = tokio::spawn(serve_io(
            handler,
            server_read,
            server_write,
            std::future::pending(),
            std::future::pending(),
        ));
        let (client_read, client_write) = tokio::io::split(client_side);
        Self {
            reader: BufReader::new(client_read).lines(),
            writer: client_write,
            metrics,
            settings,
            skipped_messages: Vec::new(),
            server,
            _scratch: scratch,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.expect("write");
    }

    async fn answer(&mut self, id: u64) -> Value {
        loop {
            let line = tokio::time::timeout(ANSWER_WAIT, self.reader.next_line())
                .await
                .expect("an answer in time")
                .expect("read")
                .expect("a line");
            let message: Value = serde_json::from_str(&line).expect("JSON-RPC line");
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
            self.skipped_messages.push(message);
        }
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        self.answer(id).await
    }
}

fn stateless_params() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": STATELESS_VERSION,
            "io.modelcontextprotocol/clientInfo": {"name": "protocol-test", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        }
    })
}

const NO_UPSTREAM: &str = "http://127.0.0.1:9";

#[tokio::test]
async fn initialize_answers_with_the_protocol_version_and_every_capability() {
    let (_session, answer) = Session::open("initialize", NO_UPSTREAM).await;
    let result = &answer["result"];
    assert_eq!(result["protocolVersion"], "2025-11-25", "{answer}");
    assert_eq!(result["serverInfo"]["title"], "OwnSERP");
    for capability in ["tools", "resources", "prompts"] {
        assert!(
            result["capabilities"][capability].is_object(),
            "{capability} is not declared: {answer}"
        );
    }
}

#[tokio::test]
async fn a_2026_07_28_session_discovers_and_lists_with_a_private_cache() {
    let mut session = Session::connect("stateless", NO_UPSTREAM);
    let discovered = session
        .request(1, "server/discover", stateless_params())
        .await;
    let result = &discovered["result"];
    assert_eq!(result["ttlMs"], CACHE_TTL_MS, "{discovered}");
    assert!(
        result["supportedVersions"]
            .as_array()
            .is_some_and(|versions| versions.iter().any(|version| version == STATELESS_VERSION)),
        "{discovered}"
    );
    for (id, method) in [(2, "tools/list"), (3, "resources/list")] {
        let listed = session.request(id, method, stateless_params()).await;
        assert!(listed.get("error").is_none(), "{method}: {listed}");
        assert_eq!(
            listed["result"]["ttlMs"], CACHE_TTL_MS,
            "{method}: {listed}"
        );
        assert_eq!(
            listed["result"]["cacheScope"], "private",
            "{method}: {listed}"
        );
    }
}

#[tokio::test]
async fn tools_list_names_exactly_the_enabled_registry() {
    let (mut session, _) = Session::open("tools-list", NO_UPSTREAM).await;
    let answer = session.request(1, "tools/list", json!({})).await;
    let mut listed: Vec<String> = answer["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("name").to_owned())
        .collect();
    let mut enabled: Vec<String> = tool_definitions(&session.settings)
        .expect("definitions")
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    listed.sort();
    enabled.sort();
    assert_eq!(listed, enabled);
    assert!(!listed.iter().any(|name| name == "batch"));
}

#[tokio::test]
async fn resources_list_and_read_serve_the_skill() {
    let (mut session, _) = Session::open("resources", NO_UPSTREAM).await;
    let listed = session.request(1, "resources/list", json!({})).await;
    assert_eq!(
        listed["result"]["resources"][0]["uri"], SKILL_URI,
        "{listed}"
    );
    let read = session
        .request(2, "resources/read", json!({"uri": SKILL_URI}))
        .await;
    assert_eq!(
        read["result"]["contents"][0]["text"].as_str(),
        Some(skill_markdown())
    );
    let missing = session
        .request(
            3,
            "resources/read",
            json!({"uri": "skill://ownserp/other.md"}),
        )
        .await;
    assert_eq!(missing["error"]["code"], -32002);
}

#[tokio::test]
async fn prompts_list_and_get_serve_the_four_prompts() {
    let (mut session, _) = Session::open("prompts", NO_UPSTREAM).await;
    let listed = session.request(1, "prompts/list", json!({})).await;
    let names: Vec<&str> = listed["result"]["prompts"]
        .as_array()
        .expect("prompts")
        .iter()
        .filter_map(|prompt| prompt["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "find_sources",
            "local_business_lookup",
            "research_question",
            "check_budget"
        ]
    );
    let got = session
        .request(
            2,
            "prompts/get",
            json!({
                "name": "local_business_lookup",
                "arguments": {"what": "bakery", "where": "Dhaka"}
            }),
        )
        .await;
    let text = got["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("prompt text");
    assert!(
        text.contains("locations tool") && text.contains("places tool"),
        "{text}"
    );
    let unknown = session
        .request(3, "prompts/get", json!({"name": "no_such_prompt"}))
        .await;
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    let missing_argument = session
        .request(
            4,
            "prompts/get",
            json!({"name": "find_sources", "arguments": {}}),
        )
        .await;
    assert_eq!(missing_argument["error"]["code"], -32602);
}

#[tokio::test]
async fn an_unknown_or_disabled_tool_is_a_protocol_error_with_the_code_in_data() {
    let (mut session, _) = Session::open("unknown-tool", NO_UPSTREAM).await;
    let unknown = session
        .request(
            1,
            "tools/call",
            json!({"name": "no_such_tool", "arguments": {}}),
        )
        .await;
    assert!(unknown.get("result").is_none(), "{unknown}");
    assert_eq!(unknown["error"]["code"], -32602);
    assert_eq!(unknown["error"]["data"]["code"], "ownserp.tool_not_found");
    assert!(unknown["error"]["data"]["remedy"].is_string());
    let disabled = session
        .request(2, "tools/call", json!({"name": "batch", "arguments": {}}))
        .await;
    assert_eq!(disabled["error"]["code"], -32602, "{disabled}");
    assert_eq!(disabled["error"]["data"]["code"], "ownserp.tool_disabled");
}

#[tokio::test]
async fn the_free_usage_tool_returns_structured_content() {
    let (mut session, _) = Session::open("usage", NO_UPSTREAM).await;
    let answer = session
        .request(1, "tools/call", json!({"name": "usage", "arguments": {}}))
        .await;
    let result = &answer["result"];
    assert_ne!(result["isError"], true, "{answer}");
    assert!(result["structuredContent"]["calls"].is_u64(), "{answer}");
    assert!(result["structuredContent"]["credits"].is_u64(), "{answer}");
}

#[tokio::test]
async fn a_cancelled_in_flight_call_ends_promptly() {
    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"organic": []}))
                .set_delay(Duration::from_secs(60)),
        )
        .mount(&upstream)
        .await;
    let (mut session, _) = Session::open("cancel", &upstream.uri()).await;
    session
        .send(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": "search", "arguments": {"q": "slow"}}
        }))
        .await;
    let started = std::time::Instant::now();
    while session.metrics.snapshot().2 == 0 {
        assert!(started.elapsed() < ANSWER_WAIT, "the call never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session
        .send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 7, "reason": "the user stopped it"}
        }))
        .await;
    let cancelled_at = std::time::Instant::now();
    while session.metrics.snapshot().2 != 0 {
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(3),
            "the cancelled call is still running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let next = session
        .request(8, "tools/call", json!({"name": "usage", "arguments": {}}))
        .await;
    assert_eq!(next["id"], 8, "{next}");
    assert!(
        !session
            .skipped_messages
            .iter()
            .any(|message| message["id"] == 7),
        "a cancelled request must not be answered: {:?}",
        session.skipped_messages
    );
    assert_ne!(next["result"]["isError"], true, "{next}");
}

#[tokio::test]
async fn closing_stdin_mid_call_records_the_row_before_the_server_returns() {
    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"organic": [], "credits": 1}))
                .set_delay(Duration::from_millis(500)),
        )
        .mount(&upstream)
        .await;
    let (mut session, _) = Session::open("stdin-closed", &upstream.uri()).await;
    session
        .send(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": "search", "arguments": {"q": "slow"}}
        }))
        .await;
    let started = std::time::Instant::now();
    while session.metrics.snapshot().2 == 0 {
        assert!(started.elapsed() < ANSWER_WAIT, "the call never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session.writer.shutdown().await.expect("close stdin");
    tokio::time::timeout(ANSWER_WAIT, &mut session.server)
        .await
        .expect("the server returns once stdin closes")
        .expect("the server task")
        .expect("a clean session end");
    let ledger = ownserp_core::ledger_file_path(session.settings.ledger_dir());
    let text = std::fs::read_to_string(&ledger).expect("the ledger exists");
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("row"))
        .collect();
    assert_eq!(rows.len(), 1, "{text}");
    assert_eq!(rows[0]["tool"], "search", "{text}");
    assert_eq!(rows[0]["credits_estimated"], 1, "{text}");
    assert_eq!(
        rows[0]["credits_actual"], 1,
        "the session drains the call, so the reported credits are booked: {text}"
    );
    assert_eq!(rows[0]["status"], "ok", "{text}");
    assert_eq!(
        ownserp_core::verify(&ledger).expect("the chain verifies"),
        1
    );
}
