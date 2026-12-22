use std::sync::Arc;
use std::time::Duration;

use reqwest::Response;
use reqwest::header::CONTENT_TYPE;
use rustls::pki_types::CertificateDer;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::capped_body::{CappedBody, read_body_capped};
use crate::config::Settings;
use crate::cost::{Endpoint, Host};
use crate::error::{CALLING_SERPER, Error, READING_SERPER, Result};
use crate::live_key::{ApiKey, LiveKey};
use crate::projection::sanitize_value;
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

/// What a probe of the Serper health route found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HealthProbe {
    /// Serper answered with a success status and this JSON body, sanitized.
    Answered(Value),
    /// Serper answered with a status that is not a success.
    Rejected {
        /// HTTP status of the answer.
        status: u16,
    },
    /// The probe could not be sent, or its answer could not be read.
    Failed {
        /// What went wrong.
        reason: String,
    },
    /// The caller cancelled the probe.
    Cancelled,
}

/// What a probe of the Serper account route found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AccountProbe {
    /// No API key is attached to this client, so nothing was sent.
    NoKey,
    /// Serper answered.
    Answered {
        /// HTTP status of the answer.
        status: u16,
        /// Credit balance, when a success answer names one.
        credits: Option<u64>,
    },
    /// The probe could not be sent, or its answer could not be read.
    Failed {
        /// What went wrong.
        reason: String,
    },
    /// The caller cancelled the probe.
    Cancelled,
}

enum Unsent {
    Cancelled,
    Failed(String),
}

/// HTTP client for the Serper API that attaches the API key and applies the request timeouts.
#[derive(Clone)]
pub struct SerperClient {
    http: reqwest::Client,
    key: Arc<LiveKey>,
    base_override: Option<Arc<str>>,
    should_send_key: bool,
    request_timeout_secs: u64,
}

impl std::fmt::Debug for SerperClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SerperClient")
            .field(
                "api_key",
                &if self.key.current().is_some() {
                    "<set>"
                } else {
                    "<unset>"
                },
            )
            .field("base_override", &self.base_override)
            .field("should_send_key", &self.should_send_key)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .finish_non_exhaustive()
    }
}

impl SerperClient {
    /// Builds a client from the API key and the request timeout in the settings.
    pub fn new(settings: &Settings) -> Result<Self> {
        let http = outbound_client(
            AnswerLimit::Total(Duration::from_secs(settings.request_timeout_secs())),
            Duration::from_secs(CONNECT_TIMEOUT_SECS),
            reqwest::redirect::Policy::none(),
            "building the HTTP client",
        )?;
        Ok(Self {
            http,
            key: Arc::new(LiveKey::from_settings(settings)?),
            base_override: None,
            should_send_key: true,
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
        client.should_send_key = key_allowed_for(&parsed);
        client.base_override = Some(Arc::from(base_url.trim_end_matches('/')));
        Ok(client)
    }

    pub(crate) const fn calls_serper(&self) -> bool {
        self.base_override.is_none()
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
        self.send_with_retry(cancellation, false, |key| {
            let request = self
                .http
                .post(&url)
                .timeout(timeout)
                .header(CONTENT_TYPE, "application/json")
                .body(bytes.clone());
            with_key(request, key)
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
        self.send_with_retry(cancellation, true, |key| {
            let request = self.http.get(url.clone()).timeout(timeout);
            with_key(request, key.filter(|_| requires_key))
        })
        .await
    }

    fn attached_key(&self) -> Option<Arc<ApiKey>> {
        self.key.current().filter(|_| self.should_send_key)
    }

    async fn replacement_for(&self, refused: Option<&ApiKey>) -> Option<Arc<ApiKey>> {
        if !self.should_send_key {
            return None;
        }
        self.key.replacement_for(refused).await
    }

    pub(crate) async fn require_key(&self) -> Result<()> {
        self.key.require().await
    }

    pub(crate) fn scrub_key(&self, text: &str) -> String {
        scrubbed(self.key.current().as_deref(), text)
    }

    pub(crate) fn default_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_secs)
    }

    fn timeout_for(&self, endpoint: Endpoint) -> Duration {
        Duration::from_secs(endpoint.request_timeout_secs(self.request_timeout_secs))
    }

    /// Reads the Serper health route.
    pub async fn health(&self, cancellation: &CancellationToken) -> HealthProbe {
        let url = format!("{}{HEALTH_PATH}", self.base_for(Host::Api));
        let request = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(HEALTH_TIMEOUT_SECS));
        let response = match probe(request, cancellation, "health").await {
            Ok(response) => response,
            Err(Unsent::Cancelled) => return HealthProbe::Cancelled,
            Err(Unsent::Failed(reason)) => return HealthProbe::Failed { reason },
        };
        if !response.status().is_success() {
            let status = response.status().as_u16();
            tracing::warn!(probe = "health", status, "the probe was refused");
            return HealthProbe::Rejected { status };
        }
        match probe_body(response, "health").await {
            Ok(body) => HealthProbe::Answered(sanitize_value(&body)),
            Err(reason) => HealthProbe::Failed { reason },
        }
    }

    /// Asks Serper for the account and its credit balance.
    pub async fn account_probe(&self, cancellation: &CancellationToken) -> AccountProbe {
        let first = match self.attached_key() {
            Some(key) => Some(key),
            None => self.replacement_for(None).await,
        };
        let Some(key) = first else {
            return AccountProbe::NoKey;
        };
        let answer = self.account_probe_with(&key, cancellation).await;
        if !matches!(
            answer,
            AccountProbe::Answered {
                status: 401 | 403,
                ..
            }
        ) {
            return answer;
        }
        match self.replacement_for(Some(&key)).await {
            Some(newer) => self.account_probe_with(&newer, cancellation).await,
            None => answer,
        }
    }

    async fn account_probe_with(
        &self,
        key: &ApiKey,
        cancellation: &CancellationToken,
    ) -> AccountProbe {
        let url = format!("{}{ACCOUNT_PATH}", self.base_for(Host::Google));
        let request = self
            .http
            .get(&url)
            .header(API_KEY_HEADER, key.header.clone())
            .timeout(Duration::from_secs(HEALTH_TIMEOUT_SECS));
        let response = match probe(request, cancellation, "account").await {
            Ok(response) => response,
            Err(Unsent::Cancelled) => return AccountProbe::Cancelled,
            Err(Unsent::Failed(reason)) => return AccountProbe::Failed { reason },
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return AccountProbe::Answered {
                status,
                credits: None,
            };
        }
        match probe_body(response, "account").await {
            Ok(body) => AccountProbe::Answered {
                status,
                credits: body
                    .get("credits")
                    .or_else(|| body.get("balance"))
                    .and_then(Value::as_u64),
            },
            Err(reason) => AccountProbe::Failed { reason },
        }
    }

    async fn send_with_retry<F>(
        &self,
        cancellation: &CancellationToken,
        should_retry_server_errors: bool,
        build_request: F,
    ) -> Result<Value>
    where
        F: Fn(Option<&ApiKey>) -> reqwest::RequestBuilder,
    {
        let mut attempt = 0u32;
        let mut key = self.attached_key();
        let mut has_new_key = false;
        loop {
            attempt = attempt.saturating_add(1);
            let sent = tokio::select! {
                result = build_request(key.as_deref()).send() => result,
                () = cancellation.cancelled() => return Err(Error::Cancelled),
            };
            match sent {
                Ok(response) => {
                    // Serper refuses a bad key before it does any work, so the second send costs nothing extra.
                    if matches!(response.status().as_u16(), 401 | 403)
                        && !has_new_key
                        && let Some(newer) = self.replacement_for(key.as_deref()).await
                    {
                        has_new_key = true;
                        key = Some(newer);
                        continue;
                    }
                    if should_retry_server_errors
                        && retryable_status(response.status().as_u16())
                        && attempt < MAX_ATTEMPTS
                    {
                        pause(attempt, cancellation).await?;
                        continue;
                    }
                    return tokio::select! {
                        result = read_response(response, |text| scrubbed(key.as_deref(), text)) => result,
                        () = cancellation.cancelled() => Err(Error::Cancelled),
                    };
                }
                Err(error) => {
                    // A stop during this pause keeps the connect error: nothing was sent, so nothing was billed.
                    if attempt < MAX_ATTEMPTS
                        && retryable_error(&error)
                        && pause(attempt, cancellation).await.is_ok()
                        && !cancellation.is_cancelled()
                    {
                        continue;
                    }
                    if error.is_connect() {
                        return Err(Error::connect_failed(error));
                    }
                    return Err(Error::network(CALLING_SERPER, error));
                }
            }
        }
    }
}

async fn probe(
    request: reqwest::RequestBuilder,
    cancellation: &CancellationToken,
    name: &str,
) -> std::result::Result<Response, Unsent> {
    let sent = tokio::select! {
        result = request.send() => result,
        () = cancellation.cancelled() => {
            tracing::warn!(probe = name, "the probe was cancelled");
            return Err(Unsent::Cancelled);
        }
    };
    sent.map_err(|error| {
        let reason = probe_reason(&error.without_url());
        tracing::warn!(probe = name, %reason, "the probe could not be sent");
        Unsent::Failed(reason)
    })
}

async fn probe_body(response: Response, name: &str) -> std::result::Result<Value, String> {
    let bytes = match read_capped(response).await {
        Ok((_, bytes)) => bytes,
        Err(error) => {
            let reason = probe_reason(&error);
            tracing::warn!(probe = name, %reason, "the probe body could not be read");
            return Err(reason);
        }
    };
    serde_json::from_slice(&bytes).map_err(|error| {
        tracing::warn!(probe = name, %error, "the probe body is not JSON");
        "the answer is not JSON".to_owned()
    })
}

fn probe_reason(error: &(dyn std::error::Error + 'static)) -> String {
    let mut reason = error.to_string();
    let mut current = error.source();
    while let Some(cause) = current {
        reason.push_str(": ");
        reason.push_str(&cause.to_string());
        current = cause.source();
    }
    text::clean(&reason, MESSAGE_CHARS)
}

fn with_key(request: reqwest::RequestBuilder, key: Option<&ApiKey>) -> reqwest::RequestBuilder {
    match key {
        Some(key) => request.header(API_KEY_HEADER, key.header.clone()),
        None => request,
    }
}

fn scrubbed(key: Option<&ApiKey>, text: &str) -> String {
    match key.map(|key| key.secret.expose_secret()) {
        Some(secret) if !secret.is_empty() => text.replace(secret, SCRUBBED_KEY),
        _ => text.to_owned(),
    }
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
    let mut total_bytes = 0u64;
    let mut attempt = 1u32;
    while attempt < MAX_ATTEMPTS {
        let step = BASE_BACKOFF_MS << (attempt - 1);
        total_bytes += step + MAX_JITTER_MS;
        attempt += 1;
    }
    total_bytes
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
    let is_exhausted = code == 400 && mentions_exhausted_credits(&message);
    if is_exhausted {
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

async fn read_capped(response: Response) -> Result<(u16, Vec<u8>)> {
    let status = response.status().as_u16();
    let refused = |message| Err(Error::Upstream { status, message });
    match read_body_capped(response, MAX_UPSTREAM_BYTES)
        .await
        .map_err(|error| Error::network(READING_SERPER, error))?
    {
        CappedBody::Whole(body) => Ok((status, body)),
        CappedBody::Announced(length) => refused(format!(
            "upstream announced {length} bytes, above the {MAX_UPSTREAM_BYTES} byte cap"
        )),
        CappedBody::Overran => refused(format!(
            "upstream body passed the {MAX_UPSTREAM_BYTES} byte cap"
        )),
    }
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

// GitHub refuses a request without a user agent, and no request names this tool.
const USER_AGENT: &str = "Mozilla/5.0";

#[derive(Debug, Clone, Copy)]
pub(crate) enum AnswerLimit {
    Total(Duration),
    /// The answer may take any time, as long as it is never silent for this long.
    Silence(Duration),
}

pub(crate) fn outbound_client(
    limit: AnswerLimit,
    connect_timeout: Duration,
    redirect: reqwest::redirect::Policy,
    purpose: &'static str,
) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder();
    let builder = match limit {
        AnswerLimit::Total(time) => builder.timeout(time),
        AnswerLimit::Silence(time) => builder.read_timeout(time),
    };
    builder
        .connect_timeout(connect_timeout)
        .redirect(redirect)
        .user_agent(USER_AGENT)
        .tls_backend_preconfigured(tls_client_config()?)
        .no_proxy()
        .build()
        .map_err(|error| Error::network(purpose, error))
}

pub(crate) fn tls_client_config() -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let native = rustls_native_certs::load_native_certs();
    add_platform_roots(&mut roots, native.certs, &native.errors);
    if roots.is_empty() {
        return Err(Error::Config(
            "no TLS root certificates could be loaded; install ca-certificates or use the release binary"
                .into(),
        ));
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Config(format!("no usable TLS protocol version: {error}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

fn add_platform_roots(
    roots: &mut rustls::RootCertStore,
    certs: Vec<CertificateDer<'static>>,
    errors: &[impl std::fmt::Display],
) {
    for error in errors {
        tracing::warn!(%error, "a platform certificate could not be loaded");
    }
    let (_, ignored) = roots.add_parsable_certificates(certs);
    if ignored > 0 {
        tracing::warn!(
            ignored,
            "platform certificates could not be parsed and were ignored"
        );
    }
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
    use secrecy::SecretString;

    use super::*;

    fn keychain_settings(key: Option<&'static str>) -> Settings {
        let scratch = crate::scratch_dir::ScratchDir::new("client-keychain");
        Settings::load_with_keychain(
            crate::config::Overrides {
                profile: Some(scratch.profile()),
                ledger_dir: Some(scratch.path().to_path_buf()),
                ..crate::config::Overrides::default()
            },
            |_| None,
            move || Ok(key.map(SecretString::from)),
        )
        .expect("settings")
    }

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
            local.should_send_key,
            "a local mock is inside the trust boundary"
        );
        let foreign =
            SerperClient::with_base_url(&settings, "https://example.org").expect("client");
        assert!(
            !foreign.should_send_key,
            "a foreign host must not get the key"
        );
        let serper =
            SerperClient::with_base_url(&settings, "https://google.serper.dev").expect("client");
        assert!(serper.should_send_key);
        assert!(
            SerperClient::new(&settings)
                .expect("client")
                .should_send_key
        );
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
        let header = client.attached_key().expect("key").header.clone();
        assert!(header.is_sensitive());
        assert!(!format!("{header:?}").contains("test-key"));
    }

    #[tokio::test]
    async fn a_refused_or_missing_key_is_read_again_and_the_call_is_sent_once_more() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = Arc::new(AtomicUsize::new(0));
        let app = {
            let hits = Arc::clone(&hits);
            axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
                hits.fetch_add(1, Ordering::SeqCst);
                async move {
                    let key = headers
                        .get(API_KEY_HEADER)
                        .and_then(|key| key.to_str().ok());
                    if key == Some("new-key") {
                        (axum::http::StatusCode::OK, "{\"credits\": 1}")
                    } else {
                        (axum::http::StatusCode::UNAUTHORIZED, "{}")
                    }
                }
            })
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        let search = async |client: &SerperClient| {
            client
                .post(
                    Endpoint::Search,
                    &json!({"q": "x"}),
                    &CancellationToken::new(),
                )
                .await
        };
        let stored = |key: &'static str| -> crate::config::KeyReader {
            Arc::new(move || Ok(Some(SecretString::from(key))))
        };
        for (first, sends) in [(Some("test-key"), 2), (None, 1)] {
            hits.store(0, Ordering::SeqCst);
            let settings = keychain_settings(first).with_key_reader(stored("new-key"));
            let client = SerperClient::with_base_url(&settings, &base).expect("client");
            client.require_key().await.expect("a key");
            search(&client).await.expect("the new key works");
            assert_eq!(hits.load(Ordering::SeqCst), sends);
            search(&client).await.expect("the new key stays in use");
            assert_eq!(hits.load(Ordering::SeqCst), sends + 1);
        }
        hits.store(0, Ordering::SeqCst);
        let same = keychain_settings(Some("test-key")).with_key_reader(stored("test-key"));
        let client = SerperClient::with_base_url(&same, &base).expect("client");
        let refused = search(&client)
            .await
            .expect_err("the same key is not sent again");
        assert!(matches!(refused, Error::Upstream { status: 401, .. }));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let from_env = settings().with_key_reader(stored("new-key"));
        let client = SerperClient::with_base_url(&from_env, &base).expect("client");
        assert!(search(&client).await.is_err(), "SERPER_API_KEY wins");
        let empty: crate::config::KeyReader = Arc::new(|| Ok(None));
        let keyless = keychain_settings(None).with_key_reader(empty);
        let client = SerperClient::with_base_url(&keyless, &base).expect("client");
        assert!(matches!(
            client.require_key().await,
            Err(Error::MissingApiKey { .. })
        ));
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
    async fn a_redirect_is_an_unbilled_upstream_error_and_is_not_followed() {
        let elsewhere = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&elsewhere)
            .await;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/search"))
            .respond_with(
                wiremock::ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/search", elsewhere.uri())),
            )
            .mount(&server)
            .await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        let outcome = client
            .post(
                Endpoint::Search,
                &json!({"q": "x"}),
                &CancellationToken::new(),
            )
            .await;
        let error = match outcome {
            Err(error @ Error::Upstream { status: 302, .. }) => error,
            other => panic!("a 302 must be an upstream error: {other:?}"),
        };
        assert!(error.to_string().contains("not followed"), "{error}");
        assert!(error.is_unbilled());
        let followed = elsewhere.received_requests().await.expect("recording");
        assert!(followed.is_empty(), "the redirect was followed");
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
    async fn a_cancel_during_the_connect_retry_pause_stays_a_connect_failure() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let client = SerperClient::with_base_url(&settings(), &format!("http://127.0.0.1:{port}"))
            .expect("client");
        let cancellation = CancellationToken::new();
        let body = json!({"q": "x"});
        // The refusal is immediate and the first pause lasts at least 250 ms.
        let (outcome, ()) =
            tokio::join!(client.post(Endpoint::Search, &body, &cancellation), async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                cancellation.cancel();
            });
        let error = outcome.expect_err("nothing listens");
        assert!(matches!(error, Error::ConnectFailed { .. }), "{error:?}");
        assert!(error.is_unbilled());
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
            assert_eq!(answer, HealthProbe::Answered(json!({"status": "ok"})));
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
    async fn a_health_answer_is_sanitized_before_any_caller_sees_it() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path(HEALTH_PATH))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"status": "o\u{7f}k\u{9b}\u{202e}"})),
            )
            .mount(&server)
            .await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        assert_eq!(
            client.health(&CancellationToken::new()).await,
            HealthProbe::Answered(json!({"status": "ok"}))
        );
    }

    #[tokio::test]
    async fn a_probe_tells_no_key_cancellation_failure_and_an_answer_apart() {
        let server = upstream_answering("GET", HEALTH_PATH, 502).await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        assert_eq!(
            client.health(&CancellationToken::new()).await,
            HealthProbe::Rejected { status: 502 }
        );
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert_eq!(client.health(&cancelled).await, HealthProbe::Cancelled);
        assert_eq!(
            client.account_probe(&cancelled).await,
            AccountProbe::Cancelled
        );
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        let unreachable =
            SerperClient::with_base_url(&settings(), &format!("http://127.0.0.1:{port}"))
                .expect("client");
        let failed = unreachable.account_probe(&CancellationToken::new()).await;
        assert!(
            matches!(&failed, AccountProbe::Failed { reason } if reason.starts_with("error sending request")),
            "{failed:?}"
        );
        let foreign =
            SerperClient::with_base_url(&settings(), "https://example.org").expect("client");
        assert_eq!(
            foreign.account_probe(&CancellationToken::new()).await,
            AccountProbe::NoKey
        );
    }

    #[tokio::test]
    async fn no_request_to_serper_names_this_tool() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;
        let client = SerperClient::with_base_url(&settings(), &server.uri()).expect("client");
        let running = CancellationToken::new();
        let body = serde_json::json!({"q": "apple"});
        for endpoint in [Endpoint::Search, Endpoint::Scrape, Endpoint::Lens] {
            client
                .post(endpoint, &body, &running)
                .await
                .expect("the post is answered");
        }
        client
            .get(Endpoint::Locations, &[("q", "dhaka".to_owned())], &running)
            .await
            .expect("the lookup is answered");
        client.health(&running).await;
        client.account_probe(&running).await;
        let sent = crate::test_upstream::assert_requests_name_no_tool(&server).await;
        assert_eq!(sent, 6);
    }

    #[test]
    fn every_platform_certificate_problem_is_warned() {
        let mut roots = rustls::RootCertStore::empty();
        let warnings = crate::audit::capture::warnings_during(|| {
            add_platform_roots(
                &mut roots,
                vec![CertificateDer::from(vec![0_u8; 4])],
                &["the store file is unreadable"],
            );
        });
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert_eq!(warnings[0]["error"], "the store file is unreadable");
        assert_eq!(warnings[1]["ignored"], "1");
        assert!(roots.is_empty());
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
