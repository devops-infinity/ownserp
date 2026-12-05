use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use ownserp_core::serde_json::{self, Map, Number, Value, json};
use ownserp_core::{
    CallIdentity, CancellationToken, Ledger, Overrides, OwnserpHandler, Settings, ToolContext,
    ToolSpec, stop_signal,
};

use crate::cli::{LEDGER_DIR_HELP, PROFILE_HELP, ToolsArgs};
use crate::exit::{self, CommandExit};
use crate::output::{json_line, write_output};
use crate::runtime;

const ARGS_FLAG: &str = "args";
const PROFILE_FLAG: &str = "profile";
const LEDGER_DIR_FLAG: &str = "ledger-dir";
const SUMMARY_FLAG: &str = "summary";
const COMMON_FLAGS: [&str; 4] = [ARGS_FLAG, PROFILE_FLAG, LEDGER_DIR_FLAG, SUMMARY_FLAG];
const ROOT_FLAGS: [&str; 5] = ["help", "version", "verbose", "quiet", "log-level"];
const COMMON_HEADING: &str = "Common options";
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);
const MAX_ARGS_BYTES: u64 = 1024 * 1024;
const UNFLUSHED_RESULT: &str = "rows still queued may be lost, and the credits this process still holds are recorded as an abandoned row once its claim goes unrenewed for 10 minutes";

fn is_reserved(flag: &str) -> bool {
    COMMON_FLAGS.contains(&flag) || ROOT_FLAGS.contains(&flag)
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
    description: String,
    required: bool,
    shape: Shape,
}

#[derive(Debug)]
pub(crate) struct ToolEntry {
    pub(crate) name: String,
    title: String,
    description: String,
    spec: &'static ToolSpec,
    after_help: String,
    input_schema: Map<String, Value>,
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
            let spec = ownserp_core::SPECS
                .iter()
                .find(|spec| spec.name == name)
                .with_context(|| format!("{name} has no entry in the tool registry"))?;
            let (arguments, positional) = arguments_from_schema(&tool.input_schema)
                .with_context(|| format!("reading the input schema of {name}"))?;
            Ok(ToolEntry {
                title: tool.title.clone().unwrap_or_else(|| name.clone()),
                description: tool
                    .description
                    .as_deref()
                    .map(str::to_owned)
                    .unwrap_or_default(),
                after_help: format!(
                    "REST: {} {}\nMCP tool: {name}",
                    spec.rest_methods().join(", "),
                    spec.rest_path()
                ),
                input_schema: tool.input_schema.as_ref().clone(),
                spec,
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
            Ok(Argument {
                name: name.clone(),
                value_name: value_name(&flag),
                help,
                description: description.map(str::to_owned).unwrap_or_default(),
                required: is_required,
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
        .long_about(entry.description.as_str())
        .after_help(entry.after_help.as_str());
    for (position, argument) in entry.arguments.iter().enumerate() {
        let mut arg = Arg::new(argument.flag.as_str())
            .value_name(argument.value_name.as_str())
            .help(argument.help.as_str());
        if entry.positional == Some(position) {
            arg = apply_shape(arg.index(1), &argument.shape).required_unless_present(ARGS_FLAG);
            if matches!(argument.shape, Shape::List(_)) {
                arg = arg.num_args(1..);
            }
        } else {
            arg = apply_shape(arg.long(argument.flag.as_str()), &argument.shape);
        }
        command = command.arg(arg);
    }
    command
        .arg(
            Arg::new(ARGS_FLAG)
                .long(ARGS_FLAG)
                .value_name("JSON")
                .help_heading(COMMON_HEADING)
                .help(
                    "The whole argument object as JSON, - to read it from stdin, or @FILE to read it from a file; a flag given beside it overrides the same field",
                ),
        )
        .arg(path_arg(PROFILE_FLAG, "PATH", PROFILE_HELP))
        .arg(path_arg(LEDGER_DIR_FLAG, "DIR", LEDGER_DIR_HELP))
        .arg(
            Arg::new(SUMMARY_FLAG)
                .long(SUMMARY_FLAG)
                .action(ArgAction::SetTrue)
                .help_heading(COMMON_HEADING)
                .help("Print only the one-line text summary instead of the JSON result"),
        )
}

fn path_arg(flag: &'static str, value_name: &'static str, help: &'static str) -> Arg {
    Arg::new(flag)
        .long(flag)
        .value_name(value_name)
        .value_parser(value_parser!(PathBuf))
        .help_heading(COMMON_HEADING)
        .help(help)
}

fn raw_values(matches: &ArgMatches, flag: &str) -> anyhow::Result<Vec<String>> {
    matches
        .get_raw(flag)
        .into_iter()
        .flatten()
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| CommandExit::usage(format!("--{flag} is not valid UTF-8")))
        })
        .collect()
}

fn to_json(text: &str, shape: &Shape, flag: &str) -> anyhow::Result<Value> {
    match shape {
        Shape::Text | Shape::Choice(_) | Shape::List(_) => Ok(Value::String(text.to_owned())),
        Shape::Integer => text
            .parse::<i64>()
            .map(Value::from)
            .map_err(|error| CommandExit::usage(format!("--{flag} takes an integer ({error})"))),
        Shape::Number => text
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| CommandExit::usage(format!("--{flag} takes a finite number"))),
        Shape::Boolean => text
            .parse::<bool>()
            .map(Value::Bool)
            .map_err(|_| CommandExit::usage(format!("--{flag} takes true or false"))),
        Shape::Json { wrap_key } => {
            let parsed = serde_json::from_str::<Value>(text);
            // A broken object or an array would be sent, and billed, as the search words.
            let is_structured =
                text.trim_start().starts_with('{') || matches!(parsed, Ok(Value::Array(_)));
            match (parsed, wrap_key) {
                (Ok(value @ Value::Object(_)), _) => Ok(value),
                (Ok(value), None) => Ok(value),
                (_, Some(key)) if !is_structured => {
                    let mut object = Map::new();
                    object.insert(key.clone(), Value::String(text.to_owned()));
                    Ok(Value::Object(object))
                }
                (_, Some(_)) => Err(CommandExit::usage(format!(
                    "--{flag} takes one JSON object or plain text; this is a broken object or an array"
                ))),
                (Err(error), None) => Err(CommandExit::usage(format!(
                    "--{flag} takes a JSON value ({error})"
                ))),
            }
        }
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

fn unreadable(origin: &str, error: &std::io::Error) -> anyhow::Error {
    CommandExit::usage(format!("--args could not read {origin} ({error})"))
}

fn read_capped(reader: impl Read, origin: &str) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_ARGS_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| unreadable(origin, &error))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ARGS_BYTES {
        return Err(CommandExit::usage(format!(
            "--args {origin} holds more than {MAX_ARGS_BYTES} bytes; send a smaller argument object"
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| CommandExit::usage(format!("--args {origin} is not valid UTF-8")))
}

fn arguments_from_args_flag(source: &str) -> anyhow::Result<Map<String, Value>> {
    let text = if source == "-" {
        read_capped(std::io::stdin().lock(), "stdin")?
    } else if let Some(path) = source.strip_prefix('@') {
        let origin = format!("@{path}");
        let file = std::fs::File::open(path).map_err(|error| unreadable(&origin, &error))?;
        read_capped(file, &origin)?
    } else {
        source.to_owned()
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(CommandExit::usage("--args must hold one JSON object")),
        Err(error) => Err(CommandExit::usage(format!(
            "--args must be a JSON object or - for stdin, or @FILE to read a file ({error})"
        ))),
    }
}

fn merged_arguments(entry: &ToolEntry, matches: &ArgMatches) -> anyhow::Result<Map<String, Value>> {
    let mut arguments = match matches.get_one::<String>(ARGS_FLAG) {
        Some(source) => arguments_from_args_flag(source)?,
        None => Map::new(),
    };
    arguments.extend(arguments_from_flags(entry, matches)?);
    Ok(arguments)
}

fn refusal_body(message: &str) -> Value {
    ownserp_core::Error::InvalidArgs(message.to_owned()).to_json()
}

pub(crate) fn refusal(message: &str) -> anyhow::Error {
    let stderr = std::io::stderr();
    let body = json_line(&refusal_body(message), stderr.is_terminal());
    let _ = write_output(stderr.lock(), &body);
    CommandExit::silent(exit::USAGE)
}

fn json_refusal(error: anyhow::Error) -> anyhow::Error {
    let message = error
        .downcast_ref::<CommandExit>()
        .filter(|command_exit| command_exit.code == exit::USAGE)
        .and_then(|command_exit| command_exit.message.clone());
    match message {
        Some(message) => refusal(&message),
        None => error,
    }
}

const fn type_label(shape: &Shape) -> &'static str {
    match shape {
        Shape::Text => "text",
        Shape::Integer => "integer",
        Shape::Number => "number",
        Shape::Boolean => "boolean",
        Shape::Choice(_) => "choice",
        Shape::List(_) => "list",
        Shape::Json { .. } => "json",
    }
}

fn choices_of(shape: &Shape) -> &[String] {
    match shape {
        Shape::Choice(choices) => choices,
        Shape::List(item) => choices_of(item),
        Shape::Text | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Json { .. } => &[],
    }
}

fn value_hint(shape: &Shape) -> String {
    match shape {
        Shape::Choice(choices) => choices.join("|"),
        Shape::Boolean => "true|false".to_owned(),
        Shape::List(item) => format!("{}...", value_hint(item)),
        Shape::Text | Shape::Integer | Shape::Number | Shape::Json { .. } => {
            type_label(shape).to_owned()
        }
    }
}

fn argument_usage(argument: &Argument, positional: bool) -> String {
    let hint = value_hint(&argument.shape);
    let mut usage = if positional {
        format!("{} <{hint}>", argument.value_name)
    } else if argument.shape == Shape::Boolean {
        format!("--{}[=<{hint}>]", argument.flag)
    } else {
        format!("--{} <{hint}>", argument.flag)
    };
    if argument.required {
        usage.push_str(" (required)");
    }
    usage
}

fn tool_line(entry: &ToolEntry) -> String {
    let arguments: Vec<String> = entry
        .arguments
        .iter()
        .enumerate()
        .map(|(position, argument)| argument_usage(argument, entry.positional == Some(position)))
        .collect();
    let arguments = if arguments.is_empty() {
        "none".to_owned()
    } else {
        arguments.join(", ")
    };
    format!(
        "{}: {}. {} {}. {} Arguments: {arguments}.",
        entry.name,
        entry.title,
        entry.spec.rest_methods().join(", "),
        entry.spec.rest_path(),
        entry.spec.price()
    )
}

fn tool_json(entry: &ToolEntry) -> Value {
    let arguments: Vec<Value> = entry
        .arguments
        .iter()
        .enumerate()
        .map(|(position, argument)| {
            let positional = entry.positional == Some(position);
            let item_type = match &argument.shape {
                Shape::List(item) => Some(type_label(item)),
                _ => None,
            };
            json!({
                "name": argument.name,
                "flag": (!positional).then(|| format!("--{}", argument.flag)),
                "positional": positional,
                "valueType": type_label(&argument.shape),
                "itemType": item_type,
                "isRequired": argument.required,
                "choices": choices_of(&argument.shape),
                "description": argument.description,
            })
        })
        .collect();
    json!({
        "name": entry.name,
        "title": entry.title,
        "description": entry.description,
        "mcpTool": entry.name,
        "restPath": entry.spec.rest_path(),
        "restMethods": entry.spec.rest_methods(),
        "credits": entry.spec.estimated_credits(),
        "price": entry.spec.price(),
        "arguments": arguments,
        "inputSchema": entry.input_schema,
    })
}

fn enabled_entries(settings: &Settings) -> anyhow::Result<Vec<&'static ToolEntry>> {
    let enabled = ownserp_core::tool_definitions(settings)?;
    Ok(catalog()?
        .iter()
        .filter(|entry| enabled.iter().any(|tool| tool.name == entry.name.as_str()))
        .collect())
}

pub(crate) fn list(args: ToolsArgs) -> anyhow::Result<()> {
    let overrides = {
        let mut overrides = Overrides::default();
        overrides.profile = args.profile;
        overrides
    };
    let settings =
        Settings::load_with_keychain(overrides, |name| std::env::var(name).ok(), || Ok(None))?;
    let entries = enabled_entries(&settings)?;
    let tools: Vec<Value> = entries.iter().copied().map(tool_json).collect();
    let lines: Vec<String> = entries.iter().copied().map(tool_line).collect();
    let value = json!({ "tools": tools });
    Ok(crate::output::print(args.json, &value, &lines)?)
}

#[derive(Debug)]
struct Outcome {
    structured: Option<Value>,
    summary: Option<String>,
    failed: bool,
    stopped_by: Option<u8>,
}

fn overrides_from(matches: &ArgMatches) -> Overrides {
    let mut overrides = Overrides::default();
    overrides.profile = matches.get_one::<PathBuf>(PROFILE_FLAG).cloned();
    overrides.ledger_dir = matches.get_one::<PathBuf>(LEDGER_DIR_FLAG).cloned();
    overrides
}

fn exit_after_grace(ledger: Ledger, code: u8) {
    let spawned = std::thread::Builder::new()
        .name("ownserp-interrupt".to_owned())
        .spawn(move || {
            std::thread::sleep(INTERRUPT_GRACE);
            if !flush_within(&ledger, INTERRUPT_GRACE) {
                report_unflushed("interrupted before the ledger could be written");
            }
            std::process::exit(i32::from(code));
        });
    if spawned.is_err() {
        std::process::exit(i32::from(code));
    }
}

fn report_unflushed(cause: &str) {
    crate::output::report(&format!("{cause}: {UNFLUSHED_RESULT}"));
}

fn flush_within(ledger: &Ledger, limit: Duration) -> bool {
    let (done, finished) = std::sync::mpsc::channel();
    let flushing = ledger.clone();
    let spawned = std::thread::Builder::new()
        .name("ownserp-final-flush".to_owned())
        .spawn(move || {
            let _ = done.send(flushing.flush().is_ok());
        });
    if spawned.is_err() {
        return false;
    }
    finished.recv_timeout(limit).unwrap_or(false)
}

fn flush_before_exit(ledger: &Ledger) {
    if let Err(error) = ledger.flush() {
        report_unflushed(&format!(
            "warning: the ledger could not be written before exit ({error})"
        ));
    }
}

fn execute(
    handler: &OwnserpHandler,
    ledger: &Ledger,
    entry: &ToolEntry,
    arguments: &Map<String, Value>,
    cancellation: &CancellationToken,
) -> anyhow::Result<Outcome> {
    let runtime = runtime::current_thread()?;
    let outcome = runtime::block_on_and_stop(runtime, async {
        let watcher = cancellation.clone();
        let flushed_at_exit = ledger.clone();
        let stopped_by = Arc::new(OnceLock::new());
        let first_signal = Arc::clone(&stopped_by);
        let interrupt = tokio::spawn(async move {
            let _ = first_signal.set(stop_signal().await);
            watcher.cancel();
            let second_signal = stop_signal().await;
            exit_after_grace(flushed_at_exit, second_signal);
        });
        let result = handler
            .invoke_with(
                &CallIdentity::cli(),
                &entry.name,
                Some(arguments),
                cancellation,
            )
            .await;
        interrupt.abort();
        Outcome {
            summary: result
                .content
                .first()
                .and_then(|block| block.as_text())
                .map(|text| text.text.clone()),
            structured: result.structured_content,
            failed: result.is_error == Some(true),
            stopped_by: stopped_by.get().copied(),
        }
    });
    flush_before_exit(ledger);
    Ok(outcome)
}

fn render(
    outcome: Outcome,
    summary_only: bool,
    stdout_tty: bool,
    stderr_tty: bool,
) -> (Vec<u8>, Option<u8>) {
    let Outcome {
        structured,
        summary,
        failed,
        stopped_by,
    } = outcome;
    if failed {
        let error = structured.unwrap_or_else(|| Value::String(summary.unwrap_or_default()));
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .map_or(exit::FAILURE, exit::code_for);
        let code = match stopped_by {
            Some(signalled) if code == exit::CANCELLED => signalled,
            _ => code,
        };
        return (json_line(&error, stderr_tty), Some(code));
    }
    let bytes = match (summary_only, summary, structured) {
        (true, Some(text), _) | (false, Some(text), None) => format!("{text}\n").into_bytes(),
        (_, _, Some(value)) => json_line(&value, stdout_tty),
        (_, None, None) => Vec::new(),
    };
    (bytes, None)
}

pub(crate) fn run(name: &str, matches: &ArgMatches) -> anyhow::Result<()> {
    let entry = catalog()?
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| CommandExit::usage(format!("{name} is not a tool")))?;
    let arguments = merged_arguments(entry, matches).map_err(json_refusal)?;
    let settings = Settings::load(overrides_from(matches))?;
    let context = ToolContext::new(settings)?;
    let ledger = context.ledger().clone();
    let handler = OwnserpHandler::from_context(context, None)?;
    let outcome = execute(
        &handler,
        &ledger,
        entry,
        &arguments,
        &CancellationToken::new(),
    )?;
    drop(handler);
    drop(ledger);
    let (bytes, failure) = render(
        outcome,
        matches.get_flag(SUMMARY_FLAG),
        std::io::stdout().is_terminal(),
        std::io::stderr().is_terminal(),
    );
    match failure {
        Some(code) => {
            let _ = write_output(std::io::stderr().lock(), &bytes);
            Err(CommandExit::silent(code))
        }
        None => write_output(std::io::stdout().lock(), &bytes),
    }
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;
    use ownserp_core::serde_json::json;

    use super::*;

    fn assert_usage(error: &anyhow::Error, expected: &str) {
        let command_exit = error.downcast_ref::<CommandExit>().expect("command exit");
        assert_eq!(command_exit.code, exit::USAGE);
        let message = command_exit.message.as_deref().unwrap_or_default();
        assert!(message.contains(expected), "{message}");
    }

    fn outcome(structured: Option<Value>, summary: Option<&str>, failed: bool) -> Outcome {
        Outcome {
            structured,
            summary: summary.map(str::to_owned),
            failed,
            stopped_by: None,
        }
    }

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
    fn the_exit_flush_is_bounded_and_warns_when_rows_stay_queued() {
        let dir = crate::scratch::scratch_folder("tool", "exit-flush");
        let path = dir.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(&path)
            .expect("holder");
        holder.try_lock().expect("exclusive lock");
        let record = {
            let mut record = ownserp_core::CallRecord::default();
            record.tool = "search".to_owned();
            record.credits_estimated = 1;
            record.batch_multiplier = 1;
            record.status = "ok".to_owned();
            record
        };
        drop(ledger.pending_row(record, None));
        let started = std::time::Instant::now();
        let flushed = flush_within(&ledger, Duration::from_millis(200));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the flush must not outlast its bound"
        );
        assert!(!flushed);
        assert!(UNFLUSHED_RESULT.contains("may be lost"));
        assert!(UNFLUSHED_RESULT.contains("abandoned row"));
        holder.unlock().expect("unlock");
        assert!(flush_within(&ledger, Duration::from_secs(10)));
        assert_eq!(ledger.queued(), 0, "the queued row is written");
    }

    #[cfg(unix)]
    fn signalling_upstream(
        signal: &'static str,
    ) -> (String, std::thread::JoinHandle<std::net::TcpStream>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let upstream = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("the call connects");
            stream.read_exact(&mut [0_u8; 1]).expect("the request");
            let sent = std::process::Command::new("kill")
                .args([signal, &std::process::id().to_string()])
                .status()
                .expect("kill");
            assert!(sent.success());
            stream
        });
        (url, upstream)
    }

    #[cfg(unix)]
    #[test]
    fn a_stop_signal_cancels_a_sent_call_and_its_row_is_written() {
        for (signal, code) in [("-TERM", 143), ("-HUP", 129), ("-INT", exit::CANCELLED)] {
            let dir = crate::scratch::scratch_folder("tool", "stop-signal");
            let profile = dir.join("profile.toml");
            std::fs::write(&profile, "").expect("profile");
            let settings = Settings::load_with_keychain(
                {
                    let mut overrides = Overrides::default();
                    overrides.profile = Some(profile);
                    overrides.ledger_dir = Some(dir.join("ledger"));
                    overrides
                },
                |name| (name == ownserp_core::API_KEY_ENV).then(|| "test-key".to_owned()),
                || Ok(None),
            )
            .expect("settings");
            let (url, upstream) = signalling_upstream(signal);
            let context = ToolContext::with_base_url(settings, &url).expect("context");
            let ledger = context.ledger().clone();
            let handler = OwnserpHandler::from_context(context, None).expect("handler");
            let mut arguments = Map::new();
            arguments.insert("q".to_owned(), Value::from("x"));
            let outcome = execute(
                &handler,
                &ledger,
                entry("search"),
                &arguments,
                &CancellationToken::new(),
            )
            .expect("the call ends");
            assert_eq!(outcome.stopped_by, Some(code), "{signal}");
            assert_eq!(
                ownserp_core::verify(ledger.path()).expect("chain"),
                1,
                "{signal}"
            );
            assert_eq!(
                render(outcome, false, false, false).1,
                Some(code),
                "{signal}"
            );
            upstream.join().expect("upstream");
        }
    }

    #[test]
    fn a_signal_names_the_exit_code_of_a_cancelled_call_only() {
        for (error, expected) in [
            ("ownserp.cancelled", 143),
            ("ownserp.budget_refused", exit::REFUSED),
        ] {
            let stopped = Outcome {
                stopped_by: Some(143),
                ..outcome(Some(json!({ "code": error })), None, true)
            };
            assert_eq!(render(stopped, false, false, false).1, Some(expected));
        }
    }

    #[test]
    fn camel_and_snake_names_become_kebab_flags() {
        assert_eq!(kebab_case("placeId"), "place-id");
        assert_eq!(kebab_case("result_text"), "result-text");
        assert_eq!(kebab_case("q"), "q");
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
                    .any(|arg| arg.get_long() == Some(ARGS_FLAG)),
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
        for name in [
            "verbose",
            "quiet",
            "logLevel",
            "args",
            "ledger_dir",
            "profile",
            "summary",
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

    #[test]
    fn the_reserved_flags_are_the_common_options_and_the_root_flags() {
        let command = tool_command(entry("search"));
        let common: Vec<&str> = command
            .get_arguments()
            .filter(|arg| arg.get_help_heading() == Some(COMMON_HEADING))
            .filter_map(Arg::get_long)
            .collect();
        assert_eq!(common, COMMON_FLAGS);
        let mut root = crate::cli::command().expect("command");
        root.build();
        let mut longs: Vec<&str> = root.get_arguments().filter_map(Arg::get_long).collect();
        longs.sort_unstable();
        let mut expected = ROOT_FLAGS.to_vec();
        expected.sort_unstable();
        assert_eq!(longs, expected);
    }

    #[test]
    fn the_path_options_become_overrides() {
        let matches = parse(
            "usage",
            &[
                "--profile",
                "/tmp/profile.toml",
                "--ledger-dir",
                "/tmp/ledger",
            ],
        )
        .expect("parse");
        let overrides = overrides_from(&matches);
        assert_eq!(overrides.profile, Some(PathBuf::from("/tmp/profile.toml")));
        assert_eq!(overrides.ledger_dir, Some(PathBuf::from("/tmp/ledger")));
        let bare = overrides_from(&parse("usage", &[]).expect("parse"));
        assert_eq!(bare.profile, None);
        assert_eq!(bare.ledger_dir, None);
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
    fn an_unknown_choice_or_flag_is_refused_and_args_stands_in_for_the_positional() {
        let error = parse("search", &["x", "--fields", "huge"]).expect_err("choice");
        assert_eq!(error.kind(), ErrorKind::InvalidValue);
        assert!(error.to_string().contains("huge"), "{error}");
        let error = parse("search", &["--json", r#"{"q":"x"}"#]).expect_err("flag");
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
        let matches = parse("search", &["--args", r#"{"q":"x"}"#]).expect("args alone");
        assert_eq!(
            matches.get_one::<String>(ARGS_FLAG).map(String::as_str),
            Some(r#"{"q":"x"}"#)
        );
    }

    #[test]
    fn the_args_value_must_be_an_object() {
        assert_eq!(
            arguments_from_args_flag(r#"{"q":"x"}"#)
                .expect("object")
                .get("q"),
            Some(&Value::from("x"))
        );
        let error = arguments_from_args_flag("[1]").expect_err("array");
        assert_usage(&error, "--args must hold one JSON object");
        let error = arguments_from_args_flag("{").expect_err("broken");
        assert_usage(&error, "--args must be a JSON object or - for stdin");
    }

    #[test]
    fn a_flag_beside_args_overrides_the_same_field() {
        let object = r#"{"q":"x","num":20,"gl":"bd"}"#;
        let matches = parse("search", &["--args", object, "--num", "5"]).expect("parse");
        let arguments = merged_arguments(entry("search"), &matches).expect("arguments");
        assert_eq!(arguments.get("num"), Some(&Value::from(5)));
        assert_eq!(arguments.get("gl"), Some(&Value::from("bd")));
        assert_eq!(arguments.get("q"), Some(&Value::from("x")));
        let matches = parse("search", &["y", "--args", r#"{"q":"x"}"#]).expect("parse");
        let arguments = merged_arguments(entry("search"), &matches).expect("arguments");
        assert_eq!(arguments.get("q"), Some(&Value::from("y")));
    }

    #[test]
    fn an_args_file_is_read_and_an_oversized_or_missing_one_is_refused() {
        let dir = crate::scratch::scratch_folder("tool", "args-file");
        let file = dir.join("args.json");
        std::fs::write(&file, r#"{"q":"from file"}"#).expect("file");
        let source = format!("@{}", file.display());
        let arguments = arguments_from_args_flag(&source).expect("file object");
        assert_eq!(arguments.get("q"), Some(&Value::from("from file")));
        let missing = format!("@{}", dir.join("absent.json").display());
        let error = arguments_from_args_flag(&missing).expect_err("missing");
        assert_usage(&error, "--args could not read @");
        let limit = usize::try_from(MAX_ARGS_BYTES).expect("limit");
        let fits = format!("{{\"q\":\"{}\"}}", "a".repeat(limit - 10));
        assert!(read_capped(fits.as_bytes(), "stdin").is_ok());
        let oversized = std::io::repeat(b' ').take(MAX_ARGS_BYTES + 1);
        let error = read_capped(oversized, "stdin").expect_err("oversized");
        assert_usage(&error, "--args stdin holds more than 1048576 bytes");
    }

    #[test]
    fn a_usage_refusal_carries_the_bad_request_body() {
        let body = refusal_body("--num takes an integer");
        assert_eq!(body["code"], "ownserp.bad_request");
        assert!(
            body["message"]
                .as_str()
                .is_some_and(|message| message.contains("--num takes an integer")),
            "{body}"
        );
        assert!(body["remedy"].is_string(), "{body}");
        assert_eq!(body["isRetryable"], false);
        let other = json_refusal(anyhow::anyhow!("not a usage error"));
        assert!(other.downcast_ref::<CommandExit>().is_none());
        let failure = json_refusal(CommandExit::silent(exit::FAILURE));
        assert_eq!(
            failure.downcast_ref::<CommandExit>().map(|exit| exit.code),
            Some(exit::FAILURE)
        );
    }

    #[test]
    fn every_tool_help_ends_with_its_rest_route_and_mcp_tool() {
        for entry in catalog().expect("catalog") {
            let help = tool_command(entry).render_long_help().to_string();
            let expected = format!(
                "REST: {} {}\nMCP tool: {}",
                entry.spec.rest_methods().join(", "),
                entry.spec.rest_path(),
                entry.name
            );
            assert!(help.trim_end().ends_with(&expected), "{help}");
        }
        let help = tool_command(entry("usage")).render_help().to_string();
        assert!(help.contains("REST: GET, POST /v1/usage"), "{help}");
    }

    #[test]
    fn the_listing_names_the_route_the_price_and_every_flag() {
        let search = entry("search");
        let value = tool_json(search);
        assert_eq!(value["restPath"], "/v1/search");
        assert_eq!(value["restMethods"], json!(["POST"]));
        assert_eq!(value["mcpTool"], "search");
        assert_eq!(value["credits"], 1);
        assert_eq!(value["price"], "Costs 1 credit.");
        assert!(
            value["inputSchema"]["properties"]["q"].is_object(),
            "{value}"
        );
        let arguments = value["arguments"].as_array().expect("arguments");
        assert_eq!(arguments.len(), search.arguments.len());
        let query = arguments
            .iter()
            .find(|argument| argument["name"] == "q")
            .expect("q");
        assert_eq!(query["positional"], true);
        assert_eq!(query["flag"], Value::Null);
        assert_eq!(query["isRequired"], true);
        let num = arguments
            .iter()
            .find(|argument| argument["name"] == "num")
            .expect("num");
        assert_eq!(num["flag"], "--num");
        assert_eq!(num["valueType"], "integer");
        let fields = arguments
            .iter()
            .find(|argument| argument["name"] == "fields")
            .expect("fields");
        assert_eq!(fields["valueType"], "choice");
        assert_ne!(fields["choices"], json!([]));
        let line = tool_line(search);
        assert!(!line.contains('\n'), "{line}");
        assert!(line.starts_with("search: "), "{line}");
        assert!(line.contains("POST /v1/search. Costs 1 credit."), "{line}");
        assert!(line.contains("Q <text> (required)"), "{line}");
        assert!(line.contains("--num <integer>"), "{line}");
        let status = tool_json(entry("status"));
        assert_eq!(status["credits"], 0);
        assert_eq!(status["restMethods"], json!(["GET", "POST"]));
    }

    #[test]
    fn a_broken_object_or_an_array_is_never_sent_as_search_words() {
        let shape = Shape::Json {
            wrap_key: Some("q".to_owned()),
        };
        for text in [r#"{"q":"x","gl":"bd",}"#, r#"[{"q":"a"}]"#, "  {q: x}"] {
            let error = to_json(text, &shape, "queries").expect_err(text);
            assert_usage(&error, "--queries takes one JSON object or plain text");
        }
        for text in ["[rec] movie", "5", "rust lang"] {
            assert_eq!(
                to_json(text, &shape, "queries").expect(text),
                serde_json::json!({"q": text})
            );
        }
    }

    #[test]
    fn a_number_flag_takes_only_a_finite_number() {
        assert_eq!(
            to_json("2.5", &Shape::Number, "ratio").expect("number"),
            json!(2.5)
        );
        for text in ["inf", "-inf", "NaN", "many"] {
            let error = to_json(text, &Shape::Number, "ratio").expect_err(text);
            assert_usage(&error, "--ratio takes a finite number");
        }
        let error = to_json("1.5", &Shape::Integer, "num").expect_err("integer");
        assert_usage(&error, "--num takes an integer");
        let error = to_json("yes", &Shape::Boolean, "safe").expect_err("boolean");
        assert_usage(&error, "--safe takes true or false");
    }

    #[test]
    fn a_json_flag_wraps_plain_text_only_when_it_has_a_wrap_key() {
        let free = Shape::Json { wrap_key: None };
        assert_eq!(
            to_json("[1,2]", &free, "filter").expect("array"),
            json!([1, 2])
        );
        let error = to_json("not json", &free, "filter").expect_err("invalid");
        assert_usage(&error, "--filter takes a JSON value");
        let wrapped = Shape::Json {
            wrap_key: Some("q".to_owned()),
        };
        assert_eq!(
            to_json("plain words", &wrapped, "queries").expect("text"),
            json!({ "q": "plain words" })
        );
        assert_eq!(
            to_json("5", &wrapped, "queries").expect("number"),
            json!({ "q": "5" })
        );
        assert_eq!(
            to_json(r#"{"q":"x","num":5}"#, &wrapped, "queries").expect("object"),
            json!({ "q": "x", "num": 5 })
        );
    }

    #[test]
    fn a_result_is_pretty_on_a_terminal_and_one_line_in_a_pipe() {
        let value = json!({ "calls": 2, "tools": ["search"] });
        let done = || outcome(Some(value.clone()), Some("2 calls"), false);
        let (bytes, code) = render(done(), false, true, false);
        assert_eq!(code, None);
        assert_eq!(
            String::from_utf8(bytes).expect("utf8"),
            "{\n  \"calls\": 2,\n  \"tools\": [\n    \"search\"\n  ]\n}\n"
        );
        let (bytes, code) = render(done(), false, false, true);
        assert_eq!(code, None);
        assert_eq!(bytes, b"{\"calls\":2,\"tools\":[\"search\"]}\n");
    }

    #[test]
    fn the_summary_flag_prints_the_text_line_when_there_is_one() {
        let value = json!({ "calls": 2 });
        let (bytes, code) = render(
            outcome(Some(value.clone()), Some("2 calls"), false),
            true,
            true,
            true,
        );
        assert_eq!((bytes.as_slice(), code), (&b"2 calls\n"[..], None));
        let (bytes, _) = render(outcome(Some(value), None, false), true, false, false);
        assert_eq!(bytes, b"{\"calls\":2}\n");
        let (bytes, _) = render(outcome(None, Some("plain"), false), false, false, false);
        assert_eq!(bytes, b"plain\n");
        let (bytes, code) = render(outcome(None, None, false), false, false, false);
        assert!(bytes.is_empty());
        assert_eq!(code, None);
    }

    #[test]
    fn a_failure_goes_to_stderr_with_the_mapped_exit_code() {
        let refused = json!({ "code": "ownserp.budget_refused", "message": "over the ceiling" });
        let (bytes, code) = render(
            outcome(Some(refused.clone()), Some("over the ceiling"), true),
            true,
            true,
            false,
        );
        assert_eq!(code, Some(exit::REFUSED));
        assert_eq!(bytes, json_line(&refused, false));
        let (bytes, code) = render(
            outcome(Some(json!({ "code": "ownserp.auth_failed" })), None, true),
            false,
            false,
            true,
        );
        assert_eq!(code, Some(exit::AUTH));
        assert_eq!(
            String::from_utf8(bytes).expect("utf8"),
            "{\n  \"code\": \"ownserp.auth_failed\"\n}\n"
        );
        let (bytes, code) = render(outcome(None, Some("boom"), true), false, false, false);
        assert_eq!(code, Some(exit::FAILURE));
        assert_eq!(bytes, b"\"boom\"\n");
        let (_, code) = render(
            outcome(Some(json!({ "code": "ownserp.unheard_of" })), None, true),
            false,
            false,
            false,
        );
        assert_eq!(code, Some(exit::FAILURE));
    }
}
