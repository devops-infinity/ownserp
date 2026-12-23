use std::collections::BTreeMap;

use super::{Overrides, Settings};
use crate::error::Result;
use crate::scratch_dir::ScratchDir;

pub(super) fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

pub(super) fn load(
    label: &str,
    body: &str,
    pairs: &[(&str, &str)],
    overrides: Overrides,
) -> Result<Settings> {
    let scratch = ScratchDir::new(label);
    let profile = scratch.join("profile.toml");
    std::fs::write(&profile, body).expect("profile");
    load_overrides(
        Overrides {
            profile: Some(profile),
            ..overrides
        },
        pairs,
    )
}

pub(super) fn load_overrides(overrides: Overrides, pairs: &[(&str, &str)]) -> Result<Settings> {
    let variables = environment(pairs);
    Settings::load_with_keychain(overrides, |name| variables.get(name).cloned(), || Ok(None))
}

pub(super) fn base_overrides() -> Overrides {
    Overrides {
        ledger_dir: Some(std::env::temp_dir().join("ownserp-config-ledger")),
        cache_ttl_secs: Some(0),
        ..Overrides::default()
    }
}

pub(crate) fn settings_in(
    scratch: &ScratchDir,
    pairs: &[(&str, &str)],
    tweak: impl FnOnce(Overrides) -> Overrides,
) -> Settings {
    let settings = load_overrides(
        tweak(Overrides {
            profile: Some(scratch.profile()),
            ledger_dir: Some(scratch.path().to_path_buf()),
            cache_ttl_secs: Some(0),
            ..Overrides::default()
        }),
        pairs,
    )
    .expect("settings load");
    // Under umask 002 a test writes its profile open to the group, which is not what it tests.
    let _ = crate::file_safety::take_shared_files();
    settings
}
