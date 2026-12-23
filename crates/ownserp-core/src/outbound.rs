use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use rustls::pki_types::CertificateDer;
use url::Url;

use crate::error::{Error, Result};
use crate::sync::lock;

const DIRECT_WAIT_BESIDE_A_PROXY: Duration = Duration::from_secs(3);
const DIRECT_AGAIN_AFTER: Duration = Duration::from_secs(600);
// GitHub refuses a request without a user agent, and no request names this tool.
const USER_AGENT: &str = "Mozilla/5.0";

static DIRECT_BLOCK: DirectBlock = DirectBlock::new();

/// The route that the latest requests showed to work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    Direct,
    Proxy,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum AnswerLimit {
    Total(Duration),
    /// The answer may take any time, as long as it is never silent for this long.
    Silence(Duration),
}

/// Sends every request directly, and through the machine's proxy only when no direct connection can be made.
#[derive(Clone)]
pub(crate) struct Outbound {
    direct: Client,
    proxy: Option<ProxyRoute>,
    block: &'static DirectBlock,
}

#[derive(Clone)]
struct ProxyRoute {
    client: Client,
    rules: Arc<ProxyRules>,
}

impl std::fmt::Debug for Outbound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Outbound")
            .field("has_machine_proxy", &self.proxy.is_some())
            .finish_non_exhaustive()
    }
}

impl Outbound {
    pub(crate) fn new(
        limit: AnswerLimit,
        connect_timeout: Duration,
        redirect: impl Fn() -> Policy,
        purpose: &'static str,
    ) -> Result<Self> {
        let tls = tls_client_config()?;
        let builder = |connect_timeout| -> ClientBuilder {
            let builder = Client::builder();
            let builder = match limit {
                AnswerLimit::Total(time) => builder.timeout(time),
                AnswerLimit::Silence(time) => builder.read_timeout(time),
            };
            builder
                .connect_timeout(connect_timeout)
                .redirect(redirect())
                .user_agent(USER_AGENT)
                .tls_backend_preconfigured(tls.clone())
        };
        let built = |builder: ClientBuilder| {
            builder
                .build()
                .map_err(|error| Error::network(purpose, error))
        };
        let rules = ProxyRules::from_lookup(|name| std::env::var(name).ok());
        let direct_wait = if rules.is_some() {
            direct_wait_beside_a_proxy(limit, connect_timeout)
        } else {
            connect_timeout
        };
        let proxy = match rules {
            Some(rules) => Some(ProxyRoute {
                client: built(builder(connect_timeout))?,
                rules: Arc::new(rules),
            }),
            None => None,
        };
        Ok(Self {
            direct: built(builder(direct_wait).no_proxy())?,
            proxy,
            block: &DIRECT_BLOCK,
        })
    }

    /// What the requests since the last question showed about the route, once.
    pub(crate) fn take_route_news(&self) -> Option<Route> {
        lock(&self.block.news).take()
    }

    /// Sends a request once; the other route is tried only when `may_switch` and no connection was made, so nothing was sent.
    pub(crate) async fn send(
        &self,
        may_switch: bool,
        ask: impl Fn(&Client) -> RequestBuilder,
    ) -> reqwest::Result<Response> {
        let request = ask(&self.direct).build()?;
        let Some(proxy) = self
            .proxy
            .as_ref()
            .filter(|proxy| proxy.rules.cover(request.url()))
        else {
            let answer = self.direct.execute(request).await;
            if self.proxy.is_none() && answer.is_ok() {
                self.block.tell(Route::Direct);
            }
            return answer;
        };
        if self.block.holds(Instant::now()) {
            let answer = ask(&proxy.client).send().await;
            if !may_switch || has_connected(&answer) {
                return answer;
            }
            let direct = self.direct.execute(request).await;
            if !has_connected(&direct) {
                return answer;
            }
            self.block.lift();
            return direct;
        }
        let answer = self.direct.execute(request).await;
        if answer.is_ok() {
            self.block.tell(Route::Direct);
        }
        if !may_switch || has_connected(&answer) {
            return answer;
        }
        let proxied = ask(&proxy.client).send().await;
        if has_connected(&proxied) {
            self.block.note(Instant::now());
            tracing::warn!(
                "no direct connection could be made, so requests go through the proxy that this machine sets, and a direct one is tried again in {} seconds",
                DIRECT_AGAIN_AFTER.as_secs()
            );
        }
        proxied
    }
}

fn has_connected(answer: &reqwest::Result<Response>) -> bool {
    !matches!(answer, Err(error) if error.is_connect())
}

// A network that drops packets never answers, so the direct try is short when a proxy stands ready.
fn direct_wait_beside_a_proxy(limit: AnswerLimit, connect_timeout: Duration) -> Duration {
    let (AnswerLimit::Total(answer) | AnswerLimit::Silence(answer)) = limit;
    DIRECT_WAIT_BESIDE_A_PROXY
        .min(connect_timeout)
        .min(answer / 2)
}

/// Since when no direct connection could be made, for the whole process.
#[derive(Debug)]
struct DirectBlock {
    since: Mutex<Option<Instant>>,
    news: Mutex<Option<Route>>,
}

impl DirectBlock {
    const fn new() -> Self {
        Self {
            since: Mutex::new(None),
            news: Mutex::new(None),
        }
    }

    fn tell(&self, route: Route) {
        *lock(&self.news) = Some(route);
    }

    fn holds(&self, now: Instant) -> bool {
        lock(&self.since)
            .is_some_and(|since| now.saturating_duration_since(since) < DIRECT_AGAIN_AFTER)
    }

    fn note(&self, now: Instant) {
        *lock(&self.since) = Some(now);
        self.tell(Route::Proxy);
    }

    fn lift(&self) {
        *lock(&self.since) = None;
        self.tell(Route::Direct);
    }
}

/// Which addresses the proxy variables of this machine cover; the HTTP library reads the proxy itself.
#[derive(Debug, PartialEq, Eq)]
struct ProxyRules {
    is_set_for_http: bool,
    is_set_for_https: bool,
    direct_hosts: Vec<String>,
}

impl ProxyRules {
    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let read = |names: [&str; 2]| names.into_iter().find_map(&lookup).unwrap_or_default();
        let is_set = |names| !read(names).trim().is_empty();
        let has_shared = is_set(["ALL_PROXY", "all_proxy"]);
        let is_set_for_http = has_shared || is_set(["HTTP_PROXY", "http_proxy"]);
        let is_set_for_https = has_shared || is_set(["HTTPS_PROXY", "https_proxy"]);
        let direct_hosts = read(["NO_PROXY", "no_proxy"])
            .split(',')
            .map(|host| host.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        (is_set_for_http || is_set_for_https).then_some(Self {
            is_set_for_http,
            is_set_for_https,
            direct_hosts,
        })
    }

    fn cover(&self, url: &Url) -> bool {
        let is_set = if url.scheme() == "https" {
            self.is_set_for_https
        } else {
            self.is_set_for_http
        };
        is_set
            && url.host_str().is_some_and(|host| {
                !self.direct_hosts.iter().any(|direct| {
                    direct == "*"
                        || host
                            .strip_suffix(direct.as_str())
                            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
                })
            })
    }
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
pub(crate) mod proxy_probe {
    use std::process::{Command, Output};

    const UPSTREAM_VAR: &str = "PROXY_PROBE_UPSTREAM";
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

    pub(crate) fn closed_port_url() -> String {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = closed.local_addr().expect("address").port();
        drop(closed);
        format!("http://127.0.0.1:{port}")
    }

    pub(crate) fn run_child(test_name: &str, upstream: &str, proxy: &str) -> Output {
        let mut command = Command::new(std::env::current_exe().expect("test binary"));
        command
            .args(["--exact", test_name, "--nocapture", "--test-threads", "1"])
            .env(UPSTREAM_VAR, upstream)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy");
        for name in PROXY_VARS {
            command.env(name, proxy);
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
    use std::io::Read;

    use wiremock::matchers::{any, header};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::proxy_probe::closed_port_url;
    use super::*;

    const LOGIN: &str = "someone:hidden-word";

    async fn answering() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        server
    }

    async fn seen(server: &MockServer) -> usize {
        server.received_requests().await.unwrap_or_default().len()
    }

    fn with_login(url: &str) -> String {
        url.replacen("http://", &format!("http://{LOGIN}@"), 1)
    }

    fn beside_proxy(proxy: &str) -> Outbound {
        let builder = || {
            Client::builder()
                .tls_backend_preconfigured(tls_client_config().expect("tls"))
                .connect_timeout(Duration::from_millis(500))
        };
        let machine_proxy = reqwest::Proxy::all(proxy).expect("proxy address");
        Outbound {
            direct: builder().no_proxy().build().expect("direct client"),
            proxy: Some(ProxyRoute {
                client: builder().proxy(machine_proxy).build().expect("client"),
                rules: Arc::new(
                    rules(&[("ALL_PROXY", proxy)]).expect("a proxy variable makes rules"),
                ),
            }),
            block: Box::leak(Box::new(DirectBlock::new())),
        }
    }

    fn block_of(outbound: &Outbound) -> &'static DirectBlock {
        outbound.block
    }

    fn rules(set: &[(&str, &str)]) -> Option<ProxyRules> {
        ProxyRules::from_lookup(|name| {
            set.iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn the_tls_config_carries_the_bundled_roots_and_alpn() {
        let config = tls_client_config().expect("tls config");
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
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

    #[test]
    fn proxy_variables_count_in_both_cases_and_no_proxy_keeps_its_hosts_direct() {
        let https = Url::parse("https://google.serper.dev/search").expect("url");
        let http = Url::parse("http://google.serper.dev/search").expect("url");
        for (set, covers_https, covers_http) in [
            (vec![("HTTPS_PROXY", "http://p:1")], true, false),
            (vec![("https_proxy", "p:1")], true, false),
            (vec![("HTTP_PROXY", "http://p:1")], false, true),
            (vec![("http_proxy", "http://p:1")], false, true),
            (vec![("ALL_PROXY", "socks5h://p:1")], true, true),
            (vec![("all_proxy", "http://p:1")], true, true),
        ] {
            let found = rules(&set).expect("a proxy is set");
            assert_eq!(found.cover(&https), covers_https, "{set:?}");
            assert_eq!(found.cover(&http), covers_http, "{set:?}");
        }
        assert_eq!(rules(&[]), None);
        assert_eq!(rules(&[("HTTPS_PROXY", " "), ("NO_PROXY", "a")]), None);
        for (no_proxy, is_covered) in [
            ("serper.dev", false),
            (".SERPER.dev, other.example", false),
            ("*", false),
            ("google.serper.dev", false),
            ("per.dev", true),
            ("api.serper.dev", true),
        ] {
            for name in ["NO_PROXY", "no_proxy"] {
                let set = [("HTTPS_PROXY", "http://p:1"), (name, no_proxy)];
                let found = rules(&set).expect("a proxy is set");
                assert_eq!(found.cover(&https), is_covered, "{name} {no_proxy}");
            }
        }
    }

    #[test]
    fn the_direct_try_is_short_only_beside_a_proxy_and_never_takes_the_whole_answer_time() {
        let connect = Duration::from_secs(5);
        let wait = |seconds| {
            direct_wait_beside_a_proxy(AnswerLimit::Total(Duration::from_secs(seconds)), connect)
        };
        assert_eq!(wait(30), Duration::from_secs(3));
        assert_eq!(wait(2), Duration::from_secs(1));
    }

    #[test]
    fn a_direct_block_ends_after_ten_minutes_or_when_it_is_lifted() {
        let block = DirectBlock::new();
        let now = Instant::now();
        assert!(!block.holds(now));
        block.note(now);
        assert!(block.holds(now + DIRECT_AGAIN_AFTER - Duration::from_secs(1)));
        assert!(!block.holds(now + DIRECT_AGAIN_AFTER));
        block.lift();
        assert!(!block.holds(now));
    }

    #[tokio::test]
    async fn a_direct_answer_never_touches_the_proxy() {
        let (upstream, proxy) = (answering().await, answering().await);
        let outbound = beside_proxy(&proxy.uri());
        let answer = outbound.send(true, |http| http.post(upstream.uri())).await;
        assert!(answer.expect("direct").status().is_success());
        assert_eq!((seen(&upstream).await, seen(&proxy).await), (1, 0));
        assert!(!block_of(&outbound).holds(Instant::now()));
    }

    #[tokio::test]
    async fn a_failed_direct_connection_goes_once_through_the_proxy_and_is_remembered() {
        let proxy = MockServer::start().await;
        Mock::given(header(
            "proxy-authorization",
            "Basic c29tZW9uZTpoaWRkZW4td29yZA==",
        ))
        .respond_with(ResponseTemplate::new(200))
        .mount(&proxy)
        .await;
        let outbound = beside_proxy(&with_login(&proxy.uri()));
        let target = closed_port_url();
        for calls in 1..=2 {
            let answer = outbound.send(true, |http| http.post(&target)).await;
            assert!(answer.expect("through the proxy").status().is_success());
            assert_eq!(seen(&proxy).await, calls);
            assert!(block_of(&outbound).holds(Instant::now()));
        }
        assert_eq!(outbound.take_route_news(), Some(Route::Proxy));
        assert_eq!(outbound.take_route_news(), None, "news is told once");
        let answer = outbound.send(false, |http| http.post(&target)).await;
        assert!(answer.is_ok(), "a repeat keeps the route that works");
        assert!(!format!("{outbound:?}").contains("hidden-word"));
    }

    #[tokio::test]
    async fn a_request_that_was_sent_is_never_sent_again_through_the_proxy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let target = format!("http://{}", listener.local_addr().expect("address"));
        let reader = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut start = [0u8; 64];
            stream.read(&mut start).expect("the request arrives")
        });
        let proxy = answering().await;
        let outbound = beside_proxy(&proxy.uri());
        let answer = outbound
            .send(true, |http| http.post(&target).body("paid"))
            .await;
        let error = answer.expect_err("the connection closes without an answer");
        assert!(!error.is_connect(), "{error:?}");
        assert!(reader.join().expect("reader") > 0);
        assert_eq!(seen(&proxy).await, 0);
    }

    #[tokio::test]
    async fn a_proxy_that_is_gone_gives_way_to_a_direct_connection() {
        let upstream = answering().await;
        let outbound = beside_proxy(&closed_port_url());
        block_of(&outbound).note(Instant::now());
        let answer = outbound.send(true, |http| http.post(upstream.uri())).await;
        assert!(answer.expect("direct").status().is_success());
        assert_eq!(seen(&upstream).await, 1);
        assert!(!block_of(&outbound).holds(Instant::now()));
        assert_eq!(outbound.take_route_news(), Some(Route::Direct));
    }

    #[tokio::test]
    async fn an_error_of_both_routes_shows_no_login_and_blocks_nothing() {
        let outbound = beside_proxy(&with_login(&closed_port_url()));
        let target = closed_port_url();
        let answer = outbound.send(true, |http| http.post(&target)).await;
        let error = answer.expect_err("nothing listens");
        assert!(error.is_connect());
        let shown = Error::connect_failed(error);
        for text in [format!("{shown:?}"), shown.to_json().to_string()] {
            assert!(!text.contains("hidden-word"), "{text}");
        }
        assert!(!block_of(&outbound).holds(Instant::now()));
    }

    #[tokio::test]
    async fn a_silent_network_costs_one_short_wait_before_the_proxy_is_tried() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let target = format!("https://{}", silent.local_addr().expect("address"));
        let proxy = answering().await;
        let outbound = beside_proxy(&proxy.uri());
        let started = Instant::now();
        let answer = outbound.send(true, |http| http.post(&target)).await;
        assert!(answer.is_err(), "the test proxy opens no tunnel");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_host_that_direct_cannot_resolve_is_asked_of_the_proxy_as_one_tunnel() {
        use std::io::Write;
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = format!("http://{}", proxy.local_addr().expect("address"));
        let asked = std::thread::spawn(move || {
            let (mut stream, _) = proxy.accept().expect("accept");
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("the tunnel request");
                head.extend(byte);
            }
            let refusal = "HTTP/1.1 407 Proxy Authentication Required\r\n\r\n";
            stream.write_all(refusal.as_bytes()).expect("the refusal");
            drop(stream);
            proxy.set_nonblocking(true).expect("nonblocking");
            let has_second_try = proxy.accept().is_ok();
            (String::from_utf8_lossy(&head).into_owned(), has_second_try)
        });
        let outbound = beside_proxy(&with_login(&address));
        let target = "https://search.invalid/search";
        let answer = outbound.send(true, |http| http.post(target)).await;
        let error = Error::connect_failed(answer.expect_err("the proxy refuses the login"));
        assert!(!format!("{error:?}{}", error.to_json()).contains("hidden-word"));
        let (head, has_second_try) = asked.join().expect("the proxy thread");
        assert!(head.starts_with("CONNECT search.invalid:443 "), "{head}");
        assert!(
            head.to_lowercase().contains("proxy-authorization: basic "),
            "{head}"
        );
        assert!(!has_second_try);
    }

    #[tokio::test]
    async fn the_proxy_of_the_environment_serves_what_direct_cannot_reach() {
        if let Some(target) = proxy_probe::child_upstream() {
            let limit = AnswerLimit::Total(Duration::from_secs(10));
            let connect = Duration::from_secs(5);
            let outbound = Outbound::new(limit, connect, Policy::none, "testing").expect("client");
            for _ in 0..2 {
                let answer = outbound.send(true, |http| http.get(&target)).await;
                assert!(answer.expect("through the proxy").status().is_success());
            }
            let other = Outbound::new(limit, connect, Policy::none, "testing").expect("client");
            assert!(
                block_of(&other).holds(Instant::now()),
                "every client of the process remembers the block"
            );
            return;
        }
        let proxy = answering().await;
        let address = with_login(&proxy.uri());
        let output = tokio::task::spawn_blocking(move || {
            proxy_probe::run_child(
                "outbound::tests::the_proxy_of_the_environment_serves_what_direct_cannot_reach",
                &closed_port_url(),
                &address,
            )
        })
        .await
        .expect("join");
        proxy_probe::assert_child_passed(&output);
        assert_eq!(seen(&proxy).await, 2);
        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(!shown.contains("hidden-word"), "{shown}");
    }
}
