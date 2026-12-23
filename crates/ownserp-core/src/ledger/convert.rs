use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::error::{Result, io};

use super::LedgerRow;
use super::chain::{
    GENESIS, LEDGER_VERSION, chain_hash, hash_of, link_payload, newer_version, read_line_capped,
    reader_from,
};
use super::file::{Gate, file_label};
use super::maintenance::{archive_path, aside_path};
use super::rollover::start_carried_chain;

const FIRST_VERSION: u64 = 0;

/// A row of any release: the first ones wrote no version, and their hash covers none.
fn row_of_any_release(raw: &[u8]) -> Option<LedgerRow> {
    let mut row: Value = serde_json::from_slice(raw).ok()?;
    row.as_object_mut()?
        .entry("v")
        .or_insert_with(|| Value::from(FIRST_VERSION));
    serde_json::from_value(row).ok()
}

fn hash_in_any_release(previous: &str, row: &LedgerRow) -> String {
    if row.v == FIRST_VERSION {
        hash_of(&link_payload(previous, row))
    } else {
        chain_hash(previous, row)
    }
}

/// The rows of a file with rows of any release, in the form of today.
#[derive(Debug)]
struct Scan {
    rows: Vec<LedgerRow>,
    has_old_row: bool,
    has_newer_row: bool,
    is_intact: bool,
}

fn scan(file: &File) -> Result<Scan> {
    let mut reader = reader_from(file, 0)?;
    let mut hashes: HashSet<String> = HashSet::new();
    let mut previous = GENESIS.to_owned();
    let mut found = Scan {
        rows: Vec::new(),
        has_old_row: false,
        has_newer_row: false,
        is_intact: true,
    };
    loop {
        let raw = match read_line_capped(&mut reader) {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(found),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                found.is_intact = false;
                continue;
            }
            Err(source) => return Err(io("reading the ledger")(source)),
        };
        found.has_newer_row = found.has_newer_row || newer_version(&raw).is_some();
        if raw.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Some(row) = row_of_any_release(&raw) else {
            // A line without its end is what an interrupted write leaves, and it was never recorded.
            found.is_intact = found.is_intact && raw.last() != Some(&b'\n');
            continue;
        };
        found.has_old_row = found.has_old_row || row.v == FIRST_VERSION;
        let next = u64::try_from(found.rows.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        found.is_intact = found.is_intact
            && row.seq == next
            && row.prev == previous
            && row.hash == hash_in_any_release(&previous, &row);
        previous.clone_from(&row.hash);
        if hashes.insert(row.hash.clone()) {
            found.rows.push(LedgerRow {
                v: LEDGER_VERSION,
                ..row
            });
        }
    }
}

/// Rewrites a ledger that holds rows of the first releases in the form of today, with every row it can read; the caller holds the exclusive lock.
pub(super) fn convert_old_form(file: &File, path: &Path) -> Result<bool> {
    let Scan {
        rows,
        has_old_row,
        has_newer_row,
        is_intact,
    } = scan(file)?;
    if !has_old_row || has_newer_row {
        return Ok(false);
    }
    let row_count = rows.len();
    let kept = if is_intact {
        archive_path(path)
    } else {
        aside_path(path, super::heal::DAMAGED_MARK)
    };
    let archive = start_carried_chain(file, path, kept, rows)?;
    tracing::info!(
        archive = %archive.display(),
        rows = row_count,
        is_intact,
        "the ledger held rows of an earlier release, so it was converted, and the old file is kept beside it"
    );
    if let Some(ledger_dir) = path.parent() {
        crate::work_states::note_converted_file(
            ledger_dir,
            &file_label(path),
            &file_label(&archive),
        );
    }
    Ok(true)
}

/// The row count of an archive of the first releases, and whether its chain verifies; the archive stays as it is.
pub(super) fn old_archive(path: &Path) -> Option<(u64, bool)> {
    if is_live_ledger(path) || !starts_with_old_row(path) {
        return None;
    }
    let found = scan(&crate::file_safety::open_regular_no_follow(path).ok()?).ok()?;
    let rows = u64::try_from(found.rows.len()).unwrap_or(u64::MAX);
    Some((rows, found.is_intact && !found.has_newer_row))
}

fn is_live_ledger(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == super::LEDGER_FILE)
}

/// Converts an old ledger before a command that only reads looks at it, and leaves an archive as it is.
pub(super) fn convert_before_reading(path: &Path, wait: Duration) {
    if is_live_ledger(path) {
        convert_file(path, wait);
    }
}

/// Converts the file when it starts with an old row; a failure leaves it as it is.
pub(super) fn convert_file(path: &Path, wait: Duration) {
    if !starts_with_old_row(path) {
        return;
    }
    let converted = Gate::open(path, true, Instant::now() + wait)
        .and_then(|gate| convert_old_form(&gate.file, path));
    if let Err(error) = converted {
        tracing::warn!(%error, "the ledger of an earlier release could not be converted now");
    }
}

fn starts_with_old_row(path: &Path) -> bool {
    let Ok(file) = crate::file_safety::open_regular_no_follow(path) else {
        return false;
    };
    let first = reader_from(&file, 0)
        .ok()
        .and_then(|mut reader| read_line_capped(&mut reader).ok().flatten());
    first
        .and_then(|raw| row_of_any_release(&raw))
        .is_some_and(|row| row.v == FIRST_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::testing::{append_raw, line_of, record, row_with};
    use crate::ledger::{Ledger, damaged_ledgers, rotate, verify};
    use crate::scratch_dir::ScratchDir;

    fn old_line(row: &mut LedgerRow, previous: &str) -> String {
        row.v = FIRST_VERSION;
        row.prev = previous.to_owned();
        row.hash = hash_of(&link_payload(previous, row));
        let mut value = serde_json::to_value(&*row).expect("json");
        value.as_object_mut().expect("object").remove("v");
        format!("{value}\n")
    }

    fn old_ledger(path: &Path) -> String {
        let mut first = row_with(1, GENESIS, LEDGER_VERSION);
        let mut text = old_line(&mut first, GENESIS);
        let mut second = row_with(2, &first.hash, LEDGER_VERSION);
        second.credits_actual = Some(4);
        text.push_str(&old_line(&mut second, &first.hash));
        text.push_str(&line_of(&row_with(3, &second.hash, LEDGER_VERSION)));
        std::fs::write(path, &text).expect("old ledger");
        text
    }

    fn archives(path: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(path.parent().expect("folder"))
            .expect("listing")
            .flatten()
            .map(|found| found.path())
            .filter(|found| found != path && found.extension().is_some_and(|name| name == "jsonl"))
            .collect()
    }

    #[test]
    fn a_ledger_of_the_first_releases_keeps_every_row_and_its_old_file() {
        let scratch = ScratchDir::new("ledger-convert");
        let path = scratch.join("calls.jsonl");
        let text = old_ledger(&path);
        let credits: u64 =
            4 + 2 * u64::from(row_with(1, GENESIS, LEDGER_VERSION).credits_estimated);
        let ledger = Ledger::open(&path).expect("open");
        let totals = ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (3, credits));
        let kept = archives(&path);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(verify(&kept[0]).expect("the old file still verifies"), 3);
        assert_eq!(Ledger::inspect(&kept[0]).rows, 3);
        assert_eq!(std::fs::read_to_string(&kept[0]).expect("old file"), text);
        assert!(damaged_ledgers(&path).is_empty(), "it was not damaged");
        ledger.append(record()).expect("append");
        drop(ledger);
        assert_eq!(verify(&path).expect("verify"), 4);
        Ledger::open(&path).expect("open again");
        assert_eq!(archives(&path).len(), 1, "converted once");
    }

    #[test]
    fn a_reading_command_converts_first_and_a_second_starter_changes_nothing() {
        for command in ["verify", "inspect", "rotate"] {
            let scratch = ScratchDir::new(&format!("ledger-convert-{command}"));
            let path = scratch.join("calls.jsonl");
            old_ledger(&path);
            let rows = match command {
                "verify" => verify(&path).expect("verify"),
                "inspect" => Ledger::inspect(&path).rows,
                _ => rotate(&path).expect("rotate").0,
            };
            assert_eq!(rows, 3, "{command}");
        }
        let scratch = ScratchDir::new("ledger-convert-race");
        let path = scratch.join("calls.jsonl");
        old_ledger(&path);
        let starters: Vec<_> = (0..6)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || drop(Ledger::open(&path).expect("open")))
            })
            .collect();
        for starter in starters {
            starter.join().expect("join");
        }
        assert_eq!(archives(&path).len(), 1);
        assert_eq!(verify(&path).expect("verify"), 3);
    }

    #[test]
    fn a_damaged_old_ledger_keeps_its_readable_rows_and_a_newer_row_keeps_the_file() {
        let scratch = ScratchDir::new("ledger-convert-damaged");
        let path = scratch.join("calls.jsonl");
        old_ledger(&path);
        append_raw(&path, b"{broken}\n");
        let ledger = Ledger::open(&path).expect("open");
        assert_eq!(ledger.totals().expect("totals").calls, 3);
        assert_eq!(damaged_ledgers(&path).len(), 1);
        let scratch = ScratchDir::new("ledger-convert-newer");
        let path = scratch.join("calls.jsonl");
        old_ledger(&path);
        append_raw(&path, b"{\"v\":9}\n");
        let before = std::fs::read(&path).expect("read");
        assert!(Ledger::open(&path).is_err());
        assert_eq!(std::fs::read(&path).expect("read"), before);
        assert!(archives(&path).is_empty());
    }

    #[test]
    fn a_conversion_killed_before_the_new_chain_stands_is_done_again() {
        let scratch = ScratchDir::new("ledger-convert-killed");
        let path = scratch.join("calls.jsonl");
        let text = old_ledger(&path);
        std::fs::write(scratch.join("calls-1.jsonl"), &text).expect("the archive was kept");
        std::fs::write(scratch.join("calls.carry.tmp"), "{\"seq\":1").expect("half a chain");
        let ledger = Ledger::open(&path).expect("open");
        assert_eq!(ledger.totals().expect("totals").calls, 3);
        assert!(!scratch.join("calls.carry.tmp").exists());
    }
}
