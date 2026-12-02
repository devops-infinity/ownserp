#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::{Path, PathBuf};

use ownserp_core::{CallRecord, Ledger, LedgerState, args_key_path, remove, rotate, verify};

fn fresh_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ownserp-ledger-files-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn record() -> CallRecord {
    CallRecord {
        tool: "search".to_owned(),
        endpoint: "/search".to_owned(),
        args_hash: "0".repeat(64),
        credits_estimated: 1,
        batch_multiplier: 1,
        status: "ok".to_owned(),
        ..CallRecord::default()
    }
}

fn write_rows(path: &Path, count: usize) {
    let ledger = Ledger::open(path).expect("ledger");
    for _ in 0..count {
        ledger.append(record()).expect("append");
    }
}

#[test]
fn the_arguments_key_lives_inside_the_ledger_directory() {
    let dir = fresh_dir("key-path");
    assert_eq!(args_key_path(&dir), dir.join("args.key"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_deletes_every_ledger_file_and_nothing_else() {
    let dir = fresh_dir("remove");
    let ledger = dir.join("calls.jsonl");
    write_rows(&ledger, 1);
    let (_, archive) = rotate(&ledger).expect("rotate");
    write_rows(&ledger, 1);
    for name in ["args.key", "args.key.9-t", "notes.txt"] {
        std::fs::write(dir.join(name), b"x").expect("write");
    }
    let (removed, failed) = remove(&dir);
    assert!(failed.is_none(), "{failed:?}");
    let mut expected = vec![
        archive,
        dir.join("args.key"),
        dir.join("args.key.9-t"),
        ledger.clone(),
    ];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(
        dir.join("notes.txt").exists(),
        "a file ownserp did not write stays"
    );
    let (again, failed) = remove(&dir);
    assert!(
        again.is_empty() && failed.is_none(),
        "a second run finds nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_reports_what_it_deleted_when_a_later_delete_fails() {
    let dir = fresh_dir("remove-partial");
    std::fs::create_dir_all(dir.join("calls-0.jsonl")).expect("a directory in the way");
    std::fs::write(dir.join("calls.jsonl"), b"").expect("ledger");
    std::fs::write(dir.join("args.key"), b"x").expect("key");
    let (removed, failed) = remove(&dir);
    assert!(
        failed.is_some(),
        "the directory cannot be removed as a file"
    );
    assert_eq!(removed, vec![dir.join("args.key"), dir.join("calls.jsonl")]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remove_on_a_missing_directory_removes_nothing() {
    let dir = fresh_dir("remove-missing").join("absent");
    let (removed, failed) = remove(&dir);
    assert!(removed.is_empty() && failed.is_none());
}

#[test]
fn inspect_names_the_state_and_a_next_step() {
    let dir = fresh_dir("inspect");
    let path = dir.join("calls.jsonl");
    let absent = Ledger::inspect(&path);
    assert_eq!(absent.state, LedgerState::Absent);
    write_rows(&path, 3);
    let healthy = Ledger::inspect(&path);
    assert_eq!((healthy.state, healthy.rows), (LedgerState::Healthy, 3));
    assert_eq!(verify(&path).expect("verify"), 3);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open");
    std::io::Write::write_all(&mut file, b"{\"seq\":4").expect("partial");
    drop(file);
    let tail = Ledger::inspect(&path);
    assert_eq!((tail.state, tail.rows), (LedgerState::RepairableTail, 3));
    assert!(
        !tail.next_step.contains("--archive-damaged"),
        "{}",
        tail.next_step
    );
    assert_eq!(
        std::fs::read(&path).expect("read").last(),
        Some(&b'4'),
        "inspect must not repair the file"
    );
    for state in LedgerState::ALL {
        assert!(!state.next_step().is_empty(), "{state}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
