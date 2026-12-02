use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::Context;
use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use ownserp_core::serde_json::{self, Map, Number, Value};
use ownserp_core::{CallIdentity, CancellationToken, Overrides, OwnserpHandler, Settings};

use crate::exit::{self, CommandExit};
use crate::runtime;

const ARGS_ID: &str = "args";
const PROFILE_ID: &str = "profile";
const LEDGER_DIR_ID: &str = "ledger_dir";
const SUMMARY_ID: &str = "summary";
const RESERVED_FLAGS: [&str; 9] = [
    "args",
    "profile",
    "ledger-dir",
    "summary",
    "help",
    "version",
    "verbose",
    "quiet",
    "log-level",
];
const COMMON_HEADING: &str = "Common options";

fn bad_arguments(message: String) -> anyhow::Error {
    CommandExit::error(exit::USAGE, message)
}

#[derive(Debug, Clone, PartialEq)]
enum Shape {
    Text,
    Integer,
    Number,
    Boolean,
    Choice(Vec<String>),
    List(Box<Shape>),
    Json { wrap_key: Option<String> },
}

#[derive(Debug)]
struct Argument {
    name: String,
    flag: String,
    value_name: String,
    help: String,
    shape: Shape,
}

#[derive(Debug)]
pub(crate) struct ToolEntry {
    pub(crate) name: String,
    title: String,
    description: String,
    arguments: Vec<Argument>,
    positional: Option<usize>,
}

static CATALOG: OnceLock<Result<Vec<ToolEntry>, String>> = OnceLock::new();

pub(crate) fn catalog() -> anyhow::Result<&'static [ToolEntry]> {
    match CATALOG.get_or_init(|| build_catalog().map_err(|error| format!("{error:#}"))) {
        Ok(entries) => Ok(entries),
        Err(message) => Err(anyhow::anyhow!("building the tool commands: {message}")),
    }
}

pub(crate) fn is_tool(name: &str) -> bool {
    catalog().is_ok_and(|entries| entries.iter().any(|entry| entry.name == name))
}

fn build_catalog() -> anyhow::Result<Vec<ToolEntry>> {
    let tools = ownserp_core::tool_catalog()?;
    tools
        .into_iter()
        .map(|tool| {
            let name = tool.name.to_string();
            let (arguments, positional) = arguments_from_schema(&tool.input_schema)
                .with_context(|| format!("reading the input schema of {name}"))?;
            Ok(ToolEntry {
                title: tool.title.clone().unwrap_or_else(|| name.clone()),
                description: tool
                    .description
                    .as_deref()
                    .map(str::to_owned)
                    .unwrap_or_default(),
                name,
                arguments,
                positional,
            })
        })
        .collect()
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
    if depth > 8 {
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

fn value_name(flag: &str) -> String {
    flag.replace('-', "_").to_ascii_uppercase()
}

fn arguments_from_schema(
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
            if RESERVED_FLAGS.contains(&flag.as_str()) {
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
            if required.contains(&name.as_str()) {
                help.insert_str(0, "Required. ");
            }
            Ok(Argument {
                name: name.clone(),
                value_name: value_name(&flag),
                help,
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

fn apply_shape(arg: Arg, shape: &'static Shape) -> Arg {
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

pub(crate) fn tool_command(entry: &'static ToolEntry) -> Command {
    let mut command = Command::new(entry.name.as_str())
        .about(entry.title.as_str())
        .long_about(entry.description.as_str());
    let mut flag_ids: Vec<&'static str> = Vec::new();
    for (position, argument) in entry.arguments.iter().enumerate() {
        let mut arg = Arg::new(argument.flag.as_str())
            .value_name(argument.value_name.as_str())
            .help(argument.help.as_str());
        if entry.positional == Some(position) {
            arg = apply_shape(arg.index(1), &argument.shape).required_unless_present(ARGS_ID);
            if matches!(argument.shape, Shape::List(_)) {
                arg = arg.num_args(1..);
            }
        } else {
            arg = apply_shape(arg.long(argument.flag.as_str()), &argument.shape);
        }
        flag_ids.push(argument.flag.as_str());
        command = command.arg(arg);
    }
    command
        .arg(
            Arg::new(ARGS_ID)
                .long("args")
                .value_name("JSON")
                .conflicts_with_all(flag_ids)
                .help_heading(COMMON_HEADING)
                .help(
                    "The whole argument object as JSON, or - to read it from stdin, in place of the flags",
                ),
        )
        .arg(
            Arg::new(PROFILE_ID)
                .long("profile")
                .value_name("PATH")
                .value_parser(value_parser!(PathBuf))
                .help_heading(COMMON_HEADING)
                .help("Path to a TOML profile file"),
        )
        .arg(
            Arg::new(LEDGER_DIR_ID)
                .long("ledger-dir")
                .value_name("DIR")
                .value_parser(value_parser!(PathBuf))
                .help_heading(COMMON_HEADING)
                .help("Directory that holds the call ledger"),
        )
        .arg(
            Arg::new(SUMMARY_ID)
                .long("summary")
                .action(ArgAction::SetTrue)
                .help_heading(COMMON_HEADING)
                .help("Print only the one-line text summary instead of the JSON result"),
        )
}

fn raw_values(matches: &ArgMatches, id: &str) -> anyhow::Result<Vec<String>> {
    let Ok(Some(values)) = matches.try_get_raw(id) else {
        return Ok(Vec::new());
    };
    values
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| bad_arguments(format!("--{id} is not valid UTF-8")))
        })
        .collect()
}

fn to_json(text: &str, shape: &Shape, flag: &str) -> anyhow::Result<Value> {
    match shape {
        Shape::Text | Shape::Choice(_) | Shape::List(_) => Ok(Value::String(text.to_owned())),
        Shape::Integer => text
            .parse::<i64>()
            .map(Value::from)
            .map_err(|error| bad_arguments(format!("--{flag} takes an integer ({error})"))),
        Shape::Number => text
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| bad_arguments(format!("--{flag} takes a finite number"))),
        Shape::Boolean => text
            .parse::<bool>()
            .map(Value::Bool)
            .map_err(|_| bad_arguments(format!("--{flag} takes true or false"))),
        Shape::Json { wrap_key } => match (serde_json::from_str::<Value>(text), wrap_key) {
            (Ok(value @ Value::Object(_)), _) => Ok(value),
            (Ok(value), None) => Ok(value),
            (_, Some(key)) => {
                let mut object = Map::new();
                object.insert(key.clone(), Value::String(text.to_owned()));
                Ok(Value::Object(object))
            }
            (Err(error), None) => Err(bad_arguments(format!(
                "--{flag} takes a JSON value ({error})"
            ))),
        },
    }
}

fn arguments_from_flags(
    entry: &ToolEntry,
    matches: &ArgMatches,
) -> anyhow::Result<Map<String, Value>> {
    let mut arguments = Map::new();
    for argument in &entry.arguments {
        let values = raw_values(matches, &argument.flag)?;
        if values.is_empty() {
            continue;
        }
        let value = match &argument.shape {
            Shape::List(item) => Value::Array(
                values
                    .iter()
                    .map(|text| to_json(text, item, &argument.flag))
                    .collect::<anyhow::Result<Vec<_>>>()?,
            ),
            shape => match values.last() {
                Some(text) => to_json(text, shape, &argument.flag)?,
                None => continue,
            },
        };
        arguments.insert(argument.name.clone(), value);
    }
    Ok(arguments)
}

fn arguments_from_args_flag(source: &str) -> anyhow::Result<Map<String, Value>> {
    let text = if source == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("reading the argument object from stdin")?;
        text
    } else {
        source.to_owned()
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(bad_arguments("--args must hold one JSON object".to_owned())),
        Err(error) => Err(bad_arguments(format!(
            "--args must be a JSON object or - for stdin ({error})"
        ))),
    }
}

fn render_json(value: &Value, pretty: bool) -> anyhow::Result<Vec<u8>> {
    let mut bytes = if pretty {
        serde_json::to_vec_pretty(value)
    } else {
        serde_json::to_vec(value)
    }
    .context("encoding the result as JSON")?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(crate) fn run(name: &str, matches: &ArgMatches) -> anyhow::Result<()> {
    let entry = catalog()?
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| bad_arguments(format!("{name} is not a tool")))?;
    let arguments = match matches.try_get_one::<String>(ARGS_ID).ok().flatten() {
        Some(source) => arguments_from_args_flag(source)?,
        None => arguments_from_flags(entry, matches)?,
    };
    let overrides = Overrides {
        profile: matches
            .try_get_one::<PathBuf>(PROFILE_ID)
            .ok()
            .flatten()
            .cloned(),
        ledger_dir: matches
            .try_get_one::<PathBuf>(LEDGER_DIR_ID)
            .ok()
            .flatten()
            .cloned(),
        ..Overrides::default()
    };
    let summary_only = matches.try_get_one::<bool>(SUMMARY_ID).ok().flatten() == Some(&true);
    let settings = Settings::load(overrides)?;
    crate::output::warn_removed_variables(&settings);
    let handler = OwnserpHandler::new(settings)?;
    let cancellation = CancellationToken::new();
    let (structured, summary, failed) =
        runtime::block_on_and_stop(runtime::current_thread()?, async {
            let watcher = cancellation.clone();
            let interrupt = tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    watcher.cancel();
                    if tokio::signal::ctrl_c().await.is_ok() {
                        std::process::exit(i32::from(exit::CANCELLED));
                    }
                }
            });
            let result = handler
                .invoke_with(
                    &CallIdentity::cli(),
                    &entry.name,
                    Some(&arguments),
                    &cancellation,
                )
                .await;
            interrupt.abort();
            let summary = result
                .content
                .first()
                .and_then(|block| block.as_text())
                .map(|text| text.text.clone());
            (
                result.structured_content,
                summary,
                result.is_error == Some(true),
            )
        });
    drop(handler);
    if failed {
        let error = structured.unwrap_or_else(|| Value::String(summary.unwrap_or_default()));
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .map_or(exit::FAILURE, exit::code_for);
        let bytes = render_json(&error, std::io::stderr().is_terminal())?;
        let _ = crate::write_output(std::io::stderr().lock(), &bytes);
        return Err(CommandExit::silent(code));
    }
    let bytes = match (summary_only, summary, structured) {
        (true, Some(text), _) | (false, Some(text), None) => format!("{text}\n").into_bytes(),
        (_, _, Some(value)) => render_json(&value, std::io::stdout().is_terminal())?,
        (_, None, None) => Vec::new(),
    };
    crate::write_output(std::io::stdout().lock(), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> &'static ToolEntry {
        catalog()
            .expect("catalog")
            .iter()
            .find(|entry| entry.name == name)
            .expect("tool")
    }

    fn parse(name: &str, words: &[&str]) -> Result<ArgMatches, clap::Error> {
        tool_command(entry(name))
            .try_get_matches_from(std::iter::once(name).chain(words.iter().copied()))
    }

    #[test]
    fn camel_and_snake_names_become_kebab_flags() {
        assert_eq!(kebab_case("placeId"), "place-id");
        assert_eq!(kebab_case("result_text"), "result-text");
        assert_eq!(kebab_case("q"), "q");
    }

    #[test]
    fn every_registry_tool_has_a_command() {
        let names: Vec<&str> = catalog()
            .expect("catalog")
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        for spec in ownserp_core::SPECS {
            assert!(names.contains(&spec.name), "{} has no command", spec.name);
        }
    }

    #[test]
    fn every_schema_property_is_a_flag_or_reachable_through_args() {
        let tools = ownserp_core::tool_catalog().expect("tools");
        for tool in tools {
            let entry = entry(&tool.name);
            let command = tool_command(entry);
            assert!(
                command
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some(ARGS_ID)),
                "{} has no --args",
                entry.name
            );
            let properties = tool
                .input_schema
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            assert_eq!(properties.len(), entry.arguments.len(), "{}", entry.name);
            for name in properties.keys() {
                let argument = entry
                    .arguments
                    .iter()
                    .find(|argument| &argument.name == name)
                    .unwrap_or_else(|| panic!("{}: {name} was dropped", entry.name));
                let arg = command
                    .get_arguments()
                    .find(|arg| arg.get_id().as_str() == argument.flag)
                    .unwrap_or_else(|| panic!("{}: {name} has no argument", entry.name));
                assert!(
                    arg.get_long() == Some(argument.flag.as_str()) || arg.get_index().is_some(),
                    "{}: {name} is neither a flag nor positional",
                    entry.name
                );
            }
        }
    }

    #[test]
    fn a_property_that_collides_with_a_common_option_is_an_error() {
        for name in ["verbose", "quiet", "logLevel", "args", "ledger_dir"] {
            let schema = serde_json::json!({
                "type": "object",
                "properties": { name: { "type": "string" } },
            });
            let schema = schema.as_object().expect("object");
            let error = arguments_from_schema(schema).expect_err(name);
            assert!(error.to_string().contains("common option"), "{error}");
        }
    }

    #[test]
    fn value_names_follow_the_flag_name() {
        assert_eq!(value_name("place-id"), "PLACE_ID");
        assert_eq!(value_name("q"), "Q");
        let help = tool_command(entry("reviews"))
            .render_long_help()
            .to_string();
        assert!(help.contains("--place-id <PLACE_ID>"), "{help}");
    }

    #[test]
    fn the_required_text_or_list_argument_is_positional() {
        let positional = |name: &str| {
            let entry = entry(name);
            entry
                .positional
                .and_then(|index| entry.arguments.get(index))
                .map(|argument| argument.name.clone())
        };
        assert_eq!(positional("search").as_deref(), Some("q"));
        assert_eq!(positional("scrape").as_deref(), Some("url"));
        assert_eq!(positional("lens").as_deref(), Some("url"));
        assert_eq!(positional("resolve").as_deref(), Some("links"));
        assert_eq!(positional("batch").as_deref(), Some("queries"));
        assert_eq!(positional("reviews"), None);
        assert_eq!(positional("status"), None);
    }

    #[test]
    fn flags_become_typed_arguments() {
        let matches = parse(
            "search",
            &[
                "rust async",
                "--num",
                "20",
                "--autocorrect=false",
                "--tbs",
                "qdr:d",
            ],
        )
        .expect("parse");
        let arguments = arguments_from_flags(entry("search"), &matches).expect("arguments");
        assert_eq!(arguments.get("q"), Some(&Value::from("rust async")));
        assert_eq!(arguments.get("num"), Some(&Value::from(20)));
        assert_eq!(arguments.get("autocorrect"), Some(&Value::Bool(false)));
        assert_eq!(arguments.get("tbs"), Some(&Value::from("qdr:d")));
        assert!(arguments.get("gl").is_none());
    }

    #[test]
    fn a_bare_boolean_flag_means_true() {
        let matches = parse("scrape", &["--include-links", "https://example.org"]).expect("parse");
        let arguments = arguments_from_flags(entry("scrape"), &matches).expect("arguments");
        assert_eq!(arguments.get("includeLinks"), Some(&Value::Bool(true)));
        assert_eq!(
            arguments.get("url"),
            Some(&Value::from("https://example.org"))
        );
    }

    #[test]
    fn a_camel_case_property_keeps_its_wire_name() {
        let matches = parse("reviews", &["--place-id", "abc"]).expect("parse");
        let arguments = arguments_from_flags(entry("reviews"), &matches).expect("arguments");
        assert_eq!(arguments.get("placeId"), Some(&Value::from("abc")));
    }

    #[test]
    fn list_values_repeat_and_plain_batch_queries_are_wrapped() {
        let matches = parse("resolve", &["https://a.example", "https://b.example"]).expect("parse");
        let arguments = arguments_from_flags(entry("resolve"), &matches).expect("arguments");
        assert_eq!(
            arguments.get("links"),
            Some(&serde_json::json!([
                "https://a.example",
                "https://b.example"
            ]))
        );
        let matches = parse(
            "batch",
            &["--kind", "news", "plain words", r#"{"q":"x","num":5}"#],
        )
        .expect("parse");
        let arguments = arguments_from_flags(entry("batch"), &matches).expect("arguments");
        assert_eq!(
            arguments.get("queries"),
            Some(&serde_json::json!([{"q": "plain words"}, {"q": "x", "num": 5}]))
        );
    }

    #[test]
    fn an_unknown_choice_and_a_missing_positional_are_usage_errors() {
        assert!(parse("search", &["x", "--fields", "huge"]).is_err());
        assert!(parse("search", &[]).is_err());
        assert!(parse("search", &["--args", r#"{"q":"x"}"#]).is_ok());
        assert!(parse("search", &["--json", r#"{"q":"x"}"#]).is_err());
    }

    #[test]
    fn args_conflicts_with_the_flags() {
        assert!(parse("search", &["x", "--args", r#"{"q":"x"}"#]).is_err());
    }

    #[test]
    fn the_args_value_must_be_an_object() {
        assert!(arguments_from_args_flag(r#"{"q":"x"}"#).is_ok());
        let error = arguments_from_args_flag("[1]").expect_err("array");
        assert_eq!(
            error.downcast_ref::<CommandExit>().map(|exit| exit.code),
            Some(exit::USAGE)
        );
        assert!(arguments_from_args_flag("{").is_err());
    }
}
