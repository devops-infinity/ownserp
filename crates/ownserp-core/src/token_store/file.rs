use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{DIGEST_BYTES, SkippedToken, StoredToken, TokenStore, valid_id, valid_token_name};
use crate::error::{Error, Result};
use crate::file_safety::{
    create_new_private_file, create_private_dir, open_private_read_write,
    read_private_text_retrying, sync_dir,
};
use crate::stale_files::{is_temporary_of, remove_stale_files, temporary_name};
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
    tokens: Vec<Value>,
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
            if cap < REPAIR_READ_CAP {
                Error::Config(format!(
                    "{message}; ownserp token remove <id> --yes reads a store up to {REPAIR_READ_CAP} bytes, so remove the tokens nobody uses"
                ))
            } else {
                Error::Config(format!(
                    "{message}, too large to edit; restore it from a backup, or move it aside and create the tokens again with ownserp token create <name>; static tokens keep working meanwhile"
                ))
            }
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
    let mut store = TokenStore::default();
    for (index, raw) in parsed.tokens.into_iter().enumerate() {
        let entry = serde_json::from_value::<RawToken>(raw.clone())
            .map_err(|_| "is not a token entry with the members ownserp writes".to_owned())
            .and_then(token_from_raw)
            .and_then(|token| unique_among(&mut store.tokens, token));
        match entry {
            Ok(token) => store.tokens.push(token),
            Err(reason) => store.skipped_tokens.push(SkippedToken {
                reason: format!(
                    "token store {} entry {} {reason}; that entry is skipped and lets nobody in",
                    path.display(),
                    index + 1
                ),
                raw,
            }),
        }
    }
    Ok(store)
}

fn unique_among(
    tokens: &mut [StoredToken],
    token: StoredToken,
) -> std::result::Result<StoredToken, String> {
    if let Some(first) = tokens.iter_mut().find(|known| known.id == token.id) {
        // Two entries of one token: a revocation or an earlier expiry in either one holds.
        first.revoked_at = first.revoked_at.or(token.revoked_at);
        first.expires_at = match (first.expires_at, token.expires_at) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        };
        return Err(format!("repeats the id {}", token.id));
    }
    if tokens.iter().any(|known| known.name == token.name) {
        return Err(format!("repeats the name {}", token.name));
    }
    Ok(token)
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
    let is_hash_valid = raw.hash.len() == DIGEST_BYTES * 2
        && raw.hash.bytes().all(|byte| !byte.is_ascii_uppercase())
        && hex::decode_to_slice(&raw.hash, &mut hash).is_ok();
    if !is_hash_valid {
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

pub(super) fn encoded(token: &StoredToken) -> serde_json::Result<Value> {
    serde_json::to_value(raw_from_token(token))
}

#[cfg(unix)]
fn folder_problem(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let folder = parent_of(path);
    let metadata = std::fs::metadata(folder).ok()?;
    let owner = metadata.uid();
    if owner != crate::file_safety::effective_uid() && owner != 0 {
        return Some(format!(
            "sits in {}, which a user other than the one that runs ownserp or root owns; keep the store in a folder of the user that runs ownserp",
            folder.display()
        ));
    }
    (!crate::file_safety::close_folder_to_others(folder, &metadata)).then(|| {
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

pub(super) fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

pub(super) fn update<T>(
    path: &Path,
    limits: Limits,
    change: impl FnOnce(&mut TokenStore) -> Result<(T, bool)>,
) -> Result<T> {
    let folder = parent_of(path);
    prepare_folder(path, folder)?;
    if let Some(reason) = folder_problem(path) {
        return Err(refused(path, reason));
    }
    let _lock = StoreLock::acquire(path)?;
    let base = file_name(path);
    remove_stale_files(folder, SystemTime::now(), STALE_TEMPORARY, |name| {
        is_temporary_of(name, &base)
    });
    let (mut store, old_length) = read_store_capped(path, limits.read)?;
    let (outcome, changed) = change(&mut store)?;
    if changed {
        write_store(path, folder, &store, old_length.max(limits.write))?;
    }
    Ok(outcome)
}

fn prepare_folder(path: &Path, folder: &Path) -> Result<()> {
    create_private_dir(folder)
        .map_err(|error| refused(path, format!("cannot get its folder: {}", error.kind())))
}

struct StoreLock {
    file: File,
}

impl StoreLock {
    fn acquire(path: &Path) -> Result<Self> {
        let lock_path = path.with_file_name(format!("{}.lock", file_name(path)));
        let file = open_private_read_write(&lock_path).map_err(|error| {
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
        tokens: store
            .tokens
            .iter()
            .map(encoded)
            .chain(
                store
                    .skipped_tokens
                    .iter()
                    .map(|entry| Ok(entry.raw.clone())),
            )
            .collect::<serde_json::Result<_>>()
            .map_err(|error| refused(path, format!("cannot be encoded: {error}")))?,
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
    let temporary = folder.join(temporary_name(&file_name(path), stamp));
    let written = create_new_private_file(&temporary)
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
