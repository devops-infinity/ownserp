use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;

use super::{HttpState, refusal, request_id_of};
use crate::config::{HostIdentity, bind_host, bind_is_loopback, parse_host};
use crate::error::{Error, code};

pub(super) const HOST_REMEDY: &str = "The operator must add this Host to OWNSERP_ALLOWED_HOSTS or the profile's allowed_hosts and restart the server.";
pub(super) const ORIGIN_REMEDY: &str = "Connect over stdio, or call the server from a non-browser client that sends no Origin header and no cross-site Sec-Fetch-Site header.";
const SEC_FETCH_SITE: &str = "sec-fetch-site";

pub(super) async fn reject_origin(request: Request, next: Next) -> Response {
    let message = if request.headers().contains_key(axum::http::header::ORIGIN) {
        Some("this server refuses requests that carry an Origin header")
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
    let accepted = state
        .allowed_hosts
        .iter()
        .filter_map(|allowed| parse_host(allowed))
        .any(|allowed| host_matches(&host, &allowed));
    if accepted {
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

pub(super) fn allowed_hosts(bind: &str, configured: Option<&[String]>) -> Vec<String> {
    if let Some(hosts) = configured
        && !hosts.is_empty()
    {
        return hosts.to_vec();
    }
    let host = bind_host(bind);
    if unspecified_bind(bind) {
        tracing::warn!(
            bind = %bind,
            "the bind address is unspecified and no allowed hosts are configured; requests will be rejected as host not allowed until OWNSERP_ALLOWED_HOSTS names the Host a client sends"
        );
    }
    let authority_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let mut hosts = vec![
        authority_host.clone(),
        bind.to_owned(),
        format!("{authority_host}:443"),
    ];
    if bind_is_loopback(bind) {
        for alias in ["localhost", "127.0.0.1", "[::1]"] {
            if !hosts.iter().any(|entry| entry == alias) {
                hosts.push(alias.to_owned());
            }
        }
    }
    hosts
}

fn unspecified_bind(bind: &str) -> bool {
    bind_host(bind)
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_unspecified())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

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
        state.allowed_hosts = Arc::new(vec![allowed.to_owned()]);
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

    #[test]
    fn a_loopback_bind_accepts_every_loopback_spelling() {
        let hosts = allowed_hosts("127.0.0.1:8777", None);
        assert!(hosts.iter().any(|host| host == "localhost"));
        assert!(hosts.iter().any(|host| host == "127.0.0.1"));
        assert!(hosts.iter().any(|host| host == "[::1]"));
    }

    #[test]
    fn an_ipv6_bind_formats_its_entries_with_brackets() {
        let hosts = allowed_hosts("[::1]:8777", None);
        assert!(hosts.iter().any(|host| host == "[::1]:443"));
        assert!(!hosts.iter().any(|host| host == "::1:443"));
    }

    #[test]
    fn an_unspecified_bind_is_recognized() {
        assert!(unspecified_bind("0.0.0.0:8777"));
        assert!(unspecified_bind("[::]:8777"));
        assert!(!unspecified_bind("127.0.0.1:8777"));
        assert!(!unspecified_bind("localhost:8777"));
    }
}
