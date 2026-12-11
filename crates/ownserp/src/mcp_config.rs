use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, ValueEnum};
use ownserp_core::serde_json::{self, Map, Value, json};
use ownserp_core::{
    API_KEY_ENV, ClientScope, ConfigEditRefusal, client_home, json_server_entry, merge_json_server,
    merge_toml_table,
};

use crate::atomic_file::{OWNER_ONLY, write_atomically};
use crate::exit::CommandExit;
use crate::output::{emit, report, write_output};
use crate::skill::ScopeChoice;

const DEFAULT_NAME: &str = "ownserp";
const DEFAULT_COMMAND: &str = "ownserp";
const BEARER_TOKEN_VAR: &str = "OWNSERP_BEARER_TOKEN";
const KEY_PLACEHOLDER: &str = "your key";
const TOKEN_PLACEHOLDER: &str = "your token";
const COMMAND_CODE_PREFIX: &str = "commandcode mcp add-json --scope project";
const MAX_NAME_LENGTH: usize = 64;
const CODEX_MANAGED_KEYS: [&str; 5] =
    ["command", "args", "url", "bearer_token_env_var", "env_vars"];
const JSON_MANAGED_KEYS: [&str; 7] = [
    "type",
    "transport",
    "command",
    "args",
    "url",
    "headers",
    "env",
];
const WRITABLE_CLIENTS: &str =
    "codex, command-code, claude-desktop, cursor, or claude-code with --scope project";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Client {
    ClaudeCode,
    ClaudeDesktop,
    Codex,
    Cursor,
    Vscode,
    Windsurf,
    Zed,
    CommandCode,
}

#[derive(Debug, Args)]
pub(crate) struct McpConfigArgs {
    #[arg(
        long,
        value_enum,
        value_name = "CLIENT",
        help = "Client to print the entry for"
    )]
    pub(crate) client: Client,
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with = "url",
        help = "Command the client starts [default: ownserp, or the absolute path of this binary for claude-desktop]"
    )]
    pub(crate) command: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        default_value = DEFAULT_NAME,
        help = "Server name in the client config"
    )]
    pub(crate) name: String,
    #[arg(
        long,
        value_name = "URL",
        help = "Print a Streamable HTTP entry for a running ownserp serve --http at this URL; the bearer token stays a reference or a placeholder"
    )]
    pub(crate) url: Option<String>,
    #[arg(
        long,
        help = "Merge the entry into the client's config file in place instead of printing it; for codex, command-code, claude-desktop, and cursor"
    )]
    pub(crate) write: bool,
    #[arg(
        long,
        value_enum,
        value_name = "SCOPE",
        requires = "write",
        help = "Config file to write: the user's (user) or the current folder's (project) [default: user]"
    )]
    pub(crate) scope: Option<ScopeChoice>,
    #[arg(
        long,
        requires = "write",
        help = "Leave an existing entry with this name as it is and write only a missing one"
    )]
    pub(crate) only_if_missing: bool,
    #[arg(
        long,
        requires = "write",
        help = "Print what --write would change in the config file and write nothing"
    )]
    pub(crate) dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteChange {
    Created,
    Updated,
    Unchanged,
    Kept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteMode {
    Merge,
    OnlyIfMissing,
}

#[derive(Debug, PartialEq, Eq)]
struct WriteOutcome {
    file: PathBuf,
    name: String,
    change: WriteChange,
    dry_run: bool,
}

impl WriteOutcome {
    fn line(&self) -> String {
        let (name, file) = (&self.name, self.file.display());
        match (self.change, self.dry_run) {
            (WriteChange::Created, true) => {
                format!("dry run: would write the {name} entry into {file}")
            }
            (WriteChange::Updated, true) => {
                format!("dry run: would update the {name} entry in {file}")
            }
            _ => self.done_line(),
        }
    }

    fn done_line(&self) -> String {
        let (name, file) = (&self.name, self.file.display());
        match self.change {
            WriteChange::Created => format!("wrote the {name} entry into {file}"),
            WriteChange::Updated => format!("updated the {name} entry in {file}"),
            WriteChange::Unchanged => format!("the {name} entry in {file} is already current"),
            WriteChange::Kept => format!("kept the existing {name} entry in {file}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Transport {
    Stdio { command: String },
    Http { url: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Secrets {
    Inherited,
    Forwarded,
    EnvReference,
    Placeholder,
}

#[derive(Debug, Clone, Copy)]
struct JsonShape {
    servers_key: &'static str,
    stdio_type: bool,
    http_marker: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
struct Profile {
    label: &'static str,
    destination: &'static str,
    secrets: Secrets,
    shape: JsonShape,
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    body: String,
    note: String,
}

const fn shape(
    servers_key: &'static str,
    stdio_type: bool,
    http_marker: Option<&'static str>,
) -> JsonShape {
    JsonShape {
        servers_key,
        stdio_type,
        http_marker,
    }
}

impl Client {
    fn flag_name(self) -> String {
        self.to_possible_value()
            .map_or_else(String::new, |value| value.get_name().to_owned())
    }

    const fn profile(self) -> Profile {
        let (label, destination, secrets, shape) = match self {
            Self::ClaudeCode => (
                "Claude Code",
                "merge it into .mcp.json at the project root",
                Secrets::Inherited,
                shape("mcpServers", false, Some("type")),
            ),
            Self::ClaudeDesktop => (
                "Claude Desktop",
                "merge it into claude_desktop_config.json",
                Secrets::Placeholder,
                shape("mcpServers", false, Some("type")),
            ),
            Self::Codex => (
                "Codex",
                "add it to ~/.codex/config.toml or a project .codex/config.toml",
                Secrets::Forwarded,
                shape("mcpServers", false, None),
            ),
            Self::Cursor => (
                "Cursor",
                "merge it into ~/.cursor/mcp.json or a project .cursor/mcp.json",
                Secrets::EnvReference,
                shape("mcpServers", false, None),
            ),
            Self::Vscode => (
                "VS Code",
                "merge it into .vscode/mcp.json in the workspace",
                Secrets::EnvReference,
                shape("servers", true, Some("type")),
            ),
            Self::Windsurf => (
                "Windsurf",
                "merge it into ~/.config/devin/mcp_config.json, or %APPDATA%\\devin\\mcp_config.json on Windows",
                Secrets::EnvReference,
                shape("mcpServers", false, Some("transport")),
            ),
            Self::Zed => (
                "Zed",
                "merge it into the Zed settings.json",
                Secrets::Placeholder,
                shape("context_servers", false, None),
            ),
            Self::CommandCode => (
                "Command Code",
                "run it in the project folder",
                Secrets::Inherited,
                shape("mcpServers", true, Some("type")),
            ),
        };
        Profile {
            label,
            destination,
            secrets,
            shape,
        }
    }
}

impl Secrets {
    fn api_key(self) -> Option<String> {
        match self {
            Self::Inherited | Self::Forwarded => None,
            Self::EnvReference => Some(format!("${{env:{API_KEY_ENV}}}")),
            Self::Placeholder => Some(KEY_PLACEHOLDER.to_owned()),
        }
    }

    fn authorization(self) -> String {
        match self {
            Self::Inherited | Self::Forwarded => format!("Bearer ${{{BEARER_TOKEN_VAR}}}"),
            Self::EnvReference => format!("Bearer ${{env:{BEARER_TOKEN_VAR}}}"),
            Self::Placeholder => format!("Bearer {TOKEN_PLACEHOLDER}"),
        }
    }

    fn key_note(self, label: &str) -> String {
        match self {
            Self::Forwarded => format!(
                "env_vars passes {API_KEY_ENV} from the environment {label} starts with; when it is unset, the server uses the key stored with ownserp config set-api-key"
            ),
            Self::Inherited => format!(
                "{label} passes its own environment to the server, so set {API_KEY_ENV} where {label} starts, or store the key once with ownserp config set-api-key"
            ),
            Self::EnvReference => format!(
                "the entry reads {API_KEY_ENV} from the environment {label} starts with; when that is empty, the server uses the key stored with ownserp config set-api-key"
            ),
            Self::Placeholder => format!(
                "replace \"{KEY_PLACEHOLDER}\" with your Serper API key before saving, or delete the env block and store the key once with ownserp config set-api-key"
            ),
        }
    }

    fn token_note(self, label: &str) -> String {
        match self {
            Self::Placeholder => format!(
                "replace \"{TOKEN_PLACEHOLDER}\" before saving with a token that ownserp token create <name> printed on the server, or one of the tokens in the server's OWNSERP_BEARER_TOKENS"
            ),
            Self::Inherited | Self::Forwarded | Self::EnvReference => format!(
                "set {BEARER_TOKEN_VAR} where {label} starts to a token that ownserp token create <name> printed on the server, or one of the tokens in the server's OWNSERP_BEARER_TOKENS"
            ),
        }
    }
}

pub(crate) fn run(args: McpConfigArgs) -> anyhow::Result<()> {
    let transport = transport_of(args.client, args.command, args.url, std::env::current_exe)?;
    if args.write {
        let scope = args.scope.unwrap_or_default().resolve()?;
        if args.client == Client::ClaudeCode && scope == ClientScope::User {
            return Err(claude_code_user_refusal(&args.name, &transport));
        }
        let file = config_file(args.client, &scope, &environment_value)?;
        let mode = if args.only_if_missing {
            WriteMode::OnlyIfMissing
        } else {
            WriteMode::Merge
        };
        let outcome = write_entry(
            args.client,
            &args.name,
            &transport,
            &file,
            mode,
            args.dry_run,
        )?;
        emit(&outcome.line())?;
        if outcome.change != WriteChange::Kept {
            report(&write_note(args.client, &transport));
        }
        return Ok(());
    }
    let entry = render(args.client, &args.name, &transport)?;
    write_output(io::stdout().lock(), entry.body.as_bytes())?;
    report(&entry.note);
    Ok(())
}

fn transport_of(
    client: Client,
    command: Option<String>,
    url: Option<String>,
    current_exe: impl FnOnce() -> io::Result<PathBuf>,
) -> anyhow::Result<Transport> {
    if let Some(url) = url {
        validate_url(&url)?;
        return Ok(Transport::Http { url });
    }
    let command = match command {
        Some(command) => command,
        None => default_command(client, current_exe)?,
    };
    validate_command(client, &command)?;
    Ok(Transport::Stdio { command })
}

fn default_command(
    client: Client,
    current_exe: impl FnOnce() -> io::Result<PathBuf>,
) -> anyhow::Result<String> {
    if client != Client::ClaudeDesktop {
        return Ok(DEFAULT_COMMAND.to_owned());
    }
    let binary = current_exe().map_err(|error| {
        CommandExit::usage(format!(
            "the path of this binary cannot be read ({error}); pass --command with an absolute path"
        ))
    })?;
    binary.to_str().map(str::to_owned).ok_or_else(|| {
        CommandExit::usage(format!(
            "the path of this binary, {}, is not valid UTF-8; pass --command with an absolute path",
            binary.display()
        ))
    })
}

fn validate_command(client: Client, command: &str) -> anyhow::Result<()> {
    if command.is_empty() || command.chars().any(char::is_control) {
        return Err(CommandExit::usage(
            "--command needs a path without control characters",
        ));
    }
    if client == Client::ClaudeDesktop && !Path::new(command).is_absolute() {
        return Err(CommandExit::usage(format!(
            "Claude Desktop does not inherit the shell PATH, so {command} would not start; pass --command with the absolute path that command -v ownserp prints"
        )));
    }
    Ok(())
}

fn validate_url(url: &str) -> anyhow::Result<()> {
    let secure = url.strip_prefix("https://");
    let plain = url.strip_prefix("http://");
    let rest = secure.or(plain);
    let is_clean = rest.is_some_and(|rest| !rest.is_empty())
        && !url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control());
    if !is_clean {
        return Err(CommandExit::usage(format!(
            "--url needs an http:// or https:// URL without spaces, for example http://127.0.0.1:8777/mcp; got {url:?}"
        )));
    }
    if let Some(rest) = plain
        && !is_plain_http_authority(rest)
    {
        return Err(CommandExit::usage(format!(
            "--url sends the bearer token in plain text to {url}; use https://, or http:// only with a loopback address (127.0.0.1, localhost, [::1]) or a private IP literal such as 10.0.0.5, 192.168.1.2, or [fd00::1]"
        )));
    }
    Ok(())
}

fn is_plain_http_authority(rest: &str) -> bool {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((host, port)) => (HostLiteral::Ipv6(host), port),
            None => return false,
        },
        None => {
            let host = authority.split(':').next().unwrap_or(authority);
            let port = authority.strip_prefix(host).unwrap_or(authority);
            (HostLiteral::Name(host), port)
        }
    };
    is_port_suffix(port) && host.is_loopback_or_private()
}

fn is_port_suffix(port: &str) -> bool {
    port.is_empty()
        || port.strip_prefix(':').is_some_and(|digits| {
            (1..=5).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[derive(Debug, Clone, Copy)]
enum HostLiteral<'a> {
    Name(&'a str),
    Ipv6(&'a str),
}

impl HostLiteral<'_> {
    fn is_loopback_or_private(self) -> bool {
        match self {
            Self::Name(host) => {
                host.eq_ignore_ascii_case("localhost")
                    || host == "127.0.0.1"
                    || host
                        .parse::<Ipv4Addr>()
                        .is_ok_and(|address| address.is_private() || address.is_link_local())
            }
            Self::Ipv6(host) => {
                host == "::1"
                    || (!host.contains(['.', '%'])
                        && host.parse::<Ipv6Addr>().is_ok_and(|address| {
                            let [first, ..] = address.segments();
                            first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
                        }))
            }
        }
    }
}

fn validate_name(name: &str) -> anyhow::Result<()> {
    let is_valid = !name.is_empty()
        && name.len() <= MAX_NAME_LENGTH
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));
    if is_valid {
        Ok(())
    } else {
        Err(CommandExit::usage(format!(
            "--name takes 1 to {MAX_NAME_LENGTH} letters, digits, - and _; got {name:?}"
        )))
    }
}

fn refuse_desktop_http(client: Client, transport: &Transport) -> anyhow::Result<()> {
    if client == Client::ClaudeDesktop && matches!(transport, Transport::Http { .. }) {
        return Err(CommandExit::usage(
            "claude_desktop_config.json holds stdio servers only; drop --url to print the stdio entry",
        ));
    }
    Ok(())
}

fn render(client: Client, name: &str, transport: &Transport) -> anyhow::Result<Entry> {
    validate_name(name)?;
    refuse_desktop_http(client, transport)?;
    let body = match client {
        Client::Codex => codex_table(name, transport),
        Client::CommandCode => {
            let entry = server_entry(client, transport);
            format!(
                "{COMMAND_CODE_PREFIX} {name} {}\n",
                shell_quote(&serde_json::to_string(&entry)?)
            )
        }
        _ => {
            let mut servers = Map::new();
            servers.insert(name.to_owned(), server_entry(client, transport));
            let mut document = Map::new();
            document.insert(
                client.profile().shape.servers_key.to_owned(),
                Value::Object(servers),
            );
            let mut text = serde_json::to_string_pretty(&Value::Object(document))?;
            text.push('\n');
            text
        }
    };
    Ok(Entry {
        body,
        note: note(client, transport),
    })
}

fn server_entry(client: Client, transport: &Transport) -> Value {
    let Profile { secrets, shape, .. } = client.profile();
    let mut entry = Map::new();
    match transport {
        Transport::Stdio { command } => {
            if shape.stdio_type {
                entry.insert("type".to_owned(), json!("stdio"));
            }
            entry.insert("command".to_owned(), json!(command));
            entry.insert("args".to_owned(), json!(["serve"]));
            if let Some(value) = secrets.api_key() {
                entry.insert("env".to_owned(), json!({ API_KEY_ENV: value }));
            }
        }
        Transport::Http { url } => {
            if let Some(marker) = shape.http_marker {
                entry.insert(marker.to_owned(), json!("http"));
            }
            entry.insert("url".to_owned(), json!(url));
            entry.insert(
                "headers".to_owned(),
                json!({ "Authorization": secrets.authorization() }),
            );
        }
    }
    Value::Object(entry)
}

fn environment_value(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn config_file(
    client: Client,
    scope: &ClientScope,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<PathBuf> {
    let home = || {
        client_home(env).ok_or_else(|| {
            CommandExit::usage(
                "no absolute home folder holds the user config file; set HOME (or USERPROFILE on Windows), or pass --scope project",
            )
        })
    };
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    match (client, scope) {
        (Client::Codex, ClientScope::User) => {
            let folder = match absolute("CODEX_HOME") {
                Some(folder) => folder,
                None => home()?.join(".codex"),
            };
            Ok(folder.join("config.toml"))
        }
        (Client::Codex, ClientScope::Project(root)) => Ok(root.join(".codex").join("config.toml")),
        (Client::Cursor, ClientScope::User) => Ok(home()?.join(".cursor").join("mcp.json")),
        (Client::Cursor, ClientScope::Project(root)) => Ok(root.join(".cursor").join("mcp.json")),
        (Client::CommandCode, ClientScope::User) => {
            Ok(home()?.join(".commandcode").join("mcp.json"))
        }
        (Client::CommandCode | Client::ClaudeCode, ClientScope::Project(root)) => {
            Ok(root.join(".mcp.json"))
        }
        (Client::ClaudeDesktop, ClientScope::User) => {
            let folder = if cfg!(target_os = "macos") {
                home()?.join("Library").join("Application Support")
            } else if cfg!(windows) {
                absolute("APPDATA").ok_or_else(|| {
                    CommandExit::usage(
                        "APPDATA is not an absolute path, so the Claude Desktop config file cannot be found",
                    )
                })?
            } else {
                match absolute("XDG_CONFIG_HOME") {
                    Some(folder) => folder,
                    None => home()?.join(".config"),
                }
            };
            Ok(folder.join("Claude").join("claude_desktop_config.json"))
        }
        (Client::ClaudeDesktop, _) => Err(CommandExit::usage(
            "Claude Desktop has only a user config file; leave out --scope project",
        )),
        _ => Err(CommandExit::usage(format!(
            "--write edits the config file of {WRITABLE_CLIENTS}; print the {} entry without --write and merge it by hand",
            client.profile().label
        ))),
    }
}

fn file_entry(client: Client, transport: &Transport) -> Value {
    let mut entry = server_entry(client, transport);
    if client.profile().secrets == Secrets::Placeholder
        && let Value::Object(fields) = &mut entry
    {
        let _ = fields.remove("env");
    }
    entry
}

fn carried_map(old: Option<&Value>, fresh: Option<&Value>) -> Option<Value> {
    let old = old.and_then(Value::as_object)?;
    let fresh = fresh.and_then(Value::as_object);
    let mut merged: Map<String, Value> = old
        .iter()
        .filter(|(name, _)| {
            !fresh.is_some_and(|fresh| fresh.keys().any(|set| set.eq_ignore_ascii_case(name)))
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    if let Some(fresh) = fresh {
        merged.extend(
            fresh
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        );
    }
    (!merged.is_empty()).then_some(Value::Object(merged))
}

fn carry_over(fresh: &Value, old: &Value) -> Value {
    let (Some(fresh), Some(old)) = (fresh.as_object(), old.as_object()) else {
        return fresh.clone();
    };
    let mut merged = fresh.clone();
    for (key, value) in old {
        if !JSON_MANAGED_KEYS.contains(&key.as_str()) {
            merged.insert(key.clone(), value.clone());
        }
    }
    for (key, needs) in [("headers", "url"), ("env", "command")] {
        if merged.contains_key(needs)
            && let Some(map) = carried_map(old.get(key), fresh.get(key))
        {
            merged.insert(key.to_owned(), map);
        }
    }
    Value::Object(merged)
}

fn merged_text(
    client: Client,
    name: &str,
    transport: &Transport,
    existing: Option<&str>,
) -> Result<String, ConfigEditRefusal> {
    if client == Client::Codex {
        let table = format!("mcp_servers.{name}");
        return merge_toml_table(
            existing,
            &table,
            &codex_table(name, transport),
            &CODEX_MANAGED_KEYS,
        );
    }
    let servers_key = client.profile().shape.servers_key;
    let fresh = file_entry(client, transport);
    let old = match existing {
        Some(text) => json_server_entry(text, servers_key, name)?,
        None => None,
    };
    let entry = old.map_or_else(|| fresh.clone(), |old| carry_over(&fresh, &old));
    merge_json_server(existing, servers_key, name, &entry)
}

fn read_config(file: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", file.display())),
    }
}

#[cfg(unix)]
fn kept_mode(file: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).map_or(OWNER_ONLY, |metadata| metadata.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn kept_mode(_file: &Path) -> u32 {
    OWNER_ONLY
}

fn store(file: &Path, text: &str, expected: Option<&str>) -> anyhow::Result<()> {
    let target = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    if let Some(parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    if read_config(&target)?.as_deref() != expected {
        return Err(anyhow::anyhow!(
            "{} changed while it was being edited, so nothing was written; run the command again",
            target.display()
        ));
    }
    write_atomically(&target, text.as_bytes(), kept_mode(&target))
}

fn claude_code_user_refusal(name: &str, transport: &Transport) -> anyhow::Error {
    let entry = server_entry(Client::ClaudeCode, transport).to_string();
    CommandExit::usage(format!(
        "Claude Code keeps its user entries in its own state file, so --write edits only the project .mcp.json; pass --scope project, or run: claude mcp add-json --scope user {name} {}",
        shell_quote(&entry)
    ))
}

fn existing_entry(
    client: Client,
    name: &str,
    text: &str,
) -> Result<Option<Option<String>>, ConfigEditRefusal> {
    let command_of = |entry: Option<&str>| entry.map(str::to_owned);
    if client == Client::Codex {
        let Ok(document) = text.parse::<toml::Table>() else {
            return Ok(None);
        };
        return Ok(document
            .get("mcp_servers")
            .and_then(toml::Value::as_table)
            .and_then(|servers| servers.get(name))
            .map(|entry| command_of(entry.get("command").and_then(toml::Value::as_str))));
    }
    Ok(
        json_server_entry(text, client.profile().shape.servers_key, name)?
            .map(|entry| command_of(entry.get("command").and_then(Value::as_str))),
    )
}

fn is_runnable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

fn refuse_dead_command(
    client: Client,
    name: &str,
    file: &Path,
    command: Option<&str>,
    transport: &Transport,
) -> anyhow::Result<()> {
    let Some(command) = command.filter(|command| Path::new(command).is_absolute()) else {
        return Ok(());
    };
    if is_runnable_file(Path::new(command)) {
        return Ok(());
    }
    let replacement = match transport {
        Transport::Stdio { command } => command.as_str(),
        Transport::Http { .. } => "<path of ownserp>",
    };
    Err(CommandExit::error(
        crate::exit::FAILURE,
        format!(
            "the {name} entry in {} starts {command}, which is not an executable file, so the client cannot start the server; the entry was left as it was; to repoint it, run: ownserp mcp-config --client {} --write --name {name} --command {}",
            file.display(),
            client.flag_name(),
            shell_quote(replacement)
        ),
    ))
}

fn write_entry(
    client: Client,
    name: &str,
    transport: &Transport,
    file: &Path,
    mode: WriteMode,
    dry_run: bool,
) -> anyhow::Result<WriteOutcome> {
    validate_name(name)?;
    refuse_desktop_http(client, transport)?;
    let existing = read_config(file)?;
    let refused =
        |refusal: ConfigEditRefusal| CommandExit::usage(format!("{}: {refusal}", file.display()));
    if mode == WriteMode::OnlyIfMissing
        && let Some(text) = existing.as_deref()
        && let Some(command) = existing_entry(client, name, text).map_err(refused)?
    {
        refuse_dead_command(client, name, file, command.as_deref(), transport)?;
        return Ok(WriteOutcome {
            file: file.to_path_buf(),
            name: name.to_owned(),
            change: WriteChange::Kept,
            dry_run,
        });
    }
    let merged = merged_text(client, name, transport, existing.as_deref()).map_err(refused)?;
    let change = match existing.as_deref() {
        None => WriteChange::Created,
        Some(text) if text == merged => WriteChange::Unchanged,
        Some(_) => WriteChange::Updated,
    };
    if change != WriteChange::Unchanged && !dry_run {
        store(file, &merged, existing.as_deref())?;
    }
    Ok(WriteOutcome {
        file: file.to_path_buf(),
        name: name.to_owned(),
        change,
        dry_run,
    })
}

fn write_note(client: Client, transport: &Transport) -> String {
    let Profile { label, secrets, .. } = client.profile();
    match (transport, secrets) {
        (Transport::Stdio { .. }, Secrets::Placeholder) => format!(
            "the entry holds no key, because {label} cannot read an environment variable; store the key once with ownserp config set-api-key"
        ),
        (Transport::Stdio { .. }, _) => secrets.key_note(label),
        (Transport::Http { .. }, _) => secrets.token_note(label),
    }
}

fn toml_string(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

fn codex_table(name: &str, transport: &Transport) -> String {
    let mut table = format!("[mcp_servers.{name}]\n");
    match transport {
        Transport::Stdio { command } => {
            table.push_str(&format!("command = {}\n", toml_string(command)));
            table.push_str("args = [\"serve\"]\n");
            table.push_str(&format!("env_vars = [{}]\n", toml_string(API_KEY_ENV)));
        }
        Transport::Http { url } => {
            table.push_str(&format!("url = {}\n", toml_string(url)));
            table.push_str(&format!(
                "bearer_token_env_var = {}\n",
                toml_string(BEARER_TOKEN_VAR)
            ));
        }
    }
    table
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn note(client: Client, transport: &Transport) -> String {
    let Profile {
        label,
        destination,
        secrets,
        ..
    } = client.profile();
    let secret = match transport {
        Transport::Stdio { .. } => secrets.key_note(label),
        Transport::Http { .. } => secrets.token_note(label),
    };
    format!("{destination}; {secret}")
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use clap::error::ErrorKind;

    use super::*;
    use crate::atomic_file::fixtures::leftover_temporaries;
    use crate::scratch::scratch_folder;

    const URL: &str = "https://search.example.com/mcp";

    fn stdio(command: &str) -> Transport {
        Transport::Stdio {
            command: command.to_owned(),
        }
    }

    fn http() -> Transport {
        Transport::Http {
            url: URL.to_owned(),
        }
    }

    fn json_body(client: Client, transport: &Transport) -> Value {
        let entry = render(client, "ownserp", transport).expect("entry");
        serde_json::from_str(&entry.body).expect("json")
    }

    fn toml_body(transport: &Transport) -> toml::Table {
        let entry = render(Client::Codex, "ownserp", transport).expect("entry");
        toml::from_str(&entry.body).expect("toml")
    }

    fn command_code_body(transport: &Transport) -> Value {
        let entry = render(Client::CommandCode, "ownserp", transport).expect("entry");
        let quoted = entry
            .body
            .strip_prefix("commandcode mcp add-json --scope project ownserp ")
            .and_then(|rest| rest.strip_suffix('\n'))
            .expect("command line");
        let inner = quoted
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .expect("quoted json");
        serde_json::from_str(inner).expect("json")
    }

    fn exit_code(error: &anyhow::Error) -> Option<u8> {
        error.downcast_ref::<CommandExit>().map(|exit| exit.code)
    }

    #[test]
    fn claude_code_matches_the_project_mcp_json() {
        assert_eq!(
            json_body(Client::ClaudeCode, &stdio("ownserp")),
            json!({ "mcpServers": { "ownserp": { "command": "ownserp", "args": ["serve"] } } })
        );
        assert_eq!(
            json_body(Client::ClaudeCode, &http()),
            json!({ "mcpServers": { "ownserp": {
                "type": "http",
                "url": URL,
                "headers": { "Authorization": "Bearer ${OWNSERP_BEARER_TOKEN}" }
            } } })
        );
    }

    #[test]
    fn claude_desktop_uses_an_absolute_path_and_a_key_placeholder() {
        let transport = transport_of(Client::ClaudeDesktop, None, None, || {
            Ok(PathBuf::from("/usr/local/bin/ownserp"))
        })
        .expect("transport");
        assert_eq!(transport, stdio("/usr/local/bin/ownserp"));
        assert_eq!(
            json_body(Client::ClaudeDesktop, &transport),
            json!({ "mcpServers": { "ownserp": {
                "command": "/usr/local/bin/ownserp",
                "args": ["serve"],
                "env": { "SERPER_API_KEY": "your key" }
            } } })
        );
        let note = render(Client::ClaudeDesktop, "ownserp", &transport)
            .expect("entry")
            .note;
        assert!(note.contains("replace \"your key\""), "{note}");
        let relative = transport_of(
            Client::ClaudeDesktop,
            Some("ownserp".to_owned()),
            None,
            || Ok(PathBuf::new()),
        )
        .expect_err("relative");
        assert_eq!(exit_code(&relative), Some(2));
        let remote = render(Client::ClaudeDesktop, "ownserp", &http()).expect_err("http");
        assert_eq!(exit_code(&remote), Some(2));
    }

    #[test]
    fn codex_passes_the_key_by_name_and_the_token_by_variable() {
        let table = toml_body(&stdio("ownserp"));
        let server = table["mcp_servers"]["ownserp"].as_table().expect("server");
        assert_eq!(server["command"].as_str(), Some("ownserp"));
        assert_eq!(
            server["args"].as_array().expect("args")[0].as_str(),
            Some("serve")
        );
        assert_eq!(
            server["env_vars"].as_array().expect("env vars")[0].as_str(),
            Some("SERPER_API_KEY")
        );
        assert!(server.get("env").is_none());
        let remote = toml_body(&http());
        let server = remote["mcp_servers"]["ownserp"].as_table().expect("server");
        assert_eq!(server["url"].as_str(), Some(URL));
        assert_eq!(
            server["bearer_token_env_var"].as_str(),
            Some("OWNSERP_BEARER_TOKEN")
        );
        let entry = render(Client::Codex, "ownserp", &stdio("ownserp")).expect("entry");
        assert!(
            entry
                .body
                .starts_with("[mcp_servers.ownserp]\ncommand = \"ownserp\"\n")
        );
    }

    #[test]
    fn cursor_reads_both_secrets_from_the_environment() {
        assert_eq!(
            json_body(Client::Cursor, &stdio("ownserp")),
            json!({ "mcpServers": { "ownserp": {
                "command": "ownserp",
                "args": ["serve"],
                "env": { "SERPER_API_KEY": "${env:SERPER_API_KEY}" }
            } } })
        );
        assert_eq!(
            json_body(Client::Cursor, &http()),
            json!({ "mcpServers": { "ownserp": {
                "url": URL,
                "headers": { "Authorization": "Bearer ${env:OWNSERP_BEARER_TOKEN}" }
            } } })
        );
    }

    #[test]
    fn vscode_uses_the_servers_key_and_typed_entries() {
        assert_eq!(
            json_body(Client::Vscode, &stdio("ownserp")),
            json!({ "servers": { "ownserp": {
                "type": "stdio",
                "command": "ownserp",
                "args": ["serve"],
                "env": { "SERPER_API_KEY": "${env:SERPER_API_KEY}" }
            } } })
        );
        assert_eq!(
            json_body(Client::Vscode, &http()),
            json!({ "servers": { "ownserp": {
                "type": "http",
                "url": URL,
                "headers": { "Authorization": "Bearer ${env:OWNSERP_BEARER_TOKEN}" }
            } } })
        );
    }

    #[test]
    fn windsurf_marks_the_http_transport() {
        assert_eq!(
            json_body(Client::Windsurf, &stdio("ownserp")),
            json!({ "mcpServers": { "ownserp": {
                "command": "ownserp",
                "args": ["serve"],
                "env": { "SERPER_API_KEY": "${env:SERPER_API_KEY}" }
            } } })
        );
        assert_eq!(
            json_body(Client::Windsurf, &http()),
            json!({ "mcpServers": { "ownserp": {
                "transport": "http",
                "url": URL,
                "headers": { "Authorization": "Bearer ${env:OWNSERP_BEARER_TOKEN}" }
            } } })
        );
    }

    #[test]
    fn zed_uses_context_servers_with_placeholders() {
        assert_eq!(
            json_body(Client::Zed, &stdio("ownserp")),
            json!({ "context_servers": { "ownserp": {
                "command": "ownserp",
                "args": ["serve"],
                "env": { "SERPER_API_KEY": "your key" }
            } } })
        );
        assert_eq!(
            json_body(Client::Zed, &http()),
            json!({ "context_servers": { "ownserp": {
                "url": URL,
                "headers": { "Authorization": "Bearer your token" }
            } } })
        );
        let note = render(Client::Zed, "ownserp", &http()).expect("entry").note;
        assert!(note.contains("replace \"your token\""), "{note}");
    }

    #[test]
    fn command_code_prints_the_add_json_command() {
        assert_eq!(
            command_code_body(&stdio("ownserp")),
            json!({ "type": "stdio", "command": "ownserp", "args": ["serve"] })
        );
        assert_eq!(
            command_code_body(&http()),
            json!({
                "type": "http",
                "url": URL,
                "headers": { "Authorization": "Bearer ${OWNSERP_BEARER_TOKEN}" }
            })
        );
        let entry =
            render(Client::CommandCode, "ownserp", &stdio("/opt/it's/ownserp")).expect("entry");
        assert!(
            entry.body.contains("/opt/it'\\''s/ownserp"),
            "{}",
            entry.body
        );
    }

    #[test]
    fn the_readme_command_code_line_is_reproduced_exactly() {
        let entry = render(Client::CommandCode, "ownserp", &stdio("ownserp")).expect("entry");
        assert_eq!(
            entry.body,
            "commandcode mcp add-json --scope project ownserp '{\"type\":\"stdio\",\"command\":\"ownserp\",\"args\":[\"serve\"]}'\n"
        );
    }

    #[test]
    fn a_custom_name_and_command_reach_every_client() {
        for client in Client::value_variants() {
            let transport = stdio("/opt/ownserp/bin/ownserp");
            let entry = render(*client, "search-2", &transport).expect("entry");
            assert!(entry.body.contains("search-2"), "{client:?}");
            assert!(
                entry.body.contains("/opt/ownserp/bin/ownserp"),
                "{client:?}"
            );
            assert!(!entry.note.is_empty());
        }
    }

    #[test]
    fn no_entry_holds_a_secret_value() {
        for client in Client::value_variants() {
            for transport in [stdio("ownserp"), http()] {
                let Ok(entry) = render(*client, "ownserp", &transport) else {
                    continue;
                };
                let body = entry.body;
                let keyed =
                    body.contains("SERPER_API_KEY") || body.contains("OWNSERP_BEARER_TOKEN");
                let placeholder =
                    body.contains(KEY_PLACEHOLDER) || body.contains(TOKEN_PLACEHOLDER);
                let inherited = client.profile().secrets == Secrets::Inherited
                    && matches!(transport, Transport::Stdio { .. });
                assert!(keyed || placeholder || inherited, "{client:?}: {body}");
            }
        }
    }

    #[test]
    fn bad_names_urls_and_commands_exit_two() {
        for name in ["", "has space", "dot.name", "quote\"", &"x".repeat(65)] {
            let error = render(Client::Cursor, name, &stdio("ownserp")).expect_err("name");
            assert_eq!(exit_code(&error), Some(2), "{name:?}");
        }
        for url in [
            "ftp://host/mcp",
            "http://",
            "https://host/a b",
            "localhost:8777",
            "http://search.example.com/mcp",
            "http://localhost.example.com/mcp",
            "http://127.0.0.1.example.com/mcp",
            "http://user@127.0.0.1:8777/mcp",
            "http://172.32.0.1/mcp",
            "http://172.15.255.255/mcp",
            "http://192.169.1.2/mcp",
            "http://11.0.0.1/mcp",
            "http://8.8.8.8/mcp",
            "http://0.0.0.0:8777/mcp",
            "http://10.0.0.1.evil.com/mcp",
            "http://0x0a000001/mcp",
            "http://010.0.0.1/mcp",
            "http://10.0.0.01/mcp",
            "http://10.1/mcp",
            "http://10.0.0.256/mcp",
            "http://10.0.0.5:8777:1/mcp",
            "http://10.0.0.5:/mcp",
            "http://10.0.0.5:123456/mcp",
            "http://10.0.0.5:80a/mcp",
            "http://[2001:db8::1]/mcp",
            "http://[::ffff:10.0.0.1]/mcp",
            "http://[fd00::10.0.0.1]/mcp",
            "http://[fe80::1%25en0]:8777/mcp",
            "http://[fe80::1%en0]/mcp",
            "http://[0fd00::1]/mcp",
            "http://[fd00::1/mcp",
            "http://[fd00::1]evil.com/mcp",
            "http://[::1]evil.com/mcp",
            "http://[fec0::1]/mcp",
            "http://example.com",
            "http://localhost.localdomain/mcp",
            "http://ownserp.local/mcp",
            "http://ownserp.internal:8777/mcp",
            "http://user@10.0.0.5:8777/mcp",
        ] {
            let error = transport_of(Client::Cursor, None, Some(url.to_owned()), || {
                Ok(PathBuf::new())
            })
            .expect_err("url");
            assert_eq!(exit_code(&error), Some(2), "{url}");
        }
        for url in [
            "http://127.0.0.1:8777/mcp",
            "http://localhost:8777/mcp",
            "http://LOCALHOST/mcp",
            "http://[::1]:8777/mcp",
            "https://search.example.com/mcp",
            "https://10.0.0.1.evil.com/mcp",
            "http://10.0.0.5:8777",
            "http://10.0.0.5:8777/mcp",
            "http://10.255.255.255/mcp",
            "http://192.168.1.2",
            "http://192.168.0.1:8777/mcp?x=1",
            "http://172.16.0.1",
            "http://172.31.255.254:8777/mcp",
            "http://169.254.1.1",
            "http://[fd00::1]:8777",
            "http://[FD00::1]:8777/mcp",
            "http://[fc00::1]/mcp",
            "http://[fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]/mcp",
            "http://[fe80::1]:8777/mcp",
            "http://[febf::1]/mcp",
        ] {
            assert!(
                transport_of(Client::Cursor, None, Some(url.to_owned()), || Ok(
                    PathBuf::new()
                ))
                .is_ok(),
                "{url}"
            );
        }
        let error = transport_of(Client::Cursor, Some(String::new()), None, || {
            Ok(PathBuf::new())
        })
        .expect_err("command");
        assert_eq!(exit_code(&error), Some(2));
        assert_eq!(
            transport_of(Client::Cursor, None, None, || Ok(PathBuf::new())).expect("default"),
            stdio("ownserp")
        );
    }

    #[test]
    fn the_plain_http_refusal_names_every_accepted_form() {
        let error = validate_url("http://example.com/mcp").expect_err("refused");
        let message = format!("{error:#}");
        for part in ["https://", "loopback address", "private IP literal"] {
            assert!(message.contains(part), "{message}");
        }
    }

    #[test]
    fn the_flags_parse_and_command_conflicts_with_url() {
        #[derive(Debug, Parser)]
        struct Probe {
            #[command(flatten)]
            args: McpConfigArgs,
        }
        let names: Vec<String> = Client::value_variants()
            .iter()
            .filter_map(|client| client.to_possible_value())
            .map(|value| value.get_name().to_owned())
            .collect();
        assert_eq!(
            names,
            [
                "claude-code",
                "claude-desktop",
                "codex",
                "cursor",
                "vscode",
                "windsurf",
                "zed",
                "command-code"
            ]
        );
        let parsed = Probe::try_parse_from([
            "probe",
            "--client",
            "codex",
            "--name",
            "serp",
            "--command",
            "/bin/ownserp",
        ])
        .expect("parse");
        assert_eq!(parsed.args.client, Client::Codex);
        assert_eq!(parsed.args.name, "serp");
        assert_eq!(parsed.args.command.as_deref(), Some("/bin/ownserp"));
        let defaults = Probe::try_parse_from(["probe", "--client", "zed"]).expect("parse");
        assert_eq!(defaults.args.name, "ownserp");
        let refused = |words: &[&str]| {
            Probe::try_parse_from(std::iter::once("probe").chain(words.iter().copied()))
                .expect_err("refused")
                .kind()
        };
        assert_eq!(
            refused(&["--client", "cursor", "--url", URL, "--command", "/bin/x"]),
            ErrorKind::ArgumentConflict
        );
        assert_eq!(refused(&["--client", "emacs"]), ErrorKind::InvalidValue);
        assert_eq!(refused(&["--tool", "zed"]), ErrorKind::UnknownArgument);
        assert_eq!(
            refused(&["--client", "zed", "--http", URL]),
            ErrorKind::UnknownArgument
        );
    }

    #[test]
    fn the_command_defaults_per_client_and_is_checked_per_client() {
        assert_eq!(
            default_command(Client::Cursor, || Err(io::Error::other("unused"))).expect("default"),
            "ownserp"
        );
        assert_eq!(
            default_command(Client::ClaudeDesktop, || Ok(PathBuf::from("/opt/ownserp")))
                .expect("binary"),
            "/opt/ownserp"
        );
        let error = default_command(Client::ClaudeDesktop, || Err(io::Error::other("gone")))
            .expect_err("no binary");
        assert!(error.to_string().contains("--command"), "{error}");
        assert_eq!(exit_code(&error), Some(2));
        let error = validate_command(Client::Zed, "own\nserp").expect_err("control");
        assert_eq!(exit_code(&error), Some(2));
        assert!(error.to_string().contains("--command"), "{error}");
        let error = validate_command(Client::ClaudeDesktop, "ownserp").expect_err("relative");
        assert!(error.to_string().contains("absolute path"), "{error}");
        assert!(validate_command(Client::ClaudeDesktop, "/opt/ownserp").is_ok());
        assert!(validate_command(Client::Zed, "ownserp").is_ok());
    }

    #[test]
    fn each_note_names_the_destination_and_the_secret_step() {
        let codex = note(Client::Codex, &stdio("ownserp"));
        assert!(
            codex.starts_with("add it to ~/.codex/config.toml"),
            "{codex}"
        );
        assert!(
            codex.contains("env_vars passes SERPER_API_KEY from the environment Codex starts with"),
            "{codex}"
        );
        let codex = note(Client::Codex, &http());
        assert!(
            codex.contains("set OWNSERP_BEARER_TOKEN where Codex starts"),
            "{codex}"
        );
        assert!(codex.contains("ownserp token create <name>"), "{codex}");
        let claude = note(Client::ClaudeCode, &stdio("ownserp"));
        assert!(
            claude.contains("Claude Code passes its own environment to the server"),
            "{claude}"
        );
        let cursor = note(Client::Cursor, &stdio("ownserp"));
        assert!(
            cursor.contains("reads SERPER_API_KEY from the environment Cursor starts with"),
            "{cursor}"
        );
        for client in Client::value_variants() {
            let profile = client.profile();
            for transport in [stdio("ownserp"), http()] {
                let text = note(*client, &transport);
                assert!(text.starts_with(profile.destination), "{client:?}: {text}");
            }
        }
    }

    #[test]
    fn write_adds_the_entry_to_a_codex_toml_file_and_keeps_the_rest() {
        let base = scratch_folder("mcp-config", "codex-write");
        let file = base.join("config.toml");
        let original = concat!(
            "model = \"o4\" # mine\n",
            "\n",
            "[mcp_servers.other]\n",
            "command = \"other\"\n",
        );
        std::fs::write(&file, original).expect("seed");
        let outcome = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("ownserp"),
            &file,
            WriteMode::Merge,
            false,
        )
        .expect("write");
        assert_eq!(outcome.change, WriteChange::Updated);
        let text = std::fs::read_to_string(&file).expect("read");
        assert!(text.starts_with(original), "{text}");
        let document: toml::Table = toml::from_str(&text).expect("toml");
        assert_eq!(document["model"].as_str(), Some("o4"));
        assert_eq!(
            document["mcp_servers"]["other"]["command"].as_str(),
            Some("other")
        );
        let entry = &document["mcp_servers"]["ownserp"];
        assert_eq!(entry["command"].as_str(), Some("ownserp"));
        assert_eq!(entry["args"][0].as_str(), Some("serve"));
        assert_eq!(entry["env_vars"][0].as_str(), Some("SERPER_API_KEY"));
        assert_eq!(leftover_temporaries(&base), 0);
        let again = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("ownserp"),
            &file,
            WriteMode::Merge,
            false,
        )
        .expect("again");
        assert_eq!(again.change, WriteChange::Unchanged);
        assert!(again.line().contains("already current"), "{}", again.line());
        assert_eq!(std::fs::read_to_string(&file).expect("read"), text);
    }

    #[test]
    fn write_adds_the_entry_to_a_cursor_json_file_and_keeps_the_rest() {
        let base = scratch_folder("mcp-config", "cursor-write");
        let file = base.join("mcp.json");
        let original = json!({
            "theme": "dark",
            "mcpServers": {
                "other": { "command": "other" },
                "ownserp": {
                    "command": "/old/ownserp",
                    "disabled": false,
                    "env": {
                        "OWNSERP_LEDGER_DIR": "/srv/ownserp/ledger",
                        "SERPER_API_KEY": "sk-literal-key"
                    }
                }
            }
        });
        let original_text = serde_json::to_string_pretty(&original).expect("text");
        std::fs::write(&file, &original_text).expect("seed");
        let outcome = write_entry(
            Client::Cursor,
            "ownserp",
            &stdio("ownserp"),
            &file,
            WriteMode::Merge,
            false,
        )
        .expect("write");
        assert_eq!(outcome.change, WriteChange::Updated);
        assert!(outcome.line().starts_with("updated the ownserp entry in "));
        let text = std::fs::read_to_string(&file).expect("read");
        assert!(!text.contains("sk-literal-key"), "{text}");
        let document: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(document["theme"], "dark");
        assert_eq!(
            document["mcpServers"]["other"],
            json!({ "command": "other" })
        );
        assert_eq!(
            document["mcpServers"]["ownserp"],
            json!({
                "command": "ownserp",
                "args": ["serve"],
                "env": {
                    "OWNSERP_LEDGER_DIR": "/srv/ownserp/ledger",
                    "SERPER_API_KEY": "${env:SERPER_API_KEY}"
                },
                "disabled": false
            })
        );
        assert_eq!(leftover_temporaries(&base), 0);
        let http_file = base.join("http.json");
        let old_http = json!({ "mcpServers": { "ownserp": {
            "url": "https://old.example.com/mcp",
            "headers": { "Authorization": "Bearer literal-token", "X-Team": "search" }
        } } });
        std::fs::write(&http_file, old_http.to_string()).expect("seed");
        write_entry(
            Client::Cursor,
            "ownserp",
            &http(),
            &http_file,
            WriteMode::Merge,
            false,
        )
        .expect("http");
        let text = std::fs::read_to_string(&http_file).expect("read");
        assert!(!text.contains("literal-token"), "{text}");
        let document: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(
            document["mcpServers"]["ownserp"]["headers"],
            json!({ "X-Team": "search", "Authorization": "Bearer ${env:OWNSERP_BEARER_TOKEN}" })
        );
    }

    #[test]
    fn write_creates_a_missing_file_without_a_placeholder_secret() {
        let base = scratch_folder("mcp-config", "desktop-write");
        let file = base.join("Claude").join("claude_desktop_config.json");
        let outcome = write_entry(
            Client::ClaudeDesktop,
            "ownserp",
            &stdio("/opt/ownserp"),
            &file,
            WriteMode::Merge,
            false,
        )
        .expect("write");
        assert_eq!(outcome.change, WriteChange::Created);
        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&file).expect("read")).expect("json");
        assert_eq!(
            document,
            json!({ "mcpServers": { "ownserp": { "command": "/opt/ownserp", "args": ["serve"] } } })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).expect("meta").permissions().mode();
            assert_eq!(mode & 0o077, 0, "the new file is open to others");
        }
        let note = write_note(Client::ClaudeDesktop, &stdio("/opt/ownserp"));
        assert!(note.contains("ownserp config set-api-key"), "{note}");
        let error = write_entry(
            Client::ClaudeDesktop,
            "ownserp",
            &http(),
            &file,
            WriteMode::Merge,
            false,
        )
        .expect_err("http refused");
        assert_eq!(exit_code(&error), Some(2));
    }

    #[test]
    fn write_refuses_an_entry_shape_it_does_not_manage_and_leaves_the_file() {
        let base = scratch_folder("mcp-config", "refused-shape");
        for (client, name, text) in [
            (
                Client::Cursor,
                "mcp.json",
                "{\"mcpServers\": {\"ownserp\": \"x\"}}",
            ),
            (
                Client::Codex,
                "config.toml",
                "[mcp_servers]\nownserp = { command = \"x\" }\n",
            ),
            (Client::CommandCode, "broken.json", "{\"mcpServers\": "),
        ] {
            let file = base.join(name);
            std::fs::write(&file, text).expect("seed");
            let error = write_entry(
                client,
                "ownserp",
                &stdio("ownserp"),
                &file,
                WriteMode::Merge,
                false,
            )
            .expect_err("refused");
            assert_eq!(exit_code(&error), Some(2), "{error}");
            assert!(
                error.to_string().contains("edit the file by hand"),
                "{error}"
            );
            assert_eq!(std::fs::read_to_string(&file).expect("read"), text);
        }
    }

    #[test]
    fn write_finds_each_client_config_file_and_refuses_the_rest() {
        let home = std::env::temp_dir().join("ownserp-mcp-home");
        let codex_home = std::env::temp_dir().join("ownserp-codex-home");
        let root = std::env::temp_dir().join("ownserp-project");
        let project = ClientScope::Project(root.clone());
        let user = ClientScope::User;
        let env = |name: &str| (name == "HOME").then(|| home.display().to_string());
        let found = |client: Client, scope: &ClientScope| config_file(client, scope, &env);
        assert_eq!(
            found(Client::Codex, &user).expect("codex"),
            home.join(".codex").join("config.toml")
        );
        let with_codex_home = |name: &str| match name {
            "CODEX_HOME" => Some(codex_home.display().to_string()),
            _ => env(name),
        };
        assert_eq!(
            config_file(Client::Codex, &user, &with_codex_home).expect("codex home"),
            codex_home.join("config.toml")
        );
        assert_eq!(
            found(Client::Codex, &project).expect("codex project"),
            root.join(".codex").join("config.toml")
        );
        assert_eq!(
            found(Client::Cursor, &user).expect("cursor"),
            home.join(".cursor").join("mcp.json")
        );
        assert_eq!(
            found(Client::Cursor, &project).expect("cursor project"),
            root.join(".cursor").join("mcp.json")
        );
        assert_eq!(
            found(Client::CommandCode, &user).expect("command code"),
            home.join(".commandcode").join("mcp.json")
        );
        assert_eq!(
            found(Client::CommandCode, &project).expect("command code project"),
            root.join(".mcp.json")
        );
        #[cfg(not(windows))]
        assert!(
            found(Client::ClaudeDesktop, &user)
                .expect("desktop")
                .ends_with("Claude/claude_desktop_config.json")
        );
        let error = found(Client::ClaudeDesktop, &project).expect_err("desktop project");
        assert_eq!(exit_code(&error), Some(2));
        assert_eq!(
            found(Client::ClaudeCode, &project).expect("claude code project"),
            root.join(".mcp.json")
        );
        for client in [
            Client::ClaudeCode,
            Client::Vscode,
            Client::Windsurf,
            Client::Zed,
        ] {
            let error = found(client, &user).expect_err("not writable");
            assert_eq!(exit_code(&error), Some(2));
            assert!(error.to_string().contains(WRITABLE_CLIENTS), "{error}");
        }
        let error = config_file(Client::Cursor, &user, &|_: &str| None).expect_err("no home");
        assert_eq!(exit_code(&error), Some(2));
        assert!(error.to_string().contains("--scope project"), "{error}");
    }

    fn runnable_file(folder: &Path, name: &str) -> PathBuf {
        let path = folder.join(name);
        std::fs::write(&path, "#!/bin/sh\n").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        path
    }

    #[test]
    fn only_if_missing_keeps_an_existing_entry_and_writes_a_missing_one() {
        let base = scratch_folder("mcp-config", "only-if-missing");
        let custom = runnable_file(&base, "custom-ownserp");
        let codex = base.join("config.toml");
        let codex_text = format!(
            "[mcp_servers.ownserp]\ncommand = '{}'\nargs = [\"serve\"]\n",
            custom.display()
        );
        std::fs::write(&codex, &codex_text).expect("seed");
        let kept = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("/new/ownserp"),
            &codex,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect("kept");
        assert_eq!(kept.change, WriteChange::Kept);
        assert!(
            kept.line().starts_with("kept the existing ownserp entry"),
            "{}",
            kept.line()
        );
        assert_eq!(std::fs::read_to_string(&codex).expect("read"), codex_text);

        let cursor = base.join("mcp.json");
        let cursor_text =
            json!({ "mcpServers": { "ownserp": { "command": custom.display().to_string() } } })
                .to_string();
        std::fs::write(&cursor, &cursor_text).expect("seed");
        let kept = write_entry(
            Client::Cursor,
            "ownserp",
            &stdio("/new/ownserp"),
            &cursor,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect("kept");
        assert_eq!(kept.change, WriteChange::Kept);
        assert_eq!(std::fs::read_to_string(&cursor).expect("read"), cursor_text);

        let other = base.join("other.json");
        std::fs::write(
            &other,
            json!({ "mcpServers": { "other": { "command": "x" } } }).to_string(),
        )
        .expect("seed");
        let written = write_entry(
            Client::Cursor,
            "ownserp",
            &stdio("/new/ownserp"),
            &other,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect("written");
        assert_eq!(written.change, WriteChange::Updated);
        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&other).expect("read")).expect("json");
        assert_eq!(document["mcpServers"]["ownserp"]["command"], "/new/ownserp");
        assert_eq!(document["mcpServers"]["other"]["command"], "x");

        let created = base.join("fresh").join("config.toml");
        let written = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("/new/ownserp"),
            &created,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect("created");
        assert_eq!(written.change, WriteChange::Created);
    }

    #[test]
    fn only_if_missing_refuses_an_entry_whose_command_is_gone() {
        let base = scratch_folder("mcp-config", "dead-command");
        let file = base.join("mcp.json");
        let gone = base.join("gone").join("ownserp");
        let text =
            json!({ "mcpServers": { "ownserp": { "command": gone.display().to_string() } } })
                .to_string();
        std::fs::write(&file, &text).expect("seed");
        let error = write_entry(
            Client::Cursor,
            "ownserp",
            &stdio("/new/ownserp"),
            &file,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect_err("refused");
        assert_eq!(exit_code(&error), Some(1));
        let message = error.to_string();
        assert!(message.contains("not an executable file"), "{message}");
        assert!(
            message.contains(
                "ownserp mcp-config --client cursor --write --name ownserp --command '/new/ownserp'"
            ),
            "{message}"
        );
        assert_eq!(std::fs::read_to_string(&file).expect("read"), text);
        let on_path = json!({ "mcpServers": { "ownserp": { "command": "ownserp" } } }).to_string();
        std::fs::write(&file, &on_path).expect("seed");
        let kept = write_entry(
            Client::Cursor,
            "ownserp",
            &stdio("/new/ownserp"),
            &file,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect("a bare command is left to PATH");
        assert_eq!(kept.change, WriteChange::Kept);
    }

    #[test]
    fn dry_run_names_the_change_and_writes_nothing() {
        let base = scratch_folder("mcp-config", "dry-run");
        let file = base.join("config.toml");
        let planned = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("ownserp"),
            &file,
            WriteMode::Merge,
            true,
        )
        .expect("planned");
        assert_eq!(planned.change, WriteChange::Created);
        assert!(
            planned.line().starts_with("dry run: would write"),
            "{}",
            planned.line()
        );
        assert!(!file.exists());
        std::fs::write(&file, "model = \"o4\"\n").expect("seed");
        let planned = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("ownserp"),
            &file,
            WriteMode::Merge,
            true,
        )
        .expect("planned");
        assert!(
            planned.line().starts_with("dry run: would update"),
            "{}",
            planned.line()
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "model = \"o4\"\n"
        );
    }

    #[test]
    fn claude_code_user_scope_names_the_claude_command() {
        let error = claude_code_user_refusal("ownserp", &stdio("/opt/ownserp"));
        assert_eq!(exit_code(&error), Some(2));
        let message = error.to_string();
        assert!(message.contains("--scope project"), "{message}");
        assert!(
            message.contains("claude mcp add-json --scope user ownserp '{"),
            "{message}"
        );
        assert!(message.contains("/opt/ownserp"), "{message}");
    }

    #[test]
    fn the_write_flags_parse_and_scope_needs_write() {
        #[derive(Debug, Parser)]
        struct Probe {
            #[command(flatten)]
            args: McpConfigArgs,
        }
        let parsed = Probe::try_parse_from([
            "probe", "--client", "codex", "--write", "--scope", "project",
        ])
        .expect("parse");
        assert!(parsed.args.write);
        assert!(!parsed.args.only_if_missing);
        assert_eq!(parsed.args.scope, Some(ScopeChoice::Project));
        let missing_only =
            Probe::try_parse_from(["probe", "--client", "codex", "--write", "--only-if-missing"])
                .expect("parse");
        assert!(missing_only.args.only_if_missing);
        let without_write =
            Probe::try_parse_from(["probe", "--client", "codex", "--only-if-missing"])
                .expect_err("refused");
        assert_eq!(without_write.kind(), ErrorKind::MissingRequiredArgument);
        let dry_run = Probe::try_parse_from(["probe", "--client", "codex", "--write", "--dry-run"])
            .expect("parse");
        assert!(dry_run.args.dry_run);
        let dry_without_write = Probe::try_parse_from(["probe", "--client", "codex", "--dry-run"])
            .expect_err("refused");
        assert_eq!(dry_without_write.kind(), ErrorKind::MissingRequiredArgument);
        let refused = Probe::try_parse_from(["probe", "--client", "codex", "--scope", "user"])
            .expect_err("refused");
        assert_eq!(refused.kind(), ErrorKind::MissingRequiredArgument);
    }
}
