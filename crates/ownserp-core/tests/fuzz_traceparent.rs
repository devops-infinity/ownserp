#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a fuzz property fails loudly on any value it did not expect"
)]

use ownserp_core::TraceContext;
use proptest::prelude::*;

const CASES: u32 = 4000;

fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn nonzero_hex(text: &str, length: usize) -> bool {
    lower_hex(text, length) && text.bytes().any(|byte| byte != b'0')
}

fn w3c_accepts(value: &str) -> bool {
    let fields: Vec<&str> = value.trim().split('-').collect();
    let [version, trace_id, parent_id, flags, rest @ ..] = fields.as_slice() else {
        return false;
    };
    lower_hex(version, 2)
        && *version != "ff"
        && nonzero_hex(trace_id, 32)
        && nonzero_hex(parent_id, 16)
        && lower_hex(flags, 2)
        && (*version != "00" || rest.is_empty())
}

fn hex_field(length: usize) -> BoxedStrategy<String> {
    prop_oneof![
        4 => proptest::string::string_regex(&format!("[0-9a-f]{{{length}}}")).unwrap(),
        1 => Just("0".repeat(length)),
        1 => proptest::string::string_regex(&format!("[0-9a-fA-F]{{{length}}}")).unwrap(),
        1 => proptest::string::string_regex(&format!("[0-9a-g]{{{}}}", length.saturating_sub(1))).unwrap(),
        1 => proptest::string::string_regex(&format!("[0-9a-f]{{{}}}", length.saturating_add(1))).unwrap(),
        1 => ".{0,40}",
    ]
    .boxed()
}

fn near_valid() -> impl Strategy<Value = String> {
    (
        prop_oneof![
            4 => Just("00".to_owned()),
            1 => Just("ff".to_owned()),
            1 => Just("01".to_owned()),
            1 => hex_field(2),
        ],
        hex_field(32),
        hex_field(16),
        hex_field(2),
        prop::option::of("[-0-9a-z]{0,12}"),
        "[ \t]{0,2}",
        "[ \t]{0,2}",
    )
        .prop_map(|(version, trace, parent, flags, extra, before, after)| {
            let mut value = format!("{before}{version}-{trace}-{parent}-{flags}");
            if let Some(extra) = extra {
                value.push('-');
                value.push_str(&extra);
            }
            value.push_str(&after);
            value
        })
}

fn check_accepted(value: &str, context: &TraceContext) -> Result<(), TestCaseError> {
    let trimmed = value.trim();
    let version = &trimmed[..2];
    prop_assert!(lower_hex(version, 2) && version != "ff", "{value:?}");
    prop_assert!(nonzero_hex(context.trace_id(), 32), "{value:?}");
    prop_assert!(nonzero_hex(context.parent_id(), 16), "{value:?}");
    if version == "00" {
        prop_assert_eq!(trimmed.len(), 55, "{:?}", value);
    }
    let flags = u8::from_str_radix(&trimmed[53..55], 16).unwrap();
    prop_assert_eq!(context.is_sampled(), flags & 1 == 1);
    let child = context.child_traceparent("00f067aa0ba902b7");
    prop_assert_eq!(child.len(), 55);
    let expected_flags = if context.is_sampled() { "01" } else { "00" };
    prop_assert_eq!(
        child,
        format!(
            "00-{}-00f067aa0ba902b7-{expected_flags}",
            context.trace_id()
        )
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn any_text_parses_without_panic_and_matches_the_w3c_rules(value in ".{0,120}") {
        let parsed = TraceContext::from_traceparent(&value);
        prop_assert_eq!(parsed.is_some(), w3c_accepts(&value), "{:?}", value);
        if let Some(context) = parsed {
            check_accepted(&value, &context)?;
        }
    }

    #[test]
    fn a_value_near_the_w3c_shape_is_accepted_only_when_exact(value in near_valid()) {
        let parsed = TraceContext::from_traceparent(&value);
        prop_assert_eq!(parsed.is_some(), w3c_accepts(&value), "{:?}", value);
        if let Some(context) = parsed {
            check_accepted(&value, &context)?;
        }
    }
}
