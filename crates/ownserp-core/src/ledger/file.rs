use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) use crate::error::file_label;
use crate::error::{Error, Result, io};

const LOCK_WAIT_STEP: Duration = Duration::from_millis(10);
const MAX_RELOADS: u8 = 8;

pub(super) type FileId = (u64, u64);

pub(super) struct Gate {
    pub(super) file: File,
}

impl Gate {
    pub(super) fn open(path: &Path, exclusive: bool, deadline: Instant) -> Result<Self> {
        for _ in 0..=MAX_RELOADS {
            ensure_regular_file(path)?;
            let file = open_ledger_file(path)?;
            ensure_same_file(path, &file)?;
            wait_for_lock(&file, path, deadline, exclusive)?;
            let gate = Self { file };
            if file_matches(path, &gate.file)? {
                return Ok(gate);
            }
        }
        Err(Error::Ledger(format!(
            "{} keeps being replaced; stop whatever is rotating it",
            file_label(path)
        )))
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub(super) fn prepare_dir(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let existed = parent.exists();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(parent)
        .map_err(io("creating the ledger directory"))?;
    if !existed || parent.starts_with(crate::config::default_data_dir()) {
        lock_down_dir(parent)?;
    }
    Ok(())
}

pub(super) fn sync_parent_dir(path: &Path) {
    if let Some(parent) = path.parent() {
        sync_dir(parent);
    }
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

pub(super) fn remove_if_present(path: &Path, context: &'static str) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(Error::Io { context, source }),
    }
}

pub(super) fn file_len(file: &File) -> Result<u64> {
    file.metadata()
        .map(|metadata| metadata.len())
        .map_err(io("reading the ledger's metadata"))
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

fn read_and_write(options: &mut OpenOptions) {
    // A Windows append handle may not set the length, so a repair could not trim the file.
    if cfg!(windows) {
        options.read(true).write(true).truncate(false);
    } else {
        options.read(true).append(true);
    }
}

fn open_ledger_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create(true);
    read_and_write(&mut options);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(&mut options);
    options.open(path).map_err(io("opening the ledger"))
}

pub(super) fn create_private(path: &Path) -> Result<File> {
    ensure_regular_file(path)?;
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(&mut options);
    let file = options
        .open(path)
        .map_err(io("opening the reservation file"))?;
    lock_down_file(path, &file)?;
    Ok(file)
}

pub(super) fn open_read_only(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    options.open(path)
}

pub(super) fn open_for_rotate(path: &Path) -> Result<File> {
    if !path.exists() {
        return Err(Error::Ledger(format!(
            "no ledger at {} to rotate",
            path.display()
        )));
    }
    ensure_regular_file(path)?;
    let mut options = OpenOptions::new();
    read_and_write(&mut options);
    no_follow(&mut options);
    let file = options.open(path).map_err(io("opening the ledger"))?;
    ensure_same_file(path, &file)?;
    Ok(file)
}

pub(super) fn wait_for_lock(
    file: &File,
    path: &Path,
    deadline: Instant,
    exclusive: bool,
) -> Result<()> {
    loop {
        let outcome = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match outcome {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {}
            Err(error) => {
                return Err(Error::Io {
                    context: "locking the ledger",
                    source: error.into(),
                });
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::LedgerBusy(format!(
                "{} is held by another process or call",
                file_label(path)
            )));
        }
        std::thread::sleep(LOCK_WAIT_STEP);
    }
}

pub(super) fn ensure_regular_file(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(Error::Ledger(format!(
                    "{} is a symbolic link; point the ledger at a regular file",
                    file_label(path)
                )));
            }
            if !metadata.is_file() {
                return Err(Error::Ledger(format!(
                    "{} is not a regular file",
                    file_label(path)
                )));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::Ledger(format!(
            "cannot inspect {}: {}",
            file_label(path),
            error.kind()
        ))),
    }
}

#[cfg(unix)]
pub(super) fn file_identity(file: &File) -> Result<Option<FileId>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file
        .metadata()
        .map_err(io("reading the ledger's metadata"))?;
    Ok(Some((metadata.dev(), metadata.ino())))
}

#[cfg(not(unix))]
pub(super) fn file_identity(_file: &File) -> Result<Option<FileId>> {
    Ok(None)
}

#[cfg(unix)]
pub(super) fn file_matches(path: &Path, file: &File) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let opened = file
        .metadata()
        .map_err(|error| Error::Ledger(format!("cannot stat the open ledger: {error}")))?;
    match std::fs::symlink_metadata(path) {
        Ok(on_disk) => {
            if on_disk.file_type().is_symlink() || !on_disk.is_file() {
                return Err(Error::Ledger(format!(
                    "{} is not a regular file; make the ledger directory private and retry",
                    file_label(path)
                )));
            }
            Ok(opened.dev() == on_disk.dev() && opened.ino() == on_disk.ino())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::Ledger(format!(
            "cannot re-check {}: {}",
            file_label(path),
            error.kind()
        ))),
    }
}

#[cfg(not(unix))]
pub(super) fn file_matches(_path: &Path, _file: &File) -> Result<bool> {
    Ok(true)
}

pub(super) fn ensure_same_file(path: &Path, file: &File) -> Result<()> {
    if file_matches(path, file)? {
        Ok(())
    } else {
        Err(Error::Ledger(format!(
            "{} changed while it was opened; make the ledger directory private and retry",
            file_label(path)
        )))
    }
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
pub(super) fn lock_down_file(path: &Path, file: &File) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|error| {
            Error::Ledger(format!(
                "cannot restrict {} to its owner: {}",
                file_label(path),
                error.kind()
            ))
        })
}

#[cfg(not(unix))]
pub(super) fn lock_down_file(_path: &Path, _file: &File) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::ledger::testing::{Releaser, exclusive_holder};
    use crate::ledger::{Ledger, verify};
    use crate::scratch_dir::ScratchDir;

    #[cfg(unix)]
    #[test]
    fn a_directory_that_cannot_be_opened_for_sync_is_warned() {
        let scratch = ScratchDir::new("ledger-sync-open");
        let absent = scratch.join("absent");
        let warnings = crate::audit::capture::warnings_during(|| super::sync_dir(&absent));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0]["message"], "could not sync the directory");
        assert_eq!(warnings[0]["path"], absent.display().to_string());
    }

    #[test]
    fn opening_waits_for_an_exclusive_holder() {
        let scratch = ScratchDir::new("ledger-wait");
        let path = scratch.join("calls.jsonl");
        Ledger::open(&path).expect("create the file");
        let holder = exclusive_holder(&path);
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || Ledger::open(&path).map(|_| ()))
        };
        std::thread::sleep(Duration::from_millis(250));
        holder.unlock().expect("unlock");
        waiter
            .join()
            .expect("join")
            .expect("the open succeeds once the holder releases");
    }

    #[test]
    fn a_lock_held_past_the_limit_fails_with_a_plain_message() {
        let scratch = ScratchDir::new("ledger-timeout");
        let path = scratch.join("calls.jsonl");
        Ledger::open(&path).expect("create the file");
        let limit = Duration::from_millis(60);
        let releaser = Releaser::start(exclusive_holder(&path), Duration::from_secs(2));
        let started = Instant::now();
        let outcome = Ledger::open_within(&path, limit);
        let finished = Instant::now();
        let released = releaser.finish();
        let message = outcome.expect_err("a held lock must not open").to_string();
        assert!(message.contains("held by another process"), "{message}");
        assert!(
            !message.contains('/'),
            "a client-facing message must not carry a path: {message}"
        );
        assert!(
            finished.duration_since(started) >= limit,
            "the wait must respect the limit"
        );
        assert!(
            finished < released,
            "the open must give up before the lock is released"
        );
    }

    #[test]
    fn a_directory_is_not_a_ledger() {
        let scratch = ScratchDir::new("ledger-dir");
        let path = scratch.join("calls.jsonl");
        std::fs::create_dir_all(&path).expect("dir");
        assert!(Ledger::open(&path).is_err());
        assert!(verify(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_ledger_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = ScratchDir::new("ledger-perms");
        let path = scratch.join("ledger").join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        let file_mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(path.parent().expect("parent"))
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        drop(ledger);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_ledger_file_is_refused() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-link");
        let link = scratch.join("calls.jsonl");
        let target = scratch.join("target");
        std::fs::write(&target, b"x").expect("target");
        symlink(&target, &link).expect("link");
        assert!(
            Ledger::open(&link).is_err(),
            "a symbolic link must be refused"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_open_itself_refuses_a_symbolic_link() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("ledger-nofollow");
        let link = scratch.join("calls.jsonl");
        let target = scratch.join("target");
        std::fs::write(&target, b"").expect("target");
        symlink(&target, &link).expect("link");
        assert!(
            super::open_ledger_file(&link).is_err(),
            "the no-follow flag must refuse a link even after the type check"
        );
        assert!(super::open_read_only(&link).is_err());
    }
}
