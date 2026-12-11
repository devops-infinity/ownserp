pub(crate) async fn shutdown_signal() {
    stop_signal().await;
}

/// Waits for Ctrl-C, SIGTERM, or SIGHUP and returns the exit code a shell reports for it.
pub async fn stop_signal() -> u8 {
    let interrupt = async {
        let registration = tokio::signal::ctrl_c().await;
        finish_signal(registration).await;
    };
    #[cfg(unix)]
    let terminate = unix_signal(tokio::signal::unix::SignalKind::terminate());
    #[cfg(unix)]
    let hangup = unix_signal(tokio::signal::unix::SignalKind::hangup());
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    #[cfg(not(unix))]
    let hangup = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => 130,
        () = terminate => 143,
        () = hangup => 129,
    }
}

#[cfg(unix)]
async fn unix_signal(kind: tokio::signal::unix::SignalKind) {
    match tokio::signal::unix::signal(kind) {
        Ok(mut signal) => {
            signal.recv().await;
        }
        Err(error) => {
            finish_signal(Err(error)).await;
        }
    }
}

async fn finish_signal(registration: std::io::Result<()>) {
    if let Err(error) = registration {
        tracing::warn!(
            %error,
            "a signal handler could not be registered; waiting on the remaining signals"
        );
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_failed_signal_registration_waits_instead_of_returning() {
        let outcome = tokio::time::timeout(
            Duration::from_millis(50),
            finish_signal(Err(std::io::Error::other("no handler"))),
        )
        .await;
        assert!(
            outcome.is_err(),
            "a failed registration must not end the wait"
        );
    }
}
