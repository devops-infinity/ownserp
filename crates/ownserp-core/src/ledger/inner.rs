use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::caller_policy::CallerCaps;
use crate::error::{Error, Result};
use crate::sync::lock;
use crate::utc::unix_now;

use super::callers::{CallerUse, Held};
use super::chain::{ChainState, Cursor, WriteFault, Written};
use super::file::{FileId, Gate, file_len};
use super::heal::heal;
use super::maintenance::archive_path;
use super::reservations::{
    Board, Claim, ClaimSummary, Share, Timing, board_path, clock_millis, new_owner, probe_write,
};
use super::rollover::{Carry, ROTATE_AFTER_BYTES, carried_rows, start_carried_chain};
use super::{
    BudgetLimit, BudgetView, CallRecord, CallStatus, LedgerRow, Recorded, Reservation, Totals,
    record_credits,
};

const QUEUE_CAPACITY: usize = 256;
const FLUSH_FIRST_RETRY: Duration = Duration::from_millis(500);
const FLUSH_MAX_RETRY: Duration = Duration::from_secs(30);
const FLUSH_LOCK_WAIT: Duration = Duration::from_secs(1);
const MAX_HEALS: u8 = 3;
const STUCK_QUEUE_WARNING: Duration = Duration::from_secs(60);
pub(super) const ABANDONED_STATUS: CallStatus = CallStatus::Error("ownserp.abandoned");
pub(super) const ABANDONED_TOOL: &str = "abandoned";
pub(super) const CARRIED_TOOL: &str = "carried";
pub(super) const CARRIED_STATUS: &str = "carried";
const ROWS_LOST_STATUS: CallStatus = CallStatus::Error("ownserp.rows_lost");
pub(super) const ROWS_LOST_TOOL: &str = "ledger";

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
        let woken = lock(&self.woken);
        let (mut woken, _) = self
            .ready
            .wait_timeout_while(woken, limit, |woken| !*woken)
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }

    fn wake(&self) {
        *lock(&self.woken) = true;
        self.ready.notify_all();
    }
}

#[derive(Debug)]
pub(super) struct Inner {
    pub(super) rotate_after: AtomicU64,
    weak_self: Weak<Inner>,
    path: PathBuf,
    owner: String,
    board_path: PathBuf,
    board_dirty: AtomicBool,
    board_unwritable: AtomicBool,
    board_fault: Mutex<Option<String>>,
    chain_damaged: AtomicBool,
    timing: Timing,
    lock_wait: Duration,
    chain: Mutex<ChainState>,
    snapshot: Mutex<Totals>,
    pending: AtomicU64,
    caller_holds: Mutex<BTreeMap<String, Held>>,
    budget: Mutex<Option<u64>>,
    queue: Mutex<VecDeque<Queued>>,
    lost: AtomicU64,
    lost_credits: AtomicU64,
    lost_marked: AtomicU64,
    lost_credits_marked: AtomicU64,
    healthy: AtomicBool,
    last_fault: Mutex<Option<String>>,
    last_recovery: Mutex<Option<Instant>>,
    pub(super) flusher: Arc<AtomicBool>,
    pub(super) heartbeat: Arc<AtomicBool>,
    heartbeat_signal: Arc<Signal>,
    expired_since_by_claim_id: Mutex<BTreeMap<String, Instant>>,
    #[cfg(test)]
    pub(super) faults: Mutex<VecDeque<WriteFault>>,
    #[cfg(test)]
    pub(super) stuck_warnings: AtomicU64,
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
                    "the ledger's reservation file could not be updated at shutdown; this process's claim keeps counting until a running server that has seen it unrenewed records its credits as an abandoned row"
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
            board_unwritable: AtomicBool::new(false),
            board_fault: Mutex::new(None),
            chain_damaged: AtomicBool::new(false),
            timing,
            path,
            lock_wait,
            chain: Mutex::new(ChainState { cursor, identity }),
            snapshot: Mutex::new(published),
            pending: AtomicU64::new(0),
            caller_holds: Mutex::new(BTreeMap::new()),
            budget: Mutex::new(None),
            queue: Mutex::new(VecDeque::new()),
            lost: AtomicU64::new(0),
            lost_credits: AtomicU64::new(0),
            lost_marked: AtomicU64::new(0),
            lost_credits_marked: AtomicU64::new(0),
            healthy: AtomicBool::new(true),
            last_fault: Mutex::new(None),
            last_recovery: Mutex::new(None),
            flusher: Arc::new(AtomicBool::new(false)),
            heartbeat: Arc::new(AtomicBool::new(false)),
            heartbeat_signal: Arc::new(Signal::default()),
            expired_since_by_claim_id: Mutex::new(BTreeMap::new()),
            rotate_after: AtomicU64::new(ROTATE_AFTER_BYTES),
            #[cfg(test)]
            faults: Mutex::new(VecDeque::new()),
            #[cfg(test)]
            stuck_warnings: AtomicU64::new(0),
        })
    }

    pub(super) fn deadline(&self) -> Instant {
        Instant::now() + self.lock_wait
    }

    pub(super) fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub(super) fn reserve(
        &self,
        credits: u32,
        budget: Option<u64>,
        caps: Option<&CallerCaps>,
    ) -> Result<()> {
        *lock(&self.budget) = budget;
        let caller = caps.map(|caps| caps.name.as_str());
        self.with_chain(true, self.deadline(), |chain, file| {
            let board = self.read_board_and_book_expired(chain, file)?;
            let others = unrecorded_others(&self.owner, &board, &chain.cursor);
            let limit = BudgetLimit::pick(budget, others.lowest_budget, caps);
            let held = match self.caller_refusal(chain, &board, caps, credits) {
                Some(refusal) => Err(refusal),
                None => self.hold(credits, caller, limit.as_ref(), |held_here| {
                    BudgetView::new(
                        self.recorded(&chain.cursor.totals),
                        held_here,
                        &others,
                        limit.as_ref().map(|limit| limit.credits),
                    )
                }),
            };
            if let Err(error) = self.publish_board(&board, chain) {
                if held.is_ok() {
                    self.settle(credits, caller, false);
                }
                return Err(error);
            }
            held
        })
    }

    pub(super) fn hold_call(&self, caps: &CallerCaps) -> Result<()> {
        self.with_chain(true, self.deadline(), |chain, file| {
            let board = self.read_board_and_book_expired(chain, file)?;
            if let Some(refusal) = self.caller_refusal(chain, &board, Some(caps), 0) {
                self.publish_board(&board, chain)?;
                return Err(refusal);
            }
            self.note_caller_hold(&caps.name, 0);
            if let Err(error) = self.publish_board(&board, chain) {
                self.settle(0, Some(&caps.name), false);
                return Err(error);
            }
            Ok(())
        })
    }

    fn recorded(&self, totals: &Totals) -> Recorded {
        Recorded::from_totals(self.committed_from(totals.credits), totals)
    }

    fn caller_refusal(
        &self,
        chain: &ChainState,
        board: &Board,
        caps: Option<&CallerCaps>,
        credits: u32,
    ) -> Option<Error> {
        let caps = caps.filter(|caps| caps.counts_day())?;
        let usage = self.caller_use_in(chain, board, &caps.name);
        caps.refusal(&usage, u64::from(credits))
    }

    fn caller_use_in(&self, chain: &ChainState, board: &Board, caller: &str) -> CallerUse {
        let now_unix = unix_now();
        let elsewhere = board.caller_held(&self.owner, &chain.cursor.recorded_claim_ids, caller);
        CallerUse {
            now_unix,
            recent: chain.cursor.callers.recent(caller, now_unix),
            held: elsewhere.plus(self.held_here_for(caller)),
        }
    }

    fn held_here_for(&self, caller: &str) -> Held {
        let holding = lock(&self.caller_holds)
            .get(caller)
            .copied()
            .unwrap_or_default();
        lock(&self.queue)
            .iter()
            .filter(|queued| queued.record.caller.as_deref() == Some(caller))
            .map(|queued| queued_held(&queued.record))
            .fold(holding, Held::plus)
    }

    fn hold(
        &self,
        credits: u32,
        caller: Option<&str>,
        limit: Option<&BudgetLimit>,
        view: impl Fn(u64) -> BudgetView,
    ) -> Result<()> {
        let wanted = u64::from(credits);
        loop {
            let held = self.pending.load(Ordering::Acquire);
            if let Some(refusal) = limit.and_then(|limit| view(held).refusal(credits, limit)) {
                return Err(refusal);
            }
            let swapped = self.pending.compare_exchange_weak(
                held,
                held.saturating_add(wanted),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            if swapped.is_ok() {
                break;
            }
        }
        if let Some(caller) = caller {
            self.note_caller_hold(caller, wanted);
        }
        Ok(())
    }

    fn note_caller_hold(&self, caller: &str, credits: u64) {
        let mut holds = lock(&self.caller_holds);
        let entry = holds.entry(caller.to_owned()).or_default();
        *entry = entry.plus(Held::one_call(credits));
    }

    pub(super) fn budget_view(
        &self,
        budget: Option<u64>,
        caps: Option<&CallerCaps>,
    ) -> Result<BudgetView> {
        self.with_chain(false, self.deadline(), |chain, _| {
            let board = self.read_board()?;
            let others = unrecorded_others(&self.owner, &board, &chain.cursor);
            let limit = BudgetLimit::pick(budget, others.lowest_budget, caps);
            Ok(BudgetView::new(
                self.recorded(&chain.cursor.totals),
                self.pending.load(Ordering::Acquire),
                &others,
                limit.map(|limit| limit.credits),
            ))
        })
    }

    pub(super) fn caller_use(&self, caller: &str) -> Result<CallerUse> {
        self.with_chain(true, self.deadline(), |chain, file| {
            self.sync_board(chain, file);
            let board = self.read_board()?;
            Ok(self.caller_use_in(chain, &board, caller))
        })
    }

    pub(super) fn recovery_due(&self, interval: Duration) -> bool {
        let mut last = lock(&self.last_recovery);
        if (*last).is_some_and(|attempted| attempted.elapsed() < interval) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    pub(super) fn snapshot(&self) -> Totals {
        lock(&self.snapshot).clone()
    }

    pub(super) fn pending_credits(&self) -> u64 {
        self.pending.load(Ordering::Acquire)
    }

    pub(super) fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
            && !self.reservation_fault()
            && !self.has_unmarked_loss()
    }

    pub(super) fn reservation_fault(&self) -> bool {
        lock(&self.board_fault).is_some()
    }

    pub(super) fn heals_by_itself(&self) -> bool {
        !self.reservation_fault() && !self.chain_damaged.load(Ordering::Acquire)
    }

    pub(super) fn last_fault(&self) -> Option<String> {
        lock(&self.last_fault)
            .clone()
            .or_else(|| lock(&self.board_fault).clone())
            .or_else(|| self.unmarked_loss())
    }

    fn has_unmarked_loss(&self) -> bool {
        self.lost.load(Ordering::Acquire) > self.lost_marked.load(Ordering::Acquire)
    }

    pub(super) fn unmarked_loss(&self) -> Option<String> {
        if !self.has_unmarked_loss() {
            return None;
        }
        let rows = self
            .lost
            .load(Ordering::Acquire)
            .saturating_sub(self.lost_marked.load(Ordering::Acquire));
        let credits = self
            .lost_credits
            .load(Ordering::Acquire)
            .saturating_sub(self.lost_credits_marked.load(Ordering::Acquire));
        Some(format!(
            "{rows} earlier calls ({credits} credits) could not be recorded, and the `error:ownserp.rows_lost` row that adds their credits to the chain is not written yet"
        ))
    }

    pub(super) fn unfinished_work(&self) -> Option<String> {
        if self.board_dirty.load(Ordering::Acquire) {
            let cause = lock(&self.board_fault)
                .clone()
                .unwrap_or_else(|| "the cause was not kept".to_owned());
            return Some(format!(
                "the ledger's reservation file could not be updated ({cause})"
            ));
        }
        self.unmarked_loss()
    }

    pub(super) fn lost(&self) -> u64 {
        self.lost.load(Ordering::Acquire)
    }

    pub(super) fn lost_credits(&self) -> u64 {
        self.lost_credits.load(Ordering::Acquire)
    }

    // A writer drains the queue under the ledger lock, so an empty queue is final only once it is free.
    pub(super) fn wait_for_writer(&self) -> Result<()> {
        if !self.path.exists() {
            return Ok(());
        }
        Gate::open(&self.path, false, self.deadline())
            .map(drop)
            .map_err(ledger_fault)
    }

    pub(super) fn with_chain<T>(
        &self,
        is_exclusive: bool,
        deadline: Instant,
        work: impl FnOnce(&mut ChainState, &File) -> Result<T>,
    ) -> Result<T> {
        let gate = self
            .synced_gate(is_exclusive, deadline)
            .map_err(|error| self.chain_unreadable(error))?;
        let mut chain = lock(&self.chain);
        chain
            .sync_with(&gate.file, &self.path, is_exclusive)
            .map_err(|error| self.chain_unreadable(error))?;
        self.chain_damaged.store(false, Ordering::Release);
        self.publish(&chain.cursor.totals);
        let outcome = work(&mut chain, &gate.file);
        self.publish(&chain.cursor.totals);
        outcome.map_err(ledger_fault)
    }

    fn synced_gate(&self, is_exclusive: bool, deadline: Instant) -> Result<Gate> {
        for _ in 0..MAX_HEALS {
            let gate = Gate::open(&self.path, is_exclusive, deadline)?;
            let synced = lock(&self.chain).sync_with(&gate.file, &self.path, is_exclusive);
            match synced {
                Ok(()) => return Ok(gate),
                Err(error @ Error::Ledger(_)) => {
                    drop(gate);
                    let writer = Gate::open(&self.path, true, deadline)?;
                    if !heal(&writer.file, &self.path)? {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Gate::open(&self.path, is_exclusive, deadline)
    }

    // An I/O failure can clear by itself; a chain or file the ledger refuses waits for the operator.
    fn chain_unreadable(&self, error: Error) -> Error {
        if matches!(error, Error::Ledger(_)) {
            self.chain_damaged.store(true, Ordering::Release);
        }
        ledger_fault(error)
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
            if written.is_ok() || self.reread_after_failure(chain, file) {
                self.sync_board(chain, file);
            }
            if written.is_ok() {
                self.roll_over_if_large(chain, file);
            }
            written
        });
        if let Some(queued) = own.take() {
            self.enqueue(queued);
        }
        outcome
    }

    fn roll_over_if_large(&self, chain: &ChainState, file: &File) {
        let limit = self.rotate_after.load(Ordering::Acquire);
        // Off Unix a waiting process cannot see that the path now names another file.
        if !cfg!(unix) || !file_len(file).is_ok_and(|length| length > limit) {
            return;
        }
        let Ok(board) = self.read_board() else {
            tracing::warn!(
                "the ledger passed its size limit, but the reservation file could not be read, so the rotation waits for the next write"
            );
            return;
        };
        let rows = carried_rows(&chain.cursor, Some(&board), Carry::Everything, unix_now());
        match start_carried_chain(file, &self.path, archive_path(&self.path), rows) {
            Ok(archive) => tracing::info!(
                archive = %archive.display(),
                "the ledger passed its size limit, so it was archived and a new chain carries its spend and each caller's last 24 hours"
            ),
            Err(error) => tracing::warn!(
                %error,
                "the ledger passed its size limit and could not be archived; the next write tries again"
            ),
        }
    }

    fn reread_after_failure(&self, chain: &mut ChainState, file: &File) -> bool {
        match chain.sync_with(file, &self.path, true) {
            Ok(()) => true,
            Err(error) => {
                self.board_dirty.store(true, Ordering::Release);
                tracing::warn!(
                    %error,
                    "the ledger could not be read again after a failed write; the reservation file waits for the next write"
                );
                false
            }
        }
    }

    fn marker_due(&self) -> Option<(Queued, LostMark)> {
        let rows = self.lost.load(Ordering::Acquire);
        if rows <= self.lost_marked.load(Ordering::Acquire) {
            return None;
        }
        let marked = self.lost_credits_marked.load(Ordering::Acquire);
        let owed = self
            .lost_credits
            .load(Ordering::Acquire)
            .saturating_sub(marked);
        let carried = u32::try_from(owed).unwrap_or(u32::MAX);
        let mark = LostMark {
            rows,
            credits: marked.saturating_add(u64::from(carried)),
        };
        Some((lost_marker(carried), mark))
    }

    fn write_locked(
        &self,
        chain: &mut ChainState,
        file: &File,
        own: Option<Queued>,
        has_own: bool,
    ) -> Result<Option<LedgerRow>> {
        let mut batch = self.take_queued();
        let marker = self.marker_due();
        if let Some((row, _)) = &marker {
            batch.push(row.clone());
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
                    if let Some((_, mark)) = &marker
                        && is_lost_marker(&row.tool, &row.status)
                    {
                        self.lost_credits_marked
                            .fetch_max(mark.credits, Ordering::AcqRel);
                        self.lost_marked.fetch_max(mark.rows, Ordering::AcqRel);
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
        let board = Board::read(&self.board_path, clock_millis(), self.timing);
        if let Err(error) = &board {
            *lock(&self.board_fault) = Some(error.to_string());
        }
        board
    }

    pub(super) fn read_board_and_book_expired(
        &self,
        chain: &mut ChainState,
        file: &File,
    ) -> Result<Board> {
        let board = self.read_board()?;
        self.record_abandoned(chain, file, &board)?;
        Ok(board)
    }

    fn record_abandoned(&self, chain: &mut ChainState, file: &File, board: &Board) -> Result<()> {
        let expired_claims =
            self.long_expired_claims(unrecorded_expired(board, &self.owner, &chain.cursor));
        if expired_claims.is_empty() {
            return Ok(());
        }
        book_abandoned(chain, file, &self.path, &expired_claims, self.next_fault())?;
        tracing::warn!(
            claims = expired_claims.len(),
            credits = expired_claims
                .iter()
                .map(|claim| claim.credits)
                .fold(0u64, u64::saturating_add),
            "recorded reservations that expired without being settled as abandoned ledger rows"
        );
        Ok(())
    }

    // A sleep or a clock jump makes a live claim look expired until its owner's next heartbeat.
    fn long_expired_claims(&self, expired_claims: Vec<Claim>) -> Vec<Claim> {
        let now = Instant::now();
        let mut expired_since_by_claim_id = lock(&self.expired_since_by_claim_id);
        let earlier_by_claim_id = std::mem::take(&mut *expired_since_by_claim_id);
        expired_claims
            .into_iter()
            .filter(|claim| {
                let id = claim.ledger_id();
                let since = earlier_by_claim_id.get(&id).copied().unwrap_or(now);
                expired_since_by_claim_id.insert(id, since);
                now.saturating_duration_since(since) >= self.timing.book_after
            })
            .collect()
    }

    pub(super) fn publish_board(&self, board: &Board, chain: &ChainState) -> Result<()> {
        self.store_board(board, Some(&chain.cursor.recorded_claim_ids))
    }

    fn refresh_board(&self) -> Result<()> {
        let _gate =
            Gate::open(&self.path, true, Instant::now() + FLUSH_LOCK_WAIT).map_err(ledger_fault)?;
        let board = self.read_board()?;
        self.store_board(&board, None)
    }

    fn store_board(&self, board: &Board, recorded_claim_ids: Option<&[String]>) -> Result<()> {
        self.board_dirty.store(false, Ordering::Release);
        let share = self.own_share();
        // A publish with nothing to change writes nothing, so it cannot show that a failed write cleared.
        let probed = if self.board_unwritable.load(Ordering::Acquire) {
            probe_write(&self.board_path)
        } else {
            Ok(())
        };
        let published = probed.and_then(|()| {
            recorded_claim_ids.map_or_else(
                || board.refresh(&self.board_path, &self.owner, &share),
                |recorded_claim_ids| {
                    board.publish(&self.board_path, &self.owner, &share, recorded_claim_ids)
                },
            )
        });
        match &published {
            Ok(()) => {
                self.board_unwritable.store(false, Ordering::Release);
                *lock(&self.board_fault) = None;
            }
            Err(error) => {
                self.board_unwritable.store(true, Ordering::Release);
                self.board_dirty.store(true, Ordering::Release);
                *lock(&self.board_fault) = Some(error.to_string());
            }
        }
        published
    }

    fn sync_board(&self, chain: &mut ChainState, file: &File) {
        let synced = self
            .read_board_and_book_expired(chain, file)
            .and_then(|board| self.publish_board(&board, chain));
        if let Err(error) = synced {
            self.board_dirty.store(true, Ordering::Release);
            lock(&self.board_fault).get_or_insert_with(|| error.to_string());
            tracing::warn!(%error, "the ledger's reservation file could not be updated");
        }
    }

    fn own_credits(&self) -> u64 {
        self.pending
            .load(Ordering::Acquire)
            .saturating_add(self.queued_credits())
    }

    fn own_share(&self) -> Share {
        let mut callers = lock(&self.caller_holds).clone();
        for queued in lock(&self.queue).iter() {
            if let Some(caller) = &queued.record.caller {
                let entry = callers.entry(caller.clone()).or_default();
                *entry = entry.plus(queued_held(&queued.record));
            }
        }
        Share {
            credits: self.own_credits(),
            budget: *lock(&self.budget),
            callers,
        }
    }

    fn holds_claim(&self) -> bool {
        self.own_credits() > 0 || !lock(&self.caller_holds).is_empty()
    }

    pub(super) fn has_work(&self) -> bool {
        self.queued_len() > 0
            || self.board_dirty.load(Ordering::Acquire)
            || self.has_unmarked_loss()
    }

    #[cfg(test)]
    fn next_fault(&self) -> WriteFault {
        lock(&self.faults).pop_front().unwrap_or_default()
    }

    #[cfg(not(test))]
    const fn next_fault(&self) -> WriteFault {
        WriteFault::None
    }

    pub(super) fn mark_fault(&self, error: &Error) {
        self.healthy.store(false, Ordering::Release);
        *lock(&self.last_fault) = Some(error.to_string());
    }

    pub(super) fn mark_healthy(&self) {
        self.healthy.store(true, Ordering::Release);
        *lock(&self.last_fault) = None;
    }

    pub(super) fn note_write<T>(&self, outcome: &Result<T>) {
        match outcome {
            Ok(_) => self.mark_healthy(),
            Err(Error::LedgerBusy(_)) => {}
            Err(error) => self.mark_fault(error),
        }
    }

    #[cfg(test)]
    pub(super) fn forget_last_recovery(&self) {
        *lock(&self.last_recovery) = None;
    }

    pub(super) fn committed_from(&self, chained: u64) -> u64 {
        chained.saturating_add(self.queued_credits())
    }

    pub(super) fn queued_credits(&self) -> u64 {
        lock(&self.queue)
            .iter()
            .map(|queued| u64::from(record_credits(&queued.record)))
            .fold(0u64, u64::saturating_add)
    }

    pub(super) fn queued_len(&self) -> usize {
        lock(&self.queue).len()
    }

    pub(super) fn queued_oldest_secs(&self) -> Option<u64> {
        let oldest = lock(&self.queue)
            .iter()
            .map(|queued| queued.observed_unix)
            .min()?;
        Some(unix_now().saturating_sub(oldest))
    }

    fn count_lost(&self, credits: u32) {
        self.lost_credits
            .fetch_add(u64::from(credits), Ordering::AcqRel);
        self.lost.fetch_add(1, Ordering::AcqRel);
        self.wake_flusher(FLUSH_FIRST_RETRY);
    }

    pub(super) fn enqueue(&self, item: Queued) {
        {
            let mut queue = lock(&self.queue);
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
            let mut queue = lock(&self.queue);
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
        lock(&self.queue).drain(..).collect()
    }

    pub(super) fn settle(&self, credits: u32, caller: Option<&str>, should_wake: bool) {
        let delta = u64::from(credits);
        if let Some(caller) = caller {
            let mut holds = lock(&self.caller_holds);
            if let Some(held) = holds.get_mut(caller) {
                *held = held.minus(Held::one_call(delta));
                if held.is_empty() {
                    holds.remove(caller);
                }
            }
        }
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
        if should_wake {
            self.wake_flusher(Duration::ZERO);
        }
    }

    fn publish(&self, totals: &Totals) {
        *lock(&self.snapshot) = totals.clone();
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
            let written = inner.write_queued(None, None, Instant::now() + FLUSH_LOCK_WAIT);
            inner.note_write(&written);
            if let Err(error) = &written {
                warn_if_stuck(&inner, error, &mut warned);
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
    #[cfg(test)]
    inner.stuck_warnings.fetch_add(1, Ordering::AcqRel);
}

fn stuck_warning_due(age_secs: u64, warned: Option<Instant>, now: Instant) -> bool {
    age_secs >= STUCK_QUEUE_WARNING.as_secs()
        && warned
            .is_none_or(|warned_at| now.saturating_duration_since(warned_at) >= STUCK_QUEUE_WARNING)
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

#[derive(Debug)]
struct LostMark {
    rows: u64,
    credits: u64,
}

pub(super) fn book_abandoned(
    chain: &mut ChainState,
    file: &File,
    path: &std::path::Path,
    claims: &[Claim],
    fault: WriteFault,
) -> Result<()> {
    let batch = claims.iter().flat_map(abandoned_rows).collect();
    let report = chain.write_batch(file, path, batch, fault);
    if let Some(failure) = report.failure {
        return Err(failure);
    }
    for item in report.items {
        if let Written::Rejected(error, _) = item {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn unrecorded_expired(board: &Board, owner: &str, cursor: &Cursor) -> Vec<Claim> {
    board
        .expired(owner)
        .into_iter()
        .filter(|claim| !claim.is_recorded_in(&cursor.recorded_claim_ids))
        .collect()
}

fn unrecorded_others(owner: &str, board: &Board, cursor: &Cursor) -> ClaimSummary {
    board.others(owner, &cursor.recorded_claim_ids)
}

fn abandoned_rows(claim: &Claim) -> Vec<Queued> {
    let mut left = claim.credits;
    let mut rows = Vec::new();
    for (caller, held) in &claim.callers {
        let credits = held.credits.min(left);
        if credits > 0 {
            left = left.saturating_sub(credits);
            rows.push(abandoned_row(claim, credits, Some(caller)));
        }
    }
    if left > 0 || rows.is_empty() {
        rows.push(abandoned_row(claim, left, None));
    }
    rows
}

fn abandoned_row(claim: &Claim, credits: u64, caller: Option<&str>) -> Queued {
    let credits = u32::try_from(credits).unwrap_or(u32::MAX);
    let mut row = ledger_written_row(ABANDONED_TOOL, ABANDONED_STATUS, credits);
    row.record.args_hash = claim.ledger_id();
    row.record.caller = caller.map(str::to_owned);
    // The claim's own time, so a caller's day ends 24 hours after the call and not after this row.
    row.observed_unix = row.observed_unix.min(claim.ts_unix_ms / 1_000);
    row
}

fn queued_held(record: &CallRecord) -> Held {
    Held {
        credits: u64::from(record_credits(record)),
        calls: u64::from(!is_bookkeeping(&record.tool, &record.status)),
    }
}

fn lost_marker(credits: u32) -> Queued {
    ledger_written_row(ROWS_LOST_TOOL, ROWS_LOST_STATUS, credits)
}

fn ledger_written_row(tool: &str, status: CallStatus, credits: u32) -> Queued {
    Queued {
        record: CallRecord {
            tool: tool.to_owned(),
            credits_estimated: credits,
            credits_actual: Some(credits),
            batch_multiplier: 1,
            status: status.to_string(),
            ..CallRecord::default()
        },
        observed_unix: unix_now(),
    }
}

fn is_lost_marker(tool: &str, status: &str) -> bool {
    tool == ROWS_LOST_TOOL && status == ROWS_LOST_STATUS.to_string()
}

pub(super) fn is_abandoned(tool: &str, status: &str) -> bool {
    tool == ABANDONED_TOOL && status == ABANDONED_STATUS.to_string()
}

pub(super) fn is_carried(tool: &str, status: &str) -> bool {
    tool == CARRIED_TOOL && status == CARRIED_STATUS
}

pub(super) fn is_bookkeeping(tool: &str, status: &str) -> bool {
    is_abandoned(tool, status) || is_lost_marker(tool, status) || is_carried(tool, status)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use super::{QUEUE_CAPACITY, Queued, STUCK_QUEUE_WARNING, stuck_warning_due};
    use crate::error::Error;
    use crate::ledger::chain::{GENESIS, MAX_LINE_BYTES, WriteFault};
    use crate::ledger::reservations::{Claim, board_path, temp_path, unix_millis};
    use crate::ledger::testing::{
        SHORT, append_claim, append_raw, busy_ledger, claims_on_disk, exclusive_holder,
        expired_stamp, finishes_under_a_held_lock, inject, line_of, open_booking, open_timed,
        plant_claim, record, record_cost, row_with, wait_until,
    };
    use crate::ledger::{Ledger, LedgerRow, verify};
    use crate::scratch_dir::ScratchDir;
    use crate::utc::unix_now;

    #[test]
    fn a_queued_row_keeps_its_claim_fresh_without_a_reservation() {
        let scratch = ScratchDir::new("ledger-heartbeat-queued");
        let path = scratch.join("calls.jsonl");
        let ledger = open_timed(&path, SHORT);
        let held = ledger
            .reserve(crate::Credits::new(6), crate::Credits::new(10))
            .expect("reservation");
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
    fn lost_rows_leave_one_marker_row_once_the_chain_can_be_written() {
        let scratch = ScratchDir::new("ledger-lost-marker");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        for _ in 0..=QUEUE_CAPACITY {
            ledger.inner.enqueue(Queued {
                record: record_cost(2),
                observed_unix: unix_now(),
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
        assert!(
            markers
                .iter()
                .all(|row| row.tool == "ledger" && row.credits_actual == Some(2)),
            "the marker carries the credits of the lost row: {markers:?}"
        );
        let total = u64::try_from(QUEUE_CAPACITY).expect("capacity") + 3;
        assert_eq!(verify(&path).expect("chain verifies"), total);
        let reopened = Ledger::open(&path).expect("reopen");
        let queued_credits = u64::try_from(QUEUE_CAPACITY).expect("capacity") * 2;
        let totals = reopened.totals().expect("totals");
        assert_eq!(
            totals.credits,
            queued_credits + 2 + 2,
            "a restart still counts the lost credits through the marker row"
        );
        assert_eq!(
            totals.calls,
            total - 1,
            "the marker row carries credits but is not a call"
        );
        assert!(
            reopened
                .reserve(crate::Credits::new(1), crate::Credits::new(10_000))
                .is_ok(),
            "a marker row does not refuse calls after a restart"
        );
        drop(reopened);
    }

    #[test]
    fn a_lost_row_refuses_calls_and_reads_not_ready_until_its_marker_is_written() {
        let scratch = ScratchDir::new("ledger-lost-unmarked");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        ledger.inner.flusher.store(true, Ordering::Release);
        for _ in 0..=QUEUE_CAPACITY {
            ledger.inner.enqueue(Queued {
                record: record_cost(2),
                observed_unix: unix_now(),
            });
        }
        assert!(
            !ledger.healthy(),
            "an unwritten marker must show in readiness"
        );
        let message = ledger
            .reserve(crate::Credits::new(1), crate::Credits::new(10_000))
            .expect_err("the marker cannot be written while the lock is held")
            .to_string();
        assert!(message.contains("1 earlier calls (2 credits)"), "{message}");
        assert!(message.contains("could not be recorded"), "{message}");
        assert!(
            ledger
                .last_fault()
                .is_some_and(|fault| fault.contains("rows_lost")),
            "{:?}",
            ledger.last_fault()
        );
        let _ = holder.unlock();
        ledger
            .flush()
            .expect("the queue and the marker are written");
        assert!(ledger.healthy(), "a written marker lifts the refusal");
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(10_000))
                .is_ok()
        );
        assert_eq!(ledger.lost(), 1, "the loss stays reported");
        ledger.inner.flusher.store(false, Ordering::Release);
        drop(ledger);
    }

    #[test]
    fn a_queue_stuck_behind_a_held_lock_reaches_the_warning() {
        let scratch = ScratchDir::new("ledger-stuck-warning");
        let path = scratch.join("calls.jsonl");
        let (ledger, holder) = busy_ledger(&path);
        let warned = || ledger.inner.stuck_warnings.load(Ordering::Acquire);
        let minute_ago = unix_now().saturating_sub(STUCK_QUEUE_WARNING.as_secs() + 5);
        ledger.inner.enqueue(Queued {
            record: record(),
            observed_unix: minute_ago,
        });
        assert!(
            wait_until(Duration::from_secs(5), || warned() > 0),
            "the retry thread must warn about a row that waited past a minute"
        );
        assert_eq!(warned(), 1, "at most one warning a minute");
        let _ = holder.unlock();
        ledger
            .flush()
            .expect("the row is written once the lock is free");
        drop(ledger);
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
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(1))
                .is_err(),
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
                observed_unix: unix_now(),
            });
        }
        assert_eq!(ledger.lost(), 1);
        assert_eq!(ledger.lost_credits(), 2);
        let message = ledger
            .reserve(crate::Credits::new(1), crate::Credits::new(10_000))
            .expect_err("a lost row must stop budget checks until it is marked")
            .to_string();
        assert!(message.contains("could not be recorded"), "{message}");
        let _ = holder.unlock();
        drop(ledger);
    }

    #[test]
    fn an_unencodable_call_is_counted_into_the_chain_by_its_marker_row() {
        let scratch = ScratchDir::new("ledger-unhealthy");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.inner.flusher.store(true, Ordering::Release);
        let mut broken = record_cost(4);
        broken.tool = "a".repeat(MAX_LINE_BYTES + 1);
        assert!(ledger.append(broken).is_err());
        assert_eq!(
            ledger.queued(),
            0,
            "a row that can never be written is not queued"
        );
        assert_eq!((ledger.lost(), ledger.lost_credits()), (1, 4));
        assert!(!ledger.healthy());
        let held = ledger
            .reserve(crate::Credits::new(1), crate::Credits::new(100))
            .expect("the marker row is written first, so the budget counts again");
        assert_eq!(
            ledger.totals().expect("totals").credits,
            4,
            "the marker row carries the lost credits"
        );
        assert!(ledger.healthy());
        assert!(
            matches!(
                ledger.reserve(crate::Credits::new(96), crate::Credits::new(100)),
                Err(Error::BudgetRefused { .. })
            ),
            "4 lost, 1 held, and 96 more pass 100"
        );
        ledger
            .append_reserved(record(), Some(held))
            .expect("later calls are still recorded");
        assert_eq!(verify(&path).expect("chain verifies"), 2);
        ledger.inner.flusher.store(false, Ordering::Release);
        drop(ledger);
        let reopened = Ledger::open(&path).expect("reopen");
        assert_eq!(reopened.totals().expect("totals").credits, 5);
        drop(reopened);
    }

    fn rows_with_status(path: &Path, status: &str) -> usize {
        std::fs::read_to_string(path)
            .expect("read the ledger")
            .lines()
            .map(|line| serde_json::from_str::<LedgerRow>(line).expect("row"))
            .filter(|row| row.status == status)
            .count()
    }

    fn plant_expired(path: &Path, credits: u64) {
        plant_claim(path, "killed", credits, expired_stamp());
    }

    #[test]
    fn a_reservation_whose_claim_cannot_be_written_gives_its_credits_back() {
        let scratch = ScratchDir::new("ledger-reserve-publish-fails");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let blocker = temp_path(&board_path(&path));
        std::fs::create_dir(&blocker).expect("block the temporary file");
        assert!(
            ledger
                .reserve(crate::Credits::new(3), crate::Credits::new(10))
                .is_err(),
            "the claim cannot be written"
        );
        assert_eq!(ledger.pending(), 0, "a failed reservation holds nothing");
        assert!(!ledger.inner.holds_claim(), "no claim is left to renew");
        assert!(claims_on_disk(&path).is_empty());
        std::fs::remove_dir(&blocker).expect("unblock");
        let whole = ledger
            .reserve(crate::Credits::new(10), crate::Credits::new(10))
            .expect("the whole budget is free once the file can be written");
        drop(whole);
        drop(ledger);
    }

    #[test]
    fn readiness_stays_off_until_the_reservation_temporary_file_can_be_written() {
        let scratch = ScratchDir::new("ledger-probe-temporary");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let blocker = temp_path(&board_path(&path));
        std::fs::create_dir(&blocker).expect("block the temporary file");
        assert!(
            ledger
                .reserve(crate::Credits::new(3), crate::Credits::new(10))
                .is_err()
        );
        assert!(
            !ledger.recover_if_unhealthy(),
            "a recovery with nothing to publish must still probe the write"
        );
        assert!(!ledger.healthy());
        assert!(ledger.fault_remedy().contains("calls.reservations.jsonl"));
        std::fs::remove_dir(&blocker).expect("unblock");
        ledger.inner.forget_last_recovery();
        assert!(ledger.recover_if_unhealthy());
        assert!(!blocker.exists(), "the probe leaves no file behind");
        assert!(claims_on_disk(&path).is_empty());
        drop(ledger);
    }

    #[test]
    fn readiness_stays_off_while_an_expired_claim_cannot_be_recorded() {
        let scratch = ScratchDir::new("ledger-probe-abandoned");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        ledger.inner.flusher.store(true, Ordering::Release);
        plant_expired(&path, 6);
        inject(&ledger, WriteFault::Sync);
        inject(&ledger, WriteFault::Sync);
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_err()
        );
        assert!(
            !ledger.recover_if_unhealthy(),
            "the claim still cannot be recorded"
        );
        ledger.inner.forget_last_recovery();
        assert!(ledger.recover_if_unhealthy());
        assert_eq!(rows_with_status(&path, "error:ownserp.abandoned"), 1);
        ledger.inner.flusher.store(false, Ordering::Release);
        drop(ledger);
    }

    #[test]
    fn a_flush_waits_for_a_writer_that_has_already_drained_the_queue() {
        let scratch = ScratchDir::new("ledger-flush-mid-write");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        assert!(
            !ledger.inner.has_work(),
            "the queue is empty, as it is while a writer holds its rows"
        );
        let writer = exclusive_holder(&path);
        let (flushed, early) = finishes_under_a_held_lock(writer, || ledger.flush());
        assert!(
            !early,
            "flush returned while the writer held the ledger lock"
        );
        flushed.expect("flush");
        drop(ledger);
    }

    #[test]
    fn an_expired_claim_is_recorded_once_while_the_reservation_file_cannot_be_rewritten() {
        let scratch = ScratchDir::new("ledger-abandoned-once");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        ledger.inner.flusher.store(true, Ordering::Release);
        plant_expired(&path, 6);
        let live = Claim::new("elsewhere".to_owned(), 1, unix_millis());
        append_claim(&path, &live);
        let blocker = temp_path(&board_path(&path));
        std::fs::create_dir(&blocker).expect("block the temporary file");
        assert!(
            ledger
                .reserve(crate::Credits::new(1), crate::Credits::new(100))
                .is_err()
        );
        for _ in 0..3 {
            let left = ledger
                .flush()
                .expect_err("the expired claim is still in the file");
            assert!(left.to_string().contains("reservation file"), "{left}");
        }
        assert_eq!(rows_with_status(&path, "error:ownserp.abandoned"), 1);
        let view = ledger.budget_view(Some(100)).expect("view");
        assert_eq!(
            (view.recorded, view.expired_elsewhere, view.held_elsewhere),
            (6, 0, 1),
            "a recorded claim counts once"
        );
        std::fs::remove_dir(&blocker).expect("unblock");
        ledger.flush().expect("the claim leaves the file");
        assert_eq!(claims_on_disk(&path), vec![live]);
        ledger.flush().expect("nothing is left to do");
        assert_eq!(rows_with_status(&path, "error:ownserp.abandoned"), 1);
        assert_eq!(verify(&path).expect("chain verifies"), 1);
        ledger.inner.flusher.store(false, Ordering::Release);
        drop(ledger);
    }

    #[test]
    fn a_failed_write_left_on_disk_is_read_before_an_expired_claim_is_recorded() {
        let scratch = ScratchDir::new("ledger-kept-then-abandoned");
        let path = scratch.join("calls.jsonl");
        let ledger = open_booking(&path);
        ledger.append(record()).expect("first row");
        plant_expired(&path, 6);
        inject(&ledger, WriteFault::SyncAndTruncate);
        assert!(ledger.append(record()).is_err());
        assert_eq!(
            verify(&path).expect("the abandoned row follows the kept row"),
            3
        );
        ledger.append(record()).expect("a later row");
        assert_eq!(verify(&path).expect("chain verifies"), 4);
        assert_eq!(ledger.totals().expect("totals").credits, 9);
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
        let scratch = ScratchDir::new("ledger-drop-lock");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.inner.flusher.store(true, Ordering::Release);
        for _ in 0..3 {
            ledger.inner.enqueue(Queued {
                record: record(),
                observed_unix: unix_now(),
            });
        }
        let mut writer = exclusive_holder(&path);
        let (dropping, dropped) = std::sync::mpsc::channel::<()>();
        let last_handle = std::thread::spawn(move || {
            let _ = dropping.send(());
            drop(ledger);
        });
        dropped.recv().expect("the drop has started");
        let _ = wait_until(Duration::from_millis(200), || last_handle.is_finished());
        assert!(
            !last_handle.is_finished(),
            "the last handle must wait for the writer's lock before it flushes"
        );
        writer
            .write_all(line_of(&row_with(1, GENESIS, 1)).as_bytes())
            .expect("the other writer's row");
        let _ = writer.unlock();
        last_handle.join().expect("join");
        assert_eq!(
            verify(&path).expect("the flush continues the other writer's chain"),
            4
        );
    }
}
