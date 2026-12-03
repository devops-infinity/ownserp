use std::sync::atomic::{AtomicU64, Ordering};

const VERSION_CHARS: usize = 2;
const TRACE_ID_CHARS: usize = 32;
const PARENT_ID_CHARS: usize = 16;
const FLAGS_CHARS: usize = 2;
const SAMPLED_FLAG: u8 = 1;
const CURRENT_VERSION: &str = "00";
const INVALID_VERSION: &str = "ff";

/// W3C trace context parsed from a traceparent header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    trace_id: String,
    parent_id: String,
    is_sampled: bool,
}

impl TraceContext {
    /// Parses a traceparent header value; returns None when it is not valid.
    #[must_use]
    pub fn from_traceparent(value: &str) -> Option<Self> {
        let mut fields = value.trim().split('-');
        let version = fields.next()?;
        let trace_id = fields.next()?;
        let parent_id = fields.next()?;
        let flags = fields.next()?;
        let has_extra_fields = fields.next().is_some();
        let is_valid = is_lower_hex(version, VERSION_CHARS)
            && version != INVALID_VERSION
            && is_nonzero_hex(trace_id, TRACE_ID_CHARS)
            && is_nonzero_hex(parent_id, PARENT_ID_CHARS)
            && is_lower_hex(flags, FLAGS_CHARS)
            && !(version == CURRENT_VERSION && has_extra_fields);
        if !is_valid {
            return None;
        }
        let flag_bits = u8::from_str_radix(flags, 16).ok()?;
        Some(Self {
            trace_id: trace_id.to_owned(),
            parent_id: parent_id.to_owned(),
            is_sampled: flag_bits & SAMPLED_FLAG == SAMPLED_FLAG,
        })
    }

    /// Trace ID as 32 lowercase hex characters.
    #[must_use]
    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    /// ID of the caller's span as 16 lowercase hex characters.
    #[must_use]
    pub fn parent_id(&self) -> &str {
        &self.parent_id
    }

    /// Whether the caller marked the trace as sampled.
    #[must_use]
    pub const fn is_sampled(&self) -> bool {
        self.is_sampled
    }

    /// Traceparent value for a child span with the given span ID.
    #[must_use]
    pub fn child_traceparent(&self, span_id: &str) -> String {
        let flags = if self.is_sampled { "01" } else { "00" };
        format!("{CURRENT_VERSION}-{}-{span_id}-{flags}", self.trace_id)
    }
}

#[must_use]
pub(crate) fn new_span_id() -> String {
    static FALLBACK_SPAN: AtomicU64 = AtomicU64::new(1);
    let mut bytes = [0_u8; 8];
    if getrandom::fill(&mut bytes).is_ok() && bytes != [0_u8; 8] {
        hex::encode(bytes)
    } else {
        format!("{:016x}", FALLBACK_SPAN.fetch_add(1, Ordering::Relaxed))
    }
}

fn is_lower_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_nonzero_hex(text: &str, length: usize) -> bool {
    is_lower_hex(text, length) && text.bytes().any(|byte| byte != b'0')
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01";

    #[test]
    fn a_valid_traceparent_yields_its_ids_and_the_sampled_flag() {
        let context = TraceContext::from_traceparent(SAMPLE).expect("valid");
        assert_eq!(context.trace_id(), "0af7651916cd43dd8448eb211c80319c");
        assert_eq!(context.parent_id(), "00f067aa0ba902b7");
        assert!(context.is_sampled());
        let unsampled = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-00",
        )
        .expect("valid");
        assert!(!unsampled.is_sampled());
    }

    #[test]
    fn surrounding_space_is_ignored() {
        assert!(TraceContext::from_traceparent(&format!("  {SAMPLE} ")).is_some());
    }

    #[test]
    fn a_later_version_may_carry_extra_fields_but_version_00_may_not() {
        let later = "01-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01-extra";
        assert!(TraceContext::from_traceparent(later).is_some());
        let current = "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01-extra";
        assert!(TraceContext::from_traceparent(current).is_none());
    }

    #[test]
    fn malformed_values_are_refused() {
        let cases = [
            "",
            "garbage",
            "ff-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01",
            "00-0AF7651916CD43DD8448EB211C80319C-00f067aa0ba902b7-01",
            "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-zz",
            "00-0af7651916cd43dd8448eb211c80319-00f067aa0ba902b7-01",
            "00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7",
            "0-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01",
        ];
        for case in cases {
            assert!(TraceContext::from_traceparent(case).is_none(), "{case}");
        }
    }

    #[test]
    fn a_child_span_id_is_sixteen_nonzero_hex_and_differs_each_time() {
        let first = new_span_id();
        let second = new_span_id();
        assert_ne!(first, second);
        for span in [&first, &second] {
            assert!(is_nonzero_hex(span, PARENT_ID_CHARS), "{span}");
        }
    }

    #[test]
    fn the_child_traceparent_keeps_the_trace_and_the_flag_and_parses_again() {
        let context = TraceContext::from_traceparent(SAMPLE).expect("valid");
        let span = new_span_id();
        let child = context.child_traceparent(&span);
        let parsed = TraceContext::from_traceparent(&child).expect("a valid child");
        assert_eq!(parsed.trace_id(), context.trace_id());
        assert_eq!(parsed.parent_id(), span);
        assert!(parsed.is_sampled());
    }
}
