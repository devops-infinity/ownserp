use std::collections::HashSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::{DIGEST_BYTES, StoredToken, TokenStore, valid_id};
use crate::config::{read_private_text_retrying, valid_token_name};
use crate::error::{Error, Result};
use crate::ledger::{no_follow, sync_dir};
use crate::utc::{parse_rfc3339, rfc3339};

const STORE_VERSION: u32 = 1;
pub(super) const MAX_STORE_BYTES: u64 = 1024 * 1024;
pub(super) const REPAIR_READ_CAP: u64 = 4 * MAX_STORE_BYTES;

#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    read: u64,
    write: u64,
}

pub(super) const ADDING: Limits = Limits {
    read: MAX_STORE_BYTES,
    write: MAX_STORE_BYTES,
};
pub(super) const REVOKING: Limits = Limits {
    read: REPAIR_READ_CAP,
    write: MAX_STORE_BYTES,
};
pub(super) const REMOVING: Limits = Limits {
    read: REPAIR_READ_CAP,
    write: u64::MAX,
};
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_STEP: Duration = Duration::from_millis(10);
const STALE_TEMPORARY: Duration = Duration::from_secs(60);

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStore {
    version: u32,
    tokens: Vec<RawToken>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawToken {
    id: String,
    name: String,
    hash: String,
    created_at: String,
    expires_at: Option<String>,
    revoked_at: Option<String>,
}

fn refused(path: &Path, reason: impl std::fmt::Display) -> Error {
    Error::Config(format!("token store {} {reason}", path.display()))
}

pub(super) fn read_store(path: &Path) -> Result<TokenStore> {
    read_store_capped(path, MAX_STORE_BYTES).map(|(store, _)| store)
}

fn read_store_capped(path: &Path, cap: u64) -> Result<(TokenStore, u64)> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((TokenStore::default(), 0));
        }
        Err(error) => {
            return Err(refused(path, format!("cannot be read: {}", error.kind())));
        }
    }
    if let Some(reason) = folder_problem(path) {
        return Err(refused(path, reason));
    }
    let label = format!("token store {}", path.display());
    let raw = read_private_text_retrying(path, &label, cap)
        .map_err(|error| oversized_remedy(error, cap))?;
    let length = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    parse_store(path, &raw).map(|store| (store, length))
}

fn oversized_remedy(error: Error, cap: u64) -> Error {
    match error {
        Error::Config(message) if message.ends_with(&format!("is larger than {cap} bytes")) => {
            Error::Config(format!(
                "{message}; ownserp token remove <id> --yes reads a store up to {REPAIR_READ_CAP} bytes, so remove the tokens nobody uses"
            ))
        }
        other => other,
    }
}

fn parse_store(path: &Path, raw: &str) -> Result<TokenStore> {
    let parsed: RawStore = serde_json::from_str(raw).map_err(|error| {
        refused(
            path,
            format!(
                "is not valid token store JSON ({error}); restore it from a backup or remove it and create the tokens again"
            ),
        )
    })?;
    if parsed.version != STORE_VERSION {
        return Err(refused(
            path,
            format!(
                "is version {}, and this binary reads version {STORE_VERSION}; upgrade ownserp or restore the file",
                parsed.version
            ),
        ));
    }
    let mut tokens: Vec<StoredToken> = Vec::with_capacity(parsed.tokens.len());
    let mut ids: HashSet<String> = HashSet::with_capacity(parsed.tokens.len());
    let mut names: HashSet<Arc<str>> = HashSet::with_capacity(parsed.tokens.len());
    for (index, raw_token) in parsed.tokens.into_iter().enumerate() {
        let token = token_from_raw(raw_token)
            .map_err(|reason| refused(path, format!("entry {} {reason}", index + 1)))?;
        if !ids.insert(token.id.clone()) {
            return Err(refused(path, format!("holds the id {} twice", token.id)));
        }
        if !names.insert(Arc::clone(&token.name)) {
            return Err(refused(
                path,
                format!("holds the name {} twice", token.name),
            ));
        }
        tokens.push(token);
    }
    Ok(TokenStore { tokens })
}

fn token_from_raw(raw: RawToken) -> std::result::Result<StoredToken, String> {
    if !valid_id(&raw.id) {
        return Err("has an id that is not 8 lowercase hex characters".to_owned());
    }
    if !valid_token_name(&raw.name) {
        return Err("has a name that is not 1 to 32 characters of a-z, 0-9, _ and -".to_owned());
    }
    if valid_id(&raw.name) {
        return Err(
            "has a name with the shape of a token id, 8 characters of 0-9 and a-f; rename it in the file"
                .to_owned(),
        );
    }
    let mut hash = [0_u8; DIGEST_BYTES];
    let hash_ok = raw.hash.len() == DIGEST_BYTES * 2
        && raw.hash.bytes().all(|byte| !byte.is_ascii_uppercase())
        && hex::decode_to_slice(&raw.hash, &mut hash).is_ok();
    if !hash_ok {
        return Err("has a hash that is not 64 lowercase hex characters".to_owned());
    }
    let stamp = |field: &str, value: &str| {
        parse_rfc3339(value).ok_or_else(|| {
            format!("has a {field} that is not a UTC time such as 2026-01-31T12:00:00Z")
        })
    };
    let created_at = stamp("createdAt", &raw.created_at)?;
    let expires_at = raw
        .expires_at
        .as_deref()
        .map(|value| stamp("expiresAt", value))
        .transpose()?;
    let revoked_at = raw
        .revoked_at
        .as_deref()
        .map(|value| stamp("revokedAt", value))
        .transpose()?;
    Ok(StoredToken {
        id: raw.id,
        name: Arc::from(raw.name),
        hash,
        created_at,
        expires_at,
        revoked_at,
    })
}

fn raw_from_token(token: &StoredToken) -> RawToken {
    RawToken {
        id: token.id.clone(),
        name: token.name.to_string(),
        hash: hex::encode(token.hash),
        created_at: rfc3339(token.created_at),
        expires_at: token.expires_at.map(rfc3339),
        revoked_at: token.revoked_at.map(rfc3339),
    }
}

#[cfg(unix)]
fn folder_problem(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let folder = parent_of(path);
    let metadata = std::fs::metadata(folder).ok()?;
    let owner = metadata.uid();
    if owner != crate::config::effective_uid() && owner != 0 {
        return Some(format!(
            "sits in {}, which a user other than the one that runs ownserp or root owns; keep the store in a folder of the user that runs ownserp",
            folder.display()
        ));
    }
    (metadata.mode() & 0o022 != 0).then(|| {
        format!(
            "sits in {}, which the group or other users can write; run chmod 700 on that folder",
            folder.display()
        )
    })
}

#[cfg(not(unix))]
fn folder_problem(_path: &Path) -> Option<String> {
    None
}

fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

pub(super) fn update<T>(
    path: &Path,
    limits: Limits,
    change: impl FnOnce(&mut Vec<StoredToken>) -> Result<(T, bool)>,
) -> Result<T> {
    let folder = parent_of(path);
    prepare_folder(path, folder)?;
    if let Some(reason) = folder_problem(path) {
        return Err(refused(path, reason));
    }
    let _lock = StoreLock::acquire(path)?;
    remove_stale_temporaries(path, folder);
    let (mut store, old_length) = read_store_capped(path, limits.read)?;
    let (outcome, changed) = change(&mut store.tokens)?;
    if changed {
        write_store(path, folder, &store, old_length.max(limits.write))?;
    }
    Ok(outcome)
}

fn remove_stale_temporaries(path: &Path, folder: &Path) {
    let prefix = format!(".{}.", file_name(path));
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(std::result::Result::ok) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(&prefix) || !name.ends_with(".tmp") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .filter(std::fs::Metadata::is_file)
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_TEMPORARY);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn prepare_folder(path: &Path, folder: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(folder)
        .map_err(|error| refused(path, format!("cannot get its folder: {}", error.kind())))
}

struct StoreLock {
    file: File,
}

impl StoreLock {
    fn acquire(path: &Path) -> Result<Self> {
        let lock_path = path.with_file_name(format!("{}.lock", file_name(path)));
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        no_follow(&mut options);
        let file = options.open(&lock_path).map_err(|error| {
            refused(path, format!("cannot open its lock file: {}", error.kind()))
        })?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(LOCK_STEP);
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(refused(
                        path,
                        "is locked by another ownserp token command; wait for it to finish and run the command again",
                    ));
                }
                Err(TryLockError::Error(error)) => {
                    return Err(refused(path, format!("cannot be locked: {}", error.kind())));
                }
            }
        }
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || super::TOKEN_STORE_FILE.to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn write_store(path: &Path, folder: &Path, store: &TokenStore, allowed: u64) -> Result<()> {
    let raw = RawStore {
        version: STORE_VERSION,
        tokens: store.tokens.iter().map(raw_from_token).collect(),
    };
    let mut bytes = serde_json::to_vec_pretty(&raw)
        .map_err(|error| refused(path, format!("cannot be encoded: {error}")))?;
    bytes.push(b'\n');
    let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if length > allowed {
        return Err(refused(
            path,
            format!(
                "would grow to {length} bytes, past the {MAX_STORE_BYTES} bytes a server reads, so nothing was written; remove the tokens nobody uses with ownserp token remove <id> --yes and try again"
            ),
        ));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temporary = folder.join(format!(
        ".{}.{}.{stamp}.tmp",
        file_name(path),
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(&mut options);
    let written = options
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(refused(
            path,
            format!("cannot be written: {}", error.kind()),
        ));
    }
    sync_dir(folder);
    Ok(())
}

#[cfg(test)]
pub(super) fn parse_for_test(path: &Path, raw: &str) -> Result<TokenStore> {
    parse_store(path, raw)
}

#[cfg(test)]
pub(super) fn write_for_test(path: &Path, store: &TokenStore, allowed: u64) -> Result<()> {
    write_store(path, parent_of(path), store, allowed)
}
