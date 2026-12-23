use std::convert::Infallible;
use std::future::Future;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use clap::{Arg, ArgAction, ArgMatches, Args, Command, value_parser};
use ownserp_core::serde_json::{self, Map, Number, Value, json};
use ownserp_core::{
    CallIdentity, CancellationToken, Ledger, Overrides, OwnserpHandler, ProgressSink, Settings,
    ShutdownSignals, ToolContext, ToolSpec,
};

use crate::exit::{self, CommandExit};
use crate::help_text::{
    FILES, JSON_HELP, LEDGER_DIR_HELP, OUTPUT, PROFILE_HELP, TOOL_JSON_LONG_HELP,
};
use crate::output::{core_problem, json_line, problem_of, show_raw, tell, warn};
use crate::tool_flags::{
    ARGS_FLAG, Argument, JSON_FLAG, LEDGER_DIR_FLAG, PROFILE_FLAG, SUMMARY_FLAG, Shape,
    apply_shape, arguments_from_schema,
};
use crate::ui::{self, Page, Problem, Stream};
use crate::{guide, results, runtime};

const COMMON_HEADING: &str = "Common options";
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);
const MAX_ARGS_BYTES: u64 = 1024 * 1024;
const BATCH_TOOL: &str = "batch";
const UNFLUSHED_RESULT: &str = "rows still queued may be lost, and the credits this process still holds are recorded as an abandoned row once its claim goes unrenewed for 10 minutes";

#[derive(Debug, Args)]
pub(crate) struct ToolsArgs {
    #[arg(long, value_name = "PATH", help_heading = FILES, help = PROFILE_HELP)]
    pub(crate) profile: Option<PathBuf>,
    #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
    pub(crate) json: bool,
}

#[derive(Debug)]
pub(crate) struct ToolEntry {
    pub(crate) name: String,
    title: String,
    description: String,
    spec: &'static ToolSpec,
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
                input_schema: tool.input_schema.as_ref().clone(),
                spec,
                name,
                arguments,
                positional,
            })
        })
        .collect()
}

pub(crate) fn tool_command(entry: &'static ToolEntry) -> Command {
    let mut command = Command::new(entry.name.as_str())
        .about(guide::tool_line(&entry.name).unwrap_or(entry.title.as_str()))
        .long_about(entry.description.as_str());
    let mut arguments: Vec<(usize, &'static Argument)> =
        entry.arguments.iter().enumerate().collect();
    arguments.sort_by_key(|(_, argument)| argument.rank());
    for (position, argument) in arguments {
        let mut arg = Arg::new(argument.flag.as_str())
            .value_name(argument.value_name.as_str())
            .help(argument.short_help())
            .long_help(argument.help.as_str());
        if entry.positional == Some(position) {
            arg = apply_shape(arg.index(1), &argument.shape).required_unless_present(ARGS_FLAG);
            if matches!(argument.shape, Shape::List(_)) {
                arg = arg.num_args(1..);
            }
        } else {
            arg = apply_shape(arg.long(argument.flag.as_str()), &argument.shape);
            if let Some(heading) = argument.heading() {
                arg = arg.help_heading(heading);
            }
        }
        command = command.arg(arg);
    }
    command
        .arg(
            Arg::new(ARGS_FLAG)
                .long(ARGS_FLAG)
                .value_name("JSON")
                .help_heading(COMMON_HEADING)
                .help("All arguments as one JSON object")
                .long_help(
                    "The whole argument object as JSON, - to read it from stdin, or @FILE to read it from a file. A flag given beside it overrides the same field.",
                ),
        )
        .arg(path_arg(PROFILE_FLAG, "PATH", PROFILE_HELP))
        .arg(path_arg(LEDGER_DIR_FLAG, "DIR", LEDGER_DIR_HELP))
        .arg(
            Arg::new(SUMMARY_FLAG)
                .long(SUMMARY_FLAG)
                .action(ArgAction::SetTrue)
                .help_heading(COMMON_HEADING)
                .conflicts_with(JSON_FLAG)
                .help("Print one line instead of the result"),
        )
        .arg(
            Arg::new(JSON_FLAG)
                .long(JSON_FLAG)
                .action(ArgAction::SetTrue)
                .help_heading(COMMON_HEADING)
                .help("Print JSON, also on a terminal")
                .long_help(TOOL_JSON_LONG_HELP),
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
    let is_terminal = std::io::stderr().is_terminal();
    write_stderr(&json_line(&refusal_body(message), is_terminal));
    CommandExit::silent(exit::USAGE)
}

pub(crate) fn shown_refusal(problem: &Problem) -> anyhow::Error {
    tell(|page| page.error(problem));
    CommandExit::silent(exit::USAGE)
}

fn write_stderr(bytes: &[u8]) {
    use std::io::Write;
    let _ = std::io::stderr().lock().write_all(bytes);
}

/// How one tool command answers: a page for a person, or the JSON document for a script.
#[derive(Debug, Clone, Copy)]
struct View {
    json: bool,
    summary: bool,
    is_stdout_terminal: bool,
    is_stderr_terminal: bool,
}

impl View {
    fn from_matches(matches: &ArgMatches) -> Self {
        Self {
            json: matches.get_flag(JSON_FLAG),
            summary: matches.get_flag(SUMMARY_FLAG),
            is_stdout_terminal: std::io::stdout().is_terminal(),
            is_stderr_terminal: std::io::stderr().is_terminal(),
        }
    }

    const fn draws_result(self) -> bool {
        self.is_stdout_terminal && !self.json && !self.summary
    }

    const fn draws_errors(self) -> bool {
        self.is_stderr_terminal && !self.json
    }

    fn refuse(self, error: anyhow::Error) -> anyhow::Error {
        if let Some(command_exit) = error.downcast_ref::<CommandExit>()
            && let (exit::USAGE, Some(message)) = (command_exit.code, &command_exit.message)
        {
            return if self.draws_errors() {
                shown_refusal(&problem_of(&error))
            } else {
                refusal(message)
            };
        }
        let Some(core_error) = error.downcast_ref::<ownserp_core::Error>() else {
            return error;
        };
        if self.draws_errors() {
            tell(|page| page.error(&core_problem(core_error)));
        } else {
            write_stderr(&json_line(&core_error.to_json(), self.is_stderr_terminal));
        }
        CommandExit::silent(exit::code_for_error(core_error))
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

fn tool_row(entry: &ToolEntry) -> Vec<String> {
    let line = guide::tool_line(&entry.name).unwrap_or(entry.title.as_str());
    let (purpose, price) = line
        .strip_suffix(')')
        .and_then(|line| line.split_once(" ("))
        .unwrap_or((line, ""));
    vec![entry.name.clone(), price.to_owned(), purpose.to_owned()]
}

fn draw_tools(page: &mut Page, entries: &[&ToolEntry]) {
    let rows: Vec<Vec<String>> = entries.iter().map(|entry| tool_row(entry)).collect();
    page.table(0, &["Tool", "Price", "Purpose"], &rows);
    page.blank();
    page.sentence("The arguments of one tool:");
    page.command(2, "ownserp search --help");
}

fn tool_json(entry: &ToolEntry) -> Value {
    let arguments: Vec<Value> = entry
        .arguments
        .iter()
        .enumerate()
        .map(|(position, argument)| {
            let is_positional = entry.positional == Some(position);
            let item_type = match &argument.shape {
                Shape::List(item) => Some(type_label(item)),
                _ => None,
            };
            json!({
                "name": argument.name,
                "flag": (!is_positional).then(|| format!("--{}", argument.flag)),
                "positional": is_positional,
                "valueType": type_label(&argument.shape),
                "itemType": item_type,
                "isRequired": argument.is_required,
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
    let value = json!({ "tools": tools });
    crate::output::print(args.json, &value, |page| draw_tools(page, &entries))
}

#[derive(Debug)]
struct Outcome {
    structured: Option<Value>,
    summary: Option<String>,
    is_failed: bool,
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
    warn(&format!("{cause}, so {UNFLUSHED_RESULT}"));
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

pub(crate) fn flush_before_exit(ledger: &Ledger) {
    if let Err(error) = ledger.flush() {
        report_unflushed(&format!(
            "the ledger could not be written before exit ({error})"
        ));
    }
}

/// Runs the work to its end. The first stop signal cancels it, and the second one ends the process after a short grace.
pub(crate) async fn run_until_stopped<T>(
    work: impl Future<Output = T>,
    mut next_stop: impl AsyncFnMut() -> u8,
    cancellation: &CancellationToken,
    ledger: &Ledger,
) -> (T, Option<u8>) {
    let mut stopped_by = None;
    let watch = async {
        stopped_by = Some(next_stop().await);
        cancellation.cancel();
        exit_after_grace(ledger.clone(), next_stop().await);
        std::future::pending::<Infallible>().await
    };
    let outcome = tokio::select! {
        outcome = work => outcome,
        never = watch => match never {},
    };
    (outcome, stopped_by)
}

fn execute(
    handler: &OwnserpHandler,
    ledger: &Ledger,
    entry: &ToolEntry,
    arguments: &Map<String, Value>,
    progress: Option<ProgressSink>,
) -> anyhow::Result<Outcome> {
    let runtime = runtime::current_thread()?;
    let outcome = runtime::block_on_and_stop(runtime, async {
        let mut signals = ShutdownSignals::register();
        let next_stop = async || signals.next().await;
        call_until_stopped(handler, ledger, entry, arguments, progress, next_stop).await
    });
    flush_before_exit(ledger);
    Ok(outcome)
}

async fn call_until_stopped(
    handler: &OwnserpHandler,
    ledger: &Ledger,
    entry: &ToolEntry,
    arguments: &Map<String, Value>,
    progress: Option<ProgressSink>,
    next_stop: impl AsyncFnMut() -> u8,
) -> Outcome {
    let cancellation = CancellationToken::new();
    let identity = CallIdentity::cli();
    let call = async {
        match progress {
            Some(sink) => {
                handler
                    .invoke_reporting(&identity, &entry.name, Some(arguments), &cancellation, sink)
                    .await
            }
            None => {
                handler
                    .invoke_with(&identity, &entry.name, Some(arguments), &cancellation)
                    .await
            }
        }
    };
    let (result, stopped_by) = run_until_stopped(call, next_stop, &cancellation, ledger).await;
    Outcome {
        summary: result
            .content
            .first()
            .and_then(|block| block.as_text())
            .map(|text| text.text.clone()),
        structured: result.structured_content,
        is_failed: result.is_error == Some(true),
        stopped_by,
    }
}

#[derive(Debug, PartialEq)]
enum Shown {
    Page(String),
    Bytes(Vec<u8>),
}

#[derive(Debug)]
struct Rendered {
    shown: Shown,
    is_error: bool,
    code: Option<u8>,
}

fn drawn(stream: Stream, draw: impl FnOnce(&mut Page)) -> Shown {
    let mut page = Page::new(ui::width(stream));
    draw(&mut page);
    Shown::Page(page.finish())
}

fn render_failure(outcome: Outcome, view: View) -> Rendered {
    let error = outcome
        .structured
        .unwrap_or_else(|| Value::String(outcome.summary.unwrap_or_default()));
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .map_or(exit::FAILURE, exit::code_for);
    let code = match outcome.stopped_by {
        Some(signalled) if code == exit::CANCELLED => signalled,
        _ => code,
    };
    let shown = if view.draws_errors() {
        drawn(Stream::Stderr, |page| {
            page.error(&results::problem_of_body(&error));
            results::draw_problems(page, &error);
        })
    } else {
        Shown::Bytes(json_line(&error, view.is_stderr_terminal))
    };
    Rendered {
        shown,
        is_error: true,
        code: Some(code),
    }
}

fn render(outcome: Outcome, view: View, tool: &str, arguments: &Map<String, Value>) -> Rendered {
    if outcome.is_failed {
        return render_failure(outcome, view);
    }
    let code = outcome
        .structured
        .as_ref()
        .filter(|body| tool == BATCH_TOOL && results::every_query_failed(body))
        .map(|_| exit::UPSTREAM);
    let shown = match (outcome.structured, outcome.summary) {
        (Some(body), _) if view.draws_result() => drawn(Stream::Stdout, |page| {
            results::draw(page, tool, arguments, &body);
        }),
        (Some(body), summary) => match summary.filter(|_| view.summary) {
            Some(line) => Shown::Bytes(format!("{line}\n").into_bytes()),
            None => Shown::Bytes(json_line(&body, view.is_stdout_terminal)),
        },
        (None, Some(line)) => Shown::Bytes(format!("{line}\n").into_bytes()),
        (None, None) => Shown::Bytes(Vec::new()),
    };
    Rendered {
        shown,
        is_error: false,
        code,
    }
}

fn deliver(rendered: Rendered) -> anyhow::Result<()> {
    let printed = match (rendered.shown, rendered.is_error) {
        (Shown::Page(text), false) => ui::print(&text).context("writing to standard output"),
        (Shown::Bytes(bytes), false) => show_raw(&bytes),
        (Shown::Page(text), true) => {
            ui::note(&text);
            Ok(())
        }
        (Shown::Bytes(bytes), true) => {
            write_stderr(&bytes);
            Ok(())
        }
    };
    match rendered.code {
        Some(code) => Err(CommandExit::silent(code)),
        None => printed,
    }
}

fn progress_line(tool: &str, position: f64, total: Option<f64>, message: &str) -> String {
    match total {
        Some(total) => format!("{tool} {position} of {total}: {message}"),
        None => format!("{tool}: {message}"),
    }
}

fn progress_sink(tool: &str, view: View) -> Option<ProgressSink> {
    view.draws_errors().then(|| {
        let tool = tool.to_owned();
        let sink: ProgressSink = Arc::new(move |position, total, message: &str| {
            tell(|page| page.sentence(&progress_line(&tool, position, total, message)));
        });
        sink
    })
}

fn open_handler(matches: &ArgMatches) -> anyhow::Result<(OwnserpHandler, Ledger)> {
    let settings = Settings::load(overrides_from(matches))?;
    let context = ToolContext::new(settings)?;
    let ledger = context.ledger().clone();
    Ok((OwnserpHandler::from_context(context, None)?, ledger))
}

pub(crate) fn run(name: &str, matches: &ArgMatches) -> anyhow::Result<()> {
    let entry = catalog()?
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| CommandExit::usage(format!("{name} is not a tool")))?;
    let view = View::from_matches(matches);
    let arguments = merged_arguments(entry, matches).map_err(|error| view.refuse(error))?;
    let (handler, ledger) = open_handler(matches).map_err(|error| view.refuse(error))?;
    let outcome = execute(
        &handler,
        &ledger,
        entry,
        &arguments,
        progress_sink(name, view),
    )?;
    drop(handler);
    drop(ledger);
    deliver(render(outcome, view, name, &arguments))
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;
    use ownserp_core::serde_json::json;

    use super::*;
    use crate::output::fixtures::at_both_widths;
    use crate::tool_flags::{COMMON_FLAGS, ROOT_FLAGS};

    fn assert_usage(error: &anyhow::Error, expected: &str) {
        let command_exit = error.downcast_ref::<CommandExit>().expect("command exit");
        assert_eq!(command_exit.code, exit::USAGE);
        let message = command_exit.message.as_deref().unwrap_or_default();
        assert!(message.contains(expected), "{message}");
    }

    fn outcome(structured: Option<Value>, summary: Option<&str>, is_failed: bool) -> Outcome {
        Outcome {
            structured,
            summary: summary.map(str::to_owned),
            is_failed,
            stopped_by: None,
        }
    }

    const PIPE: View = View {
        json: false,
        summary: false,
        is_stdout_terminal: false,
        is_stderr_terminal: false,
    };
    const TERMINAL: View = View {
        is_stdout_terminal: true,
        is_stderr_terminal: true,
        ..PIPE
    };

    fn bytes_and_code(rendered: Rendered) -> (Vec<u8>, Option<u8>) {
        match rendered.shown {
            Shown::Bytes(bytes) => (bytes, rendered.code),
            Shown::Page(text) => panic!("a page: {text}"),
        }
    }

    fn page_and_code(rendered: Rendered) -> (String, Option<u8>) {
        match rendered.shown {
            Shown::Page(text) => (
                anstream::adapter::strip_str(&text).to_string(),
                rendered.code,
            ),
            Shown::Bytes(bytes) => panic!("bytes: {}", String::from_utf8_lossy(&bytes)),
        }
    }

    fn rendered(outcome: Outcome, view: View) -> Rendered {
        render(outcome, view, "search", &Map::new())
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
        // The ledger itself gives up on a held lock after 5 seconds, so a flush without a bound takes that long.
        let started = std::time::Instant::now();
        assert!(!flush_within(&ledger, Duration::from_millis(100)));
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(UNFLUSHED_RESULT.contains("may be lost"));
        assert!(UNFLUSHED_RESULT.contains("abandoned row"));
        holder.unlock().expect("unlock");
        assert!(flush_within(&ledger, Duration::from_secs(10)));
        assert_eq!(ledger.queued(), 0, "the queued row is written");
    }

    fn silent_upstream() -> (String, tokio::sync::oneshot::Receiver<std::net::TcpStream>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let (sender, asked) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("the call connects");
            stream.read_exact(&mut [0_u8; 1]).expect("the request");
            let _ = sender.send(stream);
        });
        (url, asked)
    }

    #[test]
    fn a_stop_signal_cancels_a_sent_call_and_its_row_is_written() {
        for code in [143, 129, exit::CANCELLED] {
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
            let (url, asked) = silent_upstream();
            let context = ToolContext::with_base_url(settings, &url).expect("context");
            let ledger = context.ledger().clone();
            let handler = OwnserpHandler::from_context(context, None).expect("handler");
            let mut arguments = Map::new();
            arguments.insert("q".to_owned(), Value::from("x"));
            let mut asked = Some(asked);
            let mut held = None;
            let next_stop = async || match asked.take() {
                Some(asked) => {
                    held = asked.await.ok();
                    code
                }
                None => std::future::pending().await,
            };
            let runtime = runtime::current_thread().expect("runtime");
            let outcome = runtime.block_on(call_until_stopped(
                &handler,
                &ledger,
                entry("search"),
                &arguments,
                None,
                next_stop,
            ));
            flush_before_exit(&ledger);
            assert!(held.is_some(), "the call was sent before the signal");
            assert_eq!(outcome.stopped_by, Some(code), "{code}");
            assert_eq!(
                ownserp_core::verify(ledger.path()).expect("chain"),
                1,
                "{code}"
            );
            assert_eq!(rendered(outcome, PIPE).code, Some(code), "{code}");
        }
    }

    #[test]
    fn a_signal_names_the_exit_code_of_a_cancelled_call_only() {
        for (error, expected) in [
            ("ownserp.cancelled", 143),
            ("ownserp.rate_limited", exit::REFUSED),
        ] {
            let stopped = Outcome {
                stopped_by: Some(143),
                ..outcome(Some(json!({ "code": error })), None, true)
            };
            assert_eq!(rendered(stopped, PIPE).code, Some(expected));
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
    fn the_reserved_flags_are_the_common_options_and_the_root_flags() {
        let command = tool_command(entry("search"));
        let common: Vec<&str> = command
            .get_arguments()
            .filter(|arg| arg.get_help_heading() == Some(COMMON_HEADING))
            .filter_map(Arg::get_long)
            .collect();
        assert_eq!(common, COMMON_FLAGS);
        let mut root = crate::cli::command(None).expect("command");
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
    fn value_names_and_headings_come_from_the_guide() {
        let help = tool_command(entry("reviews"))
            .render_long_help()
            .to_string();
        assert!(help.contains("--place-id <ID>"), "{help}");
        let search = tool_command(entry("search"));
        let sites = search
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == "sites")
            .expect("sites");
        assert_eq!(sites.get_help_heading(), Some("Query"));
        let headings: Vec<&str> = search
            .get_arguments()
            .filter_map(Arg::get_help_heading)
            .collect();
        let mut in_order = headings.clone();
        in_order.dedup();
        assert_eq!(
            in_order,
            [
                "Query",
                "Dates and region",
                "Results",
                "Output",
                COMMON_HEADING
            ]
        );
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
        let error = parse("search", &["--arguments", r#"{"q":"x"}"#]).expect_err("flag");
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
        let other = PIPE.refuse(anyhow::anyhow!("not a usage error"));
        assert!(other.downcast_ref::<CommandExit>().is_none());
        let failure = PIPE.refuse(CommandExit::silent(exit::FAILURE));
        assert_eq!(
            failure.downcast_ref::<CommandExit>().map(|exit| exit.code),
            Some(exit::FAILURE)
        );
    }

    #[test]
    fn a_bad_setting_ends_a_tool_command_with_its_own_code_and_no_second_message() {
        for view in [PIPE, TERMINAL] {
            let refused = view.refuse(ownserp_core::Error::Config("bad".to_owned()).into());
            let command_exit = refused.downcast_ref::<CommandExit>().expect("exit");
            assert_eq!(command_exit.code, exit::FAILURE);
            assert!(command_exit.message.is_none());
        }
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
        assert_eq!(
            tool_row(search),
            ["search", "1 credit", "Google web results"]
        );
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
    fn the_tool_list_is_a_table_of_name_price_and_purpose() {
        let entries: Vec<&ToolEntry> = catalog().expect("catalog").iter().collect();
        insta::assert_snapshot!("tools", at_both_widths(|page| draw_tools(page, &entries)));
    }

    #[test]
    fn a_result_is_a_page_on_a_terminal_and_json_in_a_pipe_or_with_the_flag() {
        let value = json!({ "results": [], "cost": { "credits": 1 } });
        let done = || outcome(Some(value.clone()), Some("0 results"), false);
        let (page, code) = page_and_code(rendered(done(), TERMINAL));
        assert_eq!(code, None);
        assert_eq!(page, "search: no results, 1 credit\n");
        let asked = View {
            json: true,
            ..TERMINAL
        };
        let (bytes, code) = bytes_and_code(rendered(done(), asked));
        assert_eq!(code, None);
        assert_eq!(
            String::from_utf8(bytes).expect("utf8"),
            "{\n  \"results\": [],\n  \"cost\": {\n    \"credits\": 1\n  }\n}\n"
        );
        for view in [PIPE, View { json: true, ..PIPE }] {
            let (bytes, code) = bytes_and_code(rendered(done(), view));
            assert_eq!(code, None);
            assert_eq!(bytes, b"{\"results\":[],\"cost\":{\"credits\":1}}\n");
        }
    }

    #[test]
    fn the_summary_flag_prints_the_text_line_when_there_is_one() {
        let value = json!({ "calls": 2 });
        let summary = View {
            summary: true,
            ..TERMINAL
        };
        let (bytes, code) = bytes_and_code(rendered(
            outcome(Some(value.clone()), Some("2 calls"), false),
            summary,
        ));
        assert_eq!((bytes.as_slice(), code), (&b"2 calls\n"[..], None));
        let piped = View {
            summary: true,
            ..PIPE
        };
        let (bytes, _) = bytes_and_code(rendered(outcome(Some(value), None, false), piped));
        assert_eq!(bytes, b"{\"calls\":2}\n");
        let (bytes, _) = bytes_and_code(rendered(outcome(None, Some("plain"), false), PIPE));
        assert_eq!(bytes, b"plain\n");
        let (bytes, code) = bytes_and_code(rendered(outcome(None, None, false), PIPE));
        assert!(bytes.is_empty());
        assert_eq!(code, None);
    }

    #[test]
    fn a_failure_goes_to_stderr_with_the_mapped_exit_code() {
        let refused =
            json!({ "code": "ownserp.rate_limited", "message": "slow down", "remedy": "Wait." });
        let failed = || outcome(Some(refused.clone()), Some("slow down"), true);
        let in_a_pipe = rendered(failed(), PIPE);
        assert!(in_a_pipe.is_error);
        let (bytes, code) = bytes_and_code(in_a_pipe);
        assert_eq!(code, Some(exit::REFUSED));
        assert_eq!(bytes, json_line(&refused, false));
        let (page, code) = page_and_code(rendered(failed(), TERMINAL));
        assert_eq!(code, Some(exit::REFUSED));
        assert_eq!(
            page,
            "error: slow down\n  fix: Wait.\n  code: ownserp.rate_limited\n"
        );
        let asked = View {
            json: true,
            ..TERMINAL
        };
        let auth = outcome(Some(json!({ "code": "ownserp.auth_failed" })), None, true);
        let (bytes, code) = bytes_and_code(rendered(auth, asked));
        assert_eq!(code, Some(exit::AUTH));
        assert_eq!(
            String::from_utf8(bytes).expect("utf8"),
            "{\n  \"code\": \"ownserp.auth_failed\"\n}\n"
        );
        let (bytes, code) = bytes_and_code(rendered(outcome(None, Some("boom"), true), PIPE));
        assert_eq!(code, Some(exit::FAILURE));
        assert_eq!(bytes, b"\"boom\"\n");
        let unknown = outcome(Some(json!({ "code": "ownserp.unheard_of" })), None, true);
        assert_eq!(rendered(unknown, PIPE).code, Some(exit::FAILURE));
    }

    #[test]
    fn a_batch_whose_every_query_failed_keeps_its_document_and_exits_five() {
        let failed = json!({"query": "a", "results": [], "error": "Serper answered 502"});
        let answered = json!({"query": "b", "results": []});
        let batch = |entries: Value| {
            let body = json!({"entries": entries, "cost": {"credits": 0}});
            let answer = render(
                outcome(Some(body.clone()), None, false),
                PIPE,
                "batch",
                &Map::new(),
            );
            assert!(!answer.is_error, "the document stays on stdout");
            let (bytes, code) = bytes_and_code(answer);
            assert_eq!(bytes, json_line(&body, false));
            code
        };
        assert_eq!(batch(json!([failed, failed])), Some(exit::UPSTREAM));
        assert_eq!(batch(json!([failed, answered])), None);
    }

    #[test]
    fn progress_shows_only_on_a_terminal_and_names_its_step() {
        assert!(progress_sink("research", PIPE).is_none());
        assert!(progress_sink("research", TERMINAL).is_some());
        assert_eq!(
            progress_line(
                "research",
                2.0,
                Some(4.0),
                "searched: 1 of 1 angle answered"
            ),
            "research 2 of 4: searched: 1 of 1 angle answered"
        );
        assert_eq!(progress_line("batch", 1.0, None, "sent"), "batch: sent");
    }
}
