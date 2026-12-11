use rmcp::RoleServer;
use rmcp::model::{CallToolResult, MetaObject};
use rmcp::service::RequestContext;

use crate::audit::{CallIdentity, Surface};
use crate::trace::TraceContext;

const MAX_REQUEST_ID_CHARS: usize = 128;

pub(super) fn echo_trace(
    identity: &CallIdentity,
    span_id: Option<&str>,
    mut call_result: CallToolResult,
) -> CallToolResult {
    if let (Some(trace), Some(span_id)) = (identity.trace(), span_id) {
        let meta = call_result.meta.get_or_insert_with(MetaObject::new);
        meta.set_traceparent(trace.child_traceparent(span_id));
        if let Some(state) = identity.tracestate() {
            meta.set_tracestate(state);
        }
    }
    call_result
}

pub(super) fn identity_of(context: &RequestContext<RoleServer>) -> CallIdentity {
    let identity = identity_from(
        context.extensions.get::<axum::http::request::Parts>(),
        context.meta.get_traceparent(),
        &context.id.to_string(),
    );
    let meta_traceparent = context
        .meta
        .get_traceparent()
        .is_some_and(|value| TraceContext::from_traceparent(value).is_some());
    if meta_traceparent {
        identity.with_tracestate(context.meta.get_tracestate())
    } else {
        identity
    }
}

fn identity_from(
    parts: Option<&axum::http::request::Parts>,
    meta_traceparent: Option<&str>,
    rpc_id: &str,
) -> CallIdentity {
    let header = |name: &str| {
        parts
            .and_then(|parts| parts.headers.get(name))
            .and_then(|value| value.to_str().ok())
    };
    let surface = if parts.is_some() {
        Surface::Http
    } else {
        Surface::Stdio
    };
    let mut identity = parts
        .and_then(|parts| parts.extensions.get::<CallIdentity>())
        .cloned()
        .unwrap_or_default()
        .with_surface(surface);
    let meta_traceparent =
        meta_traceparent.filter(|value| TraceContext::from_traceparent(value).is_some());
    if meta_traceparent.is_some() {
        identity = identity.with_traceparent(meta_traceparent);
    } else {
        if identity.trace().is_none() {
            identity = identity.with_traceparent(header("traceparent"));
        }
        identity = identity.with_tracestate(header("tracestate"));
    }
    if identity.request_id().is_none() {
        let request_id = header("x-request-id")
            .filter(|value| valid_request_id(value))
            .or_else(|| valid_request_id(rpc_id).then_some(rpc_id));
        identity = identity.with_request_id(request_id);
    }
    identity
}

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID_CHARS
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::super::tests::TRACEPARENT;
    use super::*;

    #[test]
    fn request_id_validation_accepts_only_the_documented_characters() {
        assert!(valid_request_id("d1f2-3a4b"));
        assert!(valid_request_id("req.123_ABC"));
        assert!(valid_request_id(&"a".repeat(MAX_REQUEST_ID_CHARS)));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("has space"));
        assert!(!valid_request_id("urn:req:1"));
        assert!(!valid_request_id(&"a".repeat(MAX_REQUEST_ID_CHARS + 1)));
    }

    #[test]
    fn an_http_call_reads_its_trace_and_request_id_from_the_headers_or_the_meta() {
        let request = axum::http::Request::builder()
            .header("traceparent", TRACEPARENT)
            .header("x-request-id", "abc-123")
            .body(())
            .expect("request");
        let (parts, ()) = request.into_parts();
        let identity = identity_from(Some(&parts), None, "9");
        assert_eq!(identity.surface(), Surface::Http);
        assert_eq!(identity.request_id(), Some("abc-123"));
        assert_eq!(
            identity.trace().map(TraceContext::parent_id),
            Some("00f067aa0ba902b7")
        );
        let meta = "00-11111111111111111111111111111111-2222222222222222-00";
        let from_meta = identity_from(Some(&parts), Some(meta), "9");
        assert_eq!(
            from_meta.trace().map(TraceContext::trace_id),
            Some("11111111111111111111111111111111")
        );
        let stdio = identity_from(None, Some("not-a-traceparent"), "4");
        assert_eq!(stdio.surface(), Surface::Stdio);
        assert!(stdio.trace().is_none());
        assert_eq!(stdio.request_id(), Some("4"));
        let unsafe_id = identity_from(None, None, "bad id\n");
        assert_eq!(unsafe_id.request_id(), None);
    }

    #[test]
    fn a_call_identity_placed_by_the_http_layer_keeps_its_caller() {
        let mut request = axum::http::Request::builder()
            .header("x-request-id", "from-header")
            .body(())
            .expect("request");
        request.extensions_mut().insert(
            CallIdentity::rest()
                .with_caller(Some("team-a"))
                .with_request_id(Some("from-layer")),
        );
        let (parts, ()) = request.into_parts();
        let identity = identity_from(Some(&parts), None, "1");
        assert_eq!(identity.surface(), Surface::Http);
        assert_eq!(identity.caller(), Some("team-a"));
        assert_eq!(identity.request_id(), Some("from-layer"));
    }

    #[test]
    fn the_tracestate_travels_with_its_traceparent_only() {
        let request = axum::http::Request::builder()
            .header("traceparent", TRACEPARENT)
            .header("tracestate", "vendor=abc,other=1")
            .body(())
            .expect("request");
        let (parts, ()) = request.into_parts();
        let echoed = echo_trace(
            &identity_from(Some(&parts), None, "1"),
            Some("1111111111111111"),
            CallToolResult::success(Vec::new()),
        );
        assert_eq!(
            echoed.meta.as_ref().and_then(MetaObject::get_tracestate),
            Some("vendor=abc,other=1")
        );
        let lone = axum::http::Request::builder()
            .header("tracestate", "vendor=abc")
            .body(())
            .expect("request");
        let (parts, ()) = lone.into_parts();
        assert_eq!(identity_from(Some(&parts), None, "1").tracestate(), None);
        let oversized = CallIdentity::default()
            .with_traceparent(Some(TRACEPARENT))
            .with_tracestate(Some(&"a".repeat(600)));
        assert_eq!(oversized.tracestate(), None);
    }

    #[test]
    fn the_echoed_traceparent_keeps_the_trace_and_names_the_new_span() {
        let request = axum::http::Request::builder()
            .header("traceparent", TRACEPARENT)
            .body(())
            .expect("request");
        let (parts, ()) = request.into_parts();
        let from_header = identity_from(Some(&parts), None, "1");
        let echoed = echo_trace(
            &from_header,
            Some("1111111111111111"),
            CallToolResult::success(Vec::new()),
        );
        assert_eq!(
            echoed.meta.as_ref().and_then(MetaObject::get_traceparent),
            Some("00-0af7651916cd43dd8448eb211c80319c-1111111111111111-01")
        );
        let untraced = echo_trace(
            &identity_from(None, None, "1"),
            Some("1111111111111111"),
            CallToolResult::success(Vec::new()),
        );
        assert!(untraced.meta.is_none());
    }
}
