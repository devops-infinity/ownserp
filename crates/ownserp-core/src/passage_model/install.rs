use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::files::{
    DOWNLOAD_SILENCE, MODEL_FILES, MODEL_REPOSITORY_URL, MODEL_REVISION, ModelFile,
    PassageModelFileReport, download_client, holds_older_revision, sync_files,
};
use super::{Fallback, PassageModelState};
use crate::error::{Error, Result, io};
use crate::file_safety::{create_private_dir, create_private_file, open_private_read_write};
use crate::fs_read::read_capped_text;
use crate::outbound::Outbound;
use crate::sync::lock;
use crate::text::{self, MESSAGE_CHARS};
use crate::utc::{parse_rfc3339, rfc3339, unix_now};
use crate::work_states::{self, Report};

const LOCK_FILE: &str = "download.lock";
const FAILURE_FILE: &str = "last-failure";
const STARTED_FILE: &str = "download-started";
const CUT_OFF: &str =
    "it was cut off when its ownserp process ended, and every verified file is kept";
const MAX_FAILURE_BYTES: u64 = 4 * 1024;
const RETRY_AFTER_SECS: u64 = 600;
const LOCK_POLL: Duration = Duration::from_millis(500);

static RUNNING_DOWNLOAD_COUNT: AtomicUsize = AtomicUsize::new(0);
// A full disk also refuses the failure file, so the failure is kept here until the file takes it.
static UNRECORDED_FAILURES: Mutex<BTreeMap<PathBuf, (Instant, String)>> =
    Mutex::new(BTreeMap::new());

/// What the download of the passage model is doing, in this process or another one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PassageModelDownload {
    /// No download runs, and the last one did not fail.
    Idle,
    /// A download runs now.
    Running,
    /// The last download failed.
    Failed {
        /// When it failed, as an RFC 3339 time.
        failed_at: String,
        /// What went wrong.
        reason: String,
    },
    /// The last download was cut off, because its process ended.
    Interrupted {
        /// When it started, as an RFC 3339 time.
        started_at: String,
    },
}

/// Reads what the download of the passage model in `directory` is doing.
#[must_use]
pub fn passage_model_download(directory: &Path) -> PassageModelDownload {
    let is_locked = File::open(directory.join(LOCK_FILE)).is_ok_and(|file| {
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    });
    if is_locked {
        return PassageModelDownload::Running;
    }
    if let Some(started_at) = cut_off_start(directory) {
        return PassageModelDownload::Interrupted { started_at };
    }
    last_failure(directory).unwrap_or(PassageModelDownload::Idle)
}

/// Brings the problem list in the ledger folder in line with what the model folder shows about the last download.
pub(crate) fn note_download_state(directory: &Path, ledger_dir: &Path) {
    let report = Report::passage_model();
    match passage_model_download(directory) {
        PassageModelDownload::Running => {}
        PassageModelDownload::Idle => work_states::note_success(ledger_dir, &[report]),
        PassageModelDownload::Failed { failed_at, reason } => {
            if let Some(failed_at) = parse_rfc3339(&failed_at) {
                work_states::note_failure_at(ledger_dir, &report, &reason, failed_at);
            }
        }
        PassageModelDownload::Interrupted { .. } => {
            work_states::note_condition(ledger_dir, &report, CUT_OFF);
        }
    }
}

/// Goes on with a download that was cut off, and replaces the files of an older pinned revision; needs a runtime.
pub fn resume_passage_model_download(ledger_dir: &Path) {
    let Ok(directory) = super::passage_model_directory() else {
        return;
    };
    let is_cut_off = matches!(
        passage_model_download(&directory),
        PassageModelDownload::Interrupted { .. }
    );
    if !is_cut_off && !holds_older_revision(&directory) {
        return;
    }
    note_download_state(&directory, ledger_dir);
    if start_download(Source::pinned, directory) == Fallback::Downloading {
        tracing::info!("the passage model is downloaded in the background");
    }
}

fn cut_off_start(directory: &Path) -> Option<String> {
    let file = File::open(directory.join(STARTED_FILE)).ok()?;
    let started_at = read_capped_text(file, MAX_FAILURE_BYTES).ok()??;
    parse_rfc3339(&started_at).map(|_| started_at)
}

fn record_start(directory: &Path) {
    let written = create_private_file(&directory.join(STARTED_FILE))
        .and_then(|mut file| std::io::Write::write_all(&mut file, rfc3339(unix_now()).as_bytes()));
    if let Err(error) = written {
        tracing::debug!(%error, "the start of the passage model download was not recorded");
    }
}

/// Whether this process started a download in the background and it has not ended, as after the runtime that ran it stopped.
#[must_use]
pub fn passage_model_download_is_unfinished() -> bool {
    RUNNING_DOWNLOAD_COUNT.load(Ordering::Acquire) > 0
}

fn last_failure(directory: &Path) -> Option<PassageModelDownload> {
    let file = File::open(directory.join(FAILURE_FILE)).ok()?;
    let text = read_capped_text(file, MAX_FAILURE_BYTES).ok()??;
    let (failed_at, reason) = text.split_once('\n')?;
    parse_rfc3339(failed_at)?;
    Some(PassageModelDownload::Failed {
        failed_at: failed_at.to_owned(),
        reason: text::clean(reason, MESSAGE_CHARS),
    })
}

fn recent_failure_reason(directory: &Path) -> Option<String> {
    let unrecorded = lock(&UNRECORDED_FAILURES).get(directory).cloned();
    if let Some((failed_at, reason)) = unrecorded {
        return (failed_at.elapsed().as_secs() < RETRY_AFTER_SECS).then_some(reason);
    }
    let PassageModelDownload::Failed { failed_at, reason } = last_failure(directory)? else {
        return None;
    };
    let failed_at = parse_rfc3339(&failed_at)?;
    let now = unix_now();
    // A time in the future comes from a clock that was set back since, and says nothing about now.
    (failed_at <= now && now < failed_at.saturating_add(RETRY_AFTER_SECS)).then_some(reason)
}

fn failure_text(error: &Error) -> String {
    let mut reason = error.to_string();
    for cause in error.causes() {
        reason.push_str(": ");
        reason.push_str(&cause);
    }
    text::clean(&reason, MESSAGE_CHARS)
}

fn record_outcome<T>(directory: &Path, outcome: &Result<T>) {
    let _ = std::fs::remove_file(directory.join(STARTED_FILE));
    let file = directory.join(FAILURE_FILE);
    let recorded = match outcome {
        Ok(_) => match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
        Err(error) => {
            let line = format!("{}\n{}", rfc3339(unix_now()), failure_text(error));
            create_private_file(&file)
                .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()))
        }
    };
    let mut unrecorded = lock(&UNRECORDED_FAILURES);
    unrecorded.remove(directory);
    if let Err(error) = recorded {
        tracing::warn!(%error, "the outcome of the passage model download was not recorded");
        if let Err(failure) = outcome {
            unrecorded.insert(
                directory.to_path_buf(),
                (Instant::now(), failure_text(failure)),
            );
        }
    }
}

/// Held while one process downloads, so several servers on a machine download the model once.
#[derive(Debug)]
struct DownloadLock(#[allow(dead_code, reason = "the open file holds the lock")] File);

impl DownloadLock {
    fn try_acquire(directory: &Path) -> std::io::Result<Option<Self>> {
        create_private_dir(directory)?;
        let file = open_private_read_write(&directory.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    async fn acquire(directory: &Path) -> std::io::Result<Self> {
        let mut has_waited = false;
        loop {
            if let Some(lock) = Self::try_acquire(directory)? {
                return Ok(lock);
            }
            if !has_waited {
                tracing::warn!(
                    "another ownserp process downloads the passage model; waiting for it"
                );
                has_waited = true;
            }
            tokio::time::sleep(LOCK_POLL).await;
        }
    }
}

/// Where the pinned files come from.
#[derive(Debug, Clone)]
pub(super) struct Source {
    pub(super) client: Outbound,
    pub(super) base_url: String,
    pub(super) files: Vec<ModelFile>,
    pub(super) revision: &'static str,
}

impl Source {
    fn pinned() -> Result<Self> {
        Ok(Self {
            client: download_client(DOWNLOAD_SILENCE)?,
            base_url: format!("{MODEL_REPOSITORY_URL}/{MODEL_REVISION}"),
            files: MODEL_FILES.to_vec(),
            revision: MODEL_REVISION,
        })
    }

    pub(super) async fn sync(
        &self,
        directory: &Path,
        starting: impl Fn(&PassageModelFileReport),
    ) -> Result<Vec<PassageModelFileReport>> {
        let outcome = sync_files(
            &self.client,
            &self.base_url,
            directory,
            &self.files,
            self.revision,
            starting,
        )
        .await;
        record_outcome(directory, &outcome);
        outcome
    }
}

/// Downloads each pinned file that has no verified copy, tells `starting` first, and saves it only after its size and SHA-256 match.
pub async fn sync_passage_model(
    directory: &Path,
    starting: impl Fn(&PassageModelFileReport),
) -> Result<Vec<PassageModelFileReport>> {
    let _lock = DownloadLock::acquire(directory)
        .await
        .map_err(io("locking the passage model folder"))?;
    let source = Source::pinned()?;
    record_start(directory);
    source.sync(directory, starting).await
}

/// Starts the download that `fallback` calls for in the background, and returns what the caller of research is told.
pub(crate) fn download_if_needed(fallback: Fallback, directory: Option<PathBuf>) -> Fallback {
    match directory {
        Some(directory) if needs_download(&fallback) => start_download(Source::pinned, directory),
        _ => fallback,
    }
}

const fn needs_download(fallback: &Fallback) -> bool {
    matches!(
        fallback,
        Fallback::Model(
            PassageModelState::Absent
                | PassageModelState::Partial
                | PassageModelState::Damaged { .. }
                | PassageModelState::Outdated
        )
    )
}

pub(super) fn start_download(
    source: impl FnOnce() -> Result<Source> + Send + 'static,
    directory: PathBuf,
) -> Fallback {
    if let Some(reason) = recent_failure_reason(&directory) {
        return Fallback::DownloadFailed(reason);
    }
    let lock = match DownloadLock::try_acquire(&directory) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Fallback::Downloading,
        Err(error) => return Fallback::DownloadFailed(error.to_string()),
    };
    record_start(&directory);
    RUNNING_DOWNLOAD_COUNT.fetch_add(1, Ordering::AcqRel);
    tokio::spawn(async move {
        let _lock = lock;
        let outcome = match source() {
            Ok(source) => source.sync(&directory, |_| {}).await,
            Err(error) => {
                let refused = Err(error);
                record_outcome(&directory, &refused);
                refused
            }
        };
        match outcome {
            Ok(_) => {
                tracing::info!("the passage model is installed, and research uses it from now on")
            }
            Err(error) => tracing::warn!(
                reason = %failure_text(&error),
                "the passage model could not be downloaded, so research picks passages by word match and tries again later"
            ),
        }
        RUNNING_DOWNLOAD_COUNT.fetch_sub(1, Ordering::AcqRel);
    });
    Fallback::Downloading
}
