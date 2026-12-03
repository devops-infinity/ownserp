use serde_json::Value;

use super::STANDARD_FIELD_CHARS;
use crate::text::{cap, sanitize, sanitize_multiline};
use crate::types::Preset;

pub(crate) fn sanitize_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(sanitize(text)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .filter(|item| !item.is_null())
                .map(sanitize_value)
                .collect(),
        ),
        Value::Object(map) => {
            let mut cleaned = serde_json::Map::new();
            for (key, item) in map {
                if item.is_null() {
                    continue;
                }
                let key = sanitize(key);
                if !cleaned.contains_key(&key) {
                    cleaned.insert(key, sanitize_value(item));
                }
            }
            Value::Object(cleaned)
        }
        other => other.clone(),
    }
}

pub(super) fn number_or_text(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => text_field(value, key),
    }
}

pub(super) fn text_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(sanitize)
        .filter(|text| !text.is_empty())
}

pub(super) fn multiline_text_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(sanitize_multiline)
        .filter(|text| !text.is_empty())
}

pub(super) fn text_or_number_field(value: &Value, key: &str) -> Option<String> {
    let text = match value.get(key)? {
        Value::String(text) => sanitize(text),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if text.is_empty() { None } else { Some(text) }
}

fn capped_field(value: &Value, key: &str, max_chars: usize) -> (Option<String>, bool) {
    match text_field(value, key) {
        Some(text) => {
            let (capped, truncated) = cap(&text, max_chars);
            (Some(capped), truncated)
        }
        None => (None, false),
    }
}

pub(super) fn number_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

pub(super) fn integer_field(value: &Value, key: &str) -> Option<u32> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|raw| u32::try_from(raw).ok())
}

pub(super) fn count_field(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

pub(super) fn text_array(value: &Value, key: &str) -> Option<Vec<String>> {
    let items = value.get(key)?.as_array()?;
    let out: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .map(sanitize)
        .filter(|text| !text.is_empty())
        .collect();
    if out.is_empty() { None } else { Some(out) }
}

pub(super) fn text_or_object_array(value: &Value, key: &str) -> Option<Vec<Value>> {
    let items = value.get(key)?.as_array()?;
    let out: Vec<Value> = items
        .iter()
        .filter_map(|item| match sanitize_value(item) {
            Value::String(text) if !text.is_empty() => Some(Value::String(text)),
            Value::Object(map) if !map.is_empty() => Some(Value::Object(map)),
            _ => None,
        })
        .collect();
    if out.is_empty() { None } else { Some(out) }
}

pub(super) fn array<'a>(raw: &'a Value, key: &str) -> &'a [Value] {
    raw.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(super) fn object<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw.get(key).filter(|value| value.is_object())
}

pub(super) fn tiered_text(value: &Value, key: &str, preset: Preset) -> (Option<String>, bool) {
    match preset {
        Preset::Minimal => (None, false),
        Preset::Standard => capped_field(value, key, STANDARD_FIELD_CHARS),
        Preset::Full => (text_field(value, key), false),
    }
}

pub(super) fn unless_minimal<T>(preset: Preset, read: impl FnOnce() -> Option<T>) -> Option<T> {
    if preset == Preset::Minimal {
        None
    } else {
        read()
    }
}

pub(super) fn full_only<T>(preset: Preset, read: impl FnOnce() -> Option<T>) -> Option<T> {
    if preset == Preset::Full { read() } else { None }
}

pub(super) fn sanitized_array(value: &Value, key: &str) -> Option<Vec<Value>> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().map(sanitize_value).collect())
}

pub(super) fn sanitized_object(value: &Value, key: &str) -> Option<Value> {
    object(value, key).map(sanitize_value)
}

pub(super) fn sanitized_non_null(value: &Value, key: &str) -> Option<Value> {
    value
        .get(key)
        .filter(|inner| !inner.is_null())
        .map(sanitize_value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_collision_keeps_the_first_value() {
        let value: Value = serde_json::from_str("{\"a\":1,\"a\u{200B}\":2}").expect("json");
        let cleaned = sanitize_value(&value);
        assert_eq!(cleaned.get("a").and_then(Value::as_u64), Some(1));
    }
}
