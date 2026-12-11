use std::io::{IsTerminal, Read};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    API_KEY_ENV, ApiKeySource, KeychainDeletion, KeychainLookup, SecretString, Settings,
    api_key_problem, keychain_delete, keychain_lookup, keychain_set,
};

use crate::cli::{ConfigAction, ConfigArgs, ConfigShowArgs};
use crate::exit::CommandExit;
use crate::output::{emit, emit_lines, finish_after_print, print, report, setting_lines};

const PIPE_EXAMPLE: &str = "printf '%s\\n' \"$SERPER_API_KEY\" | ownserp config set-api-key";
const MAX_KEY_BYTES: u64 = 4096;
const STORED: &str = "stored the key in the OS keychain";
const ENVIRONMENT_WINS: &str = "SERPER_API_KEY is also set and takes precedence over the keychain, so this stored key will not be used until that variable is unset";

pub(crate) fn run(args: ConfigArgs) -> anyhow::Result<()> {
    match args.action {
        ConfigAction::SetApiKey => set_key(),
        ConfigAction::Show(args) => show(args),
        ConfigAction::DeleteApiKey => {
            emit(delete_with(keychain_delete)?)?;
            Ok(())
        }
    }
}

fn delete_with(
    delete: impl FnOnce() -> ownserp_core::Result<KeychainDeletion>,
) -> anyhow::Result<&'static str> {
    let deletion = delete().context("removing the key")?;
    Ok(deletion_message(deletion))
}

const fn deletion_message(deletion: KeychainDeletion) -> &'static str {
    match deletion {
        KeychainDeletion::Removed => {
            "removed the stored key from the OS keychain; SERPER_API_KEY in the environment is untouched"
        }
        KeychainDeletion::NoStoredKey => "no stored key in the OS keychain, so nothing was removed",
        _ => "the OS keychain finished the removal with an outcome this release does not name",
    }
}

fn set_key() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let environment_key = std::env::var_os(API_KEY_ENV).is_some_and(|value| !value.is_empty());
    let lines = store_key(
        stdin.is_terminal(),
        stdin.lock(),
        keychain_set,
        environment_key,
    )?;
    emit_lines(&lines)?;
    Ok(())
}

fn store_key(
    stdin_is_terminal: bool,
    reader: impl Read,
    store: impl FnOnce(&SecretString) -> ownserp_core::Result<()>,
    environment_key: bool,
) -> anyhow::Result<Vec<String>> {
    if stdin_is_terminal {
        return Err(CommandExit::usage(format!(
            "stdin is a terminal and a typed key would be echoed; pipe the key instead, for example: {PIPE_EXAMPLE}"
        )));
    }
    report("reading the API key from stdin");
    let secret = SecretString::from(read_key(reader)?);
    store(&secret).context("storing the key in the OS keychain")?;
    let mut lines = vec![STORED.to_owned()];
    if environment_key {
        lines.push(ENVIRONMENT_WINS.to_owned());
    }
    Ok(lines)
}

fn read_key(reader: impl Read) -> anyhow::Result<String> {
    let mut buffer = Vec::new();
    reader
        .take(MAX_KEY_BYTES)
        .read_to_end(&mut buffer)
        .context("reading stdin")?;
    let cleaned = match std::str::from_utf8(&buffer) {
        Ok(raw) => clean_key(raw),
        Err(_) => Err(CommandExit::usage(format!(
            "the key on stdin is not valid UTF-8; pipe the key as plain text, for example: {PIPE_EXAMPLE}"
        ))),
    };
    buffer.fill(0);
    let _ = std::hint::black_box(&buffer);
    cleaned
}

fn clean_key(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CommandExit::usage(format!(
            "no key on stdin; pipe the key, for example: {PIPE_EXAMPLE}"
        )));
    }
    if let Some(problem) = api_key_problem(trimmed) {
        return Err(CommandExit::usage(format!("the key {problem}")));
    }
    Ok(trimmed.to_owned())
}

fn show(args: ConfigShowArgs) -> anyhow::Result<()> {
    let json = args.json;
    let (settings, problems) =
        Settings::load_tolerant(args.into_overrides()).context("resolving settings")?;
    let (value, lines) = with_problems(show_with(&settings, keychain_lookup), &problems);
    finish_after_print(problems_outcome(&problems), print(json, &value, &lines))
}

fn problems_outcome(problems: &[String]) -> anyhow::Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(CommandExit::silent(crate::exit::FAILURE))
}

fn with_problems(shown: (Value, Vec<String>), problems: &[String]) -> (Value, Vec<String>) {
    let (mut value, mut lines) = shown;
    if problems.is_empty() {
        return (value, lines);
    }
    if let Value::Object(fields) = &mut value {
        fields.insert("problems".to_owned(), json!(problems));
    }
    lines.push(format!(
        "problems: {}; each shows its default above until it is fixed",
        problems.len()
    ));
    lines.extend(problems.iter().map(|problem| format!("  - {problem}")));
    (value, lines)
}

fn show_with(settings: &Settings, lookup: impl FnOnce() -> KeychainLookup) -> (Value, Vec<String>) {
    let shadow = (settings.api_key_source() == ApiKeySource::Environment).then(lookup);
    let notes = notes(settings, shadow.as_ref());
    (summary_json(settings, &notes), summary(settings, &notes))
}

fn notes(settings: &Settings, shadow: Option<&KeychainLookup>) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(error) = settings.api_key_error() {
        notes.push(format!(
            "the OS keychain gave no key: {error}; set SERPER_API_KEY in the environment instead"
        ));
    }
    if shadow == Some(&KeychainLookup::Stored) {
        notes.push(
            "the OS keychain also holds a key, and SERPER_API_KEY shadows it; run ownserp config delete-api-key if the stored key is stale"
                .to_owned(),
        );
    }
    notes
}

fn summary_json(settings: &Settings, notes: &[String]) -> Value {
    json!({
        "settings": settings.describe(),
        "keychainError": settings.api_key_error(),
        "notes": notes,
    })
}

fn summary(settings: &Settings, notes: &[String]) -> Vec<String> {
    let mut lines = vec!["settings:".to_owned()];
    lines.extend(settings.describe().iter().flat_map(setting_lines));
    lines.extend(notes.iter().map(|note| format!("note: {note}")));
    lines
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use ownserp_core::Overrides;

    use super::*;
    use crate::exit;
    use crate::scratch::{ScratchFolder, scratch_folder};

    fn settings_with(
        label: &str,
        env_key: Option<&str>,
        keychain_key: Option<&'static str>,
    ) -> (ScratchFolder, Settings) {
        let dir = scratch_folder("config", label);
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let map: BTreeMap<String, String> = env_key
            .map(|key| (API_KEY_ENV.to_owned(), key.to_owned()))
            .into_iter()
            .collect();
        let settings = Settings::load_with_keychain(
            {
                let mut overrides = Overrides::default();
                overrides.profile = Some(profile);
                overrides.ledger_dir = Some(dir.join("ledger"));
                overrides.cache_ttl_secs = Some(0);
                overrides
            },
            |name| map.get(name).cloned(),
            move || Ok(keychain_key.map(|key| SecretString::from(key.to_owned()))),
        )
        .expect("settings");
        (dir, settings)
    }

    fn settings_with_key() -> (ScratchFolder, Settings) {
        settings_with("summary", Some("abcdefgh-test-key"), None)
    }

    fn usage_code(result: anyhow::Result<impl std::fmt::Debug>) -> Option<u8> {
        result
            .expect_err("refused")
            .downcast_ref::<CommandExit>()
            .map(|exit| exit.code)
    }

    #[test]
    fn a_key_line_is_trimmed_and_bounded() {
        assert_eq!(clean_key("  abc123  \n").expect("key"), "abc123");
        assert!(clean_key("   ").is_err());
        assert!(clean_key(&"a".repeat(513)).is_err());
        assert!(clean_key("abc\u{7}").is_err());
    }

    #[test]
    fn a_key_with_an_inner_space_is_rejected() {
        assert!(clean_key("abc def").is_err());
        assert!(read_key(std::io::Cursor::new(b"abc def\n")).is_err());
    }

    #[test]
    fn a_malformed_key_is_a_usage_error() {
        assert_eq!(usage_code(clean_key("  ")), Some(exit::USAGE));
        assert_eq!(usage_code(clean_key("abc def")), Some(exit::USAGE));
        assert_eq!(usage_code(clean_key(&"a".repeat(513))), Some(exit::USAGE));
        assert_eq!(usage_code(clean_key("abc\u{e9}def")), Some(exit::USAGE));
        assert_eq!(
            usage_code(read_key(std::io::Cursor::new(b"\xff\xfe"))),
            Some(exit::USAGE)
        );
    }

    #[test]
    fn a_key_is_read_from_a_reader() {
        assert_eq!(
            read_key(std::io::Cursor::new(b"  abc123  \n")).expect("key"),
            "abc123"
        );
    }

    #[test]
    fn the_summary_lists_every_setting_with_the_key_masked() {
        let (_dir, settings) = settings_with_key();
        let lines = summary(&settings, &[]);
        assert_eq!(lines.first().map(String::as_str), Some("settings:"));
        let joined = lines.join("\n");
        assert!(
            joined.contains("api_key: ****-key (environment, SERPER_API_KEY)"),
            "{joined}"
        );
        assert!(!joined.contains("abcdefgh-test-key"));
        assert!(joined.contains("pack: starter (default)"), "{joined}");
        assert!(joined.contains("ledger_dir: "), "{joined}");
        for row in settings.describe() {
            assert!(
                joined.contains(&format!("  {}: ", row.name)),
                "{}",
                row.name
            );
        }
    }

    #[test]
    fn the_json_rows_are_the_rows_doctor_prints() {
        let (_dir, settings) = settings_with_key();
        let value = summary_json(&settings, &[]);
        let expected = ownserp_core::serde_json::to_value(settings.describe()).expect("rows");
        assert_eq!(value["settings"], expected);
        assert!(value["keychainError"].is_null());
        assert!(!value.to_string().contains("abcdefgh-test-key"));
    }

    #[test]
    fn a_shadowed_keychain_key_is_noted() {
        let (_dir, settings) = settings_with_key();
        let shadowed = notes(&settings, Some(&KeychainLookup::Stored));
        assert_eq!(shadowed.len(), 1);
        assert!(shadowed[0].contains("shadows it"), "{shadowed:?}");
        assert!(notes(&settings, Some(&KeychainLookup::Empty)).is_empty());
        assert!(notes(&settings, None).is_empty());
        let lines = summary(&settings, &shadowed).join("\n");
        assert!(
            lines.contains("note: the OS keychain also holds a key"),
            "{lines}"
        );
    }

    #[test]
    fn the_deletion_message_says_whether_a_key_was_there() {
        assert!(deletion_message(KeychainDeletion::Removed).starts_with("removed"));
        assert!(deletion_message(KeychainDeletion::NoStoredKey).starts_with("no stored key"));
    }

    #[test]
    fn a_terminal_stdin_is_refused_before_anything_is_read_or_stored() {
        let stored = Cell::new(0);
        let outcome = store_key(
            true,
            std::io::Cursor::new(b"abcdefgh-test-key\n"),
            |_| {
                stored.set(stored.get() + 1);
                Ok(())
            },
            false,
        );
        let error = outcome.expect_err("terminal");
        let exit = error.downcast_ref::<CommandExit>().expect("command exit");
        assert_eq!(exit.code, exit::USAGE);
        assert!(
            exit.message
                .as_deref()
                .is_some_and(|message| message.contains("pipe the key instead")),
            "{error:#}"
        );
        assert_eq!(stored.get(), 0);
    }

    #[test]
    fn a_piped_key_is_stored_once_and_the_environment_key_is_named() {
        let stored = Cell::new(0);
        let store = |_: &SecretString| {
            stored.set(stored.get() + 1);
            Ok(())
        };
        let lines =
            store_key(false, std::io::Cursor::new(b"  abc123\n"), store, false).expect("stored");
        assert_eq!(lines, vec![STORED.to_owned()]);
        let lines =
            store_key(false, std::io::Cursor::new(b"abc123\n"), store, true).expect("stored");
        assert_eq!(lines, vec![STORED.to_owned(), ENVIRONMENT_WINS.to_owned()]);
        assert_eq!(stored.get(), 2);
        assert_eq!(
            usage_code(store_key(
                false,
                std::io::Cursor::new(b"abc def\n"),
                store,
                false
            )),
            Some(exit::USAGE)
        );
        assert_eq!(stored.get(), 2, "a malformed key reached the keychain");
    }

    #[test]
    fn a_keychain_store_failure_keeps_the_core_error() {
        let error = store_key(
            false,
            std::io::Cursor::new(b"abc123\n"),
            |_| {
                Err(ownserp_core::Error::Config(
                    "the keychain is locked".to_owned(),
                ))
            },
            false,
        )
        .expect_err("locked");
        assert!(
            format!("{error:#}").contains("storing the key in the OS keychain"),
            "{error:#}"
        );
        assert!(error.downcast_ref::<ownserp_core::Error>().is_some());
    }

    #[test]
    fn delete_api_key_names_what_happened() {
        assert_eq!(
            delete_with(|| Ok(KeychainDeletion::Removed)).expect("removed"),
            deletion_message(KeychainDeletion::Removed)
        );
        assert_eq!(
            delete_with(|| Ok(KeychainDeletion::NoStoredKey)).expect("empty"),
            deletion_message(KeychainDeletion::NoStoredKey)
        );
        let error = delete_with(|| {
            Err(ownserp_core::Error::Config(
                "the keychain is locked".to_owned(),
            ))
        })
        .expect_err("locked");
        assert!(
            format!("{error:#}").contains("removing the key"),
            "{error:#}"
        );
        let core = error
            .downcast_ref::<ownserp_core::Error>()
            .expect("core error");
        assert_eq!(exit::code_for_error(core), exit::FAILURE);
    }

    #[test]
    fn show_notes_a_shadowed_keychain_key_in_text_and_json() {
        let (_dir, settings) = settings_with_key();
        let (value, lines) = show_with(&settings, || KeychainLookup::Stored);
        let text = lines.join("\n");
        assert!(
            text.contains("note: the OS keychain also holds a key"),
            "{text}"
        );
        assert!(!text.contains("abcdefgh-test-key"), "{text}");
        assert_eq!(value["notes"].as_array().map(Vec::len), Some(1));
        let (value, lines) = show_with(&settings, || KeychainLookup::Empty);
        assert!(lines.iter().all(|line| !line.starts_with("note:")));
        assert_eq!(value["notes"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn show_skips_the_keychain_lookup_when_the_key_is_not_from_the_environment() {
        let (_dir, settings) = settings_with("keychain-source", None, Some("abcdefgh-chain-key"));
        assert_eq!(settings.api_key_source(), ApiKeySource::Keychain);
        let (_, lines) = show_with(&settings, || panic!("the keychain was read again"));
        assert!(!lines.join("\n").contains("abcdefgh-chain-key"));
    }
    #[test]
    fn config_show_lists_each_problem_after_the_rows() {
        let shown = (json!({"rows": []}), vec!["row".to_owned()]);
        let (value, lines) = with_problems(shown.clone(), &[]);
        assert_eq!(value, json!({"rows": []}));
        assert_eq!(lines, ["row"]);
        let problem = "configuration: request_timeout_secs is 0; use 1 to 600";
        let (value, lines) = with_problems(shown, &[problem.to_owned()]);
        assert_eq!(value["problems"][0], problem);
        assert_eq!(
            lines[1],
            "problems: 1; each shows its default above until it is fixed"
        );
        assert_eq!(lines[2], format!("  - {problem}"));
    }

    #[test]
    fn config_show_with_problems_keeps_its_failure_when_the_reader_closes_early() {
        use std::io::Write;

        use crate::output::{PrintError, fixtures::ClosedPipe};

        let printed = ClosedPipe
            .write_all(b"settings:\n")
            .map_err(PrintError::from);
        assert!(printed.as_ref().is_err_and(PrintError::is_broken_pipe));
        let problems = ["configuration: request_timeout_secs is 0".to_owned()];
        let outcome = finish_after_print(problems_outcome(&problems), printed);
        assert_eq!(
            crate::exit_code(outcome),
            std::process::ExitCode::from(exit::FAILURE)
        );
        let closed = ClosedPipe
            .write_all(b"settings:\n")
            .map_err(PrintError::from);
        let clean = finish_after_print(problems_outcome(&[]), closed);
        assert_eq!(crate::exit_code(clean), std::process::ExitCode::SUCCESS);
    }

    #[test]
    fn every_stdin_key_refusal_shows_the_pipe_example() {
        for refused in [
            clean_key("   ").map(|_| ()),
            read_key(std::io::Cursor::new(b"\xff\xfe")).map(|_| ()),
        ] {
            let error = refused.expect_err("refused");
            let message = error
                .downcast_ref::<CommandExit>()
                .and_then(|exit| exit.message.clone())
                .unwrap_or_default();
            assert!(message.contains(PIPE_EXAMPLE), "{message}");
        }
    }
}
