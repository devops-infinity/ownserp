use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result, io};
use crate::utc::unix_now;

use super::LedgerState;
use super::chain::{
    Cursor, LEDGER_VERSION, Line, newer_version, parse_line, read_line_capped, reader_from,
};
use super::convert::convert_old_form;
use super::file::{file_label, file_len, file_matches};
use super::maintenance::{aside_path, classify};
use super::reservations::{Board, Timing, board_path, clock_millis};
use super::rollover::{Carry, carried_rows, start_carried_chain};

const ROW_START: &[u8] = b"{\"seq\":";
pub(super) const DAMAGED_MARK: &str = "damaged";

/// What can still be read from a ledger file, whatever its chain says.
#[derive(Debug)]
pub(super) struct Salvage {
    pub(super) cursor: Cursor,
    pub(super) rows: u64,
    pub(super) newer_version: Option<u64>,
    unreadable_lines: u64,
    has_ledger_start: bool,
}

impl Salvage {
    pub(super) const fn is_ledger(&self) -> bool {
        self.rows > 0 || self.has_ledger_start
    }
}

pub(super) fn salvage(file: &File) -> Result<Salvage> {
    let mut reader = reader_from(file, 0)?;
    let mut found = Salvage {
        cursor: Cursor::genesis(),
        rows: 0,
        newer_version: None,
        unreadable_lines: 0,
        has_ledger_start: false,
    };
    let mut hashes: HashSet<String> = HashSet::new();
    let mut is_first = true;
    loop {
        let raw = match read_line_capped(&mut reader) {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(found),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                found.unreadable_lines = found.unreadable_lines.saturating_add(1);
                is_first = false;
                continue;
            }
            Err(source) => return Err(io("reading the ledger")(source)),
        };
        if std::mem::take(&mut is_first) {
            found.has_ledger_start = is_cut_row(&raw);
        }
        found.newer_version = found.newer_version.or_else(|| newer_version(&raw));
        match row_in(&raw) {
            Line::Blank => {}
            Line::Garbage(_) => found.unreadable_lines = found.unreadable_lines.saturating_add(1),
            Line::Row(row) => {
                // The same row written twice is one call, so its credits count once.
                if hashes.insert(row.hash.clone()) {
                    found.cursor.absorb(&row);
                    found.rows = found.rows.saturating_add(1);
                }
            }
        }
    }
}

fn row_in(raw: &[u8]) -> Line {
    let (line, _) = parse_line(raw);
    let Line::Garbage(error) = line else {
        return line;
    };
    let last_start = raw
        .windows(ROW_START.len())
        .rposition(|window| window == ROW_START)
        .and_then(|start| raw.get(start..));
    match last_start.map(parse_line) {
        Some((Line::Row(row), _)) => Line::Row(row),
        _ => Line::Garbage(error),
    }
}

fn is_cut_row(raw: &[u8]) -> bool {
    raw.starts_with(ROW_START) || ROW_START.starts_with(raw) || raw.iter().all(|byte| *byte == 0)
}

/// Moves a damaged ledger aside and starts a chain that carries every readable row; the caller holds the exclusive lock.
pub(super) fn heal(file: &File, path: &Path) -> Result<bool> {
    if convert_old_form(file, path)? {
        return Ok(true);
    }
    let (state, _, detail) = classify(file)?;
    if state != LedgerState::DamagedChain {
        return Ok(false);
    }
    if !is_still_in_place(file, path)? {
        return Ok(true);
    }
    let found = salvage(file)?;
    let board = Board::load(&board_path(path), clock_millis(), Timing::STANDARD).ok();
    let rows = carried_rows(&found.cursor, board.as_ref(), Carry::Everything, unix_now());
    let archive = start_carried_chain(file, path, aside_path(path, DAMAGED_MARK), rows)?;
    tracing::warn!(
        archive = %archive.display(),
        damage = %detail,
        rows = found.rows,
        unreadable = found.unreadable_lines,
        credits = found.cursor.totals.credits,
        "the ledger was damaged, so it was moved aside and a new chain carries the credits of every row that could still be read"
    );
    if let Some(ledger_dir) = path.parent() {
        crate::work_states::note_moved_file(
            ledger_dir,
            &file_label(path),
            &file_label(&archive),
            "a new chain carries the credits of every row that could still be read, and a call whose row could not be read is missing from the totals",
        );
    }
    Ok(true)
}

// Off Unix a process that waited for the lock can hold a file that another process already replaced.
fn is_still_in_place(file: &File, path: &Path) -> Result<bool> {
    if !file_matches(path, file)? {
        return Ok(false);
    }
    let on_disk = std::fs::symlink_metadata(path).map_err(io("reading the ledger's metadata"))?;
    Ok(on_disk.len() == file_len(file)?)
}

/// Ledgers that were damaged and moved aside while their credits were carried into a new chain, oldest first.
pub fn damaged_ledgers(ledger: &Path) -> Vec<PathBuf> {
    let Some(entries) = ledger
        .parent()
        .and_then(|folder| std::fs::read_dir(folder).ok())
    else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_moved_aside(ledger, path))
        .collect();
    found.sort();
    found
}

fn is_moved_aside(ledger: &Path, aside: &Path) -> bool {
    let (Some(stem), Some(aside)) = (
        ledger.file_stem().and_then(|stem| stem.to_str()),
        aside.file_name().and_then(|name| name.to_str()),
    ) else {
        return false;
    };
    let mark = aside
        .strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".jsonl"))
        .and_then(|rest| rest.split_once('-'))
        .filter(|(stamp, _)| stamp.parse::<u64>().is_ok())
        .and_then(|(_, mark)| mark.strip_prefix(DAMAGED_MARK));
    mark.is_some_and(|counter| {
        counter.is_empty()
            || counter
                .strip_prefix('-')
                .is_some_and(|number| number.parse::<u32>().is_ok())
    })
}

pub(super) fn newer_format_error(path: &Path, version: u64) -> Error {
    Error::Ledger(format!(
        "{} is ledger format version {version}, newer than this binary supports ({LEDGER_VERSION}); upgrade ownserp to read it",
        file_label(path)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::chain::GENESIS;
    use crate::ledger::reservations::{Claim, unix_millis};
    use crate::ledger::testing::{
        append_raw, day_of, line_of, plant_claim, record, record_cost, record_for, row_with,
    };
    use crate::ledger::{Ledger, rotate_damaged, verify};
    use crate::scratch_dir::ScratchDir;

    fn seeded(path: &Path) -> String {
        let ledger = Ledger::open(path).expect("ledger");
        ledger.append(record_for("alpha", 3)).expect("alpha");
        ledger.append(record_cost(2)).expect("no caller");
        ledger.append(record_for("alpha", 4)).expect("alpha again");
        drop(ledger);
        std::fs::read_to_string(path).expect("ledger text")
    }

    fn spend(ledger: &Ledger) -> (u64, u64) {
        (
            ledger.totals().expect("totals").credits,
            day_of(ledger, "alpha").1,
        )
    }

    #[test]
    fn a_bad_line_anywhere_is_moved_aside_and_every_readable_row_keeps_its_credits() {
        for (damaged_line, expected) in [(0usize, (6, 4)), (1, (7, 7)), (2, (5, 3))] {
            let scratch = ScratchDir::new(&format!("ledger-heal-line-{damaged_line}"));
            let path = scratch.join("calls.jsonl");
            let text = seeded(&path);
            let mut lines: Vec<&str> = text.lines().collect();
            lines[damaged_line] = "{broken}";
            let damaged = format!("{}\n", lines.join("\n"));
            std::fs::write(&path, &damaged).expect("damage");
            let ledger = Ledger::open(&path).expect("a damaged ledger opens");
            assert_eq!(spend(&ledger), expected, "line {damaged_line}");
            let moved = damaged_ledgers(&path);
            assert_eq!(moved.len(), 1, "{moved:?}");
            assert_eq!(
                std::fs::read_to_string(&moved[0]).expect("archive"),
                damaged,
                "the damaged file is kept as it was"
            );
            ledger.append(record()).expect("the new chain takes rows");
            assert!(verify(&path).expect("the new chain verifies") > 0);
            let again = Ledger::open(&path).expect("open again");
            assert_eq!(again.totals().expect("totals").credits, expected.0 + 1);
            assert_eq!(damaged_ledgers(&path).len(), 1, "healed once");
        }
    }

    #[test]
    fn a_row_written_twice_counts_once_and_a_row_behind_a_cut_one_counts() {
        let scratch = ScratchDir::new("ledger-heal-links");
        let path = scratch.join("calls.jsonl");
        let text = seeded(&path);
        let last = text.lines().last().expect("a row");
        append_raw(&path, format!("{last}\n").as_bytes());
        let half = text.lines().next().expect("a row").get(..30).expect("half");
        let other = line_of(&row_with(9, "elsewhere", 1));
        append_raw(&path, format!("{half}{other}").as_bytes());
        let ledger = Ledger::open(&path).expect("open");
        assert_eq!(ledger.totals().expect("totals").credits, 10);
    }

    #[test]
    fn a_running_server_heals_on_its_next_read_and_agrees_with_another_process() {
        let scratch = ScratchDir::new("ledger-heal-running");
        let path = scratch.join("calls.jsonl");
        let _ = seeded(&path);
        let first = Ledger::open(&path).expect("first");
        let second = Ledger::open(&path).expect("second");
        plant_claim(&path, "live", 5, unix_millis());
        append_raw(&path, b"{broken}\n");
        let view = first.budget_view(Some(100)).expect("a shared read heals");
        assert_eq!((view.recorded, view.held_elsewhere), (9, 5));
        second.append(record()).expect("the other process goes on");
        assert_eq!(first.totals().expect("totals").credits, 10);
        assert_eq!(second.totals().expect("totals").credits, 10);
        assert_eq!(damaged_ledgers(&path).len(), 1);
        assert!(first.healthy() && second.healthy());
    }

    #[test]
    fn processes_that_start_together_on_one_damaged_ledger_heal_it_once() {
        let scratch = ScratchDir::new("ledger-heal-race");
        let path = scratch.join("calls.jsonl");
        let _ = seeded(&path);
        append_raw(&path, b"{broken}\n");
        let starters: Vec<_> = (0..6)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let ledger = Ledger::open(&path).expect("open");
                    ledger.append(record()).expect("append");
                })
            })
            .collect();
        for starter in starters {
            starter.join().expect("join");
        }
        let ledger = Ledger::open(&path).expect("open");
        assert_eq!(ledger.totals().expect("totals").credits, 15);
        assert_eq!(damaged_ledgers(&path).len(), 1);
    }

    #[test]
    fn a_start_killed_between_the_archive_and_the_new_chain_heals_with_the_same_credits() {
        let scratch = ScratchDir::new("ledger-heal-killed");
        let path = scratch.join("calls.jsonl");
        let _ = seeded(&path);
        append_raw(&path, b"{broken}\n");
        std::fs::copy(&path, aside_path(&path, DAMAGED_MARK)).expect("the archive was kept");
        std::fs::write(scratch.join("calls.carry.tmp"), b"{\"seq\":1").expect("half a chain");
        let ledger = Ledger::open(&path).expect("open");
        assert_eq!(spend(&ledger), (9, 7));
        assert!(!scratch.join("calls.carry.tmp").exists());
    }

    #[test]
    fn a_cut_or_zeroed_first_row_opens_and_a_foreign_or_newer_file_stays() {
        for cut in [&b"{\"seq\":1,\"ts_unix\":"[..], b"{\"s", b"\0\0\0\0"] {
            let scratch = ScratchDir::new("ledger-heal-first-row");
            let path = scratch.join("calls.jsonl");
            std::fs::write(&path, cut).expect("cut");
            let ledger = Ledger::open(&path).expect("open");
            ledger.append(record()).expect("append");
            assert_eq!(damaged_ledgers(&path).len(), 1);
        }
        let first = row_with(1, GENESIS, 1);
        let newer = line_of(&row_with(2, &first.hash, 2));
        for kept in [
            "hello\n".to_owned(),
            "{\"name\":\"a settings file\"}\n".to_owned(),
            format!("{}{{broken}}\n{newer}", line_of(&first)),
            format!("{}{{\"v\":9,\"lane\":\"x\"}}\n", line_of(&first)),
        ] {
            let scratch = ScratchDir::new("ledger-heal-kept");
            let path = scratch.join("calls.jsonl");
            std::fs::write(&path, &kept).expect("write");
            assert!(Ledger::open(&path).is_err(), "{kept}");
            assert_eq!(std::fs::read_to_string(&path).expect("read"), kept);
            assert!(damaged_ledgers(&path).is_empty());
        }
    }

    #[test]
    fn archiving_a_damaged_ledger_by_hand_keeps_each_callers_day_and_starts_the_count_again() {
        let scratch = ScratchDir::new("ledger-heal-by-hand");
        let path = scratch.join("calls.jsonl");
        let _ = seeded(&path);
        append_raw(&path, b"{broken}\n");
        let (rows, archive) = rotate_damaged(&path).expect("archive");
        assert_eq!(rows, 3);
        assert!(archive.exists());
        let ledger = Ledger::open(&path).expect("open");
        assert_eq!(spend(&ledger), (0, 7));
    }

    #[test]
    fn a_claim_the_damaged_chain_already_booked_is_not_booked_again() {
        let scratch = ScratchDir::new("ledger-heal-booked");
        let path = scratch.join("calls.jsonl");
        let claim = Claim::new("killed", 6, 1);
        let mut booked = row_with(1, GENESIS, 1);
        booked.tool = "abandoned".to_owned();
        booked.status = "error:ownserp.abandoned".to_owned();
        booked.credits_actual = Some(6);
        booked.args_hash = claim.ledger_id();
        std::fs::write(&path, format!("{}{{broken}}\n", line_of(&booked))).expect("damage");
        plant_claim(&path, "killed", 6, 1);
        let ledger = Ledger::open(&path).expect("open");
        let view = ledger.budget_view(Some(100)).expect("view");
        assert_eq!((view.recorded, view.expired_elsewhere), (6, 0));
    }
}
