use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::note_internal_error;
use crate::sync::lock;

// The thread that crashed can hold the lock of the list, which it lets go only after the hook.
const WRITE_WAIT: Duration = Duration::from_secs(1);

static FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The ledger folder whose problem list keeps a crash of this process.
pub(crate) fn keep_panics_in(ledger_dir: &Path) {
    *lock(&FOLDER) = Some(ledger_dir.to_path_buf());
}

/// Keeps that ownserp crashed at this place of its code, for a panic hook.
pub fn note_panic(file: &str, line: u32) {
    let Some(ledger_dir) = lock(&FOLDER).clone() else {
        return;
    };
    let place = format!("{}:{line}", place_in_code(file));
    let (done, wait) = channel();
    let writer = std::thread::Builder::new()
        .name("ownserp-panic-note".to_owned())
        .spawn(move || {
            note_internal_error(&ledger_dir, &place);
            let _ = done.send(());
        });
    if writer.is_ok() {
        let _ = wait.recv_timeout(WRITE_WAIT);
    }
}

/// The path without the folders of the machine that built it.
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
        note_panic("crates/ownserp-core/src/client.rs", 7);
        *lock(&FOLDER) = None;
        let kept = recorded_problems(&scratch);
        let crash = kept
            .iter()
            .find(|problem| problem.code == "internal.error")
            .expect("the crash");
        assert_eq!(
            crash.place.as_deref(),
            Some("crates/ownserp-core/src/client.rs:7")
        );
        assert_eq!(crash.version, crate::VERSION);
    }
}
