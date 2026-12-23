use std::fs::{File, Metadata, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use secrecy::{ExposeSecret, SecretBox};

use crate::error::{Error, Result, code, file_label, io};
use crate::file_safety::{
    close_folder_to_others, create_new_private_file, create_private_dir, file_shared_with_others,
    hard_links_unsupported, keep_shared_file, lock_down_dir, open_private_read_write,
    restrict_path_to_owner, sync_dir, writable_by_others,
};
use crate::ledger::{ARGS_KEY_LOCK_FILE, args_key_path};
use crate::stale_files::remove_stale_files;
use crate::sync::lock;
use crate::utc::unix_now;
use crate::work_states::{self, ARGS_KEY, Report};

const KEY_BYTES: usize = 32;
const TEMPORARY_PREFIX: &str = "args.key.";
const TAG_BYTES: usize = 8;
const TAG_HEX_LEN: usize = TAG_BYTES * 2;
const STALE_TEMPORARY_AGE: Duration = Duration::from_secs(60);
const LOCK_WAIT: Duration = Duration::from_secs(5);
const LOCK_STEP: Duration = Duration::from_millis(10);
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(1);
const RANDOM_SOURCE_REMEDY: &str = "Let this process read the OS random source: allow the getrandom system call or /dev/urandom in the sandbox or seccomp profile, or run on a kernel that provides it, then start ownserp again.";
const DAMAGED_PREFIX: &str = "args.key.damaged-";

struct PendingKeyFile(PathBuf);

impl Drop for PendingKeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Debug)]
struct KeyInUse {
    key: SecretBox<[u8; KEY_BYTES]>,
    is_stored: bool,
    tried_at: Instant,
}

/// The arguments key: the stored one, or one in memory until the stored one can be read.
#[derive(Debug)]
pub(crate) struct LiveHashKey {
    ledger_dir: PathBuf,
    in_use: Mutex<KeyInUse>,
}

impl LiveHashKey {
    /// The stored key, for a command that fails when it cannot be read.
    pub(crate) fn stored(ledger_dir: &Path) -> Result<Self> {
        load_key_bytes(ledger_dir).map(|key| Self::using(ledger_dir, key, true))
    }

    /// The stored key, or one in memory, for a server that starts in any case.
    pub(crate) fn stored_or_in_memory(ledger_dir: &Path) -> Result<Self> {
        if ledger_dir.as_os_str().is_empty() {
            return Ok(Self::using(ledger_dir, random_bytes()?, true));
        }
        match load_key_bytes(ledger_dir) {
            Ok(key) => Ok(Self::using(ledger_dir, key, true)),
            Err(error) => {
                work_states::note_condition(ledger_dir, &unusable_key(), &error.problem_text());
                Ok(Self::using(ledger_dir, random_bytes()?, false))
            }
        }
    }

    fn using(ledger_dir: &Path, key: [u8; KEY_BYTES], is_stored: bool) -> Self {
        Self {
            ledger_dir: ledger_dir.to_path_buf(),
            in_use: Mutex::new(KeyInUse {
                key: SecretBox::new(Box::new(key)),
                is_stored,
                tried_at: Instant::now(),
            }),
        }
    }

    /// Moves from the key in memory to the stored one, once that can be read.
    pub(crate) fn settle(&self) {
        let mut in_use = lock(&self.in_use);
        if in_use.is_stored || in_use.tried_at.elapsed() < TRY_AGAIN_AFTER {
            return;
        }
        in_use.tried_at = Instant::now();
        if let Ok(key) = load_key_bytes(&self.ledger_dir) {
            in_use.key = SecretBox::new(Box::new(key));
            in_use.is_stored = true;
            work_states::note_success(&self.ledger_dir, &[unusable_key()]);
        }
    }

    pub(crate) fn with_key<T>(&self, use_key: impl FnOnce(&[u8; KEY_BYTES]) -> T) -> T {
        use_key(lock(&self.in_use).key.expose_secret())
    }
}

fn unusable_key() -> Report {
    Report::new(&ARGS_KEY, "reading the ledger's arguments key").of_this_process()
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
    create_private_dir(ledger_dir).map_err(io("creating the ledger directory"))?;
    lock_down_key_dir(ledger_dir)?;
    check_ledger_directory(ledger_dir, close_folder_to_others)?;
    sweep_stale_temporaries(ledger_dir);
    let path = args_key_path(ledger_dir);
    close_key_to_others(&path);
    move_damaged_key_aside(ledger_dir, &path)?;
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
    let mut file =
        create_new_private_file(&temporary.0).map_err(io("creating the ledger's arguments key"))?;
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
    let file = open_private_read_write(lock_path).map_err(|error| {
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
    existing_key(path)?.ok_or_else(|| {
        io("reading the ledger's arguments key")(std::io::ErrorKind::NotFound.into())
    })
}

fn existing_key(path: &Path) -> Result<Option<[u8; KEY_BYTES]>> {
    key_or_damage(path)?
        .map(|found| {
            found.map_err(|damage| Error::Config(format!("{} {damage}", file_label(path))))
        })
        .transpose()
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
        check_ledger_directory(ledger_dir, |_, metadata| {
            foreign_owner(metadata).is_none() || !writable_by_others(metadata)
        })?;
    }
    key_damage(&args_key_path(ledger_dir)).map(|_| ())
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

type KeyOrDamage = std::result::Result<[u8; KEY_BYTES], String>;

// Another starter can move a damaged key aside between any two steps here, and a file that is gone is no damage.
fn key_or_damage(path: &Path) -> Result<Option<KeyOrDamage>> {
    let found =
        std::fs::symlink_metadata(path).and_then(|metadata| inspect_key_file(path, &metadata));
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io("reading the ledger's arguments key")(error)),
    }
}

fn inspect_key_file(path: &Path, metadata: &Metadata) -> std::io::Result<KeyOrDamage> {
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(Err("is not a regular file".to_owned()));
    }
    if let Some(owner) = foreign_owner(metadata) {
        return Ok(Err(format!(
            "belongs to user {owner}, who does not run ownserp"
        )));
    }
    let bytes = std::fs::read(path)?;
    Ok(<[u8; KEY_BYTES]>::try_from(bytes.as_slice()).map_err(|_| {
        format!(
            "is {} bytes, not the {KEY_BYTES}-byte arguments key",
            bytes.len()
        )
    }))
}

fn key_damage(path: &Path) -> Result<Option<String>> {
    Ok(key_or_damage(path)?.and_then(std::result::Result::err))
}

/// What is wrong with the arguments key file, when the next start would move it aside and make a new one; changes nothing.
pub fn args_key_damage(ledger_dir: &Path) -> Option<String> {
    key_damage(&args_key_path(ledger_dir)).ok().flatten()
}

fn move_damaged_key_aside(ledger_dir: &Path, path: &Path) -> Result<()> {
    if key_damage(path)?.is_none() {
        return Ok(());
    }
    let _lock = lock_key_creation(&ledger_dir.join(ARGS_KEY_LOCK_FILE), LOCK_WAIT)?;
    // Another starter can have put a good key in place while this one waited.
    let Some(damage) = key_damage(path)? else {
        return Ok(());
    };
    let aside = damaged_key_path(ledger_dir);
    std::fs::rename(path, &aside).map_err(|error| not_in_place(path, error.kind()))?;
    sync_dir(ledger_dir);
    tracing::warn!(
        kept = %file_label(&aside),
        damage,
        "the arguments key was damaged, so it was moved aside and a new one is made; the ledger chain goes on, and argument hashes from before the new key no longer match new calls"
    );
    crate::work_states::note_moved_file(
        ledger_dir,
        &file_label(path),
        &file_label(&aside),
        "a new key is in place, the ledger goes on, and argument hashes from before it no longer match new calls",
    );
    Ok(())
}

fn damaged_key_path(ledger_dir: &Path) -> PathBuf {
    let stamp = unix_now();
    let mut aside = ledger_dir.join(format!("{DAMAGED_PREFIX}{stamp}"));
    let mut counter = 1u32;
    while std::fs::symlink_metadata(&aside).is_ok() {
        aside = ledger_dir.join(format!("{DAMAGED_PREFIX}{stamp}-{counter}"));
        counter = counter.saturating_add(1);
    }
    aside
}

pub(crate) fn is_damaged_key(name: &str) -> bool {
    name.strip_prefix(DAMAGED_PREFIX).is_some_and(|stamp| {
        stamp.starts_with(|first: char| first.is_ascii_digit())
            && stamp
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-')
    })
}

fn close_key_to_others(path: &Path) {
    let is_open = std::fs::symlink_metadata(path).is_ok_and(|found| {
        found.is_file() && foreign_owner(&found).is_none() && file_shared_with_others(&found)
    });
    if !is_open {
        return;
    }
    match restrict_path_to_owner(path) {
        Ok(()) => {
            tracing::warn!(
                "the arguments key was readable or writable by another user, so its mode was set to 600"
            );
            keep_shared_file("the arguments key args.key");
        }
        Err(error) => tracing::warn!(
            %error,
            "the arguments key is readable or writable by another user and its mode could not be set to 600"
        ),
    }
}

#[cfg(unix)]
fn foreign_owner(metadata: &Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.uid()).filter(|owner| *owner != crate::file_safety::effective_uid())
}

#[cfg(not(unix))]
fn foreign_owner(_metadata: &Metadata) -> Option<u32> {
    None
}

fn check_ledger_directory(
    ledger_dir: &Path,
    is_closed: impl FnOnce(&Path, &Metadata) -> bool,
) -> Result<()> {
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
    if !is_closed(ledger_dir, &metadata) {
        return Err(Error::Config(format!(
            "the ledger directory {} can be written by its group or by other users; run chmod go-w on it or point the ledger at a directory only you can write",
            file_label(ledger_dir)
        )));
    }
    Ok(())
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
        LiveHashKey::stored(&ledger_dir).expect("key");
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
        LiveHashKey::stored(&ledger_dir).expect("key");
        for path in &kept {
            assert!(path.exists(), "{} was swept", path.display());
        }
        assert!(is_key_temporary("args.key.4242-0123456789abcdef"));
        assert!(!is_key_temporary("args.key"));
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_ledger_directory_of_this_user_that_others_can_write_is_closed_and_used() {
        use std::os::unix::fs::PermissionsExt;
        for (mode, expected) in [
            (0o720, 0o700),
            (0o702, 0o700),
            (0o777, 0o755),
            (0o775, 0o755),
        ] {
            let ledger_dir = fresh_dir(&format!("writable-{mode:o}"));
            std::fs::set_permissions(&ledger_dir, std::fs::Permissions::from_mode(mode))
                .expect("open the dir");
            LiveHashKey::stored(&ledger_dir).expect("a key");
            assert_eq!(mode_of(&ledger_dir), expected, "{mode:o}");
            assert!(args_key_path(&ledger_dir).exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_writable_ledger_directory_of_another_owner_is_refused() {
        let shared = Path::new("/tmp");
        let metadata = std::fs::metadata(shared).expect("stat");
        if foreign_owner(&metadata).is_none() || !writable_by_others(&metadata) {
            return;
        }
        let Err(error) = LiveHashKey::stored(shared) else {
            panic!("another user's open folder was accepted");
        };
        assert!(error.to_string().contains("chmod go-w"), "{error}");
        assert!(
            refusal_within(shared, Path::new("/nonexistent-data-dir"))
                .is_some_and(|message| message.contains("chmod go-w"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_read_only_check_creates_nothing_and_changes_no_mode() {
        use std::os::unix::fs::PermissionsExt;
        let ledger_dir = fresh_dir("read-only-check");
        let elsewhere = Path::new("/nonexistent-data-dir");
        assert_eq!(refusal_within(&ledger_dir.join("absent"), elsewhere), None);
        assert_eq!(refusal_within(&ledger_dir, elsewhere), None);
        assert!(!args_key_path(&ledger_dir).exists(), "no key is written");
        std::fs::set_permissions(&ledger_dir, std::fs::Permissions::from_mode(0o770))
            .expect("open the dir");
        assert_eq!(
            refusal_within(&ledger_dir, elsewhere),
            None,
            "the next start closes it"
        );
        assert_eq!(mode_of(&ledger_dir), 0o770, "the check changes no mode");
    }

    #[test]
    fn a_key_moved_aside_while_it_is_read_is_absent_and_not_a_fault() {
        let ledger_dir = fresh_dir("moved-while-read");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, b"short").expect("damage");
        let metadata = std::fs::symlink_metadata(&path).expect("metadata");
        std::fs::remove_file(&path).expect("moved aside by another starter");
        let error = inspect_key_file(&path, &metadata).expect_err("gone");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(key_or_damage(&path).expect("no fault").is_none());
        assert!(existing_key(&path).expect("no fault").is_none());
    }

    #[test]
    fn a_damaged_key_is_moved_aside_once_and_a_new_one_is_shared_by_every_start() {
        let ledger_dir = fresh_dir("damaged");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, b"short").expect("damage");
        assert!(args_key_damage(&ledger_dir).is_some_and(|text| text.contains("5 bytes")));
        assert_eq!(
            std::fs::read(&path).expect("read"),
            b"short",
            "a check changes nothing"
        );
        let starters: Vec<_> = (0..8)
            .map(|_| {
                let ledger_dir = ledger_dir.to_path_buf();
                std::thread::spawn(move || load_key_bytes(&ledger_dir))
            })
            .collect();
        let keys: Vec<[u8; KEY_BYTES]> = starters
            .into_iter()
            .map(|starter| starter.join().expect("join").expect("a start works"))
            .collect();
        let on_disk = std::fs::read(&path).expect("the new key");
        assert!(keys.iter().all(|key| key.as_slice() == on_disk));
        let moved_names: Vec<String> = names_in(&ledger_dir)
            .into_iter()
            .filter(|name| is_damaged_key(name))
            .collect();
        assert_eq!(moved_names.len(), 1, "{moved_names:?}");
        assert_eq!(
            std::fs::read(ledger_dir.join(&moved_names[0])).expect("kept"),
            b"short"
        );
        assert_eq!(args_key_damage(&ledger_dir), None);
    }

    #[test]
    fn a_folder_or_a_link_in_place_of_the_key_is_moved_aside_too() {
        let ledger_dir = fresh_dir("not-a-file");
        let path = args_key_path(&ledger_dir);
        std::fs::create_dir(&path).expect("a folder");
        LiveHashKey::stored(&ledger_dir).expect("a new key");
        assert_eq!(std::fs::read(&path).expect("key").len(), KEY_BYTES);
        #[cfg(unix)]
        {
            let target = ledger_dir.join("target");
            std::fs::write(&target, [9u8; KEY_BYTES]).expect("target");
            std::fs::remove_file(&path).expect("remove");
            std::os::unix::fs::symlink(&target, &path).expect("link");
            LiveHashKey::stored(&ledger_dir).expect("a new key");
            assert_ne!(std::fs::read(&path).expect("key"), [9u8; KEY_BYTES]);
            assert_eq!(std::fs::read(&target).expect("target"), [9u8; KEY_BYTES]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_key_other_users_can_read_is_closed_and_kept() {
        use std::os::unix::fs::PermissionsExt;
        let ledger_dir = fresh_dir("shared");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, [3u8; KEY_BYTES]).expect("key file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("mode");
        assert_eq!(load_key_bytes(&ledger_dir).expect("key"), [3u8; KEY_BYTES]);
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            !names_in(&ledger_dir)
                .iter()
                .any(|name| is_damaged_key(name))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_of_another_user_is_no_key_of_this_one() {
        let ledger_dir = fresh_dir("owner");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, [0u8; KEY_BYTES]).expect("key file");
        assert_eq!(foreign_owner(&std::fs::metadata(&path).expect("own")), None);
        if crate::file_safety::effective_uid() != 0 {
            let root = std::fs::metadata("/").expect("root metadata");
            assert_eq!(foreign_owner(&root), Some(0));
        }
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
            let mut other = create_new_private_file(target).expect("the other starter");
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
