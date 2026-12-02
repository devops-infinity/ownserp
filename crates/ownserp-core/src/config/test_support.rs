use std::collections::BTreeMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use super::{Overrides, Settings};
use crate::error::Result;

pub(crate) struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    pub(crate) fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ownserp-config-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create the scratch directory");
        Self { path }
    }
}

impl Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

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
    let map = environment(pairs);
    Settings::load_with_keychain(overrides, |name| map.get(name).cloned(), || Ok(None))
}

pub(super) fn base_overrides() -> Overrides {
    Overrides {
        ledger_dir: Some(std::env::temp_dir().join("ownserp-config-ledger")),
        cache_ttl_secs: Some(0),
        ..Overrides::default()
    }
}
