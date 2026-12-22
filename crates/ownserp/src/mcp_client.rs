use clap::ValueEnum;
use ownserp_core::API_KEY_ENV;
use ownserp_core::serde_json::{Map, Value, json};

use crate::exit::CommandExit;

const BEARER_TOKEN_VAR: &str = "OWNSERP_BEARER_TOKEN";
pub(crate) const KEY_PLACEHOLDER: &str = "your key";
pub(crate) const TOKEN_PLACEHOLDER: &str = "your token";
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Transport {
    Stdio { command: String },
    Http { url: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Secrets {
    Inherited,
    Forwarded,
    EnvReference,
    Placeholder,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct JsonShape {
    pub(crate) servers_key: &'static str,
    has_stdio_type: bool,
    http_marker: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Profile {
    pub(crate) label: &'static str,
    pub(crate) destination: &'static str,
    pub(crate) secrets: Secrets,
    pub(crate) shape: JsonShape,
}

const fn shape(
    servers_key: &'static str,
    has_stdio_type: bool,
    http_marker: Option<&'static str>,
) -> JsonShape {
    JsonShape {
        servers_key,
        has_stdio_type,
        http_marker,
    }
}

impl Client {
    pub(crate) fn flag_name(self) -> String {
        self.to_possible_value()
            .map_or_else(String::new, |value| value.get_name().to_owned())
    }

    pub(crate) const fn profile(self) -> Profile {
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

    pub(crate) fn key_note(self, label: &str) -> String {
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

    pub(crate) fn token_note(self, label: &str) -> String {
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

pub(crate) fn validate_name(name: &str) -> anyhow::Result<()> {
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

pub(crate) fn refuse_desktop_http(client: Client, transport: &Transport) -> anyhow::Result<()> {
    if client == Client::ClaudeDesktop && matches!(transport, Transport::Http { .. }) {
        return Err(CommandExit::usage(
            "claude_desktop_config.json holds stdio servers only; drop --url to print the stdio entry",
        ));
    }
    Ok(())
}

pub(crate) fn server_entry(client: Client, transport: &Transport) -> Value {
    let Profile { secrets, shape, .. } = client.profile();
    let mut entry = Map::new();
    match transport {
        Transport::Stdio { command } => {
            if shape.has_stdio_type {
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

pub(crate) fn codex_table(name: &str, transport: &Transport) -> String {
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

pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::Transport;
    use crate::exit::CommandExit;

    pub(crate) const URL: &str = "https://search.example.com/mcp";

    pub(crate) fn stdio(command: &str) -> Transport {
        Transport::Stdio {
            command: command.to_owned(),
        }
    }

    pub(crate) fn http() -> Transport {
        Transport::Http {
            url: URL.to_owned(),
        }
    }

    pub(crate) fn exit_code(error: &anyhow::Error) -> Option<u8> {
        error.downcast_ref::<CommandExit>().map(|exit| exit.code)
    }
}
