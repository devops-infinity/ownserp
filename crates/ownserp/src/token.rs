use std::io::{self, Write};
use std::path::Path;

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    Error, ExposeSecret, Overrides, Revocation, SecretString, Settings, StoredToken, TOKEN_PREFIX,
    TokenSources, TokenStore, rfc3339, unix_now,
};

use crate::cli::{StoreArgs, TokenAction, TokenArgs};
use crate::exit::{self, CommandExit};
use crate::output::{finish_after_print, print, shell_word, tell, warn};
use crate::ui::{Page, Row};

const SHOWN_ONCE: &str = "this is the only time the token is shown, because the store keeps only its hash. Copy it now into the client's secret store, such as OWNSERP_BEARER_TOKEN.";
const REFUSED_SOON: &str = "a running server refuses it within about one second once it can read the store. ownserp doctor and /metrics show when it cannot.";
const NOTHING_REMOVED: &str = "nothing was removed; pass --yes to remove the token shown above";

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
            let path = store_path(overrides.clone())?;
            let (entry, already) = revoke(&path, &token, now)?;
            let forgotten = forget_answers(overrides, entry.name(), now);
            let value = json!({
                "token": entry_json(&entry, now),
                "alreadyRevoked": already,
            });
            let answers = forgotten.as_ref().copied().unwrap_or(0);
            let printed = print(json, &value, |page| {
                draw_revoked(page, &path, &entry, already, answers);
            });
            finish_after_print(forgotten.map(|_| ()), printed)
        }
        TokenAction::Remove {
            token,
            store,
            yes,
            json,
        } => {
            let command = format!(
                "ownserp token remove {}{} --yes",
                shell_word(&token),
                typed_store(&store)
            );
            remove_command(store.into_overrides(), &token, now, yes, json, command)
        }
    }
}

fn typed_store(store: &StoreArgs) -> String {
    [
        ("--profile", &store.profile),
        ("--token-store", &store.token_store),
    ]
    .into_iter()
    .filter_map(|(flag, path)| {
        let path = path.as_deref()?.display().to_string();
        Some(format!(" {flag} {}", shell_word(&path)))
    })
    .collect()
}

fn remove_command(
    overrides: Overrides,
    wanted: &str,
    now: u64,
    yes: bool,
    json: bool,
    command: String,
) -> anyhow::Result<()> {
    let path = store_path(overrides.clone())?;
    let entry = remove(&path, wanted, yes)?;
    let warning = policy_warning(&path, entry.name());
    let forgotten = if yes {
        forget_answers(overrides, entry.name(), now)
    } else {
        Ok(0)
    };
    let value = json!({
        "token": entry_json(&entry, now),
        "removed": yes,
        "warning": warning,
    });
    let answers = forgotten.as_ref().copied().unwrap_or(0);
    let printed = print(json, &value, |page| {
        draw_removed(page, &path, &entry, now, yes.then_some(answers));
    });
    if let Some(warning) = &warning {
        warn(warning);
    }
    let outcome = match forgotten {
        Err(error) => Err(error),
        Ok(_) if yes => Ok(()),
        Ok(_) => Err(CommandExit::with_commands(
            exit::USAGE,
            NOTHING_REMOVED,
            vec![command],
        )),
    };
    finish_after_print(outcome, printed)
}

fn forget_answers(overrides: Overrides, name: &str, now: u64) -> anyhow::Result<usize> {
    let ledger_dir =
        Settings::ledger_dir_only(overrides.clone()).context("resolving the ledger folder")?;
    let sources = Settings::token_sources(overrides).context("resolving the token store")?;
    for problem in &sources.static_problems {
        warn(&format!(
            "{problem}; a static token named {name} that could not be read loses its stored run-once answers too"
        ));
    }
    let store = TokenStore::load(&sources.store)
        .with_context(|| format!("reading the token store {}", sources.store.display()))?;
    store
        .forget_run_once_answers(name, &ledger_dir, &sources.static_names, now)
        .with_context(|| format!("deleting run-once answers in {}", ledger_dir.display()))
}

fn sources(overrides: Overrides) -> anyhow::Result<TokenSources> {
    let sources = Settings::token_sources(overrides).context("resolving the token store")?;
    for problem in &sources.static_problems {
        warn(&format!(
            "{problem}; the name check covers only the static token names that could be read"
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
    tell(|page| draw_created(page, &sources.store, entry));
    let output = created_output(json, &entry_json(entry, now), created.token());
    write_secret(&output).map_err(|error| {
        CommandExit::error(
            exit::FAILURE,
            format!(
                "token {name} was stored, but it could not be written to standard output ({error}) and cannot be shown again; remove the entry with ownserp token remove {name} --yes, then create it again"
            ),
        )
    })
}

// A closed pipe is a failure here, because the token would be lost without a word.
fn write_secret(output: &SecretString) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(output.expose_secret().as_bytes())?;
    stdout.flush()
}

fn draw_created(page: &mut Page, store: &Path, entry: &StoredToken) {
    page.change(
        &format!("Created the token {}.", entry.name()),
        vec![
            Row::new("Id", entry.id()),
            Row::new("Expires", &expiry_text(entry)),
            Row::path("File", store),
            Row::new("Shown once", SHOWN_ONCE),
        ],
    );
}

fn answers_row(answers: usize) -> Option<Row> {
    (answers > 0).then(|| {
        Row::new(
            "Answers",
            &format!("{answers} stored run-once answers of this caller were deleted."),
        )
    })
}

fn draw_revoked(
    page: &mut Page,
    store: &Path,
    entry: &StoredToken,
    was_revoked: bool,
    answers: usize,
) {
    let mut details = vec![Row::new("Id", entry.id()), Row::path("File", store)];
    if let Some(at) = entry.revoked_at().filter(|_| was_revoked) {
        details.push(Row::new("Revoked", &rfc3339(at)));
    }
    details.extend(answers_row(answers));
    if was_revoked {
        page.change(
            &format!("The token {} was already revoked.", entry.name()),
            details,
        );
    } else {
        details.push(Row::new("Next", REFUSED_SOON));
        page.change(&format!("Revoked the token {}.", entry.name()), details);
    }
}

fn draw_removed(
    page: &mut Page,
    store: &Path,
    entry: &StoredToken,
    now: u64,
    answers: Option<usize>,
) {
    let mut details = vec![
        Row::new("Id", entry.id()),
        Row::new("Status", entry.status(now).label()),
        Row::path("File", store),
    ];
    let Some(answers) = answers else {
        page.change(
            &format!("Would remove the token {}.", entry.name()),
            details,
        );
        return;
    };
    details.extend(answers_row(answers));
    details.push(Row::new("Next", REFUSED_SOON));
    page.change(&format!("Removed the token {}.", entry.name()), details);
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
    print(json, &value, |page| {
        draw_list(page, store_path, &store, now)
    })
}

fn draw_list(page: &mut Page, store_path: &Path, store: &TokenStore, now: u64) {
    if store.is_empty() {
        page.sentence(&format!("There is no token in {}.", store_path.display()));
        page.sentence("Create one:");
        page.command(2, "ownserp token create <name>");
        return;
    }
    let rows: Vec<Vec<String>> = store
        .tokens()
        .iter()
        .map(|entry| {
            vec![
                entry.name().to_owned(),
                entry.status(now).label().to_owned(),
                entry.id().to_owned(),
                rfc3339(entry.created_at()),
                entry
                    .expires_at()
                    .map_or_else(|| "never".to_owned(), rfc3339),
            ]
        })
        .collect();
    page.table(0, &["Name", "Status", "Id", "Created", "Expires"], &rows);
}

fn revoke(store_path: &Path, wanted: &str, now: u64) -> anyhow::Result<(StoredToken, bool)> {
    let outcome = ownserp_core::revoke_token(store_path, wanted, now)
        .with_context(|| format!("revoking a token in {}", store_path.display()))?;
    match outcome {
        Revocation::Revoked(entry) => Ok((entry, false)),
        Revocation::AlreadyRevoked(entry) => Ok((entry, true)),
        _ => Err(not_found(store_path, wanted)),
    }
}

fn remove(store_path: &Path, wanted: &str, yes: bool) -> anyhow::Result<StoredToken> {
    let found = if yes {
        ownserp_core::remove_token(store_path, wanted)
            .with_context(|| format!("removing a token from {}", store_path.display()))?
    } else {
        TokenStore::load(store_path)
            .with_context(|| format!("reading the token store {}", store_path.display()))?
            .find(wanted)
            .cloned()
    };
    found.ok_or_else(|| not_found(store_path, wanted))
}

fn policy_warning(store_path: &Path, name: &str) -> Option<String> {
    match ownserp_core::caller_policy_naming(store_path, name) {
        Ok(Some(policy)) => Some(format!(
            "{} has an entry for the caller {name}; delete the \"{name}\": {{...}} member from its callers object, or rename it to the name of a token that still exists, because once {name} is gone serve --http refuses to start with that file and a running server keeps its last good copy until the file is fixed",
            policy.display()
        )),
        Ok(None) => None,
        Err(error) => Some(format!(
            "the caller policy beside {} could not be checked for an entry named {name} ({error}); run ownserp doctor, and delete any entry for {name} from callers.json",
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
    entry
        .expires_at()
        .map_or_else(|| "never".to_owned(), rfc3339)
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
    use crate::output::fixtures::{at_both_widths, drawn};
    use crate::scratch::scratch_folder;

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn the_list_aligns_and_never_shows_a_hash() {
        let folder = scratch_folder("token", "list");
        let path = folder.join("tokens.json");
        let created = ownserp_core::create_token(&path, "ci", Some(2), NOW, &[]).expect("create");
        ownserp_core::create_token(&path, "deploy-bot", None, NOW, &[]).expect("create");
        ownserp_core::revoke_token(&path, "deploy-bot", NOW).expect("revoke");
        let store = TokenStore::load(&path).expect("load");
        let text = drawn(Some(80), |page| {
            draw_list(page, &path, &store, NOW + 3 * 86_400);
        });
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].starts_with("Name        Status   Id"), "{text}");
        assert!(lines[1].starts_with("ci          expired  "), "{text}");
        assert!(
            lines[1].ends_with("  2027-01-15T08:00:00Z  2027-01-17T08:00:00Z"),
            "{text}"
        );
        assert!(lines[2].starts_with("deploy-bot  revoked  "), "{text}");
        assert!(lines[2].ends_with("never"), "{text}");
        assert!(!text.contains(created.token().expose_secret()), "{text}");
        let empty = drawn(None, |page| {
            draw_list(page, &path, &TokenStore::default(), NOW);
        });
        assert!(
            empty.ends_with("  ownserp token create <name>\n"),
            "{empty}"
        );
    }

    #[test]
    fn each_change_is_one_block_and_names_the_answers_only_when_some_were_deleted() {
        let folder = scratch_folder("token", "blocks");
        let path = folder.join("tokens.json");
        let created = ownserp_core::create_token(&path, "ci", None, NOW, &[]).expect("create");
        let (entry, already) = revoke(&path, "ci", NOW).expect("revoke");
        assert!(!already);
        let store = Path::new("/home/sam/.config/ownserp/tokens.json");
        let shown = [
            at_both_widths(|page| draw_created(page, store, created.entry())),
            at_both_widths(|page| draw_revoked(page, store, &entry, false, 3)),
            at_both_widths(|page| draw_revoked(page, store, &entry, true, 0)),
            at_both_widths(|page| draw_removed(page, store, &entry, NOW, None)),
            at_both_widths(|page| draw_removed(page, store, &entry, NOW, Some(0))),
        ]
        .join("\n")
        .replace(entry.id(), "1a2b3c4d");
        assert_eq!(shown.matches("run-once answers").count(), 2, "{shown}");
        insta::assert_snapshot!("token-changes", shown);
        assert!(revoke(&path, "ci", NOW).expect("again").1);
    }

    #[test]
    fn a_token_passed_to_revoke_or_remove_is_never_echoed() {
        let folder = scratch_folder("token", "no-echo");
        let path = folder.join("tokens.json");
        let created = ownserp_core::create_token(&path, "ci", None, NOW, &[]).expect("create");
        let secret = created.token().expose_secret();
        for wanted in [secret.to_owned(), format!("Bearer {secret}")] {
            for error in [
                revoke(&path, &wanted, NOW).expect_err("revoke"),
                remove(&path, &wanted, false).expect_err("preview"),
                remove(&path, &wanted, true).expect_err("remove"),
            ] {
                let text = error.to_string();
                assert!(!text.contains(secret), "{text}");
                assert!(text.contains("pass the id or name"), "{text}");
            }
        }
        let text = revoke(&path, "nobody", NOW)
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
        remove(&path, "ci", true).expect("remove");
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
