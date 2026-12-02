use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::chain::{WriteFault, chain_hash};
use super::reservations::{Claim, Timing, board_path};
use super::{CallRecord, CallStatus, LOCK_WAIT_LIMIT, Ledger, LedgerRow, guard};

pub(super) fn exclusive_holder(path: &Path) -> File {
    let holder = OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)
        .expect("holder");
    holder.try_lock().expect("exclusive lock");
    holder
}

pub(super) fn busy_ledger(path: &Path) -> (Ledger, File) {
    let ledger = Ledger::open_within(path, Duration::from_millis(60)).expect("ledger");
    (ledger, exclusive_holder(path))
}

pub(super) fn open_timed(path: &Path, timing: Timing) -> Ledger {
    Ledger::open_timed(path, LOCK_WAIT_LIMIT, timing).expect("ledger")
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
    guard(&ledger.inner.faults).push_back(fault);
}

pub(super) fn record() -> CallRecord {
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

pub(super) fn record_cost(credits: u32) -> CallRecord {
    let mut priced = record();
    priced.credits_estimated = credits;
    priced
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
    let claim = Claim {
        owner: owner.to_owned(),
        credits,
        ts_unix_ms,
    };
    let line = format!("{}\n", serde_json::to_string(&claim).expect("claim"));
    std::fs::write(board_path(ledger), line).expect("plant a claim");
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
pub(super) struct Releaser {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<Instant>,
}

impl Releaser {
    pub(super) fn start(holder: File, limit: Duration) -> Self {
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = stopped.recv_timeout(limit);
            let released = Instant::now();
            let _ = holder.unlock();
            released
        });
        Self { stop, thread }
    }

    pub(super) fn finish(self) -> Instant {
        let _ = self.stop.send(());
        self.thread.join().expect("releaser")
    }
}

pub(super) fn run_behind_blocked_writer<T>(
    ledger: &Ledger,
    path: &Path,
    measured: impl FnOnce() -> T,
) -> (T, bool) {
    let releaser = Releaser::start(exclusive_holder(path), Duration::from_secs(2));
    let writer = {
        let ledger = ledger.clone();
        std::thread::spawn(move || ledger.append(record()))
    };
    std::thread::sleep(Duration::from_millis(250));
    let value = measured();
    let finished = Instant::now();
    let released = releaser.finish();
    assert!(writer.join().expect("join").is_ok());
    (value, finished < released)
}
