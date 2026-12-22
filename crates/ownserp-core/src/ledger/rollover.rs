use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Result, io, json};
use crate::file_safety::create_private_file;

use super::chain::{Cursor, GENESIS, LEDGER_VERSION, chain_hash};
use super::file::{hard_link, keep_aside, remove_if_present, sync_parent_dir};
use super::inner::{ABANDONED_STATUS, ABANDONED_TOOL, CARRIED_STATUS, CARRIED_TOOL};
use super::reservations::{Board, Claim};
use super::{LedgerRow, ledger_stem};

pub(super) const ROTATE_AFTER_BYTES: u64 = 64 * 1024 * 1024;
const HOUR_SECS: u64 = 3_600;
const CARRIED_CLAIM_ID: &str = "carried";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Carry {
    Everything,
    CallerWindows,
}

pub(super) fn carried_rows(
    cursor: &Cursor,
    board: Option<&Board>,
    carry: Carry,
    now_unix: u64,
) -> Vec<LedgerRow> {
    let mut rows = Vec::new();
    if carry == Carry::Everything {
        let abandoned = cursor
            .totals
            .per_tool
            .get(ABANDONED_TOOL)
            .map_or(0, |entry| entry.credits);
        let budget = cursor.totals.credits.saturating_sub(abandoned);
        for credits in credit_chunks(budget) {
            rows.push(carried_row(CARRIED_TOOL, CARRIED_STATUS, credits, now_unix));
        }
        for credits in credit_chunks(abandoned) {
            let mut row = abandoned_row(credits, now_unix);
            row.args_hash = CARRIED_CLAIM_ID.to_owned();
            rows.push(row);
        }
    }
    let recorded_claims: Vec<Claim> = board.map_or_else(Vec::new, |board| {
        board.recorded_claims(&cursor.recorded_claim_ids)
    });
    let mut booked_again: BTreeMap<String, u64> = BTreeMap::new();
    for claim in &recorded_claims {
        if carry == Carry::Everything {
            let mut row = abandoned_row(0, now_unix);
            row.args_hash = claim.ledger_id();
            rows.push(row);
        } else {
            let mut left = claim.credits;
            for (caller, held) in &claim.callers {
                let credits = held.credits.min(left);
                left = left.saturating_sub(credits);
                let entry = booked_again.entry(caller.clone()).or_default();
                *entry = entry.saturating_add(credits);
            }
        }
    }
    for caller in cursor.callers.callers() {
        let skipped = booked_again.get(caller).copied().unwrap_or(0);
        rows.extend(caller_rows(cursor, caller, skipped, now_unix));
    }
    rows
}

fn caller_rows(cursor: &Cursor, caller: &str, skipped: u64, now_unix: u64) -> Vec<LedgerRow> {
    let mut hours: BTreeMap<u64, (u64, u64, u64)> = BTreeMap::new();
    for spend in cursor.callers.recent(caller, now_unix) {
        let entry = hours.entry(spend.ts_unix / HOUR_SECS).or_default();
        entry.0 = entry.0.max(spend.ts_unix);
        entry.1 = entry.1.saturating_add(spend.credits);
        entry.2 = entry.2.saturating_add(spend.calls);
    }
    let mut rows = Vec::new();
    let mut skipped = skipped;
    for (latest, credits, calls) in hours.into_values() {
        let kept = credits.saturating_sub(skipped);
        skipped = skipped.saturating_sub(credits);
        let mut chunks = credit_chunks(kept);
        if chunks.is_empty() {
            chunks.push(0);
        }
        for (index, chunk) in chunks.into_iter().enumerate() {
            let mut row = carried_row(CARRIED_TOOL, CARRIED_STATUS, chunk, latest);
            row.caller = Some(caller.to_owned());
            row.carried_calls = if index == 0 { calls } else { 0 };
            rows.push(row);
        }
    }
    rows
}

fn credit_chunks(total: u64) -> Vec<u32> {
    let mut left = total;
    let mut chunks = Vec::new();
    while left > 0 {
        let chunk = u32::try_from(left).unwrap_or(u32::MAX);
        chunks.push(chunk);
        left = left.saturating_sub(u64::from(chunk));
    }
    chunks
}

fn abandoned_row(credits: u32, ts_unix: u64) -> LedgerRow {
    carried_row(
        ABANDONED_TOOL,
        &ABANDONED_STATUS.to_string(),
        credits,
        ts_unix,
    )
}

fn carried_row(tool: &str, status: &str, credits: u32, ts_unix: u64) -> LedgerRow {
    LedgerRow {
        seq: 0,
        ts_unix,
        tool: tool.to_owned(),
        endpoint: String::new(),
        args_hash: String::new(),
        credits_estimated: credits,
        credits_actual: Some(credits),
        batch_multiplier: 1,
        duration_ms: 0,
        status: status.to_owned(),
        response_bytes: 0,
        tokens: 0,
        tokens_saved: 0,
        cache_hit: false,
        caller: None,
        carried_calls: 0,
        v: LEDGER_VERSION,
        prev: String::new(),
        hash: String::new(),
    }
}

fn chained_lines(mut rows: Vec<LedgerRow>) -> Result<String> {
    let mut previous = GENESIS.to_owned();
    let mut lines = String::new();
    let mut seq = 0u64;
    for row in &mut rows {
        seq = seq.saturating_add(1);
        row.seq = seq;
        row.prev.clone_from(&previous);
        row.hash = chain_hash(&previous, row);
        let line = serde_json::to_string(row).map_err(json("encoding a carried ledger row"))?;
        lines.push_str(&line);
        lines.push('\n');
        previous.clone_from(&row.hash);
    }
    Ok(lines)
}

pub(super) fn start_carried_chain(
    file: &File,
    path: &Path,
    archive: PathBuf,
    rows: Vec<LedgerRow>,
) -> Result<PathBuf> {
    start_carried_chain_linking(file, path, archive, rows, hard_link)
}

fn start_carried_chain_linking(
    file: &File,
    path: &Path,
    archive: PathBuf,
    rows: Vec<LedgerRow>,
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<PathBuf> {
    if rows.is_empty() {
        std::fs::rename(path, &archive).map_err(io("archiving the ledger"))?;
        sync_parent_dir(path);
        return Ok(archive);
    }
    let lines = chained_lines(rows)?;
    let fresh = fresh_chain_path(path);
    remove_if_present(&fresh, "removing a stale new ledger chain")?;
    let written = create_private_file(&fresh)
        .and_then(|mut file| {
            file.write_all(lines.as_bytes())?;
            file.sync_all()
        })
        .map_err(io("writing the new ledger chain"));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&fresh);
        return Err(error);
    }
    if let Err(error) = keep_aside(file, path, &archive, link) {
        let _ = std::fs::remove_file(&fresh);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&fresh, path) {
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_file(&fresh);
        return Err(io("putting the new ledger chain in place")(error));
    }
    sync_parent_dir(path);
    Ok(archive)
}

pub(super) fn fresh_chain_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(ledger_stem());
    parent.join(format!("{stem}.carry.tmp"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::ledger::testing::record;
    use crate::ledger::{CallRecord, Ledger, rotate, verify};
    use crate::scratch_dir::ScratchDir;

    fn spent_by(caller: &str, credits: u32) -> CallRecord {
        CallRecord {
            caller: Some(caller.to_owned()),
            credits_estimated: credits,
            credits_actual: Some(credits),
            ..record()
        }
    }

    fn archives(folder: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .expect("folder")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("calls-") && name.ends_with(".jsonl"))
            })
            .collect()
    }

    fn day_use(ledger: &Ledger, caller: &str) -> (u64, u64) {
        let used = ledger.caller_use(caller).expect("caller use");
        (used.day_credits(), used.day_calls())
    }

    #[test]
    fn a_ledger_past_its_size_limit_starts_a_chain_that_keeps_its_spend_and_caller_windows() {
        let scratch = ScratchDir::new("ledger-rollover");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(spent_by("alpha", 3)).expect("alpha");
        ledger.append(spent_by("beta", 2)).expect("beta");
        ledger.append(record()).expect("no caller");
        assert!(archives(scratch.path()).is_empty());
        ledger.inner.rotate_after.store(1, Ordering::Release);
        ledger
            .append(spent_by("alpha", 4))
            .expect("the write that passes the limit");
        ledger.inner.rotate_after.store(u64::MAX, Ordering::Release);
        let archived = archives(scratch.path());
        assert_eq!(archived.len(), 1, "{archived:?}");
        assert_eq!(verify(&archived[0]).expect("the archive verifies"), 4);
        assert_eq!(ledger.totals().expect("totals").credits, 10);
        assert_eq!(day_use(&ledger, "alpha"), (7, 2));
        assert_eq!(day_use(&ledger, "beta"), (2, 1));
        let other = Ledger::open(&path).expect("another process");
        assert_eq!(other.totals().expect("totals").credits, 10);
        ledger
            .append(spent_by("alpha", 1))
            .expect("a write on the new chain");
        assert_eq!(other.totals().expect("totals").credits, 11);
        assert_eq!(day_use(&other, "alpha"), (8, 3));
        assert!(verify(&path).expect("the new chain verifies") > 0);
        assert!(!fresh_chain_path(&path).exists());
    }

    #[test]
    fn an_automatic_rotation_does_not_record_a_stuck_expired_claim_twice() {
        use crate::ledger::reservations::{board_path, temp_path};
        use crate::ledger::testing::{expired_stamp, plant_claim};
        let scratch = ScratchDir::new("ledger-rollover-claim");
        let path = scratch.join("calls.jsonl");
        let ledger = crate::ledger::testing::open_booking(&path);
        plant_claim(&path, "killed", 6, expired_stamp());
        let blocker = temp_path(&board_path(&path));
        std::fs::create_dir(&blocker).expect("block the rewrite");
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_err(),
            "the claim is recorded and stays on the board"
        );
        ledger.inner.rotate_after.store(1, Ordering::Release);
        ledger
            .append(record())
            .expect("the write that passes the limit");
        ledger.inner.rotate_after.store(u64::MAX, Ordering::Release);
        std::fs::remove_dir(&blocker).expect("unblock");
        drop(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .expect("the rewrite works again"),
        );
        assert_eq!(Ledger::inspect(&path).abandoned_credits, 6);
        assert_eq!(ledger.totals().expect("totals").credits, 7);
    }

    #[test]
    fn a_manual_rotate_does_not_count_a_stuck_claim_twice_in_its_caller_window() {
        use crate::ledger::callers::Held;
        use crate::ledger::reservations::{Claim, board_path, temp_path};
        use crate::ledger::testing::expired_stamp;
        let scratch = ScratchDir::new("ledger-rotate-stuck-claim");
        let path = scratch.join("calls.jsonl");
        let ledger = crate::ledger::testing::open_booking(&path);
        let mut claim = Claim::new("killed", 6, expired_stamp());
        claim.callers.insert("alpha".to_owned(), Held::one_call(6));
        let line = format!("{}\n", serde_json::to_string(&claim).expect("claim"));
        std::fs::write(board_path(&path), line).expect("plant a claim");
        let blocker = temp_path(&board_path(&path));
        std::fs::create_dir(&blocker).expect("block the rewrite");
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_err(),
            "the claim is recorded and stays on the board"
        );
        assert_eq!(day_use(&ledger, "alpha").0, 6);
        rotate(&path).expect("rotate");
        std::fs::remove_dir(&blocker).expect("unblock");
        drop(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .expect("the fresh chain records the claim again"),
        );
        assert_eq!(day_use(&ledger, "alpha").0, 6);
    }

    #[test]
    fn a_manual_rotate_starts_the_budget_again_and_keeps_each_caller_window() {
        let scratch = ScratchDir::new("ledger-rotate-carry");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(spent_by("alpha", 5)).expect("alpha");
        ledger.append(record()).expect("no caller");
        let (rows, archive) = rotate(&path).expect("rotate");
        assert_eq!(rows, 2);
        assert_eq!(verify(&archive).expect("the archive verifies"), 2);
        assert_eq!(ledger.totals().expect("totals").credits, 0);
        assert_eq!(day_use(&ledger, "alpha"), (5, 1));
    }

    fn no_links(_source: &Path, _target: &Path) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[test]
    fn a_file_system_without_hard_links_keeps_a_copy_and_carries_the_same_rows() {
        let scratch = ScratchDir::new("ledger-rotate-no-links");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(spent_by("alpha", 5)).expect("alpha");
        let before = std::fs::read(&path).expect("ledger bytes");
        let file = File::open(&path).expect("open");
        let archive = scratch.join("calls-1.jsonl");
        let rows = vec![carried_row(CARRIED_TOOL, CARRIED_STATUS, 5, 1)];
        start_carried_chain_linking(&file, &path, archive.clone(), rows, no_links)
            .expect("rotate without links");
        assert_eq!(std::fs::read(&archive).expect("archive"), before);
        assert_eq!(ledger.totals().expect("totals").credits, 5);
        assert_eq!(verify(&path).expect("the new chain verifies"), 1);
        let leftover_files: Vec<PathBuf> = std::fs::read_dir(scratch.path())
            .expect("folder")
            .map(|entry| entry.expect("entry").path())
            .filter(|found| found.extension().is_some_and(|name| name == "tmp"))
            .collect();
        assert!(leftover_files.is_empty(), "{leftover_files:?}");
        let full = |_: &Path, _: &Path| Err(std::io::ErrorKind::StorageFull.into());
        let kept = std::fs::read(&path).expect("ledger bytes");
        let file = File::open(&path).expect("open");
        let rows = vec![carried_row(CARRIED_TOOL, CARRIED_STATUS, 5, 1)];
        start_carried_chain_linking(&file, &path, scratch.join("calls-2.jsonl"), rows, full)
            .expect_err("another failure changes nothing");
        assert_eq!(std::fs::read(&path).expect("ledger bytes"), kept);
    }

    #[test]
    fn a_manual_rotate_keeps_the_credits_of_a_killed_call_in_its_caller_window() {
        use crate::ledger::callers::Held;
        use crate::ledger::reservations::board_path;
        use crate::ledger::testing::expired_stamp;
        let scratch = ScratchDir::new("ledger-rotate-killed-window");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("a row");
        let mut claim = Claim::new("killed", 6, expired_stamp());
        claim.callers.insert("alpha".to_owned(), Held::one_call(6));
        let line = format!("{}\n", serde_json::to_string(&claim).expect("claim"));
        std::fs::write(board_path(&path), line).expect("plant a claim");
        rotate(&path).expect("rotate");
        assert_eq!(day_use(&ledger, "alpha").0, 6);
    }

    #[test]
    fn a_rotate_with_no_caller_window_leaves_no_ledger_behind() {
        let scratch = ScratchDir::new("ledger-rotate-plain");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("no caller");
        drop(ledger);
        let (_, archive) = rotate(&path).expect("rotate");
        assert!(archive.exists());
        assert!(!path.exists());
    }

    #[test]
    fn credits_split_into_whole_row_amounts() {
        assert!(credit_chunks(0).is_empty());
        assert_eq!(credit_chunks(7), [7]);
        let big = u64::from(u32::MAX) + 5;
        assert_eq!(credit_chunks(big), [u32::MAX, 5]);
    }
}
