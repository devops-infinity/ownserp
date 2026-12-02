use std::collections::VecDeque;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

use super::chain::{ChainState, Cursor, WriteFault, Written};
use super::file::{FileId, Gate};
use super::reservations::{Board, Claim, Timing, board_path, new_owner, unix_millis};
use super::{
    BudgetView, CallRecord, CallStatus, LedgerRow, Reservation, Totals, guard, record_credits,
    unix_seconds,
};

const QUEUE_CAPACITY: usize = 256;
const FLUSH_FIRST_RETRY: Duration = Duration::from_millis(500);
const FLUSH_MAX_RETRY: Duration = Duration::from_secs(30);
const FLUSH_LOCK_WAIT: Duration = Duration::from_secs(1);
const STUCK_QUEUE_WARNING: Duration = Duration::from_secs(60);
const ABANDONED_STATUS: CallStatus = CallStatus::Error("ownserp.abandoned");
const ABANDONED_TOOL: &str = "abandoned";
const ROWS_LOST_STATUS: CallStatus = CallStatus::Error("ownserp.rows_lost");
const ROWS_LOST_TOOL: &str = "ledger";

#[derive(Clone, Debug)]
pub(super) struct Queued {
    pub(super) record: CallRecord,
    pub(super) observed_unix: u64,
}

#[derive(Debug, Default)]
pub(super) struct Signal {
    woken: Mutex<bool>,
    ready: Condvar,
}

impl Signal {
    fn wait(&self, limit: Duration) {
        let woken = guard(&self.woken);
        let (mut woken, _) = self
            .ready
            .wait_timeout_while(woken, limit, |woken| !*woken)
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }

    fn wake(&self) {
        *guard(&self.woken) = true;
        self.ready.notify_all();
    }
}

#[derive(Debug)]
pub(super) struct Inner {
    weak_self: Weak<Inner>,
    path: PathBuf,
    owner: String,
    board_path: PathBuf,
    board_dirty: AtomicBool,
    board_fault: Mutex<Option<String>>,
    timing: Timing,
    lock_wait: Duration,
    chain: Mutex<ChainState>,
    snapshot: Mutex<Totals>,
    pending: AtomicU64,
    queue: Mutex<VecDeque<Queued>>,
    lost: AtomicU64,
    lost_credits: AtomicU64,
    lost_marked: AtomicU64,
    healthy: AtomicBool,
    last_fault: Mutex<Option<String>>,
    last_recovery: Mutex<Option<Instant>>,
    pub(super) flusher: Arc<AtomicBool>,
    pub(super) heartbeat: Arc<AtomicBool>,
    heartbeat_signal: Arc<Signal>,
    #[cfg(test)]
    pub(super) faults: Mutex<VecDeque<WriteFault>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.heartbeat_signal.wake();
        if !self.has_work() {
            return;
        }
        if let Err(error) = self.write_queued(None, None, self.deadline()) {
            let unwritten = self.take_queued();
            if unwritten.is_empty() {
                tracing::warn!(
                    %error,
                    "the ledger's reservation file could not be updated at shutdown; its record expires by itself"
                );
                return;
            }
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

impl Inner {
    pub(super) fn new(
        path: PathBuf,
        lock_wait: Duration,
        timing: Timing,
        cursor: Cursor,
        identity: Option<FileId>,
    ) -> Arc<Self> {
        let published = cursor.totals.clone();
        Arc::new_cyclic(|weak_self| Self {
            weak_self: weak_self.clone(),
            owner: new_owner(),
            board_path: board_path(&path),
            board_dirty: AtomicBool::new(false),
            board_fault: Mutex::new(None),
            timing,
            path,
            lock_wait,
            chain: Mutex::new(ChainState { cursor, identity }),
            snapshot: Mutex::new(published),
            pending: AtomicU64::new(0),
            queue: Mutex::new(VecDeque::new()),
            lost: AtomicU64::new(0),
            lost_credits: AtomicU64::new(0),
            lost_marked: AtomicU64::new(0),
            healthy: AtomicBool::new(true),
            last_fault: Mutex::new(None),
            last_recovery: Mutex::new(None),
            flusher: Arc::new(AtomicBool::new(false)),
            heartbeat: Arc::new(AtomicBool::new(false)),
            heartbeat_signal: Arc::new(Signal::default()),
            #[cfg(test)]
            faults: Mutex::new(VecDeque::new()),
        })
    }

    pub(super) fn deadline(&self) -> Instant {
        Instant::now() + self.lock_wait
    }

    pub(super) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(super) fn reserve(&self, credits: u32, budget: u64) -> Result<()> {
        self.with_chain(true, self.deadline(), |chain, file| {
            let board = self.reconcile_board(chain, file)?;
            let others = board.others(&self.owner);
            let held = self.hold(credits, budget, |held_here| {
                BudgetView::new(
                    self.committed_from(chain.cursor.totals.credits),
                    held_here,
                    &others,
                    Some(budget),
                )
            });
            self.publish_board(&board)?;
            held
        })
    }

    fn hold(&self, credits: u32, budget: u64, view: impl Fn(u64) -> BudgetView) -> Result<()> {
        let wanted = u64::from(credits);
        loop {
            let held = self.pending.load(Ordering::Acquire);
            if let Some(refusal) = view(held).refusal(credits, budget) {
                return Err(refusal);
            }
            let swapped = self.pending.compare_exchange_weak(
                held,
                held.saturating_add(wanted),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            if swapped.is_ok() {
                return Ok(());
            }
        }
    }

    pub(super) fn budget_view(&self, budget: Option<u64>) -> Result<BudgetView> {
        self.with_chain(false, self.deadline(), |chain, _| {
            let board = self.read_board()?;
            Ok(BudgetView::new(
                self.committed_from(chain.cursor.totals.credits),
                self.pending.load(Ordering::Acquire),
                &board.others(&self.owner),
                budget,
            ))
        })
    }

    pub(super) fn recovery_due(&self, interval: Duration) -> bool {
        let mut last = guard(&self.last_recovery);
        if (*last).is_some_and(|attempted| attempted.elapsed() < interval) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    pub(super) fn snapshot(&self) -> Totals {
        guard(&self.snapshot).clone()
    }

    pub(super) fn pending_credits(&self) -> u64 {
        self.pending.load(Ordering::Acquire)
    }

    pub(super) fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire) && !self.reservation_fault()
    }

    pub(super) fn reservation_fault(&self) -> bool {
        guard(&self.board_fault).is_some()
    }

    pub(super) fn last_fault(&self) -> Option<String> {
        guard(&self.last_fault)
            .clone()
            .or_else(|| guard(&self.board_fault).clone())
    }

    pub(super) fn lost(&self) -> u64 {
        self.lost.load(Ordering::Acquire)
    }

    pub(super) fn lost_credits(&self) -> u64 {
        self.lost_credits.load(Ordering::Acquire)
    }

    pub(super) fn with_chain<T>(
        &self,
        exclusive: bool,
        deadline: Instant,
        work: impl FnOnce(&mut ChainState, &File) -> Result<T>,
    ) -> Result<T> {
        let gate = Gate::open(&self.path, exclusive, deadline).map_err(ledger_fault)?;
        let mut chain = guard(&self.chain);
        chain
            .sync_with(&gate.file, &self.path, exclusive)
            .map_err(ledger_fault)?;
        self.publish(&chain.cursor.totals);
        let outcome = work(&mut chain, &gate.file);
        self.publish(&chain.cursor.totals);
        outcome.map_err(ledger_fault)
    }

    pub(super) fn write_queued(
        &self,
        own: Option<Queued>,
        settles: Option<&Reservation>,
        deadline: Instant,
    ) -> Result<Option<LedgerRow>> {
        let mut own = own;
        let has_own = own.is_some();
        let outcome = self.with_chain(true, deadline, |chain, file| {
            let written = self.write_locked(chain, file, own.take(), has_own);
            if let (Ok(Some(_)), Some(reservation)) = (&written, settles) {
                reservation.hold.release_in_lock();
            }
            self.sync_board(chain, file);
            written
        });
        if let Some(queued) = own.take() {
            self.enqueue(queued);
        }
        outcome
    }

    fn write_locked(
        &self,
        chain: &mut ChainState,
        file: &File,
        own: Option<Queued>,
        has_own: bool,
    ) -> Result<Option<LedgerRow>> {
        let mut batch = self.take_queued();
        let lost = self.lost.load(Ordering::Acquire);
        if lost > self.lost_marked.load(Ordering::Acquire) {
            batch.push(lost_marker());
        }
        batch.extend(own);
        if batch.is_empty() {
            return Ok(None);
        }
        let report = chain.write_batch(file, &self.path, batch, self.next_fault());
        let mut unwritten = Vec::new();
        let mut last: Option<Result<LedgerRow>> = None;
        for item in report.items {
            match item {
                Written::Row(row) => {
                    if is_lost_marker(&row.tool, &row.status) {
                        self.lost_marked.fetch_max(lost, Ordering::AcqRel);
                    }
                    last = Some(Ok(row));
                }
                Written::Rejected(error, credits) => {
                    self.count_lost(credits);
                    tracing::error!(%error, "a call could not be encoded as a ledger row and was not recorded");
                    last = Some(Err(error));
                }
                Written::Unwritten(queued) => {
                    if !is_lost_marker(&queued.record.tool, &queued.record.status) {
                        unwritten.push(queued);
                    }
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
    }

    pub(super) fn read_board(&self) -> Result<Board> {
        let board = Board::read(&self.board_path, unix_millis(), self.timing);
        if let Err(error) = &board {
            *guard(&self.board_fault) = Some(error.to_string());
        }
        board
    }

    pub(super) fn reconcile_board(&self, chain: &mut ChainState, file: &File) -> Result<Board> {
        let board = self.read_board()?;
        self.record_abandoned(chain, file, &board)?;
        Ok(board)
    }

    fn record_abandoned(&self, chain: &mut ChainState, file: &File, board: &Board) -> Result<()> {
        let expired = board.expired(&self.owner);
        if expired.is_empty() {
            return Ok(());
        }
        // A clock jump can make a live claim look expired; its owner's real row then counts too, which overcounts on the safe side.
        let batch = expired.iter().map(abandoned_row).collect();
        let report = chain.write_batch(file, &self.path, batch, WriteFault::None);
        if let Some(failure) = report.failure {
            return Err(failure);
        }
        for item in report.items {
            if let Written::Rejected(error, _) = item {
                return Err(error);
            }
        }
        tracing::warn!(
            claims = expired.len(),
            credits = expired
                .iter()
                .map(|claim| claim.credits)
                .fold(0u64, u64::saturating_add),
            "recorded reservations that expired without being settled as abandoned ledger rows"
        );
        Ok(())
    }

    pub(super) fn publish_board(&self, board: &Board) -> Result<()> {
        self.store_board(board, false)
    }

    fn refresh_board(&self) -> Result<()> {
        let _gate =
            Gate::open(&self.path, true, Instant::now() + FLUSH_LOCK_WAIT).map_err(ledger_fault)?;
        let board = self.read_board()?;
        self.store_board(&board, true)
    }

    fn store_board(&self, board: &Board, refresh: bool) -> Result<()> {
        self.board_dirty.store(false, Ordering::Release);
        let credits = self.own_credits();
        let published = if refresh {
            board.refresh(&self.board_path, &self.owner, credits)
        } else {
            board.publish(&self.board_path, &self.owner, credits)
        };
        match &published {
            Ok(()) => *guard(&self.board_fault) = None,
            Err(error) => {
                self.board_dirty.store(true, Ordering::Release);
                *guard(&self.board_fault) = Some(error.to_string());
            }
        }
        published
    }

    fn sync_board(&self, chain: &mut ChainState, file: &File) {
        let synced = self
            .reconcile_board(chain, file)
            .and_then(|board| self.publish_board(&board));
        if let Err(error) = synced {
            self.board_dirty.store(true, Ordering::Release);
            tracing::warn!(%error, "the ledger's reservation file could not be updated");
        }
    }

    fn own_credits(&self) -> u64 {
        self.pending
            .load(Ordering::Acquire)
            .saturating_add(self.queued_credits())
    }

    fn holds_claim(&self) -> bool {
        self.own_credits() > 0
    }

    pub(super) fn has_work(&self) -> bool {
        self.queued_len() > 0 || self.board_dirty.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn next_fault(&self) -> WriteFault {
        guard(&self.faults).pop_front().unwrap_or_default()
    }

    #[cfg(not(test))]
    const fn next_fault(&self) -> WriteFault {
        WriteFault::None
    }

    pub(super) fn mark_fault(&self, error: &Error) {
        self.healthy.store(false, Ordering::Release);
        *guard(&self.last_fault) = Some(error.to_string());
    }

    pub(super) fn mark_healthy(&self) {
        self.healthy.store(true, Ordering::Release);
        *guard(&self.last_fault) = None;
    }

    pub(super) fn committed_from(&self, chained: u64) -> u64 {
        chained.saturating_add(self.queued_credits())
    }

    pub(super) fn queued_credits(&self) -> u64 {
        guard(&self.queue)
            .iter()
            .map(|queued| u64::from(record_credits(&queued.record)))
            .fold(0u64, u64::saturating_add)
    }

    pub(super) fn queued_len(&self) -> usize {
        guard(&self.queue).len()
    }

    pub(super) fn queued_oldest_secs(&self) -> Option<u64> {
        let oldest = guard(&self.queue)
            .iter()
            .map(|queued| queued.observed_unix)
            .min()?;
        Some(unix_seconds().saturating_sub(oldest))
    }

    fn count_lost(&self, credits: u32) {
        self.lost.fetch_add(1, Ordering::AcqRel);
        self.lost_credits
            .fetch_add(u64::from(credits), Ordering::AcqRel);
    }

    pub(super) fn enqueue(&self, item: Queued) {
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
        self.wake_flusher(FLUSH_FIRST_RETRY);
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
        self.wake_flusher(FLUSH_FIRST_RETRY);
    }

    fn take_queued(&self) -> Vec<Queued> {
        guard(&self.queue).drain(..).collect()
    }

    pub(super) fn settle(&self, credits: u32, wake: bool) {
        let delta = u64::from(credits);
        let mut held = self.pending.load(Ordering::Acquire);
        loop {
            let left = held.saturating_sub(delta);
            match self.pending.compare_exchange_weak(
                held,
                left,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if left == 0 {
                        self.heartbeat_signal.wake();
                    }
                    break;
                }
                Err(current) => held = current,
            }
        }
        self.board_dirty.store(true, Ordering::Release);
        if wake {
            self.wake_flusher(Duration::ZERO);
        }
    }

    fn publish(&self, totals: &Totals) {
        *guard(&self.snapshot) = totals.clone();
    }

    fn wake_flusher(&self, first_delay: Duration) {
        self.spawn_worker(
            &self.flusher,
            Worker {
                name: "ownserp-ledger-flush",
                panic_note: "the ledger retry thread panicked; queued rows wait for the next write, which starts a new one",
                spawn_failed_note: "could not start the ledger retry thread; queued rows wait for the next write",
            },
            move |weak_self, _| flush_until_empty(&weak_self, first_delay),
        );
    }

    pub(super) fn start_heartbeat(&self) {
        let signal = Arc::clone(&self.heartbeat_signal);
        let every = self.timing.refresh_after;
        self.spawn_worker(
            &self.heartbeat,
            Worker {
                name: "ownserp-ledger-heartbeat",
                panic_note: "the ledger heartbeat thread panicked; the next reservation starts a new one",
                spawn_failed_note: "could not start the ledger heartbeat thread; the reservation record is refreshed only by the next write",
            },
            move |weak_self, running| beat_while_held(&weak_self, &running, &signal, every),
        );
    }

    fn spawn_worker(
        &self,
        flag: &Arc<AtomicBool>,
        worker: Worker,
        body: impl FnOnce(Weak<Inner>, Arc<AtomicBool>) + Send + 'static,
    ) {
        if self.weak_self.strong_count() == 0 || flag.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak_self = self.weak_self.clone();
        let running = Arc::clone(flag);
        let exit = WorkerExit {
            running: Arc::clone(flag),
            panic_note: worker.panic_note,
        };
        let spawned = std::thread::Builder::new()
            .name(worker.name.to_owned())
            .spawn(move || {
                let _exit = exit;
                body(weak_self, running);
            });
        if let Err(error) = spawned {
            flag.store(false, Ordering::Release);
            tracing::warn!(%error, "{}", worker.spawn_failed_note);
        }
    }
}

struct Worker {
    name: &'static str,
    panic_note: &'static str,
    spawn_failed_note: &'static str,
}

struct WorkerExit {
    running: Arc<AtomicBool>,
    panic_note: &'static str,
}

impl Drop for WorkerExit {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.running.store(false, Ordering::Release);
            tracing::error!("{}", self.panic_note);
        }
    }
}

fn beat_while_held(
    weak_self: &Weak<Inner>,
    running: &AtomicBool,
    signal: &Signal,
    every: Duration,
) {
    loop {
        signal.wait(every);
        let Some(inner) = weak_self.upgrade() else {
            running.store(false, Ordering::Release);
            return;
        };
        if inner.holds_claim()
            && let Err(error) = inner.refresh_board()
        {
            tracing::warn!(
                %error,
                retry_secs = every.as_secs(),
                "the ledger's reservation record could not be refreshed; the heartbeat tries again"
            );
        }
        if !inner.holds_claim() {
            running.store(false, Ordering::Release);
            if !inner.holds_claim() || running.swap(true, Ordering::AcqRel) {
                return;
            }
        }
    }
}

fn flush_until_empty(weak_self: &Weak<Inner>, first_delay: Duration) {
    let mut delay = first_delay;
    let mut warned: Option<Instant> = None;
    loop {
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        let Some(inner) = weak_self.upgrade() else {
            return;
        };
        if inner.has_work() {
            match inner.write_queued(None, None, Instant::now() + FLUSH_LOCK_WAIT) {
                Ok(_) => inner.mark_healthy(),
                Err(error) => {
                    if !matches!(error, Error::LedgerBusy(_)) {
                        inner.mark_fault(&error);
                    }
                    warn_if_stuck(&inner, &error, &mut warned);
                }
            }
        }
        if !inner.has_work() {
            inner.flusher.store(false, Ordering::Release);
            if !inner.has_work() || inner.flusher.swap(true, Ordering::AcqRel) {
                return;
            }
        }
        drop(inner);
        delay = delay
            .saturating_mul(2)
            .clamp(FLUSH_FIRST_RETRY, FLUSH_MAX_RETRY);
    }
}

fn warn_if_stuck(inner: &Inner, error: &Error, warned: &mut Option<Instant>) {
    let Some(age_secs) = inner.queued_oldest_secs() else {
        return;
    };
    if !stuck_warning_due(age_secs, *warned, Instant::now()) {
        return;
    }
    *warned = Some(Instant::now());
    tracing::warn!(
        %error,
        age_secs,
        rows = inner.queued_len(),
        "queued ledger rows have waited too long to be written; the retry goes on"
    );
}

fn stuck_warning_due(age_secs: u64, warned: Option<Instant>, now: Instant) -> bool {
    age_secs >= STUCK_QUEUE_WARNING.as_secs()
        && warned.is_none_or(|at| now.saturating_duration_since(at) >= STUCK_QUEUE_WARNING)
}

fn ledger_fault(error: Error) -> Error {
    match error {
        Error::Io { context, source } => Error::Ledger(format!(
            "input or output failure while {context} ({})",
            source.kind()
        )),
        other => other,
    }
}

fn abandoned_row(claim: &Claim) -> Queued {
    let credits = u32::try_from(claim.credits).unwrap_or(u32::MAX);
    Queued {
        record: CallRecord {
            tool: ABANDONED_TOOL.to_owned(),
            credits_estimated: credits,
            credits_actual: Some(credits),
            batch_multiplier: 1,
            status: ABANDONED_STATUS.to_string(),
            ..CallRecord::default()
        },
        observed_unix: unix_seconds(),
    }
}

fn lost_marker() -> Queued {
    Queued {
        record: CallRecord {
            tool: ROWS_LOST_TOOL.to_owned(),
            batch_multiplier: 1,
            status: ROWS_LOST_STATUS.to_string(),
            ..CallRecord::default()
        },
        observed_unix: unix_seconds(),
    }
}

fn is_lost_marker(tool: &str, status: &str) -> bool {
    let marker = ROWS_LOST_STATUS.to_string();
    tool == ROWS_LOST_TOOL && status == marker
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use super::{QUEUE_CAPACITY, Queued, STUCK_QUEUE_WARNING, stuck_warning_due};
    use crate::error::Error;
    use crate::ledger::chain::{MAX_LINE_BYTES, WriteFault};
    use crate::ledger::reservations::{Claim, Timing, board_path, unix_millis};
    use crate::ledger::testing::{
        append_raw, busy_ledger, inject, open_timed, record, record_cost, wait_until,
    };
    use crate::ledger::{Ledger, LedgerRow, unix_seconds, verify};
    use crate::scratch_dir::ScratchDir;

    const SHORT: Timing = Timing {
        refresh_after: Duration::from_millis(50),
        stale_after: Duration::from_millis(500),
    };

    fn claims_on_disk(ledger: &Path) -> Vec<Claim> {
        std::fs::read_to_string(board_path(ledger))
            .map(|text| {
                text.lines()
                    .map(|line| serde_json::from_str(line).expect("claim"))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_queued_row_keeps_its_claim_fresh_without_a_reservation() {
        let scratch = ScratchDir::new("ledger-heartbeat-queued");
        let path = scratch.join("calls.jsonl");
        let ledger = open_timed(&path, SHORT);
        let held = ledger.reserve(6, 10).expect("reservation");
        append_raw(&path, b"{not a row}\n");
        assert!(
            ledger
                .append_reserved(record_cost(6), Some(held.clone()))
                .is_err()
        );
        drop(held);
        assert_eq!((ledger.pending(), ledger.queued()), (0, 1));
        std::thread::sleep(SHORT.stale_after.saturating_add(Duration::from_millis(300)));
        let window = u64::try_from(SHORT.stale_after.as_millis()).expect("window");
        let claims = claims_on_disk(&path);
        assert!(
            claims.iter().any(
                |claim| claim.credits == 6 && unix_millis().abs_diff(claim.ts_unix_ms) < window
            ),
            "the queued credits must stay claimed while the row waits: {claims:?}"
        );
        drop(ledger);
    }

    #[test]
    fn the_heartbeat_thread_exits_promptly_once_the_last_handle_drops() {
        let scratch = ScratchDir::new("ledger-heartbeat-exit");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let held = ledger.reserve(3, 10).expect("reservation");
        let running = Arc::clone(&ledger.inner.heartbeat);
        assert!(running.load(Ordering::Acquire));
        drop(ledger);
        drop(held);
        assert!(
            wait_until(Duration::from_secs(1), || !running.load(Ordering::Acquire)),
            "the heartbeat must not sleep out its interval after the ledger is gone"
        );
    }

    #[test]
    fn lost_rows_leave_one_marker_row_once_the_chain_can_be_written() {
        let scratch = ScratchDir::new("ledger-lost-marker");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        for _ in 0..=QUEUE_CAPACITY {
            ledger.inner.enqueue(Queued {
                record: record_cost(2),
                observed_unix: unix_seconds(),
            });
        }
        let _ = holder.unlock();
        ledger
            .append(record())
            .expect("append once the lock is free");
        ledger
            .append(record())
            .expect("a second append adds no marker");
        drop(ledger);
        let text = std::fs::read_to_string(&path).expect("read");
        let markers: Vec<LedgerRow> = text
            .lines()
            .map(|line| serde_json::from_str::<LedgerRow>(line).expect("row"))
            .filter(|row| row.status == "error:ownserp.rows_lost")
            .collect();
        assert_eq!(markers.len(), 1, "one marker row for the loss");
        assert!(markers.iter().all(|row| row.tool == "ledger"
            && row.credits_estimated == 0
            && row.credits_actual.is_none()));
        let total = u64::try_from(QUEUE_CAPACITY).expect("capacity") + 3;
        assert_eq!(verify(&path).expect("chain verifies"), total);
        let reopened = Ledger::open(&path).expect("reopen");
        assert!(
            reopened.reserve(1, 10_000).is_ok(),
            "a marker row does not refuse calls after a restart"
        );
        drop(reopened);
    }

    #[test]
    fn a_stuck_queue_warns_after_a_minute_and_at_most_once_a_minute() {
        let now = Instant::now();
        let minute = STUCK_QUEUE_WARNING.as_secs();
        assert!(!stuck_warning_due(minute - 1, None, now));
        assert!(stuck_warning_due(minute, None, now));
        let just_warned = now.checked_sub(Duration::from_secs(5)).expect("past");
        assert!(!stuck_warning_due(minute * 3, Some(just_warned), now));
        let long_ago = now.checked_sub(STUCK_QUEUE_WARNING).expect("past");
        assert!(stuck_warning_due(minute * 3, Some(long_ago), now));
    }

    #[test]
    fn a_queued_row_is_written_first_and_keeps_its_time() {
        let scratch = ScratchDir::new("ledger-queue-order");
        let path = scratch.join("calls.jsonl");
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
    }

    #[test]
    fn a_queued_row_counts_against_the_budget() {
        let scratch = ScratchDir::new("ledger-queue-budget");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        assert!(ledger.append(record()).is_err());
        let _ = holder.unlock();
        assert!(
            ledger.reserve(1, 1).is_err(),
            "a queued credit is still going to be spent"
        );
        drop(ledger);
    }

    #[test]
    fn dropping_the_last_handle_flushes_the_queue() {
        let scratch = ScratchDir::new("ledger-queue-flush");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        assert!(ledger.append(record()).is_err());
        let _ = holder.unlock();
        drop(ledger);
        assert_eq!(verify(&path).expect("the queue must be flushed on drop"), 1);
    }

    #[test]
    fn a_queued_row_is_retried_in_the_background() {
        let scratch = ScratchDir::new("ledger-queue-retry");
        let path = scratch.join("calls.jsonl");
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
    }

    #[test]
    fn a_full_queue_counts_the_dropped_row_as_lost() {
        let scratch = ScratchDir::new("ledger-queue-full");
        let path = scratch.join("calls.jsonl");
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
    }

    #[test]
    fn an_unencodable_call_is_counted_lost_and_blocks_further_reservations() {
        let scratch = ScratchDir::new("ledger-unhealthy");
        let path = scratch.join("calls.jsonl");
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
    }

    #[test]
    fn a_failed_sync_takes_the_rows_back_and_writes_them_once() {
        let scratch = ScratchDir::new("ledger-sync-undo");
        let path = scratch.join("calls.jsonl");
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
    }

    #[test]
    fn a_failed_sync_that_cannot_be_taken_back_is_not_queued_again() {
        let scratch = ScratchDir::new("ledger-sync-kept");
        let path = scratch.join("calls.jsonl");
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
    }

    #[cfg(unix)]
    #[test]
    fn a_record_is_queued_when_the_ledger_cannot_be_opened() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-queued-on-open");
        let path = scratch.join("calls.jsonl");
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
    }

    #[test]
    fn the_last_handle_flushes_under_the_lock_while_another_writer_runs() {
        for round in 0..5 {
            let scratch = ScratchDir::new(&format!("ledger-drop-lock-{round}"));
            let path = scratch.join("calls.jsonl");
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
        }
    }
}
