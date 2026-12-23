use std::fs::{File, Metadata, OpenOptions, TryLockError};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::error::file_label;
use crate::error::{Error, Result};
use crate::fs_read::read_capped_text;
use crate::sync::lock;

const LOCK_STEP: Duration = Duration::from_millis(5);

/// Creates a folder and its missing parents, each open to its owner alone.
#[doc(hidden)]
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

pub(crate) fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        if let Err(error) = File::open(dir).and_then(|handle| handle.sync_all()) {
            tracing::warn!(%error, path = %dir.display(), "could not sync the directory");
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

pub(crate) fn no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The open must not follow a symlink planted between the check and this call.
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed());
    }
    #[cfg(not(unix))]
    let _ = options;
}

pub(crate) fn create_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    open_private(path, &mut options)
}

pub(crate) fn open_private_read_write(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    open_private(path, &mut options)
}

/// Takes the exclusive lock of a file, and fails with `TimedOut` when another process keeps it longer than `wait`.
pub(crate) fn lock_within(file: &File, wait: Duration) -> std::io::Result<()> {
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) if started.elapsed() >= wait => {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_STEP),
        }
    }
}

pub(crate) fn open_read_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    options.open(path)
}

pub(crate) fn open_regular_no_follow(path: &Path) -> std::io::Result<File> {
    let refusal = |reason: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, reason);
    let handle = open_read_no_follow(path).map_err(|error| {
        if std::fs::symlink_metadata(path).is_ok_and(|found| found.file_type().is_symlink()) {
            refusal("it is a symbolic link, which ownserp does not follow")
        } else {
            error
        }
    })?;
    if !handle.metadata()?.is_file() {
        return Err(refusal("it is not a regular file"));
    }
    Ok(handle)
}

pub(crate) fn create_new_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    open_private(path, &mut options)
}

pub(crate) fn owner_only(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(options);
}

fn open_private(path: &Path, options: &mut OpenOptions) -> std::io::Result<File> {
    owner_only(options);
    let file = options.open(path)?;
    restrict_to_owner(&file)?;
    Ok(file)
}

#[cfg(unix)]
pub(crate) fn restrict_path_to_owner(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub(crate) fn restrict_path_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
pub(crate) fn restrict_to_owner(file: &File) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub(crate) fn restrict_to_owner(_file: &File) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
pub(crate) fn lock_down_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        Error::Ledger(format!(
            "cannot restrict {} to its owner: {}",
            file_label(path),
            error.kind()
        ))
    })
}

#[cfg(not(unix))]
pub(crate) fn lock_down_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

pub(crate) fn hard_links_unsupported(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Unsupported || is_platform_link_refusal(error)
}

// Linux answers EPERM, not "unsupported", for a file system that has no link operation.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn is_platform_link_refusal(error: &std::io::Error) -> bool {
    rustix::io::Errno::from_io_error(error) == Some(rustix::io::Errno::PERM)
}

// Windows answers ERROR_INVALID_FUNCTION (1) on FAT and exFAT volumes.
#[cfg(windows)]
fn is_platform_link_refusal(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(1)
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
fn is_platform_link_refusal(_error: &std::io::Error) -> bool {
    false
}

pub(crate) fn path_names_file(path: &Path, file: &File) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(found) => Ok(same_file(&found, &file.metadata()?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn same_file(first: &Metadata, second: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    first.dev() == second.dev() && first.ino() == second.ino()
}

#[cfg(not(unix))]
fn same_file(_first: &Metadata, _second: &Metadata) -> bool {
    true
}

#[cfg(unix)]
pub(crate) fn file_shared_with_others(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o077 != 0
}

#[cfg(not(unix))]
pub(crate) fn file_shared_with_others(_metadata: &Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn writable_by_others(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o022 != 0
}

#[cfg(not(unix))]
pub(crate) fn writable_by_others(_metadata: &Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn close_folder_to_others(folder: &Path, metadata: &Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if !writable_by_others(metadata) {
        return true;
    }
    let closed = std::fs::Permissions::from_mode(metadata.permissions().mode() & 0o7755);
    if metadata.uid() != effective_uid() || std::fs::set_permissions(folder, closed).is_err() {
        return false;
    }
    tracing::warn!(
        folder = %folder.display(),
        "the group or other users could write this folder, so that permission was removed"
    );
    true
}

#[cfg(not(unix))]
pub(crate) fn close_folder_to_others(_folder: &Path, _metadata: &Metadata) -> bool {
    true
}

#[cfg(unix)]
fn owner_problem(metadata: &Metadata, _path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    (metadata.uid() != effective_uid())
        .then(|| "is owned by another user; chown it to the user that runs ownserp".to_owned())
}

#[cfg(not(unix))]
fn owner_problem(_metadata: &Metadata, path: &Path) -> Option<String> {
    tracing::warn!(
        path = %path.display(),
        "this platform does not let ownserp check the bearer token file permissions or owner; keep it in a folder only you can read"
    );
    None
}

// These files are read before the ledger folder with the problem list is known.
static SHARED_FILES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps the name of a file that other users could read or write until now.
pub(crate) fn keep_shared_file(label: &str) {
    lock(&SHARED_FILES).push(label.to_owned());
}

pub(crate) fn take_shared_files() -> Vec<String> {
    std::mem::take(&mut *lock(&SHARED_FILES))
}

pub(crate) fn read_private_text(path: &Path, label: &str, cap: u64) -> Result<String> {
    read_attempt(path, label, cap).map_err(|failure| failure.into_error(label))
}

pub(crate) fn read_private_text_retrying(path: &Path, label: &str, cap: u64) -> Result<String> {
    retry_once_if_swapped(|| read_attempt(path, label, cap), label)
}

#[derive(Debug)]
enum ReadFailure {
    Swapped,
    Refused(Error),
}

impl ReadFailure {
    fn into_error(self, label: &str) -> Error {
        match self {
            Self::Swapped => Error::Config(format!(
                "{label} changed while it was opened; check who else writes to it"
            )),
            Self::Refused(error) => error,
        }
    }
}

fn retry_once_if_swapped<T>(
    mut attempt: impl FnMut() -> std::result::Result<T, ReadFailure>,
    label: &str,
) -> Result<T> {
    match attempt() {
        Err(ReadFailure::Swapped) => attempt().map_err(|failure| failure.into_error(label)),
        other => other.map_err(|failure| failure.into_error(label)),
    }
}

fn read_attempt(path: &Path, label: &str, cap: u64) -> std::result::Result<String, ReadFailure> {
    let refused = |reason: String| ReadFailure::Refused(Error::Config(format!("{label} {reason}")));
    let unreadable = |error: std::io::Error| refused(format!("cannot be read: {}", error.kind()));
    let link = std::fs::symlink_metadata(path).map_err(unreadable)?;
    if link.file_type().is_symlink() {
        return Err(refused(
            "is a symbolic link; point the setting at the real file".to_owned(),
        ));
    }
    if !link.is_file() {
        return Err(refused("is not a regular file".to_owned()));
    }
    let file = File::open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !same_file(&link, &metadata) {
        return Err(ReadFailure::Swapped);
    }
    if let Some(reason) = owner_problem(&metadata, path) {
        return Err(refused(reason));
    }
    if file_shared_with_others(&metadata) {
        restrict_to_owner(&file).map_err(|error| {
            refused(format!(
                "is readable or writable by the group or other users, and its mode could not be set to 600: {}",
                error.kind()
            ))
        })?;
        tracing::warn!(
            "{label} was readable or writable by the group or other users, so its mode was set to 600; replace any token or rule in it that another user may have read or written"
        );
        keep_shared_file(label);
    }
    if metadata.len() > cap {
        return Err(refused(format!("is larger than {cap} bytes")));
    }
    read_capped_text(file, cap)
        .map_err(unreadable)?
        .ok_or_else(|| refused(format!("grew past {cap} bytes while it was read")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn a_private_dir_is_created_with_its_parents() {
        let scratch = ScratchDir::new("private-dir");
        let nested = scratch.join("outer").join("inner");
        create_private_dir(&nested).expect("create the folder");
        assert!(nested.is_dir());
        create_private_dir(&nested).expect("an existing folder is accepted");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&nested)
                .expect("stat")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_owner_only_and_never_follows_a_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let scratch = ScratchDir::new("private-file");
        let path = scratch.join("store");
        std::fs::write(&path, "old").expect("an existing file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("widen");
        drop(create_private_file(&path).expect("create"));
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "");
        let lock = scratch.join("lock");
        drop(open_private_read_write(&lock).expect("create the lock file"));
        assert!(create_new_private_file(&lock).is_err(), "the file exists");
        let mode = std::fs::metadata(&lock).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let link = scratch.join("link");
        symlink(&path, &link).expect("link");
        assert!(create_private_file(&link).is_err());
        assert!(open_private_read_write(&link).is_err());
        assert!(open_read_no_follow(&link).is_err());
        assert!(open_read_no_follow(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_cannot_be_opened_for_sync_is_warned() {
        let scratch = ScratchDir::new("ledger-sync-open");
        let absent = scratch.join("absent");
        let warnings = crate::audit::capture::warnings_during(|| sync_dir(&absent));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0]["message"], "could not sync the directory");
        assert_eq!(warnings[0]["path"], absent.display().to_string());
    }

    #[test]
    fn a_file_swapped_while_it_was_opened_is_read_again_once() {
        let mut attempts = 0;
        let read = retry_once_if_swapped(
            || {
                attempts += 1;
                if attempts == 1 {
                    Err(ReadFailure::Swapped)
                } else {
                    Ok("second read")
                }
            },
            "token store",
        );
        assert_eq!(read.expect("the second read wins"), "second read");
        assert_eq!(attempts, 2);
        let mut attempts = 0;
        let error = retry_once_if_swapped(
            || -> std::result::Result<(), ReadFailure> {
                attempts += 1;
                Err(ReadFailure::Swapped)
            },
            "token store",
        )
        .expect_err("two swaps in a row are reported");
        assert_eq!(attempts, 2);
        assert!(
            error.to_string().contains("changed while it was opened"),
            "{error}"
        );
        let mut attempts = 0;
        let error = retry_once_if_swapped(
            || -> std::result::Result<(), ReadFailure> {
                attempts += 1;
                Err(ReadFailure::Refused(Error::Config("refused".to_owned())))
            },
            "token store",
        )
        .expect_err("other refusals are not retried");
        assert_eq!(attempts, 1);
        assert!(error.to_string().contains("refused"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_token_file_owned_by_another_user_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let scratch = ScratchDir::new("owner");
        let path = scratch.join("tokens");
        std::fs::write(&path, "").expect("file");
        let own = std::fs::metadata(&path).expect("own metadata");
        assert_eq!(own.uid(), effective_uid());
        assert!(owner_problem(&own, &path).is_none());
        let root = std::fs::metadata("/").expect("root metadata");
        if root.uid() != effective_uid() {
            assert!(
                owner_problem(&root, &path).is_some_and(|reason| reason.contains("another user"))
            );
        }
    }
}
