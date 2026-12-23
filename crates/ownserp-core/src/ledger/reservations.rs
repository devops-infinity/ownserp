use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result, io, json};
use crate::file_safety::open_read_no_follow;
use crate::utc::millis;

use super::Settles;
use super::callers::Held;
use super::file::{
    create_private, file_label, hard_link, keep_aside, remove_if_present, sync_parent_dir,
};
use super::maintenance::aside_path;

pub(super) const RESERVATION_STALE_AFTER: Duration = Duration::from_secs(600);
pub(super) const BOOK_AFTER: Duration = Duration::from_secs(120);
const REFRESH_AFTER: Duration = Duration::from_secs(60);
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const FILE_SUFFIX: &str = ".reservations.jsonl";
const TEMP_SUFFIX: &str = ".tmp";
const CLAIM_FORMAT: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Claim {
    v: u64,
    pub(super) owner: String,
    pub(super) credits: u64,
    pub(super) ts_unix_ms: u64,
    // Part of the claim format: another build may write it, and it goes back to the file as read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    budget: Option<u64>,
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
        self.callers.clone_from(&share.callers);
        self
    }

    fn shows(&self, share: &Share) -> bool {
        self.credits == share.credits && self.callers == share.callers
    }

    /// This claim without the calls whose rows stand in the chain already: its process died between the two writes.
    pub(super) fn without_settled(mut self, settled: &SettledClaims) -> Self {
        let Some(found) = settled
            .by_owner
            .get(&self.owner)
            .filter(|found| found.claimed_at_ms == self.ts_unix_ms)
        else {
            return self;
        };
        self.credits = self.credits.saturating_sub(found.share.credits);
        for (caller, settled) in &found.share.callers {
            if let Some(held) = self.callers.get_mut(caller) {
                *held = held.minus(*settled);
            }
        }
        self.callers.retain(|_, held| !held.is_empty());
        self
    }

    pub(super) fn ledger_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(format!("claim\u{1f}{}\u{1f}{}", self.owner, self.ts_unix_ms).as_bytes());
        hex::encode(hasher.finalize())
    }

    pub(super) fn is_recorded_in(&self, recorded_claim_ids: &[String]) -> bool {
        let id = self.ledger_id();
        recorded_claim_ids.contains(&id)
    }
}

/// What the rows of each process took out of the claim that it had on disk last.
#[derive(Clone, Debug, Default)]
pub(super) struct SettledClaims {
    by_owner: BTreeMap<String, SettledClaim>,
}

#[derive(Clone, Debug, Default)]
struct SettledClaim {
    claimed_at_ms: u64,
    share: Share,
}

impl SettledClaims {
    pub(super) fn note(&mut self, settles: &Settles, caller: Option<&str>) {
        let known = self.by_owner.entry(settles.owner.clone()).or_default();
        if settles.claimed_at_ms < known.claimed_at_ms {
            return;
        }
        if settles.claimed_at_ms > known.claimed_at_ms {
            *known = SettledClaim {
                claimed_at_ms: settles.claimed_at_ms,
                share: Share::default(),
            };
        }
        known.share.credits = known.share.credits.saturating_add(settles.credits);
        if let Some(caller) = caller {
            let held = known.share.callers.entry(caller.to_owned()).or_default();
            *held = held.plus(Held::one_call(settles.credits));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Share {
    pub(super) credits: u64,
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
    pub(super) book_after: Duration,
}

impl Timing {
    pub(super) const STANDARD: Self = Self {
        refresh_after: REFRESH_AFTER,
        stale_after: RESERVATION_STALE_AFTER,
        book_after: BOOK_AFTER,
    };
}

#[derive(Debug)]
pub(super) struct Board {
    claims: Vec<Claim>,
    now_ms: Option<u64>,
    timing: Timing,
    damage: Option<String>,
}

#[derive(Debug)]
pub(super) enum BoardFault {
    Newer(u64),
    Unreadable(Error),
}

#[derive(Debug, Default)]
struct ParsedClaims {
    claims: Vec<Claim>,
    damage: Option<String>,
}

impl ParsedClaims {
    fn damaged(damage: impl Into<String>) -> Self {
        Self {
            claims: Vec::new(),
            damage: Some(damage.into()),
        }
    }
}

impl BoardFault {
    pub(super) fn into_error(self, path: &Path) -> Error {
        match self {
            Self::Newer(version) => Error::Ledger(format!(
                "{} was written by a newer ownserp build (claim format {version}), so this build cannot count the credits it holds; run the newest ownserp build on this ledger",
                file_label(path)
            )),
            Self::Unreadable(error) => error,
        }
    }

    pub(super) fn reason(&self) -> String {
        match self {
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
        let ParsedClaims { claims, damage } = read_claims(path)?;
        Ok(Self {
            claims,
            now_ms,
            timing,
            damage,
        })
    }

    pub(super) fn damage(&self) -> Option<&str> {
        self.damage.as_deref()
    }

    pub(super) fn recorded_claims(&self, recorded_claim_ids: &[String]) -> Vec<Claim> {
        self.claims
            .iter()
            .filter(|claim| claim.is_recorded_in(recorded_claim_ids))
            .cloned()
            .collect()
    }

    pub(super) fn others(
        &self,
        owner: &str,
        recorded_claim_ids: &[String],
        settled: &SettledClaims,
    ) -> ClaimSummary {
        let others: Vec<Claim> = self
            .claims
            .iter()
            .filter(|claim| claim.owner != owner && !claim.is_recorded_in(recorded_claim_ids))
            .map(|claim| claim.clone().without_settled(settled))
            .collect();
        self.summarize(others.iter())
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

    /// Writes the owner's share; another process's claim leaves only once the chain holds its credits.
    pub(super) fn publish(
        &self,
        path: &Path,
        owner: &str,
        share: &Share,
        recorded_claim_ids: &[String],
    ) -> Result<u64> {
        if !self.needs_write(owner, share, recorded_claim_ids) {
            return Ok(self.claimed_at(owner));
        }
        let others = self
            .claims
            .iter()
            .filter(|claim| claim.owner != owner && self.is_kept(claim, recorded_claim_ids));
        self.write_with(path, owner, share, others)
    }

    fn claimed_at(&self, owner: &str) -> u64 {
        self.claims
            .iter()
            .find(|claim| claim.owner == owner)
            .map_or(0, |claim| claim.ts_unix_ms)
    }

    pub(super) fn refresh(&self, path: &Path, owner: &str, share: &Share) -> Result<u64> {
        let others = self.claims.iter().filter(|claim| claim.owner != owner);
        self.write_with(path, owner, share, others)
    }

    fn write_with<'a>(
        &self,
        path: &Path,
        owner: &str,
        share: &Share,
        others: impl Iterator<Item = &'a Claim>,
    ) -> Result<u64> {
        let mut next: Vec<Claim> = others.cloned().collect();
        let mut claimed_at_ms = 0;
        if share.holds() {
            // Two writes within one millisecond still get two times, because a row names the claim by its time.
            claimed_at_ms = self
                .now_ms
                .unwrap_or(0)
                .max(self.claimed_at(owner).saturating_add(1));
            next.push(Claim::new(owner.to_owned(), share.credits, claimed_at_ms).holding(share));
        }
        if let Some(damage) = &self.damage {
            move_aside(path, damage)?;
        }
        write(path, &next).map(|()| claimed_at_ms)
    }

    fn is_kept(&self, claim: &Claim, recorded_claim_ids: &[String]) -> bool {
        !claim.is_recorded_in(recorded_claim_ids) && (claim.credits > 0 || self.is_live(claim))
    }

    fn needs_write(&self, owner: &str, share: &Share, recorded_claim_ids: &[String]) -> bool {
        let has_leaver = self
            .claims
            .iter()
            .any(|claim| claim.owner != owner && !self.is_kept(claim, recorded_claim_ids));
        if has_leaver || self.damage.is_some() {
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

fn read_claims(path: &Path) -> std::result::Result<ParsedClaims, BoardFault> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.file_type().is_symlink() || !found.is_file() => {
            return Ok(ParsedClaims::damaged("it is not a regular file"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ParsedClaims::default());
        }
        Err(source) => {
            return Err(BoardFault::Unreadable(Error::Io {
                context: "reading the reservation file",
                source,
            }));
        }
    }
    let file = match open_read_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ParsedClaims::default());
        }
        Err(source) => {
            return Err(BoardFault::Unreadable(Error::Io {
                context: "opening the reservation file",
                source,
            }));
        }
    };
    let bytes = crate::fs_read::read_capped(file, MAX_FILE_BYTES)
        .map_err(|source| BoardFault::Unreadable(io("reading the reservation file")(source)))?;
    bytes.map_or_else(
        || {
            Ok(ParsedClaims::damaged(format!(
                "it passes the {MAX_FILE_BYTES} byte cap"
            )))
        },
        |bytes| parse(&String::from_utf8_lossy(&bytes)),
    )
}

fn newer_version(line: &str) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()?
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .filter(|version| *version > CLAIM_FORMAT)
}

fn parse(text: &str) -> std::result::Result<ParsedClaims, BoardFault> {
    let mut found = ParsedClaims::default();
    for (index, line) in text.lines().enumerate() {
        let line_number = index.saturating_add(1);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(version) = newer_version(line) {
            return Err(BoardFault::Newer(version));
        }
        let damage = match serde_json::from_str::<Claim>(line) {
            Err(error) => format!("line {line_number} is not a reservation record: {error}"),
            Ok(claim) if claim.owner.is_empty() => format!("line {line_number} lacks its owner"),
            Ok(claim) => match found
                .claims
                .iter_mut()
                .find(|held| held.owner == claim.owner)
            {
                None => {
                    found.claims.push(claim);
                    continue;
                }
                Some(held) => {
                    if claim.ts_unix_ms > held.ts_unix_ms {
                        *held = claim;
                    }
                    format!("line {line_number} repeats an owner")
                }
            },
        };
        found.damage.get_or_insert(damage);
    }
    Ok(found)
}

fn move_aside(path: &Path, damage: &str) -> Result<()> {
    let ledger = path.with_file_name(
        file_label(path)
            .strip_suffix(FILE_SUFFIX)
            .map_or_else(|| file_label(path), |stem| format!("{stem}.jsonl")),
    );
    let aside = aside_path(&ledger, "reservations-damaged");
    let is_regular_file = std::fs::symlink_metadata(path)
        .map_err(io("reading the reservation file"))?
        .is_file();
    if is_regular_file {
        let file = open_read_no_follow(path).map_err(io("opening the reservation file"))?;
        keep_aside(&file, path, &aside, hard_link)?;
    } else {
        std::fs::rename(path, &aside).map_err(io("moving the reservation file aside"))?;
    }
    tracing::warn!(
        kept = %file_label(&aside),
        damage,
        "the reservation file was damaged, so it was moved aside and every claim that could be read was written to a new one; a running process whose claim was lost writes it again within 60 seconds"
    );
    if let Some(ledger_dir) = path.parent() {
        crate::work_states::note_moved_file(
            ledger_dir,
            &file_label(path),
            &file_label(&aside),
            "every claim that could be read is in a new file, and a running process writes a lost claim again within 60 seconds",
        );
    }
    Ok(())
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
        SHORT, assert_the_heartbeat_exits_with_the_last_handle, claims_on_disk, counted_by,
        expired_stamp, open_booking, open_pair, open_timed, plant_claim, record, record_cost,
        wait_until, write_board,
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
            .reserve(crate::Credits::new(6))
            .expect("first reservation");
        let stamped = stamp_of(&path, 6).expect("the record is written");
        std::thread::sleep(SHORT.stale_after.saturating_add(Duration::from_millis(300)));
        let refreshed = stamp_of(&path, 6).expect("the record is still there");
        assert!(
            refreshed > stamped,
            "the heartbeat must move the stamp forward: {stamped} then {refreshed}"
        );
        assert_eq!(
            counted_by(&second),
            6,
            "a call held past the stale window must still count"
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
        let held = ledger.reserve(crate::Credits::new(2)).expect("reservation");
        assert!(running());
        drop(held);
        assert!(
            wait_until(Duration::from_secs(1), || !running()),
            "the heartbeat must exit once the reservation settles"
        );
        let again = ledger
            .reserve(crate::Credits::new(2))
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
            "an unreadable clock counts the claim as held"
        );
        let read =
            Board::read(&board_path(&path), Some(unix_millis()), Timing::STANDARD).expect("board");
        assert_eq!(
            read.expired("").len(),
            1,
            "a readable clock sees it expired"
        );
    }

    fn moved_aside(folder: &ScratchDir) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(folder.path())
            .expect("folder")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| {
                path.to_string_lossy()
                    .ends_with("-reservations-damaged.jsonl")
            })
            .collect()
    }

    #[test]
    fn the_heartbeat_moves_a_damaged_file_aside_and_writes_its_claim_again() {
        let scratch = ScratchDir::new("ledger-board-heartbeat-damaged");
        let path = scratch.join("calls.jsonl");
        let ledger = open_timed(&path, SHORT);
        let held = ledger.reserve(crate::Credits::new(4)).expect("reservation");
        let damaged = scratch.join("damaged");
        std::fs::write(&damaged, b"{not a record}\n").expect("damage");
        std::fs::rename(&damaged, board_path(&path)).expect("swap in the damage");
        assert!(
            wait_until(Duration::from_secs(2), || !moved_aside(&scratch).is_empty()),
            "the next beat moves the damaged file aside"
        );
        assert!(wait_until(Duration::from_secs(2), || stamp_of(&path, 4).is_some()));
        assert!(ledger.healthy());
        drop(held);
        drop(ledger);
    }

    #[test]
    fn a_reservation_held_in_one_process_counts_in_another_until_it_settles() {
        let scratch = ScratchDir::new("ledger-board-shared");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        let held = first
            .reserve(crate::Credits::new(6))
            .expect("first reservation");
        assert_eq!(counted_by(&second), 6);
        held.disarm();
        assert!(
            wait_until(Duration::from_secs(5), || board_is_empty(&path)),
            "a settled reservation must leave the file"
        );
        let second_held = second
            .reserve(crate::Credits::new(6))
            .expect("a new hold once the first is settled");
        second
            .append_reserved(record_cost(6), Some(second_held))
            .expect("append");
        assert!(
            board_is_empty(&path),
            "the write and the void share one lock"
        );
        assert_eq!(counted_by(&first), 6);
        drop((first, second));
    }

    #[test]
    fn dropping_a_reservation_voids_its_record() {
        let scratch = ScratchDir::new("ledger-board-drop");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger.reserve(crate::Credits::new(3)).expect("reservation");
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
        drop(ledger.reserve(crate::Credits::new(6)).expect("reservation"));
        assert_eq!(
            counted_by(&ledger),
            9,
            "a live record from another process must count"
        );
        assert!(
            claims_on_disk(&path).iter().any(|claim| claim.credits == 9),
            "a live record stays"
        );
        drop(ledger);
    }

    fn last_row(path: &Path) -> LedgerRow {
        let text = std::fs::read_to_string(path).expect("read the ledger");
        serde_json::from_str(text.lines().last().expect("a row")).expect("row")
    }

    #[test]
    fn a_kill_between_the_row_and_the_claim_counts_the_call_once() {
        let scratch = ScratchDir::new("ledger-board-killed-between");
        let path = scratch.join("calls.jsonl");
        let first = Ledger::open(&path).expect("ledger");
        let settled = first.reserve(crate::Credits::new(2)).expect("a call");
        let running = first.reserve(crate::Credits::new(3)).expect("another call");
        let before = std::fs::read_to_string(board_path(&path)).expect("board");
        first
            .append_reserved(record_cost(2), Some(settled))
            .expect("its row");
        // This is what a kill right after the row leaves: the claim still holds both calls.
        write_board(&path, &before);
        let soon_stale = Timing {
            stale_after: Duration::from_millis(50),
            book_after: Duration::ZERO,
            ..Timing::STANDARD
        };
        let second = open_timed(&path, soon_stale);
        assert_eq!(counted_by(&second), 5, "2 in the row and 3 still held");
        std::thread::sleep(Duration::from_millis(80));
        drop(second.reserve(crate::Credits::new(1)).expect("reservation"));
        assert_eq!(counted_by(&second), 5, "2 in the row and 3 abandoned");
        let text = std::fs::read_to_string(&path).expect("ledger");
        let rows: Vec<LedgerRow> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("row"))
            .collect();
        assert_eq!(rows.len(), 2, "{text}");
        assert_eq!(
            rows[0].settles.as_ref().map(|settles| settles.credits),
            Some(2)
        );
        assert_eq!(
            (rows[1].tool.as_str(), rows[1].credits_actual),
            ("abandoned", Some(3))
        );
        assert_eq!(verify(&path).expect("the chain verifies"), 2);
        drop(running);
        drop((first, second));
    }

    #[test]
    fn an_expired_claim_becomes_an_abandoned_row_and_still_counts() {
        let scratch = ScratchDir::new("ledger-board-abandoned");
        let path = scratch.join("calls.jsonl");
        let first = open_booking(&path);
        first.append(record()).expect("row");
        let window = millis(RESERVATION_STALE_AFTER);
        plant_claim(&path, "killed", 6, expired_stamp());
        let second = open_booking(&path);
        drop(second.reserve(crate::Credits::new(5)).expect("reservation"));
        assert_eq!(counted_by(&second), 7, "1 spent and 6 abandoned");
        assert!(second.flush().is_ok(), "the settled hold leaves the file");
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
            .reserve(crate::Credits::new(3))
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
        drop(first.reserve(crate::Credits::new(1)).expect("reservation"));
        assert_eq!(
            counted_by(&first),
            10,
            "a record stamped past the window ahead of the clock is counted as abandoned too"
        );
        assert_eq!(verify(&path).expect("chain verifies"), 3);
        drop((first, second));
    }

    #[test]
    fn an_expired_claim_counts_once_on_the_call_that_records_it() {
        let scratch = ScratchDir::new("ledger-board-abandoned-boundary");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        ledger.append(record()).expect("one recorded credit");
        plant_claim(&path, "killed", 6, expired_stamp());
        let held = ledger.reserve(crate::Credits::new(3)).expect("reservation");
        assert_eq!(verify(&path).expect("chain verifies"), 2);
        assert_eq!(counted_by(&ledger), 10);
        drop(held);
        drop(ledger);
    }

    #[test]
    fn a_claim_an_older_build_wrote_is_read_and_rewritten_in_the_current_form() {
        let older = "{\"v\":1,\"owner\":\"older\",\"credits\":3,\"ts_unix_ms\":5}\n";
        let claims = super::parse(older)
            .expect("the claim an older build wrote")
            .claims;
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
    fn a_bad_line_is_moved_aside_and_the_good_claims_still_count() {
        let scratch = ScratchDir::new("ledger-board-damaged");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        plant_claim(&path, "elsewhere", 6, unix_millis());
        let whole = std::fs::read_to_string(board_path(&path)).expect("read");
        let repeated = "{\"owner\":\"elsewhere\",\"credits\":1,\"ts_unix_ms\":1}";
        let damaged = format!(
            "{{not a record}}\n{}\n{repeated}\n{{\"owner\":",
            whole.trim_end()
        );
        std::fs::write(board_path(&path), &damaged).expect("damage");
        let view = ledger
            .budget_view(Some(10))
            .expect("a read counts what it can");
        assert_eq!(view.held_elsewhere, 6);
        drop(
            ledger
                .reserve(crate::Credits::new(4))
                .expect("paid calls go on"),
        );
        assert!(ledger.healthy());
        let moved_files = moved_aside(&scratch);
        assert_eq!(moved_files.len(), 1, "{moved_files:?}");
        assert_eq!(
            std::fs::read_to_string(&moved_files[0]).expect("kept"),
            damaged
        );
        let claims = claims_on_disk(&path);
        assert!(claims.iter().any(|claim| claim.credits == 6), "{claims:?}");
        drop(ledger);
    }

    #[test]
    fn a_claim_of_a_newer_build_fails_the_hold_and_leaves_the_file() {
        let scratch = ScratchDir::new("ledger-board-newer");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let text = "{broken}\n{\"v\":9,\"owner\":\"next\",\"lane\":\"x\"}\n";
        std::fs::write(board_path(&path), text).expect("write");
        let refused = ledger.reserve(crate::Credits::new(1));
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(
            std::fs::read_to_string(board_path(&path)).expect("read"),
            text
        );
        assert!(moved_aside(&scratch).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_reservation_file_is_moved_aside_and_never_followed() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-board-link");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let target = scratch.join("target");
        std::fs::write(&target, b"").expect("target");
        symlink(&target, board_path(&path)).expect("link");
        let held = ledger
            .reserve(crate::Credits::new(1))
            .expect("paid calls go on");
        assert_eq!(std::fs::read(&target).expect("read"), b"");
        assert_eq!(claims_on_disk(&path).len(), 1);
        assert_eq!(moved_aside(&scratch).len(), 1);
        drop(held);
        drop(ledger);
    }

    #[test]
    fn a_claim_that_only_looks_expired_is_booked_after_its_owner_had_time_to_renew_it() {
        let scratch = ScratchDir::new("ledger-board-woken");
        let path = scratch.join("calls.jsonl");
        let owner = Ledger::open(&path).expect("the owner");
        let watcher = open_timed(
            &path,
            Timing {
                book_after: Duration::from_millis(400),
                ..Timing::STANDARD
            },
        );
        let held = owner.reserve(crate::Credits::new(6)).expect("a live call");
        let mut asleep = claims_on_disk(&path);
        asleep[0].ts_unix_ms = expired_stamp();
        let line = format!("{}\n", serde_json::to_string(&asleep[0]).expect("claim"));
        write_board(&path, &line);
        drop(watcher.reserve(crate::Credits::new(1)).expect("reserve"));
        let view = watcher.budget_view(Some(100)).expect("view");
        assert_eq!(
            (view.abandoned, view.expired_elsewhere),
            (0, 6),
            "counted once"
        );
        owner
            .append_reserved(record_cost(6), Some(held))
            .expect("the call ends");
        std::thread::sleep(Duration::from_millis(500));
        drop(watcher.reserve(crate::Credits::new(1)).expect("reserve"));
        assert_eq!(watcher.totals().expect("totals").credits, 6, "never twice");
        plant_claim(&path, "killed", 4, expired_stamp());
        for expected in [6, 10] {
            drop(watcher.reserve(crate::Credits::new(1)).expect("reserve"));
            assert_eq!(watcher.totals().expect("totals").credits, expected);
            std::thread::sleep(Duration::from_millis(500));
        }
        drop((owner, watcher));
    }

    #[test]
    fn rotate_keeps_every_record_and_live_holds_stay() {
        let scratch = ScratchDir::new("ledger-board-rotate");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        plant_claim(&path, "elsewhere", 4, unix_millis());
        let held = ledger.reserve(crate::Credits::new(2)).expect("reservation");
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

    fn spend_or_drop(ledger: &Ledger, worker: usize, spent: &AtomicU64) {
        for round in 0..20usize {
            match ledger.reserve(crate::Credits::new(2)) {
                Ok(held) if (worker + round).is_multiple_of(4) => drop(held),
                Ok(held) => {
                    spent.fetch_add(2, Ordering::SeqCst);
                    ledger
                        .append_reserved(record_cost(2), Some(held))
                        .expect("append");
                }
                Err(Error::LedgerBusy(_)) => {}
                Err(error) => panic!("reserve: {error}"),
            }
        }
    }

    #[test]
    fn concurrent_handles_count_every_credit_once_and_leave_no_hold() {
        let scratch = ScratchDir::new("ledger-board-stress");
        let path = scratch.join("calls.jsonl");
        let expected = Arc::new(AtomicU64::new(0));
        let handles: Vec<Ledger> = (0..6)
            .map(|_| Ledger::open(&path).expect("handle"))
            .collect();
        let workers: Vec<_> = handles
            .iter()
            .flat_map(|ledger| [ledger.clone(), ledger.clone()])
            .enumerate()
            .map(|(worker, ledger)| {
                let expected = Arc::clone(&expected);
                std::thread::spawn(move || spend_or_drop(&ledger, worker, &expected))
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
        assert_eq!(spent, expected.load(Ordering::SeqCst));
        assert!(spent > 0, "some calls must be recorded");
        drop(handles);
        assert!(
            wait_until(Duration::from_secs(5), || board_is_empty(&path)),
            "every record is voided at the end"
        );
        assert_eq!(verify(&path).expect("chain verifies"), spent / 2);
    }
}
