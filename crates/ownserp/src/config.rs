use std::io::{IsTerminal, Read};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    API_KEY_ENV, ApiKeySource, KeychainDeletion, KeychainLookup, SecretString, SettingRow,
    Settings, api_key_problem, keychain_delete, keychain_lookup, keychain_set,
};

use crate::cli::{ConfigAction, ConfigArgs, ConfigShowArgs};
use crate::exit::{self, CommandExit};
use crate::hidden_input::{self, Typed};
use crate::output::{commands_in, finish_after_print, print, tell};
use crate::ui::{self, Page, Row};

const PIPE_EXAMPLE: &str = "printf '%s\\n' \"$SERPER_API_KEY\" | ownserp config set-api-key";
const MAX_KEY_BYTES: u64 = 4096;
const PROMPT: &str = "Serper API key (it is not shown): ";
const ENVIRONMENT_WINS: &str = "SERPER_API_KEY is also set and takes precedence over the keychain, so this stored key will not be used until that variable is unset.";

pub(crate) fn run(args: ConfigArgs) -> anyhow::Result<()> {
    match args.action {
        ConfigAction::SetApiKey { json } => set_key(json),
        ConfigAction::Show(args) => show(args),
        ConfigAction::DeleteApiKey { json } => {
            let deletion = delete_with(keychain_delete)?;
            let value = json!({ "removed": deletion == KeychainDeletion::Removed });
            print(json, &value, |page| draw_deletion(page, deletion))
        }
    }
}

fn delete_with(
    delete: impl FnOnce() -> ownserp_core::Result<KeychainDeletion>,
) -> anyhow::Result<KeychainDeletion> {
    delete().context("removing the key")
}

fn draw_deletion(page: &mut Page, deletion: KeychainDeletion) {
    match deletion {
        KeychainDeletion::Removed => page.change(
            "Removed the API key from the OS keychain.",
            vec![Row::new(
                "Note",
                "SERPER_API_KEY in the environment is untouched.",
            )],
        ),
        KeychainDeletion::NoStoredKey => {
            page.sentence("There is no API key in the OS keychain, so nothing was removed.");
        }
        _ => page.sentence(
            "The OS keychain finished the removal with an outcome this release does not name.",
        ),
    }
}

fn set_key(json: bool) -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let is_environment_set = std::env::var_os(API_KEY_ENV).is_some_and(|value| !value.is_empty());
    let key = if stdin.is_terminal() {
        typed_key(hidden_input::CAN_HIDE, hidden_input::read_line)?
    } else {
        tell(|page| page.sentence("Reading the API key from stdin."));
        read_key(stdin.lock())?
    };
    store_key(key, keychain_set)?;
    let value = json!({ "stored": true, "environmentWins": is_environment_set });
    print(json, &value, |page| draw_stored(page, is_environment_set))
}

fn typed_key(
    can_hide: bool,
    read_line: impl FnOnce() -> std::io::Result<Typed>,
) -> anyhow::Result<String> {
    if !can_hide {
        return Err(CommandExit::usage(format!(
            "stdin is a terminal and a typed key would be echoed; pipe the key instead, for example: {PIPE_EXAMPLE}"
        )));
    }
    ui::note(PROMPT);
    let typed = read_line();
    ui::note("\n");
    match typed.context("reading the key from the terminal")? {
        Typed::Line(line) => read_key(line.as_slice()),
        Typed::Interrupted => Err(CommandExit::silent(exit::CANCELLED)),
    }
}

fn store_key(
    key: String,
    store: impl FnOnce(&SecretString) -> ownserp_core::Result<()>,
) -> anyhow::Result<()> {
    store(&SecretString::from(key)).context("storing the key in the OS keychain")
}

fn draw_stored(page: &mut Page, is_environment_set: bool) {
    let mut details = Vec::new();
    if is_environment_set {
        details.push(Row::new("Warning", ENVIRONMENT_WINS));
    }
    details.push(Row::new(
        "Next",
        "nothing to restart: a running server uses the new key once Serper refuses the old one, or when it has none. Check it with:",
    ));
    page.change("Stored the API key in the OS keychain.", details);
    page.command(4, "ownserp doctor");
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
    let notes = notes_with(&settings, keychain_lookup);
    let value = summary_json(&settings, &notes, &problems);
    let printed = print(json, &value, |page| {
        draw_settings(page, &settings.describe(), &notes, &problems);
    });
    finish_after_print(problems_outcome(&problems), printed)
}

fn problems_outcome(problems: &[String]) -> anyhow::Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(CommandExit::silent(exit::FAILURE))
}

fn notes_with(settings: &Settings, lookup: impl FnOnce() -> KeychainLookup) -> Vec<String> {
    let shadow = (settings.api_key_source() == ApiKeySource::Environment).then(lookup);
    notes(settings, shadow.as_ref())
}

fn notes(settings: &Settings, shadow: Option<&KeychainLookup>) -> Vec<String> {
    let mut notes: Vec<String> = settings
        .profile_warning()
        .map(str::to_owned)
        .into_iter()
        .chain(settings.skipped_entries().iter().cloned())
        .collect();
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

fn summary_json(settings: &Settings, notes: &[String], problems: &[String]) -> Value {
    let mut value = json!({
        "settings": settings.describe(),
        "keychainError": settings.api_key_error(),
        "notes": notes,
    });
    if let Value::Object(fields) = &mut value
        && !problems.is_empty()
    {
        fields.insert("problems".to_owned(), json!(problems));
    }
    value
}

const SECTIONS: [(&str, &[&str]); 5] = [
    (
        "General",
        &[
            "profile",
            "api_key",
            "request_timeout_secs",
            "default_freshness",
            "auto_resolve_links",
        ],
    ),
    (
        "HTTP server",
        &[
            "http",
            "bind",
            "allowed_hosts",
            "bearer_token_file",
            "bearer_tokens",
            "token_store",
        ],
    ),
    ("Tools", &["enable_batch", "allowed_tools"]),
    (
        "Credits and ledger",
        &[
            "pack",
            "usd_per_1k",
            "per_call_credit_ceiling",
            "session_budget_credits",
            "ledger_dir",
        ],
    ),
    ("Memory cache", &["cache_ttl_secs", "cache_max_bytes"]),
];
const PATH_SETTINGS: [&str; 4] = ["profile", "bearer_token_file", "token_store", "ledger_dir"];

fn setting_rows(row: &SettingRow) -> Vec<Row> {
    let source = match row.set_by {
        Some(name) if name != row.name => format!("{}, {name}", row.source.label()),
        _ => row.source.label().to_owned(),
    };
    let value = value_words(&row.value);
    let shown = if PATH_SETTINGS.contains(&row.name) {
        Row::exact(row.name, &value)
    } else {
        Row::new(row.name, &value)
    };
    let mut rows = vec![shown.with_source(&source)];
    rows.extend(row.note.as_deref().map(|note| Row::new("  note", note)));
    rows
}

/// JSON keeps `<unset>` and `<none>`; a person reads `not set` and `none`.
fn value_words(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
    else {
        return value.to_owned();
    };
    inner
        .strip_prefix("unset")
        .map_or_else(|| inner.to_owned(), |rest| format!("not set{rest}"))
}

fn draw_settings(page: &mut Page, rows: &[SettingRow], notes: &[String], problems: &[String]) {
    let sections: Vec<(&str, Vec<Row>)> = SECTIONS
        .iter()
        .map(|(heading, names)| {
            let found = names
                .iter()
                .filter_map(|name| rows.iter().find(|row| row.name == *name));
            (*heading, found.flat_map(setting_rows).collect())
        })
        .collect();
    page.record(&sections);
    draw_lines(page, "Notes", notes);
    draw_lines(page, "Problems", problems);
    if !problems.is_empty() {
        page.blank();
        page.sentence("Each setting with a problem shows its default above until it is fixed.");
    }
}

fn draw_lines(page: &mut Page, heading: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    page.heading(heading);
    let rows: Vec<Vec<String>> = lines
        .iter()
        .enumerate()
        .map(|(index, line)| vec![format!("{}.", index + 1), line.clone()])
        .collect();
    page.table(2, &[], &rows);
    for command in lines.iter().flat_map(|line| commands_in(line)) {
        page.command(6, &command);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use ownserp_core::Overrides;

    use super::*;
    use crate::output::fixtures::{at_both_widths, drawn};
    use crate::scratch::{ScratchFolder, scratch_folder};

    fn settings_with(
        label: &str,
        env_key: Option<&str>,
        keychain_key: Option<&'static str>,
    ) -> (ScratchFolder, Settings) {
        let dir = scratch_folder("config", label);
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let variables: BTreeMap<String, String> = env_key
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
            |name| variables.get(name).cloned(),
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

    fn text_of(settings: &Settings, notes: &[String], problems: &[String]) -> String {
        drawn(None, |page| {
            draw_settings(page, &settings.describe(), notes, problems);
        })
    }

    #[test]
    fn every_setting_stands_in_one_section_with_its_source_and_the_key_masked() {
        let (_dir, settings) = settings_with_key();
        let text = text_of(&settings, &[], &[]);
        for row in settings.describe() {
            let label = format!("  {}:", row.name);
            let count = text.lines().filter(|line| line.starts_with(&label)).count();
            assert_eq!(count, 1, "{}: {text}", row.name);
        }
        assert!(
            text.lines().any(|line| line.contains("api_key:")
                && line.contains("****-key")
                && line.ends_with("environment, SERPER_API_KEY")),
            "{text}"
        );
        assert!(!text.contains("abcdefgh-test-key"), "{text}");
        let listed: usize = SECTIONS.iter().map(|(_, names)| names.len()).sum();
        assert_eq!(listed, settings.describe().len());
    }

    #[test]
    fn the_changes_to_the_stored_key_have_their_pages() {
        let shown = [
            at_both_widths(|page| draw_stored(page, false)),
            at_both_widths(|page| draw_stored(page, true)),
            at_both_widths(|page| draw_deletion(page, KeychainDeletion::Removed)),
            at_both_widths(|page| draw_deletion(page, KeychainDeletion::NoStoredKey)),
        ];
        insta::assert_snapshot!("config-key", shown.join("\n"));
    }

    #[test]
    fn the_json_rows_are_the_rows_doctor_prints() {
        let (_dir, settings) = settings_with_key();
        let value = summary_json(&settings, &[], &[]);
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
        let text = text_of(&settings, &shadowed, &[]);
        assert!(
            text.contains("Notes:\n  1.  the OS keychain also holds a key"),
            "{text}"
        );
        assert!(
            text.contains("      ownserp config delete-api-key\n"),
            "{text}"
        );
    }

    #[test]
    fn a_terminal_that_cannot_hide_the_key_is_refused_before_anything_is_read() {
        let error = typed_key(false, || panic!("read")).expect_err("terminal");
        let exit = error.downcast_ref::<CommandExit>().expect("command exit");
        assert_eq!(exit.code, exit::USAGE);
        assert!(
            exit.message
                .as_deref()
                .is_some_and(|message| message.contains("pipe the key instead")),
            "{error:#}"
        );
    }

    #[test]
    fn a_typed_key_is_checked_like_a_piped_one_and_ctrl_c_stops_with_its_code() {
        let typed = |line: &[u8]| typed_key(true, || Ok(Typed::Line(line.to_vec())));
        assert_eq!(typed(b" abc123 ").expect("key"), "abc123");
        assert_eq!(usage_code(typed(b"abc def")), Some(exit::USAGE));
        assert_eq!(usage_code(typed(b"")), Some(exit::USAGE));
        assert_eq!(
            usage_code(typed_key(true, || Ok(Typed::Interrupted))),
            Some(exit::CANCELLED)
        );
    }

    #[test]
    fn a_key_is_stored_once() {
        let stored = Cell::new(0);
        store_key("abc123".to_owned(), |_| {
            stored.set(stored.get() + 1);
            Ok(())
        })
        .expect("stored");
        assert_eq!(stored.get(), 1);
    }

    #[test]
    fn a_keychain_store_failure_keeps_the_core_error() {
        let error = store_key("abc123".to_owned(), |_| {
            Err(ownserp_core::Error::Config(
                "the keychain is locked".to_owned(),
            ))
        })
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
            KeychainDeletion::Removed
        );
        assert_eq!(
            delete_with(|| Ok(KeychainDeletion::NoStoredKey)).expect("empty"),
            KeychainDeletion::NoStoredKey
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
    fn show_reads_the_keychain_only_when_the_key_is_from_the_environment() {
        let (_dir, settings) = settings_with_key();
        assert_eq!(notes_with(&settings, || KeychainLookup::Stored).len(), 1);
        assert!(notes_with(&settings, || KeychainLookup::Empty).is_empty());
        let (_dir, settings) = settings_with("keychain-source", None, Some("abcdefgh-chain-key"));
        assert_eq!(settings.api_key_source(), ApiKeySource::Keychain);
        let notes = notes_with(&settings, || panic!("the keychain was read again"));
        assert!(!text_of(&settings, &notes, &[]).contains("abcdefgh-chain-key"));
    }

    #[test]
    fn a_setting_without_a_value_reads_as_words_and_a_repeated_key_name_is_left_out() {
        assert_eq!(value_words("<unset>"), "not set");
        assert_eq!(value_words("<none>"), "none");
        assert_eq!(
            value_words("<unset; the starter pack rate $1.00 applies>"),
            "not set; the starter pack rate $1.00 applies"
        );
        assert_eq!(value_words("****-key"), "****-key");
        let (_dir, settings) = settings_with_key();
        let text = text_of(&settings, &[], &[]);
        assert!(!text.contains('<'), "{text}");
        let json = summary_json(&settings, &[], &[]).to_string();
        assert!(json.contains("<unset>"), "{json}");
    }

    #[test]
    fn config_show_lists_each_problem_after_the_rows() {
        let (_dir, settings) = settings_with_key();
        let clean = summary_json(&settings, &[], &[]);
        assert!(clean.get("problems").is_none());
        let problems = ["configuration: request_timeout_secs is 0; use 1 to 600".to_owned()];
        let value = summary_json(&settings, &[], &problems);
        assert_eq!(value["problems"][0], problems[0].as_str());
        let text = text_of(&settings, &[], &problems);
        assert!(
            text.ends_with(
                "Problems:\n  1.  configuration: request_timeout_secs is 0; use 1 to 600\n\nEach setting with a problem shows its default above until it is fixed.\n"
            ),
            "{text}"
        );
        assert!(problems_outcome(&problems).is_err());
        assert!(problems_outcome(&[]).is_ok());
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
