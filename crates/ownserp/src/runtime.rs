use std::future::Future;
use std::time::Duration;

use anyhow::Context;
use tokio::runtime::Runtime;

const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

pub(crate) fn current_thread() -> anyhow::Result<Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building the current-thread runtime")
}

pub(crate) fn multi_thread() -> anyhow::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building the multithread runtime")
}

pub(crate) fn block_on_and_stop<F: Future>(runtime: Runtime, future: F) -> F::Output {
    let outcome = runtime.block_on(future);
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocking_input_read_does_not_hold_the_runtime_open() {
        let runtime = current_thread().expect("runtime");
        let _blocking =
            runtime.spawn_blocking(|| std::thread::sleep(std::time::Duration::from_secs(5)));
        let started = std::time::Instant::now();
        let answer = block_on_and_stop(runtime, async { 7 });
        assert_eq!(answer, 7);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
