use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Called with the step number, the number of steps when it is known, and one line of text, for each finished part of a call.
pub type ProgressSink = Arc<dyn Fn(f64, Option<f64>, &str) + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) struct Progress {
    sink: Option<ProgressSink>,
    position: Arc<AtomicU32>,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Progress")
            .field("reporting", &self.sink.is_some())
            .field("position", &self.position.load(Ordering::Relaxed))
            .finish()
    }
}

impl Progress {
    pub(crate) fn silent() -> Self {
        Self::default()
    }

    pub(crate) fn reporting_to(sink: ProgressSink) -> Self {
        Self {
            sink: Some(sink),
            position: Arc::default(),
        }
    }

    fn step(&self, total: Option<usize>, message: &str) {
        let Some(sink) = &self.sink else {
            return;
        };
        let position = self
            .position
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let total = total.map(|total| u32::try_from(total).map_or(f64::from(u32::MAX), f64::from));
        sink(f64::from(position), total, message);
    }
}

tokio::task_local! {
    static CURRENT: Progress;
}

pub(crate) async fn reporting<F: Future>(progress: Progress, call: F) -> F::Output {
    CURRENT.scope(progress, call).await
}

/// Reports one finished unit of the running call when its caller asked for progress.
pub(crate) fn step(total: Option<usize>, message: &str) {
    let _ = CURRENT.try_with(|progress| progress.step(total, message));
}

#[cfg(test)]
pub(crate) type RecordedSteps = Arc<std::sync::Mutex<Vec<(f64, Option<f64>, String)>>>;

#[cfg(test)]
pub(crate) fn recording_sink() -> (ProgressSink, RecordedSteps) {
    let steps = RecordedSteps::default();
    let recorder = Arc::clone(&steps);
    let sink: ProgressSink = Arc::new(move |position, total, message: &str| {
        recorder
            .lock()
            .expect("lock")
            .push((position, total, message.to_owned()));
    });
    (sink, steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_step_reaches_the_sink_only_inside_a_reporting_call() {
        let (sink, seen) = recording_sink();
        step(Some(2), "outside");
        reporting(Progress::reporting_to(sink), async {
            step(Some(2), "first");
            step(Some(2), "second");
        })
        .await;
        reporting(Progress::silent(), async { step(None, "silent") }).await;
        let seen = seen.lock().expect("lock").clone();
        assert_eq!(
            seen,
            [
                (1.0, Some(2.0), "first".to_owned()),
                (2.0, Some(2.0), "second".to_owned())
            ]
        );
    }
}
