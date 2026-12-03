use std::sync::Arc;
use std::time::Duration;

use reqwest::Response;
use reqwest::header::{CONTENT_TYPE, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::config::Settings;
use crate::cost::{Endpoint, Host};
use crate::error::{Error, Result};
use crate::text::{self, MESSAGE_CHARS};

const MAX_UPSTREAM_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_ATTEMPTS: u32 = 3;
const BASE_BACKOFF_MS: u64 = 250;
const MAX_JITTER_MS: u64 = 250;
pub(crate) const BACKOFF_BUDGET_MS: u64 = backoff_budget_ms();
const CONNECT_TIMEOUT_SECS: u64 = 5;
const HEALTH_TIMEOUT_SECS: u64 = 5;
pub(crate) const HEALTH_PATH: &str = "/health";
const ACCOUNT_PATH: &str = "/account";
const API_KEY_HEADER: &str = "X-API-KEY";
const SCRUBBED_KEY: &str = "[redacted]";

/// HTTP client for the Serper API that attaches the API key and applies the request timeouts.
#[derive(Clone)]
pub struct SerperClient {
    http: reqwest::Client,
    api_key: Option<SecretString>,
    api_key_header: Option<HeaderValue>,
    base_override: Option<Arc<str>>,
    attach_key: bool,
    request_timeout_secs: u64,
}

impl std::fmt::Debug for SerperClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SerperClient")
            .field(
                "api_key",
                &if self.api_key.is_some() {
                    "<set>"
                } else {
                    "<unset>"
                },
            )
            .field("base_override", &self.base_override)
            .field("attach_key", &self.attach_key)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .finish_non_exhaustive()
    }
}

impl SerperClient {
    /// Builds a client from the API key and the request timeout in the settings.
    pub fn new(settings: &Settings) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(settings.request_timeout_secs()))
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(format!("ownserp/{}", crate::VERSION))
            .tls_backend_preconfigured(tls_client_config()?)
            .no_proxy()
            .build()
            .map_err(|error| Error::network("building the HTTP client", error))?;
        let api_key = settings.api_key().cloned();
        let api_key_header = api_key.as_ref().map(key_header).transpose()?;
        Ok(Self {
            http,
            api_key,
            api_key_header,
            base_override: None,
            attach_key: true,
            request_timeout_secs: settings.request_timeout_secs(),
        })
    }

    pub(crate) fn with_base_url(settings: &Settings, base_url: &str) -> Result<Self> {
        let parsed =
            Url::parse(base_url).map_err(|error| Error::Config(format!("base URL: {error}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::Config("the base URL must use http or https".into()));
        }
        if parsed.scheme() != "https" && !is_loopback_url(&parsed) {
            return Err(Error::Config(
                "the base URL must use https unless it is a loopback test server".into(),
            ));
        }
        let mut client = Self::new(settings)?;
        client.attach_key = key_allowed_for(&parsed);
        client.base_override = Some(Arc::from(base_url.trim_end_matches('/')));
        Ok(client)
    }

    fn base_for(&self, host: Host) -> String {
        match &self.base_override {
            Some(base) => base.to_string(),
            None => host.base_url().to_owned(),
        }
    }

    pub(crate) async fn post(
        &self,
        endpoint: Endpoint,
        body: &Value,
        cancellation: &CancellationToken,
    ) -> Result<Value> {
        self.post_within(endpoint, body, self.timeout_for(endpoint), cancellation)
            .await
    }

    pub(crate) async fn post_within(
        &self,
        endpoint: Endpoint,
        body: &Value,
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<Value> {
        let url = format!("{}{}", self.base_for(endpoint.host()), endpoint.path());
        let bytes = serde_json::to_vec(body).map_err(|error| Error::Json {
            context: "encoding the request body",
            source: error,
        })?;
        self.send_with_retry(cancellation, false, || {
            let request = self
                .http
                .post(&url)
                .timeout(timeout)
                .header(CONTENT_TYPE, "application/json")
                .body(bytes.clone());
            self.with_key(request)
        })
        .await
    }

    pub(crate) async fn get(
        &self,
        endpoint: Endpoint,
        query: &[(&str, String)],
        cancellation: &CancellationToken,
    ) -> Result<Value> {
        let raw = format!("{}{}", self.base_for(endpoint.host()), endpoint.path());
        let mut url = Url::parse(&raw).map_err(|error| {
            Error::Config(format!(
                "the upstream URL for {} is invalid: {error}",
                endpoint.path()
            ))
        })?;
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        let requires_key = endpoint.requires_key();
        let timeout = self.timeout_for(endpoint);
        self.send_with_retry(cancellation, true, || {
            let request = self.http.get(url.clone()).timeout(timeout);
            if requires_key {
                self.with_key(request)
            } else {
                request
            }
        })
        .await
    }

    fn attached_key(&self) -> Option<&HeaderValue> {
        self.api_key_header.as_ref().filter(|_| self.attach_key)
    }

    fn with_key(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.attached_key() {
            Some(header) => request.header(API_KEY_HEADER, header.clone()),
            None => request,
        }
    }

    fn scrub_key(&self, text: &str) -> String {
        match &self.api_key {
            Some(api_key) if !api_key.expose_secret().is_empty() => {
                text.replace(api_key.expose_secret(), SCRUBBED_KEY)
            }
            _ => text.to_owned(),
        }
    }

    pub(crate) fn default_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_secs)
    }

    fn timeout_for(&self, endpoint: Endpoint) -> Duration {
        Duration::from_secs(endpoint.request_timeout_secs(self.request_timeout_secs))
    }

    /// Reads the Serper health route; returns its JSON body, or None when the probe fails or is cancelled.
    pub async fn health(&self, cancellation: &CancellationToken) -> Option<Value> {
        let url = format!("{}{HEALTH_PATH}", self.base_for(Host::Api));
        let request = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(HEALTH_TIMEOUT_SECS));
        let response = probe(request, cancellation, "health").await?;
        if !response.status().is_success() {
            return None;
        }
        probe_body(response, "health").await
    }

    /// Asks Serper for the account; returns the HTTP status and the credit balance when the body names one, or None when no key is set or the probe fails.
    pub async fn account_probe(
        &self,
        cancellation: &CancellationToken,
    ) -> Option<(u16, Option<u64>)> {
        let api_key = self.attached_key()?;
        let url = format!("{}{ACCOUNT_PATH}", self.base_for(Host::Google));
        let request = self
            .http
            .get(&url)
            .header(API_KEY_HEADER, api_key.clone())
            .timeout(Duration::from_secs(HEALTH_TIMEOUT_SECS));
        let response = probe(request, cancellation, "account").await?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Some((status, None));
        }
        let body = probe_body(response, "account").await?;
        let credits = body
            .get("credits")
            .or_else(|| body.get("balance"))
            .and_then(Value::as_u64);
        Some((status, credits))
    }

    async fn send_with_retry<F>(
        &self,
        cancellation: &CancellationToken,
        retry_server_errors: bool,
        build_request: F,
    ) -> Result<Value>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        let mut attempt = 0u32;
        loop {
            attempt = attempt.saturating_add(1);
            let sent = tokio::select! {
                result = build_request().send() => result,
                () = cancellation.cancelled() => return Err(Error::Cancelled),
            };
            match sent {
                Ok(response) => {
                    if retry_server_errors
                        && retryable_status(response.status().as_u16())
                        && attempt < MAX_ATTEMPTS
                    {
                        pause(attempt, cancellation).await?;
                        continue;
                    }
                    return tokio::select! {
                        result = read_response(response, |text| self.scrub_key(text)) => result,
                        () = cancellation.cancelled() => Err(Error::Cancelled),
                    };
                }
                Err(error) => {
                    if attempt < MAX_ATTEMPTS && retryable_error(&error) {
                        pause(attempt, cancellation).await?;
                        continue;
                    }
                    if error.is_connect() {
                        return Err(Error::connect_failed(error));
                    }
                    return Err(Error::network("calling Serper", error));
                }
            }
        }
    }
}

async fn probe(
    request: reqwest::RequestBuilder,
    cancellation: &CancellationToken,
    name: &str,
) -> Option<Response> {
    let sent = tokio::select! {
        result = request.send() => result,
        () = cancellation.cancelled() => {
            tracing::warn!(probe = name, "the probe was cancelled");
            return None;
        }
    };
    match sent {
        Ok(response) => Some(response),
        Err(error) => {
            tracing::warn!(probe = name, %error, "the probe could not be sent");
            None
        }
    }
}

async fn probe_body(response: Response, name: &str) -> Option<Value> {
    let bytes = match read_capped(response).await {
        Ok((_, bytes)) => bytes,
        Err(error) => {
            tracing::warn!(probe = name, %error, "the probe body could not be read");
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(body) => Some(body),
        Err(error) => {
            tracing::warn!(probe = name, %error, "the probe body is not JSON");
            None
        }
    }
}

fn key_header(api_key: &SecretString) -> Result<HeaderValue> {
    let mut header = HeaderValue::from_str(api_key.expose_secret()).map_err(|_| {
        Error::Config(
            "SERPER_API_KEY holds a character an HTTP header cannot carry; copy the key again"
                .into(),
        )
    })?;
    header.set_sensitive(true);
    Ok(header)
}

fn key_allowed_for(url: &Url) -> bool {
    is_loopback_url(url) || url.host_str().is_some_and(is_serper_host)
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

fn is_serper_host(host: &str) -> bool {
    matches!(
        host,
        "google.serper.dev" | "scrape.serper.dev" | "api.serper.dev"
    )
}

fn retryable_status(status: u16) -> bool {
    (500..600).contains(&status) && status != 501
}

fn mentions_exhausted_credits(message: &str) -> bool {
    let lowered = message.to_lowercase();
    lowered.contains("not enough credits") || lowered.contains("insufficient credits")
}

fn retryable_error(error: &reqwest::Error) -> bool {
    // A timeout can follow a request the upstream already billed, so only a failed connect is retried.
    error.is_connect()
}

const fn backoff_budget_ms() -> u64 {
    let mut total = 0u64;
    let mut attempt = 1u32;
    while attempt < MAX_ATTEMPTS {
        let step = BASE_BACKOFF_MS << (attempt - 1);
        total += step + MAX_JITTER_MS;
        attempt += 1;
    }
    total
}

pub(crate) fn call_deadline(request_timeout_secs: u64) -> Duration {
    Duration::from_millis(
        request_timeout_secs
            .saturating_mul(u64::from(MAX_ATTEMPTS))
            .saturating_mul(1000)
            .saturating_add(BACKOFF_BUDGET_MS),
    )
}

fn backoff(attempt: u32) -> Duration {
    let step = BASE_BACKOFF_MS.saturating_mul(1u64 << attempt.saturating_sub(1).min(4));
    Duration::from_millis(step.saturating_add(jitter_ms()))
}

async fn pause(attempt: u32, cancellation: &CancellationToken) -> Result<()> {
    tokio::select! {
        () = tokio::time::sleep(backoff(attempt)) => Ok(()),
        () = cancellation.cancelled() => Err(Error::Cancelled),
    }
}

fn jitter_ms() -> u64 {
    let mut bytes = [0u8; 2];
    match getrandom::fill(&mut bytes) {
        Ok(()) => u64::from(u16::from_ne_bytes(bytes)) % MAX_JITTER_MS,
        Err(_) => 0,
    }
}

async fn read_response(response: Response, scrub: impl Fn(&str) -> String) -> Result<Value> {
    let (code, bytes) = read_capped(response).await?;
    if (200..300).contains(&code) {
        return serde_json::from_slice::<Value>(&bytes).map_err(|_| Error::Upstream {
            status: code,
            message: format!(
                "upstream returned {code} with a body of {} bytes that is not JSON",
                bytes.len()
            ),
        });
    }
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_| json!({}));
    let raw = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_else(|| status_text(code));
    let cleaned = scrub(&text::sanitize(&scrub(raw)));
    let (message, _) = text::cap(&cleaned, MESSAGE_CHARS);
    let exhausted = code == 400 && mentions_exhausted_credits(&message);
    if exhausted {
        return Err(Error::CreditsExhausted { message });
    }
    if code == 429 {
        return Err(Error::RateLimited { message });
    }
    let message = if (300..400).contains(&code) {
        format!("{message} (a redirect, which is not followed)")
    } else {
        message.to_owned()
    };
    Err(Error::Upstream {
        status: code,
        message,
    })
}

async fn read_capped(mut response: Response) -> Result<(u16, Vec<u8>)> {
    let status = response.status().as_u16();
    if let Some(length) = response.content_length()
        && length > MAX_UPSTREAM_BYTES as u64
    {
        return Err(Error::Upstream {
            status,
            message: format!(
                "upstream announced {length} bytes, above the {MAX_UPSTREAM_BYTES} byte cap"
            ),
        });
    }
    let mut buffer = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Error::network("reading the Serper response", error))?
    {
        if buffer.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BYTES {
            return Err(Error::Upstream {
                status,
                message: format!("upstream body passed the {MAX_UPSTREAM_BYTES} byte cap"),
            });
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok((status, buffer))
}

fn status_text(code: u16) -> &'static str {
    match code {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "upstream failure",
    }
}

fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub(crate) fn tls_client_config() -> Result<rustls::ClientConfig> {
    install_crypto_provider();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    let _ = roots.add_parsable_certificates(native.certs);
    if roots.is_empty() {
        return Err(Error::Config(
            "no TLS root certificates could be loaded; install ca-certificates or use the release binary"
                .into(),
        ));
    }
    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

#[cfg(test)]
pub(crate) mod direct_probe {
    use std::process::{Command, Output};

    const UPSTREAM_VAR: &str = "DIRECT_PROBE_UPSTREAM";
    const PROXY_VARS: [&str; 6] = [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];

    pub(crate) fn child_upstream() -> Option<String> {
        std::env::var(UPSTREAM_VAR).ok()
    }

    fn closed_port_url() -> String {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        format!("http://127.0.0.1:{port}")
    }

    pub(crate) fn run_child(test_name: &str, upstream: &str) -> Output {
        let closed = closed_port_url();
        let mut command = Command::new(std::env::current_exe().expect("test binary"));
        command
            .args(["--exact", test_name, "--nocapture", "--test-threads", "1"])
            .env(UPSTREAM_VAR, upstream)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy");
        for name in PROXY_VARS {
            command.env(name, &closed);
        }
        command.output().expect("the child test runs")
    }

    pub(crate) fn assert_child_passed(output: &Output) {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    }

    pub(crate) async fn assert_a_proxied_client_fails(url: &str) {
        let proxied = reqwest::Client::builder()
            .tls_backend_preconfigured(super::tls_client_config().expect("tls"))
            .build()
            .expect("client");
        assert!(
            proxied.get(url).send().await.is_err(),
            "a client that honors the proxy variables must fail through the closed proxy"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        let scratch = crate::scratch_dir::ScratchDir::new("client");
        crate::config::test_support::settings_in(
            &scratch,
            &[("SERPER_API_KEY", "test-key")],
            |overrides| overrides,
        )
    }

    #[test]
    fn the_tls_config_carries_the_bundled_roots_and_alpn() {
        let config = tls_client_config().expect("tls config");
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
    }

    #[test]
    fn a_client_builds_with_the_shared_tls_config() {
        let client = SerperClient::new(&settings()).expect("client");
        assert!(client.attached_key().is_some());
    }

    #[test]
    fn a_base_override_must_be_an_http_url() {
        let settings = settings();
        assert!(SerperClient::with_base_url(&settings, "ftp://example.org").is_err());
        assert!(SerperClient::with_base_url(&settings, "not a url").is_err());
        assert!(SerperClient::with_base_url(&settings, "http://example.org").is_err());
        assert!(SerperClient::with_base_url(&settings, "https://example.org").is_ok());
        assert!(SerperClient::with_base_url(&settings, "http://127.0.0.1:9").is_ok());
    }

    #[test]
    fn only_a_serper_or_loopback_host_receives_the_key() {
        let settings = settings();
        let local = SerperClient::with_base_url(&settings, "http://127.0.0.1:9").expect("client");
        assert!(
            local.attach_key,
            "a local mock is inside the trust boundary"
        );
        let foreign =
            SerperClient::with_base_url(&settings, "https://example.org").expect("client");
        assert!(!foreign.attach_key, "a foreign host must not get the key");
        let serper =
            SerperClient::with_base_url(&settings, "https://google.serper.dev").expect("client");
        assert!(serper.attach_key);
        assert!(SerperClient::new(&settings).expect("client").attach_key);
    }

    #[test]
    fn only_transient_statuses_are_retried() {
        assert!(retryable_status(502));
        assert!(retryable_status(503));
        assert!(retryable_status(504));
        assert!(retryable_status(500));
        assert!(!retryable_status(501));
        assert!(!retryable_status(429));
        assert!(!retryable_status(401));
        assert!(!retryable_status(200));
    }

    #[test]
    fn backoff_grows_and_stays_bounded() {
        let first = backoff(1).as_millis();
        let third = backoff(3).as_millis();
        assert!(first >= 250);
        assert!(third >= 1000);
        assert!(backoff(10).as_millis() < 5_000);
    }

    #[test]
    fn the_backoff_budget_covers_every_pause_at_its_longest() {
        assert_eq!(BACKOFF_BUDGET_MS, 250 + 500 + 2 * MAX_JITTER_MS);
    }

    #[test]
    fn the_deadline_follows_the_configured_timeout_and_the_retries() {
        assert_eq!(
            call_deadline(10),
            Duration::from_millis(10 * 3 * 1000 + BACKOFF_BUDGET_MS)
        );
    }

    #[test]
    fn a_slow_request_timeout_is_not_cut_at_the_old_120_second_deadline() {
        assert!(call_deadline(300) > Duration::from_secs(120));
    }

    #[test]
    fn each_endpoint_gets_its_own_request_timeout() {
        let client = SerperClient::new(&settings()).expect("client");
        assert_eq!(client.default_timeout(), Duration::from_secs(30));
        assert_eq!(
            client.timeout_for(Endpoint::Search),
            Duration::from_secs(30)
        );
        assert_eq!(
            client.timeout_for(Endpoint::Resolve),
            Duration::from_secs(90)
        );
    }

    #[test]
    fn the_key_header_is_marked_sensitive() {
        let client = SerperClient::new(&settings()).expect("client");
        let header = client.attached_key().expect("key header");
        assert!(header.is_sensitive());
        assert!(!format!("{header:?}").contains("test-key"));
        assert!(key_header(&SecretString::from("bad\u{e9}key")).is_err());
    }

    #[test]
    fn the_key_is_scrubbed_from_upstream_text() {
        let client = SerperClient::new(&settings()).expect("client");
        assert_eq!(
            client.scrub_key("key test-key is not valid; test-key"),
            "key [redacted] is not valid; [redacted]"
        );
    }

    async fn upstream_answering(verb: &str, route: &str, status: u16) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method(verb))
            .and(wiremock::matchers::path(route))
            .respond_with(
                wiremock::ResponseTemplate::new(status)
                    .set_body_json(json!({"message": "invalid key test-key"})),
            )
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_paid_post_is_sent_once_on_a_server_error() {
        let server = upstream_answering("POST", "/search", 502).await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        let outcome = client
            .post(
                Endpoint::Search,
                &json!({"q": "x"}),
                &CancellationToken::new(),
            )
            .await;
        assert!(matches!(outcome, Err(Error::Upstream { status: 502, .. })));
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(
            requests.len(),
            1,
            "a 502 on a paid POST must not be sent again"
        );
    }

    #[tokio::test]
    async fn the_free_locations_get_is_retried_on_a_server_error() {
        let server = upstream_answering("GET", "/locations", 503).await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        let outcome = client
            .get(
                Endpoint::Locations,
                &[("q", "dhaka".to_owned())],
                &CancellationToken::new(),
            )
            .await;
        assert!(outcome.is_err());
        let requests = server.received_requests().await.expect("recording");
        assert_eq!(requests.len(), MAX_ATTEMPTS as usize);
    }

    #[tokio::test]
    async fn an_upstream_message_never_echoes_the_key() {
        let server = upstream_answering("POST", "/search", 401).await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        let Err(error) = client
            .post(
                Endpoint::Search,
                &json!({"q": "x"}),
                &CancellationToken::new(),
            )
            .await
        else {
            panic!("a 401 must fail");
        };
        let text = error.to_string();
        assert!(!text.contains("test-key"), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
    }

    #[tokio::test]
    async fn a_refused_connection_keeps_the_transport_cause() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let client = SerperClient::with_base_url(&settings(), &format!("http://127.0.0.1:{port}"))
            .expect("client");
        let outcome = client
            .post(
                Endpoint::Search,
                &json!({"q": "x"}),
                &CancellationToken::new(),
            )
            .await;
        let error = match outcome {
            Err(error @ Error::ConnectFailed { .. }) => error,
            other => panic!("a refused connection must be a connect failure: {other:?}"),
        };
        assert_eq!(error.to_string(), "could not reach Serper");
        assert!(!error.causes().is_empty(), "{error:?}");
    }

    #[tokio::test]
    async fn the_serper_client_connects_directly_and_ignores_proxy_variables() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        if let Some(upstream) = direct_probe::child_upstream() {
            let health = format!("{upstream}{HEALTH_PATH}");
            direct_probe::assert_a_proxied_client_fails(&health).await;
            let client = SerperClient::with_base_url(&settings(), &upstream).expect("client");
            let answer = client.health(&CancellationToken::new()).await;
            assert_eq!(answer, Some(json!({"status": "ok"})));
            return;
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(HEALTH_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "ok"})))
            .mount(&server)
            .await;
        let upstream = server.uri();
        let output = tokio::task::spawn_blocking(move || {
            direct_probe::run_child(
                "client::tests::the_serper_client_connects_directly_and_ignores_proxy_variables",
                &upstream,
            )
        })
        .await
        .expect("join");
        direct_probe::assert_child_passed(&output);
        let seen = server.received_requests().await.unwrap_or_default();
        assert_eq!(
            seen.len(),
            1,
            "only the direct request reaches the upstream"
        );
    }

    #[tokio::test]
    async fn a_cancelled_backoff_returns_at_once() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let started = std::time::Instant::now();
        let outcome = pause(5, &cancellation).await;
        assert!(matches!(outcome, Err(Error::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
