use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result, io};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const GENESIS: &str = "genesis";
const LOCK_WAIT_STEP: Duration = Duration::from_millis(10);
const LOCK_WAIT_LIMIT: Duration = Duration::from_secs(5);
const MAX_RELOADS: u8 = 8;
const QUEUE_CAPACITY: usize = 256;
const LEDGER_VERSION: u64 = 1;
const RECOVERY_INTERVAL: Duration = Duration::from_secs(2);
const FLUSH_FIRST_RETRY: Duration = Duration::from_millis(500);
const FLUSH_MAX_RETRY: Duration = Duration::from_secs(30);
const FLUSH_LOCK_WAIT: Duration = Duration::from_secs(1);
const LEDGER_FILE: &str = "calls.jsonl";
const ARGS_KEY_FILE: &str = "args.key";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolTotals {
    pub calls: u64,
    pub credits: u64,
    pub tokens: u64,
    pub cache_hits: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Totals {
    pub calls: u64,
    pub credits: u64,
    pub tokens: u64,
    pub tokens_saved: u64,
    pub cache_hits: u64,
    pub per_tool: BTreeMap<String, ToolTotals>,
}

#[derive(Debug, Clone, Default)]
pub struct CallRecord {
    pub tool: String,
    pub endpoint: String,
    pub args_hash: String,
    pub credits_estimated: u32,
    pub credits_actual: Option<u32>,
    pub batch_multiplier: u32,
    pub duration_ms: u64,
    pub status: String,
    pub response_bytes: u64,
    pub tokens: u64,
    pub tokens_saved: u64,
    pub cache_hit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallStatus {
    Ok,
    Cache,
    Error(&'static str),
}

impl CallStatus {
    pub fn of_error(error: &Error) -> Self {
        Self::Error(error.code())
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerRow {
    pub seq: u64,
    pub ts_unix: u64,
    pub tool: String,
    pub endpoint: String,
    pub args_hash: String,
    pub credits_estimated: u32,
    pub credits_actual: Option<u32>,
    pub batch_multiplier: u32,
    pub duration_ms: u64,
    pub status: String,
    pub response_bytes: u64,
    pub tokens: u64,
    pub tokens_saved: u64,
    pub cache_hit: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub v: u64,
    pub prev: String,
    pub hash: String,
}

const fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LedgerState {
    Absent,
    Healthy,
    RepairableTail,
    DamagedChain,
    NewerFormat,
    Foreign,
    NotRegular,
    Busy,
}

impl LedgerState {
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

    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Absent | Self::Healthy | Self::RepairableTail)
    }

    pub const fn next_step(self) -> &'static str {
        match self {
            Self::Absent => "Nothing to do: the first recorded call creates the ledger.",
            Self::Healthy => "Nothing to do: the hash chain verifies.",
            Self::RepairableTail => {
                "Nothing to do by hand: the next `ownserp serve` or recorded call trims the partial final line and keeps every complete row. Leave the file in place."
            }
            Self::DamagedChain => {
                "Run `ownserp audit rotate --archive-damaged` to move the damaged file aside and start a new chain; the archive keeps every row for review."
            }
            Self::NewerFormat => {
                "Upgrade ownserp to the release that wrote this ledger. Leave the file in place: this binary cannot read it and refuses to rotate it."
            }
            Self::Foreign => {
                "Move the file away, or set --ledger-dir to an empty directory: this file is not an ownserp ledger, and ownserp never overwrites it."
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerInspection {
    pub state: LedgerState,
    pub rows: u64,
    pub detail: String,
    pub next_step: String,
}

impl LedgerInspection {
    fn report(state: LedgerState, rows: u64, detail: impl Into<String>) -> Self {
        Self {
            state,
            rows,
            detail: detail.into(),
            next_step: state.next_step().to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
struct Cursor {
    offset: u64,
    seq: u64,
    last_hash: String,
    totals: Totals,
}

impl Cursor {
    fn genesis() -> Self {
        Self {
            offset: 0,
            seq: 0,
            last_hash: String::from(GENESIS),
            totals: Totals::default(),
        }
    }
}

type FileId = (u64, u64);

#[derive(Debug)]
struct ChainState {
    cursor: Cursor,
    identity: Option<FileId>,
}

#[derive(Clone, Debug)]
struct Queued {
    record: CallRecord,
    observed_unix: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WriteFault {
    #[default]
    None,
    #[cfg(test)]
    Sync,
    #[cfg(test)]
    SyncAndTruncate,
}

impl WriteFault {
    const fn fails_sync(self) -> bool {
        match self {
            Self::None => false,
            #[cfg(test)]
            Self::Sync | Self::SyncAndTruncate => true,
        }
    }

    const fn fails_truncate(self) -> bool {
        match self {
            Self::None => false,
            #[cfg(test)]
            Self::Sync => false,
            #[cfg(test)]
            Self::SyncAndTruncate => true,
        }
    }
}

enum Written {
    Row(LedgerRow),
    Rejected(Error, u32),
    Unwritten(Queued),
}

struct BatchReport {
    items: Vec<Written>,
    failure: Option<Error>,
}

#[derive(Debug)]
struct Inner {
    weak_self: Weak<Inner>,
    path: PathBuf,
    lock_wait: Duration,
    chain: Mutex<ChainState>,
    snapshot: Mutex<Totals>,
    pending: AtomicU64,
    queue: Mutex<VecDeque<Queued>>,
    lost: AtomicU64,
    lost_credits: AtomicU64,
    healthy: AtomicBool,
    last_fault: Mutex<Option<String>>,
    last_recovery: Mutex<Option<Instant>>,
    flusher: Arc<AtomicBool>,
    #[cfg(test)]
    faults: Mutex<VecDeque<WriteFault>>,
}

#[derive(Clone, Debug)]
pub struct Ledger {
    inner: Arc<Inner>,
}

struct Hold {
    inner: Arc<Inner>,
    credits: u32,
    settled: AtomicBool,
}

impl Hold {
    fn release(&self) {
        if !self.settled.swap(true, Ordering::AcqRel) {
            self.inner.settle(self.credits);
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone)]
pub struct Reservation {
    hold: Arc<Hold>,
}

impl fmt::Debug for Reservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Reservation")
            .field("credits", &self.hold.credits)
            .field("settled", &self.hold.settled.load(Ordering::Acquire))
            .finish()
    }
}

impl Reservation {
    pub fn credits(&self) -> u32 {
        self.hold.credits
    }

    pub fn disarm(&self) {
        self.hold.release();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if self.queued_len() == 0 {
            return;
        }
        if let Err(error) = self.write_queued(None, self.deadline()) {
            let unwritten = self.take_queued();
            for item in &unwritten {
                self.count_lost(record_credits(&item.record));
            }
            tracing::warn!(
                %error,
                rows = unwritten.len(),
                "queued ledger rows could not be written at shutdown"
            );
        }
    }
}

impl Ledger {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::open_within(path, LOCK_WAIT_LIMIT)
    }

    fn open_within(path: impl Into<PathBuf>, lock_wait: Duration) -> Result<Self> {
        let path = path.into();
        prepare_dir(&path)?;
        let gate = Gate::open(&path, true, Instant::now() + lock_wait)?;
        sync_parent_dir(&path);
        let mut cursor = load_chain(&gate.file, &path)?;
        settle_tail(&gate.file, &path, &mut cursor, true)?;
        lock_down_file(&path, &gate.file)?;
        let identity = file_identity(&gate.file)?;
        drop(gate);
        let published = cursor.totals.clone();
        let inner = Arc::new_cyclic(|weak_self| Inner {
            weak_self: weak_self.clone(),
            path,
            lock_wait,
            chain: Mutex::new(ChainState { cursor, identity }),
            snapshot: Mutex::new(published),
            pending: AtomicU64::new(0),
            queue: Mutex::new(VecDeque::new()),
            lost: AtomicU64::new(0),
            lost_credits: AtomicU64::new(0),
            healthy: AtomicBool::new(true),
            last_fault: Mutex::new(None),
            last_recovery: Mutex::new(None),
            flusher: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            faults: Mutex::new(VecDeque::new()),
        });
        Ok(Self { inner })
    }

    pub fn inspect(path: &Path) -> LedgerInspection {
        inspect_within(path, LOCK_WAIT_LIMIT)
    }

    pub fn append(&self, record: CallRecord) -> Result<LedgerRow> {
        self.append_reserved(record, None)
    }

    pub fn append_reserved(
        &self,
        record: CallRecord,
        reservation: Option<Reservation>,
    ) -> Result<LedgerRow> {
        let queued = Queued {
            record,
            observed_unix: unix_seconds(),
        };
        let outcome = self
            .inner
            .write_queued(Some(queued), self.inner.deadline())
            .and_then(|row| row.ok_or_else(|| Error::Ledger("no ledger row was written".into())));
        match &outcome {
            Ok(_) => {
                self.inner.mark_healthy();
                if let Some(reservation) = &reservation {
                    reservation.hold.release();
                }
            }
            Err(Error::LedgerBusy(_)) => {}
            Err(error) => self.inner.mark_fault(error),
        }
        outcome
    }

    pub fn reserve(&self, credits: u32, budget: u64) -> Result<Reservation> {
        if !self.recover_if_unhealthy() {
            let fault = self
                .last_fault()
                .unwrap_or_else(|| "the cause was not kept".to_owned());
            return Err(Error::Ledger(format!(
                "the ledger could not record a call ({fault}); paid calls resume once a write succeeds, retried at most every {} seconds",
                RECOVERY_INTERVAL.as_secs()
            )));
        }
        let lost = self.lost();
        if lost > 0 {
            return Err(Error::Ledger(format!(
                "{lost} earlier calls ({} credits) could not be recorded, so the budget can no longer be checked; restart ownserp to count the budget again from the ledger",
                self.lost_credits()
            )));
        }
        let outcome = self
            .inner
            .with_chain(false, self.inner.deadline(), |chain, _| {
                Ok(chain.cursor.totals.credits)
            })
            .and_then(|chained| self.claim(credits, budget, self.inner.committed_from(chained)));
        if let Err(error) = &outcome
            && !matches!(error, Error::LedgerBusy(_) | Error::BudgetRefused(_))
        {
            self.inner.mark_fault(error);
        }
        outcome
    }

    fn claim(&self, credits: u32, budget: u64, committed: u64) -> Result<Reservation> {
        let wanted = u64::from(credits);
        let mut held = self.inner.pending.load(Ordering::Acquire);
        loop {
            let already = committed.saturating_add(held);
            if already.saturating_add(wanted) > budget {
                return Err(Error::BudgetRefused(format!(
                    "the ledger's budget of {budget} credits would be passed: {credits} more on top of {already} already committed in this ledger chain"
                )));
            }
            match self.inner.pending.compare_exchange_weak(
                held,
                held.saturating_add(wanted),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(Reservation {
                        hold: Arc::new(Hold {
                            inner: Arc::clone(&self.inner),
                            credits,
                            settled: AtomicBool::new(false),
                        }),
                    });
                }
                Err(current) => held = current,
            }
        }
    }

    pub fn recover_if_unhealthy(&self) -> bool {
        if self.healthy() {
            return true;
        }
        {
            let mut last = guard(&self.inner.last_recovery);
            if (*last).is_some_and(|attempted| attempted.elapsed() < RECOVERY_INTERVAL) {
                return false;
            }
            *last = Some(Instant::now());
        }
        match self.inner.write_queued(None, self.inner.deadline()) {
            Ok(_) => {
                self.inner.mark_healthy();
                true
            }
            Err(error) => {
                if !matches!(error, Error::LedgerBusy(_)) {
                    self.inner.mark_fault(&error);
                }
                false
            }
        }
    }

    pub fn committed_credits(&self) -> u64 {
        self.inner.committed_from(self.snapshot().credits)
    }

    pub fn queued_credits(&self) -> u64 {
        self.inner.queued_credits()
    }

    pub fn queued_oldest_secs(&self) -> Option<u64> {
        let oldest = guard(&self.inner.queue)
            .iter()
            .map(|queued| queued.observed_unix)
            .min()?;
        Some(unix_seconds().saturating_sub(oldest))
    }

    pub fn totals(&self) -> Result<Totals> {
        self.inner
            .with_chain(false, self.inner.deadline(), |chain, _| {
                Ok(chain.cursor.totals.clone())
            })
    }

    pub fn snapshot(&self) -> Totals {
        guard(&self.inner.snapshot).clone()
    }

    pub fn pending(&self) -> u64 {
        self.inner.pending.load(Ordering::Acquire)
    }

    pub fn healthy(&self) -> bool {
        self.inner.healthy.load(Ordering::Acquire)
    }

    pub fn last_fault(&self) -> Option<String> {
        guard(&self.inner.last_fault).clone()
    }

    pub fn lost(&self) -> u64 {
        self.inner.lost.load(Ordering::Acquire)
    }

    pub fn lost_credits(&self) -> u64 {
        self.inner.lost_credits.load(Ordering::Acquire)
    }

    pub fn queued(&self) -> u64 {
        self.inner.queued_len() as u64
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    pub(crate) fn flush(&self) -> Result<()> {
        if self.inner.queued_len() == 0 {
            return Ok(());
        }
        match self.inner.write_queued(None, self.inner.deadline()) {
            Ok(_) => {
                self.inner.mark_healthy();
                Ok(())
            }
            Err(error) => {
                if !matches!(error, Error::LedgerBusy(_)) {
                    self.inner.mark_fault(&error);
                }
                Err(error)
            }
        }
    }
}

impl Inner {
    fn deadline(&self) -> Instant {
        Instant::now() + self.lock_wait
    }

    fn with_chain<T>(
        &self,
        exclusive: bool,
        deadline: Instant,
        work: impl FnOnce(&mut ChainState, &File) -> Result<T>,
    ) -> Result<T> {
        let gate = Gate::open(&self.path, exclusive, deadline)?;
        let mut chain = guard(&self.chain);
        chain.sync_with(&gate.file, &self.path, exclusive)?;
        self.publish(&chain.cursor.totals);
        let outcome = work(&mut chain, &gate.file);
        self.publish(&chain.cursor.totals);
        outcome
    }

    fn write_queued(&self, own: Option<Queued>, deadline: Instant) -> Result<Option<LedgerRow>> {
        let mut own = own;
        let has_own = own.is_some();
        let outcome = self.with_chain(true, deadline, |chain, file| {
            let mut batch = self.take_queued();
            batch.extend(own.take());
            if batch.is_empty() {
                return Ok(None);
            }
            let report = chain.write_batch(file, &self.path, batch, self.next_fault());
            let mut unwritten = Vec::new();
            let mut last: Option<Result<LedgerRow>> = None;
            for item in report.items {
                match item {
                    Written::Row(row) => last = Some(Ok(row)),
                    Written::Rejected(error, credits) => {
                        self.count_lost(credits);
                        tracing::error!(%error, "a call could not be encoded as a ledger row and was not recorded");
                        last = Some(Err(error));
                    }
                    Written::Unwritten(queued) => {
                        unwritten.push(queued);
                        last = None;
                    }
                }
            }
            self.restore(unwritten);
            if let Some(failure) = report.failure {
                return Err(failure);
            }
            if !has_own {
                return Ok(None);
            }
            match last {
                Some(written) => written.map(Some),
                None => Err(Error::Ledger("no ledger row was written".into())),
            }
        });
        if let Some(queued) = own.take() {
            self.enqueue(queued);
        }
        outcome
    }

    #[cfg(test)]
    fn next_fault(&self) -> WriteFault {
        guard(&self.faults).pop_front().unwrap_or_default()
    }

    #[cfg(not(test))]
    const fn next_fault(&self) -> WriteFault {
        WriteFault::None
    }

    fn mark_fault(&self, error: &Error) {
        self.healthy.store(false, Ordering::Release);
        *guard(&self.last_fault) = Some(error.to_string());
    }

    fn mark_healthy(&self) {
        self.healthy.store(true, Ordering::Release);
        *guard(&self.last_fault) = None;
    }

    fn committed_from(&self, chained: u64) -> u64 {
        chained.saturating_add(self.queued_credits())
    }

    fn queued_credits(&self) -> u64 {
        guard(&self.queue)
            .iter()
            .map(|queued| u64::from(record_credits(&queued.record)))
            .fold(0u64, u64::saturating_add)
    }

    fn queued_len(&self) -> usize {
        guard(&self.queue).len()
    }

    fn count_lost(&self, credits: u32) {
        self.lost.fetch_add(1, Ordering::AcqRel);
        self.lost_credits
            .fetch_add(u64::from(credits), Ordering::AcqRel);
    }

    fn enqueue(&self, item: Queued) {
        {
            let mut queue = guard(&self.queue);
            if queue.len() >= QUEUE_CAPACITY
                && let Some(dropped) = queue.pop_front()
            {
                self.count_lost(record_credits(&dropped.record));
                tracing::error!(
                    lost = self.lost.load(Ordering::Acquire),
                    "the ledger queue is full; the oldest waiting row was dropped"
                );
            }
            queue.push_back(item);
        }
        self.wake_flusher();
    }

    fn restore(&self, batch: Vec<Queued>) {
        if batch.is_empty() {
            return;
        }
        {
            let mut queue = guard(&self.queue);
            for item in batch.into_iter().rev() {
                queue.push_front(item);
            }
            while queue.len() > QUEUE_CAPACITY {
                if let Some(dropped) = queue.pop_front() {
                    self.count_lost(record_credits(&dropped.record));
                }
            }
        }
        self.wake_flusher();
    }

    fn take_queued(&self) -> Vec<Queued> {
        guard(&self.queue).drain(..).collect()
    }

    fn settle(&self, credits: u32) {
        let delta = u64::from(credits);
        let mut held = self.pending.load(Ordering::Acquire);
        loop {
            match self.pending.compare_exchange_weak(
                held,
                held.saturating_sub(delta),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(current) => held = current,
            }
        }
    }

    fn publish(&self, totals: &Totals) {
        *guard(&self.snapshot) = totals.clone();
    }

    fn wake_flusher(&self) {
        if self.weak_self.strong_count() == 0 || self.flusher.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak_self = self.weak_self.clone();
        let exit = FlusherExit {
            flusher: Arc::clone(&self.flusher),
        };
        let spawned = std::thread::Builder::new()
            .name("ownserp-ledger-flush".to_owned())
            .spawn(move || {
                let _exit = exit;
                flush_until_empty(&weak_self);
            });
        if let Err(error) = spawned {
            self.flusher.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start the ledger retry thread; queued rows wait for the next write");
        }
    }
}

struct FlusherExit {
    flusher: Arc<AtomicBool>,
}

impl Drop for FlusherExit {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.flusher.store(false, Ordering::Release);
            tracing::error!(
                "the ledger retry thread panicked; queued rows wait for the next write, which starts a new one"
            );
        }
    }
}

fn flush_until_empty(weak_self: &Weak<Inner>) {
    let mut delay = FLUSH_FIRST_RETRY;
    loop {
        std::thread::sleep(delay);
        let Some(inner) = weak_self.upgrade() else {
            return;
        };
        if inner.queued_len() > 0 {
            match inner.write_queued(None, Instant::now() + FLUSH_LOCK_WAIT) {
                Ok(_) => inner.mark_healthy(),
                Err(Error::LedgerBusy(_)) => {}
                Err(error) => inner.mark_fault(&error),
            }
        }
        if inner.queued_len() == 0 {
            inner.flusher.store(false, Ordering::Release);
            if inner.queued_len() == 0 || inner.flusher.swap(true, Ordering::AcqRel) {
                return;
            }
        }
        drop(inner);
        delay = delay.saturating_mul(2).min(FLUSH_MAX_RETRY);
    }
}

impl ChainState {
    fn sync_with(&mut self, file: &File, path: &Path, repair: bool) -> Result<()> {
        let identity = file_identity(file)?;
        if identity != self.identity {
            let mut cursor = load_chain(file, path)?;
            settle_tail(file, path, &mut cursor, repair)?;
            lock_down_file(path, file)?;
            self.cursor = cursor;
            self.identity = identity;
            return Ok(());
        }
        self.catch_up(file, path, repair)
    }

    fn catch_up(&mut self, file: &File, path: &Path, repair: bool) -> Result<()> {
        let file_len = file_len(file)?;
        if file_len < self.cursor.offset {
            return Err(Error::Ledger(format!(
                "the ledger at {} is shorter than the part this process already read; restore it or start a fresh one",
                path.display()
            )));
        }
        if file_len == self.cursor.offset {
            return Ok(());
        }
        let mut next = self.cursor.clone();
        let mut previous = next.last_hash.clone();
        let (_, valid_end) = read_rows(file, path, next.offset, false, |row| {
            let expected = chain_hash(&previous, row);
            if row.hash != expected || row.prev != previous {
                return Err(Error::Ledger(format!(
                    "hash chain broken at sequence {} in {}",
                    row.seq,
                    path.display()
                )));
            }
            previous.clone_from(&row.hash);
            next.seq = row.seq;
            accumulate(&mut next.totals, row);
            Ok(())
        })?;
        next.offset = valid_end;
        next.last_hash = previous;
        settle_tail(file, path, &mut next, repair)?;
        self.cursor = next;
        Ok(())
    }

    fn write_batch(
        &mut self,
        file: &File,
        path: &Path,
        batch: Vec<Queued>,
        fault: WriteFault,
    ) -> BatchReport {
        let start = self.cursor.offset;
        let mut seq = self.cursor.seq;
        let mut previous = self.cursor.last_hash.clone();
        let mut lines = String::new();
        let mut slots: Vec<std::result::Result<(Queued, LedgerRow), (Error, u32)>> =
            Vec::with_capacity(batch.len());
        for queued in batch {
            match encode_row(&queued, seq.saturating_add(1), &previous) {
                Ok((row, line)) => {
                    seq = row.seq;
                    previous.clone_from(&row.hash);
                    lines.push_str(&line);
                    slots.push(Ok((queued, row)));
                }
                Err(error) => {
                    let credits = record_credits(&queued.record);
                    slots.push(Err((error, credits)));
                }
            }
        }
        let encoded: Vec<&LedgerRow> = slots
            .iter()
            .filter_map(|slot| slot.as_ref().ok().map(|(_, row)| row))
            .collect();
        let mut failure = None;
        let mut kept = encoded.len();
        if !lines.is_empty() {
            match append_and_sync(file, lines.as_bytes(), fault) {
                Ok(()) => {
                    for row in &encoded {
                        accumulate(&mut self.cursor.totals, row);
                    }
                    self.cursor.seq = seq;
                    self.cursor.last_hash = previous;
                    self.cursor.offset = start.saturating_add(lines.len() as u64);
                }
                Err(source) => {
                    kept = undo_failed_write(file, path, start, &encoded, fault);
                    failure = Some(Error::Io {
                        context: "writing and syncing the ledger",
                        source,
                    });
                }
            }
        }
        let mut position = 0usize;
        let items = slots
            .into_iter()
            .map(|slot| match slot {
                Err((error, credits)) => Written::Rejected(error, credits),
                Ok((queued, row)) => {
                    let on_disk = position < kept;
                    position = position.saturating_add(1);
                    if on_disk {
                        Written::Row(row)
                    } else {
                        Written::Unwritten(queued)
                    }
                }
            })
            .collect();
        BatchReport { items, failure }
    }
}

fn encode_row(queued: &Queued, seq: u64, previous: &str) -> Result<(LedgerRow, String)> {
    let record = &queued.record;
    let mut row = LedgerRow {
        seq,
        ts_unix: queued.observed_unix,
        tool: record.tool.clone(),
        endpoint: record.endpoint.clone(),
        args_hash: record.args_hash.clone(),
        credits_estimated: record.credits_estimated,
        credits_actual: record.credits_actual,
        batch_multiplier: record.batch_multiplier,
        duration_ms: record.duration_ms,
        status: record.status.clone(),
        response_bytes: record.response_bytes,
        tokens: record.tokens,
        tokens_saved: record.tokens_saved,
        cache_hit: record.cache_hit,
        v: LEDGER_VERSION,
        prev: previous.to_owned(),
        hash: String::new(),
    };
    row.hash = chain_hash(previous, &row);
    let mut line = serde_json::to_string(&row).map_err(|error| Error::Json {
        context: "encoding a ledger row",
        source: error,
    })?;
    line.push('\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(Error::Ledger(format!(
            "a ledger row of {} bytes passes the {MAX_LINE_BYTES} byte cap, so the call was not recorded",
            line.len()
        )));
    }
    Ok((row, line))
}

fn append_and_sync(file: &File, bytes: &[u8], fault: WriteFault) -> std::io::Result<()> {
    let mut writer = file;
    writer.write_all(bytes)?;
    if fault.fails_sync() {
        return Err(std::io::Error::other("injected sync failure"));
    }
    writer.sync_data()
}

fn undo_failed_write(
    file: &File,
    path: &Path,
    start: u64,
    rows: &[&LedgerRow],
    fault: WriteFault,
) -> usize {
    let truncated = if fault.fails_truncate() {
        Err(std::io::Error::other("injected truncate failure"))
    } else {
        file.set_len(start)
    };
    if let Err(error) = truncated {
        tracing::error!(%error, "could not take back a ledger write that failed to sync");
    }
    let Ok(len) = file.metadata().map(|metadata| metadata.len()) else {
        return rows.len();
    };
    if len <= start {
        return 0;
    }
    let mut kept = 0usize;
    let _ = read_rows(file, path, start, false, |row| {
        if rows.get(kept).is_some_and(|ours| ours.hash == row.hash) {
            kept = kept.saturating_add(1);
            Ok(())
        } else {
            Err(Error::Ledger(
                "a row on disk is not one this batch wrote".into(),
            ))
        }
    });
    kept
}

struct Gate {
    file: File,
}

impl Gate {
    fn open(path: &Path, exclusive: bool, deadline: Instant) -> Result<Self> {
        for _ in 0..=MAX_RELOADS {
            ensure_regular_file(path)?;
            let file = open_ledger_file(path)?;
            ensure_same_file(path, &file)?;
            wait_for_lock(&file, path, deadline, exclusive)?;
            let gate = Self { file };
            if file_matches(path, &gate.file)? {
                return Ok(gate);
            }
        }
        Err(Error::Ledger(format!(
            "the ledger at {} keeps being replaced; stop whatever is rotating it",
            path.display()
        )))
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn guard<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guarded) => guarded,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn record_credits(record: &CallRecord) -> u32 {
    record.credits_actual.unwrap_or(record.credits_estimated)
}

pub fn args_key_path(ledger_dir: &Path) -> PathBuf {
    ledger_dir.join(ARGS_KEY_FILE)
}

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
        valid_prefix(file, path)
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

pub fn remove(ledger_dir: &Path) -> (Vec<PathBuf>, Option<Error>) {
    let mut removed = Vec::new();
    let candidates = match removable_files(ledger_dir) {
        Ok(candidates) => candidates,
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
    (removed, first_error)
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
    name == LEDGER_FILE
        || name == ARGS_KEY_FILE
        || name.starts_with("args.key.")
        || (name.starts_with("calls-") && name.ends_with(".jsonl"))
}

fn open_for_rotate(path: &Path) -> Result<File> {
    if !path.exists() {
        return Err(Error::Ledger(format!(
            "no ledger at {} to rotate",
            path.display()
        )));
    }
    ensure_regular_file(path)?;
    let mut options = OpenOptions::new();
    options.read(true).append(true);
    no_follow(&mut options);
    let file = options.open(path).map_err(io("opening the ledger"))?;
    ensure_same_file(path, &file)?;
    Ok(file)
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

fn inspect_within(path: &Path, wait: Duration) -> LedgerInspection {
    let found = match std::fs::symlink_metadata(path) {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return LedgerInspection::report(LedgerState::Absent, 0, "no ledger file exists yet");
        }
        Err(error) => {
            return LedgerInspection::report(
                LedgerState::NotRegular,
                0,
                format!("the ledger's file type cannot be read: {error}"),
            );
        }
    };
    if found.file_type().is_symlink() {
        return LedgerInspection::report(
            LedgerState::NotRegular,
            0,
            "the ledger path is a symbolic link",
        );
    }
    if !found.is_file() {
        return LedgerInspection::report(
            LedgerState::NotRegular,
            0,
            "the ledger path is not a regular file",
        );
    }
    let file = match open_read_only(path) {
        Ok(file) => file,
        Err(error) => {
            return LedgerInspection::report(
                LedgerState::NotRegular,
                0,
                format!("the ledger cannot be opened for reading: {error}"),
            );
        }
    };
    if !matches!(file_matches(path, &file), Ok(true)) {
        return LedgerInspection::report(
            LedgerState::NotRegular,
            0,
            "the ledger changed while it was opened",
        );
    }
    match wait_for_lock(&file, path, Instant::now() + wait, false) {
        Ok(()) => {}
        Err(Error::LedgerBusy(_)) => {
            return LedgerInspection::report(
                LedgerState::Busy,
                0,
                format!(
                    "another process held the ledger lock for the whole {} ms wait",
                    wait.as_millis()
                ),
            );
        }
        Err(error) => {
            return LedgerInspection::report(
                LedgerState::Busy,
                0,
                format!("the file system refused a lock on the ledger: {error}"),
            );
        }
    }
    let classified = classify(&file);
    let _ = file.unlock();
    match classified {
        Ok((state, rows, detail)) => LedgerInspection::report(state, rows, detail),
        Err(error) => LedgerInspection::report(
            LedgerState::NotRegular,
            0,
            format!("the ledger could not be read: {error}"),
        ),
    }
}

fn classify(file: &File) -> Result<(LedgerState, u64, String)> {
    let mut seeker = file;
    seeker
        .seek(SeekFrom::Start(0))
        .map_err(io("reading the ledger"))?;
    let mut reader = BufReader::new(file);
    let mut previous = String::from(GENESIS);
    let mut rows = 0u64;
    loop {
        let line = match read_line_capped(&mut reader) {
            Ok(Some(line)) => line,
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
        let terminated = line.last() == Some(&b'\n');
        let body = line.strip_suffix(b"\n").unwrap_or(line.as_slice());
        let text = String::from_utf8_lossy(body);
        if text.trim().is_empty() {
            if terminated {
                continue;
            }
            return Ok(partial_tail(rows, false));
        }
        let Ok(row) = serde_json::from_str::<LedgerRow>(&text) else {
            if !terminated {
                return Ok(partial_tail(rows, false));
            }
            return Ok(broken_line(
                rows,
                false,
                format!("line {} is not a ledger row", rows.saturating_add(1)),
            ));
        };
        if row.v > LEDGER_VERSION {
            return Ok((
                LedgerState::NewerFormat,
                rows,
                format!(
                    "row {} is ledger format version {}, newer than this binary supports ({LEDGER_VERSION})",
                    row.seq, row.v
                ),
            ));
        }
        let linked = row.seq == rows.saturating_add(1)
            && row.prev == previous
            && row.hash == chain_hash(&previous, &row);
        if !terminated {
            return Ok(partial_tail(rows, linked));
        }
        if !linked {
            return Ok(broken_line(
                rows,
                true,
                format!("the hash chain breaks at sequence {}", row.seq),
            ));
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

fn partial_tail(rows: u64, linked: bool) -> (LedgerState, u64, String) {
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

fn broken_line(rows: u64, parsed: bool, detail: String) -> (LedgerState, u64, String) {
    if rows == 0 && !parsed {
        return (LedgerState::Foreign, 0, detail);
    }
    (
        LedgerState::DamagedChain,
        rows,
        format!("{rows} good rows, then {detail}"),
    )
}

fn valid_prefix(file: &File, _path: &Path) -> Result<u64> {
    let mut seeker = file;
    seeker
        .seek(SeekFrom::Start(0))
        .map_err(io("reading the ledger"))?;
    let mut reader = BufReader::new(file);
    let mut previous = String::from(GENESIS);
    let mut expected = 1u64;
    let mut valid = 0u64;
    loop {
        let line = match read_line_capped(&mut reader) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => break,
            Err(source) => {
                return Err(Error::Io {
                    context: "reading the ledger",
                    source,
                });
            }
        };
        let terminated = line.last() == Some(&b'\n');
        let body = line.strip_suffix(b"\n").unwrap_or(line.as_slice());
        let text = String::from_utf8_lossy(body);
        if text.trim().is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<LedgerRow>(&text) else {
            break;
        };
        if !terminated
            || row.seq != expected
            || row.prev != previous
            || row.hash != chain_hash(&previous, &row)
        {
            break;
        }
        expected = expected.saturating_add(1);
        previous = row.hash;
        valid = valid.saturating_add(1);
    }
    Ok(valid)
}

fn read_line_capped<R: std::io::BufRead>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let (used, found) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                return Ok(if line.is_empty() { None } else { Some(line) });
            }
            let found = available.iter().position(|byte| *byte == b'\n');
            let used = found.map_or(available.len(), |index| index.saturating_add(1));
            if line.len().saturating_add(used) > MAX_LINE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("a ledger line passes the {MAX_LINE_BYTES} byte cap"),
                ));
            }
            let chunk = match available.get(..used) {
                Some(chunk) => chunk,
                None => available,
            };
            line.extend_from_slice(chunk);
            (used, found.is_some())
        };
        reader.consume(used);
        if found {
            return Ok(Some(line));
        }
    }
}

fn line_error(error: std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::InvalidData {
        Error::Ledger(error.to_string())
    } else {
        Error::Io {
            context: "reading the ledger",
            source: error,
        }
    }
}

fn read_rows<F>(file: &File, path: &Path, start: u64, strict: bool, visit: F) -> Result<(u64, u64)>
where
    F: FnMut(&LedgerRow) -> Result<()>,
{
    let mut seeker = file;
    seeker
        .seek(SeekFrom::Start(start))
        .map_err(io("reading the ledger"))?;
    let mut reader = BufReader::new(file);
    let (rows, valid_len) = walk_reader(&mut reader, path, strict, visit)?;
    Ok((rows, start.saturating_add(valid_len)))
}

fn load_chain(file: &File, path: &Path) -> Result<Cursor> {
    let mut cursor = Cursor::genesis();
    let mut previous = String::from(GENESIS);
    let (_, valid_end) = read_rows(file, path, 0, false, |row| {
        let expected = chain_hash(&previous, row);
        if row.hash != expected || row.prev != previous {
            return Err(Error::Ledger(format!(
                "hash chain broken at sequence {} in {}",
                row.seq,
                path.display()
            )));
        }
        previous.clone_from(&row.hash);
        cursor.seq = row.seq;
        cursor.last_hash.clone_from(&row.hash);
        accumulate(&mut cursor.totals, row);
        Ok(())
    })?;
    cursor.offset = valid_end;
    Ok(cursor)
}

fn count_chain(file: &File, path: &Path) -> Result<u64> {
    let mut previous = String::from(GENESIS);
    let mut expected_seq = 1u64;
    let (rows, _) = read_rows(file, path, 0, true, |row| {
        if row.seq != expected_seq {
            return Err(Error::Ledger(format!(
                "sequence {} follows {}, which leaves a gap",
                row.seq,
                expected_seq.saturating_sub(1)
            )));
        }
        expected_seq = expected_seq.saturating_add(1);
        if row.prev != previous {
            return Err(Error::Ledger(format!(
                "prev link mismatch at sequence {}",
                row.seq
            )));
        }
        let expected = chain_hash(&previous, row);
        if row.hash != expected {
            return Err(Error::Ledger(format!(
                "hash mismatch at sequence {}",
                row.seq
            )));
        }
        previous.clone_from(&row.hash);
        Ok(())
    })?;
    Ok(rows)
}

fn walk_reader<R, F>(reader: &mut R, path: &Path, strict: bool, mut visit: F) -> Result<(u64, u64)>
where
    R: std::io::BufRead,
    F: FnMut(&LedgerRow) -> Result<()>,
{
    let mut consumed = 0u64;
    let mut rows = 0u64;
    let mut valid_len = 0u64;
    loop {
        let Some(line) = read_line_capped(reader).map_err(line_error)? else {
            break;
        };
        let read = line.len();
        if read == 0 {
            break;
        }
        consumed = consumed.saturating_add(read as u64);
        let terminated = line.last() == Some(&b'\n');
        let body = line.strip_suffix(b"\n").unwrap_or(line.as_slice());
        let text = String::from_utf8_lossy(body);
        if text.trim().is_empty() {
            if terminated {
                valid_len = consumed;
            }
            continue;
        }
        match serde_json::from_str::<LedgerRow>(&text) {
            Ok(row) if terminated => {
                check_version(&row, path)?;
                visit(&row)?;
                rows = rows.saturating_add(1);
                valid_len = consumed;
            }
            Ok(row) => {
                check_version(&row, path)?;
                if strict {
                    return Err(Error::Ledger(format!(
                        "{} ends with an unterminated line",
                        file_label(path)
                    )));
                }
                tracing::warn!(
                    path = %path.display(),
                    "ignoring an unterminated final ledger line left by an interrupted write"
                );
                break;
            }
            Err(error) => {
                if !terminated {
                    if strict {
                        return Err(Error::Ledger(format!(
                            "{} ends with a partial line",
                            file_label(path)
                        )));
                    }
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "ignoring a partial final ledger line left by an interrupted write"
                    );
                    break;
                }
                return Err(Error::Ledger(format!("unreadable ledger line: {error}")));
            }
        }
    }
    Ok((rows, valid_len))
}

fn check_version(row: &LedgerRow, path: &Path) -> Result<()> {
    if row.v > LEDGER_VERSION {
        return Err(Error::Ledger(format!(
            "{} is ledger format version {}, newer than this binary supports ({LEDGER_VERSION}); upgrade ownserp to read it",
            file_label(path),
            row.v
        )));
    }
    Ok(())
}

fn settle_tail(file: &File, path: &Path, cursor: &mut Cursor, repair: bool) -> Result<()> {
    let file_len = file_len(file)?;
    if file_len <= cursor.offset {
        return Ok(());
    }
    let tail = linked_tail(file, path, cursor)?;
    if !repair {
        if cursor.offset == 0 && tail.is_none() {
            return Err(not_a_ledger(path));
        }
        return Ok(());
    }
    if let Some((row, tail_len)) = tail {
        let mut writer = file;
        writer
            .write_all(b"\n")
            .and_then(|()| writer.sync_data())
            .map_err(io("repairing the ledger's final row"))?;
        tracing::warn!(
            path = %path.display(),
            "kept a complete final ledger row that only lacked its newline"
        );
        cursor.offset = cursor.offset.saturating_add(tail_len).saturating_add(1);
        cursor.seq = row.seq;
        accumulate(&mut cursor.totals, &row);
        cursor.last_hash = row.hash;
        return Ok(());
    }
    if cursor.offset == 0 {
        return Err(not_a_ledger(path));
    }
    file.set_len(cursor.offset)
        .map_err(io("trimming the ledger's partial final line"))?;
    tracing::warn!(
        path = %path.display(),
        removed = file_len.saturating_sub(cursor.offset),
        "truncated a partial final ledger line before appending"
    );
    Ok(())
}

fn not_a_ledger(path: &Path) -> Error {
    Error::Ledger(format!(
        "{} holds content that is not a ledger; point the ledger at a new file",
        file_label(path)
    ))
}

fn linked_tail(file: &File, path: &Path, cursor: &Cursor) -> Result<Option<(LedgerRow, u64)>> {
    let mut reader = file;
    reader
        .seek(SeekFrom::Start(cursor.offset))
        .map_err(io("reading the ledger"))?;
    let mut tail = Vec::new();
    reader
        .take(MAX_LINE_BYTES.saturating_add(1) as u64)
        .read_to_end(&mut tail)
        .map_err(io("reading the ledger"))?;
    if tail.is_empty() || tail.len() > MAX_LINE_BYTES || tail.contains(&b'\n') {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&tail);
    let Ok(row) = serde_json::from_str::<LedgerRow>(&text) else {
        return Ok(None);
    };
    check_version(&row, path)?;
    if row.seq != cursor.seq.saturating_add(1)
        || row.prev != cursor.last_hash
        || row.hash != chain_hash(&cursor.last_hash, &row)
    {
        return Ok(None);
    }
    Ok(Some((row, tail.len() as u64)))
}

fn prepare_dir(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let existed = parent.exists();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(parent)
        .map_err(io("creating the ledger directory"))?;
    if !existed || parent.starts_with(crate::config::default_data_dir()) {
        lock_down_dir(parent)?;
    }
    Ok(())
}

fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(handle) = File::open(dir)
            && let Err(error) = handle.sync_all()
        {
            tracing::warn!(%error, path = %dir.display(), "could not sync the ledger directory");
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("the ledger")
        .to_owned()
}

fn file_len(file: &File) -> Result<u64> {
    file.metadata()
        .map(|metadata| metadata.len())
        .map_err(io("reading the ledger's metadata"))
}

fn no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The open must not follow a symlink planted between the check and this call.
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed());
    }
    #[cfg(not(unix))]
    let _ = options;
}

fn open_ledger_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(&mut options);
    options.open(path).map_err(io("opening the ledger"))
}

fn open_read_only(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    options.open(path)
}

fn wait_for_lock(file: &File, path: &Path, deadline: Instant, exclusive: bool) -> Result<()> {
    loop {
        let outcome = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match outcome {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {}
            Err(error) => {
                return Err(Error::Io {
                    context: "locking the ledger",
                    source: error.into(),
                });
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::LedgerBusy(format!(
                "{} is held by another process or call",
                file_label(path)
            )));
        }
        std::thread::sleep(LOCK_WAIT_STEP);
    }
}

fn ensure_regular_file(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(Error::Ledger(format!(
                    "{} is a symbolic link; point the ledger at a regular file",
                    path.display()
                )));
            }
            if !metadata.is_file() {
                return Err(Error::Ledger(format!(
                    "{} is not a regular file",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::Ledger(format!(
            "cannot inspect {}: {error}",
            path.display()
        ))),
    }
}

#[cfg(unix)]
fn file_identity(file: &File) -> Result<Option<FileId>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file
        .metadata()
        .map_err(io("reading the ledger's metadata"))?;
    Ok(Some((metadata.dev(), metadata.ino())))
}

#[cfg(not(unix))]
fn file_identity(_file: &File) -> Result<Option<FileId>> {
    Ok(None)
}

#[cfg(unix)]
fn file_matches(path: &Path, file: &File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let opened = file
        .metadata()
        .map_err(|error| Error::Ledger(format!("cannot stat the open ledger: {error}")))?;
    match std::fs::symlink_metadata(path) {
        Ok(on_disk) => {
            if on_disk.file_type().is_symlink() || !on_disk.is_file() {
                return Err(Error::Ledger(format!(
                    "{} is not a regular file; make the ledger directory private and retry",
                    path.display()
                )));
            }
            Ok(opened.dev() == on_disk.dev() && opened.ino() == on_disk.ino())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::Ledger(format!(
            "cannot re-check {}: {error}",
            path.display()
        ))),
    }
}

#[cfg(not(unix))]
fn file_matches(_path: &Path, _file: &File) -> Result<bool> {
    Ok(true)
}

fn ensure_same_file(path: &Path, file: &File) -> Result<()> {
    if file_matches(path, file)? {
        Ok(())
    } else {
        Err(Error::Ledger(format!(
            "{} changed while it was opened; make the ledger directory private and retry",
            path.display()
        )))
    }
}

#[cfg(unix)]
fn lock_down_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        Error::Ledger(format!(
            "cannot restrict {} to its owner: {error}",
            path.display()
        ))
    })
}

#[cfg(not(unix))]
fn lock_down_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn lock_down_file(path: &Path, file: &File) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|error| {
            Error::Ledger(format!(
                "cannot restrict {} to its owner: {error}",
                path.display()
            ))
        })
}

#[cfg(not(unix))]
fn lock_down_file(_path: &Path, _file: &File) -> Result<()> {
    Ok(())
}

fn accumulate(totals: &mut Totals, row: &LedgerRow) {
    let credits = u64::from(row.credits_actual.unwrap_or(row.credits_estimated));
    totals.calls = totals.calls.saturating_add(1);
    totals.credits = totals.credits.saturating_add(credits);
    totals.tokens = totals.tokens.saturating_add(row.tokens);
    totals.tokens_saved = totals.tokens_saved.saturating_add(row.tokens_saved);
    if row.cache_hit {
        totals.cache_hits = totals.cache_hits.saturating_add(1);
    }
    let entry = totals.per_tool.entry(row.tool.clone()).or_default();
    entry.calls = entry.calls.saturating_add(1);
    entry.credits = entry.credits.saturating_add(credits);
    entry.tokens = entry.tokens.saturating_add(row.tokens);
    if row.cache_hit {
        entry.cache_hits = entry.cache_hits.saturating_add(1);
    }
}

fn chain_hash(prev: &str, row: &LedgerRow) -> String {
    let mut payload = format!(
        "{prev}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        row.seq,
        row.ts_unix,
        row.tool,
        row.endpoint,
        row.args_hash,
        row.credits_estimated,
        row.credits_actual
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        row.batch_multiplier,
        row.duration_ms,
        row.status,
        row.response_bytes,
        row.tokens,
        row.tokens_saved,
        row.cache_hit,
    );
    if row.v != 0 {
        payload.push('\u{1f}');
        payload.push_str(&row.v.to_string());
    }
    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    hex::encode(hasher.finalize())
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_path(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ownserp-ledger-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("calls.jsonl")
    }

    fn exclusive_holder(path: &Path) -> File {
        let holder = OpenOptions::new()
            .read(true)
            .append(true)
            .open(path)
            .expect("holder");
        holder.try_lock().expect("exclusive lock");
        holder
    }

    fn busy_ledger(path: &Path) -> (Ledger, File) {
        let ledger = Ledger::open_within(path, Duration::from_millis(60)).expect("ledger");
        (ledger, exclusive_holder(path))
    }

    fn open_pair(path: &Path) -> (Ledger, Ledger) {
        (
            Ledger::open(path).expect("first handle"),
            Ledger::open(path).expect("second handle"),
        )
    }

    fn write_rows(path: &Path, count: usize) {
        let ledger = Ledger::open(path).expect("ledger");
        for _ in 0..count {
            ledger.append(record()).expect("append");
        }
    }

    fn append_raw(path: &Path, bytes: &[u8]) {
        let mut file = OpenOptions::new()
            .append(true)
            .open(path)
            .expect("append open");
        file.write_all(bytes).expect("partial write");
    }

    fn inject(ledger: &Ledger, fault: WriteFault) {
        guard(&ledger.inner.faults).push_back(fault);
    }

    fn time_behind_blocked_writer<T>(
        ledger: &Ledger,
        path: &Path,
        measured: impl FnOnce() -> T,
    ) -> (T, Duration) {
        let holder = exclusive_holder(path);
        let writer = {
            let ledger = ledger.clone();
            std::thread::spawn(move || ledger.append(record()))
        };
        std::thread::sleep(Duration::from_millis(250));
        let started = Instant::now();
        let value = measured();
        let elapsed = started.elapsed();
        let _ = holder.unlock();
        assert!(writer.join().expect("join").is_ok());
        (value, elapsed)
    }

    fn clean(path: &Path) {
        if let Some(parent) = path.parent()
            && parent != std::env::temp_dir()
        {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    fn record() -> CallRecord {
        CallRecord {
            tool: "search".to_owned(),
            endpoint: "/search".to_owned(),
            args_hash: "0".repeat(64),
            credits_estimated: 1,
            credits_actual: None,
            batch_multiplier: 1,
            duration_ms: 1,
            status: CallStatus::Ok.to_string(),
            response_bytes: 10,
            tokens: 2,
            tokens_saved: 1,
            cache_hit: false,
        }
    }

    fn record_cost(credits: u32) -> CallRecord {
        let mut priced = record();
        priced.credits_estimated = credits;
        priced
    }

    fn row_with(seq: u64, previous: &str, format_version: u64) -> LedgerRow {
        let mut row = LedgerRow {
            seq,
            ts_unix: 1,
            tool: "search".to_owned(),
            endpoint: "/search".to_owned(),
            args_hash: "0".repeat(64),
            credits_estimated: 1,
            credits_actual: None,
            batch_multiplier: 1,
            duration_ms: 1,
            status: "ok".to_owned(),
            response_bytes: 1,
            tokens: 0,
            tokens_saved: 0,
            cache_hit: false,
            v: format_version,
            prev: previous.to_owned(),
            hash: String::new(),
        };
        row.hash = chain_hash(previous, &row);
        row
    }

    fn line_of(row: &LedgerRow) -> String {
        format!("{}\n", serde_json::to_string(row).expect("row"))
    }

    fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let started = Instant::now();
        while started.elapsed() < limit {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        done()
    }

    #[test]
    fn two_handles_open_on_one_path() {
        let path = fresh_path("shared-open");
        let (first, second) = open_pair(&path);
        assert_eq!(second.totals().expect("totals").calls, 0);
        drop((first, second));
        clean(&path);
    }

    #[test]
    fn rotating_a_damaged_ledger_counts_the_good_prefix_and_archives_it() {
        let path = fresh_path("rotate-damaged");
        write_rows(&path, 2);
        append_raw(&path, b"{not a ledger row\n");
        let (rows, archive) = rotate_damaged(&path).expect("archive the damaged ledger");
        assert_eq!(rows, 2, "both good rows must be counted");
        assert!(!path.exists(), "the live path must move to the archive");
        assert!(archive.exists(), "the archive must exist");
        clean(&path);
    }

    #[test]
    fn rotating_a_newer_format_ledger_as_damaged_is_refused_and_leaves_the_file() {
        let path = fresh_path("rotate-newer");
        let text = line_of(&row_with(1, GENESIS, 2));
        std::fs::write(&path, &text).expect("write");
        let error = rotate_damaged(&path).expect_err("a newer ledger must not be archived");
        assert!(error.to_string().contains("version 2"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            text,
            "the file must stay as it was"
        );
        clean(&path);
    }

    #[test]
    fn interleaved_appends_give_a_contiguous_chain() {
        let path = fresh_path("interleaved");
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
        clean(&path);
    }

    #[test]
    fn totals_include_rows_written_by_another_handle() {
        let path = fresh_path("shared-totals");
        let (first, second) = open_pair(&path);
        first.append(record()).expect("first row");
        second.append(record()).expect("second row");
        second.append(record()).expect("third row");
        assert_eq!(first.totals().expect("first totals").calls, 3);
        assert_eq!(second.totals().expect("second totals").calls, 3);
        drop((first, second));
        clean(&path);
    }

    #[test]
    fn a_budget_spent_through_one_handle_refuses_the_other() {
        let path = fresh_path("shared-budget");
        let (first, second) = open_pair(&path);
        let held = first.reserve(8, 10).expect("reservation");
        first.append(record_cost(8)).expect("append");
        drop(held);
        assert!(
            second.reserve(3, 10).is_err(),
            "8 already written and 3 more passes a budget of 10"
        );
        assert!(second.reserve(2, 10).is_ok(), "2 still fits a budget of 10");
        drop((first, second));
        clean(&path);
    }

    #[test]
    fn eight_threads_append_one_chain() {
        let path = fresh_path("threads");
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
        clean(&path);
    }

    #[test]
    fn rotate_while_a_handle_is_open_starts_a_new_chain() {
        let path = fresh_path("rotate-open");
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
        clean(&path);
    }

    #[test]
    fn a_replaced_file_starts_a_new_chain_on_the_next_read() {
        let path = fresh_path("replaced");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("first row");
        let replacement = path.with_extension("replacement");
        std::fs::write(&replacement, b"").expect("replacement");
        std::fs::rename(&replacement, &path).expect("swap in a new file");
        assert_eq!(ledger.totals().expect("totals").calls, 0);
        assert_eq!(ledger.append(record()).expect("append").seq, 1);
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_snapshot_never_waits_for_the_file_lock() {
        let path = fresh_path("snapshot-fast");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("append");
        let holder = exclusive_holder(&path);
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            let _ = holder.unlock();
        });
        let started = Instant::now();
        let totals = ledger.snapshot();
        let elapsed = started.elapsed();
        assert_eq!(totals.calls, 1);
        assert!(
            elapsed < Duration::from_millis(250),
            "the snapshot waited {elapsed:?} for a held file lock"
        );
        let _ = releaser.join();
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_snapshot_includes_rows_from_another_handle() {
        let path = fresh_path("snapshot-shared");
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
        clean(&path);
    }

    #[test]
    fn a_snapshot_never_waits_for_the_state_mutex() {
        let path = fresh_path("snapshot-mutex");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("append");
        let (totals, elapsed) = time_behind_blocked_writer(&ledger, &path, || ledger.snapshot());
        assert!(
            elapsed < Duration::from_millis(250),
            "the snapshot waited {elapsed:?} behind a thread that holds the state mutex"
        );
        assert_eq!(totals.calls, 1);
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn threads_waiting_for_the_file_lock_do_not_queue_behind_each_other() {
        let path = fresh_path("lock-queue");
        let wait = Duration::from_millis(300);
        let ledger = Ledger::open_within(&path, wait).expect("ledger");
        let holder = exclusive_holder(&path);
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let ledger = ledger.clone();
                std::thread::spawn(move || {
                    let started = Instant::now();
                    let outcome = ledger.totals();
                    (outcome.is_err(), started.elapsed())
                })
            })
            .collect();
        for waiter in waiters {
            let (failed, elapsed) = waiter.join().expect("join");
            assert!(failed, "a held lock must time out");
            assert!(
                elapsed < Duration::from_millis(750),
                "a reader waited {elapsed:?}, past its own {wait:?} bound"
            );
        }
        let _ = holder.unlock();
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn opening_waits_for_an_exclusive_holder() {
        let path = fresh_path("wait");
        Ledger::open(&path).expect("create the file");
        let holder = exclusive_holder(&path);
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || Ledger::open(&path).map(|_| ()))
        };
        std::thread::sleep(Duration::from_millis(250));
        holder.unlock().expect("unlock");
        waiter
            .join()
            .expect("join")
            .expect("the open succeeds once the holder releases");
        clean(&path);
    }

    #[test]
    fn a_lock_held_past_the_limit_fails_with_a_plain_message() {
        let path = fresh_path("timeout");
        Ledger::open(&path).expect("create the file");
        let holder = exclusive_holder(&path);
        let started = Instant::now();
        let outcome = Ledger::open_within(&path, Duration::from_millis(60));
        let elapsed = started.elapsed();
        let message = outcome.expect_err("a held lock must not open").to_string();
        assert!(message.contains("held by another process"), "{message}");
        assert!(
            !message.contains('/'),
            "a client-facing message must not carry a path: {message}"
        );
        assert!(
            elapsed >= Duration::from_millis(60),
            "the wait must respect the limit"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the wait must not hang: {elapsed:?}"
        );
        holder.unlock().expect("unlock");
        clean(&path);
    }

    #[test]
    fn a_busy_ledger_stays_healthy() {
        let path = fresh_path("busy-healthy");
        let (ledger, holder) = busy_ledger(&path);
        let outcome = ledger.append(record());
        let message = outcome.expect_err("a held lock must fail").to_string();
        assert!(message.contains("busy"), "{message}");
        let _ = holder.unlock();
        assert!(ledger.healthy());
        assert!(
            ledger.reserve(1, 100).is_ok(),
            "a busy lock must not latch the ledger as broken"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_rotate_refuses_a_file_replaced_while_it_waited() {
        let path = fresh_path("rotate-race");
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
        clean(&path);
    }

    #[test]
    fn dropping_a_reservation_never_waits_for_the_file_lock() {
        let path = fresh_path("settle-fast");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("append");
        let reservation = ledger.reserve(1, 100).expect("reservation");
        let ((), elapsed) = time_behind_blocked_writer(&ledger, &path, || drop(reservation));
        assert!(
            elapsed < Duration::from_millis(50),
            "dropping a reservation waited {elapsed:?} behind a held file lock"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn an_appended_call_releases_its_share_of_the_budget() {
        let path = fresh_path("settle-on-append");
        let (first, second) = open_pair(&path);
        first.append(record_cost(8)).expect("spend eight");
        let reservation = first.reserve(1, 10).expect("reservation");
        first
            .append_reserved(record_cost(1), Some(reservation.clone()))
            .expect("append the reserved call");
        reservation.disarm();
        drop(reservation);
        assert!(
            second.reserve(1, 10).is_ok(),
            "a call that is already in the chain must not still hold a credit"
        );
        drop((first, second));
        clean(&path);
    }

    #[test]
    fn a_reservation_is_settled_once_when_append_and_drop_both_finish() {
        let path = fresh_path("settle-once");
        let ledger = Ledger::open(&path).expect("ledger");
        let racing = ledger.reserve(5, 100).expect("first reservation");
        let other = ledger.reserve(5, 100).expect("second reservation");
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
        clean(&path);
    }

    #[test]
    fn a_foreign_file_is_refused_instead_of_emptied() {
        let path = fresh_path("foreign");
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
        clean(&path);
    }

    #[test]
    fn verify_reports_a_missing_ledger() {
        let path = fresh_path("verify-missing");
        assert!(
            verify(&path).is_err(),
            "a missing ledger must not pass as zero rows"
        );
        clean(&path);
    }

    #[test]
    fn verify_reports_a_damaged_tail() {
        let path = fresh_path("verify-tail");
        write_rows(&path, 1);
        append_raw(&path, b"{\"seq\":2");
        assert!(
            verify(&path).is_err(),
            "a partial final line must be reported, not skipped"
        );
        clean(&path);
    }

    #[test]
    fn verify_reports_a_gap_in_the_sequence() {
        let path = fresh_path("verify-gap");
        let first = row_with(1, GENESIS, 0);
        let third = row_with(3, &first.hash, 0);
        std::fs::write(&path, format!("{}{}", line_of(&first), line_of(&third))).expect("write");
        assert!(
            verify(&path).is_err(),
            "a gap in the sequence must be refused"
        );
        clean(&path);
    }

    #[test]
    fn a_queued_row_is_written_first_and_keeps_its_time() {
        let path = fresh_path("queue-order");
        let (ledger, holder) = busy_ledger(&path);
        let queued = ledger.append(record());
        assert!(matches!(queued, Err(Error::LedgerBusy(_))), "{queued:?}");
        let _ = holder.unlock();
        let own = ledger.append(record()).expect("append after the queue");
        assert_eq!(own.seq, 2, "the queued row is written first");
        assert_eq!(verify(&path).expect("chain verifies"), 2);
        let text = std::fs::read_to_string(&path).expect("read");
        let first: LedgerRow =
            serde_json::from_str(text.lines().next().expect("first row")).expect("row");
        assert!(
            first.ts_unix <= own.ts_unix,
            "the queued row keeps the time it was observed"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_queued_row_counts_against_the_budget() {
        let path = fresh_path("queue-budget");
        let (ledger, holder) = busy_ledger(&path);
        assert!(ledger.append(record()).is_err());
        let _ = holder.unlock();
        assert!(
            ledger.reserve(1, 1).is_err(),
            "a queued credit is still going to be spent"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn dropping_the_last_handle_flushes_the_queue() {
        let path = fresh_path("queue-flush");
        let (ledger, holder) = busy_ledger(&path);
        assert!(ledger.append(record()).is_err());
        let _ = holder.unlock();
        drop(ledger);
        assert_eq!(verify(&path).expect("the queue must be flushed on drop"), 1);
        clean(&path);
    }

    #[test]
    fn a_queued_row_is_retried_in_the_background() {
        let path = fresh_path("queue-retry");
        let (ledger, holder) = busy_ledger(&path);
        assert!(ledger.append(record()).is_err());
        assert_eq!(ledger.queued(), 1);
        assert!(ledger.queued_oldest_secs().is_some());
        let _ = holder.unlock();
        assert!(
            wait_until(Duration::from_secs(5), || ledger.queued() == 0),
            "the queued row must be written without another call"
        );
        assert_eq!(ledger.queued_oldest_secs(), None);
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_full_queue_counts_the_dropped_row_as_lost() {
        let path = fresh_path("queue-full");
        let (ledger, holder) = busy_ledger(&path);
        for _ in 0..=QUEUE_CAPACITY {
            ledger.inner.enqueue(Queued {
                record: record_cost(2),
                observed_unix: unix_seconds(),
            });
        }
        assert_eq!(ledger.lost(), 1);
        assert_eq!(ledger.lost_credits(), 2);
        let _ = holder.unlock();
        let message = ledger
            .reserve(1, 10_000)
            .expect_err("a lost row must stop budget checks")
            .to_string();
        assert!(message.contains("could not be recorded"), "{message}");
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn two_handles_can_reserve_at_once_within_one_ceiling() {
        let path = fresh_path("overshoot");
        let (first, second) = open_pair(&path);
        assert!(first.reserve(8, 10).is_ok());
        assert!(
            second.reserve(8, 10).is_ok(),
            "a reservation held in one process is invisible to the other"
        );
        drop((first, second));
        clean(&path);
    }

    #[test]
    fn a_partial_final_line_is_removed_on_open() {
        let path = fresh_path("trim");
        write_rows(&path, 1);
        let complete = std::fs::metadata(&path).expect("stat").len();
        append_raw(&path, b"{\"seq\":2");
        let ledger = Ledger::open(&path).expect("reopen past a partial tail");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        assert_eq!(
            std::fs::metadata(&path).expect("stat").len(),
            complete,
            "the partial line must be gone"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn an_unencodable_call_is_counted_lost_and_blocks_further_reservations() {
        let path = fresh_path("unhealthy");
        let ledger = Ledger::open(&path).expect("ledger");
        let mut broken = record_cost(4);
        broken.tool = "a".repeat(MAX_LINE_BYTES + 1);
        assert!(ledger.append(broken).is_err());
        assert_eq!(
            ledger.queued(),
            0,
            "a row that can never be written is not queued"
        );
        assert_eq!((ledger.lost(), ledger.lost_credits()), (1, 4));
        let message = ledger
            .reserve(1, 100)
            .expect_err("a ledger that lost a call must refuse a new reservation")
            .to_string();
        assert!(message.contains("1 earlier calls (4 credits)"), "{message}");
        assert!(
            ledger.append(record()).is_ok(),
            "later calls are still recorded"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_failed_sync_takes_the_rows_back_and_writes_them_once() {
        let path = fresh_path("sync-undo");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("first row");
        let before = std::fs::metadata(&path).expect("stat").len();
        inject(&ledger, WriteFault::Sync);
        assert!(
            ledger.append(record()).is_err(),
            "a failed sync must fail the append"
        );
        assert_eq!(std::fs::metadata(&path).expect("stat").len(), before);
        assert_eq!(ledger.queued(), 1, "the unsynced row waits in the queue");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        ledger.append(record()).expect("third row");
        assert_eq!(
            verify(&path).expect("chain verifies"),
            3,
            "no row may be written twice"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_failed_sync_that_cannot_be_taken_back_is_not_queued_again() {
        let path = fresh_path("sync-kept");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("first row");
        inject(&ledger, WriteFault::SyncAndTruncate);
        assert!(ledger.append(record()).is_err());
        assert_eq!(
            ledger.queued(),
            0,
            "a row already on disk must not be queued again"
        );
        ledger.append(record()).expect("third row");
        assert_eq!(
            verify(&path).expect("chain verifies"),
            3,
            "no row may be written twice"
        );
        assert_eq!(ledger.totals().expect("totals").calls, 3);
        drop(ledger);
        clean(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_record_is_queued_when_the_ledger_cannot_be_opened() {
        use std::os::unix::fs::symlink;
        let path = fresh_path("queued-on-open");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("first row");
        let saved = path.with_extension("saved");
        std::fs::rename(&path, &saved).expect("move the ledger aside");
        symlink(&saved, &path).expect("plant a link");
        assert!(ledger.append(record()).is_err());
        assert_eq!(ledger.queued(), 1, "the record must wait, not vanish");
        assert_eq!(ledger.lost(), 0);
        std::fs::remove_file(&path).expect("remove the link");
        std::fs::rename(&saved, &path).expect("restore the ledger");
        ledger.append(record()).expect("append after the fix");
        assert_eq!(verify(&path).expect("chain verifies"), 3);
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_latched_ledger_heals_once_a_write_succeeds() {
        let path = fresh_path("heal");
        let ledger = Ledger::open(&path).expect("ledger");
        inject(&ledger, WriteFault::Sync);
        assert!(ledger.append(record()).is_err());
        assert!(!ledger.healthy());
        let fault = ledger.last_fault().expect("the fault text is kept");
        assert!(fault.contains("syncing"), "{fault}");
        assert!(
            ledger.reserve(1, 100).is_ok(),
            "reserve heals the ledger first"
        );
        assert!(ledger.healthy());
        assert_eq!(ledger.last_fault(), None);
        assert_eq!(ledger.queued(), 0, "the heal flushes the queue");
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        drop(ledger);
        clean(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_heal_is_tried_at_most_once_per_interval() {
        use std::os::unix::fs::symlink;
        let path = fresh_path("heal-rate");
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
        std::thread::sleep(RECOVERY_INTERVAL + Duration::from_millis(100));
        assert!(ledger.recover_if_unhealthy());
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_damaged_chain_seen_by_reserve_marks_the_ledger_unhealthy() {
        let path = fresh_path("reserve-fault");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        append_raw(&path, b"{not a row}\n");
        assert!(ledger.reserve(1, 100).is_err());
        assert!(
            !ledger.healthy(),
            "a fault found by reserve must show in readiness"
        );
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn committed_credits_count_actual_credits_and_the_queue() {
        let path = fresh_path("committed");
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
        clean(&path);
    }

    #[test]
    fn the_last_handle_flushes_under_the_lock_while_another_writer_runs() {
        for round in 0..5 {
            let path = fresh_path(&format!("drop-lock-{round}"));
            let ledger = Ledger::open(&path).expect("ledger");
            for _ in 0..3 {
                ledger.inner.enqueue(Queued {
                    record: record(),
                    observed_unix: unix_seconds(),
                });
            }
            let writer = {
                let path = path.clone();
                std::thread::spawn(move || {
                    let other = Ledger::open(&path).expect("other handle");
                    for _ in 0..20 {
                        other.append(record()).expect("append");
                    }
                })
            };
            drop(ledger);
            writer.join().expect("join");
            assert_eq!(verify(&path).expect("one unbroken chain"), 23);
            clean(&path);
        }
    }

    #[test]
    fn a_reservation_holds_the_budget_until_it_drops() {
        let path = fresh_path("reserve");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger.reserve(6, 10).expect("first reservation");
        assert!(
            ledger.reserve(6, 10).is_err(),
            "6 plus 6 passes a budget of 10"
        );
        drop(held);
        assert!(ledger.reserve(6, 10).is_ok(), "the budget frees on drop");
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_directory_is_not_a_ledger() {
        let path = fresh_path("dir");
        std::fs::create_dir_all(&path).expect("dir");
        assert!(Ledger::open(&path).is_err());
        assert!(verify(&path).is_err());
        clean(&path);
    }

    #[test]
    fn an_oversized_line_is_refused() {
        let path = fresh_path("longline");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("open");
        file.write_all(&vec![b'a'; MAX_LINE_BYTES + 1])
            .expect("write");
        file.write_all(b"\n").expect("newline");
        drop(file);
        assert!(
            Ledger::open(&path).is_err(),
            "an oversized line must be refused"
        );
        clean(&path);
    }

    #[cfg(unix)]
    #[test]
    fn the_ledger_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = fresh_path("perms");
        let path = root.with_file_name("ledger").join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let file_mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(path.parent().expect("parent"))
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        drop(ledger);
        clean(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_ledger_file_is_refused() {
        use std::os::unix::fs::symlink;
        let link = fresh_path("link");
        let target = link.with_file_name("target");
        std::fs::write(&target, b"x").expect("target");
        symlink(&target, &link).expect("link");
        assert!(
            Ledger::open(&link).is_err(),
            "a symbolic link must be refused"
        );
        clean(&link);
    }

    #[cfg(unix)]
    #[test]
    fn the_open_itself_refuses_a_symbolic_link() {
        use std::os::unix::fs::symlink;
        let link = fresh_path("nofollow");
        let target = link.with_file_name("target");
        std::fs::write(&target, b"").expect("target");
        symlink(&target, &link).expect("link");
        assert!(
            open_ledger_file(&link).is_err(),
            "the no-follow flag must refuse a link even after the type check"
        );
        assert!(open_read_only(&link).is_err());
        clean(&link);
    }

    #[test]
    fn an_unterminated_valid_final_row_is_kept_and_terminated() {
        let path = fresh_path("unterminated");
        write_rows(&path, 2);
        let bytes = std::fs::read(&path).expect("read");
        let trimmed = bytes.strip_suffix(b"\n").expect("newline");
        std::fs::write(&path, trimmed).expect("drop the final newline");

        let ledger = Ledger::open(&path).expect("reopen past an unterminated row");
        assert_eq!(
            ledger.totals().expect("totals").calls,
            2,
            "a row that hashes correctly must be kept, not dropped"
        );
        ledger.append(record()).expect("append after repair");
        drop(ledger);

        let repaired = std::fs::read(&path).expect("read back");
        assert!(
            repaired.ends_with(b"\n"),
            "the kept row must end in a newline"
        );
        assert_eq!(verify(&path).expect("chain still valid"), 3);
        clean(&path);
    }

    #[test]
    fn an_unterminated_first_row_is_kept_on_open() {
        let path = fresh_path("unterminated-first");
        let row = row_with(1, GENESIS, 1);
        std::fs::write(&path, serde_json::to_string(&row).expect("row")).expect("write");
        assert_eq!(Ledger::inspect(&path).state, LedgerState::RepairableTail);
        let ledger =
            Ledger::open(&path).expect("a crash on the first write must not block a start");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        drop(ledger);
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        clean(&path);
    }

    #[test]
    fn a_ledger_row_without_a_version_hashes_exactly_as_before() {
        let mut row = LedgerRow {
            seq: 1,
            ts_unix: 1_700_000_000,
            tool: "search".to_owned(),
            endpoint: "/search".to_owned(),
            args_hash: "a".repeat(64),
            credits_estimated: 1,
            credits_actual: None,
            batch_multiplier: 1,
            duration_ms: 2,
            status: "ok".to_owned(),
            response_bytes: 3,
            tokens: 4,
            tokens_saved: 5,
            cache_hit: false,
            v: 0,
            prev: GENESIS.to_owned(),
            hash: String::new(),
        };
        let unversioned_payload = [
            GENESIS.to_owned(),
            row.seq.to_string(),
            row.ts_unix.to_string(),
            row.tool.clone(),
            row.endpoint.clone(),
            row.args_hash.clone(),
            row.credits_estimated.to_string(),
            "-".to_owned(),
            row.batch_multiplier.to_string(),
            row.duration_ms.to_string(),
            row.status.clone(),
            row.response_bytes.to_string(),
            row.tokens.to_string(),
            row.tokens_saved.to_string(),
            row.cache_hit.to_string(),
        ]
        .join("\u{1f}");
        let mut hasher = Sha256::new();
        hasher.update(unversioned_payload.as_bytes());
        let unversioned_hash = hex::encode(hasher.finalize());
        assert_eq!(
            chain_hash(GENESIS, &row),
            unversioned_hash,
            "a row from before the version field must keep its hash"
        );
        row.v = 1;
        assert_ne!(
            chain_hash(GENESIS, &row),
            unversioned_hash,
            "a versioned row must cover its version"
        );
    }

    #[test]
    fn a_newer_ledger_version_is_refused_by_name() {
        let path = fresh_path("newer-version");
        std::fs::write(&path, line_of(&row_with(1, GENESIS, 2))).expect("write the row");
        let error = match Ledger::open(&path) {
            Ok(_) => panic!("a newer version must be refused"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("version 2"),
            "the refusal must name the version: {error}"
        );
        clean(&path);
    }

    #[test]
    fn a_partial_final_line_does_not_block_reopening() {
        let path = fresh_path("partial");
        write_rows(&path, 1);
        append_raw(&path, b"{\"seq\":2,\"ts_unix\":");

        let ledger = Ledger::open(&path).expect("reopen past a partial tail");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        ledger.append(record()).expect("append after repair");
        drop(ledger);

        let ledger = Ledger::open(&path).expect("second reopen after a repaired tail");
        assert_eq!(ledger.totals().expect("totals").calls, 2);
        assert_eq!(verify(&path).expect("chain still valid"), 2);
        drop(ledger);
        clean(&path);
    }

    #[test]
    fn a_call_status_renders_the_stored_strings() {
        assert_eq!(CallStatus::Ok.to_string(), "ok");
        assert_eq!(CallStatus::Cache.to_string(), "cache");
        let busy = Error::LedgerBusy("held".to_owned());
        assert_eq!(
            String::from(CallStatus::of_error(&busy)),
            "error:ownserp.ledger_fault"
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
    fn every_ledger_state_has_a_next_step_for_every_server_and_budget() {
        let short = Duration::from_millis(60);
        for &state in LedgerState::ALL {
            for serve in [false, true] {
                for budget in [None, Some(100u64)] {
                    let path = fresh_path(&format!("state-{}-{serve}-{budget:?}", state.as_str()));
                    let holder = build_state(state, &path);
                    let inspection = inspect_within(&path, short);
                    assert_eq!(inspection.state, state, "{inspection:?}");
                    assert!(!inspection.next_step.is_empty(), "{state}");
                    assert!(!inspection.detail.is_empty(), "{state}");
                    let offers_archive = inspection.next_step.contains("--archive-damaged");
                    assert_eq!(
                        offers_archive,
                        state == LedgerState::DamagedChain,
                        "{state}: {}",
                        inspection.next_step
                    );
                    if serve {
                        match Ledger::open_within(&path, short) {
                            Ok(ledger) => {
                                assert!(state.is_usable(), "{state} must not open");
                                if let Some(budget) = budget {
                                    ledger.reserve(1, budget).expect("a usable ledger reserves");
                                }
                                drop(ledger);
                            }
                            Err(error) => {
                                assert!(!state.is_usable(), "{state} must open: {error}");
                                assert!(!error.remedy().is_empty(), "{state}");
                            }
                        }
                    }
                    drop(holder);
                    clean(&path);
                }
            }
        }
    }
}
