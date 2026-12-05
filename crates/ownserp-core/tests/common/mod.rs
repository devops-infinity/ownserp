#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test helper fails loudly on any setup step that did not work"
)]

#[allow(dead_code, reason = "some test binaries never call it")]
#[path = "../../src/scratch_dir.rs"]
mod scratch_dir;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ownserp_core::{CallRecord, Ledger, Overrides, Settings};

pub(crate) use scratch_dir::ScratchDir;

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) static SCRATCH: SharedScratch = SharedScratch;

thread_local! {
    static THREAD_SCRATCH: ScratchDir = ScratchDir::new("shared");
}

#[allow(dead_code, reason = "some test binaries never call it")]
#[derive(Debug)]
pub(crate) struct SharedScratch;

#[allow(dead_code, reason = "some test binaries never call it")]
impl SharedScratch {
    pub(crate) fn join(&self, part: impl AsRef<Path>) -> PathBuf {
        THREAD_SCRATCH.with(|scratch| scratch.join(part))
    }

    pub(crate) fn with<T>(&self, use_scratch: impl FnOnce(&ScratchDir) -> T) -> T {
        THREAD_SCRATCH.with(use_scratch)
    }
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn overrides(scratch: &ScratchDir) -> Overrides {
    let mut overrides = Overrides::default();
    overrides.profile = Some(scratch.profile());
    overrides.ledger_dir = Some(scratch.path().to_path_buf());
    overrides.cache_ttl_secs = Some(0);
    overrides
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn no_env(_: &str) -> Option<String> {
    None
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn settings_in<F>(
    scratch: &ScratchDir,
    env: F,
    tweak: impl FnOnce(Overrides) -> Overrides,
) -> ownserp_core::Result<Settings>
where
    F: Fn(&str) -> Option<String>,
{
    Settings::load_with_keychain(tweak(overrides(scratch)), env, || Ok(None))
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn settings(scratch: &ScratchDir) -> Settings {
    settings_in(scratch, no_env, |overrides| overrides).expect("settings load")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn ledger_record(tool: &str) -> CallRecord {
    let mut record = CallRecord::default();
    record.tool = tool.to_owned();
    record.endpoint = format!("/{tool}");
    record.args_hash = "0".repeat(64);
    record.credits_estimated = 1;
    record.batch_multiplier = 1;
    record.status = "ok".to_owned();
    record
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn write_rows(path: &Path, count: usize) {
    let ledger = Ledger::open(path).expect("ledger");
    for _ in 0..count {
        ledger.append(ledger_record("search")).expect("append");
    }
}
