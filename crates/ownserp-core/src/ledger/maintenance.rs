use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{Error, Result, io};
use crate::file_safety::{open_read_no_follow, sync_dir};
use crate::utc::unix_now;

use super::chain::{
    ChainState, Cursor, GENESIS, LEDGER_VERSION, Line, MAX_LINE_BYTES, WriteFault, links,
    load_chain, parse_line, read_line_capped, read_rows, reader_from, settle_tail,
};
use super::convert::{convert_before_reading, convert_file, old_archive};
use super::file::{
    ASIDE_TEMP_EXTENSION, ensure_regular_file, ensure_same_file, file_label, file_matches,
    open_for_rotate, remove_if_present, wait_for_lock,
};
use super::heal::salvage;
use super::inner::{book_abandoned, is_abandoned, unrecorded_expired};
use super::reservations::{
    Board, BoardFault, Share, Timing, board_path, clock_millis, temp_fault, temp_path,
};
use super::rollover::{Carry, carried_rows, fresh_chain_path, start_carried_chain};
use super::{
    ARGS_KEY_FILE, ARGS_KEY_LOCK_FILE, LEDGER_FILE, LOCK_WAIT_LIMIT, LedgerInspection, LedgerRow,
    LedgerState, ReservationState, ledger_stem,
};
use super::{
    RUN_ONCE_DIR, RUN_ONCE_LOCK_FILE, RUN_ONCE_STORE_FILE, RUN_ONCE_TEMP_FILE, WORK_STATES_DIR,
};

const REMOVE_LOCK_WAIT: Duration = Duration::from_secs(1);
const REMOVE_BUSY: &str = "so nothing was removed; stop the servers and commands that use this ledger, then run this again";
const CLEAR_BUSY: &str =
    "so the reservation file was left in place; wait a moment and run this again";
const RUN_ONCE_FILES: [&str; 3] = [RUN_ONCE_STORE_FILE, RUN_ONCE_TEMP_FILE, RUN_ONCE_LOCK_FILE];

type Verdict = (LedgerState, u64, String);

#[derive(Debug, Default)]
struct Abandoned {
    rows: u64,
    credits: u64,
}

impl Abandoned {
    fn count(&mut self, row: &LedgerRow) {
        if is_abandoned(&row.tool, &row.status) {
            self.rows = self.rows.saturating_add(1);
            self.credits = self.credits.saturating_add(u64::from(
                row.credits_actual.unwrap_or(row.credits_estimated),
            ));
        }
    }
}

/// Checks the hash chain of the ledger file and returns the number of rows.
pub fn verify(path: &Path) -> Result<u64> {
    convert_before_reading(path, LOCK_WAIT_LIMIT);
    if let Some((rows, is_intact)) = old_archive(path) {
        return is_intact.then_some(rows).ok_or_else(|| {
            Error::Ledger(format!(
                "the hash chain of {} does not verify",
                file_label(path)
            ))
        });
    }
    ensure_regular_file(path)?;
    let file = open_read_no_follow(path).map_err(io("opening the ledger"))?;
    ensure_same_file(path, &file)?;
    wait_for_lock(&file, path, Instant::now() + LOCK_WAIT_LIMIT, false)?;
    let counted = count_chain(&file, path);
    let _ = file.unlock();
    counted
}

/// Archives a verified ledger and starts a fresh chain that keeps each caller's last 24 hours; returns the row count and the archive path.
pub fn rotate(path: &Path) -> Result<(u64, PathBuf)> {
    convert_file(path, LOCK_WAIT_LIMIT);
    let file = open_for_rotate(path)?;
    wait_for_lock(&file, path, Instant::now() + LOCK_WAIT_LIMIT, true)?;
    let rotated = ensure_same_file(path, &file).and_then(|()| {
        let mut cursor = load_chain(&file, path)?;
        settle_tail(&file, path, &mut cursor, true)?;
        let (cursor, board) = book_expired_claims(&file, path, cursor)?;
        let rows = count_chain(&file, path)?;
        let carried = carried_rows(&cursor, board.as_ref(), Carry::CallerWindows, unix_now());
        start_carried_chain(&file, path, archive_path(path), carried).map(|archive| (rows, archive))
    });
    let _ = file.unlock();
    rotated
}

fn book_expired_claims(
    file: &File,
    path: &Path,
    cursor: Cursor,
) -> Result<(Cursor, Option<Board>)> {
    let board_file = board_path(path);
    let board = match Board::read(&board_file, clock_millis(), Timing::STANDARD) {
        Ok(board) => board,
        Err(error) => {
            tracing::warn!(%error, "the rotate left the reservation file as it was; its expired claims are recorded in the fresh chain once the file is readable");
            return Ok((cursor, None));
        }
    };
    let expired = unrecorded_expired(&board, "", &cursor);
    if expired.is_empty() {
        return Ok((cursor, Some(board)));
    }
    let mut chain = ChainState {
        cursor,
        identity: None,
    };
    book_abandoned(&mut chain, file, path, &expired, WriteFault::None)?;
    let recorded_claim_ids = &chain.cursor.recorded_claim_ids;
    let board = match board.publish(&board_file, "", &Share::default(), recorded_claim_ids) {
        Ok(()) => Board::read(&board_file, clock_millis(), Timing::STANDARD).ok(),
        Err(error) => {
            tracing::warn!(%error, "the expired claims were recorded in the archived chain and stay in the reservation file, so the fresh chain records them again");
            Some(board)
        }
    };
    Ok((chain.cursor, board))
}

/// Archives a damaged ledger and starts a fresh chain that keeps each caller's last 24 hours; returns the count of rows that verify and the archive path.
pub fn rotate_damaged(path: &Path) -> Result<(u64, PathBuf)> {
    convert_file(path, LOCK_WAIT_LIMIT);
    let file = open_for_rotate(path)?;
    wait_for_lock(&file, path, Instant::now() + LOCK_WAIT_LIMIT, true)?;
    let rotated = ensure_same_file(path, &file).and_then(|()| {
        let (state, _, detail) = classify(&file)?;
        if state == LedgerState::NewerFormat {
            return Err(Error::Ledger(format!(
                "{}: {detail}; upgrade ownserp to read it. The file was left in place",
                file_label(path)
            )));
        }
        let rows = valid_prefix(&file)?;
        let cursor = salvage(&file)?.cursor;
        let board = Board::read(&board_path(path), clock_millis(), Timing::STANDARD).ok();
        let carried = carried_rows(&cursor, board.as_ref(), Carry::CallerWindows, unix_now());
        start_carried_chain(&file, path, archive_path(path), carried).map(|archive| (rows, archive))
    });
    let _ = file.unlock();
    rotated
}

pub(super) fn archive_path(path: &Path) -> PathBuf {
    free_path(path, &unix_now().to_string())
}

pub(super) fn aside_path(path: &Path, mark: &str) -> PathBuf {
    free_path(path, &format!("{}-{mark}", unix_now()))
}

fn free_path(path: &Path, stamp: &str) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(ledger_stem());
    let mut archive = parent.join(format!("{stem}-{stamp}.jsonl"));
    let mut counter = 1u32;
    while archive.exists() {
        archive = parent.join(format!("{stem}-{stamp}-{counter}.jsonl"));
        counter = counter.saturating_add(1);
    }
    archive
}

/// Deletes every file the ledger owns in the directory; returns the deleted paths and the first error, if any, after trying them all.
pub fn remove(ledger_dir: &Path) -> (Vec<PathBuf>, Option<Error>) {
    let candidates = match removable_files(ledger_dir) {
        Ok(candidates) => candidates,
        Err(error) => return (Vec::new(), Some(error)),
    };
    let held_locks = match hold_for_removal(&ledger_dir.join(LEDGER_FILE), REMOVE_BUSY)
        .and_then(|ledger_lock| Ok((ledger_lock, hold_run_once_lock(ledger_dir)?)))
    {
        Ok((ledger_lock, run_once_lock)) => ledger_lock.into_iter().chain(run_once_lock).collect(),
        Err(error) => return (Vec::new(), Some(error)),
    };
    remove_all(candidates, remove_ledger_file, Some(ledger_dir), held_locks)
}

fn hold_run_once_lock(ledger_dir: &Path) -> Result<Option<File>> {
    let path = ledger_dir.join(RUN_ONCE_LOCK_FILE);
    // A link or a folder there is no lock any server can hold.
    if !std::fs::symlink_metadata(&path).is_ok_and(|found| found.is_file()) {
        return Ok(None);
    }
    hold_for_removal(&path, REMOVE_BUSY)
}

/// Reservation files that exist beside the ledger.
pub fn reservation_files(ledger: &Path) -> Vec<PathBuf> {
    let board = board_path(ledger);
    [temp_path(&board), board]
        .into_iter()
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .collect()
}

/// Deletes the reservation files under the ledger lock and returns the deleted paths.
pub fn clear_reservations(ledger: &Path) -> Result<Vec<PathBuf>> {
    let held_locks = Vec::from_iter(hold_for_removal(ledger, CLEAR_BUSY)?);
    let board = board_path(ledger);
    let (removed, failure) = remove_all(
        vec![temp_path(&board), board],
        remove_reservation_entry,
        ledger.parent(),
        held_locks,
    );
    failure.map_or(Ok(removed), Err)
}

fn remove_all(
    paths: Vec<PathBuf>,
    remover: fn(&Path) -> Result<bool>,
    dir: Option<&Path>,
    held_locks: Vec<File>,
) -> (Vec<PathBuf>, Option<Error>) {
    let mut removed = Vec::new();
    let mut failure = None;
    for path in paths {
        match remover(&path) {
            Ok(true) => removed.push(path),
            Ok(false) => {}
            Err(error) => {
                failure.get_or_insert_with(|| removal_failure(&path, &error));
            }
        }
    }
    if let (false, Some(dir)) = (removed.is_empty(), dir) {
        sync_dir(dir);
    }
    for lock in held_locks {
        let _ = lock.unlock();
    }
    (removed, failure)
}

fn remove_ledger_file(path: &Path) -> Result<bool> {
    if path
        .file_name()
        .is_some_and(|name| name == RUN_ONCE_DIR || name == WORK_STATES_DIR)
    {
        return remove_owned_dir(path);
    }
    remove_if_present(path, "removing a ledger file")
}

fn remove_owned_dir(path: &Path) -> Result<bool> {
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(Error::Io {
                context: "inspecting a ledger folder",
                source,
            });
        }
    };
    if found.file_type().is_symlink() {
        return Err(Error::Io {
            context: "removing a ledger folder",
            source: std::io::Error::other(
                "it is a symbolic link, so it was left in place; remove the link by hand",
            ),
        });
    }
    if !found.is_dir() {
        return remove_if_present(path, "removing a ledger folder");
    }
    std::fs::remove_dir_all(path)
        .map(|()| true)
        .map_err(io("removing a ledger folder"))
}

fn remove_reservation_entry(path: &Path) -> Result<bool> {
    if std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir()) {
        return std::fs::remove_dir(path)
            .map(|()| true)
            .map_err(io("removing the reservation file"));
    }
    remove_if_present(path, "removing the reservation file")
}

fn removal_failure(path: &Path, error: &Error) -> Error {
    let cause = error.causes().join(": ");
    Error::Ledger(format!("cannot remove {}: {cause}", path.display()))
}

fn hold_for_removal(path: &Path, busy: &str) -> Result<Option<File>> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => {}
    }
    let file = match open_for_rotate(path) {
        Ok(file) => file,
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    match wait_for_lock(&file, path, Instant::now() + REMOVE_LOCK_WAIT, true) {
        Ok(()) => Ok(Some(file)),
        Err(Error::LedgerBusy(_)) => Err(Error::LedgerBusy(format!(
            "{} is in use by a running ownserp process, {busy}",
            file_label(path)
        ))),
        Err(error) => Err(error),
    }
}

pub(super) fn expired_credits(ledger: &Path, timing: Timing) -> Option<u64> {
    Board::load(&board_path(ledger), clock_millis(), timing)
        .ok()
        .map(|board| board.everyone().expired_credits)
}

/// Files in the directory that the ledger owns, sorted by path.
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

fn is_damaged_run_once_store(name: &str) -> bool {
    name.strip_prefix("run-once-")
        .and_then(|rest| rest.strip_suffix("-damaged.jsonl"))
        .is_some_and(|stamp| {
            !stamp.is_empty()
                && stamp
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-')
        })
}

fn is_ledger_owned(name: &str) -> bool {
    let ledger = Path::new(LEDGER_FILE);
    let board = board_path(ledger);
    let archive_prefix = format!("{}-", ledger_stem());
    name == LEDGER_FILE
        || Path::new(name) == board
        || Path::new(name) == temp_path(&board)
        || Path::new(name) == fresh_chain_path(ledger)
        || name == ARGS_KEY_FILE
        || name == ARGS_KEY_LOCK_FILE
        || name == RUN_ONCE_DIR
        || name == WORK_STATES_DIR
        || RUN_ONCE_FILES.contains(&name)
        || is_damaged_run_once_store(name)
        || crate::hash_key::is_key_temporary(name)
        || crate::hash_key::is_damaged_key(name)
        || (name.starts_with(&archive_prefix)
            && Path::new(name)
                .extension()
                .is_some_and(|found| found == "jsonl" || found == ASIDE_TEMP_EXTENSION))
}

pub(super) fn inspect_reservations(ledger: &Path, timing: Timing) -> ReservationState {
    let path = board_path(ledger);
    if let Some((temp, reason)) = temp_fault(&path) {
        return ReservationState::Damaged { reason, path: temp };
    }
    match Board::load(&path, clock_millis(), timing) {
        Ok(board) => {
            if let Some(reason) = board.damage() {
                return ReservationState::Repairable {
                    reason: reason.to_owned(),
                    path,
                };
            }
            let claims = board.everyone();
            if claims.live == 0 && claims.expired == 0 && !path.exists() {
                return ReservationState::Absent;
            }
            ReservationState::Healthy {
                live_claims: claims.live,
                live_credits: claims.live_credits,
                expired_claims: claims.expired,
                soonest_expiry_secs: claims.soonest_expiry_secs,
            }
        }
        Err(BoardFault::Newer(version)) => ReservationState::Newer { version, path },
        Err(fault) => ReservationState::Damaged {
            reason: fault.reason(),
            path,
        },
    }
}

pub(super) fn inspect_within(path: &Path, wait: Duration) -> LedgerInspection {
    if let Some((rows, is_intact)) = old_archive(path) {
        return if is_intact {
            LedgerInspection::report(
                LedgerState::Healthy,
                rows,
                format!("{rows} rows of an earlier release; the hash chain verifies"),
            )
        } else {
            LedgerInspection::report(
                LedgerState::DamagedChain,
                rows,
                "it holds rows of an earlier release, and the hash chain does not verify",
            )
        };
    }
    let file = match open_for_inspection(path, wait) {
        Ok(file) => file,
        Err(report) => return report,
    };
    let mut abandoned = Abandoned::default();
    let classified = classify_counting(&file, &mut abandoned);
    let _ = file.unlock();
    match classified {
        Ok((state, rows, detail)) => LedgerInspection::report(state, rows, detail)
            .with_abandoned(abandoned.rows, abandoned.credits),
        Err(error) => not_regular(format!("the ledger could not be read: {error}")),
    }
}

pub(super) fn read_cursor(path: &Path, wait: Duration) -> Option<Cursor> {
    let file = open_for_inspection(path, wait).ok()?;
    let read = load_chain(&file, path).ok();
    let _ = file.unlock();
    read
}

fn open_for_inspection(path: &Path, wait: Duration) -> std::result::Result<File, LedgerInspection> {
    convert_before_reading(path, wait);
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
    let file = open_read_no_follow(path).map_err(|error| {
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

pub(super) fn classify(file: &File) -> Result<Verdict> {
    classify_counting(file, &mut Abandoned::default())
}

fn classify_counting(file: &File, abandoned: &mut Abandoned) -> Result<Verdict> {
    let (state, rows, detail) = classify_chain(file, abandoned)?;
    if !matches!(state, LedgerState::DamagedChain | LedgerState::Foreign) {
        return Ok((state, rows, detail));
    }
    let found = salvage(file)?;
    if let Some(version) = found.newer_version {
        return Ok(newer_verdict(rows, "a row", version));
    }
    if state == LedgerState::Foreign && found.is_ledger() {
        let detail = format!(
            "the first row is damaged; {} later rows can still be read",
            found.rows
        );
        return Ok((LedgerState::DamagedChain, 0, detail));
    }
    Ok((state, rows, detail))
}

fn newer_verdict(rows: u64, row: &str, version: u64) -> Verdict {
    (
        LedgerState::NewerFormat,
        rows,
        format!(
            "{row} is ledger format version {version}, newer than this binary supports ({LEDGER_VERSION})"
        ),
    )
}

fn classify_chain(file: &File, abandoned: &mut Abandoned) -> Result<Verdict> {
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
        abandoned.count(&row);
        previous = row.hash;
        rows = rows.saturating_add(1);
    }
    Ok((
        LedgerState::Healthy,
        rows,
        format!("{rows} rows; the hash chain verifies"),
    ))
}

fn judge_row(row: &LedgerRow, is_terminated: bool, previous: &str, rows: u64) -> Option<Verdict> {
    if row.v > LEDGER_VERSION {
        return Some(newer_verdict(rows, &format!("row {}", row.seq), row.v));
    }
    let is_linked = links(previous, rows.saturating_add(1), row);
    if !is_terminated {
        return Some(partial_tail(rows, is_linked));
    }
    if !is_linked {
        return Some(broken_line(
            rows,
            true,
            format!("the hash chain breaks at sequence {}", row.seq),
        ));
    }
    None
}

fn partial_tail(rows: u64, is_linked: bool) -> Verdict {
    if is_linked {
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

fn broken_line(rows: u64, is_parsed: bool, detail: String) -> Verdict {
    if rows == 0 && !is_parsed {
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

    use super::{
        clear_reservations, inspect_reservations, inspect_within, remove, rotate, rotate_damaged,
        verify,
    };
    use crate::error::Error;
    use crate::ledger::chain::GENESIS;
    use crate::ledger::reservations::{Claim, Timing, board_path, temp_path, unix_millis};
    use crate::ledger::testing::{
        SHORT, append_raw, exclusive_holder, expired_stamp, line_of, open_booking, open_timed,
        plant_claim, record, row_with, wait_until, write_rows,
    };
    use crate::ledger::{Ledger, LedgerState, ReservationState};
    use crate::scratch_dir::ScratchDir;

    const RUN_ONCE_NAMES: [&str; 4] = [
        "run-once",
        "run-once.jsonl",
        "run-once.jsonl.tmp",
        "run-once.lock",
    ];

    #[test]
    fn remove_clears_the_run_once_store_and_its_answer_folder() {
        let scratch = ScratchDir::new("ledger-remove-run-once");
        write_rows(&scratch.join("calls.jsonl"), 1);
        for name in ["run-once.jsonl", "run-once.jsonl.tmp", "run-once.lock"] {
            std::fs::write(scratch.join(name), b"x").expect("run-once file");
        }
        let answers = scratch.join("run-once");
        std::fs::create_dir_all(answers.join("nested")).expect("answer folder");
        std::fs::write(answers.join("0123.json"), b"{}").expect("answer");
        std::fs::write(scratch.join("run-once-notes"), b"x").expect("a file ownserp did not write");
        let listed = super::removable_files(&scratch).expect("list");
        assert!(listed.contains(&answers), "{listed:?}");
        let (removed, failed) = remove(&scratch);
        assert!(failed.is_none(), "{failed:?}");
        for name in RUN_ONCE_NAMES {
            let path = scratch.join(name);
            assert!(removed.contains(&path), "{name}: {removed:?}");
            assert!(!path.exists(), "{name} is gone");
        }
        assert!(scratch.join("run-once-notes").exists());
    }

    #[cfg(unix)]
    #[test]
    fn remove_leaves_a_run_once_folder_that_is_a_link() {
        let scratch = ScratchDir::new("ledger-remove-run-once-link");
        let target = scratch.join("elsewhere");
        std::fs::create_dir_all(&target).expect("target");
        std::fs::write(target.join("keep.json"), b"{}").expect("a file behind the link");
        std::os::unix::fs::symlink(&target, scratch.join("run-once")).expect("link");
        std::fs::write(scratch.join("run-once.jsonl"), b"x").expect("store");
        let (removed, failed) = remove(&scratch);
        let failure = failed.expect("a linked folder is refused").to_string();
        assert!(failure.contains("symbolic link"), "{failure}");
        assert!(
            target.join("keep.json").exists(),
            "nothing behind the link is touched"
        );
        assert!(scratch.join("run-once").exists(), "the link stays");
        assert_eq!(removed, vec![scratch.join("run-once.jsonl")]);
    }

    #[test]
    fn remove_waits_for_a_held_run_once_lock_and_then_removes_nothing() {
        let scratch = ScratchDir::new("ledger-remove-held-run-once");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        let lock = scratch.join("run-once.lock");
        std::fs::write(&lock, b"").expect("lock file");
        let holder = exclusive_holder(&lock);
        let (removed, failed) = remove(&scratch);
        assert!(removed.is_empty(), "{removed:?}");
        let failure = failed.expect("a held lock stops the removal");
        assert!(matches!(failure, Error::LedgerBusy(_)), "{failure}");
        assert!(failure.to_string().contains("run-once.lock"), "{failure}");
        assert!(lock.exists() && path.exists());
        holder.unlock().expect("unlock");
        let (removed, failed) = remove(&scratch);
        assert!(failed.is_none(), "{failed:?}");
        assert!(removed.contains(&lock) && !lock.exists());
    }

    #[test]
    fn remove_takes_what_a_killed_rotation_and_a_repair_left_behind() {
        let scratch = ScratchDir::new("ledger-remove-leftovers");
        write_rows(&scratch.join("calls.jsonl"), 1);
        let names = [
            "args.key.damaged-1700000000",
            "args.key.damaged-1700000000-1",
            "calls-1700000000-damaged.jsonl",
            "calls-1700000000-reservations-damaged.jsonl",
            "calls-1700000000.tmp",
            "calls.carry.tmp",
            "run-once-1700000000-damaged.jsonl",
        ];
        for name in names {
            std::fs::write(scratch.join(name), b"x").expect("write");
        }
        std::fs::write(scratch.join("args.key.damaged-note"), b"x").expect("write");
        let (removed, failed) = remove(&scratch);
        assert!(failed.is_none(), "{failed:?}");
        for name in names {
            assert!(removed.contains(&scratch.join(name)), "{name}: {removed:?}");
        }
        assert!(scratch.join("args.key.damaged-note").exists());
    }

    #[test]
    fn rotate_settles_a_partial_tail_and_the_archive_verifies() {
        let scratch = ScratchDir::new("ledger-rotate-tail");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 2);
        append_raw(&path, b"{\"seq\":3,\"ts");
        assert_eq!(
            inspect_within(&path, Duration::from_millis(60)).state,
            LedgerState::RepairableTail
        );
        let (rows, archive) = rotate(&path).expect("rotate works on a repairable tail");
        assert_eq!(rows, 2);
        assert_eq!(verify(&archive).expect("the archive verifies"), 2);
        assert!(!path.exists());
    }

    #[test]
    fn the_reservation_inspector_names_each_state_and_its_next_step() {
        let scratch = ScratchDir::new("ledger-board-inspect");
        let path = scratch.join("calls.jsonl");
        let timing = Timing::STANDARD;
        assert_eq!(
            inspect_reservations(&path, timing),
            ReservationState::Absent
        );
        let now = unix_millis();
        plant_claim(&path, "live", 4, now);
        match inspect_reservations(&path, timing) {
            ReservationState::Healthy {
                live_claims: 1,
                live_credits: 4,
                expired_claims: 0,
                soonest_expiry_secs: Some(seconds),
            } => assert!(seconds > 590 && seconds <= 600, "{seconds}"),
            other => panic!("a live claim: {other:?}"),
        }
        plant_claim(&path, "gone", 4, expired_stamp());
        assert!(matches!(
            inspect_reservations(&path, timing),
            ReservationState::Healthy {
                live_claims: 0,
                expired_claims: 1,
                ..
            }
        ));
        std::fs::write(board_path(&path), b"{not a record}\n").expect("damage");
        let damaged = inspect_reservations(&path, timing);
        assert!(damaged.is_usable(), "{damaged:?}");
        assert_eq!(damaged.as_str(), "repairable");
        assert!(damaged.next_step().contains("Nothing to do by hand"));
        assert!(damaged.detail().contains("line 1"), "{}", damaged.detail());
        assert_eq!(
            Ledger::inspect(&path).state,
            LedgerState::Absent,
            "the chain inspection still ignores the reservation file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_folder_at_the_temporary_path_is_a_damaged_board_that_clear_removes() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-board-temp-fault");
        let path = scratch.join("calls.jsonl");
        let temporary = temp_path(&board_path(&path));
        let target = scratch.join("target");
        std::fs::write(&target, b"").expect("target");
        symlink(&target, &temporary).expect("link");
        let linked = inspect_reservations(&path, Timing::STANDARD);
        assert!(!linked.is_usable(), "{linked:?}");
        assert!(
            linked
                .detail()
                .contains("calls.reservations.jsonl.tmp is damaged")
        );
        assert!(
            linked
                .next_step()
                .contains("ownserp audit clear-reservations")
        );
        assert_eq!(
            clear_reservations(&path).expect("clear"),
            vec![temporary.clone()]
        );
        assert!(target.exists(), "only the link goes");
        std::fs::create_dir(&temporary).expect("a folder in the way");
        assert!(!inspect_reservations(&path, Timing::STANDARD).is_usable());
        assert_eq!(
            clear_reservations(&path).expect("clear"),
            vec![temporary.clone()]
        );
        assert_eq!(
            inspect_reservations(&path, Timing::STANDARD),
            ReservationState::Absent
        );
        std::fs::write(
            board_path(&path),
            "{\"v\":9,\"owner\":\"future\",\"credits\":3,\"ts_unix_ms\":1,\"lane\":\"x\"}\n",
        )
        .expect("a newer claim");
        let newer = inspect_reservations(&path, Timing::STANDARD);
        assert!(
            matches!(newer, ReservationState::Newer { version: 9, .. }),
            "{newer:?}"
        );
        assert!(!newer.is_usable());
        assert!(
            newer.next_step().contains("newest ownserp build"),
            "{}",
            newer.next_step()
        );
        std::fs::write(
            board_path(&path),
            "{\"owner\":\"older\",\"credits\":3,\"ts_unix_ms\":1}\n",
        )
        .expect("a claim without its format, which the next paid call repairs");
        assert!(inspect_reservations(&path, Timing::STANDARD).is_usable());
    }

    #[test]
    fn the_chain_inspection_counts_abandoned_rows() {
        let scratch = ScratchDir::new("ledger-inspect-abandoned");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        ledger.append(record()).expect("row");
        assert_eq!(Ledger::inspect(&path).abandoned_text(), None);
        plant_claim(&path, "killed", 6, expired_stamp());
        drop(
            ledger
                .reserve(crate::Credits::new(1))
                .expect("the reservation records the claim"),
        );
        drop(ledger);
        let inspection = Ledger::inspect(&path);
        assert_eq!(
            (
                inspection.rows,
                inspection.abandoned_rows,
                inspection.abandoned_credits
            ),
            (2, 1, 6)
        );
        let text = inspection.abandoned_text().expect("a line");
        assert!(
            text.starts_with("1 abandoned rows hold 6 credits"),
            "{text}"
        );
        assert!(text.contains("`ownserp audit rotate`"), "{text}");
    }

    #[test]
    fn an_expired_claim_is_recorded_once_per_chain_while_the_reservation_file_cannot_be_rewritten()
    {
        let scratch = ScratchDir::new("ledger-abandoned-once");
        let path = scratch.join("calls.jsonl");
        let first = open_booking(&path);
        let second = open_booking(&path);
        plant_claim(&path, "killed", 6, expired_stamp());
        let blocker = temp_path(&board_path(&path));
        std::fs::create_dir(&blocker).expect("block the rewrite");
        assert!(
            first.reserve(crate::Credits::new(1)).is_err(),
            "the rewrite is blocked"
        );
        assert!(
            second.reserve(crate::Credits::new(1)).is_err(),
            "the rewrite is blocked"
        );
        drop((first, second));
        let restarted = open_booking(&path);
        assert!(
            restarted.reserve(crate::Credits::new(1)).is_err(),
            "the rewrite is blocked"
        );
        drop(restarted);
        let inspection = Ledger::inspect(&path);
        assert_eq!(
            (inspection.abandoned_rows, inspection.abandoned_credits),
            (1, 6),
            "every process reads the chain and records the claim once"
        );
        let (_, archive) = rotate(&path).expect("rotate");
        let archived = Ledger::inspect(&archive);
        assert_eq!(
            (archived.abandoned_rows, archived.abandoned_credits),
            (1, 6),
            "rotate leaves a claim the chain already holds alone"
        );
        std::fs::remove_dir(&blocker).expect("unblock");
        let fresh = open_booking(&path);
        drop(
            fresh
                .reserve(crate::Credits::new(1))
                .expect("the rewrite works again"),
        );
        drop(fresh);
        let renewed = Ledger::inspect(&path);
        assert_eq!(
            (renewed.abandoned_rows, renewed.abandoned_credits),
            (1, 6),
            "a fresh chain records the claim the archive kept once"
        );
        assert!(
            !board_path(&path).exists()
                || std::fs::read_to_string(board_path(&path))
                    .expect("board")
                    .lines()
                    .all(|line| !line.contains("killed")),
            "the recorded claim leaves the reservation file"
        );
    }

    #[test]
    fn clearing_reservations_removes_the_file_and_live_holders_write_it_again() {
        let scratch = ScratchDir::new("ledger-board-clear");
        let path = scratch.join("calls.jsonl");
        let short = SHORT;
        let ledger = open_timed(&path, short);
        let held = ledger.reserve(crate::Credits::new(4)).expect("reservation");
        std::fs::write(board_path(&path), b"{not a record}\n").expect("damage");
        std::fs::write(temp_path(&board_path(&path)), b"x").expect("temp");
        let removed = clear_reservations(&path).expect("clear");
        assert_eq!(
            removed,
            vec![temp_path(&board_path(&path)), board_path(&path)]
        );
        assert!(
            wait_until(Duration::from_secs(2), || matches!(
                inspect_reservations(&path, short),
                ReservationState::Healthy {
                    live_credits: 4,
                    ..
                }
            )),
            "the live holder writes its claim again at its next heartbeat"
        );
        drop(held);
        drop(ledger);
        assert!(
            wait_until(Duration::from_secs(2), || !board_path(&path).exists()),
            "the last handle voids its claim"
        );
        std::fs::write(temp_path(&board_path(&path)), b"x").expect("temp");
        assert_eq!(
            clear_reservations(&path).expect("clear"),
            vec![temp_path(&board_path(&path))],
            "only the leftover temporary file is left to remove"
        );
        assert_eq!(
            clear_reservations(&path).expect("nothing left"),
            Vec::<std::path::PathBuf>::new()
        );
    }

    #[test]
    fn clearing_reservations_waits_for_the_ledger_lock() {
        let scratch = ScratchDir::new("ledger-board-clear-busy");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        std::fs::write(board_path(&path), b"{not a record}\n").expect("damage");
        let holder = exclusive_holder(&path);
        assert!(matches!(
            clear_reservations(&path),
            Err(Error::LedgerBusy(_))
        ));
        assert!(board_path(&path).exists(), "a busy ledger keeps the file");
        let _ = holder.unlock();
        assert_eq!(
            clear_reservations(&path).expect("clear"),
            vec![board_path(&path)]
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum Board {
        Absent,
        Live,
        Expired,
        Damaged,
    }

    #[derive(Clone, Copy, Debug)]
    enum View {
        InSync,
        Replaced,
        Shortened,
    }

    fn plant_board(board: Board, path: &Path) {
        match board {
            Board::Absent => {}
            Board::Live => plant_claim(path, "elsewhere", 3, unix_millis()),
            Board::Expired => plant_claim(path, "killed", 3, expired_stamp()),
            Board::Damaged => {
                std::fs::write(board_path(path), b"{not a record}\n").expect("damage");
            }
        }
    }

    fn open_view(view: View, state: LedgerState, path: &Path) -> Option<Ledger> {
        let rows = match view {
            View::InSync => return None,
            View::Replaced => 2,
            View::Shortened => 3,
        };
        write_rows(path, rows);
        let handle = Ledger::open_within(path, Duration::from_millis(60)).expect("a process view");
        match view {
            View::Shortened if !matches!(state, LedgerState::Absent | LedgerState::NotRegular) => {
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .and_then(|file| file.set_len(0))
                    .expect("shorten");
            }
            _ => std::fs::remove_file(path).expect("replace"),
        }
        Some(handle)
    }

    fn calls_seen_by_a_process(state: LedgerState) -> Option<u64> {
        match state {
            LedgerState::Absent => Some(0),
            LedgerState::Healthy => Some(2),
            LedgerState::RepairableTail => Some(1),
            LedgerState::DamagedChain => Some(0),
            _ => None,
        }
    }

    fn check_one_case(state: LedgerState, board: Board, view: View) {
        let case = format!("{state} {board:?} {view:?}");
        let scratch = ScratchDir::new(&format!(
            "ledger-matrix-{}-{board:?}-{view:?}",
            state.as_str()
        ));
        let path = scratch.join("calls.jsonl");
        let handle = open_view(view, state, &path);
        let holder = build_state(state, &path);
        plant_board(board, &path);
        let check = super::super::LedgerCheck {
            chain: inspect_within(&path, Duration::from_millis(60)),
            reservations: inspect_reservations(&path, Timing::STANDARD),
        };
        assert_eq!(check.chain.state, state, "{case}");
        assert!(!check.chain.next_step.is_empty(), "{case}");
        assert!(!check.reservations.next_step().is_empty(), "{case}");
        assert_eq!(check.is_usable(), state.is_usable(), "{case}");
        if matches!(board, Board::Damaged) {
            assert_eq!(check.reservations.as_str(), "repairable", "{case}");
        }
        if let Some(handle) = &handle {
            let seen = handle.totals().ok().map(|totals| totals.calls);
            assert_eq!(
                seen,
                calls_seen_by_a_process(state),
                "{case}: a process that read the old chain must read the new one, or refuse it"
            );
        }
        drop(holder);
        drop(handle);
    }

    #[test]
    fn every_chain_board_and_process_view_has_a_next_step_and_one_verdict() {
        for &state in LedgerState::ALL {
            for board in [Board::Absent, Board::Live, Board::Expired, Board::Damaged] {
                for view in [View::InSync, View::Replaced, View::Shortened] {
                    check_one_case(state, board, view);
                }
            }
        }
    }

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
    fn a_torn_first_row_is_a_damaged_ledger_that_names_the_archive_command() {
        let scratch = ScratchDir::new("ledger-torn-first-row");
        let path = scratch.join("calls.jsonl");
        std::fs::write(&path, b"{\"seq\":1,\"ts_unix\":").expect("torn first row");
        let inspection = inspect_within(&path, Duration::from_millis(60));
        assert_eq!(
            inspection.state,
            LedgerState::DamagedChain,
            "{inspection:?}"
        );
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
        let held = ledger.reserve(crate::Credits::new(4)).expect("reservation");
        let board = crate::ledger::reservations::board_path(&path);
        let before = std::fs::read(&board).expect("the claim is on disk");
        rotate(&path).expect("rotate");
        assert_eq!(
            std::fs::read(&board).expect("the claim survives the rotate"),
            before
        );
        let other = Ledger::open(&path).expect("a handle on the new chain");
        assert_eq!(
            other.budget_view(None).expect("view").held_elsewhere,
            4,
            "a claim held across the rotate still counts in the new chain"
        );
        drop(held);
        drop((ledger, other));
    }

    #[test]
    fn rotate_records_expired_claims_in_the_old_chain_and_keeps_live_ones() {
        let scratch = ScratchDir::new("ledger-rotate-books-expired");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        let claims = [
            Claim::new("live".to_owned(), 4, unix_millis()),
            Claim::new("killed".to_owned(), 6, expired_stamp()),
        ];
        let lines: String = claims
            .iter()
            .map(|claim| format!("{}\n", serde_json::to_string(claim).expect("claim")))
            .collect();
        std::fs::write(board_path(&path), lines).expect("plant the claims");
        let (rows, archive) = rotate(&path).expect("rotate");
        assert_eq!(rows, 2, "the expired claim is a row of the archived chain");
        assert_eq!(verify(&archive).expect("the archive verifies"), 2);
        let text = std::fs::read_to_string(&archive).expect("read the archive");
        let last: crate::ledger::LedgerRow =
            serde_json::from_str(text.lines().last().expect("a row")).expect("row");
        assert_eq!(
            (last.tool.as_str(), last.credits_actual),
            ("abandoned", Some(6))
        );
        assert!(matches!(
            inspect_reservations(&path, Timing::STANDARD),
            ReservationState::Healthy {
                live_claims: 1,
                live_credits: 4,
                expired_claims: 0,
                ..
            }
        ));
        let fresh = Ledger::open(&path).expect("a handle on the fresh chain");
        let view = fresh.budget_view(Some(10)).expect("view");
        assert_eq!(
            (
                view.recorded,
                view.held_elsewhere,
                view.expired_elsewhere,
                view.remaining
            ),
            (0, 4, 0, Some(6)),
            "the fresh chain starts at zero and counts only the live claim"
        );
        drop(fresh);
    }

    #[test]
    fn clearing_and_removing_refuse_a_ledger_path_they_cannot_lock() {
        let scratch = ScratchDir::new("ledger-clear-unlockable");
        let path = scratch.join("calls.jsonl");
        std::fs::create_dir_all(&path).expect("a directory at the ledger path");
        std::fs::write(board_path(&path), b"{not a record}\n").expect("damage");
        assert!(
            clear_reservations(&path).is_err(),
            "no lock means no delete"
        );
        assert!(
            board_path(&path).exists(),
            "the file stays without the lock"
        );
        let key = scratch.join("args.key");
        std::fs::write(&key, b"x").expect("key");
        let (removed, failed) = remove(&scratch);
        assert!(removed.is_empty(), "{removed:?}");
        assert!(failed.is_some());
        assert!(key.exists() && board_path(&path).exists());
    }

    #[test]
    fn clearing_reservations_beside_a_missing_ledger_needs_no_lock() {
        let scratch = ScratchDir::new("ledger-clear-no-ledger");
        let path = scratch.join("calls.jsonl");
        std::fs::write(board_path(&path), b"{not a record}\n").expect("damage");
        assert_eq!(
            clear_reservations(&path).expect("clear"),
            vec![board_path(&path)]
        );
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
        let first = row_with(1, GENESIS, 1);
        let third = row_with(3, &first.hash, 1);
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
                    ledger
                        .reserve(crate::Credits::new(1))
                        .expect("a usable ledger reserves");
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
