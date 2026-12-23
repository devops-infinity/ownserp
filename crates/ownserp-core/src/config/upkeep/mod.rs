mod edit;
pub(super) mod table;

use std::collections::BTreeMap;
use std::fs::{File, Metadata};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use self::edit::{Edited, OldDefault, Reading, Table};
use crate::file_safety::{
    create_new_private_file, create_private_dir, lock_within, open_private_read_write, sync_dir,
};
use crate::file_stamp::target_stamp_of;
use crate::fs_read::read_capped_text;
use crate::stale_files::{is_temporary_of, remove_stale_files, temporary_name};
use crate::update::is_newer;
use crate::utc::{SECONDS_PER_DAY, iso_day, parse_rfc3339, rfc3339};

const LOOKS_FILE: &str = "settings-upkeep.json";
const LOCK_FILE: &str = "settings-upkeep.lock";
const LOOKS_FORMAT: u64 = 1;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(2);
const STALE_TEMPORARY: Duration = Duration::from_secs(60);
const KEEP_OLD_FILE_DAYS: u64 = 30;
const MAX_NAMES_A_DAY: u32 = 100;

/// Which version looked at each settings file last.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Looks {
    v: u64,
    files: BTreeMap<String, Look>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Look {
    version: String,
    /// The SHA-256 of the file as that version left it.
    fingerprint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    old_files: Vec<OldFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OldFile {
    name: String,
    at: u64,
}

impl OldFile {
    const fn is_over(&self, now: u64) -> bool {
        now.saturating_sub(self.at) >= KEEP_OLD_FILE_DAYS.saturating_mul(SECONDS_PER_DAY)
    }
}

/// What the upkeep did to a file, for the one line that tells the user.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Update {
    pub(super) message: String,
    pub(super) effect: String,
}

/// The program that looks: its version, what it knows of earlier releases, and where it remembers.
#[derive(Debug, Clone, Copy)]
pub(super) struct Upkeep<'a> {
    pub(super) version: &'a str,
    pub(super) table: &'a Table,
    pub(super) state_dir: &'a Path,
}

impl Upkeep<'_> {
    /// Brings one settings file into the form of this version, once for each version, and leaves a file that it cannot
    /// read, replace, or judge exactly as it is.
    pub(super) fn bring_up_to_date(self, path: &Path, now: SystemTime) -> Option<Update> {
        let file = std::fs::canonicalize(path).ok()?;
        let key = file.to_string_lossy().into_owned();
        let seconds = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
        if !self.has_work(&self.looks()?, &key, seconds) {
            return None;
        }
        create_private_dir(self.state_dir).ok()?;
        let held = open_private_read_write(&self.state_dir.join(LOCK_FILE)).ok()?;
        lock_within(&held, LOCK_WAIT).ok()?;
        let mut looks = self.looks()?;
        if !self.has_work(&looks, &key, seconds) {
            return None;
        }
        let look = looks.files.remove(&key);
        let (fingerprint, update, mut old_files) = match &look {
            Some(look) if look.version == self.version => {
                (look.fingerprint.clone(), None, look.old_files.clone())
            }
            _ => {
                let done = self.look_at(&file, look.as_ref(), seconds)?;
                let mut old_files = look.map(|look| look.old_files).unwrap_or_default();
                old_files.extend(done.old_file);
                (done.fingerprint, done.update, old_files)
            }
        };
        old_files
            .retain(|old| !old.is_over(seconds) || is_still_there(&file.with_file_name(&old.name)));
        looks.files.retain(|known, _| Path::new(known).exists());
        looks.files.insert(
            key,
            Look {
                version: self.version.to_owned(),
                fingerprint,
                old_files,
            },
        );
        looks.v = LOOKS_FORMAT;
        if let Err(error) = self.remember(&looks) {
            tracing::debug!(%error, "the settings upkeep could not remember that it looked at a file");
        }
        update
    }

    /// The looks so far; None is a list that a newer version wrote.
    fn looks(self) -> Option<Looks> {
        let found: Value = std::fs::read(self.state_dir.join(LOOKS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // The format is read first, because a newer one may hold its files in another shape.
        let format = found.get("v").and_then(Value::as_u64);
        if format.is_some_and(|format| format > LOOKS_FORMAT) {
            return None;
        }
        Some(serde_json::from_value(found).unwrap_or_default())
    }

    fn has_work(self, looks: &Looks, key: &str, now: u64) -> bool {
        looks.files.get(key).is_none_or(|look| {
            !is_newer(&look.version, self.version)
                && (look.version != self.version
                    || look.old_files.iter().any(|old| old.is_over(now)))
        })
    }

    fn remember(self, looks: &Looks) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(looks)?;
        replace_file(&self.state_dir.join(LOOKS_FILE), &bytes, None, || true)
    }

    fn look_at(self, file: &Path, look: Option<&Look>, now: u64) -> Option<Done> {
        let handle = File::open(file).ok()?;
        let metadata = handle.metadata().ok()?;
        if !metadata.is_file() || !is_ours_to_write(&metadata) {
            return None;
        }
        let stamp = target_stamp_of(file).ok()?;
        let text = read_capped_text(handle, MAX_FILE_BYTES).ok()??;
        let before = fingerprint(&text);
        let changed_at = metadata
            .modified()
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or(now, |since| since.as_secs());
        let is_left_over = |old: &OldDefault| is_left_over(old, look, &before, changed_at);
        let edited = match edit::read(&text, self.table, is_left_over) {
            Reading::NotOurs => return None,
            Reading::Current => {
                return Some(Done {
                    fingerprint: before,
                    update: None,
                    old_file: None,
                });
            }
            Reading::Edited(edited) => edited,
        };
        let name = file.file_name()?.to_string_lossy().into_owned();
        let old_name = keep_old_file(file, &text, now)?;
        let is_unchanged = || target_stamp_of(file).is_ok_and(|found| found == stamp);
        if let Err(error) =
            replace_file(file, edited.text.as_bytes(), Some(&metadata), is_unchanged)
        {
            tracing::debug!(%error, file = %file.display(), "the settings file stays as it is");
            let _ = std::fs::remove_file(file.with_file_name(&old_name));
            return None;
        }
        Some(Done {
            fingerprint: fingerprint(&edited.text),
            update: Some(self.told(&name, &old_name, &edited)),
            old_file: Some(OldFile {
                name: old_name,
                at: now,
            }),
        })
    }

    fn told(self, name: &str, old_name: &str, edited: &Edited) -> Update {
        Update {
            message: format!(
                "ownserp {} brought {name} up to date: {}",
                self.version,
                edited.changes.join(", ")
            ),
            effect: format!(
                "{}. Every other line stays as it was, and the old file is kept beside it as {old_name} for {KEEP_OLD_FILE_DAYS} days",
                edited.reasons.join(". ")
            ),
        }
    }
}

struct Done {
    fingerprint: String,
    update: Option<Update>,
    old_file: Option<OldFile>,
}

/// Whether the file holds an old default because the release of that time wrote or needed it, and not by choice.
fn is_left_over(old: &OldDefault, look: Option<&Look>, fingerprint: &str, changed_at: u64) -> bool {
    let is_older_than_the_change = parse_rfc3339(old.until.at).is_some_and(|at| changed_at < at);
    match look {
        None => is_older_than_the_change,
        Some(look) if is_newer(old.until.version, &look.version) => true,
        // An edit after the last look is a choice; without one, only the table of this version is new.
        Some(look) => look.fingerprint == fingerprint && is_older_than_the_change,
    }
}

/// Removes an old file whose time is over, and says whether it could not.
fn is_still_there(old_file: &Path) -> bool {
    std::fs::remove_file(old_file).is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound)
}

fn fingerprint(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[cfg(unix)]
fn is_ours_to_write(metadata: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == crate::file_safety::effective_uid() && !metadata.permissions().readonly()
}

#[cfg(not(unix))]
fn is_ours_to_write(metadata: &Metadata) -> bool {
    !metadata.permissions().readonly()
}

/// Writes the old text beside the file and returns its name, which carries the day.
fn keep_old_file(file: &Path, text: &str, now: u64) -> Option<String> {
    let stem = file.file_stem()?.to_string_lossy();
    let extension = file
        .extension()
        .map_or_else(String::new, |found| format!(".{}", found.to_string_lossy()));
    let day = iso_day(&rfc3339(now))?;
    for count in 1..=MAX_NAMES_A_DAY {
        let number = if count == 1 {
            String::new()
        } else {
            format!("-{count}")
        };
        let name = format!("{stem}.{day}{number}{extension}");
        let kept = file.with_file_name(&name);
        match create_new_private_file(&kept) {
            Ok(mut copy) => {
                let written = copy
                    .write_all(text.as_bytes())
                    .and_then(|()| copy.sync_all());
                if written.is_err() {
                    let _ = std::fs::remove_file(&kept);
                    return None;
                }
                return Some(name);
            }
            // A start that was killed after this step left the same copy.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&kept).is_ok_and(|bytes| bytes == text.as_bytes()) {
                    return Some(name);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

/// Replaces a file in one step, with the mode and the group of the old one.
fn replace_file(
    file: &Path,
    bytes: &[u8],
    like: Option<&Metadata>,
    is_unchanged: impl FnOnce() -> bool,
) -> std::io::Result<()> {
    let (Some(folder), Some(name)) = (file.parent(), file.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let base = name.to_string_lossy();
    let now = SystemTime::now();
    remove_stale_files(folder, now, STALE_TEMPORARY, |found| {
        is_temporary_of(found, &base)
    });
    let stamp = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temporary: PathBuf = folder.join(temporary_name(&base, stamp));
    let written = create_new_private_file(&temporary)
        .and_then(|mut fresh| {
            fresh.write_all(bytes)?;
            if let Some(like) = like {
                give_access_of(&fresh, like)?;
            }
            fresh.sync_all()
        })
        .and_then(|()| {
            if is_unchanged() {
                std::fs::rename(&temporary, file)
            } else {
                Err(std::io::ErrorKind::ResourceBusy.into())
            }
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
        return written;
    }
    sync_dir(folder);
    Ok(())
}

#[cfg(unix)]
fn give_access_of(fresh: &File, like: &Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, fchown};
    if fresh.metadata()?.gid() != like.gid() {
        fchown(fresh, None, Some(like.gid()))?;
    }
    fresh.set_permissions(like.permissions())
}

#[cfg(not(unix))]
fn give_access_of(_fresh: &File, _like: &Metadata) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests;
