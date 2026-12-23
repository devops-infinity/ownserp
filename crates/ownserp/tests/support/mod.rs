#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test helper fails loudly on any setup step that did not work"
)]

#[path = "../../src/scratch.rs"]
mod scratch;

use std::process::Command;

pub(crate) use scratch::{ScratchFolder, scratch_folder};

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn ownserp() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ownserp"));
    command.env("TERM", "xterm");
    for variable in [
        "NO_COLOR",
        "CLICOLOR_FORCE",
        "COLUMNS",
        "RUST_LOG",
        "RUST_BACKTRACE",
    ] {
        command.env_remove(variable);
    }
    command
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn clear_environment(command: &mut Command) -> &mut Command {
    command.env_clear();
    if let Some(coverage_file) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", coverage_file);
    }
    command
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn isolated(dir: &std::path::Path) -> Command {
    let mut command = ownserp();
    clear_environment(&mut command)
        .env("TERM", "xterm")
        .env("HOME", dir)
        .env("RUST_LOG", "off")
        .env("SERPER_API_KEY", "abcdefgh-test-key");
    command
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn profile_flags(
    dir: &std::path::Path,
    profile: &std::path::Path,
) -> [std::ffi::OsString; 4] {
    [
        "--profile".into(),
        profile.into(),
        "--ledger-dir".into(),
        dir.join("ledger").into(),
    ]
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn scratch_with_profile(name: &str) -> (ScratchFolder, std::path::PathBuf) {
    scratch_with_profile_text(name, "")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn scratch_with_profile_text(
    name: &str,
    text: &str,
) -> (ScratchFolder, std::path::PathBuf) {
    let dir = scratch_folder("cli", name);
    let profile = dir.join("profile.toml");
    std::fs::write(&profile, text).expect("profile");
    // Under umask 002 the first command would log that it closed the file.
    #[cfg(unix)]
    std::fs::set_permissions(
        &profile,
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .expect("mode");
    (dir, profile)
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn parse_json(bytes: &[u8]) -> ownserp_core::serde_json::Value {
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    assert_eq!(text.trim().lines().count(), 1, "one document: {text}");
    ownserp_core::serde_json::from_str(&text).expect("json")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn ledger_record(tool: &str) -> ownserp_core::CallRecord {
    let mut record = ownserp_core::CallRecord::default();
    record.tool = tool.to_owned();
    record.endpoint = "/search".to_owned();
    record.args_hash = "0".repeat(64);
    record.credits_estimated = 1;
    record.batch_multiplier = 1;
    record.duration_ms = 2;
    record.status = "ok".to_owned();
    record.response_bytes = 10;
    record.tokens = 2;
    record.tokens_saved = 1;
    record
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn seed_ledger(ledger_dir: &std::path::Path, rows: usize) -> std::path::PathBuf {
    std::fs::create_dir_all(ledger_dir).expect("ledger dir");
    let path = ledger_dir.join("calls.jsonl");
    let ledger = ownserp_core::Ledger::open(&path).expect("ledger");
    for _ in 0..rows {
        ledger.append(ledger_record("search")).expect("append");
    }
    drop(ledger);
    path
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn run_in(
    dir: &std::path::Path,
    profile: &std::path::Path,
    words: &[&str],
) -> std::process::Output {
    isolated(dir)
        .args(words)
        .args(profile_flags(dir, profile))
        .output()
        .expect("run")
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn text_of(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[allow(dead_code, reason = "some test binaries never call it")]
pub(crate) fn run_with_stdin(command: &mut Command, input: &[u8]) -> std::process::Output {
    use std::io::Write;
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input)
        .expect("write stdin");
    child.wait_with_output().expect("wait")
}
