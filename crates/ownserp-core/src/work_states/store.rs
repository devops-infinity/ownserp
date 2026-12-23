use std::collections::BTreeMap;
use std::fs::{File, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Entry, Report, States, WorkState, kinds};
use crate::error::file_label;
use crate::file_safety::{
    create_private_dir, create_private_file, open_private_read_write, open_read_no_follow,
    path_names_file,
};
use crate::fs_read::read_capped;
use crate::ledger::WORK_STATES_DIR;
use crate::sync::lock;
use crate::utc::{SECONDS_PER_DAY, unix_now};

const STATES_FILE: &str = "states.json";
const TEMP_FILE: &str = "states.json.tmp";
const PROCESS_ENDED: &str = "its ownserp process ended";
const LOCK_FILE: &str = "states.lock";
const LIVE_SUFFIX: &str = ".live";
const FORMAT: u64 = 1;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 256;
const KEEP_SECS: u64 = 7 * SECONDS_PER_DAY;
const KEEP_OPEN_SECS: u64 = 30 * SECONDS_PER_DAY;
const LOCK_WAIT: Duration = Duration::from_millis(500);
const LOCK_STEP: Duration = Duration::from_millis(5);
const RUN_ID_BYTES: usize = 8;

type Unsaved = BTreeMap<String, Option<Entry>>;

// A full disk also refuses this file, so a change waits here until the file takes it.
static UNSAVED: Mutex<BTreeMap<PathBuf, Unsaved>> = Mutex::new(BTreeMap::new());
static OF_THIS_PROCESS: Mutex<BTreeMap<PathBuf, States>> = Mutex::new(BTreeMap::new());
static LIVE_MARKS: Mutex<BTreeMap<PathBuf, LiveMark>> = Mutex::new(BTreeMap::new());

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatesFile {
    v: u64,
    states: States,
}

/// A file this process holds locked while it lives, so others can tell its running work from cut-off work.
#[derive(Debug)]
struct LiveMark {
    run: String,
    file: File,
}

enum Stored {
    States(States),
    Damaged(String),
    Newer,
}

fn folder(ledger_dir: &Path) -> PathBuf {
    ledger_dir.join(WORK_STATES_DIR)
}

fn read_stored(ledger_dir: &Path) -> std::io::Result<Stored> {
    let file = match open_read_no_follow(&folder(ledger_dir).join(STATES_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Stored::States(States::new()));
        }
        Err(error) => return Err(error),
    };
    let Some(bytes) = read_capped(file, MAX_FILE_BYTES)? else {
        return Ok(Stored::Damaged(format!(
            "it passes the {MAX_FILE_BYTES} byte cap"
        )));
    };
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(body) => body,
        Err(error) => return Ok(Stored::Damaged(format!("it is not JSON: {error}"))),
    };
    if body
        .get("v")
        .and_then(Value::as_u64)
        .is_some_and(|version| version > FORMAT)
    {
        return Ok(Stored::Newer);
    }
    Ok(serde_json::from_value::<StatesFile>(body).map_or_else(
        |error| Stored::Damaged(format!("it holds no work states: {error}")),
        |file| Stored::States(file.states),
    ))
}

fn with_unsaved(mut states: States, unsaved: Option<&Unsaved>) -> States {
    for (key, entry) in unsaved.into_iter().flatten() {
        match entry {
            Some(entry) => states.insert(key.clone(), entry.clone()),
            None => states.remove(key),
        };
    }
    states
}

fn is_unknown(ledger_dir: &Path) -> bool {
    ledger_dir.as_os_str().is_empty()
}

/// Every known state, with the work of a process that is gone shown as cut off.
pub(super) fn current(ledger_dir: &Path) -> States {
    let mut states = part(ledger_dir, false);
    states.extend(part(ledger_dir, true));
    states
}

/// The states of this process alone, or the ones that every process on the ledger folder shares.
pub(super) fn part(ledger_dir: &Path, is_of_this_process: bool) -> States {
    if is_of_this_process || is_unknown(ledger_dir) {
        return lock(&OF_THIS_PROCESS)
            .get(ledger_dir)
            .cloned()
            .unwrap_or_default();
    }
    let stored = match read_stored(ledger_dir) {
        Ok(Stored::States(states)) => states,
        _ => States::new(),
    };
    let mut states = with_unsaved(stored, lock(&UNSAVED).get(ledger_dir));
    mark_cut_off(ledger_dir, &mut states);
    states
}

pub(super) fn has_cut_off_work(ledger_dir: &Path) -> bool {
    if is_unknown(ledger_dir) {
        return false;
    }
    match read_stored(ledger_dir) {
        Ok(Stored::States(mut states)) => !mark_cut_off(ledger_dir, &mut states).is_empty(),
        _ => false,
    }
}

fn mark_cut_off(ledger_dir: &Path, states: &mut States) -> Vec<String> {
    let mut cut_off = Vec::new();
    for (key, entry) in states.iter_mut() {
        let is_gone = entry
            .run
            .as_deref()
            .is_some_and(|run| !is_alive(ledger_dir, run));
        if is_gone && entry.state == WorkState::Running {
            entry.cut_off(PROCESS_ENDED);
            cut_off.push(key.clone());
        }
    }
    cut_off
}

/// Why the list cannot be written now; None is another process that holds its lock for a moment.
type Unwritable = Option<String>;

fn readable_states(
    ledger_dir: &Path,
    is_locked: bool,
) -> (States, std::result::Result<(), Unwritable>) {
    let refused = |cause: &str| (States::new(), Err(Some(cause.to_owned())));
    match read_stored(ledger_dir) {
        Ok(Stored::States(states)) => (states, if is_locked { Ok(()) } else { Err(None) }),
        Ok(Stored::Damaged(_)) if !is_locked => (States::new(), Err(None)),
        Ok(Stored::Damaged(damage)) => match move_aside(ledger_dir, &damage) {
            Some(states) => (states, Ok(())),
            None => refused("it is damaged and cannot be moved aside"),
        },
        Ok(Stored::Newer) => refused("a newer ownserp build wrote it"),
        Err(error) => refused(&error.kind().to_string()),
    }
}

/// Changes the states under their lock; `change` returns None when it changed nothing.
pub(super) fn change<T>(
    ledger_dir: &Path,
    is_of_this_process: bool,
    change: impl FnOnce(&mut States) -> Option<T>,
) -> Option<T> {
    if is_of_this_process || is_unknown(ledger_dir) {
        let mut kept = lock(&OF_THIS_PROCESS);
        let states = kept.entry(ledger_dir.to_path_buf()).or_default();
        let changed = change(states);
        forget_old(states);
        return changed;
    }
    let mut all_unsaved = lock(&UNSAVED);
    let held = lock_folder(ledger_dir);
    let (on_disk, access) = match &held {
        Err(error) if error.kind() != std::io::ErrorKind::TimedOut => {
            let (states, _) = readable_states(ledger_dir, false);
            (states, Err(Some(error.kind().to_string())))
        }
        held => readable_states(ledger_dir, held.is_ok()),
    };
    let mut states = with_unsaved(on_disk.clone(), all_unsaved.get(ledger_dir));
    for key in mark_cut_off(ledger_dir, &mut states) {
        if let Some(entry) = states.get(&key) {
            tracing::warn!("{}", entry.message());
        }
    }
    let changed = change(&mut states);
    if changed.is_none() && states == on_disk {
        return None;
    }
    forget_old(&mut states);
    let saved = access
        .and_then(|()| write(ledger_dir, &states).map_err(|error| Some(error.kind().to_string())));
    if saved.is_ok() {
        all_unsaved.remove(ledger_dir);
        sweep_live_marks(ledger_dir);
    } else {
        all_unsaved.insert(ledger_dir.to_path_buf(), difference(&on_disk, &states));
    }
    drop(held);
    drop(all_unsaved);
    match saved {
        Ok(()) => super::note_success(ledger_dir, &[Report::problem_list()]),
        Err(Some(cause)) => super::note_condition(ledger_dir, &Report::problem_list(), &cause),
        Err(None) => {}
    }
    changed
}

fn difference(before: &States, after: &States) -> Unsaved {
    let changed = after
        .iter()
        .filter(|(key, entry)| before.get(*key) != Some(entry))
        .map(|(key, entry)| (key.clone(), Some(entry.clone())));
    let removed = before
        .keys()
        .filter(|key| !after.contains_key(*key))
        .map(|key| (key.clone(), None));
    changed.chain(removed).collect()
}

pub(super) fn is_too_old(at: u64) -> bool {
    unix_now().saturating_sub(at) >= KEEP_SECS
}

fn is_forgotten(entry: &Entry) -> bool {
    let age = unix_now().saturating_sub(entry.last_at);
    match entry.state {
        WorkState::Running => false,
        WorkState::Failing => age >= KEEP_OPEN_SECS,
        WorkState::Happened | WorkState::Recovered => age >= KEEP_SECS,
    }
}

const fn rank_to_keep(state: WorkState) -> u8 {
    match state {
        WorkState::Recovered | WorkState::Happened => 0,
        WorkState::Failing => 1,
        WorkState::Running => 2,
    }
}

fn forget_old(states: &mut States) {
    states.retain(|_, entry| !is_forgotten(entry));
    while states.len() > MAX_ENTRIES {
        let Some(oldest) = states
            .iter()
            .min_by_key(|(_, entry)| (rank_to_keep(entry.state), entry.last_at))
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        tracing::warn!(
            problem = oldest,
            "the problem list is full, so its oldest entry was dropped"
        );
        states.remove(&oldest);
    }
}

fn write(ledger_dir: &Path, states: &States) -> std::io::Result<()> {
    let folder = folder(ledger_dir);
    let body = serde_json::to_vec(&StatesFile {
        v: FORMAT,
        states: states.clone(),
    })?;
    let temporary = folder.join(TEMP_FILE);
    create_private_file(&temporary)?.write_all(&body)?;
    std::fs::rename(&temporary, folder.join(STATES_FILE))
}

fn lock_folder(ledger_dir: &Path) -> std::io::Result<File> {
    let folder = folder(ledger_dir);
    create_private_dir(&folder)?;
    let file = open_private_read_write(&folder.join(LOCK_FILE))?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) if started.elapsed() >= LOCK_WAIT => {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_STEP),
        }
    }
}

fn move_aside(ledger_dir: &Path, damage: &str) -> Option<States> {
    let folder = folder(ledger_dir);
    let stamp = unix_now();
    let mut aside = folder.join(format!("states-{stamp}-damaged.json"));
    let mut counter = 1u32;
    while std::fs::symlink_metadata(&aside).is_ok() {
        aside = folder.join(format!("states-{stamp}-{counter}-damaged.json"));
        counter = counter.saturating_add(1);
    }
    std::fs::rename(folder.join(STATES_FILE), &aside).ok()?;
    let kept = file_label(&aside);
    let report = Report::new(&kinds::FILE_MOVED_ASIDE, "")
        .at_place(&kept)
        .with_effect("problems from before that are not told again");
    let message =
        format!("{WORK_STATES_DIR}/{STATES_FILE} was damaged, so it was moved aside as {kept}");
    tracing::warn!(damage, "{message}");
    let mut entry = Entry::new(&report, WorkState::Happened, &message, stamp);
    entry.happen(stamp);
    Some(States::from([(report.key, entry)]))
}

fn live_path(ledger_dir: &Path, run: &str) -> PathBuf {
    folder(ledger_dir).join(format!("{run}{LIVE_SUFFIX}"))
}

/// Shows other processes that this one lives, and lets it notice that the whole folder was removed.
pub(crate) fn make_own_mark(ledger_dir: &Path) {
    let _ = own_run(ledger_dir);
}

/// Whether the mark of this process is still in the folder; None when it never made one.
pub(crate) fn has_own_mark(ledger_dir: &Path) -> Option<bool> {
    lock(&LIVE_MARKS)
        .get(ledger_dir)
        .map(|mark| live_path(ledger_dir, &mark.run).exists())
}

/// The mark of this process in the folder, made on first use and again when somebody deleted it.
pub(super) fn own_run(ledger_dir: &Path) -> Option<String> {
    if is_unknown(ledger_dir) {
        return None;
    }
    let mut marks = lock(&LIVE_MARKS);
    if let Some(mark) = marks.get(ledger_dir)
        && path_names_file(&live_path(ledger_dir, &mark.run), &mark.file).unwrap_or(false)
    {
        return Some(mark.run.clone());
    }
    let mut bytes = [0u8; RUN_ID_BYTES];
    getrandom::fill(&mut bytes).ok()?;
    let run = hex::encode(bytes);
    // Under this lock no other process sweeps the new mark away before it is locked itself.
    let _held = lock_folder(ledger_dir);
    let file = create_private_dir(&folder(ledger_dir))
        .and_then(|()| open_private_read_write(&live_path(ledger_dir, &run)))
        .and_then(|file| file.try_lock().map(|()| file).map_err(std::io::Error::from))
        .ok()?;
    let mark = LiveMark {
        run: run.clone(),
        file,
    };
    marks.insert(ledger_dir.to_path_buf(), mark);
    Some(run)
}

fn is_alive(ledger_dir: &Path, run: &str) -> bool {
    let Ok(file) = open_read_no_follow(&live_path(ledger_dir, run)) else {
        return false;
    };
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}

fn sweep_live_marks(ledger_dir: &Path) {
    let Ok(listing) = std::fs::read_dir(folder(ledger_dir)) else {
        return;
    };
    for found in listing.flatten() {
        let name = found.file_name();
        let run = name
            .to_str()
            .and_then(|name| name.strip_suffix(LIVE_SUFFIX));
        if run.is_some_and(|run| !is_alive(ledger_dir, run)) {
            let _ = std::fs::remove_file(found.path());
        }
    }
}

#[cfg(test)]
pub(super) fn states_path(ledger_dir: &Path) -> PathBuf {
    folder(ledger_dir).join(STATES_FILE)
}
