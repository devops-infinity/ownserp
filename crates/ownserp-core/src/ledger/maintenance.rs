use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{Error, Result, io};

use super::chain::{
    GENESIS, LEDGER_VERSION, Line, MAX_LINE_BYTES, links, parse_line, read_line_capped, read_rows,
    reader_from,
};
use super::file::{
    ensure_regular_file, ensure_same_file, file_label, file_matches, open_for_rotate,
    open_read_only, sync_dir, sync_parent_dir, wait_for_lock,
};
use super::reservations::{board_path, temp_path};
use super::{
    ARGS_KEY_FILE, LOCK_WAIT_LIMIT, LedgerInspection, LedgerRow, LedgerState, unix_seconds,
};

const LEDGER_FILE: &str = "calls.jsonl";
const REMOVE_LOCK_WAIT: Duration = Duration::from_secs(1);

type Verdict = (LedgerState, u64, String);

pub fn verify(path: &Path) -> Result<u64> {
    ensure_regular_file(path)?;
    let file = open_read_only(path).map_err(io("opening the ledger"))?;
    ensure_same_file(path, &file)?;
    wait_for_lock(&file, path, Instant::now() + LOCK_WAIT_LIMIT, false)?;
    let counted = count_chain(&file, path);
    let _ = file.unlock();
    counted
}

pub fn rotate(path: &Path) -> Result<(u64, PathBuf)> {
    archive_ledger(path, count_chain)
}

pub fn rotate_damaged(path: &Path) -> Result<(u64, PathBuf)> {
    archive_ledger(path, |file, path| {
        let (state, _, detail) = classify(file)?;
        if state == LedgerState::NewerFormat {
            return Err(Error::Ledger(format!(
                "{}: {detail}; upgrade ownserp to read it. The file was left in place",
                file_label(path)
            )));
        }
        valid_prefix(file)
    })
}

fn archive_ledger(
    path: &Path,
    count_rows: fn(&File, &Path) -> Result<u64>,
) -> Result<(u64, PathBuf)> {
    let file = open_for_rotate(path)?;
    wait_for_lock(&file, path, Instant::now() + LOCK_WAIT_LIMIT, true)?;
    let archived = ensure_same_file(path, &file)
        .and_then(|()| count_rows(&file, path))
        .and_then(|rows| {
            let archive = archive_path(path);
            std::fs::rename(path, &archive).map_err(io("archiving the ledger"))?;
            sync_parent_dir(path);
            Ok((rows, archive))
        });
    let _ = file.unlock();
    archived
}

fn archive_path(path: &Path) -> PathBuf {
    let stamp = unix_seconds();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("calls");
    let mut archive = parent.join(format!("{stem}-{stamp}.jsonl"));
    let mut counter = 1u32;
    while archive.exists() {
        archive = parent.join(format!("{stem}-{stamp}-{counter}.jsonl"));
        counter = counter.saturating_add(1);
    }
    archive
}

pub fn remove(ledger_dir: &Path) -> (Vec<PathBuf>, Option<Error>) {
    let mut removed = Vec::new();
    let candidates = match removable_files(ledger_dir) {
        Ok(candidates) => candidates,
        Err(error) => return (removed, Some(error)),
    };
    let held = match hold_for_removal(&ledger_dir.join(LEDGER_FILE)) {
        Ok(held) => held,
        Err(error) => return (removed, Some(error)),
    };
    let mut first_error = None;
    for path in candidates {
        match std::fs::remove_file(&path) {
            Ok(()) => removed.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(Error::Ledger(format!(
                        "cannot remove {}: {error}",
                        path.display()
                    )));
                }
            }
        }
    }
    if !removed.is_empty() {
        sync_dir(ledger_dir);
    }
    if let Some(file) = held {
        let _ = file.unlock();
    }
    (removed, first_error)
}

fn hold_for_removal(path: &Path) -> Result<Option<File>> {
    let Ok(file) = open_for_rotate(path) else {
        return Ok(None);
    };
    match wait_for_lock(&file, path, Instant::now() + REMOVE_LOCK_WAIT, true) {
        Ok(()) => Ok(Some(file)),
        Err(Error::LedgerBusy(_)) => Err(Error::LedgerBusy(format!(
            "{} is in use by a running ownserp process, so nothing was removed; stop the servers and commands that use this ledger, then run this again",
            file_label(path)
        ))),
        Err(_) => Ok(None),
    }
}

pub fn removable_files(ledger_dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(ledger_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(Error::Io {
                context: "listing the ledger directory",
                source,
            });
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io("listing the ledger directory"))?;
        let name = entry.file_name();
        if name.to_str().is_some_and(is_ledger_owned) {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

fn is_ledger_owned(name: &str) -> bool {
    let board = board_path(Path::new(LEDGER_FILE));
    name == LEDGER_FILE
        || Path::new(name) == board
        || Path::new(name) == temp_path(&board)
        || name == ARGS_KEY_FILE
        || name.starts_with("args.key.")
        || (name.starts_with("calls-") && name.ends_with(".jsonl"))
}

pub(super) fn inspect_within(path: &Path, wait: Duration) -> LedgerInspection {
    let file = match open_for_inspection(path, wait) {
        Ok(file) => file,
        Err(report) => return report,
    };
    let classified = classify(&file);
    let _ = file.unlock();
    match classified {
        Ok((state, rows, detail)) => LedgerInspection::report(state, rows, detail),
        Err(error) => not_regular(format!("the ledger could not be read: {error}")),
    }
}

fn open_for_inspection(path: &Path, wait: Duration) -> std::result::Result<File, LedgerInspection> {
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(LedgerInspection::report(
                LedgerState::Absent,
                0,
                "no ledger file exists yet",
            ));
        }
        Err(error) => {
            return Err(not_regular(format!(
                "the ledger's file type cannot be read: {error}"
            )));
        }
    };
    if found.file_type().is_symlink() {
        return Err(not_regular("the ledger path is a symbolic link"));
    }
    if !found.is_file() {
        return Err(not_regular("the ledger path is not a regular file"));
    }
    let file = open_read_only(path).map_err(|error| {
        not_regular(format!("the ledger cannot be opened for reading: {error}"))
    })?;
    if !matches!(file_matches(path, &file), Ok(true)) {
        return Err(not_regular("the ledger changed while it was opened"));
    }
    match wait_for_lock(&file, path, Instant::now() + wait, false) {
        Ok(()) => Ok(file),
        Err(Error::LedgerBusy(_)) => Err(LedgerInspection::report(
            LedgerState::Busy,
            0,
            format!(
                "another process held the ledger lock for the whole {} ms wait",
                wait.as_millis()
            ),
        )),
        Err(error) => Err(LedgerInspection::report(
            LedgerState::Busy,
            0,
            format!("the file system refused a lock on the ledger: {error}"),
        )),
    }
}

fn not_regular(detail: impl Into<String>) -> LedgerInspection {
    LedgerInspection::report(LedgerState::NotRegular, 0, detail)
}

fn classify(file: &File) -> Result<Verdict> {
    let mut reader = reader_from(file, 0)?;
    let mut previous = String::from(GENESIS);
    let mut rows = 0u64;
    loop {
        let raw = match read_line_capped(&mut reader) {
            Ok(Some(raw)) => raw,
            Ok(None) => break,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                return Ok(broken_line(
                    rows,
                    false,
                    format!(
                        "line {} passes the {MAX_LINE_BYTES} byte cap",
                        rows.saturating_add(1)
                    ),
                ));
            }
            Err(source) => {
                return Err(Error::Io {
                    context: "reading the ledger",
                    source,
                });
            }
        };
        let (row, terminated) = match parse_line(&raw) {
            (Line::Blank, true) => continue,
            (Line::Row(row), terminated) => (row, terminated),
            (Line::Blank | Line::Garbage(_), false) => return Ok(partial_tail(rows, false)),
            (Line::Garbage(_), true) => {
                return Ok(broken_line(
                    rows,
                    false,
                    format!("line {} is not a ledger row", rows.saturating_add(1)),
                ));
            }
        };
        if let Some(verdict) = judge_row(&row, terminated, &previous, rows) {
            return Ok(verdict);
        }
        previous = row.hash;
        rows = rows.saturating_add(1);
    }
    Ok((
        LedgerState::Healthy,
        rows,
        format!("{rows} rows; the hash chain verifies"),
    ))
}

fn judge_row(row: &LedgerRow, terminated: bool, previous: &str, rows: u64) -> Option<Verdict> {
    if row.v > LEDGER_VERSION {
        return Some((
            LedgerState::NewerFormat,
            rows,
            format!(
                "row {} is ledger format version {}, newer than this binary supports ({LEDGER_VERSION})",
                row.seq, row.v
            ),
        ));
    }
    let linked = links(previous, rows.saturating_add(1), row);
    if !terminated {
        return Some(partial_tail(rows, linked));
    }
    if !linked {
        return Some(broken_line(
            rows,
            true,
            format!("the hash chain breaks at sequence {}", row.seq),
        ));
    }
    None
}

fn partial_tail(rows: u64, linked: bool) -> Verdict {
    if linked {
        return (
            LedgerState::RepairableTail,
            rows,
            "the final row is complete but lacks its newline; the next write keeps it".to_owned(),
        );
    }
    if rows == 0 {
        return (
            LedgerState::Foreign,
            0,
            "the file holds content that is not a ledger row".to_owned(),
        );
    }
    (
        LedgerState::RepairableTail,
        rows,
        format!(
            "{rows} good rows, then a partial final line left by an interrupted write; the next write trims it"
        ),
    )
}

fn broken_line(rows: u64, parsed: bool, detail: String) -> Verdict {
    if rows == 0 && !parsed {
        return (LedgerState::Foreign, 0, detail);
    }
    (
        LedgerState::DamagedChain,
        rows,
        format!("{rows} good rows, then {detail}"),
    )
}

fn valid_prefix(file: &File) -> Result<u64> {
    let mut reader = reader_from(file, 0)?;
    let mut previous = String::from(GENESIS);
    let mut valid = 0u64;
    loop {
        let raw = match read_line_capped(&mut reader) {
            Ok(Some(raw)) => raw,
            Ok(None) => break,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => break,
            Err(source) => {
                return Err(Error::Io {
                    context: "reading the ledger",
                    source,
                });
            }
        };
        match parse_line(&raw) {
            (Line::Blank, _) => {}
            (Line::Row(row), true) if links(&previous, valid.saturating_add(1), &row) => {
                previous = row.hash;
                valid = valid.saturating_add(1);
            }
            _ => break,
        }
    }
    Ok(valid)
}

fn count_chain(file: &File, path: &Path) -> Result<u64> {
    let mut previous = String::from(GENESIS);
    let mut expected = 1u64;
    let (rows, _) = read_rows(file, path, 0, true, |row| {
        if !links(&previous, expected, row) {
            return Err(chain_break(&previous, expected, row));
        }
        expected = expected.saturating_add(1);
        previous.clone_from(&row.hash);
        Ok(())
    })?;
    Ok(rows)
}

fn chain_break(previous: &str, expected: u64, row: &LedgerRow) -> Error {
    if row.seq != expected {
        return Error::Ledger(format!(
            "sequence {} follows {}, which leaves a gap",
            row.seq,
            expected.saturating_sub(1)
        ));
    }
    if row.prev != previous {
        return Error::Ledger(format!("prev link mismatch at sequence {}", row.seq));
    }
    Error::Ledger(format!("hash mismatch at sequence {}", row.seq))
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::Path;
    use std::time::Duration;

    use super::{inspect_within, rotate, rotate_damaged, verify};
    use crate::ledger::chain::GENESIS;
    use crate::ledger::scratch::ScratchDir;
    use crate::ledger::testing::{
        append_raw, exclusive_holder, line_of, record, row_with, write_rows,
    };
    use crate::ledger::{Ledger, LedgerState};

    #[test]
    fn rotating_a_damaged_ledger_counts_the_good_prefix_and_archives_it() {
        let scratch = ScratchDir::new("ledger-rotate-damaged");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 2);
        append_raw(&path, b"{not a ledger row\n");
        let (rows, archive) = rotate_damaged(&path).expect("archive the damaged ledger");
        assert_eq!(rows, 2, "both good rows must be counted");
        assert!(!path.exists(), "the live path must move to the archive");
        assert!(archive.exists(), "the archive must exist");
    }

    #[test]
    fn rotating_a_newer_format_ledger_as_damaged_is_refused_and_leaves_the_file() {
        let scratch = ScratchDir::new("ledger-rotate-newer");
        let path = scratch.join("calls.jsonl");
        let text = line_of(&row_with(1, GENESIS, 2));
        std::fs::write(&path, &text).expect("write");
        let error = rotate_damaged(&path).expect_err("a newer ledger must not be archived");
        assert!(error.to_string().contains("version 2"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            text,
            "the file must stay as it was"
        );
    }

    #[test]
    fn rotate_while_a_handle_is_open_starts_a_new_chain() {
        let scratch = ScratchDir::new("ledger-rotate-open");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("first row");
        let (rows, archive) = rotate(&path).expect("rotate");
        assert_eq!(rows, 1);
        let appended = ledger.append(record()).expect("append after rotate");
        assert_eq!(appended.seq, 1);
        assert_eq!(appended.prev, GENESIS);
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        assert_eq!(verify(&archive).expect("archive verifies"), 1);
        assert_eq!(verify(&path).expect("new chain verifies"), 1);
        drop(ledger);
    }

    #[test]
    fn a_rotate_refuses_a_file_replaced_while_it_waited() {
        let scratch = ScratchDir::new("ledger-rotate-race");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        let holder = exclusive_holder(&path);
        let rotating = {
            let path = path.clone();
            std::thread::spawn(move || rotate(&path))
        };
        std::thread::sleep(Duration::from_millis(150));
        let replacement = path.with_extension("replacement");
        std::fs::write(&replacement, b"").expect("replacement");
        std::fs::rename(&replacement, &path).expect("swap in a new file");
        let _ = holder.unlock();
        let outcome = rotating.join().expect("join");
        assert!(
            outcome.is_err(),
            "a rotate must not move a file it no longer owns"
        );
    }

    #[test]
    fn a_torn_first_row_is_foreign_and_names_the_archive_command() {
        let scratch = ScratchDir::new("ledger-torn-first-row");
        let path = scratch.join("calls.jsonl");
        std::fs::write(&path, b"{\"seq\":1,\"ts_unix\":").expect("torn first row");
        let inspection = inspect_within(&path, Duration::from_millis(60));
        assert_eq!(inspection.state, LedgerState::Foreign, "{inspection:?}");
        assert!(
            inspection
                .next_step
                .contains("ownserp audit rotate --archive-damaged"),
            "{}",
            inspection.next_step
        );
        let (rows, archive) = rotate_damaged(&path).expect("the named command works");
        assert_eq!(rows, 0);
        assert!(archive.exists() && !path.exists());
    }

    #[test]
    fn rotate_keeps_the_reservation_file_for_calls_still_in_flight() {
        let scratch = ScratchDir::new("ledger-rotate-keeps-board");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        let held = ledger.reserve(4, 10).expect("reservation");
        let board = crate::ledger::reservations::board_path(&path);
        let before = std::fs::read(&board).expect("the claim is on disk");
        rotate(&path).expect("rotate");
        assert_eq!(
            std::fs::read(&board).expect("the claim survives the rotate"),
            before
        );
        let other = Ledger::open(&path).expect("a handle on the new chain");
        assert!(
            other.reserve(7, 10).is_err(),
            "a claim held across the rotate still counts in the new chain"
        );
        drop(held);
        drop((ledger, other));
    }

    #[test]
    fn verify_reports_a_missing_ledger() {
        let scratch = ScratchDir::new("ledger-verify-missing");
        let path = scratch.join("calls.jsonl");
        assert!(
            verify(&path).is_err(),
            "a missing ledger must not pass as zero rows"
        );
    }

    #[test]
    fn verify_reports_a_damaged_tail() {
        let scratch = ScratchDir::new("ledger-verify-tail");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        append_raw(&path, b"{\"seq\":2");
        assert!(
            verify(&path).is_err(),
            "a partial final line must be reported, not skipped"
        );
    }

    #[test]
    fn verify_reports_a_gap_in_the_sequence() {
        let scratch = ScratchDir::new("ledger-verify-gap");
        let path = scratch.join("calls.jsonl");
        let first = row_with(1, GENESIS, 0);
        let third = row_with(3, &first.hash, 0);
        std::fs::write(&path, format!("{}{}", line_of(&first), line_of(&third))).expect("write");
        assert!(
            verify(&path).is_err(),
            "a gap in the sequence must be refused"
        );
    }

    fn build_state(state: LedgerState, path: &Path) -> Option<File> {
        match state {
            LedgerState::Absent => {}
            LedgerState::Healthy => write_rows(path, 2),
            LedgerState::RepairableTail => {
                write_rows(path, 1);
                append_raw(path, b"{\"seq\":2,\"ts");
            }
            LedgerState::DamagedChain => {
                write_rows(path, 2);
                append_raw(path, b"{broken}\n");
            }
            LedgerState::NewerFormat => {
                std::fs::write(path, line_of(&row_with(1, GENESIS, 2))).expect("write");
            }
            LedgerState::Foreign => std::fs::write(path, b"hello\n").expect("write"),
            LedgerState::NotRegular => std::fs::create_dir_all(path).expect("dir"),
            LedgerState::Busy => {
                write_rows(path, 1);
                return Some(exclusive_holder(path));
            }
        }
        None
    }

    #[test]
    fn every_ledger_state_has_a_next_step_and_opens_only_when_usable() {
        let short = Duration::from_millis(60);
        for &state in LedgerState::ALL {
            let scratch = ScratchDir::new(&format!("ledger-state-{}", state.as_str()));
            let path = scratch.join("calls.jsonl");
            let holder = build_state(state, &path);
            let inspection = inspect_within(&path, short);
            assert_eq!(inspection.state, state, "{inspection:?}");
            assert!(!inspection.next_step.is_empty(), "{state}");
            assert!(!inspection.detail.is_empty(), "{state}");
            let offers_archive = inspection.next_step.contains("--archive-damaged");
            assert_eq!(
                offers_archive,
                matches!(state, LedgerState::DamagedChain | LedgerState::Foreign),
                "{state}: {}",
                inspection.next_step
            );
            match Ledger::open_within(&path, short) {
                Ok(ledger) => {
                    assert!(state.is_usable(), "{state} must not open");
                    ledger.reserve(1, 100).expect("a usable ledger reserves");
                    drop(ledger);
                }
                Err(error) => {
                    assert!(!state.is_usable(), "{state} must open: {error}");
                    assert!(!error.remedy().is_empty(), "{state}");
                }
            }
            drop(holder);
        }
    }
}
