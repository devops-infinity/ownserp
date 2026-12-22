use rmcp::model::CallToolResult;
use serde_json::{Map, Value};

use crate::trace::TraceContext;

const MAX_ARGUMENT_NAMES: usize = 32;
const MAX_ARGUMENT_NAME_CHARS: usize = 40;
const MAX_LABEL_CHARS: usize = 128;
const MAX_TRACESTATE_CHARS: usize = 512;
const OK_OUTCOME: &str = "ok";
const UNNAMED_FAILURE: &str = crate::error::code::INTERNAL_ERROR;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub(crate) enum Surface {
    Stdio,
    Http,
    #[default]
    Rest,
    Cli,
}

impl Surface {
    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Rest => "rest",
            Self::Cli => "cli",
        }
    }
}

tokio::task_local! {
    static SURFACE: Surface;
}

pub(crate) async fn on_surface<F: std::future::Future>(surface: Surface, call: F) -> F::Output {
    SURFACE.scope(surface, call).await
}

/// The command line prints each failure itself, so a log line above it would repeat it.
pub(crate) fn prints_its_own_failures() -> bool {
    SURFACE
        .try_with(|surface| *surface == Surface::Cli)
        .unwrap_or(false)
}

/// Who made a tool call and through which surface, for the audit log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallIdentity {
    surface: Surface,
    caller: Option<String>,
    request_id: Option<String>,
    trace: Option<TraceContext>,
    trace_state: Option<String>,
}

impl CallIdentity {
    #[must_use]
    pub(crate) fn new(surface: Surface) -> Self {
        Self {
            surface,
            ..Self::default()
        }
    }

    #[must_use]
    pub(crate) fn http() -> Self {
        Self::new(Surface::Http)
    }

    #[must_use]
    pub(crate) fn rest() -> Self {
        Self::new(Surface::Rest)
    }

    /// Identity for a call made from the command line.
    #[must_use]
    pub fn cli() -> Self {
        Self::new(Surface::Cli)
    }

    #[must_use]
    pub(crate) fn with_surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
        self
    }

    #[must_use]
    pub(crate) fn with_caller(mut self, caller: Option<&str>) -> Self {
        self.caller = caller.and_then(clean_label);
        self
    }

    #[must_use]
    pub(crate) fn with_request_id(mut self, request_id: Option<&str>) -> Self {
        self.request_id = request_id.and_then(clean_label);
        self
    }

    #[must_use]
    pub(crate) fn with_traceparent(mut self, traceparent: Option<&str>) -> Self {
        self.trace = traceparent.and_then(TraceContext::from_traceparent);
        self
    }

    #[must_use]
    pub(crate) fn with_tracestate(mut self, tracestate: Option<&str>) -> Self {
        self.trace_state = tracestate
            .map(str::trim)
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= MAX_TRACESTATE_CHARS
                    && value
                        .chars()
                        .all(|character| matches!(character, ' '..='~'))
            })
            .map(str::to_owned);
        self
    }

    #[must_use]
    pub(crate) fn tracestate(&self) -> Option<&str> {
        self.trace.as_ref().and(self.trace_state.as_deref())
    }

    #[must_use]
    pub(crate) const fn surface(&self) -> Surface {
        self.surface
    }

    #[must_use]
    pub(crate) fn caller(&self) -> Option<&str> {
        self.caller.as_deref()
    }

    #[must_use]
    pub(crate) fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }

    #[must_use]
    pub(crate) const fn trace(&self) -> Option<&TraceContext> {
        self.trace.as_ref()
    }
}

fn clean_label(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_LABEL_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

pub(crate) struct AuditEntry<'a> {
    pub(crate) identity: &'a CallIdentity,
    pub(crate) tool: &'a str,
    pub(crate) arguments: Option<&'a Map<String, Value>>,
    pub(crate) outcome: &'a str,
    pub(crate) duration_ms: u64,
    pub(crate) span_id: Option<&'a str>,
}

pub(crate) fn outcome_of(result: &CallToolResult) -> String {
    if result.is_error != Some(true) {
        return OK_OUTCOME.to_owned();
    }
    result
        .structured_content
        .as_ref()
        .and_then(|body| body.get("code"))
        .and_then(Value::as_str)
        .filter(|code| code.starts_with("ownserp."))
        .unwrap_or(UNNAMED_FAILURE)
        .to_owned()
}

pub(crate) fn argument_names(arguments: Option<&Map<String, Value>>) -> String {
    let mut names: Vec<&str> = arguments
        .into_iter()
        .flat_map(Map::keys)
        .map(String::as_str)
        .filter(|name| is_loggable_name(name))
        .collect();
    names.sort_unstable();
    names.truncate(MAX_ARGUMENT_NAMES);
    names.join(",")
}

fn is_loggable_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ARGUMENT_NAME_CHARS
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn record(entry: &AuditEntry<'_>) {
    let trace = entry.identity.trace();
    tracing::info!(
        target: "ownserp::audit",
        surface = entry.identity.surface().label(),
        caller = entry.identity.caller().unwrap_or("none"),
        tool = entry.tool,
        outcome = entry.outcome,
        duration_ms = entry.duration_ms,
        arguments = %argument_names(entry.arguments),
        request_id = entry.identity.request_id().unwrap_or(""),
        trace_id = trace.map_or("", TraceContext::trace_id),
        span_id = entry.span_id.unwrap_or(""),
        "tool call"
    );
}

#[cfg(test)]
pub(crate) mod capture {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    pub(crate) type Events = Arc<Mutex<Vec<BTreeMap<String, String>>>>;

    struct Fields<'a>(&'a mut BTreeMap<String, String>);

    impl Visit for Fields<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().to_owned(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.0.insert(field.name().to_owned(), value.to_string());
        }
    }

    pub(crate) struct AuditCapture(pub(crate) Events);

    impl Subscriber for AuditCapture {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target() == "ownserp::audit"
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &Event<'_>) {
            let mut fields = BTreeMap::new();
            event.record(&mut Fields(&mut fields));
            if let Ok(mut events) = self.0.lock() {
                events.push(fields);
            }
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    struct WarningCapture(Events);

    impl Subscriber for WarningCapture {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &Event<'_>) {
            AuditCapture(Events::clone(&self.0)).event(event);
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    pub(crate) fn warnings_during(action: impl FnOnce()) -> Vec<BTreeMap<String, String>> {
        let events = Events::default();
        tracing::subscriber::with_default(WarningCapture(Events::clone(&events)), action);
        events.lock().expect("events").clone()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::capture::{AuditCapture, Events};
    use super::*;

    const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01";

    fn captured(entry: &AuditEntry<'_>) -> std::collections::BTreeMap<String, String> {
        let events: Events = Events::default();
        tracing::subscriber::with_default(AuditCapture(Events::clone(&events)), || {
            record(entry);
        });
        let mut events = events.lock().expect("lock");
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    #[test]
    fn a_record_writes_one_audit_event_with_every_field() {
        let identity = CallIdentity::http()
            .with_caller(Some("reader"))
            .with_request_id(Some("req-1"))
            .with_traceparent(Some(TRACEPARENT));
        let arguments = json!({"q": "secret words", "num": 10});
        let fields = captured(&AuditEntry {
            identity: &identity,
            tool: "search",
            arguments: arguments.as_object(),
            outcome: "ownserp.deadline_exceeded",
            duration_ms: 42,
            span_id: Some("b7ad6b7169203331"),
        });
        let expected = [
            ("surface", "http"),
            ("caller", "reader"),
            ("tool", "search"),
            ("outcome", "ownserp.deadline_exceeded"),
            ("duration_ms", "42"),
            ("arguments", "num,q"),
            ("request_id", "req-1"),
            ("trace_id", "0af7651916cd43dd8448eb211c80319c"),
            ("span_id", "b7ad6b7169203331"),
        ];
        for (name, value) in expected {
            assert_eq!(fields.get(name).map(String::as_str), Some(value), "{name}");
        }
        assert!(
            fields.values().all(|value| !value.contains("secret words")),
            "an argument value reached the audit log: {fields:?}"
        );
    }

    #[test]
    fn a_record_without_a_caller_or_a_trace_names_none_and_leaves_the_rest_empty() {
        let identity = CallIdentity::default();
        let fields = captured(&AuditEntry {
            identity: &identity,
            tool: "usage",
            arguments: None,
            outcome: "ok",
            duration_ms: 0,
            span_id: None,
        });
        assert_eq!(fields["surface"], "rest");
        assert_eq!(fields["caller"], "none");
        assert_eq!(fields["outcome"], "ok");
        assert_eq!(fields["arguments"], "");
        assert_eq!(fields["request_id"], "");
        assert_eq!(fields["trace_id"], "");
        assert_eq!(fields["span_id"], "");
    }

    #[test]
    fn only_plain_argument_names_are_listed_never_values() {
        let long_name = "a".repeat(41);
        let arguments = json!({
            "url": "https://secret.example/?token=abc",
            "bad name": 1,
            "line\nbreak": 2,
            "": 3,
            long_name: 4,
        });
        let names = argument_names(arguments.as_object());
        assert_eq!(names, "url");
        assert_eq!(argument_names(None), "");
    }

    #[test]
    fn the_outcome_is_ok_or_the_error_code() {
        let ok = CallToolResult::structured(json!({"results": []}));
        assert_eq!(outcome_of(&ok), "ok");
        let refused = CallToolResult::structured_error(
            crate::error::Error::budget(crate::error::BudgetCause::Spent, "2 credits").to_json(),
        );
        assert_eq!(outcome_of(&refused), "ownserp.budget_refused");
        let unnamed = CallToolResult::structured_error(json!({"code": "other"}));
        assert_eq!(outcome_of(&unnamed), "ownserp.internal_error");
    }

    #[test]
    fn an_identity_drops_control_characters_and_an_invalid_trace() {
        let identity = CallIdentity::rest()
            .with_caller(Some("  ops\nteam "))
            .with_request_id(Some("   "))
            .with_traceparent(Some("not-a-traceparent"));
        assert_eq!(identity.caller(), Some("opsteam"));
        assert_eq!(identity.request_id(), None);
        assert!(identity.trace().is_none());
        assert_eq!(identity.surface(), Surface::Rest);
        assert_eq!(CallIdentity::new(Surface::Stdio).surface().label(), "stdio");
        assert_eq!(CallIdentity::cli().surface(), Surface::Cli);
        assert_eq!(CallIdentity::cli().surface().label(), "cli");
        assert_eq!(
            CallIdentity::new(Surface::Stdio)
                .with_surface(Surface::Http)
                .surface(),
            Surface::Http
        );
    }
}
