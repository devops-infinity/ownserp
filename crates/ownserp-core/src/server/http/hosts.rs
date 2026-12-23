use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::HeaderValue;
use axum::middleware::Next;
use axum::response::Response;

use super::{HttpState, refusal, request_id_of};
use crate::config::{HostIdentity, bind_host, is_local_host, parse_host};
use crate::error::{Error, code};
use crate::sync::lock;

pub(super) const HOST_REMEDY: &str = "Call the server by a name or address it accepts: every local address and local name when no list is set, else a host on the operator's list. For another name, the operator adds this Host to the profile's allowed_hosts, which a running server reads within a second, or to OWNSERP_ALLOWED_HOSTS, which needs a restart.";
pub(super) const ORIGIN_REMEDY: &str = "Call the server from a page on a local address or name, from a client that sends no Origin header and no cross-site Sec-Fetch-Site header, or over stdio.";
const SEC_FETCH_SITE: &str = "sec-fetch-site";

/// The Host headers the server takes: the operator's list, or each local host and the bind address.
#[derive(Debug, Clone)]
pub(super) struct AcceptedHosts {
    hosts: Vec<HostIdentity>,
    should_accept_local_hosts: bool,
}

impl AcceptedHosts {
    pub(super) fn new(bind: &str, configured_hosts: Option<&[String]>) -> Self {
        let parse_hosts =
            |hosts: &[String]| hosts.iter().filter_map(|host| parse_host(host)).collect();
        match configured_hosts.filter(|hosts| !hosts.is_empty()) {
            Some(hosts) => Self {
                hosts: parse_hosts(hosts),
                should_accept_local_hosts: false,
            },
            None => Self {
                hosts: parse_hosts(&bind_hosts(bind)),
                should_accept_local_hosts: true,
            },
        }
    }

    fn accept(&self, host: &HostIdentity) -> bool {
        self.should_accept_local_hosts && is_local_host(&host.host)
            || self.hosts.iter().any(|allowed| host_matches(host, allowed))
    }
}

/// The accepted hosts under the `allowed_hosts` of the profile as it is now.
#[derive(Debug)]
pub(super) struct LiveHosts {
    bind: String,
    built: Mutex<(Option<Vec<String>>, Arc<AcceptedHosts>)>,
}

impl LiveHosts {
    pub(super) fn new(bind: &str, configured_hosts: Option<&[String]>) -> Self {
        Self {
            bind: bind.to_owned(),
            built: Mutex::new((
                configured_hosts.map(<[String]>::to_vec),
                Arc::new(AcceptedHosts::new(bind, configured_hosts)),
            )),
        }
    }

    fn current(&self, configured_hosts: Option<&[String]>) -> Arc<AcceptedHosts> {
        let mut built = lock(&self.built);
        if built.0.as_deref() != configured_hosts {
            *built = (
                configured_hosts.map(<[String]>::to_vec),
                Arc::new(AcceptedHosts::new(&self.bind, configured_hosts)),
            );
        }
        Arc::clone(&built.1)
    }
}

/// An `http` or `https` origin on this machine or a private network, which no public web page can send.
fn is_local_origin(value: &HeaderValue) -> bool {
    value
        .to_str()
        .ok()
        .and_then(|origin| {
            origin
                .strip_prefix("http://")
                .or_else(|| origin.strip_prefix("https://"))
        })
        .and_then(parse_host)
        .is_some_and(|origin| is_local_host(&origin.host))
}

pub(super) async fn reject_origin(request: Request, next: Next) -> Response {
    let mut origins = request
        .headers()
        .get_all(axum::http::header::ORIGIN)
        .iter()
        .peekable();
    let message = if origins.peek().is_some() {
        (!origins.all(is_local_origin)).then_some(
            "this server refuses an Origin header that names no local address or local name",
        )
    } else if is_cross_site(&request) {
        Some(
            "this server refuses a browser request whose Sec-Fetch-Site is not same-origin or none",
        )
    } else {
        None
    };
    if let Some(message) = message {
        return refusal(
            Error::Refused {
                code: code::ORIGIN_REFUSED,
                message: message.to_owned(),
                remedy: ORIGIN_REMEDY,
            },
            request_id_of(&request).as_deref(),
            None,
        );
    }
    next.run(request).await
}

fn is_cross_site(request: &Request) -> bool {
    request
        .headers()
        .get_all(SEC_FETCH_SITE)
        .iter()
        .any(|value| {
            value.to_str().ok().is_none_or(|site| {
                let site = site.trim();
                !(site.eq_ignore_ascii_case("same-origin") || site.eq_ignore_ascii_case("none"))
            })
        })
}

fn host_refusal(message: &str, request: &Request) -> Response {
    refusal(
        Error::Refused {
            code: code::HOST_REFUSED,
            message: message.to_owned(),
            remedy: HOST_REMEDY,
        },
        request_id_of(request).as_deref(),
        None,
    )
}

pub(super) async fn require_host(
    State(state): State<HttpState>,
    request: Request,
    next: Next,
) -> Response {
    let mut values = request.headers().get_all(axum::http::header::HOST).iter();
    let first = values.next();
    if values.next().is_some() {
        return host_refusal("the request carries more than one Host header", &request);
    }
    let host = match first {
        Some(value) => value.to_str().ok().and_then(parse_host),
        None => request
            .uri()
            .authority()
            .and_then(|authority| parse_host(authority.as_str())),
    };
    let Some(host) = host else {
        return host_refusal("the Host header is missing or malformed", &request);
    };
    let context = state.handler.context();
    let accepted_hosts = state
        .accepted_hosts
        .current(context.settings.allowed_hosts());
    if accepted_hosts.accept(&host) {
        next.run(request).await
    } else {
        host_refusal(
            "the Host header is not in this server's allowed list",
            &request,
        )
    }
}

fn host_matches(request: &HostIdentity, allowed: &HostIdentity) -> bool {
    request.host == allowed.host
        && match allowed.port {
            Some(port) => request.port == Some(port),
            None => true,
        }
}

fn bind_hosts(bind: &str) -> [String; 3] {
    let host = bind_host(bind);
    if unspecified_bind(bind) {
        tracing::info!(
            bind = %bind,
            "clients reach this server by any local address or local name; a public host name needs OWNSERP_ALLOWED_HOSTS"
        );
    }
    let authority_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    [
        authority_host.clone(),
        bind.to_owned(),
        format!("{authority_host}:443"),
    ]
}

fn unspecified_bind(bind: &str) -> bool {
    bind_host(bind)
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_unspecified())
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{json_of, probe, state};
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::http::{HeaderValue, StatusCode};
    use axum::middleware;
    use axum::routing::get;
    use tower::ServiceExt;

    fn host_app(state: HttpState) -> Router {
        Router::new()
            .route("/probe", get(|| async { "ok" }))
            .layer(middleware::from_fn_with_state(state.clone(), require_host))
            .with_state(state)
    }

    async fn host_status(allowed: &str, uri: &str, host_header: Option<&str>) -> StatusCode {
        let scratch = ScratchDir::new("host-status");
        let mut state = state(&scratch, &[]);
        state.accepted_hosts = Arc::new(LiveHosts {
            bind: String::new(),
            built: Mutex::new((
                None,
                Arc::new(AcceptedHosts::new("", Some(&[allowed.to_owned()]))),
            )),
        });
        let mut builder = HttpRequest::builder().uri(uri);
        if let Some(host) = host_header {
            builder = builder.header(axum::http::header::HOST, host);
        }
        let request = builder.body(Body::empty()).expect("request");
        host_app(state)
            .oneshot(request)
            .await
            .expect("response")
            .status()
    }

    fn matches_entry(allowed: &str, host: &str) -> bool {
        host_matches(
            &parse_host(host).expect("host"),
            &parse_host(allowed).expect("allowed"),
        )
    }

    #[tokio::test]
    async fn an_origin_header_is_rejected() {
        let router = Router::new()
            .route("/probe", get(|| async { "ok" }))
            .layer(middleware::from_fn(reject_origin));
        let request = HttpRequest::builder()
            .uri("/probe")
            .header(axum::http::header::HOST, "localhost")
            .header(axum::http::header::ORIGIN, "https://example.org")
            .body(Body::empty())
            .expect("request");
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_local_origin_passes_and_any_other_is_refused() {
        let router = Router::new()
            .route("/probe", get(|| async { "ok" }))
            .layer(middleware::from_fn(reject_origin));
        for (origins, expected) in [
            (&["http://localhost:3000"][..], StatusCode::OK),
            (&["https://192.168.1.5"], StatusCode::OK),
            (&["http://[::1]:3000"], StatusCode::OK),
            (&["http://nas.lan:8080"], StatusCode::OK),
            (&["https://evil.example"], StatusCode::FORBIDDEN),
            (&["https://localhost.evil.example"], StatusCode::FORBIDDEN),
            (&["null"], StatusCode::FORBIDDEN),
            (
                &["chrome-extension://abcdefghijklmnop"],
                StatusCode::FORBIDDEN,
            ),
            (
                &["http://localhost:3000", "https://evil.example"],
                StatusCode::FORBIDDEN,
            ),
        ] {
            let mut request = HttpRequest::builder()
                .uri("/probe")
                .header(SEC_FETCH_SITE, "cross-site");
            for origin in origins {
                request = request.header(axum::http::header::ORIGIN, *origin);
            }
            let request = request.body(Body::empty()).expect("request");
            let response = router.clone().oneshot(request).await.expect("response");
            assert_eq!(response.status(), expected, "{origins:?}");
        }
    }

    #[tokio::test]
    async fn a_fetch_site_other_than_same_origin_or_none_is_refused() {
        let router = Router::new()
            .route("/probe", get(|| async { "ok" }))
            .layer(middleware::from_fn(reject_origin));
        for (site, expected) in [
            (Some("cross-site"), StatusCode::FORBIDDEN),
            (Some("same-site"), StatusCode::FORBIDDEN),
            (Some("same-origin"), StatusCode::OK),
            (Some("none"), StatusCode::OK),
            (None, StatusCode::OK),
        ] {
            let mut builder = HttpRequest::builder()
                .uri("/probe")
                .header(axum::http::header::HOST, "localhost");
            if let Some(site) = site {
                builder = builder.header(SEC_FETCH_SITE, site);
            }
            let request = builder.body(Body::empty()).expect("request");
            let response = router.clone().oneshot(request).await.expect("response");
            assert_eq!(response.status(), expected, "{site:?}");
            if expected == StatusCode::FORBIDDEN {
                let body = json_of(response).await;
                assert_eq!(body["code"], "ownserp.origin_refused");
                assert!(
                    body["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("Sec-Fetch-Site")),
                    "{body}"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_http2_style_authority_counts_as_the_host() {
        assert_eq!(
            host_status("localhost", "http://localhost/probe", None).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn a_repeated_host_header_is_refused() {
        let scratch = ScratchDir::new("repeated-host");
        let router = host_app(state(&scratch, &[]));
        let mut request = probe();
        request.headers_mut().append(
            axum::http::header::HOST,
            HeaderValue::from_static("localhost"),
        );
        let response = router.oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = json_of(response).await;
        assert_eq!(body["code"], "ownserp.host_refused");
        assert!(
            body["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("more than one"))
        );
    }

    #[test]
    fn a_host_entry_with_a_port_must_match_the_port() {
        assert!(matches_entry("example.com:443", "example.com:443"));
        assert!(!matches_entry("example.com:443", "example.com:8080"));
    }

    #[test]
    fn host_matching_ignores_case_and_refuses_a_trailing_dot() {
        assert!(matches_entry("example.com", "Example.COM"));
        assert!(!matches_entry("example.com", "Example.COM."));
    }

    #[test]
    fn the_host_parser_keeps_ipv6_and_rejects_a_bare_colon() {
        assert_eq!(
            parse_host("[::1]:8777").expect("ipv6").host,
            "::1".to_owned()
        );
        assert_eq!(parse_host("127.0.0.1:8777").expect("ipv4").port, Some(8777));
        assert!(parse_host("::1").is_none());
        assert!(parse_host(":443").is_none());
        assert!(parse_host("has space").is_none());
    }

    #[tokio::test]
    async fn a_host_entry_with_a_port_rejects_another_port() {
        assert_eq!(
            host_status("example.com:443", "/probe", Some("example.com:8080")).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn an_invalid_host_header_is_rejected_instead_of_using_the_uri() {
        assert_eq!(
            host_status("localhost", "http://localhost/probe", Some("bad host")).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn a_bare_colon_host_does_not_pass_the_ipv6_allowlist() {
        assert_eq!(
            host_status("::1", "/probe", Some(":443")).await,
            StatusCode::FORBIDDEN
        );
    }

    fn accepts(bind: &str, configured_hosts: Option<&[String]>, host: &str) -> bool {
        AcceptedHosts::new(bind, configured_hosts).accept(&parse_host(host).expect(host))
    }

    #[test]
    fn a_local_host_is_accepted_on_every_bind_with_nothing_set() {
        for bind in ["127.0.0.1:8777", "0.0.0.0:8777", "[::]:8777"] {
            for host in [
                "localhost:8777",
                "127.0.0.1:8777",
                "[::1]:8777",
                "192.168.1.5:8777",
                "10.0.0.5",
                "172.16.4.2:9000",
                "169.254.1.1",
                "100.64.0.1:8777",
                "[fd00::1]:8777",
                "[fe80::1]:8777",
                "app.localhost",
                "workstation:8777",
                "nas.lan:8777",
                "nas.local",
                "nas.home.arpa",
                "search.internal",
            ] {
                assert!(accepts(bind, None, host), "{bind} {host}");
            }
            for host in [
                "evil.example",
                "evil.example:8777",
                "8.8.8.8:8777",
                "192.168.1.5.evil.example",
                "localhost.evil.example",
            ] {
                assert!(!accepts(bind, None, host), "{bind} {host}");
            }
        }
    }

    #[test]
    fn a_public_bind_address_accepts_its_own_name_and_a_set_list_is_exact() {
        assert!(accepts(
            "search.example.com:8777",
            None,
            "search.example.com:8777"
        ));
        assert!(accepts("203.0.113.7:8777", None, "203.0.113.7:443"));
        assert!(accepts("[2001:db8::1]:8777", None, "[2001:db8::1]:443"));
        let configured_hosts = ["search.example.com".to_owned()];
        assert!(accepts(
            "0.0.0.0:8777",
            Some(&configured_hosts),
            "search.example.com"
        ));
        assert!(!accepts(
            "0.0.0.0:8777",
            Some(&configured_hosts),
            "192.168.1.5:8777"
        ));
        assert!(accepts("0.0.0.0:8777", Some(&[]), "192.168.1.5:8777"));
    }

    #[test]
    fn an_unspecified_bind_is_recognized() {
        assert!(unspecified_bind("0.0.0.0:8777"));
        assert!(unspecified_bind("[::]:8777"));
        assert!(!unspecified_bind("127.0.0.1:8777"));
        assert!(!unspecified_bind("localhost:8777"));
    }
}
