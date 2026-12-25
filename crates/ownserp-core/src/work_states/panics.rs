use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use super::note_internal_error;
use crate::sync::lock;

const WRITE_WAIT: Duration = Duration::from_secs(1);
const WRITE_PAUSE: Duration = Duration::from_secs(1);

static FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);
static PLACES: Mutex<BTreeMap<String, Written>> = Mutex::new(BTreeMap::new());

thread_local! {
    static IS_KEEPING: Cell<bool> = const { Cell::new(false) };
}

struct Written {
    at: Instant,
    held: u64,
}

pub(crate) fn keep_panics_in(ledger_dir: &Path) {
    *lock(&FOLDER) = Some(ledger_dir.to_path_buf());
}

/// Keeps that ownserp crashed at this place of its code, and why, for a panic hook.
pub fn note_panic(file: &str, line: u32, message: &str) {
    if IS_KEEPING.get() {
        return;
    }
    let Some(ledger_dir) = lock(&FOLDER).clone() else {
        return;
    };
    let place = format!("{}:{line}", place_in_code(file));
    let Some(times) = due(&mut lock(&PLACES), &place, Instant::now()) else {
        return;
    };
    let message = message.to_owned();
    let (done, wait) = channel();
    let writer = std::thread::Builder::new()
        .name("ownserp-panic-note".to_owned())
        .spawn(move || {
            IS_KEEPING.set(true);
            note_internal_error(&ledger_dir, &place, &message, times);
            let _ = done.send(());
        });
    if writer.is_ok() {
        let _ = wait.recv_timeout(WRITE_WAIT);
    }
}

fn due(places: &mut BTreeMap<String, Written>, place: &str, now: Instant) -> Option<u64> {
    let Some(written) = places.get_mut(place) else {
        places.insert(place.to_owned(), Written { at: now, held: 0 });
        return Some(1);
    };
    if now.duration_since(written.at) < WRITE_PAUSE {
        written.held = written.held.saturating_add(1);
        return None;
    }
    written.at = now;
    Some(std::mem::take(&mut written.held).saturating_add(1))
}

fn place_in_code(file: &str) -> String {
    let file = file.replace('\\', "/");
    let from = |mark: &str| file.rfind(mark).and_then(|start| file.get(start..));
    if let Some(own) = from("crates/ownserp") {
        return own.to_owned();
    }
    let parts: Vec<&str> = file.rsplitn(4, '/').collect();
    parts
        .into_iter()
        .take(3)
        .rev()
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;
    use crate::work_states::recorded_problems;

    #[test]
    fn a_crash_is_kept_with_its_place_and_version_and_without_folders_of_a_machine() {
        assert_eq!(
            place_in_code("/home/someone/ownserp/crates/ownserp-core/src/client.rs"),
            "crates/ownserp-core/src/client.rs"
        );
        assert_eq!(
            place_in_code("/home/someone/.cargo/registry/src/index/url-2.5.0/src/host.rs"),
            "url-2.5.0/src/host.rs"
        );
        let scratch = ScratchDir::new("work-panic");
        keep_panics_in(&scratch);
        IS_KEEPING.set(true);
        note_panic(
            "crates/ownserp-core/src/client.rs",
            9,
            "while a crash is written",
        );
        IS_KEEPING.set(false);
        note_panic(
            "crates/ownserp-core/src/client.rs",
            7,
            "failed printing to stderr: Broken pipe (os error 32)",
        );
        *lock(&FOLDER) = None;
        let kept = recorded_problems(&scratch);
        let [crash] = kept.as_slice() else {
            panic!("one crash is kept: {kept:?}");
        };
        assert_eq!(crash.code, "internal.error");
        assert_eq!(
            crash.place.as_deref(),
            Some("crates/ownserp-core/src/client.rs:7")
        );
        assert_eq!(
            crash.message,
            "ownserp hit an error of its own, which is a bug: failed printing to stderr: Broken pipe (os error 32)"
        );
        assert_eq!(crash.count, 1);
        assert_eq!(crash.version, crate::VERSION);
    }

    #[test]
    fn crashes_at_one_place_are_written_once_a_pause_with_their_count() {
        let mut places = BTreeMap::new();
        let start = Instant::now();
        assert_eq!(due(&mut places, "a.rs:1", start), Some(1));
        assert_eq!(due(&mut places, "a.rs:1", start), None);
        assert_eq!(due(&mut places, "a.rs:1", start + WRITE_PAUSE / 2), None);
        assert_eq!(due(&mut places, "b.rs:2", start), Some(1));
        assert_eq!(due(&mut places, "a.rs:1", start + WRITE_PAUSE), Some(3));
        assert_eq!(due(&mut places, "a.rs:1", start + WRITE_PAUSE * 2), Some(1));
    }
}
