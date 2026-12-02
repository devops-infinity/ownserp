use std::io::{IsTerminal, Read};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    ApiKeySource, KeychainDeletion, KeychainLookup, SecretString, Settings, keychain_delete,
    keychain_lookup, keychain_set,
};

use crate::cli::{ConfigAction, ConfigArgs, ConfigShowArgs};
use crate::exit::{self, CommandExit};
use crate::output::{emit, emit_lines, report, setting_lines};

pub(crate) fn run(args: ConfigArgs) -> anyhow::Result<()> {
    match args.action {
        ConfigAction::SetApiKey => set_key(),
        ConfigAction::Show(args) => show(args),
        ConfigAction::DeleteApiKey => {
            let deletion = keychain_delete().context("removing the key")?;
            emit(deletion_message(deletion))?;
            Ok(())
        }
    }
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
    if std::io::stdin().is_terminal() {
        return Err(CommandExit::error(
            exit::USAGE,
            "stdin is a terminal and a typed key would be echoed; pipe the key instead, for example: printf '%s\\n' \"$SERPER_API_KEY\" | ownserp config set-api-key",
        ));
    }
    report("reading the API key from stdin");
    let trimmed = read_key(std::io::stdin().lock())?;
    let secret = SecretString::from(trimmed);
    keychain_set(&secret).context("storing the key in the OS keychain")?;
    emit("stored the key in the OS keychain")?;
    if std::env::var_os("SERPER_API_KEY").is_some_and(|value| !value.is_empty()) {
        emit(
            "SERPER_API_KEY is also set and takes precedence over the keychain, so this stored key will not be used until that variable is unset",
        )?;
    }
    Ok(())
}

fn read_key(reader: impl Read) -> anyhow::Result<String> {
    let mut buffer = Vec::new();
    reader
        .take(4096)
        .read_to_end(&mut buffer)
        .context("reading stdin")?;
    let cleaned = match std::str::from_utf8(&buffer) {
        Ok(raw) => clean_key(raw),
        Err(_) => Err(bad_key("the key on stdin is not valid UTF-8")),
    };
    buffer.fill(0);
    let _ = std::hint::black_box(&buffer);
    cleaned
}

fn bad_key(message: &str) -> anyhow::Error {
    CommandExit::error(exit::USAGE, message)
}

fn clean_key(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad_key("no key on stdin"));
    }
    if trimmed.chars().count() > 512 {
        return Err(bad_key("the key is longer than 512 characters"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(bad_key("the key contains a control character"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(bad_key("the key contains whitespace"));
    }
    Ok(trimmed.to_owned())
}

fn show(args: ConfigShowArgs) -> anyhow::Result<()> {
    let json = args.json;
    let settings = Settings::load(args.into_overrides()).context("resolving settings")?;
    let shadow = (settings.api_key_source() == ApiKeySource::Environment).then(keychain_lookup);
    let notes = notes(&settings, shadow.as_ref());
    if json {
        return emit(&summary_json(&settings, &notes).to_string()).map_err(anyhow::Error::from);
    }
    emit_lines(&summary(&settings, &notes))?;
    Ok(())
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
    use std::collections::BTreeMap;

    use ownserp_core::Overrides;

    use super::*;

    fn settings_with_key() -> Settings {
        let map = BTreeMap::from([("SERPER_API_KEY".to_owned(), "abcdefgh-test-key".to_owned())]);
        let profile = std::env::temp_dir().join("ownserp-config-summary.toml");
        std::fs::write(&profile, "").expect("profile");
        Settings::load_with(
            Overrides {
                profile: Some(profile),
                ledger_dir: Some(std::env::temp_dir().join("ownserp-config-summary-ledger")),
                cache_ttl_secs: Some(0),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
        )
        .expect("settings")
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
        let code = |result: anyhow::Result<String>| {
            result
                .expect_err("refused")
                .downcast_ref::<CommandExit>()
                .map(|exit| exit.code)
        };
        assert_eq!(code(clean_key("  ")), Some(exit::USAGE));
        assert_eq!(code(clean_key("abc def")), Some(exit::USAGE));
        assert_eq!(code(clean_key(&"a".repeat(513))), Some(exit::USAGE));
        assert_eq!(
            code(read_key(std::io::Cursor::new(b"\xff\xfe"))),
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
        let settings = settings_with_key();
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
        let settings = settings_with_key();
        let value = summary_json(&settings, &[]);
        let expected = ownserp_core::serde_json::to_value(settings.describe()).expect("rows");
        assert_eq!(value["settings"], expected);
        assert!(value["keychainError"].is_null());
        assert!(!value.to_string().contains("abcdefgh-test-key"));
    }

    #[test]
    fn a_shadowed_keychain_key_is_noted() {
        let settings = settings_with_key();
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
}
