use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::VERSION;
use crate::file_stamp::{FileStamp, target_stamp_of};
use crate::sync::lock;
use crate::text::{LABEL_CHARS, clean};

const VERSION_WAIT: Duration = Duration::from_secs(5);
const VERSION_STEP: Duration = Duration::from_millis(20);

static PROGRAM: OnceLock<ProgramFile> = OnceLock::new();

/// Remembers which program file runs and its version line, so a server can tell when another build replaces it.
pub fn watch_program_file(version_line: &str) {
    if let Some(program) = ProgramFile::running(version_line) {
        let _ = PROGRAM.set(program);
    }
}

/// The program file this process was started from, also after another build took its place.
pub fn program_file() -> std::io::Result<PathBuf> {
    PROGRAM
        .get()
        .map_or_else(std::env::current_exe, |program| Ok(program.path.clone()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProgramNews {
    Replaced(String),
    IsTheSame,
}

#[derive(Debug, Default)]
struct Seen {
    stamp: Option<FileStamp>,
    is_judged: bool,
}

#[derive(Debug)]
pub(super) struct ProgramFile {
    path: PathBuf,
    stamp: FileStamp,
    version_line: String,
    seen: Mutex<Seen>,
}

impl ProgramFile {
    pub(super) fn watched() -> Option<&'static Self> {
        PROGRAM.get()
    }

    fn running(version_line: &str) -> Option<Self> {
        Self::at(std::env::current_exe().ok()?, version_line)
    }

    fn at(path: PathBuf, version_line: &str) -> Option<Self> {
        let stamp = target_stamp_of(&path).ok()??;
        Some(Self {
            path,
            stamp,
            version_line: version_line.to_owned(),
            seen: Mutex::default(),
        })
    }

    /// What changed at the path since the last look; a new file is judged once it stayed the same between two looks.
    pub(super) fn look(&self) -> Option<ProgramNews> {
        let now = target_stamp_of(&self.path).ok()??;
        let mut seen = lock(&self.seen);
        if seen.stamp.as_ref() != Some(&now) {
            seen.stamp = Some(now);
            seen.is_judged = false;
            return None;
        }
        if std::mem::replace(&mut seen.is_judged, true) {
            return None;
        }
        drop(seen);
        if now == self.stamp {
            return Some(ProgramNews::IsTheSame);
        }
        Some(match self.installed_version() {
            Some(line) if line == self.version_line => ProgramNews::IsTheSame,
            Some(line) => ProgramNews::Replaced(format!(
                "version {line} of ownserp is installed, and this session still runs {VERSION}"
            )),
            None => ProgramNews::Replaced(format!(
                "another build of ownserp is installed, and this session still runs {VERSION}"
            )),
        })
    }

    fn installed_version(&self) -> Option<String> {
        let mut child = Command::new(&self.path)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if started.elapsed() < VERSION_WAIT => std::thread::sleep(VERSION_STEP),
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let answer = child.wait_with_output().ok()?;
        let text = String::from_utf8(answer.stdout).ok()?;
        let line = text.lines().next()?.strip_prefix("OwnSERP ")?;
        Some(clean(line, LABEL_CHARS))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;
    use crate::scratch_dir::ScratchDir;

    fn install(path: &Path, answer: &str) {
        let fresh = path.with_extension("new");
        std::fs::write(&fresh, format!("#!/bin/sh\necho '{answer}'\n")).expect("a program");
        std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        std::fs::rename(&fresh, path).expect("install");
    }

    #[test]
    fn a_replaced_program_is_told_once_and_a_reinstall_of_the_same_build_is_not() {
        let scratch = ScratchDir::new("program-file");
        let path = scratch.join("ownserp");
        install(&path, "OwnSERP 1.0.0 (commit a, built 2026-01-01)");
        let program = ProgramFile::at(path.clone(), "1.0.0 (commit a, built 2026-01-01)")
            .expect("the program");
        assert_eq!(program.look(), None, "the first look only remembers");
        assert_eq!(program.look(), Some(ProgramNews::IsTheSame));
        assert_eq!(program.look(), None);
        install(&path, "OwnSERP 1.0.0 (commit a, built 2026-01-01)");
        assert_eq!(program.look(), None, "it may still be written");
        assert_eq!(program.look(), Some(ProgramNews::IsTheSame));
        install(&path, "OwnSERP 2.0.0 (commit b, built 2026-02-02)");
        assert_eq!(program.look(), None);
        let Some(ProgramNews::Replaced(message)) = program.look() else {
            panic!("the new build was not noticed");
        };
        assert!(message.starts_with("version 2.0.0 (commit b"), "{message}");
        assert_eq!(program.look(), None, "judged once");
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(program.look(), None, "a missing file is no new build");
    }
}
