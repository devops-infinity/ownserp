use std::future::Future;
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::transport::stdio;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::http::watchdog::Watchdog;
use super::signals::StopRequests;
use super::{OwnserpHandler, StartFault, broken_start, live_serving};
use crate::config::Settings;
use crate::error::{Error, Result};

const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const BYTE_ORDER_MARK: &[u8] = &[0xEF, 0xBB, 0xBF];
const PIPE_BYTES: usize = 64 * 1024;
const QUEUED_LINES: usize = 64;
const STALL_TELL_SECS: u64 = 120;
const MAX_PARSE_REASON_CHARS: usize = 200;

/// Serves MCP over stdin and stdout until the client disconnects or a shutdown signal arrives. With a fault, only usage and status work until the settings can be used.
pub async fn serve_stdio(settings: Settings, fault: Option<StartFault>) -> Result<()> {
    let stops = StopRequests::listen();
    let deadline = crate::client::call_deadline(settings.request_timeout_secs());
    let handler = tokio::select! {
        handler = OwnserpHandler::start(settings, deadline) => handler,
        () = stops.first.cancelled() => return Ok(()),
    };
    let handler = match (handler, fault) {
        (Ok(handler), None) => handler,
        (Ok(handler), Some(fault)) => handler.with_start_fault(fault),
        (Err(error), _) => return broken_start::serve(error, stops.first.cancelled()).await,
    };
    live_serving::keep_fresh(&handler);
    let served = handler.clone();
    let ledger_dir = handler.context().settings.ledger_dir().to_path_buf();
    let _watchdog = Watchdog::telling(Duration::from_secs(STALL_TELL_SECS), ledger_dir);
    let (reader, writer) = stdio();
    serve_io(
        handler,
        reader,
        writer,
        stops.first.cancelled(),
        stops.second.cancelled(),
    )
    .await?;
    served.live.fault_error().map_or(Ok(()), Err)
}

#[doc(hidden)]
pub async fn serve_io<R, W>(
    handler: OwnserpHandler,
    reader: R,
    writer: W,
    shutdown: impl Future<Output = ()>,
    second_shutdown: impl Future<Output = ()>,
) -> Result<()>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let flusher = handler.clone();
    let output_closed = CancellationToken::new();
    let (to_server, server_input) = tokio::io::duplex(PIPE_BYTES);
    let (server_output, from_server) = tokio::io::duplex(PIPE_BYTES);
    let (line_sender, line_receiver) = mpsc::channel(QUEUED_LINES);
    let screener = tokio::spawn(screen_input(
        reader,
        to_server,
        line_sender.clone(),
        MAX_LINE_BYTES,
    ));
    let mut forwarder = tokio::spawn(forward_output(from_server, line_sender));
    let mut line_writer = tokio::spawn(write_lines(writer, line_receiver, output_closed.clone()));
    let session = async {
        let mut shutdown = std::pin::pin!(shutdown);
        let stop = async {
            tokio::select! {
                () = &mut shutdown => Ending::Signal,
                () = output_closed.cancelled() => Ending::ClientGone,
            }
        };
        let outcome = run_session(handler, server_input, server_output, stop).await;
        if !matches!(outcome, Ok(Ending::Signal)) {
            tokio::select! {
                () = &mut shutdown => {}
                () = flusher.finish_keyed_calls() => {}
            }
        }
        flusher.flush_ledger().await;
        screener.abort();
        let drain = async {
            let _ = (&mut forwarder).await;
            let _ = (&mut line_writer).await;
        };
        if tokio::time::timeout(super::CANCELLED_CALL_GRACE, drain)
            .await
            .is_err()
        {
            tracing::warn!("the stdio output did not drain within the cancel grace period");
        }
        outcome.map(|_| ())
    };
    let ended = tokio::select! {
        outcome = session => Some(outcome),
        () = second_shutdown => None,
    };
    let outcome = match ended {
        Some(outcome) => outcome,
        None => {
            tracing::warn!("{}", super::SECOND_STOP_NOTICE);
            flusher.flush_ledger().await;
            Ok(())
        }
    };
    screener.abort();
    forwarder.abort();
    line_writer.abort();
    outcome
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    ClientGone,
    Signal,
}

#[derive(Debug, PartialEq)]
enum Inbound<'a> {
    Forward(&'a [u8]),
    Answer(Vec<u8>),
    Ignore,
}

fn readable_id(line: &[u8]) -> Option<Value> {
    let mut depth = 0u32;
    let mut index = 0usize;
    while let Some(byte) = line.get(index) {
        match byte {
            b'{' | b'[' => depth = depth.saturating_add(1),
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let end = string_end(line, index)?;
                let after = line.get(end..)?.trim_ascii_start();
                if depth == 1
                    && line.get(index..end) == Some(b"\"id\"")
                    && let Some(given) = after.strip_prefix(b":")
                {
                    let mut values = serde_json::Deserializer::from_slice(given).into_iter();
                    let id: Value = values.next()?.ok()?;
                    return (id.is_string() || id.is_number()).then_some(id);
                }
                index = end;
                continue;
            }
            _ => {}
        }
        index = index.saturating_add(1);
    }
    None
}

fn string_end(line: &[u8], start: usize) -> Option<usize> {
    let mut is_escaped = false;
    let inner = line.get(start.saturating_add(1)..)?;
    let length = inner.iter().position(|byte| match byte {
        _ if is_escaped => {
            is_escaped = false;
            false
        }
        b'\\' => {
            is_escaped = true;
            false
        }
        byte => *byte == b'"',
    })?;
    Some(start.saturating_add(length).saturating_add(2))
}

fn parse_error_line(line: &[u8], reason: &str) -> Vec<u8> {
    let mut answer = json!({
        "jsonrpc": "2.0",
        "error": {"code": -32_700, "message": format!("Parse error: {reason}")},
    });
    if let (Some(id), Some(members)) = (readable_id(line), answer.as_object_mut()) {
        members.insert("id".to_owned(), id);
    }
    let mut line = answer.to_string().into_bytes();
    line.push(b'\n');
    line
}

fn screen_line(line: &[u8]) -> Inbound<'_> {
    let text = line.strip_prefix(BYTE_ORDER_MARK).unwrap_or(line);
    if text.iter().all(u8::is_ascii_whitespace) {
        return Inbound::Ignore;
    }
    match serde_json::from_slice::<Value>(text) {
        Ok(_) => Inbound::Forward(text),
        Err(error) => Inbound::Answer(parse_error_line(
            text,
            &crate::text::clean(&error.to_string(), MAX_PARSE_REASON_CHARS),
        )),
    }
}

async fn skip_to_line_end<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<()> {
    loop {
        let buffered = reader.fill_buf().await?;
        if buffered.is_empty() {
            return Ok(());
        }
        let newline = buffered.iter().position(|byte| *byte == b'\n');
        let used = newline.map_or(buffered.len(), |position| position.saturating_add(1));
        reader.consume(used);
        if newline.is_some() {
            return Ok(());
        }
    }
}

async fn screen_input<R: AsyncRead + Unpin>(
    reader: R,
    mut to_server: DuplexStream,
    answers: mpsc::Sender<Vec<u8>>,
    max_line_bytes: usize,
) {
    let mut reader = tokio::io::BufReader::new(reader);
    let limit = u64::try_from(max_line_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(limit).read_until(b'\n', &mut line).await {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "reading stdin failed, so the input is treated as ended");
                return;
            }
        }
        let content = line.strip_suffix(b"\n").unwrap_or(&line);
        let verdict = if content.len() > max_line_bytes {
            if line.last() != Some(&b'\n') && skip_to_line_end(&mut reader).await.is_err() {
                return;
            }
            Inbound::Answer(parse_error_line(
                &line,
                &format!("the line is longer than {max_line_bytes} bytes"),
            ))
        } else {
            screen_line(&line)
        };
        let delivered = match verdict {
            Inbound::Forward(text) => to_server.write_all(text).await.is_ok(),
            Inbound::Answer(answer) => answers.send(answer).await.is_ok(),
            Inbound::Ignore => true,
        };
        if !delivered {
            return;
        }
    }
}

async fn forward_output(from_server: DuplexStream, lines: mpsc::Sender<Vec<u8>>) {
    let mut reader = tokio::io::BufReader::new(from_server);
    loop {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if lines.send(line).await.is_err() {
            return;
        }
    }
}

async fn write_lines<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut lines: mpsc::Receiver<Vec<u8>>,
    output_closed: CancellationToken,
) {
    while let Some(line) = lines.recv().await {
        let written = async {
            writer.write_all(&line).await?;
            writer.flush().await
        };
        if written.await.is_err() {
            output_closed.cancel();
            return;
        }
    }
}

async fn run_session<R, W>(
    handler: OwnserpHandler,
    reader: R,
    writer: W,
    stop: impl Future<Output = Ending>,
) -> Result<Ending>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let handler_cancel = handler.cancellation_token();
    let mut stop = std::pin::pin!(stop);
    let service = tokio::select! {
        result = handler.serve((reader, writer)) => match result {
            Ok(service) => service,
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => {
                return Ok(Ending::ClientGone);
            }
            Err(error) => return Err(session_error("starting the stdio session", error)),
        },
        ending = &mut stop => return Ok(ending),
    };
    let token = service.cancellation_token();
    let mut joined = tokio::spawn(service.waiting());
    tokio::select! {
        result = &mut joined => match result {
            Ok(Ok(_)) => Ok(Ending::ClientGone),
            Ok(Err(error)) => Err(session_error("running the stdio session", error)),
            Err(error) => Err(Error::Io {
                context: "waiting for the stdio session",
                source: std::io::Error::other(error),
            }),
        },
        ending = &mut stop => {
            if ending == Ending::Signal {
                handler_cancel.cancel();
            }
            token.cancel();
            if tokio::time::timeout(super::CANCELLED_CALL_GRACE, joined).await.is_err() {
                tracing::warn!("the stdio session did not stop within the cancel grace period");
            }
            Ok(ending)
        }
    }
}

fn session_error(context: &'static str, error: impl std::fmt::Display) -> Error {
    Error::Io {
        context,
        source: std::io::Error::other(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::McpClient;
    use super::*;

    #[test]
    fn the_id_of_a_request_that_cannot_be_parsed_is_still_answered() {
        for (line, id) in [
            (
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"#,
                Some(json!(7)),
            ),
            (
                r#"{"params":{"id":1},"id":"a\"b","x":"#,
                Some(json!("a\"b")),
            ),
            (r#"{"params":{"id":1,"x"#, None),
            (r#"{"id":null,"#, None),
            ("not json", None),
        ] {
            let answer: Value =
                serde_json::from_slice(&parse_error_line(line.as_bytes(), "x")).expect("json");
            assert_eq!(answer.get("id"), id.as_ref(), "{line}");
        }
    }

    #[test]
    fn a_session_failure_is_an_io_error_not_a_config_error() {
        let error = session_error("running the stdio session", "the pipe closed");
        assert_eq!(error.code(), "ownserp.internal_error");
        assert!(error.to_string().contains("running the stdio session"));
    }

    #[test]
    fn a_line_is_forwarded_without_its_byte_order_mark_answered_or_ignored() {
        let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let mut marked = BYTE_ORDER_MARK.to_vec();
        marked.extend_from_slice(ping);
        assert_eq!(screen_line(&marked), Inbound::Forward(ping.as_slice()));
        assert_eq!(screen_line(ping), Inbound::Forward(ping.as_slice()));
        assert_eq!(screen_line(b"  \n"), Inbound::Ignore);
        let Inbound::Answer(answer) = screen_line(b"{bad\n") else {
            panic!("a broken line is answered");
        };
        let answer: Value = serde_json::from_slice(&answer).expect("JSON-RPC");
        assert_eq!(answer["error"]["code"], -32_700);
        assert!(answer.get("id").is_none());
    }

    #[tokio::test]
    async fn an_overlong_line_is_answered_and_the_next_line_still_passes() {
        let (to_server, mut server_side) = tokio::io::duplex(1024);
        let (answers, mut answered) = mpsc::channel(4);
        let input = format!("{}\n{{\"id\":1}}\n", "x".repeat(100));
        screen_input(input.as_bytes(), to_server, answers, 32).await;
        let answer = answered.recv().await.expect("an answer");
        let answer: Value = serde_json::from_slice(&answer).expect("JSON-RPC");
        assert_eq!(answer["error"]["code"], -32_700);
        assert!(
            answer["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("longer than 32 bytes")),
            "{answer}"
        );
        let mut forwarded = String::new();
        server_side
            .read_to_string(&mut forwarded)
            .await
            .expect("read");
        assert_eq!(forwarded, "{\"id\":1}\n");
    }

    #[tokio::test]
    async fn a_broken_line_gets_a_parse_error_and_the_session_keeps_serving() {
        let mut client = McpClient::open("stdio-screen", false).await;
        client.send_raw(b"{not json\n").await;
        let parse_error = client.next_message().await;
        assert_eq!(parse_error["error"]["code"], -32_700, "{parse_error}");
        let mut marked = BYTE_ORDER_MARK.to_vec();
        marked.extend_from_slice(br#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#);
        marked.push(b'\n');
        client.send_raw(&marked).await;
        let pong = client.answer(7).await;
        assert!(pong.get("error").is_none(), "{pong}");
        assert!(pong["result"].is_object(), "{pong}");
    }

    #[tokio::test]
    async fn closing_stdin_before_initialize_ends_the_session_cleanly() {
        let scratch = crate::scratch_dir::ScratchDir::new("stdio-closed-early");
        let settings = super::super::test_support::test_settings(
            &scratch,
            &[("SERPER_API_KEY", "test-key")],
            false,
        );
        let context = crate::tools::ToolContext::with_base_url(settings, "http://127.0.0.1:9")
            .expect("context");
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        let outcome = serve_io(
            handler,
            tokio::io::empty(),
            tokio::io::sink(),
            std::future::pending(),
            std::future::pending(),
        )
        .await;
        assert!(outcome.is_ok(), "{outcome:?}");
    }

    async fn stopped_with_an_answer_nobody_reads(
        label: &str,
        has_second_signal: bool,
    ) -> Result<()> {
        let scratch = crate::scratch_dir::ScratchDir::new(label);
        let settings = super::super::test_support::test_settings(
            &scratch,
            &[("SERPER_API_KEY", "test-key")],
            false,
        );
        let context = crate::tools::ToolContext::with_base_url(settings, "http://127.0.0.1:9")
            .expect("context");
        let handler = OwnserpHandler::from_context(context, None).expect("handler");
        let (mut input, reader) = tokio::io::duplex(64);
        let (writer, mut output) = tokio::io::duplex(1);
        input.write_all(b"{bad\n").await.expect("a line");
        let stopping = CancellationToken::new();
        let first = async {
            output.read_exact(&mut [0_u8; 1]).await.expect("a byte");
            stopping.cancel();
        };
        let second = async {
            stopping.cancelled().await;
            if !has_second_signal {
                std::future::pending::<()>().await;
            }
        };
        let stopped = serve_io(handler, reader, writer, first, second).await;
        drop(input);
        stopped
    }

    #[tokio::test]
    async fn a_second_stop_signal_ends_the_wait_for_a_client_that_reads_nothing() {
        tokio::select! {
            stopped = stopped_with_an_answer_nobody_reads("stdio-two-signals", true) => {
                assert!(stopped.is_ok(), "{stopped:?}");
            }
            _ = stopped_with_an_answer_nobody_reads("stdio-one-signal", false) => {
                panic!("the second signal did not shorten the stop");
            }
        }
    }

    #[tokio::test]
    async fn an_unknown_method_is_method_not_found_with_a_clean_name() {
        let mut client = McpClient::open("stdio-unknown-method", false).await;
        let answer = client
            .request(3, "vendor/do\u{7}thing", serde_json::json!({}))
            .await;
        assert_eq!(answer["error"]["code"], -32_601, "{answer}");
        let message = answer["error"]["message"].as_str().expect("message");
        assert!(message.contains("vendor/dothing"), "{message}");
    }
}
