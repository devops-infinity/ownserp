use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};

use super::{OwnserpHandler, serve_io};
use crate::config::test_support::settings_in;
use crate::config::{Overrides, Settings};
use crate::scratch_dir::ScratchDir;
use crate::tools::ToolContext;

const NO_UPSTREAM: &str = "http://127.0.0.1:9";
const ANSWER_WAIT: Duration = Duration::from_secs(20);

pub(crate) fn test_settings(
    scratch: &ScratchDir,
    env: &[(&str, &str)],
    enable_batch: bool,
) -> Settings {
    settings_in(scratch, env, |overrides| Overrides {
        enable_batch: Some(enable_batch),
        ..overrides
    })
}

pub(crate) struct McpClient {
    reader: Lines<BufReader<ReadHalf<DuplexStream>>>,
    writer: WriteHalf<DuplexStream>,
    pub(crate) handler: OwnserpHandler,
    pub(crate) skipped_messages: Vec<Value>,
    pub(crate) scratch: ScratchDir,
}

impl McpClient {
    pub(crate) async fn open(label: &str, enable_batch: bool) -> Self {
        Self::open_with(label, NO_UPSTREAM, enable_batch, json!({})).await
    }

    pub(crate) async fn open_with(
        label: &str,
        base_url: &str,
        enable_batch: bool,
        capabilities: Value,
    ) -> Self {
        let scratch = ScratchDir::new(label);
        let settings = test_settings(&scratch, &[("SERPER_API_KEY", "test-key")], enable_batch);
        let context = ToolContext::with_base_url(settings, base_url).expect("context");
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        let (client_side, server_side) = tokio::io::duplex(1 << 20);
        let (server_read, server_write) = tokio::io::split(server_side);
        tokio::spawn(serve_io(
            handler.clone(),
            server_read,
            server_write,
            std::future::pending(),
            std::future::pending(),
        ));
        let (client_read, client_write) = tokio::io::split(client_side);
        let mut client = Self {
            reader: BufReader::new(client_read).lines(),
            writer: client_write,
            handler,
            skipped_messages: Vec::new(),
            scratch,
        };
        let initialized = client
            .request(
                0,
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": capabilities,
                    "clientInfo": {"name": "server-test", "version": "1"}
                }),
            )
            .await;
        assert!(initialized.get("result").is_some(), "{initialized}");
        client
            .send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        client
    }

    pub(crate) async fn send_raw(&mut self, line: &[u8]) {
        self.writer.write_all(line).await.expect("write");
    }

    pub(crate) async fn close_input(&mut self) {
        self.writer.shutdown().await.expect("close");
    }

    pub(crate) async fn send(&mut self, message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.send_raw(line.as_bytes()).await;
    }

    pub(crate) async fn next_message(&mut self) -> Value {
        let line = tokio::time::timeout(ANSWER_WAIT, self.reader.next_line())
            .await
            .expect("a message in time")
            .expect("read")
            .expect("a line");
        serde_json::from_str(&line).expect("a JSON-RPC line")
    }

    pub(crate) async fn answer(&mut self, id: u64) -> Value {
        loop {
            let message = self.next_message().await;
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
            self.skipped_messages.push(message);
        }
    }

    pub(crate) async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        self.answer(id).await
    }
}
