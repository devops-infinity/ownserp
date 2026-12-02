#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(
    dead_code,
    reason = "each test binary uses a different part of the shared helpers"
)]

#[path = "../../src/scratch_dir.rs"]
mod scratch_dir;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use ownserp_core::{CallRecord, Ledger, Overrides, Settings};

pub(crate) use scratch_dir::ScratchDir;

pub(crate) static SCRATCH: LazyLock<ScratchDir> = LazyLock::new(|| ScratchDir::new("shared"));

pub(crate) fn overrides(scratch: &ScratchDir) -> Overrides {
    Overrides {
        profile: Some(scratch.profile()),
        ledger_dir: Some(scratch.path().to_path_buf()),
        cache_ttl_secs: Some(0),
        ..Overrides::default()
    }
}

pub(crate) fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

pub(crate) fn no_env(_: &str) -> Option<String> {
    None
}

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

pub(crate) fn settings(scratch: &ScratchDir) -> Settings {
    settings_in(scratch, no_env, |overrides| overrides).expect("settings load")
}

pub(crate) fn ledger_record(tool: &str) -> CallRecord {
    CallRecord {
        tool: tool.to_owned(),
        endpoint: format!("/{tool}"),
        args_hash: "0".repeat(64),
        credits_estimated: 1,
        batch_multiplier: 1,
        status: "ok".to_owned(),
        ..CallRecord::default()
    }
}

pub(crate) fn write_rows(path: &Path, count: usize) {
    let ledger = Ledger::open(path).expect("ledger");
    for _ in 0..count {
        ledger.append(ledger_record("search")).expect("append");
    }
}
