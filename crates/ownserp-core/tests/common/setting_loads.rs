use std::path::Path;

use ownserp_core::{Overrides, SecretString, SettingRow, Settings};

use crate::common::environment;

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn overrides(dir: &Path, profile_body: &str) -> Overrides {
    let profile = dir.join("profile.toml");
    std::fs::write(&profile, profile_body).expect("profile");
    {
        let mut overrides = Overrides::default();
        overrides.profile = Some(profile);
        overrides.ledger_dir = Some(dir.join("ledger"));
        overrides
    }
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn no_keychain() -> ownserp_core::Result<Option<SecretString>> {
    Ok(None)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn strict(
    overrides: Overrides,
    pairs: &[(&str, &str)],
) -> ownserp_core::Result<Settings> {
    let variables = environment(pairs);
    Settings::load_with_keychain(overrides, |name| variables.get(name).cloned(), no_keychain)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn tolerant(overrides: Overrides, pairs: &[(&str, &str)]) -> (Settings, Vec<String>) {
    let variables = environment(pairs);
    Settings::load_tolerant_with_keychain(
        overrides,
        |name| variables.get(name).cloned(),
        no_keychain,
    )
    .expect("tolerant load")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn row<'a>(rows: &'a [SettingRow], name: &str) -> &'a SettingRow {
    rows.iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("no row {name}"))
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) const SPEND_CAP_TOKEN: (&str, &str) = (
    "OWNSERP_BEARER_TOKENS",
    "ci:jjjjjjjj-0918273645AKBLCMDNEOFPGQHR",
);

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn refusal_texts(settings: &Settings) -> Vec<String> {
    settings
        .serve_refusals()
        .iter()
        .map(ToString::to_string)
        .collect()
}
