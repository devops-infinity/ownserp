use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::text::{self, ARGUMENT_ERROR_CHARS, LABEL_CHARS};

const SHOWN_VALUE_CHARS: usize = 40;

pub(super) fn parse<T: DeserializeOwned + JsonSchema + 'static>(
    arguments: Option<&Map<String, Value>>,
) -> Result<T> {
    let empty = Map::new();
    let object = arguments.unwrap_or(&empty);
    <T as serde::Deserialize>::deserialize(object).map_err(|error| {
        let (message, pointer) =
            describe_argument_error::<T>(&Value::Object(object.clone()), &error);
        match pointer {
            Some(pointer) => Error::InvalidField { message, pointer },
            None => Error::InvalidArgs(message),
        }
    })
}

fn pointer_token(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

const SECRET_MARKERS: &[&str] = &[
    "key",
    "token",
    "password",
    "passwd",
    "secret",
    "cookie",
    "authorization",
    "credential",
];
const SERDE_DATA_ERRORS: &[&str] = &[
    "invalid type:",
    "invalid value:",
    "invalid length",
    "unknown variant",
];

struct Culprit {
    path: String,
    pointer: String,
    value: Option<Value>,
    schema: Value,
    error: String,
    allowed: Option<Vec<String>>,
}

impl Culprit {
    fn unknown(path: String, pointer: String, allowed: Vec<String>) -> Self {
        Self {
            path,
            pointer,
            value: None,
            schema: Value::Null,
            error: String::new(),
            allowed: Some(allowed),
        }
    }
}

fn describe_argument_error<T: DeserializeOwned + JsonSchema + 'static>(
    arguments: &Value,
    error: &serde_json::Error,
) -> (String, Option<String>) {
    let root = rmcp::handler::server::tool::schema_for_input::<T>()
        .map(|schema| Value::Object(schema.as_ref().clone()))
        .unwrap_or(Value::Null);
    let text = error.to_string();
    let (line, pointer) = match locate::<T>(arguments, &root) {
        Some(culprit) => (explain(&culprit), Some(culprit.pointer)),
        None => (
            explain_unlocated(&text, &root),
            quoted_after(&text, "missing field `").map(|name| format!("/{}", pointer_token(&name))),
        ),
    };
    (text::clean(&line, ARGUMENT_ERROR_CHARS), pointer)
}

fn locate<T: DeserializeOwned>(arguments: &Value, root: &Value) -> Option<Culprit> {
    let members = arguments.as_object()?;
    let properties = root.get("properties").and_then(Value::as_object);
    let required = required_names(root);
    for (key, value) in members {
        let property = properties.and_then(|known| known.get(key));
        let error = lone_error::<T>(key, value.clone(), &required);
        let unknown = match properties {
            Some(_) => property.is_none(),
            None => error
                .as_deref()
                .is_some_and(|text| text.starts_with("unknown field")),
        };
        if unknown {
            return Some(Culprit::unknown(
                shown_name(key),
                format!("/{}", pointer_token(key)),
                property_names(root),
            ));
        }
        let Some(error) = error else {
            continue;
        };
        let schema = property.map_or(Value::Null, |node| resolve_schema(root, node).clone());
        if let Some(culprit) = locate_list_culprit::<T>(key, value, &schema, root, &required) {
            return Some(culprit);
        }
        return Some(Culprit {
            path: shown_name(key),
            pointer: format!("/{}", pointer_token(key)),
            value: Some(value.clone()),
            schema,
            error,
            allowed: None,
        });
    }
    None
}

fn lone_error<T: DeserializeOwned>(key: &str, value: Value, required: &[String]) -> Option<String> {
    let mut lone = Map::new();
    lone.insert(key.to_owned(), value);
    let error = serde_json::from_value::<T>(Value::Object(lone))
        .err()?
        .to_string();
    let other_argument_missing = quoted_after(&error, "missing field `")
        .is_some_and(|name| name != key && required.contains(&name));
    (!other_argument_missing).then_some(error)
}

fn locate_list_culprit<T: DeserializeOwned>(
    key: &str,
    list: &Value,
    schema: &Value,
    root: &Value,
    required: &[String],
) -> Option<Culprit> {
    let items = list.as_array()?;
    let (index, item, item_error) = items.iter().enumerate().find_map(|(index, item)| {
        lone_error::<T>(key, Value::Array(vec![item.clone()]), required)
            .map(|error| (index, item, error))
    })?;
    let item_schema = schema
        .get("items")
        .map_or(Value::Null, |node| resolve_schema(root, node).clone());
    let item_path = format!("{}[{index}]", shown_name(key));
    let item_pointer = format!("/{}/{index}", pointer_token(key));
    if let Some(culprit) = item.as_object().and_then(|fields| {
        field_culprit::<T>(key, (&item_path, &item_pointer), fields, &item_schema, root)
    }) {
        return Some(culprit);
    }
    Some(Culprit {
        path: item_path,
        pointer: item_pointer,
        value: Some(item.clone()),
        schema: item_schema,
        error: item_error,
        allowed: None,
    })
}

fn field_culprit<T: DeserializeOwned>(
    key: &str,
    (item_path, item_pointer): (&str, &str),
    fields: &Map<String, Value>,
    item_schema: &Value,
    root: &Value,
) -> Option<Culprit> {
    let item_properties = item_schema.get("properties").and_then(Value::as_object);
    for (field, field_value) in fields {
        let path = format!("{item_path}.{}", shown_name(field));
        let pointer = format!("{item_pointer}/{}", pointer_token(field));
        let property = item_properties.and_then(|known| known.get(field));
        if item_properties.is_some() && property.is_none() {
            return Some(Culprit::unknown(path, pointer, property_names(item_schema)));
        }
        let mut lone_field = Map::new();
        lone_field.insert(field.clone(), field_value.clone());
        let mut lone = Map::new();
        lone.insert(
            key.to_owned(),
            Value::Array(vec![Value::Object(lone_field)]),
        );
        let Err(field_error) = serde_json::from_value::<T>(Value::Object(lone)) else {
            continue;
        };
        let field_error = field_error.to_string();
        if field_error.starts_with("missing field") {
            continue;
        }
        return Some(Culprit {
            path,
            pointer,
            value: Some(field_value.clone()),
            schema: property.map_or(Value::Null, |node| resolve_schema(root, node).clone()),
            error: field_error,
            allowed: None,
        });
    }
    None
}

fn explain(culprit: &Culprit) -> String {
    if let Some(allowed) = &culprit.allowed {
        return unknown_argument(&culprit.path, allowed);
    }
    if let Some(name) = quoted_after(&culprit.error, "missing field `") {
        return format!("{} is missing its required {name}", culprit.path);
    }
    let secret = looks_secret(&culprit.path);
    let expected = expectation(&culprit.schema);
    let got = culprit
        .value
        .as_ref()
        .map_or_else(String::new, |value| shown_value(value, secret));
    if SERDE_DATA_ERRORS
        .iter()
        .any(|prefix| culprit.error.starts_with(prefix))
    {
        return format!("{} must be {expected}; got {got}", culprit.path);
    }
    if secret {
        return format!("{} was refused; it must be {expected}", culprit.path);
    }
    let reason = culprit
        .error
        .strip_prefix("invalid arguments: ")
        .unwrap_or(&culprit.error);
    let leaf = culprit
        .path
        .rsplit(['.', '['])
        .next()
        .unwrap_or(&culprit.path);
    if reason.starts_with(leaf) {
        reason.to_owned()
    } else {
        format!("{}: {reason}", culprit.path)
    }
}

fn explain_unlocated(text: &str, root: &Value) -> String {
    if let Some(name) = quoted_after(text, "missing field `") {
        return format!("missing required argument {}", shown_name(&name));
    }
    if let Some(name) = quoted_after(text, "unknown field `") {
        return unknown_argument(&shown_name(&name), &property_names(root));
    }
    match text.split_once(", expected ") {
        Some((_, expected)) => format!("an argument has the wrong type; expected {expected}"),
        None => "the arguments do not match the tool's input schema".to_owned(),
    }
}

fn unknown_argument(path: &str, allowed: &[String]) -> String {
    if allowed.is_empty() {
        format!("unknown argument {path}; this tool takes no arguments")
    } else {
        format!(
            "unknown argument {path}; use one of: {}",
            allowed.join(", ")
        )
    }
}

fn expectation(schema: &Value) -> String {
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        let names: Vec<&str> = options.iter().filter_map(Value::as_str).collect();
        return format!("one of {}", names.join(", "));
    }
    let bound = |name: &str| schema.get(name).and_then(Value::as_u64);
    let kind = schema_type(schema);
    match kind.as_deref() {
        Some("integer") => match (bound("minimum"), bound("maximum")) {
            (Some(min), Some(max)) if max < u64::from(u32::MAX) => {
                format!("a whole number from {min} to {max}")
            }
            (Some(min), _) => format!("a whole number of at least {min}"),
            _ => "a whole number".to_owned(),
        },
        Some("number") => "a number".to_owned(),
        Some("boolean") => "true or false".to_owned(),
        Some("string") => match (bound("minLength"), bound("maxLength")) {
            (Some(min), Some(max)) if min == max => format!("text of exactly {max} characters"),
            (_, Some(max)) => format!("text of up to {max} characters"),
            _ => "text".to_owned(),
        },
        Some("array") => match (bound("minItems"), bound("maxItems")) {
            (Some(min), Some(max)) => format!("a list of {min} to {max} items"),
            _ => "a list".to_owned(),
        },
        Some("object") => "an object".to_owned(),
        _ => "a valid value".to_owned(),
    }
}

fn schema_type(schema: &Value) -> Option<String> {
    match schema.get("type")? {
        Value::String(kind) => Some(kind.clone()),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null")
            .map(str::to_owned),
        _ => None,
    }
}

fn shown_value(value: &Value, is_secret: bool) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(_) if is_secret => "a boolean".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(_) if is_secret => "a number".to_owned(),
        Value::Number(number) => number.to_string(),
        Value::String(_) if is_secret => "a string".to_owned(),
        Value::String(text) => {
            format!("\"{}\"", text::clean(text, SHOWN_VALUE_CHARS))
        }
        Value::Array(items) => format!("a list of {} items", items.len()),
        Value::Object(_) => "an object".to_owned(),
    }
}

fn looks_secret(path: &str) -> bool {
    let normalized: String = path
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    SECRET_MARKERS
        .iter()
        .any(|marker| normalized.contains(marker))
}

fn shown_name(name: &str) -> String {
    text::clean(name, LABEL_CHARS)
}

fn quoted_after(text: &str, prefix: &str) -> Option<String> {
    let rest = text.strip_prefix(prefix)?;
    rest.split_once('`').map(|(name, _)| name.to_owned())
}

fn required_names(schema: &Value) -> Vec<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn property_names(schema: &Value) -> Vec<String> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default()
}

fn resolve_schema<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    let mut current = node;
    for _ in 0..8 {
        if let Some(reference) = current.get("$ref").and_then(Value::as_str) {
            match reference
                .strip_prefix("#/$defs/")
                .and_then(|name| root.get("$defs")?.get(name))
            {
                Some(target) => current = target,
                None => break,
            }
        } else if let Some(options) = current
            .get("anyOf")
            .or_else(|| current.get("oneOf"))
            .and_then(Value::as_array)
        {
            match options
                .iter()
                .find(|option| option.get("type").and_then(Value::as_str) != Some("null"))
            {
                Some(option) => current = option,
                None => break,
            }
        } else {
            break;
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::args::{BatchArgs, ReviewsArgs, SearchArgs, StatusArgs};

    fn refusal<T: DeserializeOwned + JsonSchema + 'static>(raw: Value) -> String {
        let arguments = raw.as_object().cloned().expect("object");
        let Err(error) = parse::<T>(Some(&arguments)) else {
            panic!("{raw} was accepted");
        };
        assert_eq!(error.code(), "ownserp.bad_request");
        let message = error.to_string();
        assert!(!message.contains('\n'), "{message}");
        message
    }

    #[test]
    fn an_unknown_argument_names_itself_and_the_accepted_ones() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "result_text": "full"}));
        assert!(
            message.contains("unknown argument result_text"),
            "{message}"
        );
        assert!(message.contains("resultText"), "{message}");
    }

    #[test]
    fn a_tool_without_arguments_says_so() {
        let message = refusal::<StatusArgs>(serde_json::json!({"verbose": true}));
        assert!(
            message.contains("unknown argument verbose; this tool takes no arguments"),
            "{message}"
        );
    }

    #[test]
    fn a_missing_argument_is_named() {
        let message = refusal::<SearchArgs>(serde_json::json!({}));
        assert!(message.contains("missing required argument q"), "{message}");
    }

    #[test]
    fn a_wrong_type_names_the_argument_and_its_range() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "num": "ten"}));
        assert!(
            message.contains("num must be a whole number from 1 to 100"),
            "{message}"
        );
        assert!(message.contains("\"ten\""), "{message}");
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "num": 300}));
        assert!(message.contains("from 1 to 100; got 300"), "{message}");
    }

    #[test]
    fn a_bad_choice_lists_the_allowed_values() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "fields": "tiny"}));
        assert!(
            message.contains("fields must be one of minimal, standard, full"),
            "{message}"
        );
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "tbs": "decade"}));
        assert!(message.contains("tbs must be one of"), "{message}");
        assert!(message.contains("qdr:y"), "{message}");
    }

    #[test]
    fn a_secret_looking_value_is_never_echoed() {
        let message = refusal::<ReviewsArgs>(
            serde_json::json!({"placeId": "abc", "nextPageToken": 9_876_543_210_u64}),
        );
        assert!(message.contains("nextPageToken must be"), "{message}");
        assert!(!message.contains("9876543210"), "{message}");
        assert!(looks_secret("api_key"));
        assert!(looks_secret("Authorization"));
        assert!(looks_secret("session-cookie"));
        assert!(!looks_secret("num"));
    }

    #[test]
    fn a_bad_batch_query_is_named_by_its_position() {
        let message = refusal::<BatchArgs>(serde_json::json!({
            "kind": "search",
            "queries": [{"q": "a"}, {"q": "b", "num": "many"}]
        }));
        assert!(message.contains("queries[1].num must be"), "{message}");
        let message = refusal::<BatchArgs>(serde_json::json!({
            "kind": "search",
            "queries": [{"num": 5}]
        }));
        assert!(
            message.contains("queries[0] is missing its required q"),
            "{message}"
        );
        let message = refusal::<BatchArgs>(serde_json::json!({
            "kind": "search",
            "queries": [{"q": "a", "fields": "full"}]
        }));
        assert!(
            message.contains("unknown argument queries[0].fields"),
            "{message}"
        );
    }

    #[test]
    fn a_custom_refusal_keeps_its_reason() {
        let message = refusal::<SearchArgs>(serde_json::json!({"q": "x", "ll": "@200,10,3z"}));
        assert!(
            message.contains("latitude 200 is outside -90..90"),
            "{message}"
        );
    }
}
