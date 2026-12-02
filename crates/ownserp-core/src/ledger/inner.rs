use std::collections::VecDeque;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

use super::chain::{ChainState, Cursor, WriteFault, Written};
use super::file::{FileId, Gate};
use super::reservations::{Board, Timing, board_path, new_owner, unix_millis};
use super::{CallRecord, LedgerRow, Reservation, Totals, guard, record_credits};

const QUEUE_CAPACITY: usize = 256;
const FLUSH_FIRST_RETRY: Duration = Duration::from_millis(500);
const FLUSH_MAX_RETRY: Duration = Duration::from_secs(30);
const FLUSH_LOCK_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub(super) struct Queued {
    pub(super) record: CallRecord,
    pub(super) observed_unix: u64,
}

#[derive(Debug)]
pub(super) struct Inner {
    weak_self: Weak<Inner>,
    pub(super) path: PathBuf,
    pub(super) owner: String,
    board_path: PathBuf,
    board_dirty: AtomicBool,
    pub(super) board_fault: Mutex<Option<String>>,
    timing: Timing,
    lock_wait: Duration,
    chain: Mutex<ChainState>,
    pub(super) snapshot: Mutex<Totals>,
    pub(super) pending: AtomicU64,
    pub(super) queue: Mutex<VecDeque<Queued>>,
    pub(super) lost: AtomicU64,
    pub(super) lost_credits: AtomicU64,
    pub(super) healthy: AtomicBool,
    pub(super) last_fault: Mutex<Option<String>>,
    pub(super) last_recovery: Mutex<Option<Instant>>,
    flusher: Arc<AtomicBool>,
    pub(super) heartbeat: Arc<AtomicBool>,
    #[cfg(test)]
    pub(super) faults: Mutex<VecDeque<WriteFault>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if !self.has_work() {
            return;
        }
        if let Err(error) = self.write_queued(None, None, self.deadline()) {
            let unwritten = self.take_queued();
            if unwritten.is_empty() {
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
            healthy: AtomicBool::new(true),
            last_fault: Mutex::new(None),
            last_recovery: Mutex::new(None),
            flusher: Arc::new(AtomicBool::new(false)),
            heartbeat: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            faults: Mutex::new(VecDeque::new()),
        })
    }

    pub(super) fn deadline(&self) -> Instant {
        Instant::now() + self.lock_wait
    }

    pub(super) fn with_chain<T>(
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
            self.sync_board();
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
        batch.extend(own);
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
    }

    pub(super) fn read_board(&self) -> Result<Board> {
        let board = Board::read(&self.board_path, unix_millis(), self.timing);
        if let Err(error) = &board {
            *guard(&self.board_fault) = Some(error.to_string());
        }
        board
    }

    pub(super) fn publish_board(&self, board: &Board) -> Result<()> {
        self.store_board(board, false)
    }

    fn refresh_board(&self) -> Result<()> {
        let _gate = Gate::open(&self.path, true, Instant::now() + FLUSH_LOCK_WAIT)?;
        let board = self.read_board()?;
        self.store_board(&board, true)
    }

    fn store_board(&self, board: &Board, rewrite: bool) -> Result<()> {
        self.board_dirty.store(false, Ordering::Release);
        let credits = self.own_credits();
        let published = if rewrite {
            board.rewrite(&self.board_path, &self.owner, credits)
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

    fn sync_board(&self) {
        let synced = self
            .read_board()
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

    fn holds_reservation(&self) -> bool {
        self.pending.load(Ordering::Acquire) > 0
    }

    fn has_work(&self) -> bool {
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
            match self.pending.compare_exchange_weak(
                held,
                held.saturating_sub(delta),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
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
        if self.weak_self.strong_count() == 0 || self.flusher.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak_self = self.weak_self.clone();
        let exit = WorkerExit {
            running: Arc::clone(&self.flusher),
            panic_note: "the ledger retry thread panicked; queued rows wait for the next write, which starts a new one",
        };
        let spawned = std::thread::Builder::new()
            .name("ownserp-ledger-flush".to_owned())
            .spawn(move || {
                let _exit = exit;
                flush_until_empty(&weak_self, first_delay);
            });
        if let Err(error) = spawned {
            self.flusher.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start the ledger retry thread; queued rows wait for the next write");
        }
    }

    pub(super) fn start_heartbeat(&self) {
        if self.weak_self.strong_count() == 0 || self.heartbeat.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak_self = self.weak_self.clone();
        let running = Arc::clone(&self.heartbeat);
        let exit = WorkerExit {
            running: Arc::clone(&self.heartbeat),
            panic_note: "the ledger heartbeat thread panicked; the next reservation starts a new one",
        };
        let every = self.timing.refresh_after;
        let spawned = std::thread::Builder::new()
            .name("ownserp-ledger-heartbeat".to_owned())
            .spawn(move || {
                let _exit = exit;
                beat_while_held(&weak_self, &running, every);
            });
        if let Err(error) = spawned {
            self.heartbeat.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start the ledger heartbeat thread; the reservation record is refreshed only by the next write");
        }
    }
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

fn beat_while_held(weak_self: &Weak<Inner>, running: &AtomicBool, every: Duration) {
    loop {
        std::thread::sleep(every);
        let Some(inner) = weak_self.upgrade() else {
            running.store(false, Ordering::Release);
            return;
        };
        if inner.holds_reservation()
            && let Err(error) = inner.refresh_board()
        {
            tracing::warn!(
                %error,
                retry_secs = every.as_secs(),
                "the ledger's reservation record could not be refreshed; the heartbeat tries again"
            );
        }
        if !inner.holds_reservation() {
            running.store(false, Ordering::Release);
            if !inner.holds_reservation() || running.swap(true, Ordering::AcqRel) {
                return;
            }
        }
    }
}

fn flush_until_empty(weak_self: &Weak<Inner>, first_delay: Duration) {
    let mut delay = first_delay;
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
                Err(Error::LedgerBusy(_)) => {}
                Err(error) => inner.mark_fault(&error),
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{QUEUE_CAPACITY, Queued};
    use crate::error::Error;
    use crate::ledger::chain::{MAX_LINE_BYTES, WriteFault};
    use crate::ledger::scratch::ScratchDir;
    use crate::ledger::testing::{busy_ledger, inject, record, record_cost, wait_until};
    use crate::ledger::{Ledger, LedgerRow, unix_seconds, verify};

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
