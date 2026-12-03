use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use super::TokenStore;
use crate::error::{Error, Result};
use crate::server::lock;

const RECHECK_EVERY: Duration = Duration::from_secs(1);
const WARN_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    modified: Option<SystemTime>,
    length: u64,
}

#[derive(Debug)]
struct LiveState {
    store: Arc<TokenStore>,
    stamp: Option<FileStamp>,
    checked_at: Option<Instant>,
    warned_at: Option<Instant>,
}

#[derive(Debug)]
pub(crate) struct LiveTokens {
    path: PathBuf,
    static_names: Vec<String>,
    state: Mutex<LiveState>,
}

impl LiveTokens {
    pub(crate) fn new(path: &Path, static_names: Vec<String>) -> Self {
        Self {
            path: path.to_path_buf(),
            static_names,
            state: Mutex::new(LiveState {
                store: Arc::new(TokenStore::default()),
                stamp: None,
                checked_at: None,
                warned_at: None,
            }),
        }
    }

    pub(crate) fn current(&self, now: Instant) -> Arc<TokenStore> {
        let mut state = lock(&self.state);
        let due = state
            .checked_at
            .is_none_or(|last| now.saturating_duration_since(last) >= RECHECK_EVERY);
        if !due {
            return Arc::clone(&state.store);
        }
        state.checked_at = Some(now);
        let stamp = stamp_of(&self.path);
        if stamp == state.stamp {
            return Arc::clone(&state.store);
        }
        match checked_load(&self.path, &self.static_names) {
            Ok(store) => {
                state.store = Arc::new(store);
                state.stamp = stamp;
                tracing::info!(
                    path = %self.path.display(),
                    tokens = state.store.tokens().len(),
                    "reloaded the token store"
                );
            }
            Err(error) => {
                let warn = state
                    .warned_at
                    .is_none_or(|last| now.saturating_duration_since(last) >= WARN_EVERY);
                if warn {
                    state.warned_at = Some(now);
                    tracing::warn!(
                        %error,
                        "the token store changed and could not be reloaded; the last good copy stays in use, and this warning repeats at most once a minute"
                    );
                }
            }
        }
        Arc::clone(&state.store)
    }
}

fn checked_load(path: &Path, static_names: &[String]) -> Result<TokenStore> {
    let store = TokenStore::load(path)?;
    if let Some(name) = store.name_clash(static_names.iter().map(String::as_str)) {
        return Err(Error::Config(name_clash_message(path, &name)));
    }
    Ok(store)
}

pub(crate) fn name_clash_message(path: &Path, name: &str) -> String {
    format!(
        "the token name {name} is used both by the token store {} and by OWNSERP_BEARER_TOKENS or the bearer token file; rename the static token, or run ownserp token remove {name} --yes and create the store token again under another name",
        path.display()
    )
}

#[cfg(unix)]
fn stamp_of(path: &Path) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some(FileStamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        modified: metadata.modified().ok(),
        length: metadata.len(),
    })
}

#[cfg(not(unix))]
fn stamp_of(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some(FileStamp {
        device: 0,
        inode: 0,
        modified: metadata.modified().ok(),
        length: metadata.len(),
    })
}
