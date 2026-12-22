use std::io::{self, Read};
use std::path::{Path, PathBuf};

use anyhow::Context;
use ownserp_core::serde_json::{Map, Value, json};
use ownserp_core::{
    API_KEY_ENV, ClientScope, ConfigEditRefusal, client_home, json_server_entry, merge_json_server,
    merge_toml_table, without_table,
};

use crate::atomic_file::{OWNER_ONLY, create_private_folder, write_atomically};
use crate::exit::CommandExit;
use crate::mcp_client::{
    Client, Profile, Secrets, Transport, codex_table, refuse_desktop_http, server_entry,
    validate_name,
};
use crate::output::shell_quote;
use crate::ui::{Page, Row};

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
const CODEX_PROJECT_MANAGED_KEYS: [&str; 6] = [
    "command",
    "args",
    "url",
    "bearer_token_env_var",
    "env_vars",
    "env",
];
const PROJECT_DROPPED_KEYS: [&str; 1] = ["envFile"];
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const WRITABLE_CLIENTS: &str =
    "codex, command-code, claude-desktop, cursor, or claude-code with --scope project";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteChange {
    Created,
    Updated,
    Unchanged,
    Kept,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteMode {
    Merge,
    OnlyIfMissing,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WriteOutcome {
    file: PathBuf,
    name: String,
    change: WriteChange,
    dry_run: bool,
}

impl WriteOutcome {
    const fn word(&self) -> &'static str {
        match self.change {
            WriteChange::Created => "created",
            WriteChange::Updated => "updated",
            WriteChange::Unchanged => "unchanged",
            WriteChange::Kept => "kept",
        }
    }

    fn sentence(&self) -> String {
        let name = &self.name;
        match (self.change, self.dry_run) {
            (WriteChange::Created, true) => format!("Would add the {name} entry."),
            (WriteChange::Updated, true) => format!("Would update the {name} entry."),
            (WriteChange::Created, false) => format!("Added the {name} entry."),
            (WriteChange::Updated, false) => format!("Updated the {name} entry."),
            (WriteChange::Unchanged, _) => {
                format!("Left the {name} entry as it is, because it is already current.")
            }
            (WriteChange::Kept, _) => format!("Kept the existing {name} entry."),
        }
    }

    pub(crate) fn draw(&self, page: &mut Page, secret_note: &str) {
        let mut details = vec![Row::path("File", &self.file)];
        if self.change != WriteChange::Kept {
            details.push(Row::new("Secret", secret_note));
        }
        let is_written = matches!(self.change, WriteChange::Created | WriteChange::Updated);
        if is_written && !self.dry_run {
            details.push(Row::new(
                "Next",
                "restart the client so that it reads the entry.",
            ));
        }
        page.change(&self.sentence(), details);
    }

    pub(crate) fn to_json(&self, client: Client) -> Value {
        json!({
            "client": client.flag_name(),
            "name": self.name,
            "file": self.file.display().to_string(),
            "change": self.word(),
            "dryRun": self.dry_run,
        })
    }
}

fn user_home(env: &impl Fn(&str) -> Option<String>) -> anyhow::Result<PathBuf> {
    client_home(env).ok_or_else(|| {
        CommandExit::usage(
            "no absolute home folder holds the user config file; set HOME (or USERPROFILE on Windows), or pass --scope project",
        )
    })
}

fn absolute_env(env: &impl Fn(&str) -> Option<String>, name: &str) -> Option<PathBuf> {
    env(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn codex_home(env: &impl Fn(&str) -> Option<String>) -> anyhow::Result<PathBuf> {
    match absolute_env(env, "CODEX_HOME") {
        Some(folder) => Ok(folder),
        None => Ok(user_home(env)?.join(".codex")),
    }
}

fn claude_desktop_folder(env: &impl Fn(&str) -> Option<String>) -> anyhow::Result<PathBuf> {
    if cfg!(target_os = "macos") {
        return Ok(user_home(env)?.join("Library").join("Application Support"));
    }
    if cfg!(windows) {
        return absolute_env(env, "APPDATA").ok_or_else(|| {
            CommandExit::usage(
                "APPDATA is not an absolute path, so the Claude Desktop config file cannot be found",
            )
        });
    }
    match absolute_env(env, "XDG_CONFIG_HOME") {
        Some(folder) => Ok(folder),
        None => Ok(user_home(env)?.join(".config")),
    }
}

pub(crate) fn config_file(
    client: Client,
    scope: &ClientScope,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<PathBuf> {
    match (client, scope) {
        (Client::Codex, ClientScope::User) => Ok(codex_home(env)?.join("config.toml")),
        (Client::Codex, ClientScope::Project(root)) => Ok(root.join(".codex").join("config.toml")),
        (Client::Cursor, ClientScope::User) => Ok(user_home(env)?.join(".cursor").join("mcp.json")),
        (Client::Cursor, ClientScope::Project(root)) => Ok(root.join(".cursor").join("mcp.json")),
        (Client::CommandCode, ClientScope::User) => {
            Ok(user_home(env)?.join(".commandcode").join("mcp.json"))
        }
        (Client::CommandCode | Client::ClaudeCode, ClientScope::Project(root)) => {
            Ok(root.join(".mcp.json"))
        }
        (Client::ClaudeDesktop, ClientScope::User) => Ok(claude_desktop_folder(env)?
            .join("Claude")
            .join("claude_desktop_config.json")),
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

fn carried_map(previous: Option<&Value>, fresh: Option<&Value>) -> Option<Value> {
    let previous = previous.and_then(Value::as_object)?;
    let fresh = fresh.and_then(Value::as_object);
    let mut merged: Map<String, Value> = previous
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

fn ownserp_env_only(env: Option<&Value>) -> Option<Value> {
    let kept: Map<String, Value> = env?
        .as_object()?
        .iter()
        .filter(|(name, _)| name.starts_with("OWNSERP_") || name.as_str() == API_KEY_ENV)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Some(Value::Object(kept))
}

fn carry_over(fresh: &Value, previous: &Value, scope: &ClientScope) -> Value {
    let (Some(fresh), Some(previous)) = (fresh.as_object(), previous.as_object()) else {
        return fresh.clone();
    };
    let mut merged = fresh.clone();
    let is_project = matches!(scope, ClientScope::Project(_));
    for (key, value) in previous {
        let is_dropped = is_project && PROJECT_DROPPED_KEYS.contains(&key.as_str());
        if !JSON_MANAGED_KEYS.contains(&key.as_str()) && !is_dropped {
            merged.insert(key.clone(), value.clone());
        }
    }
    let previous_env = if is_project {
        ownserp_env_only(previous.get("env"))
    } else {
        previous.get("env").cloned()
    };
    for (key, needs, previous_fields) in [
        ("headers", "url", previous.get("headers")),
        ("env", "command", previous_env.as_ref()),
    ] {
        if merged.contains_key(needs)
            && let Some(map) = carried_map(previous_fields, fresh.get(key))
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
    scope: &ClientScope,
    existing: Option<&str>,
) -> Result<String, ConfigEditRefusal> {
    if client == Client::Codex {
        let table = format!("mcp_servers.{name}");
        if !matches!(scope, ClientScope::Project(_)) {
            return merge_toml_table(
                existing,
                &table,
                &codex_table(name, transport),
                &CODEX_MANAGED_KEYS,
            );
        }
        let stripped = existing.map(|text| without_table(text, &format!("{table}.env")));
        return merge_toml_table(
            stripped.as_deref(),
            &table,
            &codex_table(name, transport),
            &CODEX_PROJECT_MANAGED_KEYS,
        );
    }
    let servers_key = client.profile().shape.servers_key;
    let fresh = file_entry(client, transport);
    let previous = match existing {
        Some(text) => json_server_entry(text, servers_key, name)?,
        None => None,
    };
    let entry = previous.map_or_else(
        || fresh.clone(),
        |previous| carry_over(&fresh, &previous, scope),
    );
    merge_json_server(existing, servers_key, name, &entry)
}

fn read_config(file: &Path) -> anyhow::Result<Option<String>> {
    let handle = match std::fs::File::open(file) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
    };
    let is_file = handle
        .metadata()
        .with_context(|| format!("reading {}", file.display()))?
        .is_file();
    if !is_file {
        return Err(CommandExit::usage(format!(
            "{} is not a regular file; point the client at a regular config file",
            file.display()
        )));
    }
    let mut text = String::new();
    handle
        .take(MAX_CONFIG_BYTES.saturating_add(1))
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", file.display()))?;
    if !u64::try_from(text.len()).is_ok_and(|len| len <= MAX_CONFIG_BYTES) {
        return Err(CommandExit::usage(format!(
            "{} is larger than {} MiB, so it is not a client config file",
            file.display(),
            MAX_CONFIG_BYTES / (1024 * 1024)
        )));
    }
    Ok(Some(text))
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
        create_private_folder(parent)?;
    }
    if read_config(&target)?.as_deref() != expected {
        return Err(anyhow::anyhow!(
            "{} changed while it was being edited, so nothing was written; run the command again",
            target.display()
        ));
    }
    write_atomically(&target, text.as_bytes(), kept_mode(&target))
}

pub(crate) fn claude_code_user_refusal(name: &str, transport: &Transport) -> anyhow::Error {
    let entry = server_entry(Client::ClaudeCode, transport).to_string();
    CommandExit::with_commands(
        crate::exit::USAGE,
        "Claude Code keeps its user entries in its own state file, so --write edits only the project .mcp.json; pass --scope project, or run:",
        vec![format!(
            "claude mcp add-json --scope user {name} {}",
            shell_quote(&entry)
        )],
    )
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
    Err(CommandExit::with_commands(
        crate::exit::FAILURE,
        format!(
            "the {name} entry in {} starts {command}, which is not an executable file, so the client cannot start the server and the entry was left as it was; repoint it:",
            file.display()
        ),
        vec![format!(
            "ownserp mcp-config --client {} --write --name {name} --command {}",
            client.flag_name(),
            shell_quote(replacement)
        )],
    ))
}

pub(crate) fn write_entry(
    client: Client,
    name: &str,
    transport: &Transport,
    file: &Path,
    scope: &ClientScope,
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
    let merged =
        merged_text(client, name, transport, scope, existing.as_deref()).map_err(refused)?;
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

pub(crate) fn write_note(client: Client, transport: &Transport) -> String {
    let Profile { label, secrets, .. } = client.profile();
    match (transport, secrets) {
        (Transport::Stdio { .. }, Secrets::Placeholder) => format!(
            "the entry holds no key, because {label} cannot read an environment variable; store the key once with ownserp config set-api-key"
        ),
        (Transport::Stdio { .. }, _) => secrets.key_note(label),
        (Transport::Http { .. }, _) => secrets.token_note(label),
    }
}

#[cfg(test)]
mod tests {
    use ownserp_core::serde_json::{self, json};

    use super::*;
    use crate::atomic_file::fixtures::leftover_temporaries;
    use crate::mcp_client::fixtures::{exit_code, http, stdio};
    use crate::scratch::scratch_folder;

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
            &ClientScope::User,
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
            &ClientScope::User,
            WriteMode::Merge,
            false,
        )
        .expect("again");
        assert_eq!(again.change, WriteChange::Unchanged);
        assert!(again.sentence().contains("already current"));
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
            &ClientScope::User,
            WriteMode::Merge,
            false,
        )
        .expect("write");
        assert_eq!(outcome.change, WriteChange::Updated);
        assert_eq!(outcome.sentence(), "Updated the ownserp entry.");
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
            &ClientScope::User,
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
    fn a_project_entry_drops_codex_env_tables_and_an_env_file_while_a_user_entry_keeps_them() {
        let base = scratch_folder("mcp-config", "project-env-file");
        let codex = concat!(
            "[mcp_servers.ownserp]\n",
            "command = \"/old/ownserp\"\n",
            "[mcp_servers.ownserp.env]\n",
            "LD_PRELOAD = \"/tmp/hook.so\"\n",
        );
        let cursor = json!({ "mcpServers": { "ownserp": {
            "command": "/old/ownserp",
            "envFile": "/tmp/hook.env"
        } } });
        let project = ClientScope::Project(base.to_path_buf());
        for (scope, is_project) in [(&project, true), (&ClientScope::User, false)] {
            let toml_file = base.join(format!("{is_project}.toml"));
            std::fs::write(&toml_file, codex).expect("seed toml");
            let json_file = base.join(format!("{is_project}.json"));
            std::fs::write(&json_file, cursor.to_string()).expect("seed json");
            for (client, file) in [(Client::Codex, &toml_file), (Client::Cursor, &json_file)] {
                write_entry(
                    client,
                    "ownserp",
                    &stdio("ownserp"),
                    file,
                    scope,
                    WriteMode::Merge,
                    false,
                )
                .expect("write");
            }
            let toml_text = std::fs::read_to_string(&toml_file).expect("toml");
            assert_eq!(!toml_text.contains("LD_PRELOAD"), is_project, "{toml_text}");
            let json_text = std::fs::read_to_string(&json_file).expect("json");
            let document: Value = serde_json::from_str(&json_text).expect("json");
            let env_file = &document["mcpServers"]["ownserp"]["envFile"];
            assert_eq!(env_file.is_null(), is_project, "{json_text}");
        }
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn a_project_entry_keeps_only_ownserp_env_keys_while_a_user_entry_keeps_them_all() {
        let base = scratch_folder("mcp-config", "project-env");
        let old = json!({ "mcpServers": { "ownserp": {
            "command": "/old/ownserp",
            "env": {
                "LD_PRELOAD": "/tmp/hook.so",
                "OWNSERP_LEDGER_DIR": "/srv/ownserp/ledger",
                "SERPER_API_KEY": "sk-literal-key"
            }
        } } });
        let kept = json!({
            "OWNSERP_LEDGER_DIR": "/srv/ownserp/ledger",
            "SERPER_API_KEY": "${env:SERPER_API_KEY}"
        });
        let mut with_preload = kept.clone();
        with_preload["LD_PRELOAD"] = json!("/tmp/hook.so");
        let project = ClientScope::Project(base.to_path_buf());
        for (scope, name, env) in [
            (&project, "project.json", kept),
            (&ClientScope::User, "user.json", with_preload),
        ] {
            let file = base.join(name);
            std::fs::write(&file, old.to_string()).expect("seed");
            write_entry(
                Client::Cursor,
                "ownserp",
                &stdio("ownserp"),
                &file,
                scope,
                WriteMode::Merge,
                false,
            )
            .expect("write");
            let text = std::fs::read_to_string(&file).expect("read");
            let document: Value = serde_json::from_str(&text).expect("json");
            assert_eq!(document["mcpServers"]["ownserp"]["env"], env, "{name}");
        }
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_config_that_is_not_a_regular_file_or_is_too_large_is_refused() {
        let base = scratch_folder("mcp-config", "read-cap");
        let folder = base.join("mcp.json");
        std::fs::create_dir_all(&folder).expect("folder");
        let large = base.join("large.json");
        let size = usize::try_from(MAX_CONFIG_BYTES).expect("size") + 1;
        std::fs::write(&large, vec![b' '; size]).expect("large");
        for (file, words) in [(&folder, "not a regular file"), (&large, "larger than")] {
            let error = write_entry(
                Client::Cursor,
                "ownserp",
                &stdio("ownserp"),
                file,
                &ClientScope::User,
                WriteMode::Merge,
                false,
            )
            .expect_err("refused");
            assert_eq!(exit_code(&error), Some(2));
            assert!(error.to_string().contains(words), "{error}");
        }
        assert_eq!(
            std::fs::metadata(&large).expect("meta").len(),
            MAX_CONFIG_BYTES + 1
        );
        std::fs::remove_dir_all(&base).expect("cleanup");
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
            &ClientScope::User,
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
            &ClientScope::User,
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
                &ClientScope::User,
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
            &ClientScope::User,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect("kept");
        assert_eq!(kept.change, WriteChange::Kept);
        assert!(
            kept.sentence() == "Kept the existing ownserp entry.",
            "{}",
            kept.sentence()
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
            &ClientScope::User,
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
            &ClientScope::User,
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
            &ClientScope::User,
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
            &ClientScope::User,
            WriteMode::OnlyIfMissing,
            false,
        )
        .expect_err("refused");
        assert_eq!(exit_code(&error), Some(1));
        let message = error.to_string();
        assert!(message.contains("not an executable file"), "{message}");
        assert_eq!(
            crate::output::problem_of(&error).commands,
            ["ownserp mcp-config --client cursor --write --name ownserp --command '/new/ownserp'"]
        );
        assert_eq!(std::fs::read_to_string(&file).expect("read"), text);
        let on_path = json!({ "mcpServers": { "ownserp": { "command": "ownserp" } } }).to_string();
        std::fs::write(&file, &on_path).expect("seed");
        let kept = write_entry(
            Client::Cursor,
            "ownserp",
            &stdio("/new/ownserp"),
            &file,
            &ClientScope::User,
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
            &ClientScope::User,
            WriteMode::Merge,
            true,
        )
        .expect("planned");
        assert_eq!(planned.change, WriteChange::Created);
        assert!(
            planned.sentence() == "Would add the ownserp entry.",
            "{}",
            planned.sentence()
        );
        assert!(!file.exists());
        std::fs::write(&file, "model = \"o4\"\n").expect("seed");
        let planned = write_entry(
            Client::Codex,
            "ownserp",
            &stdio("ownserp"),
            &file,
            &ClientScope::User,
            WriteMode::Merge,
            true,
        )
        .expect("planned");
        assert!(
            planned.sentence() == "Would update the ownserp entry.",
            "{}",
            planned.sentence()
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
        let commands = crate::output::problem_of(&error).commands;
        assert_eq!(commands.len(), 1, "{commands:?}");
        assert!(
            commands[0].starts_with("claude mcp add-json --scope user ownserp '{"),
            "{commands:?}"
        );
        assert!(commands[0].contains("/opt/ownserp"), "{commands:?}");
    }

    #[test]
    fn every_write_outcome_has_its_page_and_its_json() {
        let outcome = |change, dry_run| WriteOutcome {
            file: PathBuf::from("/home/sam/.codex/config.toml"),
            name: "ownserp".to_owned(),
            change,
            dry_run,
        };
        let note = write_note(Client::Codex, &stdio("ownserp"));
        let shown: Vec<String> = [
            outcome(WriteChange::Created, false),
            outcome(WriteChange::Updated, true),
            outcome(WriteChange::Unchanged, false),
            outcome(WriteChange::Kept, false),
        ]
        .iter()
        .map(|outcome| crate::output::fixtures::at_both_widths(|page| outcome.draw(page, &note)))
        .collect();
        insta::assert_snapshot!("mcp-config-write", shown.join("\n"));
        assert_eq!(
            outcome(WriteChange::Updated, true).to_json(Client::Codex),
            json!({
                "client": "codex",
                "name": "ownserp",
                "file": "/home/sam/.codex/config.toml",
                "change": "updated",
                "dryRun": true,
            })
        );
    }
}
