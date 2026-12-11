use std::time::Duration;

use ownserp_core::{Settings, serve_http_on};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::common::{ScratchDir, settings_in};

pub(crate) const TOKEN: &str = "0918273645akblcmdneofpgqhrAKBLCMDNEOFPGQ";

pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

pub(crate) struct LiveServer {
    pub(crate) port: u16,
    _scratch: ScratchDir,
}

pub(crate) fn serving_settings<F>(
    scratch: &ScratchDir,
    port: u16,
    enable_batch: bool,
    env: F,
) -> ownserp_core::Result<Settings>
where
    F: Fn(&str) -> Option<String>,
{
    settings_in(scratch, env, |overrides| {
        let mut built = overrides;
        built.http = Some(true);
        built.bind = Some(format!("127.0.0.1:{port}"));
        built.enable_batch = Some(enable_batch);
        built
    })
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) async fn start<F>(label: &str, enable_batch: bool, env: F) -> LiveServer
where
    F: Fn(&str) -> Option<String>,
{
    start_with_profile(label, enable_batch, "", env).await
}

pub(crate) async fn start_with_profile<F>(
    label: &str,
    enable_batch: bool,
    profile: &str,
    env: F,
) -> LiveServer
where
    F: Fn(&str) -> Option<String>,
{
    let scratch = ScratchDir::new(label);
    std::fs::write(scratch.profile(), profile).expect("profile");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    let settings = serving_settings(&scratch, port, enable_batch, env).expect("settings load");
    tokio::spawn(serve_http_on(listener, settings));
    for _ in 0..100 {
        if let Ok(reply) = exchange(port, &request(port, "GET", "/healthz", &[])).await
            && reply.status == 200
        {
            return LiveServer {
                port,
                _scratch: scratch,
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the server on port {port} did not start");
}

pub(crate) fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)]) -> String {
    let mut text = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n"
    );
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str("\r\n");
    text
}

pub(crate) async fn exchange(port: u16, raw: &str) -> std::io::Result<Reply> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
    stream.write_all(raw.as_bytes()).await?;
    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_end(&mut received))
        .await
        .map_err(|_| std::io::Error::other("the reply took too long"))??;
    let split = received
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| std::io::Error::other("no header terminator"))?;
    let head = String::from_utf8_lossy(&received[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| std::io::Error::other("no status line"))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let mut body = received[split + 4..].to_vec();
    let chunked = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding") && value.eq_ignore_ascii_case("chunked")
    });
    if chunked {
        body = dechunk(&body);
    }
    Ok(Reply {
        status,
        headers,
        body,
    })
}

fn dechunk(mut raw: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(line_end) = raw.windows(2).position(|window| window == b"\r\n") {
        let size_text = String::from_utf8_lossy(&raw[..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("0").trim(), 16)
            .unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        body.extend_from_slice(&raw[start..start + size]);
        raw = &raw[start + size + 2..];
    }
    body
}
