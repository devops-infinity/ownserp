use std::io;
use std::path::Path;

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    Error, ExposeSecret, Overrides, Revocation, SecretString, Settings, StoredToken, TOKEN_PREFIX,
    TokenSources, TokenStore, rfc3339, unix_now,
};

use crate::cli::{TokenAction, TokenArgs};
use crate::exit::{self, CommandExit};
use crate::output::{emit_lines, finish_after_print, print, report, write_output};

const SHOWN_ONCE: &str = "this is the only time the token is shown, because the store keeps only its hash; copy it now into the client's secret store, such as OWNSERP_BEARER_TOKEN";
const REFUSED_SOON: &str = "a running server refuses it within about one second once it can read the store; ownserp doctor and /metrics show when it cannot";

pub(crate) fn run(args: TokenArgs) -> anyhow::Result<()> {
    let now = unix_now();
    match args.action {
        TokenAction::Create {
            name,
            expires_in_days,
            bearer_token_file,
            store,
            json,
        } => {
            let overrides = {
                let mut overrides = store.into_overrides();
                overrides.bearer_token_file = bearer_token_file;
                overrides
            };
            create(&sources(overrides)?, &name, expires_in_days, now, json)
        }
        TokenAction::List { store, json } => list(&store_path(store.into_overrides())?, now, json),
        TokenAction::Revoke { token, store, json } => {
            let overrides = store.into_overrides();
            let name = revoke(&store_path(overrides.clone())?, &token, now, json)?;
            forget_answers(overrides, &name, now)
        }
        TokenAction::Remove { token, store, yes } => {
            let overrides = store.into_overrides();
            match remove(&store_path(overrides.clone())?, &token, now, yes)? {
                Some(name) => forget_answers(overrides, &name, now),
                None => Ok(()),
            }
        }
    }
}

fn forget_answers(overrides: Overrides, name: &str, now: u64) -> anyhow::Result<()> {
    let ledger_dir =
        Settings::ledger_dir_only(overrides.clone()).context("resolving the ledger folder")?;
    let sources = Settings::token_sources(overrides).context("resolving the token store")?;
    for problem in &sources.static_problems {
        report(&format!(
            "warning: {problem}; a static token named {name} that could not be read loses its stored run-once answers too"
        ));
    }
    let store = TokenStore::load(&sources.store)
        .with_context(|| format!("reading the token store {}", sources.store.display()))?;
    let removed = store
        .forget_run_once_answers(name, &ledger_dir, &sources.static_names, now)
        .with_context(|| format!("deleting run-once answers in {}", ledger_dir.display()))?;
    report(&format!(
        "deleted {removed} stored run-once answers of {name} from {}",
        ledger_dir.display()
    ));
    Ok(())
}

fn sources(overrides: Overrides) -> anyhow::Result<TokenSources> {
    let sources = Settings::token_sources(overrides).context("resolving the token store")?;
    for problem in &sources.static_problems {
        report(&format!(
            "warning: {problem}; the name check covers only the static token names that could be read"
        ));
    }
    Ok(sources)
}

fn store_path(overrides: Overrides) -> anyhow::Result<std::path::PathBuf> {
    Settings::token_store_path(overrides).context("resolving the token store")
}

fn create(
    sources: &TokenSources,
    name: &str,
    expires_in_days: Option<u32>,
    now: u64,
    json: bool,
) -> anyhow::Result<()> {
    let created = ownserp_core::create_token(
        &sources.store,
        name,
        expires_in_days,
        now,
        &sources.static_names,
    )
    .map_err(|error| match error {
        Error::InvalidArgs(message) => CommandExit::usage(message),
        other => anyhow::Error::from(other)
            .context(format!("creating a token in {}", sources.store.display())),
    })?;
    let entry = created.entry();
    report(&format!(
        "created token {} (id {}), {}, in {}; {SHOWN_ONCE}",
        entry.name(),
        entry.id(),
        expiry_text(entry),
        sources.store.display()
    ));
    let output = created_output(json, &entry_json(entry, now), created.token());
    write_output(io::stdout().lock(), output.expose_secret().as_bytes()).map_err(|error| {
        CommandExit::error(
            exit::FAILURE,
            format!(
                "token {name} was stored, but it could not be written to standard output ({error}) and cannot be shown again; remove the entry with ownserp token remove {name} --yes, then create it again"
            ),
        )
    })
}

fn created_output(json: bool, entry: &Value, token: &SecretString) -> SecretString {
    const TOKEN_KEY: &str = ",\"token\":\"";
    const CLOSING: &str = "\"}\n";
    let token = token.expose_secret();
    let head = if json {
        entry.to_string()
    } else {
        String::new()
    };
    let fields = head.strip_suffix('}').unwrap_or(&head);
    let framing = if json {
        TOKEN_KEY.len() + CLOSING.len()
    } else {
        1
    };
    let mut text = String::with_capacity(fields.len() + token.len() + framing);
    if json {
        text.push_str(fields);
        text.push_str(TOKEN_KEY);
        text.push_str(token);
        text.push_str(CLOSING);
    } else {
        text.push_str(token);
        text.push('\n');
    }
    SecretString::from(text)
}

fn list(store_path: &Path, now: u64, json: bool) -> anyhow::Result<()> {
    let store = TokenStore::load(store_path)
        .with_context(|| format!("reading the token store {}", store_path.display()))?;
    let value = json!({
        "store": store_path.display().to_string(),
        "tokens": store.tokens().iter().map(|entry| entry_json(entry, now)).collect::<Vec<_>>(),
    });
    print(json, &value, &list_lines(store_path, &store, now))?;
    Ok(())
}

fn list_lines(store_path: &Path, store: &TokenStore, now: u64) -> Vec<String> {
    if store.is_empty() {
        return vec![format!(
            "no tokens in {}; create one with ownserp token create <name>",
            store_path.display()
        )];
    }
    let width = store
        .tokens()
        .iter()
        .map(|entry| entry.name().len())
        .max()
        .unwrap_or(0)
        .max("NAME".len());
    let mut lines = vec![format!(
        "{:<8}  {:<width$}  {:<7}  {:<20}  EXPIRES",
        "ID", "NAME", "STATUS", "CREATED"
    )];
    lines.extend(store.tokens().iter().map(|entry| {
        format!(
            "{:<8}  {:<width$}  {:<7}  {:<20}  {}",
            entry.id(),
            entry.name(),
            entry.status(now).label(),
            rfc3339(entry.created_at()),
            entry
                .expires_at()
                .map_or_else(|| "never".to_owned(), rfc3339)
        )
    }));
    lines
}

fn revoke(store_path: &Path, wanted: &str, now: u64, json: bool) -> anyhow::Result<String> {
    let outcome = ownserp_core::revoke_token(store_path, wanted, now)
        .with_context(|| format!("revoking a token in {}", store_path.display()))?;
    let (entry, already) = match outcome {
        Revocation::Revoked(entry) => (entry, false),
        Revocation::AlreadyRevoked(entry) => (entry, true),
        _ => return Err(not_found(store_path, wanted)),
    };
    let line = if already {
        format!(
            "token {} ({}) was already revoked at {}",
            entry.name(),
            entry.id(),
            entry.revoked_at().map_or_else(String::new, rfc3339)
        )
    } else {
        format!(
            "revoked token {} ({}); {REFUSED_SOON}",
            entry.name(),
            entry.id()
        )
    };
    let value = json!({
        "token": entry_json(&entry, now),
        "alreadyRevoked": already,
    });
    print(json, &value, &[line])?;
    Ok(entry.name().to_owned())
}

fn remove(store_path: &Path, wanted: &str, now: u64, yes: bool) -> anyhow::Result<Option<String>> {
    if !yes {
        let store = TokenStore::load(store_path)
            .with_context(|| format!("reading the token store {}", store_path.display()))?;
        let Some(entry) = store.find(wanted) else {
            return Err(not_found(store_path, wanted));
        };
        let printed = emit_lines(&[format!(
            "would remove token {} ({}), {}",
            entry.name(),
            entry.id(),
            entry.status(now).label()
        )]);
        if let Some(warning) = policy_warning(store_path, entry.name()) {
            report(&warning);
        }
        return finish_after_print(
            Err(CommandExit::usage(
                "nothing was removed; pass --yes to remove the token listed above",
            )),
            printed,
        )
        .map(|()| None);
    }
    let removed = ownserp_core::remove_token(store_path, wanted)
        .with_context(|| format!("removing a token from {}", store_path.display()))?;
    let Some(entry) = removed else {
        return Err(not_found(store_path, wanted));
    };
    emit_lines(&[format!(
        "removed token {} ({}); {REFUSED_SOON}",
        entry.name(),
        entry.id()
    )])?;
    if let Some(warning) = policy_warning(store_path, entry.name()) {
        report(&warning);
    }
    Ok(Some(entry.name().to_owned()))
}

fn policy_warning(store_path: &Path, name: &str) -> Option<String> {
    match ownserp_core::caller_policy_naming(store_path, name) {
        Ok(Some(policy)) => Some(format!(
            "warning: {} has an entry for the caller {name}; delete the \"{name}\": {{...}} member from its callers object, or rename it to the name of a token that still exists, because once {name} is gone serve --http refuses to start with that file and a running server keeps its last good copy until the file is fixed",
            policy.display()
        )),
        Ok(None) => None,
        Err(error) => Some(format!(
            "warning: the caller policy beside {} could not be checked for an entry named {name} ({error}); run ownserp doctor, and delete any entry for {name} from callers.json",
            store_path.display()
        )),
    }
}

fn not_found(store_path: &Path, wanted: &str) -> anyhow::Error {
    let store = store_path.display();
    CommandExit::usage(if wanted.contains(TOKEN_PREFIX) {
        format!(
            "the token store {store} holds no token with that id or name; the argument looks like a token, which is a secret and is not repeated here, so pass the id or name that ownserp token list shows"
        )
    } else {
        format!(
            "the token store {store} holds no token with the id or name {wanted}; run ownserp token list to see them"
        )
    })
}

fn expiry_text(entry: &StoredToken) -> String {
    entry.expires_at().map_or_else(
        || "never expires".to_owned(),
        |expiry| format!("expires at {}", rfc3339(expiry)),
    )
}

fn entry_json(entry: &StoredToken, now: u64) -> Value {
    json!({
        "id": entry.id(),
        "name": entry.name(),
        "status": entry.status(now),
        "createdAt": rfc3339(entry.created_at()),
        "expiresAt": entry.expires_at().map(rfc3339),
        "revokedAt": entry.revoked_at().map(rfc3339),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::StoreArgs;
    use crate::scratch::scratch_folder;

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn the_list_lines_align_and_never_show_a_hash() {
        let folder = scratch_folder("token", "list");
        let path = folder.join("tokens.json");
        let created = ownserp_core::create_token(&path, "ci", Some(2), NOW, &[]).expect("create");
        ownserp_core::create_token(&path, "deploy-bot", None, NOW, &[]).expect("create");
        ownserp_core::revoke_token(&path, "deploy-bot", NOW).expect("revoke");
        let store = TokenStore::load(&path).expect("load");
        let lines = list_lines(&path, &store, NOW + 3 * 86_400);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[0].starts_with("ID        NAME        STATUS"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("  ci          expired  2027-01-15T08:00:00Z  2027-01-17T08:00:00Z"),
            "{lines:?}"
        );
        assert!(lines[2].contains("deploy-bot  revoked"), "{lines:?}");
        assert!(lines[2].ends_with("never"), "{lines:?}");
        let text = lines.join("\n");
        assert!(!text.contains(created.token().expose_secret()), "{text}");
        let empty = TokenStore::default();
        assert!(list_lines(&path, &empty, NOW)[0].contains("ownserp token create <name>"));
    }

    #[test]
    fn a_token_passed_to_revoke_or_remove_is_never_echoed() {
        let folder = scratch_folder("token", "no-echo");
        let path = folder.join("tokens.json");
        let created = ownserp_core::create_token(&path, "ci", None, NOW, &[]).expect("create");
        let secret = created.token().expose_secret();
        for wanted in [secret.to_owned(), format!("Bearer {secret}")] {
            for error in [
                revoke(&path, &wanted, NOW, false).expect_err("revoke"),
                remove(&path, &wanted, NOW, false).expect_err("preview"),
                remove(&path, &wanted, NOW, true).expect_err("remove"),
            ] {
                let text = error.to_string();
                assert!(!text.contains(secret), "{text}");
                assert!(text.contains("pass the id or name"), "{text}");
            }
        }
        let text = revoke(&path, "nobody", NOW, false)
            .expect_err("revoke")
            .to_string();
        assert!(text.contains("with the id or name nobody"), "{text}");
    }

    #[test]
    fn removing_a_token_the_caller_policy_names_warns_with_the_exact_edit() {
        let folder = scratch_folder("token", "policy-entry");
        let path = folder.join("tokens.json");
        ownserp_core::create_token(&path, "ci", None, NOW, &[]).expect("create");
        ownserp_core::create_token(&path, "deploy", None, NOW, &[]).expect("create");
        assert!(policy_warning(&path, "ci").is_none(), "no callers.json yet");
        let policy = folder.join("callers.json");
        std::fs::write(&policy, r#"{"callers": {"ci": {"tools": ["search"]}}}"#).expect("policy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let warning = policy_warning(&path, "ci").expect("a warning");
        assert!(warning.contains("callers.json"), "{warning}");
        assert!(warning.contains("delete the \"ci\""), "{warning}");
        assert!(
            warning.contains("serve --http refuses to start"),
            "{warning}"
        );
        assert!(policy_warning(&path, "deploy").is_none());
        remove(&path, "ci", NOW, true).expect("remove");
        assert!(TokenStore::load(&path).expect("load").find("ci").is_none());
    }

    #[test]
    fn create_refuses_a_name_the_bearer_token_file_already_uses() {
        let folder = scratch_folder("token", "file-clash");
        let tokens = folder.join("static-tokens");
        std::fs::write(&tokens, "ci:cccccccccccccccccccccccccccccccccccc\n").expect("tokens");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let profile = folder.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let store = folder.join("config").join("tokens.json");
        let error = run(TokenArgs {
            action: TokenAction::Create {
                name: "ci".to_owned(),
                expires_in_days: None,
                bearer_token_file: Some(tokens),
                store: StoreArgs {
                    profile: Some(profile),
                    token_store: Some(store.clone()),
                },
                json: false,
            },
        })
        .expect_err("taken");
        let text = error.to_string();
        assert!(text.contains("the name ci is already taken"), "{text}");
        assert!(!store.exists());
    }

    #[test]
    fn the_entry_json_has_every_field_and_no_hash() {
        let folder = scratch_folder("token", "json");
        let path = folder.join("tokens.json");
        let created = ownserp_core::create_token(&path, "ci", None, NOW, &[]).expect("create");
        let value = entry_json(created.entry(), NOW);
        let mut keys: Vec<&String> = value.as_object().expect("object").keys().collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "createdAt",
                "expiresAt",
                "id",
                "name",
                "revokedAt",
                "status"
            ]
        );
        assert_eq!(value["status"], "active");
        let secret = created.token().expose_secret();
        let json_output = created_output(true, &value, created.token());
        let json_text = json_output.expose_secret();
        assert!(json_text.ends_with("\"}\n"), "{json_text:?}");
        let parsed: Value = ownserp_core::serde_json::from_str(json_text).expect("json");
        assert_eq!(parsed["token"], secret);
        let mut expected = value.clone();
        if let Value::Object(members) = &mut expected {
            members.insert("token".to_owned(), json!(secret));
        }
        assert_eq!(parsed, expected);
        assert_eq!(json_text.trim_end(), expected.to_string());
        let plain = created_output(false, &value, created.token());
        assert_eq!(plain.expose_secret(), format!("{secret}\n"));
    }
}
