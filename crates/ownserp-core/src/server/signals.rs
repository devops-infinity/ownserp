#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio_util::sync::CancellationToken;

const INTERRUPT_EXIT: u8 = 130;
#[cfg(unix)]
const TERMINATE_EXIT: u8 = 143;
#[cfg(unix)]
const HANGUP_EXIT: u8 = 129;

/// Ctrl-C, SIGTERM, and SIGHUP, caught from the moment this value is made inside a runtime.
#[derive(Debug)]
pub struct ShutdownSignals {
    #[cfg(unix)]
    interrupt: Option<Signal>,
    #[cfg(unix)]
    terminate: Option<Signal>,
    #[cfg(unix)]
    hangup: Option<Signal>,
    #[cfg(windows)]
    interrupt: Option<tokio::signal::windows::CtrlC>,
}

impl ShutdownSignals {
    /// Registers every signal at once, so none that arrives later ends the process by itself.
    #[must_use]
    pub fn register() -> Self {
        Self {
            #[cfg(unix)]
            interrupt: registered(signal(SignalKind::interrupt())),
            #[cfg(unix)]
            terminate: registered(signal(SignalKind::terminate())),
            #[cfg(unix)]
            hangup: registered(signal(SignalKind::hangup())),
            #[cfg(windows)]
            interrupt: registered(tokio::signal::windows::ctrl_c()),
        }
    }

    /// Waits for the next signal and returns the exit code a shell reports for it.
    #[cfg(unix)]
    pub async fn next(&mut self) -> u8 {
        tokio::select! {
            () = wait_for_signal(self.interrupt.as_mut()) => INTERRUPT_EXIT,
            () = wait_for_signal(self.terminate.as_mut()) => TERMINATE_EXIT,
            () = wait_for_signal(self.hangup.as_mut()) => HANGUP_EXIT,
        }
    }

    /// Waits for the next Ctrl-C and returns its exit code.
    #[cfg(windows)]
    pub async fn next(&mut self) -> u8 {
        let is_received = match self.interrupt.as_mut() {
            Some(interrupt) => interrupt.recv().await.is_some(),
            None => false,
        };
        if !is_received {
            std::future::pending::<()>().await;
        }
        INTERRUPT_EXIT
    }
}

/// The first stop signal asks a server to finish, and the second one asks it to stop at once.
#[derive(Debug, Clone, Default)]
pub(crate) struct StopRequests {
    pub(crate) first: CancellationToken,
    pub(crate) second: CancellationToken,
}

impl StopRequests {
    pub(crate) fn listen() -> Self {
        let mut signals = ShutdownSignals::register();
        let requests = Self::default();
        let sender = requests.clone();
        tokio::spawn(async move {
            signals.next().await;
            sender.first.cancel();
            signals.next().await;
            sender.second.cancel();
        });
        requests
    }
}

fn registered<S>(registration: std::io::Result<S>) -> Option<S> {
    registration
        .inspect_err(|error| {
            tracing::warn!(
                %error,
                "a signal handler could not be registered; waiting on the remaining signals"
            );
        })
        .ok()
}

#[cfg(unix)]
async fn wait_for_signal(signal: Option<&mut Signal>) {
    let is_received = match signal {
        Some(signal) => signal.recv().await.is_some(),
        None => false,
    };
    if !is_received {
        std::future::pending::<()>().await;
    }
}
