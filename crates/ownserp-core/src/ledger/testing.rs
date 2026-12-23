use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::chain::{WriteFault, chain_hash};
use super::reservations::{Claim, RESERVATION_STALE_AFTER, Timing, board_path, unix_millis};
use super::{CallRecord, CallStatus, LOCK_WAIT_LIMIT, Ledger, LedgerRow, Queued};
use crate::sync::lock;
use crate::utc::unix_now;

pub(super) const SHORT: Timing = Timing {
    refresh_after: Duration::from_millis(50),
    stale_after: Duration::from_millis(500),
    book_after: Duration::ZERO,
};

pub(super) const BOOKS_AT_ONCE: Timing = Timing {
    book_after: Duration::ZERO,
    ..Timing::STANDARD
};

const HELD_LOCK_BOUND: Duration = Duration::from_secs(1);

pub(crate) fn exclusive_holder(path: &Path) -> File {
    let holder = OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)
        .expect("holder");
    holder.try_lock().expect("exclusive lock");
    holder
}

/// Puts a row into the queue that has waited there for this long.
pub(crate) fn queue_waiting_row(ledger: &Ledger, waited_secs: u64) {
    ledger.inner.enqueue(Queued {
        record: record(),
        observed_unix: unix_now().saturating_sub(waited_secs),
        settles: None,
    });
}

pub(crate) fn busy_ledger(path: &Path) -> (Ledger, File) {
    let ledger = Ledger::open_within(path, Duration::from_millis(60)).expect("ledger");
    (ledger, exclusive_holder(path))
}

pub(super) fn open_timed(path: &Path, timing: Timing) -> Ledger {
    Ledger::open_timed(path, LOCK_WAIT_LIMIT, timing).expect("ledger")
}

pub(crate) fn open_booking(path: &Path) -> Ledger {
    open_timed(path, BOOKS_AT_ONCE)
}

pub(super) fn open_pair(path: &Path) -> (Ledger, Ledger) {
    (
        Ledger::open(path).expect("first handle"),
        Ledger::open(path).expect("second handle"),
    )
}

pub(super) fn write_rows(path: &Path, count: usize) {
    let ledger = Ledger::open(path).expect("ledger");
    for _ in 0..count {
        ledger.append(record()).expect("append");
    }
}

pub(super) fn append_raw(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new()
        .append(true)
        .open(path)
        .expect("append open");
    file.write_all(bytes).expect("partial write");
}

pub(super) fn inject(ledger: &Ledger, fault: WriteFault) {
    lock(&ledger.inner.faults).push_back(fault);
}

pub(super) fn record() -> CallRecord {
    CallRecord {
        tool: "search".to_owned(),
        endpoint: "/search".to_owned(),
        args_hash: "0".repeat(64),
        credits_estimated: 1,
        batch_multiplier: 1,
        duration_ms: 1,
        status: CallStatus::Ok.to_string(),
        response_bytes: 10,
        tokens: 2,
        tokens_saved: 1,
        ..CallRecord::default()
    }
}

pub(crate) fn counted_by(ledger: &Ledger) -> u64 {
    ledger.budget_view(None).expect("view").counted()
}

pub(crate) fn day_of(ledger: &Ledger, caller: &str) -> (u64, u64) {
    let found = ledger.chain_use(&[caller.to_owned()]).expect("chain use");
    let day = found.days.get(caller).expect("the caller's day");
    (day.calls, day.credits)
}

pub(super) fn record_cost(credits: u32) -> CallRecord {
    let mut priced = record();
    priced.credits_estimated = credits;
    priced
}

pub(super) fn record_for(caller: &str, credits: u32) -> CallRecord {
    CallRecord {
        caller: Some(caller.to_owned()),
        ..record_cost(credits)
    }
}

pub(super) fn row_with(seq: u64, previous: &str, format_version: u64) -> LedgerRow {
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
        caller: None,
        carried_calls: 0,
        settles: None,
        v: format_version,
        prev: previous.to_owned(),
        hash: String::new(),
    };
    row.hash = chain_hash(previous, &row);
    row
}

pub(super) fn line_of(row: &LedgerRow) -> String {
    format!("{}\n", serde_json::to_string(row).expect("row"))
}

pub(super) fn plant_claim(ledger: &Path, owner: &str, credits: u64, ts_unix_ms: u64) {
    let claim = Claim::new(owner.to_owned(), credits, ts_unix_ms);
    let line = format!("{}\n", serde_json::to_string(&claim).expect("claim"));
    write_board(ledger, &line);
}

/// Writes the reservation file under the ledger lock, which the flusher of an earlier reservation takes too.
pub(super) fn write_board(ledger: &Path, text: &str) {
    let held = File::open(ledger).ok();
    if let Some(held) = &held {
        wait_until(Duration::from_secs(1), || held.try_lock().is_ok());
    }
    std::fs::write(board_path(ledger), text).expect("write the reservation file");
}

pub(super) fn append_claim(ledger: &Path, claim: &Claim) {
    let mut file = OpenOptions::new()
        .append(true)
        .open(board_path(ledger))
        .expect("open the reservation file");
    writeln!(file, "{}", serde_json::to_string(claim).expect("claim")).expect("append");
}

pub(super) fn expired_stamp() -> u64 {
    let window = u64::try_from(RESERVATION_STALE_AFTER.as_millis()).expect("window");
    unix_millis().saturating_sub(window.saturating_add(1_000))
}

pub(super) fn claims_on_disk(ledger: &Path) -> Vec<Claim> {
    match std::fs::read_to_string(board_path(ledger)) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).expect("claim"))
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read the reservation file: {error}"),
    }
}

pub(super) fn assert_the_heartbeat_exits_with_the_last_handle(path: &Path, timing: Timing) {
    let ledger = open_timed(path, timing);
    let held = ledger.reserve(crate::Credits::new(3)).expect("reservation");
    let running = Arc::clone(&ledger.inner.heartbeat);
    let inner = Arc::downgrade(&ledger.inner);
    assert!(running.load(Ordering::Acquire), "the reservation starts it");
    drop(ledger);
    drop(held);
    assert!(
        wait_until(Duration::from_secs(1), || inner.upgrade().is_none()),
        "the heartbeat must not keep the ledger alive"
    );
    assert!(
        wait_until(Duration::from_secs(1), || !running.load(Ordering::Acquire)),
        "the heartbeat must exit at once, not sleep out its {:?} interval",
        timing.refresh_after
    );
    assert!(
        wait_until(Duration::from_secs(1), || !board_path(path).exists()),
        "the last handle voids its record"
    );
}

pub(super) fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < limit {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

#[derive(Debug)]
pub(crate) struct Releaser {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<Instant>,
}

impl Releaser {
    pub(crate) fn start(holder: File, limit: Duration) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = stopped.recv_timeout(limit);
            let released = Instant::now();
            let _ = holder.unlock();
            released
        });
        Self { stop, thread }
    }

    pub(crate) fn finish(self) -> Instant {
        let _ = self.stop.send(());
        self.thread.join().expect("releaser")
    }
}

pub(super) fn finishes_under_a_held_lock<T: Send>(
    holder: File,
    measured: impl FnOnce() -> T + Send,
) -> (T, bool) {
    std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel::<()>();
        let measuring = scope.spawn(move || {
            let value = measured();
            let _ = done.send(());
            value
        });
        let is_early = finished.recv_timeout(HELD_LOCK_BOUND).is_ok();
        let _ = holder.unlock();
        (measuring.join().expect("measured"), is_early)
    })
}

pub(super) fn run_behind_blocked_writer<T: Send>(
    ledger: &Ledger,
    path: &Path,
    measured: impl FnOnce() -> T + Send,
) -> (T, bool) {
    let holder = exclusive_holder(path);
    let writer = {
        let ledger = ledger.clone();
        std::thread::spawn(move || ledger.append(record()))
    };
    std::thread::sleep(Duration::from_millis(250));
    let outcome = finishes_under_a_held_lock(holder, measured);
    assert!(writer.join().expect("join").is_ok());
    outcome
}
