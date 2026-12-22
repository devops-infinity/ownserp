use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result, io, json};
use crate::utc::millis;

use super::callers::Held;
use super::file::{create_private, file_label, open_read_only, remove_if_present, sync_parent_dir};

pub(super) const RESERVATION_STALE_AFTER: Duration = Duration::from_secs(600);
const REFRESH_AFTER: Duration = Duration::from_secs(60);
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const FILE_SUFFIX: &str = ".reservations.jsonl";
const TEMP_SUFFIX: &str = ".tmp";
const CLAIM_FORMAT: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Claim {
    #[serde(default)]
    v: u64,
    pub(super) owner: String,
    pub(super) credits: u64,
    pub(super) ts_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) budget: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) callers: BTreeMap<String, Held>,
}

impl Claim {
    pub(super) fn new(owner: impl Into<String>, credits: u64, ts_unix_ms: u64) -> Self {
        Self {
            v: CLAIM_FORMAT,
            owner: owner.into(),
            credits,
            ts_unix_ms,
            budget: None,
            callers: BTreeMap::new(),
        }
    }

    pub(super) fn holding(mut self, share: &Share) -> Self {
        self.budget = share.budget;
        self.callers.clone_from(&share.callers);
        self
    }

    fn shows(&self, share: &Share) -> bool {
        self.credits == share.credits
            && self.budget == share.budget
            && self.callers == share.callers
    }

    pub(super) fn ledger_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(format!("claim\u{1f}{}\u{1f}{}", self.owner, self.ts_unix_ms).as_bytes());
        hex::encode(hasher.finalize())
    }

    pub(super) fn is_recorded_in(&self, recorded: &[String]) -> bool {
        let id = self.ledger_id();
        recorded.contains(&id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Share {
    pub(super) credits: u64,
    pub(super) budget: Option<u64>,
    pub(super) callers: BTreeMap<String, Held>,
}

impl Share {
    pub(super) fn holds(&self) -> bool {
        self.credits > 0 || !self.callers.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Timing {
    pub(super) refresh_after: Duration,
    pub(super) stale_after: Duration,
}

impl Timing {
    pub(super) const STANDARD: Self = Self {
        refresh_after: REFRESH_AFTER,
        stale_after: RESERVATION_STALE_AFTER,
    };
}

#[derive(Debug)]
pub(super) struct Board {
    claims: Vec<Claim>,
    now_ms: Option<u64>,
    timing: Timing,
}

#[derive(Debug)]
pub(super) enum BoardFault {
    Damaged(String),
    Newer(u64),
    Unreadable(Error),
}

impl BoardFault {
    pub(super) fn into_error(self, path: &Path) -> Error {
        match self {
            Self::Damaged(detail) => damaged(path, &detail),
            Self::Newer(version) => Error::Ledger(format!(
                "{} was written by a newer ownserp build (claim format {version}), so this build cannot count the credits it holds; run the newest ownserp build on this ledger",
                file_label(path)
            )),
            Self::Unreadable(error) => error,
        }
    }

    pub(super) fn reason(&self) -> String {
        match self {
            Self::Damaged(detail) => detail.clone(),
            Self::Newer(version) => {
                format!("it was written by a newer ownserp build (claim format {version})")
            }
            Self::Unreadable(error) => {
                let mut reason = error.to_string();
                for cause in error.causes() {
                    reason.push_str(": ");
                    reason.push_str(&cause);
                }
                reason
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ClaimSummary {
    pub(super) live: usize,
    pub(super) live_credits: u64,
    pub(super) expired: usize,
    pub(super) expired_credits: u64,
    pub(super) soonest_expiry_secs: Option<u64>,
    pub(super) lowest_budget: Option<u64>,
}

impl Board {
    pub(super) fn read(path: &Path, now_ms: Option<u64>, timing: Timing) -> Result<Self> {
        Self::load(path, now_ms, timing).map_err(|fault| fault.into_error(path))
    }

    pub(super) fn load(
        path: &Path,
        now_ms: Option<u64>,
        timing: Timing,
    ) -> std::result::Result<Self, BoardFault> {
        let claims = match read_text(path)? {
            Some(text) => parse(&text)?,
            None => Vec::new(),
        };
        Ok(Self {
            claims,
            now_ms,
            timing,
        })
    }

    pub(super) fn others(&self, owner: &str, recorded: &[String]) -> ClaimSummary {
        self.summarize(
            self.claims
                .iter()
                .filter(|claim| claim.owner != owner && !claim.is_recorded_in(recorded)),
        )
    }

    pub(super) fn everyone(&self) -> ClaimSummary {
        self.summarize(self.claims.iter())
    }

    fn summarize<'a>(&self, claims: impl Iterator<Item = &'a Claim>) -> ClaimSummary {
        let mut summary = ClaimSummary::default();
        for claim in claims.filter(|claim| claim.credits > 0) {
            if self.is_live(claim) {
                summary.live = summary.live.saturating_add(1);
                summary.live_credits = summary.live_credits.saturating_add(claim.credits);
                if let Some(budget) = claim.budget {
                    summary.lowest_budget = Some(
                        summary
                            .lowest_budget
                            .map_or(budget, |lowest| lowest.min(budget)),
                    );
                }
                if let Some(left) = self.expires_in_secs(claim) {
                    summary.soonest_expiry_secs = Some(
                        summary
                            .soonest_expiry_secs
                            .map_or(left, |soonest| soonest.min(left)),
                    );
                }
            } else {
                summary.expired = summary.expired.saturating_add(1);
                summary.expired_credits = summary.expired_credits.saturating_add(claim.credits);
            }
        }
        summary
    }

    pub(super) fn caller_held(&self, owner: &str, recorded: &[String], caller: &str) -> Held {
        self.claims
            .iter()
            .filter(|claim| claim.owner != owner && !claim.is_recorded_in(recorded))
            .filter_map(|claim| claim.callers.get(caller))
            .fold(Held::default(), |sum, held| sum.plus(*held))
    }

    fn expires_in_secs(&self, claim: &Claim) -> Option<u64> {
        let ends = claim
            .ts_unix_ms
            .saturating_add(millis(self.timing.stale_after));
        self.now_ms
            .map(|now| ends.saturating_sub(now).div_ceil(1000))
    }

    pub(super) fn expired(&self, owner: &str) -> Vec<Claim> {
        self.claims
            .iter()
            .filter(|claim| claim.owner != owner && claim.credits > 0 && !self.is_live(claim))
            .cloned()
            .collect()
    }

    pub(super) fn publish(&self, path: &Path, owner: &str, share: &Share) -> Result<()> {
        if !self.needs_write(owner, share) {
            return Ok(());
        }
        self.write_with(path, owner, share, self.others_live(owner))
    }

    pub(super) fn refresh(&self, path: &Path, owner: &str, share: &Share) -> Result<()> {
        let others = self.claims.iter().filter(|claim| claim.owner != owner);
        self.write_with(path, owner, share, others)
    }

    fn write_with<'a>(
        &self,
        path: &Path,
        owner: &str,
        share: &Share,
        others: impl Iterator<Item = &'a Claim>,
    ) -> Result<()> {
        let mut next: Vec<Claim> = others.cloned().collect();
        if share.holds() {
            next.push(
                Claim::new(owner.to_owned(), share.credits, self.now_ms.unwrap_or(0))
                    .holding(share),
            );
        }
        write(path, &next)
    }

    fn others_live<'a>(&'a self, owner: &'a str) -> impl Iterator<Item = &'a Claim> + 'a {
        self.claims
            .iter()
            .filter(move |claim| claim.owner != owner && self.is_live(claim))
    }

    fn needs_write(&self, owner: &str, share: &Share) -> bool {
        if self.claims.iter().any(|claim| !self.is_live(claim)) {
            return true;
        }
        match self.claims.iter().find(|claim| claim.owner == owner) {
            None => share.holds(),
            Some(own) => {
                !own.shows(share)
                    || self.now_ms.is_some_and(|now| {
                        now.abs_diff(own.ts_unix_ms) >= millis(self.timing.refresh_after)
                    })
            }
        }
    }

    fn is_live(&self, claim: &Claim) -> bool {
        self.now_ms
            .is_none_or(|now| now.abs_diff(claim.ts_unix_ms) < millis(self.timing.stale_after))
    }
}

pub(super) fn board_path(ledger: &Path) -> PathBuf {
    let stem = ledger
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(super::ledger_stem());
    ledger.with_file_name(format!("{stem}{FILE_SUFFIX}"))
}

pub(super) fn temp_path(board: &Path) -> PathBuf {
    let mut name = board.as_os_str().to_owned();
    name.push(TEMP_SUFFIX);
    PathBuf::from(name)
}

pub(super) fn temp_fault(board: &Path) -> Option<(PathBuf, String)> {
    let temporary = temp_path(board);
    let found = std::fs::symlink_metadata(&temporary).ok()?;
    let is_regular_file = found.is_file() && !found.file_type().is_symlink();
    (!is_regular_file).then(|| {
        (
            temporary,
            "it is not a regular file, so the reservation file cannot be replaced".to_owned(),
        )
    })
}

pub(super) fn new_owner() -> String {
    static FALLBACK: AtomicU64 = AtomicU64::new(0);
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_ok() {
        return hex::encode(bytes);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        "{:x}-{nanos:x}-{:x}",
        std::process::id(),
        FALLBACK.fetch_add(1, Ordering::Relaxed)
    )
}

pub(super) fn clock_millis() -> Option<u64> {
    let read = millis_since_epoch(SystemTime::now());
    static WARNED: AtomicBool = AtomicBool::new(false);
    if read.is_none() && !WARNED.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            "the system clock reads before 1970, so every reservation claim counts as live and no expired claim is recorded as an abandoned row until the clock is set"
        );
    }
    read
}

fn millis_since_epoch(now: SystemTime) -> Option<u64> {
    now.duration_since(UNIX_EPOCH).ok().map(millis)
}

#[cfg(test)]
pub(super) fn unix_millis() -> u64 {
    millis_since_epoch(SystemTime::now()).unwrap_or_default()
}

fn read_text(path: &Path) -> std::result::Result<Option<String>, BoardFault> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.file_type().is_symlink() || !found.is_file() => {
            return Err(BoardFault::Damaged("it is not a regular file".to_owned()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(BoardFault::Unreadable(Error::Io {
                context: "reading the reservation file",
                source,
            }));
        }
    }
    let file = match open_read_only(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(BoardFault::Unreadable(Error::Io {
                context: "opening the reservation file",
                source,
            }));
        }
    };
    let bytes = crate::fs_read::read_capped(file, MAX_FILE_BYTES)
        .map_err(|source| BoardFault::Unreadable(io("reading the reservation file")(source)))?
        .ok_or_else(|| BoardFault::Damaged(format!("it passes the {MAX_FILE_BYTES} byte cap")))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| BoardFault::Damaged("it is not UTF-8 text".to_owned()))
}

fn newer_format(line: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()?
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .filter(|version| *version > CLAIM_FORMAT)
}

fn parse(text: &str) -> std::result::Result<Vec<Claim>, BoardFault> {
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(BoardFault::Damaged(
            "it ends with a partial line".to_owned(),
        ));
    }
    let mut claims: Vec<Claim> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index.saturating_add(1);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(version) = newer_format(line) {
            return Err(BoardFault::Newer(version));
        }
        let claim: Claim = serde_json::from_str(line).map_err(|error| {
            BoardFault::Damaged(format!(
                "line {line_number} is not a reservation record: {error}"
            ))
        })?;
        if claim.owner.is_empty() || claims.iter().any(|held| held.owner == claim.owner) {
            return Err(BoardFault::Damaged(format!(
                "line {line_number} lacks its owner or repeats one"
            )));
        }
        claims.push(claim);
    }
    Ok(claims)
}

fn write(path: &Path, claims: &[Claim]) -> Result<()> {
    if claims.is_empty() {
        if remove_if_present(path, "removing the reservation file")? {
            sync_parent_dir(path);
        }
        return Ok(());
    }
    let mut text = String::new();
    for claim in claims {
        text.push_str(&serde_json::to_string(claim).map_err(json("encoding a reservation"))?);
        text.push('\n');
    }
    let temporary = write_temp(path, &text)?;
    std::fs::rename(&temporary, path).map_err(io("replacing the reservation file"))?;
    sync_parent_dir(path);
    Ok(())
}

fn write_temp(board: &Path, text: &str) -> Result<PathBuf> {
    let temporary = temp_path(board);
    let mut file = create_private(&temporary)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_data())
        .map_err(io("writing the reservation file"))?;
    Ok(temporary)
}

pub(super) fn probe_write(board: &Path) -> Result<()> {
    let temporary = write_temp(board, "\n")?;
    remove_if_present(&temporary, "removing the reservation file's temporary copy").map(|_| ())
}

fn damaged(path: &Path, detail: &str) -> Error {
    Error::Ledger(format!(
        "{} is damaged ({detail}), so credits reserved by other processes cannot be counted against the session budget; an operator runs `ownserp audit clear-reservations --yes`, or deletes the file by hand",
        file_label(path)
    ))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        Board, RESERVATION_STALE_AFTER, Timing, board_path, millis, millis_since_epoch, unix_millis,
    };
    use crate::error::Error;
    use crate::ledger::testing::{
        SHORT, assert_the_heartbeat_exits_with_the_last_handle, claims_on_disk, expired_stamp,
        open_pair, open_timed, plant_claim, record, record_cost, wait_until,
    };
    use crate::ledger::{Ledger, LedgerRow, rotate, verify};
    use crate::scratch_dir::ScratchDir;

    fn board_is_empty(ledger: &Path) -> bool {
        !board_path(ledger).exists()
    }

    fn stamp_of(ledger: &Path, credits: u64) -> Option<u64> {
        claims_on_disk(ledger)
            .iter()
            .find(|claim| claim.credits == credits)
            .map(|claim| claim.ts_unix_ms)
    }

    #[test]
    fn a_held_reservation_stays_counted_past_the_stale_window_without_a_write() {
        let scratch = ScratchDir::new("ledger-board-heartbeat");
        let path = scratch.join("calls.jsonl");
        let first = open_timed(&path, SHORT);
        let second = open_timed(&path, SHORT);
        let held = first
            .reserve(crate::Credits::new(6), crate::Credits::new(10))
            .expect("first reservation");
        let stamped = stamp_of(&path, 6).expect("the record is written");
        std::thread::sleep(SHORT.stale_after.saturating_add(Duration::from_millis(300)));
        let refreshed = stamp_of(&path, 6).expect("the record is still there");
        assert!(
            refreshed > stamped,
            "the heartbeat must move the stamp forward: {stamped} then {refreshed}"
        );
        let refused = second.reserve(crate::Credits::new(6), crate::Credits::new(10));
        assert!(
            matches!(refused, Err(Error::BudgetRefused { .. })),
            "a call held past the stale window must still count: {refused:?}"
        );
        held.disarm();
        assert!(wait_until(Duration::from_secs(1), || board_is_empty(&path)));
        drop((first, second));
    }

    #[test]
    fn the_heartbeat_stops_once_no_reservation_is_held_and_starts_again() {
        let scratch = ScratchDir::new("ledger-board-heartbeat-stop");
        let path = scratch.join("calls.jsonl");
        let ledger = open_timed(&path, SHORT);
        let running = || ledger.inner.heartbeat.load(Ordering::Acquire);
        assert!(!running(), "no thread before the first reservation");
        let held = ledger
            .reserve(crate::Credits::new(2), crate::Credits::new(10))
            .expect("reservation");
        assert!(running());
        drop(held);
        assert!(
            wait_until(Duration::from_secs(1), || !running()),
            "the heartbeat must exit once the reservation settles"
        );
        let again = ledger
            .reserve(crate::Credits::new(2), crate::Credits::new(10))
            .expect("second reservation");
        assert!(running(), "a new reservation starts the heartbeat again");
        drop(again);
        assert!(wait_until(Duration::from_secs(1), || !running()));
        drop(ledger);
    }

    #[test]
    fn the_heartbeat_exits_promptly_once_the_last_handle_drops() {
        for (label, timing) in [("standard", Timing::STANDARD), ("short", SHORT)] {
            let scratch = ScratchDir::new(&format!("ledger-board-heartbeat-drop-{label}"));
            assert_the_heartbeat_exits_with_the_last_handle(&scratch.join("calls.jsonl"), timing);
        }
    }

    #[test]
    fn a_clock_before_1970_counts_every_claim_as_live_and_books_none() {
        let before = UNIX_EPOCH
            .checked_sub(Duration::from_secs(1))
            .expect("a time before 1970");
        assert_eq!(millis_since_epoch(before), None);
        assert!(millis_since_epoch(SystemTime::now()).is_some());
        let scratch = ScratchDir::new("ledger-board-no-clock");
        let path = scratch.join("calls.jsonl");
        plant_claim(&path, "killed", 6, expired_stamp());
        let board = Board::read(&board_path(&path), None, Timing::STANDARD).expect("board");
        assert!(
            board.expired("").is_empty(),
            "no claim is booked without a clock"
        );
        let claims = board.everyone();
        assert_eq!(
            (
                claims.live,
                claims.live_credits,
                claims.expired,
                claims.soonest_expiry_secs
            ),
            (1, 6, 0, None),
            "an unreadable clock counts the claim against the budget as held"
        );
        let read =
            Board::read(&board_path(&path), Some(unix_millis()), Timing::STANDARD).expect("board");
        assert_eq!(
            read.expired("").len(),
            1,
            "a readable clock sees it expired"
        );
    }

    #[test]
    fn the_heartbeat_reports_a_damaged_file_and_heals_once_it_is_removed() {
        let scratch = ScratchDir::new("ledger-board-heartbeat-damaged");
        let path = scratch.join("calls.jsonl");
        let ledger = open_timed(&path, SHORT);
        let held = ledger
            .reserve(crate::Credits::new(4), crate::Credits::new(10))
            .expect("reservation");
        let damaged = scratch.join("damaged");
        std::fs::write(&damaged, b"{not a record}\n").expect("damage");
        std::fs::rename(&damaged, board_path(&path)).expect("swap in the damage");
        assert!(
            wait_until(Duration::from_secs(1), || !ledger.healthy()),
            "a damaged file seen by the heartbeat must show in readiness"
        );
        std::fs::remove_file(board_path(&path)).expect("remove");
        assert!(
            wait_until(Duration::from_secs(1), || ledger.healthy()
                && stamp_of(&path, 4).is_some()),
            "the next beat writes the record again and clears the fault"
        );
        drop(held);
        drop(ledger);
    }

    #[test]
    fn a_reservation_held_in_one_process_refuses_another_until_it_settles() {
        let scratch = ScratchDir::new("ledger-board-shared");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        let held = first
            .reserve(crate::Credits::new(6), crate::Credits::new(10))
            .expect("first reservation");
        let refused = second.reserve(crate::Credits::new(6), crate::Credits::new(10));
        assert!(
            matches!(refused, Err(Error::BudgetRefused { .. })),
            "6 held elsewhere plus 6 passes a budget of 10: {refused:?}"
        );
        held.disarm();
        assert!(
            wait_until(Duration::from_secs(5), || board_is_empty(&path)),
            "a settled reservation must leave the file"
        );
        let second_held = second
            .reserve(crate::Credits::new(6), crate::Credits::new(10))
            .expect("the budget frees once settled");
        second
            .append_reserved(record_cost(6), Some(second_held))
            .expect("append");
        assert!(
            board_is_empty(&path),
            "the write and the void share one lock"
        );
        assert!(
            first
                .reserve(crate::Credits::new(5), crate::Credits::new(10))
                .is_err(),
            "6 spent and 5 more passes 10"
        );
        assert!(
            first
                .reserve(crate::Credits::new(4), crate::Credits::new(10))
                .is_ok(),
            "6 spent and 4 more fits 10"
        );
        drop((first, second));
    }

    #[test]
    fn dropping_a_reservation_voids_its_record() {
        let scratch = ScratchDir::new("ledger-board-drop");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger
            .reserve(crate::Credits::new(3), crate::Credits::new(100))
            .expect("reservation");
        let claims = claims_on_disk(&path);
        assert_eq!(claims.len(), 1, "{claims:?}");
        assert_eq!(claims.first().map(|claim| claim.credits), Some(3));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(board_path(&path))
                .expect("stat")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(held);
        assert_eq!(ledger.pending(), 0, "the process share frees at once");
        assert!(
            wait_until(Duration::from_secs(5), || board_is_empty(&path)),
            "a dropped reservation must be voided on disk"
        );
        drop(ledger);
    }

    #[test]
    fn a_fresh_record_from_another_process_counts() {
        let scratch = ScratchDir::new("ledger-board-fresh");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        plant_claim(&path, "elsewhere", 9, unix_millis());
        assert!(
            matches!(
                ledger.reserve(crate::Credits::new(6), crate::Credits::new(10)),
                Err(Error::BudgetRefused { .. })
            ),
            "a live record from another process must count"
        );
        assert_eq!(claims_on_disk(&path).len(), 1, "a live record stays");
        drop(ledger);
    }

    fn last_row(path: &Path) -> LedgerRow {
        let text = std::fs::read_to_string(path).expect("read the ledger");
        serde_json::from_str(text.lines().last().expect("a row")).expect("row")
    }

    #[test]
    fn an_expired_claim_becomes_an_abandoned_row_and_still_counts() {
        let scratch = ScratchDir::new("ledger-board-abandoned");
        let path = scratch.join("calls.jsonl");
        let first = Ledger::open(&path).expect("first handle");
        first.append(record()).expect("row");
        let window = millis(RESERVATION_STALE_AFTER);
        plant_claim(&path, "killed", 6, expired_stamp());
        let second = Ledger::open(&path).expect("second handle");
        assert!(
            matches!(
                second.reserve(crate::Credits::new(5), crate::Credits::new(10)),
                Err(Error::BudgetRefused { .. })
            ),
            "1 spent and 6 abandoned leave no room for 5 in 10"
        );
        assert!(board_is_empty(&path), "the expired record is dropped");
        assert_eq!(verify(&path).expect("the new row verifies"), 2);
        let abandoned = last_row(&path);
        assert_eq!(abandoned.status, "error:ownserp.abandoned");
        assert_eq!(abandoned.tool, "abandoned");
        assert_eq!(abandoned.credits_actual, Some(6));
        let totals = first.totals().expect("totals");
        assert_eq!(
            (totals.calls, totals.credits),
            (1, 7),
            "the abandoned row adds its credits but is not a call"
        );
        let held = second
            .reserve(crate::Credits::new(3), crate::Credits::new(10))
            .expect("3 still fits");
        assert_eq!(verify(&path).expect("no second abandoned row"), 2);
        drop(held);
        assert!(wait_until(Duration::from_secs(5), || board_is_empty(&path)));
        plant_claim(
            &path,
            "future",
            3,
            unix_millis().saturating_add(window.saturating_add(1_000)),
        );
        assert!(
            matches!(
                first.reserve(crate::Credits::new(1), crate::Credits::new(10)),
                Err(Error::BudgetRefused { .. })
            ),
            "a record stamped past the window ahead of the clock is counted as abandoned too"
        );
        assert_eq!(verify(&path).expect("chain verifies"), 3);
        drop((first, second));
    }

    #[test]
    fn an_expired_claim_counts_once_on_the_call_that_records_it() {
        let scratch = ScratchDir::new("ledger-board-abandoned-boundary");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("one recorded credit");
        plant_claim(&path, "killed", 6, expired_stamp());
        let held = ledger
            .reserve(crate::Credits::new(3), crate::Credits::new(10))
            .expect("1 recorded and 6 abandoned leave exactly 3 of 10");
        assert_eq!(verify(&path).expect("chain verifies"), 2);
        assert!(
            matches!(
                ledger.reserve(crate::Credits::new(1), crate::Credits::new(10)),
                Err(Error::BudgetRefused { .. })
            ),
            "the budget is full"
        );
        drop(held);
        drop(ledger);
    }

    #[test]
    fn a_claim_an_older_build_wrote_is_read_and_rewritten_in_the_current_form() {
        let older = "{\"v\":1,\"owner\":\"older\",\"credits\":3,\"ts_unix_ms\":5}\n";
        let claims = super::parse(older).expect("the claim an older build wrote");
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].budget, None);
        assert!(claims[0].callers.is_empty());
        let rewritten = serde_json::to_string(&claims[0]).expect("claim");
        assert_eq!(
            format!("{rewritten}\n"),
            older,
            "an older claim is written back unchanged"
        );
        let newer = format!(
            "{{\"v\":{},\"owner\":\"next\",\"credits\":1,\"ts_unix_ms\":1}}\n",
            super::CLAIM_FORMAT + 1
        );
        assert!(matches!(
            super::parse(&newer),
            Err(super::BoardFault::Newer(2))
        ));
    }

    #[test]
    fn a_damaged_reservation_file_fails_closed_until_it_is_removed() {
        let scratch = ScratchDir::new("ledger-board-damaged");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        std::fs::write(board_path(&path), b"{not a record}\n").expect("damage");
        let message = ledger
            .reserve(crate::Credits::new(1), crate::Credits::new(100))
            .expect_err("a damaged file must refuse")
            .to_string();
        assert!(
            message.contains("calls.reservations.jsonl is damaged"),
            "{message}"
        );
        assert!(!ledger.healthy(), "readiness must show the fault");
        std::fs::remove_file(board_path(&path)).expect("remove");
        assert!(ledger.recover_if_unhealthy(), "a removed file heals");
        assert!(ledger.healthy());
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_ok()
        );
        drop(ledger);
    }

    #[test]
    fn a_truncated_reservation_file_fails_closed_until_it_is_repaired() {
        let scratch = ScratchDir::new("ledger-board-truncated");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        plant_claim(&path, "elsewhere", 2, unix_millis());
        let whole = std::fs::read(board_path(&path)).expect("read");
        let cut = whole.get(..whole.len().saturating_sub(1)).expect("cut");
        std::fs::write(board_path(&path), cut).expect("truncate");
        let message = ledger
            .reserve(crate::Credits::new(1), crate::Credits::new(100))
            .expect_err("a truncated file must refuse")
            .to_string();
        assert!(message.contains("partial line"), "{message}");
        std::fs::write(board_path(&path), &whole).expect("repair");
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_ok(),
            "the next reservation heals once the file is whole"
        );
        assert!(ledger.healthy());
        drop(ledger);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_reservation_file_is_refused() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-board-link");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let target = scratch.join("target");
        std::fs::write(&target, b"").expect("target");
        symlink(&target, board_path(&path)).expect("link");
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_err(),
            "a link must be refused"
        );
        assert_eq!(std::fs::read(&target).expect("read"), b"");
        drop(ledger);
    }

    #[test]
    fn rotate_keeps_every_record_and_live_holds_stay() {
        let scratch = ScratchDir::new("ledger-board-rotate");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        plant_claim(&path, "elsewhere", 4, unix_millis());
        let held = ledger
            .reserve(crate::Credits::new(2), crate::Credits::new(100))
            .expect("reservation");
        assert_eq!(claims_on_disk(&path).len(), 2);
        rotate(&path).expect("rotate");
        assert_eq!(claims_on_disk(&path).len(), 2, "rotate keeps every record");
        ledger.append(record()).expect("row in the new chain");
        let mut credits: Vec<u64> = claims_on_disk(&path)
            .iter()
            .map(|claim| claim.credits)
            .collect();
        credits.sort_unstable();
        assert_eq!(credits, vec![2, 4], "live holds stay counted");
        drop(held);
        drop(ledger);
        assert_eq!(verify(&path).expect("chain verifies"), 1);
    }

    fn spend_until_refused(ledger: &Ledger, worker: usize, budget: u64, admitted: &AtomicU64) {
        let mut refusals = 0u32;
        for round in 0..60usize {
            match ledger.reserve(crate::Credits::new(2), crate::Credits::new(budget)) {
                Ok(held) if (worker + round).is_multiple_of(4) => drop(held),
                Ok(held) => {
                    admitted.fetch_add(2, Ordering::SeqCst);
                    ledger
                        .append_reserved(record_cost(2), Some(held))
                        .expect("append");
                }
                Err(Error::BudgetRefused { .. }) => {
                    refusals = refusals.saturating_add(1);
                    if refusals >= 8 {
                        break;
                    }
                }
                Err(Error::LedgerBusy(_)) => {}
                Err(error) => panic!("reserve: {error}"),
            }
        }
    }

    #[test]
    fn concurrent_handles_never_pass_the_budget() {
        let scratch = ScratchDir::new("ledger-board-stress");
        let path = scratch.join("calls.jsonl");
        let budget = 41u64;
        let admitted = Arc::new(AtomicU64::new(0));
        let handles: Vec<Ledger> = (0..6)
            .map(|_| Ledger::open(&path).expect("handle"))
            .collect();
        let workers: Vec<_> = handles
            .iter()
            .flat_map(|ledger| [ledger.clone(), ledger.clone()])
            .enumerate()
            .map(|(worker, ledger)| {
                let admitted = Arc::clone(&admitted);
                std::thread::spawn(move || spend_until_refused(&ledger, worker, budget, &admitted))
            })
            .collect();
        for worker in workers {
            worker.join().expect("join");
        }
        let spent = handles
            .first()
            .expect("handle")
            .totals()
            .expect("totals")
            .credits;
        assert_eq!(spent, admitted.load(Ordering::SeqCst));
        assert!(
            spent <= budget,
            "{spent} credits passed the budget of {budget}"
        );
        assert!(spent > 0, "some calls must be admitted");
        drop(handles);
        assert!(
            wait_until(Duration::from_secs(5), || board_is_empty(&path)),
            "every record is voided at the end"
        );
        assert_eq!(verify(&path).expect("chain verifies"), spent / 2);
    }
}
