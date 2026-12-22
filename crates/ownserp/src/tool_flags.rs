use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, value_parser};
use ownserp_core::serde_json::{Map, Value};

use crate::guide::{ArgumentGuide, argument_guide};

pub(crate) const ARGS_FLAG: &str = "args";
pub(crate) const PROFILE_FLAG: &str = "profile";
pub(crate) const LEDGER_DIR_FLAG: &str = "ledger-dir";
pub(crate) const SUMMARY_FLAG: &str = "summary";
pub(crate) const JSON_FLAG: &str = "json";
pub(crate) const COMMON_FLAGS: [&str; 5] = [
    ARGS_FLAG,
    PROFILE_FLAG,
    LEDGER_DIR_FLAG,
    SUMMARY_FLAG,
    JSON_FLAG,
];
pub(crate) const ROOT_FLAGS: [&str; 6] =
    ["help", "version", "verbose", "quiet", "log-level", "color"];
const MAX_REF_DEPTH: u8 = 8;

fn is_reserved(flag: &str) -> bool {
    COMMON_FLAGS.contains(&flag) || ROOT_FLAGS.contains(&flag)
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Shape {
    Text,
    Integer,
    Number,
    Boolean,
    Choice(Vec<String>),
    List(Box<Shape>),
    Json { wrap_key: Option<String> },
}

#[derive(Debug)]
pub(crate) struct Argument {
    pub(crate) name: String,
    pub(crate) flag: String,
    pub(crate) value_name: String,
    pub(crate) help: String,
    pub(crate) description: String,
    pub(crate) is_required: bool,
    pub(crate) shape: Shape,
    pub(crate) guide: Option<&'static ArgumentGuide>,
}

impl Argument {
    pub(crate) fn short_help(&self) -> &str {
        self.guide.map_or(self.help.as_str(), |guide| guide.help)
    }

    pub(crate) fn heading(&self) -> Option<&'static str> {
        self.guide
            .map(|guide| guide.heading)
            .filter(|heading| !heading.is_empty())
    }

    pub(crate) fn rank(&self) -> usize {
        self.guide.map_or(0, ArgumentGuide::rank)
    }
}

fn kebab_case(name: &str) -> String {
    let mut kebab = String::with_capacity(name.len() + 4);
    for character in name.chars() {
        if character.is_ascii_uppercase() {
            if !kebab.is_empty() {
                kebab.push('-');
            }
            kebab.push(character.to_ascii_lowercase());
        } else if character == '_' {
            kebab.push('-');
        } else {
            kebab.push(character);
        }
    }
    kebab
}

fn is_null_schema(schema: &Value) -> bool {
    schema.get("type").and_then(Value::as_str) == Some("null")
}

fn resolve<'a>(schema: &'a Value, defs: Option<&'a Map<String, Value>>, depth: u8) -> &'a Value {
    if depth > MAX_REF_DEPTH {
        return schema;
    }
    if let Some(target) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        .and_then(|name| defs.and_then(|defs| defs.get(name)))
    {
        return resolve(target, defs, depth + 1);
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(variant) = schema
            .get(key)
            .and_then(Value::as_array)
            .and_then(|variants| variants.iter().find(|variant| !is_null_schema(variant)))
        {
            return resolve(variant, defs, depth + 1);
        }
    }
    schema
}

fn primary_type(schema: &Value) -> Option<&str> {
    match schema.get("type")? {
        Value::String(kind) => Some(kind.as_str()),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null"),
        _ => None,
    }
}

fn shape_of(schema: &Value, defs: Option<&Map<String, Value>>, depth: u8) -> Shape {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let choices: Vec<String> = values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !choices.is_empty() && choices.len() == values.len() {
            return Shape::Choice(choices);
        }
    }
    match primary_type(schema) {
        Some("string") => Shape::Text,
        Some("integer") => Shape::Integer,
        Some("number") => Shape::Number,
        Some("boolean") => Shape::Boolean,
        Some("array") => {
            let item = schema
                .get("items")
                .map(|items| shape_of(resolve(items, defs, depth + 1), defs, depth + 1));
            match item {
                Some(Shape::List(_)) | None => {
                    Shape::List(Box::new(Shape::Json { wrap_key: None }))
                }
                Some(item) => Shape::List(Box::new(item)),
            }
        }
        _ => Shape::Json {
            wrap_key: single_required_text(schema, defs, depth),
        },
    }
}

fn single_required_text(
    schema: &Value,
    defs: Option<&Map<String, Value>>,
    depth: u8,
) -> Option<String> {
    let required = schema.get("required").and_then(Value::as_array)?;
    let [only] = required.as_slice() else {
        return None;
    };
    let name = only.as_str()?;
    let property = schema.get("properties")?.get(name)?;
    (shape_of(resolve(property, defs, depth + 1), defs, depth + 1) == Shape::Text)
        .then(|| name.to_owned())
}

fn help_text(name: &str, description: Option<&str>, shape: &Shape, flag: &str) -> String {
    let mut help = description.map_or_else(|| format!("The {name} argument."), str::to_owned);
    match shape {
        Shape::Boolean => {
            help.push_str(&format!(
                " The bare flag means true; --{flag}=false sets false."
            ));
        }
        Shape::List(item) => {
            help.push_str(" Repeat it once per value.");
            if let Shape::Json { wrap_key } = item.as_ref() {
                help.push_str(&json_hint(wrap_key.as_deref()));
            }
        }
        Shape::Json { wrap_key } => help.push_str(&json_hint(wrap_key.as_deref())),
        Shape::Text | Shape::Integer | Shape::Number | Shape::Choice(_) => {}
    }
    help
}

fn json_hint(wrap_key: Option<&str>) -> String {
    match wrap_key {
        Some(key) => format!(" Takes a JSON object; plain text becomes {{\"{key}\": TEXT}}."),
        None => " Takes a JSON value.".to_owned(),
    }
}

pub(crate) fn arguments_from_schema(
    schema: &Map<String, Value>,
) -> anyhow::Result<(Vec<Argument>, Option<usize>)> {
    let defs = schema.get("$defs").and_then(Value::as_object);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok((Vec::new(), None));
    };
    let arguments: Vec<Argument> = properties
        .iter()
        .map(|(name, property)| {
            let flag = kebab_case(name);
            if is_reserved(&flag) {
                anyhow::bail!(
                    "the property {name} becomes --{flag}, which a common option already uses; rename the property"
                );
            }
            let resolved = resolve(property, defs, 0);
            let shape = shape_of(resolved, defs, 0);
            let description = property
                .get("description")
                .or_else(|| resolved.get("description"))
                .and_then(Value::as_str);
            let mut help = help_text(name, description, &shape, &flag);
            let is_required = required.contains(&name.as_str());
            if is_required {
                help.insert_str(0, "Required. ");
            }
            let guide = argument_guide(name);
            Ok(Argument {
                name: name.clone(),
                value_name: guide.map_or_else(
                    || flag.replace('-', "_").to_ascii_uppercase(),
                    |guide| guide.value_name.to_owned(),
                ),
                guide,
                help,
                description: description.map(str::to_owned).unwrap_or_default(),
                is_required,
                flag,
                shape,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    let positional = required.iter().find_map(|name| {
        arguments.iter().position(|argument| {
            argument.name == *name && matches!(argument.shape, Shape::Text | Shape::List(_))
        })
    });
    Ok((arguments, positional))
}

pub(crate) fn apply_shape(arg: Arg, shape: &'static Shape) -> Arg {
    match shape {
        Shape::Text => arg,
        Shape::Integer => arg
            .value_parser(value_parser!(i64))
            .allow_negative_numbers(true),
        Shape::Number => arg
            .value_parser(value_parser!(f64))
            .allow_negative_numbers(true),
        Shape::Boolean => arg
            .value_parser(value_parser!(bool))
            .num_args(0..=1)
            .require_equals(true)
            .default_missing_value("true"),
        Shape::Choice(choices) => arg.value_parser(PossibleValuesParser::new(
            choices.iter().map(String::as_str),
        )),
        Shape::List(item) => apply_shape(arg, item).action(ArgAction::Append),
        Shape::Json { .. } => arg,
    }
}

#[cfg(test)]
mod tests {
    use ownserp_core::serde_json;

    use super::*;

    #[test]
    fn camel_and_snake_names_become_kebab_flags() {
        assert_eq!(kebab_case("placeId"), "place-id");
        assert_eq!(kebab_case("result_text"), "result-text");
        assert_eq!(kebab_case("q"), "q");
    }

    #[test]
    fn a_property_that_collides_with_a_common_option_is_an_error() {
        for name in [
            "verbose",
            "quiet",
            "logLevel",
            "args",
            "ledger_dir",
            "profile",
            "summary",
            "json",
            "color",
            "help",
        ] {
            let schema = serde_json::json!({
                "type": "object",
                "properties": { name: { "type": "string" } },
            });
            let schema = schema.as_object().expect("object");
            let error = arguments_from_schema(schema).expect_err(name);
            assert!(error.to_string().contains("common option"), "{error}");
        }
    }
}
