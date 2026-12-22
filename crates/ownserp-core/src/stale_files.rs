use std::path::Path;
use std::time::{Duration, SystemTime};

/// Removes the plain files in a folder that the caller names as its own and that are older than `stale_after`.
pub fn remove_stale_files(
    folder: &Path,
    now: SystemTime,
    stale_after: Duration,
    is_own: impl Fn(&str) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if !entry.file_name().to_str().is_some_and(&is_own) {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .filter(std::fs::Metadata::is_file)
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > stale_after);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Names the temporary file written beside `base` before it replaces that file.
pub fn temporary_name(base: &str, stamp: u128) -> String {
    format!(".{base}.{}.{stamp}.tmp", std::process::id())
}

/// Whether `name` has the exact shape `temporary_name` gives a temporary of `base`.
pub fn is_temporary_of(name: &str, base: &str) -> bool {
    let is_numeric =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(base))
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(process, stamp)| is_numeric(process) && is_numeric(stamp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn only_the_exact_temporary_shape_of_the_base_matches() {
        assert!(is_temporary_of(
            &temporary_name("tokens.json", 7),
            "tokens.json"
        ));
        for other in [
            ".tokens.json.notes.tmp",
            ".tokens.json.1.tmp",
            ".tokens.json.1.2.bak",
            ".tokens.json.x.2.tmp",
            ".other.json.1.2.tmp",
        ] {
            assert!(!is_temporary_of(other, "tokens.json"), "{other}");
        }
    }

    #[test]
    fn only_an_old_file_the_caller_owns_is_removed() {
        let scratch = ScratchDir::new("stale-files");
        let own = scratch.join("own");
        let other = scratch.join("other");
        std::fs::write(&own, "").expect("own");
        std::fs::write(&other, "").expect("other");
        let age = Duration::from_secs(60);
        remove_stale_files(&scratch, SystemTime::now(), age, |name| name == "own");
        assert!(own.exists());
        let later = SystemTime::now() + Duration::from_secs(120);
        remove_stale_files(&scratch, later, age, |name| name == "own");
        assert!(!own.exists());
        assert!(other.exists());
    }
}
