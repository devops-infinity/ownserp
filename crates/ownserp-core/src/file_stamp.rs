use std::path::Path;
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified_at: Option<SystemTime>,
    length: u64,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(unix)]
    folder_access: Option<(u32, u32)>,
}

#[cfg(unix)]
impl FileStamp {
    pub(crate) fn with_folder_access(self, folder: &Path) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            folder_access: std::fs::metadata(folder)
                .ok()
                .map(|found| (found.uid(), found.mode())),
            ..self
        }
    }
}

pub(crate) fn stamp_of(path: &Path) -> std::io::Result<Option<FileStamp>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(stamp_from(&metadata))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The stamp of the file a link names, for a file that ownserp reads through links.
pub(crate) fn target_stamp_of(path: &Path) -> std::io::Result<Option<FileStamp>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(stamp_from(&metadata))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn stamp_from(metadata: &std::fs::Metadata) -> FileStamp {
    use std::os::unix::fs::MetadataExt;
    FileStamp {
        modified_at: metadata.modified().ok(),
        length: metadata.len(),
        identity: (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ),
        folder_access: None,
    }
}

#[cfg(not(unix))]
fn stamp_from(metadata: &std::fs::Metadata) -> FileStamp {
    FileStamp {
        modified_at: metadata.modified().ok(),
        length: metadata.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn an_unchanged_file_keeps_its_stamp_and_a_changed_file_does_not() {
        let scratch = ScratchDir::new("file-stamp");
        let path = scratch.join("watched.json");
        std::fs::write(&path, "{}").expect("write");
        let first = stamp_of(&path).expect("stamp").expect("present");
        assert_eq!(stamp_of(&path).expect("stamp"), Some(first.clone()));
        std::fs::write(&path, "{\"changed\": true}").expect("rewrite");
        assert_ne!(stamp_of(&path).expect("stamp"), Some(first));
    }

    #[test]
    fn a_missing_file_has_no_stamp() {
        let scratch = ScratchDir::new("file-stamp-missing");
        let missing = scratch.join("absent.json");
        assert_eq!(stamp_of(&missing).expect("stamp"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_changed_folder_mode_changes_the_stamp_with_folder_access() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("file-stamp-folder");
        let path = scratch.join("watched.json");
        std::fs::write(&path, "{}").expect("write");
        std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o700))
            .expect("owner-only folder");
        let watched = || {
            stamp_of(&path)
                .expect("stamp")
                .map(|stamp| stamp.with_folder_access(scratch.path()))
        };
        let first = watched();
        assert_eq!(watched(), first);
        std::fs::set_permissions(scratch.path(), std::fs::Permissions::from_mode(0o750))
            .expect("group-readable folder");
        assert_ne!(watched(), first);
    }
}
