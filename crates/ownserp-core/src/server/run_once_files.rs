use std::collections::HashSet;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{Error, code};
use crate::file_safety::{
    create_private_dir, create_private_file, open_private_read_write, open_read_no_follow, sync_dir,
};
use crate::fs_read::read_capped;

pub(super) use crate::ledger::{
    RUN_ONCE_DIR as ANSWERS_DIR, RUN_ONCE_LOCK_FILE as LOCK_FILE, RUN_ONCE_STORE_FILE as STORE_FILE,
};
const ANSWER_SUFFIX: &str = ".json";
const TEMP_SUFFIX: &str = ".tmp";
const CLAIM_ID_CHARS: usize = 32;
const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_WAIT_STEP: Duration = Duration::from_millis(10);
const LOCK_RETRY_SECS: u64 = 1;
const DAMAGED_REMEDY: &str = "The run-once store in the ledger folder is damaged, so this keyed call was neither replayed nor sent, and nothing was billed. A caller cannot fix this: tell the operator. The operator deletes run-once.jsonl and the run-once folder in the ledger folder; every ownserp process on that ledger reads the store again on its next keyed call, and the stored answers are forgotten, so a repeat of an answered key pays again.";
pub(super) const NEWER_REMEDY: &str = "A newer ownserp build wrote the run-once store run-once.jsonl in the ledger folder, so this build neither replayed nor sent this keyed call, and nothing was billed. A caller cannot fix this: tell the operator, who runs the newest ownserp build on every process that uses this ledger folder. Keep run-once.jsonl and the run-once folder as they are, because they hold the newer build's stored answers.";
const FAILED_REMEDY: &str = "The run-once store run-once.jsonl in the ledger folder could not be read or written, so this keyed call was neither replayed nor sent, and nothing was billed. A caller cannot fix this: tell the operator, who checks the ledger folder's permissions, owner, and free space.";
const BUSY_REMEDY: &str = "Another ownserp process or call held run-once.lock in the ledger folder for the whole wait, so nothing was sent or billed. Wait the seconds in retryAfterSecs and send the same call with the same runOnceKey.";

#[derive(Debug)]
pub(super) enum Fault {
    Damaged {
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
    pub(super) fn damaged(file: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::Damaged {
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
            Self::Damaged { file, detail } => Error::Refused {
                code: code::LEDGER_FAULT,
                message: format!(
                    "the run-once store file {file} is damaged ({detail}), so this keyed call was neither replayed nor sent"
                ),
                remedy: DAMAGED_REMEDY,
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

    fn store(&self) -> PathBuf {
        self.dir.join(STORE_FILE)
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
        inspect(&path, LOCK_FILE)?;
        let file = open_private_read_write(&path)
            .map_err(|error| Fault::failed(LOCK_FILE, "opening the lock file", &error))?;
        let deadline = Instant::now().checked_add(LOCK_WAIT);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(StoreLock { file }),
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

    pub(super) fn read_store(&self) -> Result<Option<String>, Fault> {
        let path = self.store();
        let Some(file) = open_regular(&path, STORE_FILE)? else {
            return Ok(None);
        };
        let bytes = read_capped(file, MAX_STORE_BYTES)
            .map_err(|error| Fault::failed(STORE_FILE, "reading the store", &error))?
            .ok_or_else(|| {
                Fault::damaged(
                    STORE_FILE,
                    format!("it passes the {MAX_STORE_BYTES} byte cap"),
                )
            })?;
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| Fault::damaged(STORE_FILE, "it is not UTF-8 text"))
    }

    pub(super) fn write_store(&self, text: &str) -> Result<(), Fault> {
        write_atomic(&self.store(), STORE_FILE, text.as_bytes())
    }

    pub(super) fn read_answer(&self, claim_id: &str, cap: u64) -> Result<Vec<u8>, Fault> {
        let label = answer_label(claim_id);
        let Some(file) = open_regular(&self.answer(claim_id), &label)? else {
            return Err(Fault::damaged(label, "the stored answer is missing"));
        };
        read_capped(file, cap)
            .map_err(|error| Fault::failed(label.clone(), "reading a stored answer", &error))?
            .ok_or_else(|| Fault::damaged(label, "it is larger than the store recorded"))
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

fn inspect(path: &Path, label: &str) -> Result<bool, Fault> {
    match std::fs::symlink_metadata(path) {
        Ok(found) if found.file_type().is_symlink() || !found.is_file() => {
            Err(Fault::damaged(label, "it is not a regular file"))
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Fault::failed(label, "inspecting the file", &error)),
    }
}

fn open_regular(path: &Path, label: &str) -> Result<Option<File>, Fault> {
    if !inspect(path, label)? {
        return Ok(None);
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

    #[test]
    fn the_ledger_lists_the_store_temp_file_this_module_writes() {
        assert_eq!(
            crate::ledger::RUN_ONCE_TEMP_FILE,
            format!("{STORE_FILE}{TEMP_SUFFIX}")
        );
    }
}
