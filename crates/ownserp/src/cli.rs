use std::ffi::OsString;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::{ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use ownserp_core::{EvalThresholds, Overrides, PackTier};

pub(crate) const PROFILE_HELP: &str = "Path to a TOML profile file";
pub(crate) const LEDGER_DIR_HELP: &str = "Directory that holds the call ledger";
pub(crate) const JSON_HELP: &str = "Print one JSON document instead of text";
const LEDGER_FILE_HELP: &str = "Ledger file, defaulting to calls.jsonl in the ledger directory";
const YES_HELP: &str = "Confirm the removal; without this flag nothing is removed";
const TOKEN_STORE_HELP: &str = "Token store file, defaulting to tokens.json in the config directory; OWNSERP_TOKEN_STORE and the token_store profile key set the same";

#[derive(Debug, Parser)]
#[command(
    name = "ownserp",
    display_name = "OwnSERP",
    version,
    propagate_version = true,
    about = "OwnSERP, an MCP server and REST API for the Serper.dev search API",
    long_about = "OwnSERP exposes the Serper.dev search endpoints as MCP tools over stdio or Streamable HTTP, and as a REST API on the same HTTP server, with per-call credit accounting. Every MCP tool also runs as a command, listed first below, for example ownserp search \"rust async\"; run ownserp <tool> --help for its flags."
)]
pub(crate) struct Cli {
    #[command(flatten, next_help_heading = "Global options")]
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
}

pub(crate) fn command() -> anyhow::Result<clap::Command> {
    let mut command = Cli::command();
    let builtin_names: Vec<String> = command
        .get_subcommands()
        .map(|subcommand| subcommand.get_name().to_owned())
        .collect();
    for (position, name) in builtin_names.iter().enumerate() {
        command =
            command.mut_subcommand(name, |subcommand| subcommand.display_order(100 + position));
    }
    for (position, entry) in crate::tool::catalog()?.iter().enumerate() {
        command = command.subcommand(crate::tool::tool_command(entry).display_order(position));
    }
    Ok(command)
}

fn subcommand_word(words: &[OsString]) -> Option<&str> {
    let mut rest = words.iter().skip(1);
    while let Some(word) = rest.next() {
        let word = word.to_str()?;
        if word == "--log-level" {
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

pub(crate) fn parse() -> anyhow::Result<Invocation> {
    let words: Vec<OsString> = std::env::args_os().collect();
    let matches = match command()?.try_get_matches_from(&words) {
        Ok(matches) => matches,
        Err(error) if is_tool_refusal(&error, &words) => {
            return Err(crate::tool::refusal(&clap_message(&error)));
        }
        Err(error) => error.exit(),
    };
    if let Some((name, subcommand)) = matches.subcommand()
        && crate::tool::is_tool(name)
    {
        return Ok(Invocation::Tool {
            global_args: GlobalArgs::from_arg_matches(&matches)
                .unwrap_or_else(|error| error.exit()),
            name: name.to_owned(),
            matches: subcommand.clone(),
        });
    }
    Ok(Invocation::Builtin(
        Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit()),
    ))
}

#[derive(Debug, Clone, Args)]
pub(crate) struct GlobalArgs {
    #[arg(
        short = 'v',
        long = "verbose",
        global = true,
        conflicts_with = "quiet",
        help = "Log at debug level on standard error; RUST_LOG still wins"
    )]
    pub(crate) verbose: bool,
    #[arg(
        short = 'q',
        long = "quiet",
        global = true,
        help = "Log only errors on standard error; RUST_LOG still wins"
    )]
    pub(crate) quiet: bool,
    #[arg(
        long = "log-level",
        global = true,
        value_enum,
        value_name = "LEVEL",
        conflicts_with_all = ["verbose", "quiet"],
        help = "Log at this level and above on standard error; RUST_LOG still wins"
    )]
    pub(crate) log_level: Option<LogLevel>,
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
    pub(crate) const fn default_filter(&self) -> &'static str {
        match (self.log_level, self.verbose, self.quiet) {
            (Some(level), _, _) => level.directive(),
            (None, true, _) => "debug",
            (None, false, true) => "error",
            (None, false, false) => "info",
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    #[command(about = "Serve the MCP tools over stdio, or over Streamable HTTP with --http")]
    Serve(ServeArgs),
    #[command(
        about = "List every enabled tool with its flags, value types, REST route, price, and input schema"
    )]
    Tools(ToolsArgs),
    #[command(
        about = "Score search quality against a golden file of queries and expected results",
        long_about = "Score search quality against a golden file of queries and expected results. Every case is a paid call that is reserved against the budget and written to the ledger like a tool command. The command refuses to start when the credits the cases plan pass --max-credits, and exits 1 when a threshold is missed."
    )]
    Eval(EvalArgs),
    #[command(
        about = "Print every resolved setting with its source, list every problem, and probe the Serper API"
    )]
    Doctor(DoctorArgs),
    #[command(about = "Store, show, or remove the Serper API key")]
    Config(ConfigArgs),
    #[command(about = "Verify, rotate, or remove the call ledger, or clear its reservation file")]
    Audit(AuditArgs),
    #[command(
        about = "Create, list, revoke, or remove the bearer tokens that serve --http accepts",
        long_about = "Create, list, revoke, or remove the bearer tokens that serve --http accepts. The store keeps only a SHA-256 hash of each token, so create prints the token once and never again. A running server reads the store again within about one second, so a new or revoked token takes effect without a restart."
    )]
    Token(TokenArgs),
    #[command(about = "Check the latest release and print the command that upgrades this install")]
    Update {
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Print shell completions for a supported shell",
        after_help = "Where each shell reads the output:
  bash        ownserp completions bash > ~/.local/share/bash-completion/completions/ownserp
  zsh         ownserp completions zsh > ~/.zfunc/_ownserp (the folder must be on fpath before compinit runs)
  fish        ownserp completions fish > ~/.config/fish/completions/ownserp.fish
  powershell  ownserp completions powershell >> $PROFILE
  elvish      ownserp completions elvish >> ~/.config/elvish/rc.elv"
    )]
    Completions {
        #[arg(value_enum, help = "Shell to generate completions for")]
        shell: clap_complete::Shell,
    },
    #[command(
        about = "Print the manual page, or the page of one command, such as ownserp man audit verify"
    )]
    Man {
        #[arg(
            value_name = "COMMAND",
            help = "Command whose page to print; give a nested command as separate words"
        )]
        command: Vec<String>,
    },
    #[command(about = "Print or install the built-in agent skill file")]
    Skill(crate::skill::SkillArgs),
    #[command(about = "Write a CycloneDX bill of materials for this workspace from Cargo.lock")]
    Sbom(crate::sbom::SbomArgs),
    #[command(about = "Print the MCP server entry for a client, in that client's config format")]
    McpConfig(crate::mcp_config::McpConfigArgs),
    #[command(
        about = "Download or check the local passage model that research uses to pick passages"
    )]
    PassageModel(crate::passage_model::PassageModelArgs),
}

#[derive(Debug, Default, Args)]
pub(crate) struct PathArgs {
    #[arg(long, value_name = "PATH", help = PROFILE_HELP)]
    pub(crate) profile: Option<PathBuf>,
    #[arg(long, value_name = "DIR", help = LEDGER_DIR_HELP)]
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

#[derive(Debug, Args)]
pub(crate) struct ToolsArgs {
    #[arg(long, value_name = "PATH", help = PROFILE_HELP)]
    pub(crate) profile: Option<PathBuf>,
    #[arg(long, help = JSON_HELP)]
    pub(crate) json: bool,
}

fn parse_rate(raw: &str) -> Result<f64, String> {
    let rate: f64 = raw.parse().map_err(|_| format!("{raw} is not a number"))?;
    if (0.0..=1.0).contains(&rate) {
        Ok(rate)
    } else {
        Err(format!("{raw} is outside 0 to 1"))
    }
}

#[derive(Debug, Args)]
pub(crate) struct EvalArgs {
    #[arg(
        long = "file",
        value_name = "PATH",
        help = "Golden file: a JSON array of cases, each with a query and expectUrls or expectHosts"
    )]
    pub(crate) file: PathBuf,
    #[arg(
        long = "max-credits",
        value_name = "CREDITS",
        help = "Refuse to start when the cases plan to spend more than this many credits"
    )]
    pub(crate) max_credits: u64,
    #[arg(
        long = "min-hit-rate",
        value_name = "RATE",
        value_parser = parse_rate,
        help = "Exit 1 when the hit rate is below this, from 0 to 1"
    )]
    pub(crate) min_hit_rate: Option<f64>,
    #[arg(
        long = "min-recall",
        value_name = "RATE",
        value_parser = parse_rate,
        help = "Exit 1 when the mean recall is below this, from 0 to 1"
    )]
    pub(crate) min_recall: Option<f64>,
    #[arg(
        long = "min-reciprocal-rank",
        value_name = "RATE",
        value_parser = parse_rate,
        help = "Exit 1 when the mean reciprocal rank is below this, from 0 to 1"
    )]
    pub(crate) min_reciprocal_rank: Option<f64>,
    #[arg(
        long = "min-freshness",
        value_name = "RATE",
        value_parser = parse_rate,
        help = "Exit 1 when the mean share of dated results within maxAgeDays is below this, from 0 to 1"
    )]
    pub(crate) min_freshness: Option<f64>,
    #[arg(
        long = "max-p95-ms",
        value_name = "MS",
        help = "Exit 1 when the 95th percentile call latency passes this many milliseconds"
    )]
    pub(crate) max_p95_ms: Option<u64>,
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(long, help = JSON_HELP)]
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

#[derive(Debug, Args)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct ServeArgs {
    #[arg(
        long,
        help = "Serve Streamable HTTP instead of stdio",
        conflicts_with = "no_http"
    )]
    pub(crate) http: bool,
    #[arg(
        long = "no-http",
        help = "Serve over stdio even when the profile sets http = true"
    )]
    pub(crate) no_http: bool,
    #[arg(long, help = "Bind address for HTTP mode, for example 127.0.0.1:8777")]
    pub(crate) bind: Option<String>,
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(
        long,
        ignore_case = true,
        value_parser = PossibleValuesParser::new(PACK_NAMES).try_map(|name: String| parse_pack(&name)),
        help = "Credit pack tier for dollar figures"
    )]
    pub(crate) pack: Option<PackTier>,
    #[arg(
        long = "cache-ttl",
        value_name = "SECONDS",
        help = "Enable the response cache for this many seconds"
    )]
    pub(crate) cache_ttl_secs: Option<u64>,
    #[arg(
        long,
        help = "Enable the batch search tool",
        conflicts_with = "no_batch"
    )]
    pub(crate) enable_batch: bool,
    #[arg(
        long = "no-batch",
        help = "Disable the batch search tool even when the profile enables it"
    )]
    pub(crate) no_batch: bool,
    #[arg(
        long = "bearer-token-file",
        value_name = "PATH",
        help = "Owner-only file of name:token bearer tokens, one per line or comma separated; it ranks above OWNSERP_BEARER_TOKENS"
    )]
    pub(crate) bearer_token_file: Option<PathBuf>,
    #[arg(long = "token-store", value_name = "PATH", help = TOKEN_STORE_HELP)]
    pub(crate) token_store: Option<PathBuf>,
    #[arg(
        long = "allowed-tools",
        value_name = "TOOLS",
        value_delimiter = ',',
        help = "Serve only these tools, as a comma-separated list such as search,usage; OWNSERP_ALLOWED_TOOLS and the allowed_tools profile key set the same"
    )]
    pub(crate) allowed_tools: Vec<String>,
}

const fn flag_pair_choice(enabled: bool, disabled: bool) -> Option<bool> {
    if enabled {
        Some(true)
    } else if disabled {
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

#[derive(Debug, Args)]
#[cfg_attr(test, derive(Default))]
pub(crate) struct DoctorArgs {
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(long, help = JSON_HELP)]
    pub(crate) json: bool,
    #[arg(
        long,
        help = "Check the settings as serve --http would, and list the refusals it would raise"
    )]
    pub(crate) http: bool,
    #[arg(long, help = "Bind address to check, as serve --bind; implies --http")]
    pub(crate) bind: Option<String>,
    #[arg(
        long = "bearer-token-file",
        value_name = "PATH",
        help = "Bearer token file to check, as serve --bearer-token-file"
    )]
    pub(crate) bearer_token_file: Option<PathBuf>,
    #[arg(long = "token-store", value_name = "PATH", help = TOKEN_STORE_HELP)]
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
    #[command(about = "Read the API key from stdin and store it in the OS keychain")]
    SetApiKey,
    #[command(
        about = "Print every resolved setting with its source, the key masked; doctor also lists problems and probes the API"
    )]
    Show(ConfigShowArgs),
    #[command(about = "Delete the stored API key from the OS keychain")]
    DeleteApiKey,
}

#[derive(Debug, Args)]
pub(crate) struct ConfigShowArgs {
    #[command(flatten)]
    pub(crate) paths: PathArgs,
    #[arg(long, help = JSON_HELP)]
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
        about = "Recompute the ledger hash chain, check the reservation file, and report any break"
    )]
    Verify {
        #[arg(long, value_name = "PATH", help = LEDGER_FILE_HELP)]
        ledger_file: Option<PathBuf>,
        #[command(flatten)]
        paths: PathArgs,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Verify the chain, archive the ledger, and start a fresh chain on the next write",
        long_about = "Verify the chain, archive the ledger, and start a fresh chain on the next write. A running server on Linux or macOS picks up the fresh chain on its next write; on Windows, restart it. The session budget counts per ledger chain, so a fresh chain starts the budget again at zero."
    )]
    Rotate {
        #[arg(long, value_name = "PATH", help = LEDGER_FILE_HELP)]
        ledger_file: Option<PathBuf>,
        #[command(flatten)]
        paths: PathArgs,
        #[arg(
            long = "archive-damaged",
            help = "Archive a ledger whose chain is broken, up to the last good row, so a fresh chain can start"
        )]
        archive_damaged: bool,
    },
    #[command(
        about = "Remove the local ledger, its archives, and the arguments key; without --yes it lists what it would remove"
    )]
    Remove {
        #[command(flatten)]
        paths: PathArgs,
        #[arg(long, help = YES_HELP)]
        yes: bool,
    },
    #[command(
        about = "Delete the reservation file under the ledger lock; without --yes it lists what it would remove",
        long_about = "Delete calls.reservations.jsonl and its .tmp file under the ledger lock, so paid calls that a damaged reservation file refuses can run again. Without --yes it lists what it would remove. Each running ownserp process that holds credits writes its claim again at its next heartbeat, within 60 seconds."
    )]
    ClearReservations {
        #[arg(long, value_name = "PATH", help = LEDGER_FILE_HELP)]
        ledger_file: Option<PathBuf>,
        #[command(flatten)]
        paths: PathArgs,
        #[arg(long, help = JSON_HELP)]
        json: bool,
        #[arg(long, help = YES_HELP)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct TokenArgs {
    #[command(subcommand)]
    pub(crate) action: TokenAction,
}

#[derive(Debug, Default, Args)]
pub(crate) struct StoreArgs {
    #[arg(long, value_name = "PATH", help = PROFILE_HELP)]
    pub(crate) profile: Option<PathBuf>,
    #[arg(long = "token-store", value_name = "PATH", help = TOKEN_STORE_HELP)]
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

#[derive(Debug, Subcommand)]
pub(crate) enum TokenAction {
    #[command(
        about = "Create a token, print it once on standard output, and store only its hash",
        long_about = "Create a token of the form ownserp_<id>_<secret>, print it once on standard output, and store only its SHA-256 hash. The name must be 1 to 32 characters of a-z, 0-9, _ and -, and no other store token, OWNSERP_BEARER_TOKENS entry, or bearer token file entry may use it."
    )]
    Create {
        #[arg(
            value_name = "NAME",
            help = "Name the server reports for this caller in /metrics and the logs"
        )]
        name: String,
        #[arg(
            long = "expires-in-days",
            value_name = "DAYS",
            value_parser = clap::value_parser!(u32).range(1..=i64::from(ownserp_core::MAX_EXPIRY_DAYS)),
            help = "Let the token expire after this many days, from 1 to 3650; without it the token never expires"
        )]
        expires_in_days: Option<u32>,
        #[arg(
            long = "bearer-token-file",
            value_name = "PATH",
            help = "Bearer token file of the server, as serve --bearer-token-file, so the new name cannot repeat one in it"
        )]
        bearer_token_file: Option<PathBuf>,
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "List the stored tokens with their status; the token and its hash are never shown"
    )]
    List {
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Revoke a token by id or name; a running server refuses it within about one second"
    )]
    Revoke {
        #[arg(
            value_name = "ID_OR_NAME",
            help = "Token id, such as 1a2b3c4d, or token name"
        )]
        token: String,
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "Delete a token from the store; without --yes it shows what it would remove")]
    Remove {
        #[arg(
            value_name = "ID_OR_NAME",
            help = "Token id, such as 1a2b3c4d, or token name"
        )]
        token: String,
        #[command(flatten)]
        store: StoreArgs,
        #[arg(long, help = YES_HELP)]
        yes: bool,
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
        let mut command = Cli::command();
        let help = command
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
        let mut command = Cli::command();
        let short = command.render_help().to_string();
        assert!(short.contains("REST API"), "{short}");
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
        assert_eq!(global(&["ownserp", "doctor"]).default_filter(), "info");
        assert_eq!(
            global(&["ownserp", "-v", "doctor"]).default_filter(),
            "debug"
        );
        assert_eq!(
            global(&["ownserp", "doctor", "--verbose"]).default_filter(),
            "debug"
        );
        assert_eq!(
            global(&["ownserp", "doctor", "-q"]).default_filter(),
            "error"
        );
        assert_eq!(
            global(&["ownserp", "--log-level", "trace", "doctor"]).default_filter(),
            "trace"
        );
        assert_eq!(
            global(&["ownserp", "serve", "--log-level", "warn"]).default_filter(),
            "warn"
        );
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
    fn the_rotate_help_names_the_next_write() {
        let command = Cli::command();
        let audit = command
            .get_subcommands()
            .find(|command| command.get_name() == "audit")
            .expect("audit");
        let rotate = audit
            .get_subcommands()
            .find(|command| command.get_name() == "rotate")
            .expect("rotate");
        let about = rotate.get_about().expect("about").to_string();
        assert!(about.contains("next write"));
    }

    #[test]
    fn the_command_tree_is_internally_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn the_tree_with_tool_commands_is_internally_consistent() {
        command().expect("command").debug_assert();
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
        walk(&command().expect("command"), &mut seen);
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
    fn tool_commands_come_before_the_setup_commands() {
        let mut command = command().expect("command");
        let help = command.render_long_help().to_string();
        let search = help.find("  search").expect("search");
        let serve = help.find("  serve").expect("serve");
        assert!(search < serve);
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
        assert_eq!(found, 11);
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

    fn os_words(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_subcommand_word_skips_the_root_options() {
        let found = os_words(&["ownserp", "--log-level", "warn", "-v", "search", "rust"]);
        assert_eq!(subcommand_word(&found), Some("search"));
        let found = os_words(&["ownserp", "--log-level=warn", "usage", "--num", "1"]);
        assert_eq!(subcommand_word(&found), Some("usage"));
        assert_eq!(subcommand_word(&os_words(&["ownserp", "-q"])), None);
    }

    #[test]
    fn only_a_tool_command_error_becomes_a_json_refusal() {
        let refused = |list: &[&str]| {
            let words = os_words(list);
            let error = command()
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
        assert!(missing.contains("<Q>"), "{missing}");
        assert!(refused(&["ownserp", "search", "--bogus", "x"]).0);
        assert!(!refused(&["ownserp", "serve", "--bogus"]).0);
        assert!(!refused(&["ownserp", "search", "--help"]).0);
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
