pub(crate) mod callers;
mod chain;
mod convert;
mod file;
mod heal;
mod inner;
mod maintenance;
mod reservations;
mod rollover;
#[cfg(test)]
pub(crate) mod testing;

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::credits::Credits;
use crate::error::{Error, Result};
use crate::utc::unix_now;

pub(crate) use callers::{ChainUse, DayUse};

use chain::{Cursor, load_chain, settle_tail};
use file::{FileId, Gate, file_identity, lock_down_file, prepare_dir, sync_parent_dir};
pub use heal::damaged_ledgers;
use inner::{ABANDONED_TOOL, Inner, Queued, ROWS_LOST_TOOL};
pub use maintenance::{
    clear_reservations, removable_files, remove, reservation_files, rotate, rotate_damaged, verify,
};
use reservations::{ClaimSummary, Timing};

pub(crate) const RUN_ONCE_STORE_FILE: &str = "run-once.jsonl";
pub(crate) const RUN_ONCE_TEMP_FILE: &str = "run-once.jsonl.tmp";
pub(crate) const RUN_ONCE_LOCK_FILE: &str = "run-once.lock";
pub(crate) const RUN_ONCE_DIR: &str = "run-once";
pub(crate) const WORK_STATES_DIR: &str = "work-states";
const LOCK_WAIT_LIMIT: Duration = Duration::from_secs(5);
pub(crate) const RECOVERY_INTERVAL: Duration = Duration::from_secs(2);
const LEDGER_FILE: &str = "calls.jsonl";
const ARGS_KEY_FILE: &str = "args.key";
pub(crate) const ARGS_KEY_LOCK_FILE: &str = "args.key.lock";

/// Ledger totals for one tool.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolTotals {
    /// Calls recorded for the tool.
    pub calls: u64,
    pub(crate) credits: u64,
    pub(crate) tokens: u64,
    pub(crate) cache_hits: u64,
}

/// Ledger totals across every recorded call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Totals {
    /// Calls recorded.
    pub calls: u64,
    #[serde(default)]
    pub(crate) errors: u64,
    /// Credits spent.
    pub credits: u64,
    pub(crate) tokens: u64,
    pub(crate) tokens_saved: u64,
    /// Calls answered from the response cache.
    pub cache_hits: u64,
    /// Totals for each tool, keyed by tool name.
    pub per_tool: BTreeMap<String, ToolTotals>,
}

/// One finished tool call, before it is written as a ledger row.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct CallRecord {
    /// Tool that made the call.
    pub tool: String,
    /// Serper endpoint the call reached.
    pub endpoint: String,
    /// Keyed hash of the call arguments, which keeps the arguments themselves out of the ledger.
    pub args_hash: String,
    /// Credits the call was expected to cost before it ran.
    pub credits_estimated: u32,
    /// Credits charged for the call when known, from Serper or set by ownserp; when None the estimate counts.
    pub credits_actual: Option<u32>,
    /// Price multiplier recorded with the call; ownserp writes 1.
    pub batch_multiplier: u32,
    /// Time the call took, in milliseconds.
    pub duration_ms: u64,
    /// Outcome of the call: "ok", "cache", or "error:" followed by the error code.
    pub status: String,
    /// Size of the result, in bytes.
    pub response_bytes: u64,
    /// Estimated tokens in the result, at four bytes per token.
    pub tokens: u64,
    /// Estimated tokens that result shaping removed, at four bytes per token.
    pub tokens_saved: u64,
    /// Whether the result came from the response cache.
    pub cache_hit: bool,
    /// Name of the bearer token that made the call; None for stdio and for rows the ledger writes itself.
    pub caller: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum CallStatus {
    Ok,
    Cache,
    Error(&'static str),
}

impl CallStatus {
    pub(crate) fn of_error(error: &Error) -> Self {
        Self::Error(error.code())
    }

    pub(crate) fn is_error_text(stored: &str) -> bool {
        stored
            .strip_prefix("error:")
            .is_some_and(|code| code.starts_with("ownserp.") && code.len() > "ownserp.".len())
    }
}

impl fmt::Display for CallStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ok => formatter.write_str("ok"),
            Self::Cache => formatter.write_str("cache"),
            Self::Error(code) => write!(formatter, "error:{code}"),
        }
    }
}

impl From<CallStatus> for String {
    fn from(status: CallStatus) -> Self {
        status.to_string()
    }
}

/// One hash-chained row of the cost ledger, as stored in calls.jsonl.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerRow {
    /// Position of the row in the chain.
    pub seq: u64,
    pub(crate) ts_unix: u64,
    pub(crate) tool: String,
    pub(crate) endpoint: String,
    pub(crate) args_hash: String,
    pub(crate) credits_estimated: u32,
    pub(crate) credits_actual: Option<u32>,
    pub(crate) batch_multiplier: u32,
    pub(crate) duration_ms: u64,
    pub(crate) status: String,
    pub(crate) response_bytes: u64,
    pub(crate) tokens: u64,
    pub(crate) tokens_saved: u64,
    pub(crate) cache_hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) caller: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) carried_calls: u64,
    // No part of the hash, so a build that does not know it still verifies the chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) settles: Option<Settles>,
    pub(crate) v: u64,
    /// Hash of the previous row, which links this row into the chain.
    pub prev: String,
    pub(crate) hash: String,
}

/// The credits that a row takes out of the claim its process had on disk, so a process that was killed before it could
/// rewrite the claim never counts them twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Settles {
    pub(crate) owner: String,
    pub(crate) claimed_at_ms: u64,
    pub(crate) credits: u64,
}

const fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Health of the ledger file, as an inspection reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LedgerState {
    /// No ledger file exists yet.
    Absent,
    /// The hash chain verifies.
    Healthy,
    /// The final line is cut short and every complete row verifies.
    RepairableTail,
    /// A row fails the hash chain check.
    DamagedChain,
    /// A newer ownserp release wrote the file, so this binary cannot read it.
    NewerFormat,
    /// The file is not an ownserp ledger.
    Foreign,
    /// The path is a link, a directory, or a file this user cannot read and write.
    NotRegular,
    /// Another process held the ledger lock past the wait limit, or the file system refused the lock.
    Busy,
}

impl LedgerState {
    /// Every state, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Absent,
        Self::Healthy,
        Self::RepairableTail,
        Self::DamagedChain,
        Self::NewerFormat,
        Self::Foreign,
        Self::NotRegular,
        Self::Busy,
    ];

    /// Name of the state in snake_case, as shown in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Healthy => "healthy",
            Self::RepairableTail => "repairable_tail",
            Self::DamagedChain => "damaged_chain",
            Self::NewerFormat => "newer_format",
            Self::Foreign => "foreign",
            Self::NotRegular => "not_regular",
            Self::Busy => "busy",
        }
    }

    /// Whether calls can still be recorded in this state.
    pub const fn is_usable(self) -> bool {
        matches!(
            self,
            Self::Absent | Self::Healthy | Self::RepairableTail | Self::DamagedChain
        )
    }

    /// What the operator should do about this state.
    pub const fn next_step(self) -> &'static str {
        match self {
            Self::Absent => "Nothing to do: the first recorded call creates the ledger.",
            Self::Healthy => "Nothing to do: the hash chain verifies.",
            Self::RepairableTail => {
                "Nothing to do by hand: the next `ownserp serve`, recorded call, or `ownserp audit rotate` trims the partial final line and keeps every complete row. Leave the file in place."
            }
            Self::DamagedChain => {
                "Nothing to do by hand: the next `ownserp serve` or recorded call moves the damaged file aside as calls-<unix seconds>-damaged.jsonl and starts a new chain that carries the credits of every row that can still be read. `ownserp audit rotate --archive-damaged` archives it now and starts the credit count at zero."
            }
            Self::NewerFormat => {
                "Upgrade ownserp to the release that wrote this ledger. Leave the file in place: this binary cannot read it and refuses to rotate it."
            }
            Self::Foreign => {
                "Move the file away, run `ownserp audit rotate --archive-damaged` to do that and start a new chain, or set --ledger-dir to an empty directory: ownserp never overwrites a file that is not its ledger."
            }
            Self::NotRegular => {
                "Make the ledger path a regular file this user can read and write: remove the link or directory there, fix its permissions, or set --ledger-dir to another directory."
            }
            Self::Busy => {
                "Wait and run this again: several ownserp servers and commands may share one ledger, and each holds the lock only while it reads or writes. If it stays busy, find the holder with `lsof` on the ledger file (Resource Monitor on Windows)."
            }
        }
    }
}

impl fmt::Display for LedgerState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Result of inspecting a ledger file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LedgerInspection {
    /// Health of the file.
    pub state: LedgerState,
    /// Number of rows the inspection counted.
    pub rows: u64,
    /// What the inspection found, in plain words.
    pub detail: String,
    /// What the operator should do next.
    pub next_step: String,
    /// Rows recorded for calls whose process stopped before they finished.
    pub abandoned_rows: u64,
    /// Credits held by the abandoned rows.
    pub abandoned_credits: u64,
}

impl LedgerInspection {
    fn report(state: LedgerState, rows: u64, detail: impl Into<String>) -> Self {
        Self {
            state,
            rows,
            detail: detail.into(),
            next_step: state.next_step().to_owned(),
            abandoned_rows: 0,
            abandoned_credits: 0,
        }
    }

    const fn with_abandoned(mut self, rows: u64, credits: u64) -> Self {
        self.abandoned_rows = rows;
        self.abandoned_credits = credits;
        self
    }

    /// Sentence about the abandoned rows and their credits, or None when there are none.
    pub fn abandoned_text(&self) -> Option<String> {
        (self.abandoned_rows > 0).then(|| {
            format!(
                "{} abandoned rows hold {} credits for calls whose process stopped before they finished; they count as spent until `ownserp audit rotate` starts a fresh chain",
                self.abandoned_rows, self.abandoned_credits
            )
        })
    }
}

/// Health of the reservation file that shares held credits between ownserp processes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReservationState {
    /// No reservation file exists, so no process holds credits.
    Absent,
    /// The file reads cleanly.
    Healthy {
        /// Claims held by running processes.
        live_claims: usize,
        /// Credits the live claims hold.
        live_credits: u64,
        /// Claims not renewed in time, waiting to be recorded as abandoned rows.
        expired_claims: usize,
        /// Seconds until the soonest live claim expires unless its process renews it.
        soonest_expiry_secs: Option<u64>,
    },
    /// A part cannot be read; the next paid call moves the file aside and keeps the claims that can be read.
    Repairable {
        /// What could not be read.
        reason: String,
        /// Path of the damaged file.
        path: PathBuf,
    },
    /// The file cannot be replaced.
    Damaged {
        /// Why the file could not be replaced.
        reason: String,
        /// Path of the damaged file.
        path: PathBuf,
    },
    /// A newer ownserp build wrote the file in a format this build cannot read.
    Newer {
        /// The claim format the newer build wrote.
        version: u64,
        /// Path of the file.
        path: PathBuf,
    },
}

impl ReservationState {
    /// Name of the state, as shown in reports.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Healthy { .. } => "healthy",
            Self::Repairable { .. } => "repairable",
            Self::Damaged { .. } => "damaged",
            Self::Newer { .. } => "newer",
        }
    }

    /// Whether paid calls can still reserve credits in this state.
    pub const fn is_usable(&self) -> bool {
        !matches!(self, Self::Damaged { .. } | Self::Newer { .. })
    }

    /// What the operator should do about this state.
    pub const fn next_step(&self) -> &'static str {
        match self {
            Self::Absent => "Nothing to do: no process holds a reservation.",
            Self::Healthy { .. } => {
                "Nothing to do: each live claim belongs to a running ownserp process, which renews it every 60 seconds. A claim not renewed for 600 seconds still counts, and a server that then sees it unrenewed for 120 seconds more records it as an abandoned row."
            }
            Self::Newer { .. } => {
                "Run the newest ownserp build on this ledger, because an older build cannot count the credits a newer build holds. Clear the file only when no newer build runs on this ledger."
            }
            Self::Repairable { .. } => {
                "Nothing to do by hand: the next paid call moves the damaged file aside as calls-<unix seconds>-reservations-damaged.jsonl and keeps every claim that can still be read, and each running process writes its own claim again within 60 seconds."
            }
            Self::Damaged { .. } => {
                "Run `ownserp audit clear-reservations --yes`: it deletes the file under the ledger lock, and each running process writes its claim again at its next heartbeat, within 60 seconds. Or stop the ownserp processes on this ledger and delete calls.reservations.jsonl by hand."
            }
        }
    }

    /// What the reservation file holds, in plain words.
    pub fn detail(&self) -> String {
        match self {
            Self::Absent => {
                "no reservation file; no process holds credits for a call in flight".to_owned()
            }
            Self::Healthy {
                live_claims,
                live_credits,
                expired_claims,
                soonest_expiry_secs,
            } => {
                let mut text = format!("{live_claims} live claims hold {live_credits} credits");
                if let Some(seconds) = soonest_expiry_secs {
                    text.push_str(&format!(
                        "; the soonest expires in {seconds} seconds unless its process renews it"
                    ));
                }
                if *expired_claims > 0 {
                    text.push_str(&format!(
                        "; {expired_claims} expired claims still count and wait to be recorded as abandoned rows"
                    ));
                }
                text
            }
            Self::Repairable { reason, path } | Self::Damaged { reason, path } => {
                format!("{} is damaged: {reason}", path.display())
            }
            Self::Newer { version, path } => format!(
                "{} was written by a newer ownserp build (claim format {version})",
                path.display()
            ),
        }
    }
}

/// Health of both the ledger chain and the reservation file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LedgerCheck {
    /// Inspection of the hash chain.
    pub chain: LedgerInspection,
    /// Health of the reservation file.
    pub reservations: ReservationState,
}

impl LedgerCheck {
    /// Whether both the chain and the reservation file allow calls to be recorded.
    pub const fn is_usable(&self) -> bool {
        self.chain.state.is_usable() && self.reservations.is_usable()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BudgetView {
    pub(crate) recorded: u64,
    pub(crate) abandoned: u64,
    pub(crate) unrecorded_marked: u64,
    pub(crate) held_here: u64,
    pub(crate) held_elsewhere: u64,
    pub(crate) expired_elsewhere: u64,
    pub(crate) soonest_expiry_secs: Option<u64>,
    pub(crate) budget: Option<u64>,
    pub(crate) remaining: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct Recorded {
    credits: u64,
    abandoned: u64,
    unrecorded_marked: u64,
}

impl Recorded {
    fn from_totals(credits: u64, totals: &Totals) -> Self {
        let tool_credits = |tool: &str| totals.per_tool.get(tool).map_or(0, |entry| entry.credits);
        Self {
            credits,
            abandoned: tool_credits(ABANDONED_TOOL),
            unrecorded_marked: tool_credits(ROWS_LOST_TOOL),
        }
    }
}

impl BudgetView {
    fn new(recorded: Recorded, held_here: u64, others: &ClaimSummary, budget: Option<u64>) -> Self {
        let mut view = Self {
            recorded: recorded.credits,
            abandoned: recorded.abandoned,
            unrecorded_marked: recorded.unrecorded_marked,
            held_here,
            held_elsewhere: others.live_credits,
            expired_elsewhere: others.expired_credits,
            soonest_expiry_secs: others.soonest_expiry_secs,
            budget,
            remaining: None,
        };
        view.remaining = budget.map(|limit| limit.saturating_sub(view.counted()));
        view
    }

    pub(crate) const fn counted(&self) -> u64 {
        self.recorded
            .saturating_add(self.expired_elsewhere)
            .saturating_add(self.held_here)
            .saturating_add(self.held_elsewhere)
    }
}

/// Append-only, hash-chained log of recorded tool calls, shared across processes; unknown, disabled, and unparsable calls write no row.
#[derive(Clone, Debug)]
pub struct Ledger {
    inner: Arc<Inner>,
}

struct Hold {
    inner: Arc<Inner>,
    credits: u32,
    caller: Option<String>,
    settled: AtomicBool,
}

impl Hold {
    fn release(&self) {
        if !self.settled.swap(true, Ordering::AcqRel) {
            self.inner
                .settle(self.credits, self.caller.as_deref(), true);
        }
    }

    fn release_in_lock(&self) {
        if !self.settled.swap(true, Ordering::AcqRel) {
            self.inner
                .settle(self.credits, self.caller.as_deref(), false);
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.release();
    }
}

/// Credits held for a call in flight; released when dropped.
#[derive(Clone)]
pub struct Reservation {
    hold: Arc<Hold>,
}

impl fmt::Debug for Reservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Reservation")
            .field("credits", &self.hold.credits)
            .field("caller", &self.hold.caller)
            .field("settled", &self.hold.settled.load(Ordering::Acquire))
            .finish()
    }
}

impl Reservation {
    /// The credits that this process's claim still holds for the call.
    fn unsettled_credits(&self) -> u64 {
        if self.hold.settled.load(Ordering::Acquire) {
            0
        } else {
            u64::from(self.hold.credits)
        }
    }

    #[cfg(test)]
    pub(crate) fn disarm(&self) {
        self.hold.release();
    }
}

/// Ledger row ready to write; if dropped unwritten, it waits in the write queue.
#[derive(Debug)]
pub struct PendingRow {
    ledger: Ledger,
    row: Option<(Queued, Option<Reservation>)>,
}

impl PendingRow {
    pub(crate) fn write(mut self) -> Result<LedgerRow> {
        match self.row.take() {
            Some((queued, reservation)) => self.ledger.write_row(queued, reservation),
            None => Err(Error::Ledger("no ledger row was written".into())),
        }
    }
}

impl Drop for PendingRow {
    fn drop(&mut self) {
        if let Some((queued, reservation)) = self.row.take() {
            tracing::warn!(
                tool = %queued.record.tool,
                "a ledger write was dropped before it ran; the row waits in the queue"
            );
            self.ledger.inner.enqueue(queued);
            self.ledger.inner.tell_waiting_rows();
            drop(reservation);
        }
    }
}

impl Ledger {
    /// Opens the ledger at the path, creating it when absent and trimming a partial final line.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open_within(path, LOCK_WAIT_LIMIT)
    }

    /// Opens the ledger for a server, which starts in any case: rows wait in memory until the file can be opened.
    pub(crate) fn open_or_wait(path: PathBuf) -> Self {
        Self::open(&path).unwrap_or_else(|error| {
            let ledger = Self::unopened(path);
            ledger.inner.mark_fault(&error);
            ledger
        })
    }

    /// A ledger without a file, for a server that does not know its ledger folder yet.
    pub(crate) fn without_folder() -> Self {
        let ledger = Self::unopened(PathBuf::new());
        ledger.inner.mark_fault(&Error::Ledger(
            "no ledger folder is known until the settings can be used".into(),
        ));
        ledger
    }

    fn unopened(path: PathBuf) -> Self {
        let (wait, timing) = (LOCK_WAIT_LIMIT, Timing::STANDARD);
        Self {
            inner: Inner::new(path, wait, timing, Cursor::genesis(), None),
        }
    }

    /// Takes over the rows that wait in another ledger, so a server that finds its folder late loses none.
    pub(crate) fn adopt_rows(&self, other: &Self) {
        for queued in other.inner.take_queued() {
            self.inner.enqueue(queued);
        }
        self.tell_waiting_rows();
    }

    /// Keeps on disk how many rows wait in the memory of this process.
    pub(crate) fn tell_waiting_rows(&self) {
        self.inner.tell_waiting_rows();
    }

    fn open_within(path: impl Into<PathBuf>, lock_wait: Duration) -> Result<Self> {
        Self::open_timed(path, lock_wait, Timing::STANDARD)
    }

    fn open_timed(path: impl Into<PathBuf>, lock_wait: Duration, timing: Timing) -> Result<Self> {
        let path = path.into();
        prepare_dir(&path)?;
        let deadline = Instant::now() + lock_wait;
        let (cursor, identity) = loop {
            let gate = Gate::open(&path, true, deadline)?;
            sync_parent_dir(&path);
            match read_whole_chain(&gate.file, &path) {
                Ok(read) => break read,
                Err(error @ Error::Ledger(_)) => {
                    if !heal::heal(&gate.file, &path)? {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
        };
        let inner = Inner::new(path, lock_wait, timing, cursor, identity);
        if let Err(error) = inner.read_board() {
            tracing::warn!(
                %error,
                "the reservation file could not be read at open; paid calls run without a shared claim until it can be"
            );
        }
        Ok(Self { inner })
    }

    /// Reports the health of the ledger file without changing it.
    pub fn inspect(path: &Path) -> LedgerInspection {
        maintenance::inspect_within(path, LOCK_WAIT_LIMIT)
    }

    /// Reports the health of the reservation file beside the ledger.
    pub fn inspect_reservations(path: &Path) -> ReservationState {
        maintenance::inspect_reservations(path, Timing::STANDARD)
    }

    /// Credits held by expired claims in the reservation file, or None when it cannot be read.
    pub fn expired_reservation_credits(path: &Path) -> Option<Credits> {
        maintenance::expired_credits(path, Timing::STANDARD).map(Credits::new)
    }

    /// Inspects both the ledger chain and the reservation file.
    pub fn check(path: &Path) -> LedgerCheck {
        LedgerCheck {
            chain: Self::inspect(path),
            reservations: Self::inspect_reservations(path),
        }
    }

    /// Writes the record as a new row and returns the row.
    pub fn append(&self, record: CallRecord) -> Result<LedgerRow> {
        self.append_reserved(record, None)
    }

    pub(crate) fn append_reserved(
        &self,
        record: CallRecord,
        reservation: Option<Reservation>,
    ) -> Result<LedgerRow> {
        self.pending_row(record, reservation).write()
    }

    /// Prepares a row for the record; writing it releases the reservation.
    pub fn pending_row(
        &self,
        mut record: CallRecord,
        reservation: Option<Reservation>,
    ) -> PendingRow {
        if record.caller.is_none() {
            record.caller = reservation
                .as_ref()
                .and_then(|reserved| reserved.hold.caller.clone());
        }
        PendingRow {
            ledger: self.clone(),
            row: Some((
                Queued {
                    record,
                    observed_unix: unix_now(),
                    settles: None,
                },
                reservation,
            )),
        }
    }

    fn write_row(&self, queued: Queued, reservation: Option<Reservation>) -> Result<LedgerRow> {
        let outcome = self
            .inner
            .write_queued(Some(queued), reservation.as_ref(), self.inner.deadline())
            .and_then(|row| row.ok_or_else(|| Error::Ledger("no ledger row was written".into())));
        self.inner.note_write(&outcome);
        if let (Ok(_), Some(reservation)) = (&outcome, &reservation) {
            reservation.hold.release();
        }
        outcome
    }

    /// Holds credits for a call, so every process on the ledger sees them; fails when the claim cannot be written.
    pub fn reserve(&self, credits: Credits) -> Result<Reservation> {
        self.reserve_for(credits, None)
    }

    pub(crate) fn reserve_for(
        &self,
        credits: Credits,
        caller: Option<&str>,
    ) -> Result<Reservation> {
        if !self.recover_if_unhealthy() {
            return Err(Error::Ledger(self.fault_text()));
        }
        let credits = credits.per_call();
        let published = self.inner.reserve(credits, caller);
        if let Err(error) = &published
            && !matches!(error, Error::LedgerBusy(_))
        {
            self.inner.mark_fault(error);
        }
        published?;
        let reservation = self.held(credits, caller);
        self.inner.start_heartbeat();
        Ok(reservation)
    }

    fn held(&self, credits: u32, caller: Option<&str>) -> Reservation {
        Reservation {
            hold: Arc::new(Hold {
                inner: Arc::clone(&self.inner),
                credits,
                caller: caller.map(str::to_owned),
                settled: AtomicBool::new(false),
            }),
        }
    }

    fn fault_text(&self) -> String {
        match self.inner.unmarked_loss() {
            Some(loss) => loss,
            None => {
                let fault = self
                    .last_fault()
                    .unwrap_or_else(|| "the cause was not kept".to_owned());
                format!("the ledger could not record a call ({fault})")
            }
        }
    }

    pub(crate) fn budget_view(&self, budget: Option<u64>) -> Result<BudgetView> {
        self.inner.budget_view(budget)
    }

    pub(crate) fn chain_use(&self, callers: &[String]) -> Result<ChainUse> {
        self.inner.chain_use(callers)
    }

    pub(crate) fn read_chain_use(path: &Path, callers: &[String]) -> Option<ChainUse> {
        maintenance::read_cursor(path, LOCK_WAIT_LIMIT).map(|cursor| cursor.chain_use(callers))
    }

    pub(crate) fn last_known_budget_view(&self, budget: Option<u64>) -> BudgetView {
        let snapshot = self.snapshot();
        BudgetView::new(
            Recorded::from_totals(self.inner.committed_from(snapshot.credits), &snapshot),
            self.pending(),
            &ClaimSummary::default(),
            budget,
        )
    }

    /// Retries queued writes when the ledger is unhealthy and a retry is due; returns whether it is healthy.
    pub fn recover_if_unhealthy(&self) -> bool {
        if self.healthy() {
            return true;
        }
        if !self.inner.recovery_due(RECOVERY_INTERVAL) {
            return false;
        }
        let written = self.inner.write_queued(None, None, self.inner.deadline());
        self.inner.note_write(&written);
        written.is_ok() && self.healthy()
    }

    pub(crate) fn committed_credits(&self) -> u64 {
        self.inner.committed_from(self.snapshot().credits)
    }

    /// Credits in rows that wait in the write queue.
    pub fn queued_credits(&self) -> Credits {
        Credits::new(self.inner.queued_credits())
    }

    pub(crate) fn queued_oldest_secs(&self) -> Option<u64> {
        self.inner.queued_oldest_secs()
    }

    /// Totals across every row in the current chain.
    pub fn totals(&self) -> Result<Totals> {
        self.inner
            .with_chain(false, self.inner.deadline(), |chain, _| {
                Ok(chain.cursor.totals.clone())
            })
    }

    pub(crate) fn caller_totals(&self, caller: &str) -> Result<Totals> {
        self.inner
            .with_chain(false, self.inner.deadline(), |chain, _| {
                Ok(chain
                    .cursor
                    .per_caller
                    .get(caller)
                    .cloned()
                    .unwrap_or_default())
            })
    }

    pub(crate) fn snapshot(&self) -> Totals {
        self.inner.snapshot()
    }

    /// Credits this process holds for calls in flight.
    pub fn pending(&self) -> u64 {
        self.inner.pending_credits()
    }

    /// Whether the ledger can record calls right now.
    pub fn healthy(&self) -> bool {
        self.inner.is_healthy()
    }

    /// Whether this process wrote to the ledger, so its health says something.
    pub(crate) fn has_written(&self) -> bool {
        self.inner.has_written()
    }

    pub(crate) fn last_fault(&self) -> Option<String> {
        self.inner.last_fault()
    }

    pub(crate) fn fault_remedy(&self) -> &'static str {
        if self.inner.reservation_fault() {
            "The reservation file calls.reservations.jsonl, which shares held credits between ownserp processes, could not be read or written, so other processes cannot see what this one holds. If a newer ownserp build wrote it, run the newest build on this ledger. If a folder or a link stands in its way, an operator runs `ownserp audit clear-reservations --yes`. Otherwise check the ledger directory's permissions and free space. Readiness returns on the next check once the file can be read and written."
        } else {
            "Run `ownserp audit verify` on the server's ledger: it names the ledger's state and the exact next step, and `ownserp doctor` names the path. Common causes are directory permissions, a full disk, or a ledger that a newer ownserp build wrote. Readiness returns once the ledger writes again."
        }
    }

    /// Rows this process could not write.
    pub fn lost(&self) -> u64 {
        self.inner.lost()
    }

    pub(crate) fn lost_credits(&self) -> u64 {
        self.inner.lost_credits()
    }

    /// Rows that wait in the write queue.
    pub fn queued(&self) -> u64 {
        self.inner.queued_len() as u64
    }

    /// Path of the ledger file.
    pub fn path(&self) -> &Path {
        self.inner.path()
    }

    /// Writes every queued row; fails when any work is left unfinished.
    pub fn flush(&self) -> Result<()> {
        if !self.inner.has_work() {
            self.inner.wait_for_writer()?;
            if !self.inner.has_work() {
                return Ok(());
            }
        }
        let written = self.inner.write_queued(None, None, self.inner.deadline());
        self.inner.note_write(&written);
        written?;
        self.inner
            .unfinished_work()
            .map_or(Ok(()), |left| Err(Error::Ledger(left)))
    }
}

fn read_whole_chain(file: &File, path: &Path) -> Result<(Cursor, Option<FileId>)> {
    let mut cursor = load_chain(file, path)?;
    settle_tail(file, path, &mut cursor, true)?;
    lock_down_file(path, file)?;
    Ok((cursor, file_identity(file)?))
}

/// Path of the ledger file inside the ledger directory.
pub fn ledger_file_path(ledger_dir: &Path) -> PathBuf {
    ledger_dir.join(LEDGER_FILE)
}

/// Path of the key file that keys the argument hashes.
pub fn args_key_path(ledger_dir: &Path) -> PathBuf {
    ledger_dir.join(ARGS_KEY_FILE)
}

fn ledger_stem() -> &'static str {
    LEDGER_FILE.split('.').next().unwrap_or(LEDGER_FILE)
}

fn record_credits(record: &CallRecord) -> u32 {
    record.credits_actual.unwrap_or(record.credits_estimated)
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::callers::Held;
    use super::chain::WriteFault;
    use super::reservations::{Claim, Share, board_path};
    use super::testing::{
        append_claim, append_raw, busy_ledger, claims_on_disk, counted_by, day_of,
        exclusive_holder, expired_stamp, finishes_under_a_held_lock, inject, open_booking,
        open_pair, plant_claim, record, record_cost, record_for, run_behind_blocked_writer,
        write_board,
    };
    use super::*;
    use crate::scratch_dir::ScratchDir;

    const NEWER_LINE: &[u8] = b"{\"v\":9,\"lane\":\"x\"}\n";

    fn reserve_as(ledger: &Ledger, credits: u64, caller: &str) -> Reservation {
        ledger
            .reserve_for(crate::Credits::new(credits), Some(caller))
            .expect("reservation")
    }

    fn spend_as(ledger: &Ledger, credits: u32, caller: &str) {
        let held = reserve_as(ledger, u64::from(credits), caller);
        ledger
            .append_reserved(record_cost(credits), Some(held))
            .expect("append");
    }

    #[test]
    fn two_handles_count_one_callers_day_together_and_refuse_nothing() {
        let scratch = ScratchDir::new("ledger-caller-day");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        spend_as(&first, 3, "alpha");
        spend_as(&second, 4, "alpha");
        spend_as(&second, 5, "beta");
        for ledger in [&first, &second] {
            assert_eq!(day_of(ledger, "alpha"), (2, 7));
            assert_eq!(day_of(ledger, "beta"), (1, 5));
            assert_eq!(day_of(ledger, "gamma"), (0, 0));
        }
        let chain = second.chain_use(&[]).expect("chain use");
        assert_eq!((chain.credits, chain.costliest_call), (12, 5));
        assert_eq!(
            Ledger::read_chain_use(&path, &["alpha".to_owned()]),
            Some(first.chain_use(&["alpha".to_owned()]).expect("chain use"))
        );
        drop((first, second));
    }

    #[test]
    fn reopening_the_ledger_keeps_the_day_count() {
        let scratch = ScratchDir::new("ledger-caller-reopen");
        let path = scratch.join("calls.jsonl");
        spend_as(&Ledger::open(&path).expect("ledger"), 4, "alpha");
        let reopened = Ledger::open(&path).expect("reopened");
        assert_eq!(day_of(&reopened, "alpha"), (1, 4));
        drop(reopened);
    }

    #[test]
    fn rows_without_a_caller_are_not_counted_for_any_caller() {
        let scratch = ScratchDir::new("ledger-caller-none");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger
            .append(record_cost(10))
            .expect("a row without a caller");
        ledger
            .append(record_for("beta", 10))
            .expect("a row of another caller");
        assert_eq!(day_of(&ledger, "alpha"), (0, 0));
        assert_eq!(day_of(&ledger, "beta"), (1, 10));
        drop(ledger);
    }

    #[test]
    fn a_claim_records_what_each_caller_holds() {
        let scratch = ScratchDir::new("ledger-caller-claim");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = reserve_as(&ledger, 3, "alpha");
        let claims = claims_on_disk(&path);
        let claim = claims.first().expect("a claim");
        assert_eq!(claim.credits, 3);
        assert_eq!(
            claim.callers.get("alpha"),
            Some(&Held {
                credits: 3,
                calls: 1
            })
        );
        ledger
            .append_reserved(record_cost(3), Some(held))
            .expect("append");
        let text = std::fs::read_to_string(&path).expect("read the ledger");
        assert!(text.contains(r#""caller":"alpha""#), "{text}");
        drop(ledger);
    }

    #[test]
    fn an_expired_claim_counts_its_callers_credits_against_their_day() {
        let scratch = ScratchDir::new("ledger-caller-abandoned");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        let share = Share {
            credits: 6,
            callers: BTreeMap::from([(
                "alpha".to_owned(),
                Held {
                    credits: 4,
                    calls: 1,
                },
            )]),
        };
        let killed = Claim::new("killed", 6, expired_stamp()).holding(&share);
        let line = format!("{}\n", serde_json::to_string(&killed).expect("claim"));
        std::fs::write(board_path(&path), line).expect("plant the claim");
        drop(reserve_as(&ledger, 1, "alpha"));
        assert_eq!(
            day_of(&ledger, "alpha"),
            (0, 4),
            "abandoned credits count, and an abandoned row is not a call"
        );
        let totals = ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (0, 6));
        drop(ledger);
    }

    fn told(folder: &std::path::Path) -> Vec<(String, String)> {
        crate::work_states::recorded_problems(folder)
            .into_iter()
            .map(|problem| (problem.code, problem.message))
            .collect()
    }

    #[test]
    fn a_ledger_that_was_replaced_or_cut_short_is_told_and_a_planned_rotation_is_not() {
        for is_shortened in [false, true] {
            let scratch = ScratchDir::new("ledger-told-replaced");
            let path = scratch.join("calls.jsonl");
            let ledger = Ledger::open(&path).expect("ledger");
            crate::work_states::make_own_mark(&scratch);
            for _ in 0..3 {
                ledger.append(record()).expect("a row");
            }
            if is_shortened {
                let text = std::fs::read_to_string(&path).expect("rows");
                let first = text.lines().next().expect("a row");
                std::fs::write(&path, format!("{first}\n")).expect("shorten");
            } else {
                std::fs::remove_file(&path).expect("remove");
            }
            ledger.append(record()).expect("the ledger goes on");
            let problems = told(&scratch);
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert_eq!(problems[0].0, "ledger.replaced", "{problems:?}");
        }
        let scratch = ScratchDir::new("ledger-told-rotated");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        crate::work_states::make_own_mark(&scratch);
        ledger.append(record()).expect("a row");
        rotate(&path).expect("a planned rotation");
        ledger.append(record()).expect("the ledger goes on");
        assert!(told(&scratch).is_empty(), "{:?}", told(&scratch));
    }

    #[test]
    fn a_ledger_that_is_removed_right_after_a_rotation_is_told() {
        for is_automatic in [false, true] {
            let scratch = ScratchDir::new("ledger-told-rotated-removed");
            let path = scratch.join("calls.jsonl");
            let ledger = Ledger::open(&path).expect("ledger");
            crate::work_states::make_own_mark(&scratch);
            if is_automatic {
                ledger.inner.rotate_after.store(1, Ordering::Release);
            }
            ledger.append(record()).expect("a row");
            if !is_automatic {
                rotate(&path).expect("a planned rotation");
                ledger
                    .append(record_cost(3))
                    .expect("a row of the new chain");
            }
            ledger.inner.rotate_after.store(u64::MAX, Ordering::Release);
            assert!(told(&scratch).is_empty(), "{:?}", told(&scratch));
            std::fs::remove_file(&path).expect("remove");
            ledger.append(record()).expect("the ledger goes on");
            let problems = told(&scratch);
            assert_eq!(problems.len(), 1, "automatic: {is_automatic}: {problems:?}");
            assert_eq!(problems[0].0, "ledger.replaced", "{problems:?}");
        }
    }

    #[test]
    fn a_half_written_last_row_that_is_removed_is_told() {
        let scratch = ScratchDir::new("ledger-told-cut");
        let path = scratch.join("calls.jsonl");
        testing::write_rows(&path, 2);
        testing::append_raw(&path, b"{\"seq\":3,\"ts_un");
        let ledger = Ledger::open(&path).expect("ledger");
        assert_eq!(ledger.totals().expect("totals").calls, 2);
        assert_eq!(told(&scratch)[0].0, "ledger.row_cut");
    }

    #[test]
    fn rows_that_a_full_queue_or_a_stop_loses_are_told_with_their_credits() {
        let scratch = ScratchDir::new("ledger-told-lost");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = testing::busy_ledger(&path);
        for _ in 0..2 {
            assert!(ledger.append(record_cost(3)).is_err(), "it is held");
        }
        assert!(told(&scratch).is_empty(), "the rows only wait");
        drop(ledger);
        let problems = told(&scratch);
        assert_eq!(problems[0].0, "ledger.rows_lost", "{problems:?}");
        assert!(
            problems[0]
                .1
                .starts_with("missing from the ledger: 2 calls with 6 credits"),
            "{problems:?}"
        );
        drop(holder);
    }

    #[test]
    fn a_killed_call_counts_in_its_callers_day_at_its_own_time() {
        let scratch = ScratchDir::new("ledger-caller-killed");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        for stamp in [expired_stamp(), expired_stamp() - 86_400_000] {
            let mut claim = Claim::new("killed", 5, stamp);
            claim.callers.insert("alpha".to_owned(), Held::one_call(5));
            let line = format!("{}\n", serde_json::to_string(&claim).expect("claim"));
            write_board(&path, &line);
            drop(reserve_as(&ledger, 1, "beta"));
            assert_eq!(
                day_of(&ledger, "alpha"),
                (0, 5),
                "a claim of yesterday is booked at its own time and does not start a new day"
            );
        }
        assert_eq!(ledger.totals().expect("totals").credits, 10);
        drop(ledger);
    }

    #[test]
    fn the_budget_view_counts_what_reserve_counts() {
        let scratch = ScratchDir::new("ledger-budget-view");
        let path = scratch.join("calls.jsonl");
        let (first, second) = (open_booking(&path), open_booking(&path));
        first.append(record_cost(1)).expect("spend one");
        let held_here = second.reserve(crate::Credits::new(2)).expect("held here");
        let held_elsewhere = first
            .reserve(crate::Credits::new(3))
            .expect("held elsewhere");
        let killed = Claim::new("killed".to_owned(), 6, expired_stamp());
        append_claim(&path, &killed);
        let view = second.budget_view(Some(20)).expect("view");
        assert_eq!(
            (
                view.recorded,
                view.held_here,
                view.held_elsewhere,
                view.expired_elsewhere
            ),
            (1, 2, 3, 6)
        );
        assert_eq!(view.remaining, Some(8));
        assert!(view.soonest_expiry_secs.is_some());
        let past_it = second
            .reserve(crate::Credits::new(9))
            .expect("a call past the reference number runs");
        let after = second.budget_view(Some(20)).expect("view");
        assert_eq!(
            (
                after.recorded,
                after.abandoned,
                after.expired_elsewhere,
                after.remaining
            ),
            (7, 6, 0, Some(0))
        );
        let unset = second.budget_view(None).expect("view");
        assert_eq!((unset.budget, unset.remaining), (None, None));
        drop((past_it, held_here, held_elsewhere));
        drop((first, second));
    }

    #[test]
    fn a_newer_reservation_file_at_open_reads_not_ready_until_it_is_removed() {
        let scratch = ScratchDir::new("ledger-open-damaged-board");
        let path = scratch.join("calls.jsonl");
        std::fs::write(reservations::board_path(&path), NEWER_LINE).expect("a newer claim");
        let ledger = Ledger::open(&path).expect("the chain itself opens");
        assert!(
            !ledger.healthy(),
            "a board fault seen at open must show in readiness"
        );
        let fault = ledger.last_fault().expect("the fault is kept");
        assert!(
            fault.contains("calls.reservations.jsonl was written by a newer"),
            "{fault}"
        );
        assert!(ledger.fault_remedy().contains("audit clear-reservations"));
        std::fs::remove_file(reservations::board_path(&path)).expect("remove");
        assert!(ledger.recover_if_unhealthy(), "a removed file heals");
        drop(ledger);
    }

    #[cfg(unix)]
    #[test]
    fn a_client_facing_ledger_error_names_the_file_not_its_path() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-error-label");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let saved = path.with_extension("saved");
        std::fs::rename(&path, &saved).expect("move the ledger aside");
        symlink(&saved, &path).expect("plant a link");
        let full = scratch.path().display().to_string();
        for message in [
            ledger
                .reserve(crate::Credits::new(1))
                .expect_err("a link is refused")
                .to_string(),
            ledger.totals().expect_err("a link is refused").to_string(),
            ledger
                .budget_view(Some(10))
                .expect_err("a link is refused")
                .to_string(),
        ] {
            assert!(message.contains("calls.jsonl"), "{message}");
            assert!(!message.contains(&full), "{message}");
        }
        assert!(
            ledger
                .last_fault()
                .is_some_and(|fault| !fault.contains(&full)),
            "{:?}",
            ledger.last_fault()
        );
        drop(ledger);
    }

    #[test]
    fn the_budget_view_and_the_reserve_that_records_an_expired_claim_agree() {
        let scratch = ScratchDir::new("ledger-budget-view-abandoned");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        ledger.append(record_cost(1)).expect("spend one");
        plant_claim(&path, "killed", 6, expired_stamp());
        let before = ledger.budget_view(Some(10)).expect("view");
        assert_eq!(
            (before.recorded, before.expired_elsewhere, before.remaining),
            (1, 6, Some(3))
        );
        let held = ledger
            .reserve(crate::Credits::new(3))
            .expect("the 3 credits the view shows must fit");
        let after = ledger.budget_view(Some(10)).expect("view");
        assert_eq!(
            (
                after.recorded,
                after.held_here,
                after.expired_elsewhere,
                after.remaining
            ),
            (7, 3, 0, Some(0))
        );
        drop(held);
        drop(ledger);
    }

    #[test]
    fn a_dropped_pending_row_waits_in_the_queue_instead_of_vanishing() {
        let scratch = ScratchDir::new("ledger-pending-row");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger.reserve(crate::Credits::new(3)).expect("reservation");
        let pending = ledger.pending_row(record_cost(3), Some(held));
        ledger.inner.flusher.store(true, Ordering::Release);
        drop(pending);
        assert_eq!(ledger.queued(), 1, "the row waits to be written");
        assert_eq!(ledger.pending(), 0, "its hold moved to the queue");
        assert_eq!(ledger.committed_credits(), 3, "the credits still count");
        ledger.inner.flusher.store(false, Ordering::Release);
        ledger.flush().expect("flush");
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        assert_eq!(ledger.lost(), 0);
        drop(ledger);
    }

    #[test]
    fn the_fault_remedy_names_the_file_that_failed() {
        let scratch = ScratchDir::new("ledger-fault-remedy");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        std::fs::write(reservations::board_path(&path), NEWER_LINE).expect("a newer claim");
        assert!(ledger.reserve(crate::Credits::new(1)).is_err());
        assert!(ledger.fault_remedy().contains("audit clear-reservations"));
        std::fs::remove_file(reservations::board_path(&path)).expect("remove");
        assert!(ledger.recover_if_unhealthy());
        append_raw(&path, NEWER_LINE);
        assert!(ledger.reserve(crate::Credits::new(1)).is_err());
        assert!(ledger.fault_remedy().contains("ownserp audit verify"));
        drop(ledger);
    }

    #[test]
    fn every_ledger_file_name_comes_from_one_constant() {
        let dir = Path::new("ledger");
        let ledger = ledger_file_path(dir);
        assert_eq!(ledger, dir.join("calls.jsonl"));
        assert_eq!(
            reservations::board_path(&ledger),
            dir.join("calls.reservations.jsonl")
        );
        assert_eq!(args_key_path(dir), dir.join("args.key"));
        assert_eq!(ledger_stem(), "calls");
    }

    #[test]
    fn two_handles_open_on_one_path() {
        let scratch = ScratchDir::new("ledger-shared-open");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        assert_eq!(second.totals().expect("totals").calls, 0);
        drop((first, second));
    }

    #[test]
    fn interleaved_appends_give_a_contiguous_chain() {
        let scratch = ScratchDir::new("ledger-interleaved");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        let one = first.append(record()).expect("first row");
        let two = second.append(record()).expect("second row");
        let three = first.append(record()).expect("third row");
        let four = second.append(record()).expect("fourth row");
        assert_eq!((one.seq, two.seq, three.seq, four.seq), (1, 2, 3, 4));
        assert_eq!(two.prev, one.hash);
        assert_eq!(three.prev, two.hash);
        assert_eq!(four.prev, three.hash);
        drop((first, second));
        assert_eq!(verify(&path).expect("chain verifies"), 4);
    }

    #[test]
    fn totals_include_rows_written_by_another_handle() {
        let scratch = ScratchDir::new("ledger-shared-totals");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        first.append(record()).expect("first row");
        second.append(record()).expect("second row");
        second.append(record()).expect("third row");
        assert_eq!(first.totals().expect("first totals").calls, 3);
        assert_eq!(second.totals().expect("second totals").calls, 3);
        drop((first, second));
    }

    #[test]
    fn eight_threads_append_one_chain() {
        let scratch = ScratchDir::new("ledger-threads");
        let path = scratch.join("calls.jsonl");
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let ledger = Ledger::open(&path).expect("handle");
                    for _ in 0..50 {
                        ledger.append(record()).expect("append");
                    }
                    ledger
                })
            })
            .collect();
        let handles: Vec<Ledger> = workers
            .into_iter()
            .map(|worker| worker.join().expect("join"))
            .collect();
        for ledger in &handles {
            assert_eq!(ledger.totals().expect("totals").calls, 400);
        }
        assert_eq!(verify(&path).expect("chain verifies"), 400);
        let text = std::fs::read_to_string(&path).expect("read the ledger");
        let mut seqs: Vec<u64> = text
            .lines()
            .map(|line| serde_json::from_str::<LedgerRow>(line).expect("row").seq)
            .collect();
        seqs.sort_unstable();
        assert_eq!(seqs, (1..=400).collect::<Vec<u64>>());
    }

    #[test]
    fn a_replaced_file_starts_a_new_chain_on_the_next_read() {
        let scratch = ScratchDir::new("ledger-replaced");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("first row");
        let replacement = path.with_extension("replacement");
        std::fs::write(&replacement, b"").expect("replacement");
        std::fs::rename(&replacement, &path).expect("swap in a new file");
        assert_eq!(ledger.totals().expect("totals").calls, 0);
        assert_eq!(ledger.append(record()).expect("append").seq, 1);
        drop(ledger);
    }

    #[test]
    fn a_snapshot_never_waits_for_the_file_lock() {
        let scratch = ScratchDir::new("ledger-snapshot-fast");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("append");
        let (totals, early) =
            finishes_under_a_held_lock(exclusive_holder(&path), || ledger.snapshot());
        assert_eq!(totals.calls, 1);
        assert!(early, "the snapshot waited for a held file lock");
        drop(ledger);
    }

    #[test]
    fn a_snapshot_includes_rows_from_another_handle() {
        let scratch = ScratchDir::new("ledger-snapshot-shared");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        first.append(record()).expect("first row");
        second.append(record()).expect("second row");
        first.append(record()).expect("third row");
        assert_eq!(first.snapshot().calls, 3);
        assert_eq!(
            first.snapshot().calls,
            first.totals().expect("totals").calls
        );
        drop((first, second));
    }

    #[test]
    fn a_snapshot_never_waits_for_the_state_lock() {
        let scratch = ScratchDir::new("ledger-snapshot-lock");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("append");
        let (totals, early) = run_behind_blocked_writer(&ledger, &path, || ledger.snapshot());
        assert!(
            early,
            "the snapshot waited behind a thread that holds the state lock"
        );
        assert_eq!(totals.calls, 1);
        drop(ledger);
    }

    #[test]
    fn threads_waiting_for_the_file_lock_do_not_queue_behind_each_other() {
        let scratch = ScratchDir::new("ledger-lock-queue");
        let path = scratch.join("calls.jsonl");
        let wait = Duration::from_millis(300);
        let ledger = Ledger::open_within(&path, wait).expect("ledger");
        let holder = exclusive_holder(&path);
        let start = Arc::new(Barrier::new(3));
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let ledger = ledger.clone();
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    let began = Instant::now();
                    (ledger.totals().is_err(), began.elapsed())
                })
            })
            .collect();
        let finished: Vec<(bool, Duration)> = waiters
            .into_iter()
            .map(|waiter| waiter.join().expect("join"))
            .collect();
        let _ = holder.unlock();
        for (failed, took) in finished {
            assert!(failed, "a held lock must time out");
            assert!(
                took < wait * 3,
                "a reader took {took:?}: it queued behind the others instead of giving up after its own {wait:?}"
            );
        }
        drop(ledger);
    }

    #[test]
    fn a_busy_ledger_stays_healthy() {
        let scratch = ScratchDir::new("ledger-busy-healthy");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        let outcome = ledger.append(record());
        let message = outcome.expect_err("a held lock must fail").to_string();
        assert!(message.contains("busy"), "{message}");
        let _ = holder.unlock();
        assert!(ledger.healthy());
        assert!(
            ledger.reserve(crate::Credits::new(1)).is_ok(),
            "a busy lock must not latch the ledger as broken"
        );
        drop(ledger);
    }

    #[test]
    fn dropping_a_reservation_never_waits_for_the_file_lock() {
        let scratch = ScratchDir::new("ledger-settle-fast");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("append");
        let reservation = ledger.reserve(crate::Credits::new(1)).expect("reservation");
        let ((), early) = run_behind_blocked_writer(&ledger, &path, || drop(reservation));
        assert!(
            early,
            "dropping a reservation waited behind a held file lock"
        );
        drop(ledger);
    }

    #[test]
    fn an_appended_call_releases_its_hold() {
        let scratch = ScratchDir::new("ledger-settle-on-append");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        first.append(record_cost(8)).expect("spend eight");
        let reservation = first.reserve(crate::Credits::new(1)).expect("reservation");
        first
            .append_reserved(record_cost(1), Some(reservation.clone()))
            .expect("append the reserved call");
        reservation.disarm();
        drop(reservation);
        assert_eq!(
            counted_by(&second),
            9,
            "a call that is already in the chain must not still hold a credit"
        );
        drop((first, second));
    }

    #[test]
    fn a_reservation_is_settled_once_when_append_and_drop_both_finish() {
        let scratch = ScratchDir::new("ledger-settle-once");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let racing = ledger
            .reserve(crate::Credits::new(5))
            .expect("first reservation");
        let other = ledger
            .reserve(crate::Credits::new(5))
            .expect("second reservation");
        assert_eq!(ledger.pending(), 10);
        let carried = racing.clone();
        drop(racing);
        let writer = {
            let ledger = ledger.clone();
            std::thread::spawn(move || ledger.append_reserved(record_cost(5), Some(carried)))
        };
        writer.join().expect("join").expect("append");
        assert_eq!(
            ledger.pending(),
            5,
            "the other call's hold must survive a dropped future"
        );
        drop(other);
        assert_eq!(ledger.pending(), 0);
        drop(ledger);
    }

    #[test]
    fn a_foreign_file_is_refused_instead_of_emptied() {
        let scratch = ScratchDir::new("ledger-foreign");
        let path = scratch.join("calls.jsonl");
        std::fs::write(&path, b"hello").expect("foreign file");
        assert!(
            Ledger::open(&path).is_err(),
            "a file that is not a ledger must be refused"
        );
        assert_eq!(
            std::fs::metadata(&path).expect("stat").len(),
            5,
            "a foreign file must be left as it was"
        );
    }

    #[test]
    fn a_hold_in_one_handle_counts_in_the_other_and_refuses_nothing() {
        let scratch = ScratchDir::new("ledger-overshoot");
        let path = scratch.join("calls.jsonl");
        let (first, second) = open_pair(&path);
        let held = first
            .reserve(crate::Credits::new(8))
            .expect("first reservation");
        assert_eq!(counted_by(&second), 8);
        let beside = second
            .reserve(crate::Credits::new(8))
            .expect("second reservation");
        assert_eq!((counted_by(&first), counted_by(&second)), (16, 16));
        drop((held, beside));
        drop((first, second));
    }

    #[test]
    fn a_latched_ledger_heals_once_a_write_succeeds() {
        let scratch = ScratchDir::new("ledger-heal");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        inject(&ledger, WriteFault::Sync);
        assert!(ledger.append(record()).is_err());
        assert!(!ledger.healthy());
        let fault = ledger.last_fault().expect("the fault text is kept");
        assert!(fault.contains("syncing"), "{fault}");
        assert!(
            ledger.reserve(crate::Credits::new(1)).is_ok(),
            "reserve heals the ledger first"
        );
        assert!(ledger.healthy());
        assert_eq!(ledger.last_fault(), None);
        assert_eq!(ledger.queued(), 0, "the heal flushes the queue");
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        drop(ledger);
    }

    #[cfg(unix)]
    #[test]
    fn a_heal_is_tried_at_most_once_per_interval() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-heal-rate");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let saved = path.with_extension("saved");
        std::fs::rename(&path, &saved).expect("move the ledger aside");
        symlink(&saved, &path).expect("plant a link");
        assert!(ledger.append(record()).is_err());
        assert!(
            !ledger.recover_if_unhealthy(),
            "the link still blocks the write"
        );
        std::fs::remove_file(&path).expect("remove the link");
        std::fs::rename(&saved, &path).expect("restore the ledger");
        assert!(
            !ledger.recover_if_unhealthy(),
            "a second try inside the interval is skipped"
        );
        ledger.inner.forget_last_recovery();
        assert!(
            ledger.recover_if_unhealthy(),
            "a try once the interval has passed heals"
        );
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        drop(ledger);
    }

    #[test]
    fn a_newer_row_seen_by_reserve_marks_the_ledger_unhealthy() {
        let scratch = ScratchDir::new("ledger-reserve-fault");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        append_raw(&path, NEWER_LINE);
        assert!(ledger.reserve(crate::Credits::new(1)).is_err());
        assert!(
            !ledger.healthy(),
            "a fault found by reserve must show in readiness"
        );
        drop(ledger);
    }

    #[test]
    fn a_newer_row_fails_reserve_without_a_retry() {
        let scratch = ScratchDir::new("ledger-reserve-damage-retry");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        append_raw(&path, NEWER_LINE);
        let first = ledger
            .reserve(crate::Credits::new(1))
            .expect_err("a newer row refuses the hold");
        ledger.inner.forget_last_recovery();
        let again = ledger
            .reserve(crate::Credits::new(1))
            .expect_err("the recovery cannot read the newer row");
        for error in [first, again] {
            assert!(matches!(error, Error::Ledger(_)), "{error:?}");
            assert_eq!(error.code(), "ownserp.ledger_fault");
            assert!(!error.is_retryable(), "{error:?}");
            assert_eq!(error.retry_after_secs(), None, "{error:?}");
        }
        drop(ledger);
    }

    #[test]
    fn a_failed_write_fails_reserve_until_the_ledger_heals() {
        let scratch = ScratchDir::new("ledger-reserve-heal-retry");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        inject(&ledger, WriteFault::Sync);
        inject(&ledger, WriteFault::Sync);
        assert!(ledger.append(record()).is_err());
        assert!(!ledger.healthy());
        let refused = ledger
            .reserve(crate::Credits::new(1))
            .expect_err("the recovery write fails too");
        assert_eq!(refused.code(), "ownserp.ledger_fault");
        assert!(refused.to_string().contains("syncing"), "{refused}");
        ledger.inner.forget_last_recovery();
        assert!(
            ledger.reserve(crate::Credits::new(1)).is_ok(),
            "the retry heals the ledger"
        );
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        drop(ledger);
    }

    #[test]
    fn committed_credits_count_actual_credits_and_the_queue() {
        let scratch = ScratchDir::new("ledger-committed");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        let _ = holder.unlock();
        let mut billed = record_cost(5);
        billed.credits_actual = Some(2);
        ledger.append(billed).expect("append");
        assert_eq!(ledger.committed_credits(), 2);
        let holder = exclusive_holder(&path);
        assert!(ledger.append(record_cost(3)).is_err());
        assert_eq!(ledger.committed_credits(), 5);
        let _ = holder.unlock();
        drop(ledger);
    }

    #[test]
    fn a_reservation_counts_until_it_drops() {
        let scratch = ScratchDir::new("ledger-reserve");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger
            .reserve(crate::Credits::new(6))
            .expect("first reservation");
        assert_eq!(counted_by(&ledger), 6);
        drop(held);
        assert_eq!(counted_by(&ledger), 0);
        drop(ledger);
    }

    #[test]
    fn flush_voids_a_dropped_reservation_when_the_queue_is_empty() {
        let scratch = ScratchDir::new("ledger-flush-board");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger.reserve(crate::Credits::new(3)).expect("reservation");
        let board = reservations::board_path(&path);
        ledger.inner.flusher.store(true, Ordering::Release);
        drop(held);
        assert!(board.exists(), "no background thread voided the claim");
        ledger.flush().expect("flush");
        assert!(!board.exists(), "flush must void a settled claim");
        ledger.inner.flusher.store(false, Ordering::Release);
        drop(ledger);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_system_failure_is_a_ledger_fault() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("ledger-io-fault");
        let dir = scratch.join("ledger");
        let path = dir.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        std::fs::remove_file(&path).expect("remove the ledger");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let probe = dir.join("probe");
        let is_writable_anyway = std::fs::File::create(&probe).is_ok();
        let outcome = ledger.totals();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        if is_writable_anyway {
            let _ = std::fs::remove_file(&probe);
            return;
        }
        match outcome {
            Err(Error::Ledger(message)) => {
                assert!(message.contains("permission denied"), "{message}");
                assert_eq!(Error::Ledger(message).code(), "ownserp.ledger_fault");
            }
            other => panic!("a refused open must be a ledger fault: {other:?}"),
        }
        drop(ledger);
    }

    #[test]
    fn a_call_status_renders_the_stored_strings() {
        assert_eq!(CallStatus::Ok.to_string(), "ok");
        assert_eq!(CallStatus::Cache.to_string(), "cache");
        let busy = Error::LedgerBusy("held".to_owned());
        assert_eq!(
            String::from(CallStatus::of_error(&busy)),
            "error:ownserp.ledger_busy"
        );
    }
}
