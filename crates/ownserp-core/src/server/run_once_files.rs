use std::collections::HashSet;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{Error, code, file_label};
use crate::file_safety::{
    create_private_dir, create_private_file, open_private_read_write, open_read_no_follow,
    path_names_file, sync_dir,
};
use crate::fs_read::read_capped;
use crate::utc::unix_now;

use super::run_once::UNKNOWN_REMEDY;
pub(super) use crate::ledger::{
    RUN_ONCE_DIR as ANSWERS_DIR, RUN_ONCE_LOCK_FILE as LOCK_FILE, RUN_ONCE_STORE_FILE as STORE_FILE,
};
const DAMAGED_PREFIX: &str = "run-once-";
const DAMAGED_SUFFIX: &str = "-damaged.jsonl";
const ANSWER_SUFFIX: &str = ".json";
const TEMP_SUFFIX: &str = ".tmp";
const CLAIM_ID_CHARS: usize = 32;
const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_WAIT_STEP: Duration = Duration::from_millis(10);
const LOCK_RETRY_SECS: u64 = 1;
pub(super) const NEWER_REMEDY: &str = "Send the call without its runOnceKey, or tell the operator: a newer ownserp build wrote the run-once store run-once.jsonl in the ledger folder, so this build neither replayed nor sent this keyed call, and nothing was billed. The operator runs the newest ownserp build on every process that uses this ledger folder. Keep run-once.jsonl and the run-once folder as they are, because they hold the newer build's stored answers.";
pub(super) const FAILED_REMEDY: &str = "Send the call without its runOnceKey, or tell the operator: the run-once store run-once.jsonl in the ledger folder could not be read or written, so this keyed call was neither replayed nor sent, and nothing was billed. The operator checks the ledger folder's permissions, owner, and free space.";
const BUSY_REMEDY: &str = "Another ownserp process or call held run-once.lock in the ledger folder for the whole wait, so nothing was sent or billed. Wait the seconds in retryAfterSecs and send the same call with the same runOnceKey.";

#[derive(Debug)]
pub(super) enum Fault {
    AnswerLost {
        file: String,
        detail: String,
    },
    Newer {
        line: usize,
        version: u64,
    },
    Failed {
        file: String,
        context: &'static str,
        detail: String,
    },
    Busy,
}

impl Fault {
    pub(super) fn answer_lost(file: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::AnswerLost {
            file: file.into(),
            detail: detail.into(),
        }
    }

    fn failed(file: impl Into<String>, context: &'static str, error: &std::io::Error) -> Self {
        Self::Failed {
            file: file.into(),
            context,
            detail: error.kind().to_string(),
        }
    }

    pub(super) fn into_error(self) -> Error {
        match self {
            Self::AnswerLost { file, detail } => Error::Refused {
                code: code::RUN_ONCE_UNKNOWN,
                message: format!(
                    "the first call with this runOnceKey was answered, and its stored answer {file} is lost ({detail})"
                ),
                remedy: UNKNOWN_REMEDY,
            },
            Self::Newer { line, version } => Error::Refused {
                code: code::LEDGER_FAULT,
                message: format!(
                    "line {line} of the run-once store file {STORE_FILE} was written by a newer ownserp build (store format {version}), so this keyed call was neither replayed nor sent"
                ),
                remedy: NEWER_REMEDY,
            },
            Self::Failed {
                file,
                context,
                detail,
            } => Error::Refused {
                code: code::LEDGER_FAULT,
                message: format!("the run-once store file {file} failed while {context}: {detail}"),
                remedy: FAILED_REMEDY,
            },
            Self::Busy => Error::Busy {
                message: format!("{LOCK_FILE} is held by another process or call"),
                remedy: BUSY_REMEDY,
                retry_after_secs: LOCK_RETRY_SECS,
            },
        }
    }
}

#[derive(Debug)]
pub(super) struct StoreLock {
    file: File,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Debug)]
pub(super) struct Files {
    dir: PathBuf,
}

pub(super) fn is_claim_id(text: &str) -> bool {
    text.len() == CLAIM_ID_CHARS
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn answer_label(claim_id: &str) -> String {
    format!("{claim_id}{ANSWER_SUFFIX} in the {ANSWERS_DIR} folder")
}

impl Files {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    pub(super) fn folder(&self) -> &Path {
        &self.dir
    }

    fn store(&self) -> PathBuf {
        self.dir.join(STORE_FILE)
    }

    pub(super) fn has_folder(&self) -> bool {
        !self.dir.as_os_str().is_empty()
    }

    pub(super) fn has_store(&self) -> bool {
        std::fs::symlink_metadata(self.store()).is_ok()
    }

    fn answers(&self) -> PathBuf {
        self.dir.join(ANSWERS_DIR)
    }

    fn answer(&self, claim_id: &str) -> PathBuf {
        self.answers().join(format!("{claim_id}{ANSWER_SUFFIX}"))
    }

    pub(super) fn lock(&self) -> Result<StoreLock, Fault> {
        create_private_dir(&self.dir)
            .map_err(|error| Fault::failed(LOCK_FILE, "creating the ledger folder", &error))?;
        let path = self.dir.join(LOCK_FILE);
        let deadline = Instant::now().checked_add(LOCK_WAIT);
        loop {
            if inspect(&path, LOCK_FILE)? == Found::Other {
                return Err(not_a_file(LOCK_FILE));
            }
            let file = open_private_read_write(&path)
                .map_err(|error| Fault::failed(LOCK_FILE, "opening the lock file", &error))?;
            wait_for_lock(&file, deadline)?;
            // `ownserp audit remove` can delete the file while this process waits for it.
            if path_names_file(&path, &file)
                .map_err(|error| Fault::failed(LOCK_FILE, "inspecting the lock file", &error))?
            {
                return Ok(StoreLock { file });
            }
        }
    }

    /// The store's text, or what makes the whole file unreadable.
    pub(super) fn read_store(&self) -> Result<Result<String, String>, Fault> {
        let path = self.store();
        match inspect(&path, STORE_FILE)? {
            Found::Nothing => return Ok(Ok(String::new())),
            Found::Other => return Ok(Err("it is not a regular file".to_owned())),
            Found::File => {}
        }
        let file = open_read_no_follow(&path)
            .map_err(|error| Fault::failed(STORE_FILE, "opening the file", &error))?;
        let bytes = read_capped(file, MAX_STORE_BYTES)
            .map_err(|error| Fault::failed(STORE_FILE, "reading the store", &error))?;
        Ok(bytes.map_or_else(
            || Err(format!("it passes the {MAX_STORE_BYTES} byte cap")),
            |bytes| Ok(String::from_utf8_lossy(&bytes).into_owned()),
        ))
    }

    pub(super) fn move_store_aside(&self, damage: &str) -> Result<(), Fault> {
        let stamp = unix_now();
        let mut aside = self
            .dir
            .join(format!("{DAMAGED_PREFIX}{stamp}{DAMAGED_SUFFIX}"));
        let mut counter = 1u32;
        while std::fs::symlink_metadata(&aside).is_ok() {
            aside = self
                .dir
                .join(format!("{DAMAGED_PREFIX}{stamp}-{counter}{DAMAGED_SUFFIX}"));
            counter = counter.saturating_add(1);
        }
        std::fs::rename(self.store(), &aside)
            .map_err(|error| Fault::failed(STORE_FILE, "moving the damaged file aside", &error))?;
        sync_dir(&self.dir);
        tracing::warn!(
            kept = %file_label(&aside),
            damage,
            "the run-once store was damaged, so it was moved aside and every key that could be read was kept; a repeat of a lost key pays again"
        );
        crate::work_states::note_moved_file(
            &self.dir,
            STORE_FILE,
            &file_label(&aside),
            "every runOnceKey that could be read is kept, and a repeat of a lost key pays again",
        );
        Ok(())
    }

    pub(super) fn write_store(&self, text: &str) -> Result<(), Fault> {
        write_atomic(&self.store(), STORE_FILE, text.as_bytes())
    }

    pub(super) fn read_answer(&self, claim_id: &str, cap: u64) -> Result<Vec<u8>, Fault> {
        let label = answer_label(claim_id);
        let Some(file) = open_regular(&self.answer(claim_id), &label)? else {
            return Err(Fault::answer_lost(label, "the file is missing"));
        };
        read_capped(file, cap)
            .map_err(|error| Fault::failed(label.clone(), "reading a stored answer", &error))?
            .ok_or_else(|| Fault::answer_lost(label, "it is larger than the store recorded"))
    }

    pub(super) fn write_answer(&self, claim_id: &str, bytes: &[u8]) -> Result<(), Fault> {
        let label = answer_label(claim_id);
        create_private_dir(&self.answers())
            .map_err(|error| Fault::failed(label.clone(), "creating the answers folder", &error))?;
        write_atomic(&self.answer(claim_id), &label, bytes)
    }

    pub(super) fn sweep_answers(&self, kept: &HashSet<&str>) {
        let folder = self.answers();
        let Ok(listing) = std::fs::read_dir(&folder) else {
            return;
        };
        for found in listing.flatten() {
            let name = found.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let claim_id = name
                .strip_suffix(TEMP_SUFFIX)
                .unwrap_or(name)
                .strip_suffix(ANSWER_SUFFIX);
            let is_orphan = claim_id.is_some_and(|id| is_claim_id(id) && !kept.contains(id));
            if is_orphan && let Err(error) = std::fs::remove_file(found.path()) {
                tracing::warn!(%error, file = name, "could not remove an unused run-once answer");
            }
        }
    }
}

fn wait_for_lock(file: &File, deadline: Option<Instant>) -> Result<(), Fault> {
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(Fault::failed(LOCK_FILE, "locking the lock file", &error));
            }
        }
        if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
            return Err(Fault::Busy);
        }
        std::thread::sleep(LOCK_WAIT_STEP);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Nothing,
    File,
    Other,
}

fn not_a_file(label: &str) -> Fault {
    Fault::Failed {
        file: label.to_owned(),
        context: "inspecting the file",
        detail: "it is not a regular file".to_owned(),
    }
}

fn inspect(path: &Path, label: &str) -> Result<Found, Fault> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.is_file() => Ok(Found::File),
        Ok(_) => Ok(Found::Other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Found::Nothing),
        Err(error) => Err(Fault::failed(label, "inspecting the file", &error)),
    }
}

fn open_regular(path: &Path, label: &str) -> Result<Option<File>, Fault> {
    match inspect(path, label)? {
        Found::Nothing => return Ok(None),
        Found::Other => return Err(Fault::answer_lost(label, "it is not a regular file")),
        Found::File => {}
    }
    match open_read_no_follow(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Fault::failed(label, "opening the file", &error)),
    }
}

fn write_atomic(path: &Path, label: &str, bytes: &[u8]) -> Result<(), Fault> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(TEMP_SUFFIX);
    let temporary = PathBuf::from(temporary);
    let mut file = create_private_file(&temporary)
        .map_err(|error| Fault::failed(label, "creating its temporary copy", &error))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| Fault::failed(label, "writing its temporary copy", &error))?;
    drop(file);
    std::fs::rename(&temporary, path)
        .map_err(|error| Fault::failed(label, "replacing the file", &error))?;
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{STORE_FILE, TEMP_SUFFIX};

    #[cfg(unix)]
    #[test]
    fn a_lock_file_removed_while_a_process_waits_for_it_is_opened_again() {
        let scratch = crate::scratch_dir::ScratchDir::new("run-once-lock-removed");
        let files = super::Files::new(scratch.path());
        let first = files.lock().expect("the first lock");
        let waiter = {
            let files = super::Files::new(scratch.path());
            std::thread::spawn(move || files.lock().map(|_lock| ()))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        let path = scratch.join(super::LOCK_FILE);
        std::fs::remove_file(&path).expect("audit remove");
        drop(first);
        waiter.join().expect("join").expect("the waiter locks");
        assert!(path.exists(), "it holds the file the path names");
    }

    #[test]
    fn the_ledger_lists_the_store_temp_file_this_module_writes() {
        assert_eq!(
            crate::ledger::RUN_ONCE_TEMP_FILE,
            format!("{STORE_FILE}{TEMP_SUFFIX}")
        );
    }
}
