use std::fs::{File, Metadata, OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use secrecy::SecretBox;

use crate::error::{Error, Result, code, file_label, io};
use crate::file_safety::{file_shared_with_others, lock_down_dir, no_follow, sync_dir};
use crate::ledger::{ARGS_KEY_LOCK_FILE, args_key_path};
use crate::stale_files::remove_stale_files;

const KEY_BYTES: usize = 32;
const TEMPORARY_PREFIX: &str = "args.key.";
const TAG_BYTES: usize = 8;
const TAG_HEX_LEN: usize = TAG_BYTES * 2;
const STALE_TEMPORARY_AGE: Duration = Duration::from_secs(60);
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_STEP: Duration = Duration::from_millis(10);
const RANDOM_SOURCE_REMEDY: &str = "Let this process read the OS random source: allow the getrandom system call or /dev/urandom in the sandbox or seccomp profile, or run on a kernel that provides it, then start ownserp again.";
const REMOVE_ON_PURPOSE: &str =
    "the ledger chain goes on, but argument hashes from before the new key stop matching new calls";

struct PendingKeyFile(PathBuf);

impl Drop for PendingKeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn load_hash_key(ledger_dir: &Path) -> Result<SecretBox<[u8; KEY_BYTES]>> {
    load_key_bytes(ledger_dir).map(|key| SecretBox::new(Box::new(key)))
}

fn load_key_bytes(ledger_dir: &Path) -> Result<[u8; KEY_BYTES]> {
    load_key_linking(ledger_dir, hard_link)
}

fn hard_link(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::hard_link(source, target)
}

fn load_key_linking(
    ledger_dir: &Path,
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<[u8; KEY_BYTES]> {
    std::fs::create_dir_all(ledger_dir).map_err(io("creating the ledger directory"))?;
    lock_down_key_dir(ledger_dir)?;
    checked_ledger_dir(ledger_dir)?;
    sweep_stale_temporaries(ledger_dir);
    let path = args_key_path(ledger_dir);
    if let Some(key) = existing_key(&path)? {
        // A crash can leave the lock behind, and it guards nothing once the key exists.
        let _ = std::fs::remove_file(ledger_dir.join(ARGS_KEY_LOCK_FILE));
        return Ok(key);
    }
    let key = random_bytes::<KEY_BYTES>()?;
    let tag = random_bytes::<TAG_BYTES>()?;
    let temporary = PendingKeyFile(ledger_dir.join(format!(
        "{TEMPORARY_PREFIX}{}-{}",
        std::process::id(),
        hex::encode(tag)
    )));
    let mut file = private_options()
        .create_new(true)
        .open(&temporary.0)
        .map_err(io("creating the ledger's arguments key"))?;
    file.write_all(&key)
        .map_err(io("writing the ledger's arguments key"))?;
    file.sync_all()
        .map_err(io("writing the ledger's arguments key"))?;
    drop(file);
    match link(&temporary.0, &path) {
        Ok(()) => {
            drop(temporary);
            sync_dir(ledger_dir);
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read_key(&path),
        Err(error) if hard_links_unsupported(&error) => {
            rename_under_lock(ledger_dir, &temporary.0, &path, LOCK_WAIT)
        }
        Err(error) => Err(not_in_place(&path, error.kind())),
    }
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn hard_links_unsupported(error: &std::io::Error) -> bool {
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

// A rename replaces its target, so the check and the rename share one lock.
fn rename_under_lock(
    ledger_dir: &Path,
    temporary: &Path,
    path: &Path,
    wait: Duration,
) -> Result<[u8; KEY_BYTES]> {
    let lock_path = ledger_dir.join(ARGS_KEY_LOCK_FILE);
    let _lock = match lock_key_creation(&lock_path, wait) {
        Ok(lock) => lock,
        // The open can lose a race with the removal below, which only happens once the key exists.
        Err(error) => return existing_key(path)?.ok_or(error),
    };
    let key = match existing_key(path)? {
        Some(key) => key,
        None => {
            std::fs::rename(temporary, path).map_err(|error| not_in_place(path, error.kind()))?;
            sync_dir(ledger_dir);
            read_key(path)?
        }
    };
    // Removed only after the key exists, so a waiter on the old lock writes nothing.
    let _ = std::fs::remove_file(&lock_path);
    Ok(key)
}

fn lock_key_creation(lock_path: &Path, wait: Duration) -> Result<File> {
    let mut options = private_options();
    options.create(true).truncate(false);
    no_follow(&mut options);
    let file = options.open(lock_path).map_err(|error| {
        Error::Config(format!(
            "cannot open {}: {}; remove it while no ownserp process is starting",
            file_label(lock_path),
            error.kind()
        ))
    })?;
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(LOCK_STEP);
            }
            Err(TryLockError::WouldBlock) => {
                return Err(Error::Config(format!(
                    "{} is held by another process; stop that process, then start again",
                    file_label(lock_path)
                )));
            }
            Err(TryLockError::Error(error)) => {
                return Err(Error::Config(format!(
                    "cannot lock {}: {}; point the ledger at a file system that supports file locks",
                    file_label(lock_path),
                    error.kind()
                )));
            }
        }
    }
}

fn not_in_place(path: &Path, kind: std::io::ErrorKind) -> Error {
    Error::Config(format!("cannot put {} in place: {kind}", file_label(path)))
}

fn read_key(path: &Path) -> Result<[u8; KEY_BYTES]> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(io("reading the ledger's arguments key"))?;
    read_checked(path, &metadata)
}

fn existing_key(path: &Path) -> Result<Option<[u8; KEY_BYTES]>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => read_checked(path, &metadata).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Config(format!(
            "cannot inspect {}: {}",
            file_label(path),
            error.kind()
        ))),
    }
}

/// Why serve would refuse the arguments key or its ledger directory, if it would; creates and changes nothing.
pub fn args_key_refusal(ledger_dir: &Path) -> Option<String> {
    refusal_within(ledger_dir, &crate::config::default_data_dir())
}

fn refusal_within(ledger_dir: &Path, data_dir: &Path) -> Option<String> {
    inspect_key(ledger_dir, data_dir)
        .err()
        .map(|error| match error {
            Error::Config(message) => message,
            other => other.to_string(),
        })
}

fn inspect_key(ledger_dir: &Path, data_dir: &Path) -> Result<()> {
    if std::fs::metadata(ledger_dir)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(());
    }
    // Serve makes a folder under the default data directory owner-only before it checks it.
    if !ledger_dir.starts_with(data_dir) {
        checked_ledger_dir(ledger_dir)?;
    }
    existing_key(&args_key_path(ledger_dir)).map(|_| ())
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(random_source_failed)?;
    Ok(bytes)
}

fn random_source_failed(error: getrandom::Error) -> Error {
    Error::Refused {
        code: code::INTERNAL_ERROR,
        message: format!("the operating system random source failed: {error}"),
        remedy: RANDOM_SOURCE_REMEDY,
    }
}

fn read_checked(path: &Path, metadata: &Metadata) -> Result<[u8; KEY_BYTES]> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Error::Config(format!(
            "{} is not a regular file; point the ledger at a directory only you can write",
            file_label(path)
        )));
    }
    if file_shared_with_others(metadata) {
        return Err(Error::Config(format!(
            "{} is readable or writable by another user; run chmod 600 on it, or remove it on purpose to make a new key: {REMOVE_ON_PURPOSE}",
            file_label(path)
        )));
    }
    check_owner(path, metadata)?;
    let bytes = std::fs::read(path).map_err(io("reading the ledger's arguments key"))?;
    <[u8; KEY_BYTES]>::try_from(bytes.as_slice()).map_err(|_| {
        Error::Config(format!(
            "{} is {} bytes, not the {KEY_BYTES}-byte arguments key; restore it, or remove it on purpose to make a new key: {REMOVE_ON_PURPOSE}",
            file_label(path),
            bytes.len()
        ))
    })
}

#[cfg(unix)]
fn check_owner(path: &Path, metadata: &Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let runner = crate::file_safety::effective_uid();
    if metadata.uid() == runner {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "{} belongs to user {}, not to user {runner} who runs ownserp; remove it on purpose to make a new key: {REMOVE_ON_PURPOSE}",
            file_label(path),
            metadata.uid()
        )))
    }
}

#[cfg(not(unix))]
fn check_owner(_path: &Path, _metadata: &Metadata) -> Result<()> {
    Ok(())
}

fn checked_ledger_dir(ledger_dir: &Path) -> Result<()> {
    let metadata = std::fs::metadata(ledger_dir).map_err(|error| {
        Error::Config(format!(
            "cannot inspect the ledger directory {}: {}",
            file_label(ledger_dir),
            error.kind()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(Error::Config(format!(
            "the ledger directory {} is not a directory; point the ledger at a directory only you can write",
            file_label(ledger_dir)
        )));
    }
    if dir_writable_by_others(&metadata) {
        return Err(Error::Config(format!(
            "the ledger directory {} can be written by its group or by other users; run chmod go-w on it or point the ledger at a directory only you can write",
            file_label(ledger_dir)
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn dir_writable_by_others(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o022 != 0
}

#[cfg(not(unix))]
fn dir_writable_by_others(_metadata: &Metadata) -> bool {
    false
}

fn sweep_stale_temporaries(ledger_dir: &Path) {
    remove_stale_files(
        ledger_dir,
        SystemTime::now(),
        STALE_TEMPORARY_AGE,
        is_key_temporary,
    );
}

pub(crate) fn is_key_temporary(name: &str) -> bool {
    let Some((pid, tag)) = name
        .strip_prefix(TEMPORARY_PREFIX)
        .and_then(|rest| rest.split_once('-'))
    else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && tag.len() == TAG_HEX_LEN
        && tag
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn lock_down_key_dir(dir: &Path) -> Result<()> {
    if !dir.starts_with(crate::config::default_data_dir()) {
        return Ok(());
    }
    lock_down_dir(dir).map_err(|error| match error {
        Error::Ledger(message) => Error::Config(message),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    fn fresh_dir(label: &str) -> ScratchDir {
        let dir = ScratchDir::new(&format!("hash-key-{label}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .expect("owner-only dir");
        }
        dir
    }

    #[test]
    fn a_failed_random_source_is_an_internal_refusal_that_names_the_source() {
        let error = random_source_failed(getrandom::Error::UNSUPPORTED);
        assert_eq!(error.code(), "ownserp.internal_error");
        assert!(
            error.to_string().contains("random source failed"),
            "{error}"
        );
        let remedy = error.remedy();
        assert!(remedy.contains("sandbox"), "{remedy}");
        assert!(remedy.contains("kernel"), "{remedy}");
    }

    #[test]
    fn concurrent_starts_agree_on_one_arguments_key() {
        let ledger_dir = fresh_dir("concurrent");
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let ledger_dir = ledger_dir.to_path_buf();
                std::thread::spawn(move || load_key_bytes(&ledger_dir))
            })
            .collect();
        let keys: Vec<[u8; KEY_BYTES]> = workers
            .into_iter()
            .map(|worker| worker.join().expect("join").expect("key"))
            .collect();
        assert!(
            keys.windows(2).all(|pair| pair[0] == pair[1]),
            "every starter must end with the same key"
        );
        let on_disk = std::fs::read(args_key_path(&ledger_dir)).expect("key file");
        assert_eq!(on_disk, keys[0].to_vec());
        assert!(
            args_key_path(&ledger_dir).starts_with(&ledger_dir),
            "the key lives inside the ledger directory"
        );
        let leftovers = std::fs::read_dir(&ledger_dir)
            .expect("list")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(TEMPORARY_PREFIX))
            })
            .count();
        assert_eq!(leftovers, 0, "no temporary key file may stay behind");
    }

    fn assert_names_only_the_file(message: &str, ledger_dir: &Path) {
        let full = ledger_dir.display().to_string();
        assert!(
            !message.contains(&full),
            "a client-facing message must not carry the absolute path: {message}"
        );
    }

    fn age(path: &Path) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .expect("age");
    }

    #[test]
    fn a_stale_temporary_is_swept_and_a_fresh_one_is_kept() {
        let ledger_dir = fresh_dir("sweep");
        let stale = ledger_dir.join(format!("{TEMPORARY_PREFIX}1-0123456789abcdef"));
        let fresh = ledger_dir.join(format!("{TEMPORARY_PREFIX}2-fedcba9876543210"));
        std::fs::write(&stale, b"x").expect("stale temp");
        std::fs::write(&fresh, b"x").expect("fresh temp");
        age(&stale);
        load_hash_key(&ledger_dir).expect("key");
        assert!(
            !stale.exists(),
            "a temporary older than a minute is removed"
        );
        assert!(
            fresh.exists(),
            "a temporary another starter may still use is kept"
        );
    }

    #[test]
    fn an_old_file_that_only_shares_the_prefix_is_never_swept() {
        let ledger_dir = fresh_dir("sweep-backup");
        let kept: Vec<PathBuf> = [
            "args.key.old",
            "args.key.bak",
            "args.key.1-stale",
            "args.key.1-0123456789ABCDEF",
            "args.key.-0123456789abcdef",
            "args.key.12-0123456789abcdef0",
        ]
        .iter()
        .map(|name| ledger_dir.join(name))
        .collect();
        for path in &kept {
            std::fs::write(path, b"x").expect("seed");
            age(path);
        }
        load_hash_key(&ledger_dir).expect("key");
        for path in &kept {
            assert!(path.exists(), "{} was swept", path.display());
        }
        assert!(is_key_temporary("args.key.4242-0123456789abcdef"));
        assert!(!is_key_temporary("args.key"));
    }

    #[cfg(unix)]
    #[test]
    fn a_group_or_other_writable_ledger_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [0o720, 0o702, 0o777] {
            let ledger_dir = fresh_dir(&format!("writable-{mode:o}"));
            std::fs::set_permissions(&ledger_dir, std::fs::Permissions::from_mode(mode))
                .expect("open the dir");
            let Err(error) = load_hash_key(&ledger_dir) else {
                panic!("mode {mode:o} was accepted");
            };
            assert!(error.to_string().contains("chmod go-w"), "{error}");
            assert_names_only_the_file(&error.to_string(), &ledger_dir);
            assert!(!args_key_path(&ledger_dir).exists(), "no key is written");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_read_only_check_creates_nothing_and_spares_the_default_data_directory() {
        use std::os::unix::fs::PermissionsExt;
        let ledger_dir = fresh_dir("read-only-check");
        let elsewhere = Path::new("/nonexistent-data-dir");
        assert_eq!(refusal_within(&ledger_dir.join("absent"), elsewhere), None);
        assert_eq!(refusal_within(&ledger_dir, elsewhere), None);
        assert!(!args_key_path(&ledger_dir).exists(), "no key is written");
        std::fs::set_permissions(&ledger_dir, std::fs::Permissions::from_mode(0o770))
            .expect("open the dir");
        assert!(
            refusal_within(&ledger_dir, elsewhere)
                .is_some_and(|message| message.contains("chmod go-w"))
        );
        assert_eq!(refusal_within(&ledger_dir, &ledger_dir), None);
        let mode = std::fs::metadata(&ledger_dir)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o770, "the check changes no mode");
    }

    #[cfg(unix)]
    #[test]
    fn a_key_file_owned_by_another_user_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let ledger_dir = fresh_dir("owner");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, [0u8; KEY_BYTES]).expect("key file");
        let own_key = std::fs::metadata(&path).expect("key metadata");
        assert_eq!(own_key.uid(), crate::file_safety::effective_uid());
        assert!(check_owner(&path, &own_key).is_ok());
        let foreign = std::fs::metadata("/").expect("root metadata");
        if foreign.uid() != crate::file_safety::effective_uid() {
            let Err(error) = check_owner(&path, &foreign) else {
                panic!("a key owned by uid {} was accepted", foreign.uid());
            };
            assert!(error.to_string().contains("who runs ownserp"), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_key_says_the_chain_goes_on() {
        use std::os::unix::fs::PermissionsExt;
        let ledger_dir = fresh_dir("wording");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, [0u8; KEY_BYTES]).expect("key file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("mode");
        let shared = load_hash_key(&ledger_dir).expect_err("shared").to_string();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        std::fs::write(&path, [0u8; 5]).expect("short key");
        let short = load_hash_key(&ledger_dir).expect_err("short").to_string();
        for message in [shared, short] {
            assert!(!message.contains("new ledger chain"), "{message}");
            assert!(message.contains("chain goes on"), "{message}");
            assert_names_only_the_file(&message, &ledger_dir);
            assert!(message.contains("args.key"), "{message}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_or_short_key_file_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let ledger_dir = fresh_dir("shape");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, [0u8; KEY_BYTES]).expect("key file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("mode");
        assert!(load_hash_key(&ledger_dir).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        assert!(load_hash_key(&ledger_dir).is_ok());
        std::fs::write(&path, [0u8; 5]).expect("short key");
        assert!(load_hash_key(&ledger_dir).is_err());
    }

    fn without_hard_links(_source: &Path, _target: &Path) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn without_hard_links_the_key_is_still_created_and_read_again() {
        let ledger_dir = fresh_dir("no-links");
        let key = load_key_linking(&ledger_dir, without_hard_links).expect("key");
        let path = args_key_path(&ledger_dir);
        assert_eq!(std::fs::read(&path).expect("key file"), key.to_vec());
        assert_eq!(names_in(&ledger_dir), ["args.key"]);
        assert_eq!(
            load_key_linking(&ledger_dir, without_hard_links).expect("again"),
            key
        );
    }

    #[cfg(unix)]
    #[test]
    fn without_hard_links_a_complete_owner_only_file_is_renamed_into_place() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let ledger_dir = fresh_dir("no-links-rename");
        let path = args_key_path(&ledger_dir);
        let written = std::cell::Cell::new(None);
        load_key_linking(&ledger_dir, |source, target| {
            let metadata = std::fs::metadata(source).expect("temporary");
            written.set(Some((metadata.ino(), metadata.len())));
            assert!(
                !target.exists(),
                "nothing is visible before the key is whole"
            );
            without_hard_links(source, target)
        })
        .expect("key");
        let placed = std::fs::metadata(&path).expect("key metadata");
        assert_eq!(written.get(), Some((placed.ino(), 32)));
        assert_eq!(placed.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn without_hard_links_a_key_that_appeared_meanwhile_is_kept() {
        let ledger_dir = fresh_dir("no-links-existing");
        let path = args_key_path(&ledger_dir);
        let key = load_key_linking(&ledger_dir, |source, target| {
            let mut other = private_options()
                .create_new(true)
                .open(target)
                .expect("the other starter");
            other.write_all(&[7u8; KEY_BYTES]).expect("its key");
            without_hard_links(source, target)
        })
        .expect("key");
        assert_eq!(key, [7u8; KEY_BYTES]);
        assert_eq!(std::fs::read(&path).expect("key file"), [7u8; KEY_BYTES]);
        assert_eq!(names_in(&ledger_dir), ["args.key"]);
    }

    #[test]
    fn without_hard_links_concurrent_starts_agree_on_one_key() {
        let ledger_dir = fresh_dir("no-links-concurrent");
        // No key can appear before every starter has found it absent and reached the link.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let ledger_dir = ledger_dir.to_path_buf();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    load_key_linking(&ledger_dir, |source, target| {
                        barrier.wait();
                        without_hard_links(source, target)
                    })
                })
            })
            .collect();
        let keys: Vec<[u8; KEY_BYTES]> = workers
            .into_iter()
            .map(|worker| worker.join().expect("join").expect("key"))
            .collect();
        let on_disk = std::fs::read(args_key_path(&ledger_dir)).expect("key file");
        for key in keys {
            assert_eq!(on_disk, key.to_vec());
        }
        assert_eq!(names_in(&ledger_dir), ["args.key"]);
    }

    #[test]
    fn what_a_crash_leaves_behind_does_not_block_the_next_start() {
        let ledger_dir = fresh_dir("no-links-crash");
        let stale = ledger_dir.join(format!("{TEMPORARY_PREFIX}1-0123456789abcdef"));
        std::fs::write(&stale, b"half").expect("stale temporary");
        age(&stale);
        std::fs::write(ledger_dir.join(ARGS_KEY_LOCK_FILE), b"").expect("unheld lock");
        load_key_linking(&ledger_dir, without_hard_links).expect("key");
        assert_eq!(names_in(&ledger_dir), ["args.key"]);
        std::fs::write(ledger_dir.join(ARGS_KEY_LOCK_FILE), b"")
            .expect("lock left after the rename");
        load_key_linking(&ledger_dir, without_hard_links).expect("again");
        assert_eq!(names_in(&ledger_dir), ["args.key"]);
        assert!(!is_key_temporary(ARGS_KEY_LOCK_FILE));
    }

    #[test]
    fn a_held_key_lock_is_reported_and_nothing_is_written() {
        let ledger_dir = fresh_dir("no-links-held");
        let lock_path = ledger_dir.join(ARGS_KEY_LOCK_FILE);
        let holder = lock_key_creation(&lock_path, Duration::ZERO).expect("holder");
        let temporary = ledger_dir.join("pending");
        std::fs::write(&temporary, [1u8; KEY_BYTES]).expect("pending key");
        let path = args_key_path(&ledger_dir);
        let message = rename_under_lock(&ledger_dir, &temporary, &path, Duration::from_millis(30))
            .expect_err("held")
            .to_string();
        assert!(
            message.contains("args.key.lock is held by another process"),
            "{message}"
        );
        assert_names_only_the_file(&message, &ledger_dir);
        assert!(!path.exists());
        assert!(lock_path.exists(), "a held lock is never removed");
        drop(holder);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_key_lock_is_not_followed() {
        let ledger_dir = fresh_dir("no-links-symlink");
        let target = ledger_dir.join("target");
        std::os::unix::fs::symlink(&target, ledger_dir.join(ARGS_KEY_LOCK_FILE)).expect("symlink");
        let message = load_key_linking(&ledger_dir, without_hard_links)
            .expect_err("linked lock")
            .to_string();
        assert!(message.contains("cannot open args.key.lock"), "{message}");
        assert!(!target.exists());
        assert!(!args_key_path(&ledger_dir).exists());
    }

    fn full_disk(_source: &Path, _target: &Path) -> std::io::Result<()> {
        Err(std::io::ErrorKind::StorageFull.into())
    }

    #[test]
    fn another_link_error_still_stops_the_start() {
        let ledger_dir = fresh_dir("link-error");
        let message = load_key_linking(&ledger_dir, full_disk)
            .expect_err("full")
            .to_string();
        assert!(
            message.contains("cannot put args.key in place: no storage space"),
            "{message}"
        );
        assert!(names_in(&ledger_dir).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn only_an_unsupported_link_takes_the_rename_path() {
        use rustix::io::Errno;
        let unsupported = |errno: Errno| {
            hard_links_unsupported(&std::io::Error::from_raw_os_error(errno.raw_os_error()))
        };
        for errno in [Errno::NOTSUP, Errno::OPNOTSUPP, Errno::NOSYS] {
            assert!(unsupported(errno), "{errno:?}");
        }
        for errno in [Errno::ACCESS, Errno::XDEV, Errno::MLINK, Errno::NOSPC] {
            assert!(!unsupported(errno), "{errno:?}");
        }
        assert_eq!(
            unsupported(Errno::PERM),
            cfg!(any(target_os = "linux", target_os = "android"))
        );
    }
}
