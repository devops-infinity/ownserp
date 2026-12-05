use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

const BEAT_EVERY: Duration = Duration::from_secs(1);
const EXIT_STALLED: i32 = 75;

#[derive(Debug, Default)]
struct Pulse {
    beats: AtomicU64,
    stopped: AtomicBool,
}

#[derive(Debug)]
pub(super) struct Watchdog {
    pulse: Arc<Pulse>,
    beater: JoinHandle<()>,
}

impl Watchdog {
    pub(super) fn start(stale_after: Duration) -> Self {
        Self::start_with(stale_after, BEAT_EVERY, move || {
            tracing::error!(
                stalled_secs = stale_after.as_secs(),
                exit_code = EXIT_STALLED,
                "the HTTP server's async runtime made no progress for the whole window; exiting so its supervisor restarts it"
            );
            std::process::exit(EXIT_STALLED);
        })
    }

    fn start_with(
        stale_after: Duration,
        beat_every: Duration,
        on_stall: impl FnOnce() + Send + 'static,
    ) -> Self {
        let pulse = Arc::new(Pulse::default());
        let beating = Arc::clone(&pulse);
        let beater = tokio::spawn(async move {
            let mut ticks = tokio::time::interval(beat_every);
            loop {
                ticks.tick().await;
                beating.beats.fetch_add(1, Ordering::Relaxed);
            }
        });
        let watched = Arc::clone(&pulse);
        let poll = (stale_after / 4).max(Duration::from_millis(10));
        std::thread::spawn(move || watch(&watched, stale_after, poll, on_stall));
        Self { pulse, beater }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.pulse.stopped.store(true, Ordering::SeqCst);
        self.beater.abort();
    }
}

fn watch(pulse: &Pulse, stale_after: Duration, poll: Duration, on_stall: impl FnOnce()) {
    let mut seen = pulse.beats.load(Ordering::Relaxed);
    let mut changed_at = Instant::now();
    loop {
        std::thread::sleep(poll);
        if pulse.stopped.load(Ordering::SeqCst) {
            return;
        }
        let beats = pulse.beats.load(Ordering::Relaxed);
        let now = Instant::now();
        if beats != seen {
            seen = beats;
            changed_at = now;
        } else if now.saturating_duration_since(changed_at) >= stale_after {
            on_stall();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[tokio::test]
    async fn a_runtime_that_keeps_beating_is_never_called_stalled() {
        let (stalled, report) = mpsc::channel();
        let watchdog = Watchdog::start_with(
            Duration::from_millis(300),
            Duration::from_millis(20),
            move || {
                let _ = stalled.send(());
            },
        );
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(
            report.try_recv().is_err(),
            "a beating runtime was called stalled"
        );
        drop(watchdog);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(report.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_runtime_that_stops_beating_is_called_stalled_once_the_window_passes() {
        let (stalled, report) = mpsc::channel();
        let watchdog = Watchdog::start_with(
            Duration::from_millis(200),
            Duration::from_millis(20),
            move || {
                let _ = stalled.send(());
            },
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        watchdog.beater.abort();
        let waiting = move || report.recv_timeout(Duration::from_secs(5));
        let called = tokio::task::spawn_blocking(waiting)
            .await
            .expect("the wait task");
        assert!(called.is_ok(), "the stall was not reported");
        drop(watchdog);
    }
}
