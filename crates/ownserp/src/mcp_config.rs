use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use clap::{Args, ValueEnum};
use ownserp_core::API_KEY_ENV;
use ownserp_core::serde_json::{self, Map, Value, json};

use crate::exit::CommandExit;
use crate::output::{report, write_output};

const DEFAULT_NAME: &str = "ownserp";
const DEFAULT_COMMAND: &str = "ownserp";
const BEARER_TOKEN_VAR: &str = "OWNSERP_BEARER_TOKEN";
const KEY_PLACEHOLDER: &str = "your key";
const TOKEN_PLACEHOLDER: &str = "your token";
const COMMAND_CODE_PREFIX: &str = "commandcode mcp add-json --scope project";
const MAX_NAME_LENGTH: usize = 64;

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

fn render(client: Client, name: &str, transport: &Transport) -> anyhow::Result<Entry> {
    validate_name(name)?;
    if client == Client::ClaudeDesktop && matches!(transport, Transport::Http { .. }) {
        return Err(CommandExit::usage(
            "claude_desktop_config.json holds stdio servers only; drop --url to print the stdio entry",
        ));
    }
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
}
