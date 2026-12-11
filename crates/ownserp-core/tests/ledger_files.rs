//! Tests for removing, inspecting, and rotating ledger files.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test fails loudly on any value it did not expect"
)]

mod common;

use common::{ScratchDir, ledger_record, write_rows};
use ownserp_core::{Ledger, LedgerState, remove, rotate, verify};

#[test]
fn remove_deletes_every_ledger_file_and_nothing_else() {
    let dir = ScratchDir::new("ledger-files-remove");
    let ledger = dir.join("calls.jsonl");
    write_rows(&ledger, 1);
    let (_, archive) = rotate(&ledger).expect("rotate");
    write_rows(&ledger, 1);
    for name in [
        "args.key",
        "args.key.9-0123456789abcdef",
        "args.key.lock",
        "args.key.old",
        "notes.txt",
        "calls.reservations.jsonl",
        "calls.reservations.jsonl.tmp",
        "reservations.jsonl",
    ] {
        std::fs::write(dir.join(name), b"x").expect("write");
    }
    let (removed, failed) = remove(&dir);
    assert!(failed.is_none(), "{failed:?}");
    let mut expected = vec![
        archive,
        dir.join("args.key"),
        dir.join("args.key.9-0123456789abcdef"),
        dir.join("args.key.lock"),
        dir.join("calls.reservations.jsonl"),
        dir.join("calls.reservations.jsonl.tmp"),
        ledger.clone(),
    ];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(
        dir.join("notes.txt").exists()
            && dir.join("reservations.jsonl").exists()
            && dir.join("args.key.old").exists(),
        "a file ownserp did not write stays"
    );
    let (again, failed) = remove(&dir);
    assert!(
        again.is_empty() && failed.is_none(),
        "a second run finds nothing"
    );
}

#[test]
fn remove_reports_what_it_deleted_when_a_later_delete_fails() {
    let dir = ScratchDir::new("ledger-files-remove-partial");
    std::fs::create_dir_all(dir.join("calls-0.jsonl")).expect("a directory in the way");
    std::fs::write(dir.join("calls.jsonl"), b"").expect("ledger");
    std::fs::write(dir.join("args.key"), b"x").expect("key");
    let (removed, failed) = remove(&dir);
    assert!(
        failed.is_some(),
        "the directory cannot be removed as a file"
    );
    assert_eq!(removed, vec![dir.join("args.key"), dir.join("calls.jsonl")]);
}

#[test]
fn remove_on_a_missing_directory_removes_nothing() {
    let scratch = ScratchDir::new("ledger-files-remove-missing");
    let dir = scratch.join("absent");
    let (removed, failed) = remove(&dir);
    assert!(removed.is_empty() && failed.is_none());
}

#[test]
fn inspect_names_the_state_and_a_next_step() {
    let dir = ScratchDir::new("ledger-files-inspect");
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
}

#[test]
fn ledger_rotate_keeps_the_reservation_file_and_inspect_ignores_it() {
    let dir = ScratchDir::new("ledger-files-rotate-reservations");
    let path = dir.join("calls.jsonl");
    write_rows(&path, 2);
    let board = dir.join("calls.reservations.jsonl");
    std::fs::write(&board, b"{not a record}\n").expect("damaged reservation file");
    let inspected = Ledger::inspect(&path);
    assert_eq!(
        (inspected.state, inspected.rows),
        (LedgerState::Healthy, 2),
        "the chain state does not depend on the reservation file"
    );
    assert_eq!(verify(&path).expect("verify"), 2);
    let (rows, archive) = rotate(&path).expect("rotate");
    assert_eq!(rows, 2);
    assert!(archive.exists());
    assert!(
        board.exists(),
        "rotate keeps the reservation file for calls still in flight"
    );
    let refused = Ledger::open(&path).expect("reopen");
    assert!(
        !refused.healthy(),
        "a damaged reservation file reads not ready from the open"
    );
    assert!(
        refused
            .reserve(
                ownserp_core::Credits::new(3),
                ownserp_core::Credits::new(10)
            )
            .is_err(),
        "a damaged reservation file still fails closed after a rotate"
    );
    let ledger = Ledger::open(&path).expect("another handle");
    std::fs::remove_file(&board).expect("remove the damaged file");
    assert!(ledger.recover_if_unhealthy(), "a removed file heals");
    assert!(
        ledger
            .reserve(
                ownserp_core::Credits::new(3),
                ownserp_core::Credits::new(10)
            )
            .is_ok(),
        "the new chain reserves"
    );
}

#[test]
fn remove_refuses_while_another_process_holds_the_ledger_lock() {
    let dir = ScratchDir::new("ledger-files-remove-busy");
    let path = dir.join("calls.jsonl");
    write_rows(&path, 1);
    std::fs::write(dir.join("args.key"), b"x").expect("key");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(&path)
        .expect("holder");
    holder.try_lock().expect("exclusive lock");
    let (removed, failed) = remove(&dir);
    assert!(removed.is_empty(), "nothing is deleted under a live writer");
    assert!(
        matches!(failed, Some(ownserp_core::Error::LedgerBusy(_))),
        "{failed:?}"
    );
    assert!(path.exists() && dir.join("args.key").exists());
    holder.unlock().expect("unlock");
    let (removed, failed) = remove(&dir);
    assert!(failed.is_none(), "{failed:?}");
    assert_eq!(removed, vec![dir.join("args.key"), path]);
}

#[test]
fn a_chain_with_rows_before_and_after_the_caller_field_verifies() {
    let dir = ScratchDir::new("ledger-files-caller");
    let path = dir.join("calls.jsonl");
    write_rows(&path, 2);
    let ledger = Ledger::open(&path).expect("ledger");
    let mut called = ledger_record("search");
    called.caller = Some("alpha".to_owned());
    let row = ledger.append(called).expect("a row with a caller");
    assert_eq!(row.seq, 3);
    drop(ledger);
    assert_eq!(verify(&path).expect("the mixed chain verifies"), 3);
    let text = std::fs::read_to_string(&path).expect("read");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(
        lines[..2].iter().all(|line| !line.contains("\"caller\"")),
        "rows with no caller store no caller field: {text}"
    );
    assert!(lines[2].contains(r#""caller":"alpha""#), "{text}");
    let edited = text.replace(r#""caller":"alpha""#, r#""caller":"beta""#);
    std::fs::write(&path, edited).expect("edit the caller");
    assert!(
        verify(&path).is_err(),
        "the hash chain covers the caller, so an edited caller fails verification"
    );
}
