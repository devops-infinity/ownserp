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

/// Whether an MCP client holds the other end of the standard input, and not a terminal, a file, or /dev/null.
#[cfg(unix)]
pub(crate) fn has_client() -> bool {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;
    std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map(std::fs::File::from)
        .and_then(|input| input.metadata())
        .is_ok_and(|found| found.file_type().is_fifo() || found.file_type().is_socket())
}

#[cfg(not(unix))]
pub(crate) fn has_client() -> bool {
    use std::io::IsTerminal;
    !std::io::stdin().is_terminal()
}

pub(crate) fn block_on_and_stop<F: Future>(runtime: Runtime, future: F) -> F::Output {
    let outcome = runtime.block_on(future);
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    outcome
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn a_blocking_input_read_does_not_hold_the_runtime_open() {
        let runtime = current_thread().expect("runtime");
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_in_task = Arc::clone(&finished);
        let _blocking = runtime.spawn_blocking(move || {
            let _ = wait.recv_timeout(Duration::from_secs(60));
            finished_in_task.store(true, Ordering::SeqCst);
        });
        let answer = block_on_and_stop(runtime, async { 7 });
        assert_eq!(answer, 7);
        assert!(
            !finished.load(Ordering::SeqCst),
            "the runtime waited for the blocking read to end"
        );
        drop(release);
    }
}
