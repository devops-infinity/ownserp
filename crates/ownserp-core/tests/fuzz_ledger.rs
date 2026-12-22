//! Property tests for ledger inspection on damaged and random files.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a fuzz property fails loudly on any value it did not expect"
)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use common::{SCRATCH, ledger_record};
use ownserp_core::{Error, Ledger, LedgerInspection, LedgerState, verify};
use proptest::prelude::*;

const CASES: u32 = 2000;
const SEED_ROWS: u32 = 4;

struct Seed {
    bytes: Vec<u8>,
    line_ends: Vec<usize>,
}

static SEED: LazyLock<Seed> = LazyLock::new(|| {
    let path = SCRATCH.join("seed.jsonl");
    let ledger = Ledger::open(&path).expect("seed ledger");
    for index in 1..=SEED_ROWS {
        ledger
            .append({
                let mut record = ledger_record(&format!("search-\u{e9}\u{4e00}-{index}"));
                record.endpoint = "/search".to_owned();
                record.args_hash = format!("{index:064x}");
                record.credits_estimated = index;
                record.credits_actual = (index % 2 == 0).then_some(index * 2);
                record.duration_ms = u64::from(index);
                record.response_bytes = 10;
                record.tokens = 3;
                record.tokens_saved = 1;
                record.cache_hit = index == 3;
                record
            })
            .expect("seed row");
    }
    drop(ledger);
    let bytes = std::fs::read(&path).expect("seed bytes");
    let line_ends = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(index, _)| index + 1)
        .collect();
    Seed { bytes, line_ends }
});

fn case_path(label: &str) -> PathBuf {
    SCRATCH.join(format!("{label}.jsonl"))
}

fn write_ledger(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("write ledger");
}

fn typed(error: &Error) -> bool {
    matches!(
        error,
        Error::Ledger(_) | Error::LedgerBusy(_) | Error::Io { .. }
    )
}

fn checked_inspect(path: &Path) -> Result<LedgerInspection, TestCaseError> {
    let report = Ledger::inspect(path);
    prop_assert!(!report.next_step.is_empty());
    prop_assert_eq!(report.next_step.as_str(), report.state.next_step());
    prop_assert!(!report.detail.is_empty());
    Ok(report)
}

struct Readings {
    first: LedgerInspection,
    verified: Result<u64, Error>,
}

fn read_without_writing(path: &Path, bytes: &[u8]) -> Result<Readings, TestCaseError> {
    write_ledger(path, bytes);
    let first = checked_inspect(path)?;
    let verified = verify(path);
    if let Err(error) = &verified {
        prop_assert!(typed(error), "verify gave an untyped error: {error:?}");
    }
    if first.state == LedgerState::Healthy {
        prop_assert_eq!(verified.as_ref().ok(), Some(&first.rows));
    }
    Ok(Readings { first, verified })
}

fn open_and_recheck(path: &Path, first: &LedgerInspection) -> Result<Option<u64>, TestCaseError> {
    match Ledger::open(path) {
        Ok(ledger) => {
            let after = checked_inspect(path)?;
            prop_assert_eq!(after.state, LedgerState::Healthy, "{}", after.detail);
            let totals = ledger.totals().expect("totals after open");
            if first.state != LedgerState::DamagedChain {
                prop_assert_eq!(totals.calls, after.rows);
            }
            prop_assert!(
                first.state.is_usable(),
                "open accepted and rewrote a {} file",
                first.state
            );
            Ok(Some(after.rows))
        }
        Err(error) => {
            prop_assert!(typed(&error), "open gave an untyped error: {error:?}");
            Ok(None)
        }
    }
}

fn mutated_seed() -> impl Strategy<Value = Vec<u8>> {
    let length = SEED.bytes.len();
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..600),
        ("[\n\r \t]{1,3}", "[^\n]{1,40}")
            .prop_map(|(blank, rest)| format!("{blank}{rest}").into_bytes()),
        (0..length, any::<u8>()).prop_map(|(at, byte)| {
            let mut bytes = SEED.bytes.clone();
            bytes[at] = byte;
            bytes
        }),
        (0..length, prop::collection::vec(any::<u8>(), 1..40)).prop_map(|(at, inserted)| {
            let mut bytes = SEED.bytes.clone();
            bytes.splice(at..at, inserted);
            bytes
        }),
        (0..length, 1usize..80).prop_map(move |(at, removed)| {
            let mut bytes = SEED.bytes.clone();
            let end = (at + removed).min(length);
            bytes.drain(at..end);
            bytes
        }),
        Just(SEED.bytes.repeat(2)),
    ]
}

fn garbage_tail() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 1..300),
        "[ -~]{1,120}".prop_map(String::into_bytes),
        "\\{\"seq\":[0-9]{1,3}[ -~]{0,60}\\}\n?".prop_map(String::into_bytes),
    ]
    .prop_filter("a tail with only whitespace is a blank line", |tail| {
        !String::from_utf8_lossy(tail).trim().is_empty()
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn any_file_bytes_give_a_typed_answer_from_every_reader(bytes in mutated_seed()) {
        let path = case_path("arbitrary");
        let readings = read_without_writing(&path, &bytes)?;
        let original = u64::from(SEED_ROWS);
        prop_assert!(readings.first.rows <= original);
        if let Ok(rows) = readings.verified {
            prop_assert!(rows <= original);
        }
        if let Some(rows) = open_and_recheck(&path, &readings.first)? {
            prop_assert!(rows <= original);
        }
    }

    #[test]
    fn valid_rows_then_garbage_are_never_healthy(
        keep in 0..=SEED_ROWS as usize,
        tail in garbage_tail(),
        reopen in prop::bool::weighted(0.15),
    ) {
        let cut = if keep == 0 { 0 } else { SEED.line_ends[keep - 1] };
        let mut bytes = SEED.bytes[..cut].to_vec();
        bytes.extend_from_slice(&tail);
        let path = case_path("garbage");
        let readings = read_without_writing(&path, &bytes)?;
        prop_assert_ne!(readings.first.state, LedgerState::Healthy, "{}", readings.first.detail);
        prop_assert!(readings.verified.is_err());
        prop_assert!(readings.first.rows <= keep as u64);
        if reopen && let Some(rows) = open_and_recheck(&path, &readings.first)? {
            prop_assert!(rows <= keep as u64);
        }
    }

    #[test]
    fn a_chain_cut_at_any_byte_keeps_only_whole_rows(
        at in 0..=SEED.bytes.len(),
        reopen in prop::bool::weighted(0.15),
    ) {
        let path = case_path("truncated");
        let readings = read_without_writing(&path, &SEED.bytes[..at])?;
        let whole = SEED.line_ends.iter().filter(|end| **end <= at).count() as u64;
        let is_at_boundary = at == 0 || SEED.line_ends.contains(&at);
        let lacks_only_newline = SEED.line_ends.contains(&(at + 1));
        let (expected_state, rows_after_open) = if is_at_boundary {
            (LedgerState::Healthy, Some(whole))
        } else if lacks_only_newline {
            (LedgerState::RepairableTail, Some(whole + 1))
        } else if whole == 0 {
            (LedgerState::DamagedChain, Some(0))
        } else {
            (LedgerState::RepairableTail, Some(whole))
        };
        prop_assert!(readings.first.rows <= u64::from(SEED_ROWS));
        prop_assert_eq!(readings.first.rows, whole);
        prop_assert_eq!(readings.first.state, expected_state, "{}", readings.first.detail);
        if is_at_boundary {
            prop_assert_eq!(readings.verified.as_ref().ok(), Some(&whole));
        } else {
            prop_assert!(readings.verified.is_err());
        }
        if reopen {
            prop_assert_eq!(open_and_recheck(&path, &readings.first)?, rows_after_open);
        }
    }
}
