//! Tests that the docs name every setting, error code, and tool the code defines.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "the document helpers fail loudly when a document lost its expected shape"
)]

use std::collections::BTreeSet;

use ownserp_core::{Overrides, PROBLEM_CODES, SPECS, SettingRow, Settings};

const README: &str = include_str!("../../../README.md");
const CONFIGURATION: &str = include_str!("../../../docs/configuration.md");
const OPERATIONS: &str = include_str!("../../../docs/operations.md");
const TOOLS: &str = include_str!("../../../docs/tools.md");
const TROUBLESHOOTING: &str = include_str!("../../../docs/troubleshooting.md");
const ERROR_SOURCE: &str = include_str!("../src/error.rs");
const RESPONSE_SOURCE: &str = include_str!("../src/response.rs");

const VARIABLES_WITHOUT_A_SETTING_ROW: [&str; 5] = [
    "OWNSERP_LOG_FORMAT",
    "OWNSERP_IN_CONTAINER",
    "OWNSERP_BEARER_TOKEN",
    "OWNSERP_PROTOCOL_VERSION",
    "OWNSERP_ALLOW_PARTIAL",
];

fn settings_with(set: &BTreeSet<&str>) -> Settings {
    let env = |name: &str| match name {
        "HOME" => Some("/ownserp-docs-test".to_owned()),
        "SERPER_API_KEY" => Some("docs-test-key".to_owned()),
        _ => set.contains(name).then(|| "set".to_owned()),
    };
    let (settings, _) =
        Settings::load_tolerant_with_keychain(Overrides::default(), env, || Ok(None))
            .expect("the settings resolve");
    settings
}

fn setting_rows() -> Vec<SettingRow> {
    settings_with(&BTreeSet::new()).describe()
}

fn removed_among(names: &BTreeSet<&str>) -> BTreeSet<String> {
    settings_with(names)
        .removed_variables()
        .into_iter()
        .map(|(old, _)| old)
        .collect()
}

fn in_backticks(text: &str, name: &str) -> bool {
    text.contains(&format!("`{name}`"))
}

fn registered_codes() -> Vec<&'static str> {
    let start = ERROR_SOURCE
        .find("pub(crate) mod code {")
        .expect("error.rs declares the code registry");
    let registry = &ERROR_SOURCE[start..];
    let registry = &registry[..registry.find("\n}").expect("the code registry ends")];
    registry
        .split('"')
        .filter(|part| part.starts_with("ownserp."))
        .collect()
}

fn registered_note_codes() -> Vec<&'static str> {
    let start = RESPONSE_SOURCE
        .find("pub(crate) mod note {")
        .expect("response.rs declares the note registry");
    let registry = &RESPONSE_SOURCE[start..];
    let registry = &registry[..registry.find("\n}").expect("the note registry ends")];
    registry
        .split('"')
        .filter(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character == '_')
        })
        .collect()
}

fn is_name_character(character: char) -> bool {
    character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
}

fn variable_names(text: &str) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    for (start, _) in text.match_indices("OWNSERP_") {
        let rest = &text[start..];
        let end = rest
            .find(|character: char| !is_name_character(character))
            .unwrap_or(rest.len());
        let name = rest[..end].trim_end_matches('_');
        if name.len() > "OWNSERP_".len() {
            names.insert(name);
        }
    }
    names
}

#[test]
fn the_configuration_page_names_every_variable_and_profile_key() {
    let rows = setting_rows();
    assert!(rows.len() >= 20, "describe() returned {} rows", rows.len());
    for row in &rows {
        if let Some(variable) = row.env_var {
            assert!(
                in_backticks(CONFIGURATION, variable),
                "docs/configuration.md does not name {variable} for {}",
                row.name
            );
        }
        if let Some(key) = row.profile_key {
            assert!(
                in_backticks(CONFIGURATION, key),
                "docs/configuration.md does not name the profile key {key}"
            );
        }
    }
    for variable in VARIABLES_WITHOUT_A_SETTING_ROW {
        assert!(
            in_backticks(CONFIGURATION, variable),
            "docs/configuration.md does not name {variable}"
        );
    }
}

#[test]
fn the_readme_and_the_configuration_page_name_only_real_variables() {
    let rows = setting_rows();
    let known: BTreeSet<&str> = rows
        .iter()
        .filter_map(|row| row.env_var)
        .chain(VARIABLES_WITHOUT_A_SETTING_ROW)
        .collect();
    for (page, text) in [
        ("README.md", README),
        ("docs/configuration.md", CONFIGURATION),
    ] {
        let unread: BTreeSet<&str> = variable_names(text)
            .into_iter()
            .filter(|name| !known.contains(name))
            .collect();
        let removed = removed_among(&unread);
        for name in unread {
            assert!(
                removed.contains(name),
                "{page} names {name}, which nothing reads and no removed variable warning names"
            );
        }
    }
}

#[test]
fn a_tuning_setting_has_a_profile_key_and_no_variable_once_its_variable_is_removed() {
    let tuning = [
        "pack",
        "usd_per_1k",
        "cache_ttl_secs",
        "cache_max_bytes",
        "per_call_credit_ceiling",
        "session_budget_credits",
        "enable_batch",
        "allowed_tools",
        "default_freshness",
        "auto_resolve_links",
        "request_timeout_secs",
    ];
    let rows = setting_rows();
    let old_names: Vec<String> = tuning
        .iter()
        .map(|name| format!("OWNSERP_{}", name.to_ascii_uppercase()))
        .collect();
    let removed = removed_among(&old_names.iter().map(String::as_str).collect());
    for (name, old) in tuning.iter().zip(&old_names) {
        let row = rows
            .iter()
            .find(|row| row.name == *name)
            .expect("describe() has a row for every tuning setting");
        assert_eq!(row.env_var, None, "{name} still reads a variable");
        assert_eq!(row.profile_key, Some(*name), "{name} has no profile key");
        assert!(removed.contains(old), "{old} is not a removed variable");
        assert!(
            in_backticks(CONFIGURATION, name),
            "docs/configuration.md does not name the profile key {name}"
        );
    }
}

#[test]
fn the_troubleshooting_page_names_every_rest_error_code() {
    let codes = registered_codes();
    assert!(
        codes.len() >= 20,
        "the code registry parsed to {} codes",
        codes.len()
    );
    for code in codes {
        assert!(
            in_backticks(TROUBLESHOOTING, code),
            "docs/troubleshooting.md does not name {code}"
        );
    }
}

#[test]
fn the_tools_page_names_every_tool() {
    for spec in SPECS {
        assert!(
            in_backticks(TOOLS, spec.name),
            "docs/tools.md does not name the {} tool",
            spec.name
        );
    }
}

#[test]
fn the_operations_page_names_every_problem_code() {
    let missing: Vec<&&str> = PROBLEM_CODES
        .iter()
        .filter(|code| !in_backticks(OPERATIONS, code))
        .collect();
    assert!(missing.is_empty(), "docs/operations.md lacks {missing:?}");
}

#[test]
fn the_tools_page_names_every_note_code() {
    let codes = registered_note_codes();
    assert!(
        codes.len() >= 7,
        "the note registry parsed to {} codes",
        codes.len()
    );
    for code in codes {
        assert!(
            in_backticks(TOOLS, code),
            "docs/tools.md does not name the note code {code}"
        );
    }
}
