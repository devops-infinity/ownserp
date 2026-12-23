use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{
    ArgAction, ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueHint,
};
use ownserp_core::{EvalThresholds, Overrides, PackTier};

use crate::guide::{HELP_PAGES, VARIABLES};
use crate::help_text::{
    BEARER_FILE_HELP, FILES, JSON_HELP, LEDGER_DIR_HELP, OUTPUT, PROFILE_HELP, TOKEN_STORE_HELP,
    TOKEN_STORE_LONG_HELP,
};
use crate::ui::{self, ColorWhen, GLOBAL_OPTIONS, Problem, Stream};

const LEDGER_FILE_HELP: &str = "Ledger file to work on";
const LEDGER_FILE_LONG_HELP: &str =
    "Ledger file to work on. Without it, calls.jsonl in the ledger folder counts.";
const YES_HELP: &str = "Do it; without this nothing is removed";
const USAGE_CODE: &str = "ownserp.bad_request";

#[derive(Debug, Parser)]
#[command(
    name = "ownserp",
    display_name = "OwnSERP",
    version,
    propagate_version = true,
    disable_help_flag = true,
    disable_version_flag = true,
    about = "Google results and page text through Serper.dev, for AI clients and the shell",
    long_about = "OwnSERP serves the Serper.dev search API as MCP tools over stdio or Streamable HTTP, and as a REST API on the same HTTP server, with per-call credit accounting.\n\nEvery MCP tool also runs as a command, for example ownserp search \"rust async\". On a terminal it prints a page to read, and in a pipe or with --json it prints the JSON result."
)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global_args: GlobalArgs,
    #[command(subcommand)]
    pub(crate) command: Command,
}

pub(crate) enum Invocation {
    Builtin(Cli),
    Tool {
        global_args: GlobalArgs,
        name: String,
        matches: ArgMatches,
    },
}

impl Invocation {
    pub(crate) const fn global_args(&self) -> &GlobalArgs {
        match self {
            Self::Builtin(parsed) => &parsed.global_args,
            Self::Tool { global_args, .. } => global_args,
        }
    }

    pub(crate) const fn is_server(&self) -> bool {
        matches!(
            self,
            Self::Builtin(Cli {
                command: Command::Serve(_),
                ..
            })
        )
    }
}

fn plain_command() -> anyhow::Result<clap::Command> {
    crate::tool::catalog()?
        .iter()
        .map(crate::tool::tool_command)
        .try_fold(Cli::command(), |command, tool| Ok(command.subcommand(tool)))
}

pub(crate) fn command(width: Option<usize>) -> anyhow::Result<clap::Command> {
    Ok(ui::lay_out_help(
        plain_command()?.version(crate::build_info::version_line()),
        HELP_PAGES,
        VARIABLES,
        &crate::man::exit_code_help(),
        width,
    ))
}

fn subcommand_word(words: &[OsString]) -> Option<&str> {
    let mut rest = words.iter().skip(1);
    while let Some(word) = rest.next() {
        let word = word.to_str()?;
        if matches!(word, "--log-level" | "--color") {
            let _ = rest.next();
        } else if !word.starts_with('-') {
            return Some(word);
        }
    }
    None
}

fn clap_message(error: &clap::Error) -> String {
    let text = error.to_string();
    let lines: Vec<&str> = text
        .lines()
        .take_while(|line| !line.trim().is_empty())
        .map(str::trim)
        .collect();
    let joined = lines.join(" ");
    joined.strip_prefix("error: ").unwrap_or(&joined).to_owned()
}

fn is_tool_refusal(error: &clap::Error, words: &[OsString]) -> bool {
    error.use_stderr()
        && error.kind() != ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        && subcommand_word(words).is_some_and(crate::tool::is_tool)
}

fn asks_for_json(words: &[OsString]) -> bool {
    words
        .iter()
        .take_while(|word| *word != "--")
        .any(|word| word == "--json")
}

fn usage_problem(error: &clap::Error) -> Problem {
    ui::usage_problem(error, USAGE_CODE)
}

fn stop(error: &clap::Error) -> ! {
    let is_help = matches!(
        error.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    );
    if is_help {
        let _ = ui::show_help(error);
    } else {
        crate::output::tell(|page| page.error(&usage_problem(error)));
    }
    std::process::exit(error.exit_code())
}

/// Flags whose loss could open a tool that the operator closed, or count in another ledger.
const GUARDING_FLAGS: [&str; 4] = ["--allowed-tools", "--no-batch", "--ledger-dir", "--profile"];

/// The words of a serve command that this build does not know.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UnknownWords {
    pub(crate) names: Vec<String>,
    /// Why the tools stay closed: a word looks like a misspelled flag that guards them.
    pub(crate) misspelled: Option<String>,
}

fn misspelled_guard(error: &clap::Error, name: &str) -> Option<String> {
    let ContextValue::String(meant) = error.get(ContextKind::SuggestedArg)? else {
        return None;
    };
    GUARDING_FLAGS.contains(&meant.as_str()).then(|| {
        format!(
            "{name} in the command of the client's entry is not known, and it looks like {meant}, so what it was meant to close is not certain; write {meant}, or remove {name}"
        )
    })
}

/// The place of the word that this build does not know, in the words of a serve command.
fn unknown_word(error: &clap::Error, words: &[OsString]) -> Option<usize> {
    if error.kind() != ErrorKind::UnknownArgument || subcommand_word(words) != Some("serve") {
        return None;
    }
    let ContextValue::String(refused) = error.get(ContextKind::InvalidArg)? else {
        return None;
    };
    words.iter().skip(1).position(|word| {
        word.to_str().is_some_and(|word| {
            word == refused
                || word
                    .strip_prefix(refused.as_str())
                    .is_some_and(|rest| rest.starts_with('='))
        })
    })
}

/// Reads the words, and leaves out each one that an update removed when an MCP client started the server, because nobody reads the refusal then.
fn matches_of(
    command: &clap::Command,
    words: &mut Vec<OsString>,
    has_client: bool,
) -> (std::result::Result<ArgMatches, clap::Error>, UnknownWords) {
    let mut unknown_words = UnknownWords::default();
    loop {
        let error = match command.clone().try_get_matches_from(words.iter()) {
            Ok(matches) => return (Ok(matches), unknown_words),
            Err(error) => error,
        };
        let is_http = words.iter().any(|word| word == "--http");
        let unknown = unknown_word(&error, words).filter(|_| has_client && !is_http);
        let Some(index) = unknown else {
            return (Err(error), unknown_words);
        };
        let word = words.remove(index + 1);
        let name = flag_name(&word.to_string_lossy());
        unknown_words.misspelled = unknown_words
            .misspelled
            .or_else(|| misspelled_guard(&error, &name));
        unknown_words.names.push(name);
    }
}

// The value of a flag can be a secret, so only the name of the flag is repeated.
fn flag_name(word: &str) -> String {
    match word.split_once('=') {
        Some((name, _)) => name.to_owned(),
        None if word.starts_with('-') => word.to_owned(),
        None => "a word without a flag".to_owned(),
    }
}

pub(crate) fn parse() -> anyhow::Result<Invocation> {
    let mut words: Vec<OsString> = std::env::args_os().collect();
    let requested = ui::requested_color(&words);
    ui::choose_color(requested, |name| std::env::var(name).ok()).write_global();
    let (matches, unknown_words) = matches_of(
        &command(ui::width(Stream::Stdout))?,
        &mut words,
        crate::runtime::has_client(),
    );
    let matches = match matches {
        Ok(matches) => matches,
        Err(error) if is_tool_refusal(&error, &words) => {
            let wants_json = asks_for_json(&words) || !std::io::stderr().is_terminal();
            return Err(if wants_json {
                crate::tool::refusal(&clap_message(&error))
            } else {
                crate::tool::shown_refusal(&usage_problem(&error))
            });
        }
        Err(error) => stop(&error),
    };
    if let Some((name, subcommand)) = matches.subcommand()
        && crate::tool::is_tool(name)
    {
        return Ok(Invocation::Tool {
            global_args: GlobalArgs::from_arg_matches(&matches)
                .unwrap_or_else(|error| stop(&error)),
            name: name.to_owned(),
            matches: subcommand.clone(),
        });
    }
    let mut parsed = Cli::from_arg_matches(&matches).unwrap_or_else(|error| stop(&error));
    if let Command::Serve(args) = &mut parsed.command {
        args.unknown_words = unknown_words;
    }
    Ok(Invocation::Builtin(parsed))
}

#[derive(Debug, Clone, Args)]
#[command(next_help_heading = GLOBAL_OPTIONS)]
pub(crate) struct GlobalArgs {
    #[arg(
        short = 'v',
        long = "verbose",
        global = true,
        conflicts_with = "quiet",
        help = "More log detail on stderr",
        long_help = "Log at debug level on stderr. RUST_LOG still wins."
    )]
    pub(crate) verbose: bool,
    #[arg(
        short = 'q',
        long = "quiet",
        global = true,
        help = "Log errors only",
        long_help = "Log only errors on stderr. RUST_LOG still wins."
    )]
    pub(crate) quiet: bool,
    #[arg(
        long = "log-level",
        global = true,
        value_enum,
        value_name = "LEVEL",
        conflicts_with_all = ["verbose", "quiet"],
        help = "error, warn, info, debug, or trace",
        long_help = "Log at this level and above on stderr. Without it, serve logs at info and every other command at warn. RUST_LOG still wins."
    )]
    pub(crate) log_level: Option<LogLevel>,
    #[arg(
        long,
        global = true,
        value_enum,
        value_name = "WHEN",
        default_value_t = ColorWhen::Auto,
        help = "auto, always, or never (default: auto)",
        long_help = "When to color the output, also this help. auto follows NO_COLOR, then CLICOLOR_FORCE, then the terminal."
    )]
    pub(crate) color: ColorWhen,
    #[arg(
        short = 'h',
        long,
        global = true,
        action = ArgAction::Help,
        help = "Print this summary, or the full text with --help",
        long_help = "Print the full text, or a summary with -h."
    )]
    pub(crate) help: Option<bool>,
    #[arg(
        short = 'V',
        long,
        global = true,
        action = ArgAction::Version,
        help = "Print the version line"
    )]
    pub(crate) version: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub(crate) const fn directive(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

impl GlobalArgs {
    pub(crate) const fn default_filter(&self, is_server: bool) -> &'static str {
        match (self.log_level, self.verbose, self.quiet) {
            (Some(level), _, _) => level.directive(),
            (None, true, _) => "debug",
            (None, false, true) => "error",
            (None, false, false) if is_server => "info",
            (None, false, false) => "warn",
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    #[command(
        about = "Serve the tools to AI clients over stdio or HTTP",
        long_about = "Serve the MCP tools over stdio, or over Streamable HTTP with --http, which also serves the REST API."
    )]
    Serve(ServeArgs),
    #[command(
        about = "List the tools with their prices",
        long_about = "List every enabled tool with its price and purpose. --json adds the arguments, the REST route, and the input schema of each one."
    )]
    Tools(crate::tool::ToolsArgs),
    #[command(
        about = "Score search quality against a golden file",
        long_about = "Score search quality against a golden file of queries and expected results. Every case is a paid call that is written to the ledger like a tool command. The command refuses to start when the credits the cases plan pass --max-credits. It exits 1 when a threshold is missed, and with the code of the first failed case when a case failed."
    )]
    Eval(EvalArgs),
    #[command(
        about = "Check the settings, the key, the ledger, and the skill",
        long_about = "Check the settings, the API key and its balance, the ledger, the tokens, the agent skill, and the passage model, and name the fix for each problem. ownserp config show prints the value of every setting."
    )]
    Doctor(DoctorArgs),
    #[command(about = "Show the settings, or store the API key")]
    Config(ConfigArgs),
    #[command(about = "Verify, rotate, or remove the call ledger")]
    Audit(AuditArgs),
    #[command(
        about = "Manage the bearer tokens of serve --http",
        long_about = "Create, list, revoke, or remove the bearer tokens that serve --http accepts. The store keeps only a SHA-256 hash of each token, so create prints the token once and never again. A running server looks at the store on every request, so a new or revoked token takes effect at once."
    )]
    Token(TokenArgs),
    #[command(
        about = "Check for a newer release",
        long_about = "Check for a newer release and print the command that upgrades this install. It never upgrades itself."
    )]
    Update {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "Write a shell completion script to stdout")]
    Completions {
        #[arg(
            value_enum,
            value_name = "SHELL",
            help = "bash, elvish, fish, powershell, or zsh",
            long_help = "Shell to write the script for."
        )]
        shell: clap_complete::Shell,
    },
    #[command(about = "Write the manual page to stdout")]
    Man {
        #[arg(
            value_name = "COMMAND",
            help = "Command to write the page for",
            long_help = "Write the page of one command instead of the whole tool. Give a nested command as separate words, as in audit verify."
        )]
        command: Vec<String>,
    },
    #[command(about = "Print the agent skill, or install it for AI clients")]
    Skill(crate::skill::SkillArgs),
    #[command(about = "Write a CycloneDX bill of materials from Cargo.lock")]
    Sbom(crate::sbom::SbomArgs),
    #[command(
        about = "Print or write the server entry of an AI client",
        long_about = "Print the MCP server entry for a client, in that client's config format, or add it to the config file with --write."
    )]
    McpConfig(crate::mcp_config::McpConfigArgs),
    #[command(
        about = "Download or check the model that research uses",
        long_about = "Download or check the local passage model that research uses to pick passages."
    )]
    PassageModel(crate::passage_model::PassageModelArgs),
}

#[derive(Debug, Default, Args)]
#[command(next_help_heading = FILES)]
pub(crate) struct PathArgs {
    #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath, help = PROFILE_HELP)]
    pub(crate) profile: Option<PathBuf>,
    #[arg(long, value_name = "DIR", value_hint = ValueHint::DirPath, help = LEDGER_DIR_HELP)]
    pub(crate) ledger_dir: Option<PathBuf>,
}

impl PathArgs {
    pub(crate) fn into_overrides(self) -> Overrides {
        let mut overrides = Overrides::default();
        overrides.profile = self.profile;
        overrides.ledger_dir = self.ledger_dir;
        overrides
    }
}

fn parse_rate(raw: &str) -> Result<f64, String> {
    let rate: f64 = raw.parse().map_err(|_| format!("{raw} is not a number"))?;
    if (0.0..=1.0).contains(&rate) {
        Ok(rate)
    } else {
        Err(format!("{raw} is outside 0 to 1"))
    }
}

const THRESHOLDS: &str = "Thresholds";

#[derive(Debug, Args)]
pub(crate) struct EvalArgs {
    #[arg(
        long = "file",
        value_name = "PATH",
        value_hint = ValueHint::FilePath,
        help_heading = "Cases and money",
        help = "Golden file: a JSON array of cases",
        long_help = "Golden file: a JSON array of cases, each with a query and expectUrls or expectHosts."
    )]
    pub(crate) file: PathBuf,
    #[arg(
        long = "max-credits",
        value_name = "CREDITS",
        help_heading = "Cases and money",
        help = "Refuse to start above this many credits",
        long_help = "Refuse to start when the cases plan to spend more than this many credits."
    )]
    pub(crate) max_credits: u64,
    #[arg(
        long = "min-hit-rate",
        value_name = "RATE",
        value_parser = parse_rate,
        help_heading = THRESHOLDS,
        help = "Lowest hit rate, from 0 to 1",
        long_help = "Exit 1 when the hit rate is below this, from 0 to 1."
    )]
    pub(crate) min_hit_rate: Option<f64>,
    #[arg(
        long = "min-recall",
        value_name = "RATE",
        value_parser = parse_rate,
        help_heading = THRESHOLDS,
        help = "Lowest mean recall, from 0 to 1",
        long_help = "Exit 1 when the mean recall is below this, from 0 to 1."
    )]
    pub(crate) min_recall: Option<f64>,
    #[arg(
        long = "min-reciprocal-rank",
        value_name = "RATE",
        value_parser = parse_rate,
        help_heading = THRESHOLDS,
        help = "Lowest mean reciprocal rank",
        long_help = "Exit 1 when the mean reciprocal rank is below this, from 0 to 1."
    )]
    pub(crate) min_reciprocal_rank: Option<f64>,
    #[arg(
        long = "min-freshness",
        value_name = "RATE",
        value_parser = parse_rate,
        help_heading = THRESHOLDS,
        help = "Lowest share of fresh results",
        long_help = "Exit 1 when the mean share of dated results within maxAgeDays is below this, from 0 to 1."
    )]
    pub(crate) min_freshness: Option<f64>,
    #[arg(
        long = "max-p95-ms",
        value_name = "MS",
        help_heading = THRESHOLDS,
        help = "Highest 95th percentile latency",
        long_help = "Exit 1 when the 95th percentile call latency passes this many milliseconds."
    )]
    pub(crate) max_p95_ms: Option<u64>,
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
    pub(crate) json: bool,
}

impl EvalArgs {
    pub(crate) fn thresholds(&self) -> EvalThresholds {
        let mut thresholds = EvalThresholds::default();
        thresholds.min_hit_rate = self.min_hit_rate;
        thresholds.min_recall = self.min_recall;
        thresholds.min_reciprocal_rank = self.min_reciprocal_rank;
        thresholds.min_freshness = self.min_freshness;
        thresholds.max_p95_ms = self.max_p95_ms;
        thresholds
    }
}

const TRANSPORT: &str = "Transport";
const ACCESS: &str = "Access";
const TOOLS_AND_MONEY: &str = "Tools and money";

#[derive(Debug, Args)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct ServeArgs {
    #[arg(
        long,
        help_heading = TRANSPORT,
        help = "Serve Streamable HTTP instead of stdio",
        long_help = "Serve Streamable HTTP and the REST API instead of stdio.",
        conflicts_with = "no_http"
    )]
    pub(crate) http: bool,
    #[arg(
        long = "no-http",
        help_heading = TRANSPORT,
        help = "Serve over stdio",
        long_help = "Serve over stdio even when the profile sets http = true."
    )]
    pub(crate) no_http: bool,
    #[arg(
        long,
        value_name = "ADDR",
        help_heading = TRANSPORT,
        help = "Address to bind, such as 127.0.0.1:8777",
        long_help = "Address to bind with --http, such as 127.0.0.1:8777, which is the default."
    )]
    pub(crate) bind: Option<String>,
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(
        long,
        ignore_case = true,
        value_name = "PACK",
        value_parser = PossibleValuesParser::new(PACK_NAMES).try_map(|name: String| parse_pack(&name)),
        help_heading = TOOLS_AND_MONEY,
        help = "Credit pack for the dollar figures"
    )]
    pub(crate) pack: Option<PackTier>,
    #[arg(
        long = "cache-ttl",
        value_name = "SECONDS",
        help_heading = TOOLS_AND_MONEY,
        help = "Keep answers in memory this long",
        long_help = "Seconds to keep an answer in memory, 21600 (6 hours) when not given. A repeat within that time costs 0 credits. 0 turns the cache off."
    )]
    pub(crate) cache_ttl_secs: Option<u64>,
    #[arg(
        long,
        help_heading = TOOLS_AND_MONEY,
        help = "Turn the batch tool on",
        long_help = "Turn the batch tool on, which is the default, even when the profile turns it off.",
        conflicts_with = "no_batch"
    )]
    pub(crate) enable_batch: bool,
    #[arg(
        long = "no-batch",
        help_heading = TOOLS_AND_MONEY,
        help = "Turn the batch tool off",
        long_help = "Turn the batch tool off, which is on by default."
    )]
    pub(crate) no_batch: bool,
    #[arg(
        long = "bearer-token-file",
        value_name = "PATH",
        value_hint = ValueHint::FilePath,
        help_heading = ACCESS,
        help = BEARER_FILE_HELP,
        long_help = "Owner-only file of name:token bearer tokens, one per line or comma separated. It ranks above OWNSERP_BEARER_TOKENS."
    )]
    pub(crate) bearer_token_file: Option<PathBuf>,
    #[arg(
        long = "token-store",
        value_name = "PATH",
        value_hint = ValueHint::FilePath,
        help_heading = ACCESS,
        help = TOKEN_STORE_HELP,
        long_help = TOKEN_STORE_LONG_HELP
    )]
    pub(crate) token_store: Option<PathBuf>,
    #[arg(
        long = "allowed-tools",
        value_name = "TOOLS",
        value_delimiter = ',',
        help_heading = TOOLS_AND_MONEY,
        help = "Serve only these, such as search,usage",
        long_help = "Serve only these tools, as a comma-separated list such as search,usage. The allowed_tools profile key sets the same."
    )]
    pub(crate) allowed_tools: Vec<String>,
    #[arg(skip)]
    pub(crate) unknown_words: UnknownWords,
}

const fn flag_pair_choice(is_enabled: bool, is_disabled: bool) -> Option<bool> {
    if is_enabled {
        Some(true)
    } else if is_disabled {
        Some(false)
    } else {
        None
    }
}

impl ServeArgs {
    pub(crate) fn into_overrides(self) -> Overrides {
        let mut overrides = self.paths.into_overrides();
        overrides.http = flag_pair_choice(self.http, self.no_http);
        overrides.bind = self.bind;
        overrides.pack = self.pack;
        overrides.cache_ttl_secs = self.cache_ttl_secs;
        overrides.enable_batch = flag_pair_choice(self.enable_batch, self.no_batch);
        overrides.bearer_token_file = self.bearer_token_file;
        overrides.token_store = self.token_store;
        overrides.allowed_tools = (!self.allowed_tools.is_empty()).then_some(self.allowed_tools);
        overrides
    }
}

const SERVER_CHECK: &str = "Server to check";

#[derive(Debug, Args)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct DoctorArgs {
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
    pub(crate) json: bool,
    #[arg(
        long,
        help_heading = SERVER_CHECK,
        help = "Check the settings as serve --http would",
        long_help = "Check the settings as serve --http would, and list what would stop it."
    )]
    pub(crate) http: bool,
    #[arg(
        long,
        value_name = "ADDR",
        help_heading = SERVER_CHECK,
        help = "Address to check; implies --http",
        long_help = "Address to check, as serve --bind. It implies --http."
    )]
    pub(crate) bind: Option<String>,
    #[arg(
        long = "bearer-token-file",
        value_name = "PATH",
        value_hint = ValueHint::FilePath,
        help_heading = SERVER_CHECK,
        help = BEARER_FILE_HELP,
        long_help = "Bearer token file to check, as serve --bearer-token-file."
    )]
    pub(crate) bearer_token_file: Option<PathBuf>,
    #[arg(
        long = "token-store",
        value_name = "PATH",
        value_hint = ValueHint::FilePath,
        help_heading = SERVER_CHECK,
        help = TOKEN_STORE_HELP,
        long_help = TOKEN_STORE_LONG_HELP
    )]
    pub(crate) token_store: Option<PathBuf>,
}

impl DoctorArgs {
    pub(crate) fn into_overrides(self) -> Overrides {
        let mut overrides = self.paths.into_overrides();
        overrides.http = (self.http || self.bind.is_some()).then_some(true);
        overrides.bind = self.bind;
        overrides.bearer_token_file = self.bearer_token_file;
        overrides.token_store = self.token_store;
        overrides
    }
}

#[derive(Debug, Args)]
pub(crate) struct ConfigArgs {
    #[command(subcommand)]
    pub(crate) action: ConfigAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigAction {
    #[command(
        about = "Store the API key in the OS keychain",
        long_about = "Store the API key in the OS keychain. On a terminal it asks for the key and does not show it. Otherwise it reads the key from stdin."
    )]
    SetApiKey {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Show every setting and where it comes from",
        long_about = "Show every resolved setting and where it comes from, with the API key masked. ownserp doctor also checks them and probes the API."
    )]
    Show(ConfigShowArgs),
    #[command(about = "Delete the API key from the OS keychain")]
    DeleteApiKey {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct ConfigShowArgs {
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
    pub(crate) json: bool,
}

impl ConfigShowArgs {
    pub(crate) fn into_overrides(self) -> Overrides {
        self.paths.into_overrides()
    }
}

#[derive(Debug, Args)]
pub(crate) struct AuditArgs {
    #[command(subcommand)]
    pub(crate) action: AuditAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AuditAction {
    #[command(
        about = "Check the hash chain and the reservations",
        long_about = "Recompute the ledger hash chain, check the reservation file, and name the fix for any break."
    )]
    Verify {
        #[arg(
            long,
            value_name = "PATH",
            help_heading = FILES,
            help = LEDGER_FILE_HELP,
            long_help = LEDGER_FILE_LONG_HELP
        )]
        ledger_file: Option<PathBuf>,
        #[command(flatten)]
        paths: PathArgs,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Archive the ledger and start a fresh one",
        long_about = "Verify the chain, archive the ledger, and start a fresh chain on the next write. A running server on Linux or macOS picks up the fresh chain on its next write; on Windows, restart it. Credits are counted per ledger chain, so a fresh chain starts the count again at zero."
    )]
    Rotate {
        #[arg(
            long,
            value_name = "PATH",
            help_heading = FILES,
            help = LEDGER_FILE_HELP,
            long_help = LEDGER_FILE_LONG_HELP
        )]
        ledger_file: Option<PathBuf>,
        #[command(flatten)]
        paths: PathArgs,
        #[arg(
            long = "archive-damaged",
            help_heading = "Safety",
            help = "Archive a ledger with a broken chain",
            long_help = "Archive a ledger whose chain is broken, counting the rows up to the last good one, so a fresh chain can start."
        )]
        archive_damaged: bool,
        #[arg(
            long = "dry-run",
            help_heading = "Safety",
            help = "Show what would happen, change nothing"
        )]
        dry_run: bool,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Remove the ledger and its archives",
        long_about = "Remove the local ledger, its archives, and the arguments key. Without --yes it lists what it would remove and exits 2."
    )]
    Remove {
        #[command(flatten)]
        paths: PathArgs,
        #[arg(long, help_heading = "Safety", help = YES_HELP)]
        yes: bool,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Delete the file of held credits",
        long_about = "Delete calls.reservations.jsonl and its .tmp file under the ledger lock, so a folder or a link in the way of it is gone and other processes see the credits of running calls again. Without --yes it lists what it would remove and exits 2. Each running ownserp process that holds credits writes its claim again at its next heartbeat, within 60 seconds."
    )]
    ClearReservations {
        #[arg(
            long,
            value_name = "PATH",
            help_heading = FILES,
            help = LEDGER_FILE_HELP,
            long_help = LEDGER_FILE_LONG_HELP
        )]
        ledger_file: Option<PathBuf>,
        #[command(flatten)]
        paths: PathArgs,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
        #[arg(long, help_heading = "Safety", help = YES_HELP)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct TokenArgs {
    #[command(subcommand)]
    pub(crate) action: TokenAction,
}

#[derive(Debug, Default, Args)]
#[command(next_help_heading = FILES)]
pub(crate) struct StoreArgs {
    #[arg(long, value_name = "PATH", value_hint = ValueHint::FilePath, help = PROFILE_HELP)]
    pub(crate) profile: Option<PathBuf>,
    #[arg(
        long = "token-store",
        value_name = "PATH",
        value_hint = ValueHint::FilePath,
        help = TOKEN_STORE_HELP,
        long_help = TOKEN_STORE_LONG_HELP
    )]
    pub(crate) token_store: Option<PathBuf>,
}

impl StoreArgs {
    pub(crate) fn into_overrides(self) -> Overrides {
        let mut overrides = Overrides::default();
        overrides.profile = self.profile;
        overrides.token_store = self.token_store;
        overrides
    }
}

const TOKEN_ARGUMENT_HELP: &str = "Token id or name, such as 1a2b3c4d";

#[derive(Debug, Subcommand)]
pub(crate) enum TokenAction {
    #[command(
        about = "Create a token and print it once",
        long_about = "Create a token of the form ownserp_<id>_<secret>, print it once on stdout, and store only its SHA-256 hash. The name must be 1 to 32 characters of a-z, 0-9, _ and -, and no other store token, OWNSERP_BEARER_TOKENS entry, or bearer token file entry may use it."
    )]
    Create {
        #[arg(
            value_name = "NAME",
            help = "Name of the caller, such as ci",
            long_help = "Name the server reports for this caller in /metrics and the logs."
        )]
        name: String,
        #[arg(
            long = "expires-in-days",
            value_name = "DAYS",
            value_parser = clap::value_parser!(u32).range(1..=i64::from(ownserp_core::MAX_EXPIRY_DAYS)),
            help_heading = "Token",
            help = "Let it expire after 1 to 3650 days",
            long_help = "Let the token expire after this many days, from 1 to 3650. Without it the token never expires."
        )]
        expires_in_days: Option<u32>,
        #[arg(
            long = "bearer-token-file",
            value_name = "PATH",
            value_hint = ValueHint::FilePath,
            help_heading = FILES,
            help = BEARER_FILE_HELP,
            long_help = "Bearer token file of the server, as serve --bearer-token-file, so the new name cannot repeat one in it."
        )]
        bearer_token_file: Option<PathBuf>,
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "List the tokens and their status",
        long_about = "List the stored tokens with their status. The token and its hash are never shown."
    )]
    List {
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Refuse a token from now on",
        long_about = "Revoke a token by id or name. A running server refuses it on its next request."
    )]
    Revoke {
        #[arg(value_name = "ID_OR_NAME", help = TOKEN_ARGUMENT_HELP)]
        token: String,
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Delete a token from the store",
        long_about = "Delete a token from the store. Without --yes it shows what it would remove and exits 2."
    )]
    Remove {
        #[arg(value_name = "ID_OR_NAME", help = TOKEN_ARGUMENT_HELP)]
        token: String,
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help_heading = "Safety", help = YES_HELP)]
        yes: bool,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
}

const PACK_NAMES: [&str; 5] = ["starter", "standard", "scale", "ultimate", "custom"];

fn parse_pack(raw: &str) -> Result<PackTier, String> {
    ownserp_core::parse_pack_name(raw).ok_or_else(|| {
        format!(
            "unknown pack {}; use starter, standard, scale, ultimate, or custom",
            raw.to_ascii_lowercase()
        )
    })
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    fn paths() -> PathArgs {
        PathArgs {
            profile: Some(PathBuf::from("/tmp/profile.toml")),
            ledger_dir: Some(PathBuf::from("/tmp/ledger")),
        }
    }

    fn parse_error(arguments: &[&str]) -> clap::Error {
        Cli::try_parse_from(arguments.iter().copied()).expect_err("refused")
    }

    fn global(arguments: &[&str]) -> GlobalArgs {
        Cli::try_parse_from(arguments.iter().copied())
            .expect("parses")
            .global_args
    }

    #[test]
    fn pack_names_parse_and_unknown_names_fail() {
        assert_eq!(parse_pack("starter").expect("starter"), PackTier::Starter);
        assert_eq!(
            parse_pack("ULTIMATE").expect("case folding"),
            PackTier::Ultimate
        );
        let message = parse_pack("Enterprise").expect_err("unknown");
        assert!(message.contains("unknown pack enterprise"), "{message}");
        assert!(message.contains("starter, standard"), "{message}");
    }

    #[test]
    fn the_pack_flag_lists_its_choices_and_folds_case() {
        let mut root = command(Some(80)).expect("command");
        let help = root
            .find_subcommand_mut("serve")
            .expect("serve")
            .render_long_help()
            .to_string();
        for name in PACK_NAMES {
            assert!(help.contains(name), "{name} is missing: {help}");
        }
        assert!(help.contains("--cache-ttl <SECONDS>"), "{help}");
        let parsed =
            Cli::try_parse_from(["ownserp", "serve", "--pack", "ULTIMATE"]).expect("parse");
        match parsed.command {
            Command::Serve(args) => assert_eq!(args.pack, Some(PackTier::Ultimate)),
            _ => panic!("parsed the wrong command"),
        }
        let parsed = Cli::try_parse_from(["ownserp", "serve", "--allowed-tools", "search,usage"])
            .expect("parse");
        match parsed.command {
            Command::Serve(args) => assert_eq!(
                args.into_overrides().allowed_tools,
                Some(vec!["search".to_owned(), "usage".to_owned()])
            ),
            _ => panic!("parsed the wrong command"),
        }
        let error = parse_error(&["ownserp", "serve", "--pack", "gold"]);
        assert_eq!(error.kind(), ErrorKind::InvalidValue);
        assert!(error.to_string().contains("gold"), "{error}");
    }

    #[test]
    fn the_root_help_names_every_transport() {
        let mut command = command(None).expect("command");
        let long = command.render_long_help().to_string();
        for transport in ["stdio", "Streamable HTTP", "REST API"] {
            assert!(long.contains(transport), "{transport}: {long}");
        }
    }

    #[test]
    fn doctor_flags_become_overrides() {
        let args = DoctorArgs {
            paths: paths(),
            ..DoctorArgs::default()
        };
        let overrides = args.into_overrides();
        assert_eq!(overrides.profile, Some(PathBuf::from("/tmp/profile.toml")));
        assert_eq!(overrides.ledger_dir, Some(PathBuf::from("/tmp/ledger")));
        assert_eq!(overrides.http, None);
    }

    #[test]
    fn a_doctor_bind_previews_the_http_transport() {
        let overrides = DoctorArgs {
            bind: Some("0.0.0.0:8777".to_owned()),
            ..DoctorArgs::default()
        }
        .into_overrides();
        assert_eq!(overrides.http, Some(true));
        assert_eq!(overrides.bind.as_deref(), Some("0.0.0.0:8777"));
        let overrides = DoctorArgs {
            http: true,
            token_store: Some(PathBuf::from("/tmp/tokens.json")),
            ..DoctorArgs::default()
        }
        .into_overrides();
        assert_eq!(overrides.http, Some(true));
        assert_eq!(
            overrides.token_store,
            Some(PathBuf::from("/tmp/tokens.json"))
        );
    }

    #[test]
    fn serve_flags_become_overrides_only_when_set() {
        let overrides = ServeArgs::default().into_overrides();
        assert_eq!(overrides.http, None);
        assert_eq!(overrides.enable_batch, None);
        assert_eq!(overrides.token_store, None);
        assert_eq!(overrides.bearer_token_file, None);
        assert_eq!(overrides.profile, None);
        assert_eq!(overrides.allowed_tools, None);
        let overrides = ServeArgs {
            paths: paths(),
            ..ServeArgs::default()
        }
        .into_overrides();
        assert_eq!(overrides.profile, Some(PathBuf::from("/tmp/profile.toml")));
        assert_eq!(overrides.ledger_dir, Some(PathBuf::from("/tmp/ledger")));
    }

    #[test]
    fn the_token_flags_become_overrides() {
        let overrides = ServeArgs {
            bearer_token_file: Some(PathBuf::from("/tmp/tokens")),
            token_store: Some(PathBuf::from("/tmp/tokens.json")),
            ..ServeArgs::default()
        }
        .into_overrides();
        assert_eq!(
            overrides.bearer_token_file,
            Some(PathBuf::from("/tmp/tokens"))
        );
        assert_eq!(
            overrides.token_store,
            Some(PathBuf::from("/tmp/tokens.json"))
        );
        let error = parse_error(&["ownserp", "serve", "--require-token"]);
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn the_negative_flags_turn_a_profile_setting_off() {
        let overrides = ServeArgs {
            no_http: true,
            no_batch: true,
            ..ServeArgs::default()
        }
        .into_overrides();
        assert_eq!(overrides.http, Some(false));
        assert_eq!(overrides.enable_batch, Some(false));
    }

    #[test]
    fn config_show_flags_become_overrides() {
        let args = ConfigShowArgs {
            paths: paths(),
            json: false,
        };
        let overrides = args.into_overrides();
        assert_eq!(overrides.profile, Some(PathBuf::from("/tmp/profile.toml")));
        assert_eq!(overrides.ledger_dir, Some(PathBuf::from("/tmp/ledger")));
    }

    #[test]
    fn the_log_flags_choose_the_default_filter() {
        for (words, expected) in [
            (&["ownserp", "doctor"][..], "warn"),
            (&["ownserp", "-v", "doctor"], "debug"),
            (&["ownserp", "doctor", "--verbose"], "debug"),
            (&["ownserp", "doctor", "-q"], "error"),
            (&["ownserp", "--log-level", "trace", "doctor"], "trace"),
        ] {
            assert_eq!(global(words).default_filter(false), expected, "{words:?}");
        }
        assert_eq!(global(&["ownserp", "serve"]).default_filter(true), "info");
        let chosen = global(&["ownserp", "serve", "--log-level", "warn"]);
        assert_eq!(chosen.default_filter(true), "warn");
        let serve = Cli::try_parse_from(["ownserp", "serve"]).expect("parses");
        assert!(Invocation::Builtin(serve).is_server());
        let doctor = Cli::try_parse_from(["ownserp", "doctor"]).expect("parses");
        assert!(!Invocation::Builtin(doctor).is_server());
    }

    #[test]
    fn the_log_flags_conflict_with_each_other() {
        for arguments in [
            ["ownserp", "-v", "-q", "doctor"],
            ["ownserp", "-v", "--log-level=info", "doctor"],
            ["ownserp", "-q", "--log-level=info", "doctor"],
        ] {
            let error = parse_error(&arguments);
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{arguments:?}");
        }
    }

    #[test]
    fn the_rotate_help_names_the_next_write_and_the_credit_count() {
        let command = Cli::command();
        let rotate = command
            .find_subcommand("audit")
            .and_then(|audit| audit.find_subcommand("rotate"))
            .expect("rotate");
        let about = rotate.get_long_about().expect("about").to_string();
        assert!(about.contains("next write"), "{about}");
        assert!(about.contains("count again at zero"), "{about}");
    }

    #[test]
    fn the_command_tree_is_internally_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn the_tree_with_tool_commands_is_internally_consistent() {
        command(None).expect("command").debug_assert();
    }

    #[test]
    fn a_shared_flag_shows_one_value_name_on_every_command() {
        fn walk(command: &clap::Command, seen: &mut Vec<(String, String)>) {
            for arg in command.get_arguments() {
                if let (Some(long), Some(names)) = (arg.get_long(), arg.get_value_names()) {
                    let names: Vec<String> = names.iter().map(ToString::to_string).collect();
                    seen.push((long.to_owned(), names.join(" ")));
                }
            }
            for subcommand in command.get_subcommands() {
                walk(subcommand, seen);
            }
        }
        let mut seen = Vec::new();
        walk(&command(None).expect("command"), &mut seen);
        for (flag, expected) in [
            ("profile", "PATH"),
            ("ledger-dir", "DIR"),
            ("ledger-file", "PATH"),
            ("token-store", "PATH"),
            ("bearer-token-file", "PATH"),
        ] {
            let found: Vec<&String> = seen
                .iter()
                .filter(|(long, _)| long == flag)
                .map(|(_, name)| name)
                .collect();
            assert!(!found.is_empty(), "--{flag} is missing");
            assert!(
                found.iter().all(|name| *name == expected),
                "--{flag}: {found:?}"
            );
        }
    }

    #[test]
    fn the_path_flags_parse_on_every_command_that_takes_them() {
        let words = [
            "--profile",
            "/tmp/profile.toml",
            "--ledger-dir",
            "/tmp/ledger",
        ];
        let parse = |command: &[&str]| {
            Cli::try_parse_from(["ownserp"].iter().chain(command).chain(&words).copied())
                .expect("parse")
                .command
        };
        let expected = |paths: &PathArgs| {
            assert_eq!(paths.profile, Some(PathBuf::from("/tmp/profile.toml")));
            assert_eq!(paths.ledger_dir, Some(PathBuf::from("/tmp/ledger")));
        };
        match parse(&["serve"]) {
            Command::Serve(args) => expected(&args.paths),
            other => panic!("parsed {other:?}"),
        }
        match parse(&["doctor"]) {
            Command::Doctor(args) => expected(&args.paths),
            other => panic!("parsed {other:?}"),
        }
        match parse(&["config", "show"]) {
            Command::Config(ConfigArgs {
                action: ConfigAction::Show(args),
            }) => expected(&args.paths),
            other => panic!("parsed {other:?}"),
        }
        for action in ["verify", "rotate", "remove", "clear-reservations"] {
            match parse(&["audit", action]) {
                Command::Audit(AuditArgs {
                    action:
                        AuditAction::Verify { paths, .. }
                        | AuditAction::Rotate { paths, .. }
                        | AuditAction::Remove { paths, .. }
                        | AuditAction::ClearReservations { paths, .. },
                }) => expected(&paths),
                other => panic!("parsed {other:?}"),
            }
        }
    }

    #[test]
    fn the_audit_ledger_file_flag_is_named_ledger_file() {
        let parsed = Cli::try_parse_from([
            "ownserp",
            "audit",
            "verify",
            "--ledger-file",
            "/tmp/calls.jsonl",
        ])
        .expect("parse");
        match parsed.command {
            Command::Audit(AuditArgs {
                action: AuditAction::Verify { ledger_file, .. },
            }) => assert_eq!(ledger_file, Some(PathBuf::from("/tmp/calls.jsonl"))),
            other => panic!("parsed {other:?}"),
        }
        let error = parse_error(&["ownserp", "audit", "verify", "--file", "/tmp/calls.jsonl"]);
        assert_eq!(error.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn every_json_flag_shares_one_help_line() {
        let command = Cli::command();
        let mut found = 0;
        let mut pending = vec![&command];
        while let Some(current) = pending.pop() {
            for arg in current.get_arguments() {
                if arg.get_long() == Some("json") {
                    let help = arg.get_help().map(ToString::to_string);
                    assert_eq!(help.as_deref(), Some(JSON_HELP), "{}", current.get_name());
                    found += 1;
                }
            }
            pending.extend(current.get_subcommands());
        }
        assert_eq!(found, 22);
    }

    #[test]
    fn eval_takes_the_golden_file_the_credit_cap_and_the_thresholds() {
        let parsed = Cli::try_parse_from([
            "ownserp",
            "eval",
            "--file",
            "/tmp/golden.json",
            "--max-credits",
            "12",
            "--min-hit-rate",
            "0.8",
            "--min-recall",
            "1",
            "--max-p95-ms",
            "900",
            "--json",
        ])
        .expect("parse");
        match parsed.command {
            Command::Eval(args) => {
                assert_eq!(args.file, PathBuf::from("/tmp/golden.json"));
                assert_eq!(args.max_credits, 12);
                assert!(args.json);
                let thresholds = args.thresholds();
                assert_eq!(thresholds.min_hit_rate, Some(0.8));
                assert_eq!(thresholds.min_recall, Some(1.0));
                assert_eq!(thresholds.min_reciprocal_rank, None);
                assert_eq!(thresholds.max_p95_ms, Some(900));
            }
            other => panic!("parsed {other:?}"),
        }
        let missing = parse_error(&["ownserp", "eval", "--file", "/tmp/golden.json"]);
        assert_eq!(missing.kind(), ErrorKind::MissingRequiredArgument);
        for rate in ["1.5", "-0.1", "NaN", "most"] {
            let flag = format!("--min-recall={rate}");
            let error = parse_error(&[
                "ownserp",
                "eval",
                "--file",
                "g.json",
                "--max-credits",
                "1",
                flag.as_str(),
            ]);
            assert_eq!(error.kind(), ErrorKind::ValueValidation, "{rate}");
        }
    }

    fn os_words(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_subcommand_word_skips_the_root_options() {
        let found = os_words(&["ownserp", "--log-level", "warn", "-v", "search", "rust"]);
        assert_eq!(subcommand_word(&found), Some("search"));
        let found = os_words(&["ownserp", "--log-level=warn", "usage", "--num", "1"]);
        assert_eq!(subcommand_word(&found), Some("usage"));
        assert_eq!(subcommand_word(&os_words(&["ownserp", "-q"])), None);
        let found = os_words(&["ownserp", "--color", "never", "search", "--bad"]);
        assert_eq!(subcommand_word(&found), Some("search"));
    }

    #[test]
    fn only_a_tool_command_error_becomes_a_json_refusal() {
        let refused = |arguments: &[&str]| {
            let words = os_words(arguments);
            let error = command(None)
                .expect("command")
                .try_get_matches_from(&words)
                .expect_err("refused");
            (is_tool_refusal(&error, &words), clap_message(&error))
        };
        let (is_tool, message) = refused(&["ownserp", "search", "rust", "--num", "many"]);
        assert!(is_tool);
        assert!(message.starts_with("invalid value 'many'"), "{message}");
        assert!(!message.contains('\n'), "{message}");
        let (is_tool, missing) = refused(&["ownserp", "search"]);
        assert!(is_tool);
        assert!(missing.contains("<QUERY>"), "{missing}");
        assert!(refused(&["ownserp", "search", "--bogus", "x"]).0);
        assert!(!refused(&["ownserp", "serve", "--bogus"]).0);
        assert!(!refused(&["ownserp", "search", "--help"]).0);
    }

    #[test]
    fn a_json_flag_counts_only_before_the_end_of_the_options() {
        assert!(asks_for_json(&os_words(&["ownserp", "search", "--json"])));
        assert!(!asks_for_json(&os_words(&["ownserp", "search", "x"])));
        let words = os_words(&["ownserp", "search", "--", "--json"]);
        assert!(!asks_for_json(&words));
    }

    #[test]
    fn a_command_line_mistake_becomes_the_shared_error_shape() {
        let problem = |words: &[&str]| {
            let error = command(None)
                .expect("command")
                .try_get_matches_from(std::iter::once("ownserp").chain(words.iter().copied()))
                .expect_err("the words are refused");
            usage_problem(&error)
        };
        let unknown = problem(&["serve", "--htpp"]);
        assert_eq!(unknown.what, "unexpected argument '--htpp' found");
        assert!(unknown.fix.contains("--http"), "{}", unknown.fix);
        assert_eq!(unknown.commands, ["ownserp serve --help"]);
        assert_eq!(unknown.code, "ownserp.bad_request");
        let value = problem(&["search", "rust", "--fields", "huge"]);
        assert!(
            value.fix.contains("minimal, standard, full"),
            "{}",
            value.fix
        );
    }

    fn pages(width: usize, is_long: bool) -> Vec<(String, String)> {
        fn collect(
            command: &mut clap::Command,
            prefix: &str,
            is_long: bool,
            pages: &mut Vec<(String, String)>,
        ) {
            if command.get_name() == "help" {
                return;
            }
            let name = format!("{prefix} {}", command.get_name()).trim().to_owned();
            let help = if is_long {
                command.render_long_help()
            } else {
                command.render_help()
            };
            pages.push((name.clone(), help.to_string()));
            for subcommand in command.get_subcommands_mut() {
                collect(subcommand, &name, is_long, pages);
            }
        }
        let mut root = command(Some(width)).expect("command").version("0.0.0");
        root.build();
        let mut pages = Vec::new();
        collect(&mut root, "", is_long, &mut pages);
        pages
    }

    #[test]
    fn the_short_help_holds_one_line_per_option_at_80_columns() {
        for (name, help) in pages(80, false) {
            for line in help.lines() {
                let is_example = line.starts_with("  ownserp ");
                assert!(is_example || line.chars().count() <= 80, "{name}: {line}");
            }
            assert!(!help.contains("\n          "), "{name} wraps an option");
            assert!(!help.contains("Exit codes:"), "{name}");
            let global = help.find("Global options:").expect("the global options");
            assert!(help.find("Examples:") < Some(global), "{name}");
            assert!(help.contains("Examples:"), "{name}");
        }
    }

    #[test]
    fn the_long_help_names_every_exit_code_on_its_own_line() {
        for (name, help) in pages(80, true) {
            for (code, _) in crate::guide::EXIT_STATUS {
                assert!(
                    help.lines()
                        .any(|line| line.trim_start().starts_with(&format!("{code} "))),
                    "{name} lacks exit code {code}"
                );
            }
        }
    }

    #[test]
    fn the_help_pages_are_pinned() {
        for (label, is_long) in [("short", false), ("long", true)] {
            let shown: Vec<String> = pages(80, is_long)
                .iter()
                .filter(|(name, _)| {
                    is_long
                        || [
                            "ownserp",
                            "ownserp serve",
                            "ownserp search",
                            "ownserp research",
                        ]
                        .contains(&name.as_str())
                })
                .filter(|(name, _)| !is_long || name == "ownserp search")
                .map(|(name, help)| format!("===== {name} =====\n{help}"))
                .collect();
            insta::assert_snapshot!(format!("help-{label}"), shown.join("\n"));
        }
    }

    #[test]
    fn clear_reservations_takes_the_ledger_file_json_and_yes() {
        let parsed = Cli::try_parse_from([
            "ownserp",
            "audit",
            "clear-reservations",
            "--ledger-file",
            "/tmp/calls.jsonl",
            "--json",
            "--yes",
        ])
        .expect("parse");
        match parsed.command {
            Command::Audit(AuditArgs {
                action:
                    AuditAction::ClearReservations {
                        ledger_file,
                        json,
                        yes,
                        ..
                    },
            }) => {
                assert_eq!(ledger_file, Some(PathBuf::from("/tmp/calls.jsonl")));
                assert!(json && yes);
            }
            other => panic!("parsed {other:?}"),
        }
    }
}

#[cfg(test)]
mod token_tests {
    use clap::error::ErrorKind;

    use super::*;

    fn token_action(arguments: &[&str]) -> TokenAction {
        match Cli::try_parse_from(arguments.iter().copied())
            .expect("parse")
            .command
        {
            Command::Token(args) => args.action,
            other => panic!("parsed {other:?}"),
        }
    }

    #[test]
    fn the_token_commands_parse_their_flags() {
        match token_action(&[
            "ownserp",
            "token",
            "create",
            "ci",
            "--expires-in-days",
            "30",
            "--token-store",
            "/tmp/tokens.json",
            "--bearer-token-file",
            "/tmp/static-tokens",
            "--json",
        ]) {
            TokenAction::Create {
                name,
                expires_in_days,
                bearer_token_file,
                store,
                json,
            } => {
                assert_eq!(bearer_token_file, Some(PathBuf::from("/tmp/static-tokens")));
                assert_eq!(name, "ci");
                assert_eq!(expires_in_days, Some(30));
                assert_eq!(store.token_store, Some(PathBuf::from("/tmp/tokens.json")));
                assert!(json);
            }
            other => panic!("parsed {other:?}"),
        }
        match token_action(&["ownserp", "token", "remove", "1a2b3c4d", "--yes"]) {
            TokenAction::Remove { token, yes, .. } => {
                assert_eq!(token, "1a2b3c4d");
                assert!(yes);
            }
            other => panic!("parsed {other:?}"),
        }
        assert!(matches!(
            token_action(&["ownserp", "token", "list", "--profile", "/tmp/p.toml"]),
            TokenAction::List { .. }
        ));
        assert!(matches!(
            token_action(&["ownserp", "token", "revoke", "ci"]),
            TokenAction::Revoke { .. }
        ));
    }

    #[test]
    fn only_token_create_takes_a_bearer_token_file() {
        for words in [&["list"][..], &["revoke", "ci"][..], &["remove", "ci"][..]] {
            let error = Cli::try_parse_from(
                ["ownserp", "token"]
                    .iter()
                    .chain(words)
                    .chain(&["--bearer-token-file", "/tmp/static-tokens"])
                    .copied(),
            )
            .expect_err("refused");
            assert_eq!(error.kind(), ErrorKind::UnknownArgument, "{words:?}");
        }
    }

    #[test]
    fn an_expiry_outside_one_to_3650_days_is_a_usage_error() {
        for days in ["0", "3651", "soon"] {
            let error = Cli::try_parse_from([
                "ownserp",
                "token",
                "create",
                "ci",
                "--expires-in-days",
                days,
            ])
            .expect_err("refused");
            assert_eq!(error.exit_code(), 2, "{days}");
            assert!(
                matches!(
                    error.kind(),
                    ErrorKind::ValueValidation | ErrorKind::InvalidValue
                ),
                "{days}: {:?}",
                error.kind()
            );
        }
    }
}
