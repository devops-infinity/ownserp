use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::TokenStore;
#[cfg(unix)]
use super::file::parent_of;
use crate::error::{Error, Result};
use crate::file_stamp::{FileStamp, stamp_of};
use crate::sync::lock;
use crate::utc::unix_now;

const RECHECK_EVERY: Duration = Duration::from_secs(1);
const WARN_EVERY: Duration = Duration::from_secs(60);
const FAIL_CLOSED_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct LiveState {
    store: Arc<TokenStore>,
    stamp: Option<FileStamp>,
    checked_at: Option<Instant>,
    confirmed_at: Option<Instant>,
    failing_since: Option<Instant>,
    is_failing_closed: bool,
    warned_at: Option<Instant>,
    empty_warned_at: Option<Instant>,
    usable_store_tokens: usize,
}

impl LiveState {
    fn view(&self, now: Instant) -> StoreView {
        StoreView {
            store: Arc::clone(&self.store),
            should_refuse_store_tokens: self.is_failing_closed,
            usable_store_tokens: self.usable_store_tokens,
            is_reload_failing: self.failing_since.is_some(),
            last_good_age: self
                .confirmed_at
                .map(|confirmed| now.saturating_duration_since(confirmed)),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoreView {
    pub(crate) store: Arc<TokenStore>,
    pub(crate) should_refuse_store_tokens: bool,
    pub(crate) usable_store_tokens: usize,
    pub(crate) is_reload_failing: bool,
    pub(crate) last_good_age: Option<Duration>,
}

#[derive(Debug)]
pub(crate) struct LiveTokens {
    path: PathBuf,
    static_names: Vec<String>,
    state: Mutex<LiveState>,
}

impl LiveTokens {
    pub(crate) fn new(path: &Path, static_names: Vec<String>) -> Self {
        let live = Self {
            path: path.to_path_buf(),
            static_names,
            state: Mutex::new(LiveState::default()),
        };
        let now = Instant::now();
        let loaded = store_stamp(&live.path).and_then(|stamp| {
            checked_load(&live.path, &live.static_names).map(|store| (store, stamp))
        });
        {
            let mut state = lock(&live.state);
            match loaded {
                Ok((store, stamp)) => {
                    state.store = Arc::new(store);
                    state.stamp = stamp;
                    state.confirmed_at = Some(now);
                }
                Err(error) => live.note_failure(&mut state, &error, now),
            }
            state.usable_store_tokens = usable_in(&state);
        }
        live
    }

    pub(crate) fn cached(&self, now: Instant) -> Option<StoreView> {
        let state = lock(&self.state);
        let due = state
            .checked_at
            .is_none_or(|last| now.saturating_duration_since(last) >= RECHECK_EVERY);
        (!due).then(|| state.view(now))
    }

    pub(crate) fn last_known(&self, now: Instant) -> StoreView {
        lock(&self.state).view(now)
    }

    pub(crate) fn current(&self, now: Instant) -> StoreView {
        let (known_stamp, failing) = {
            let mut state = lock(&self.state);
            let due = state
                .checked_at
                .is_none_or(|last| now.saturating_duration_since(last) >= RECHECK_EVERY);
            if !due {
                return state.view(now);
            }
            state.checked_at = Some(now);
            (state.stamp.clone(), state.failing_since.is_some())
        };
        let loaded = match store_stamp(&self.path) {
            Ok(stamp) if !failing && stamp == known_stamp => None,
            Ok(stamp) => {
                Some(checked_load(&self.path, &self.static_names).map(|store| (store, stamp)))
            }
            Err(error) => Some(Err(error)),
        };
        let mut state = lock(&self.state);
        match loaded {
            None => state.confirmed_at = Some(now),
            Some(Ok((store, stamp))) => self.accept(&mut state, store, stamp, now),
            Some(Err(error)) => self.note_failure(&mut state, &error, now),
        }
        self.recount(&mut state, now);
        state.view(now)
    }

    fn recount(&self, state: &mut LiveState, now: Instant) {
        state.usable_store_tokens = usable_in(state);
        let usable = self
            .static_names
            .len()
            .saturating_add(state.usable_store_tokens);
        if usable == 0 && admit(&mut state.empty_warned_at, now) {
            tracing::warn!(
                path = %self.path.display(),
                "no usable bearer token is left: the token store has no active token, or its tokens are refused while it does not read, and no static token is set, so the server refuses every request until ownserp token create <name> adds one; this warning repeats at most once a minute"
            );
        }
    }

    fn accept(
        &self,
        state: &mut LiveState,
        store: TokenStore,
        stamp: Option<FileStamp>,
        now: Instant,
    ) {
        if state.is_failing_closed {
            tracing::info!(
                path = %self.path.display(),
                "the token store reads again; store tokens are accepted again"
            );
        }
        let is_emptied = !state.store.is_empty() && store.is_empty();
        state.store = Arc::new(store);
        state.stamp = stamp;
        state.confirmed_at = Some(now);
        state.failing_since = None;
        state.is_failing_closed = false;
        tracing::info!(
            path = %self.path.display(),
            tokens = state.store.tokens().len(),
            "reloaded the token store"
        );
        if is_emptied && admit(&mut state.empty_warned_at, now) {
            self.warn_emptied();
        }
    }

    fn warn_emptied(&self) {
        if self.static_names.is_empty() {
            tracing::warn!(
                path = %self.path.display(),
                "the token store is now empty and no static token is set, so the server refuses every request until ownserp token create <name> adds one; this warning repeats at most once a minute"
            );
        } else {
            tracing::warn!(
                path = %self.path.display(),
                "the token store is now empty, so only a static token is accepted until ownserp token create <name> adds one; this warning repeats at most once a minute"
            );
        }
    }

    fn note_failure(&self, state: &mut LiveState, error: &Error, now: Instant) {
        let since = *state.failing_since.get_or_insert(now);
        if admit(&mut state.warned_at, now) {
            tracing::warn!(
                %error,
                "the token store could not be reloaded; the last good copy stays in use for up to 60 seconds, then store tokens are refused until the store reads again; this warning repeats at most once a minute"
            );
        }
        if !state.is_failing_closed && now.saturating_duration_since(since) > FAIL_CLOSED_AFTER {
            state.is_failing_closed = true;
            tracing::warn!(
                path = %self.path.display(),
                "the token store has not read for over 60 seconds; store tokens are refused until it reads again, and static tokens still work"
            );
        }
    }
}

fn usable_in(state: &LiveState) -> usize {
    if state.is_failing_closed {
        0
    } else {
        state.store.usable(unix_now())
    }
}

fn admit(last: &mut Option<Instant>, now: Instant) -> bool {
    let open = last.is_none_or(|last_at| now.saturating_duration_since(last_at) >= WARN_EVERY);
    if open {
        *last = Some(now);
    }
    open
}

fn checked_load(path: &Path, static_names: &[String]) -> Result<TokenStore> {
    let mut store = TokenStore::load(path)?;
    store.skip_static_names(path, static_names);
    let skip_reasons: Vec<&str> = store.skipped().collect();
    if !skip_reasons.is_empty() {
        tracing::warn!("{}", skip_reasons.join("; "));
    }
    Ok(store)
}

pub(super) fn name_clash_message(path: &Path, name: &str) -> String {
    format!(
        "the token name {name} is used both by the token store {} and by OWNSERP_BEARER_TOKENS or the bearer token file, so the static token works and the store token is skipped; rename the static token, or run ownserp token remove {name} --yes and create the store token again under another name",
        path.display()
    )
}

fn store_stamp(path: &Path) -> Result<Option<FileStamp>> {
    let stamp = stamp_of(path).map_err(|error| {
        Error::Config(format!(
            "token store {} cannot be read: {}",
            path.display(),
            error.kind()
        ))
    })?;
    #[cfg(unix)]
    let stamp = stamp.map(|stamp| stamp.with_folder_access(parent_of(path)));
    Ok(stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn the_cached_view_answers_only_between_rechecks_and_never_touches_the_file() {
        let scratch = ScratchDir::new("live-cached");
        let path = scratch.join("tokens.json");
        super::super::create_token(&path, "ci", None, 1_800_000_000, &[]).expect("create");
        let live = LiveTokens::new(&path, Vec::new());
        let start = Instant::now();
        assert!(live.cached(start).is_none(), "the first check is due");
        assert_eq!(live.current(start).store.tokens().len(), 1);
        std::fs::write(&path, "{broken").expect("damage");
        let cached = live
            .cached(start + Duration::from_millis(500))
            .expect("inside the recheck interval");
        assert!(!cached.is_reload_failing);
        assert!(live.cached(start + RECHECK_EVERY).is_none());
        let known = live.last_known(start + RECHECK_EVERY);
        assert!(
            !known.is_reload_failing,
            "the last known view reads no file"
        );
        assert!(live.current(start + RECHECK_EVERY).is_reload_failing);
    }
}
