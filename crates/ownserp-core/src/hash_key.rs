use std::fs::{Metadata, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use secrecy::SecretBox;

use crate::config::file_shared_with_others;
use crate::error::{Error, Result, file_label, io};
use crate::ledger::{args_key_path, lock_down_dir, sync_dir};

const KEY_BYTES: usize = 32;
const TEMPORARY_PREFIX: &str = "args.key.";
const TAG_BYTES: usize = 8;
const TAG_HEX_LEN: usize = TAG_BYTES * 2;
const STALE_TEMPORARY_AGE: Duration = Duration::from_secs(60);
const REMOVE_ON_PURPOSE: &str =
    "the ledger chain goes on, but argument hashes from before the new key stop matching new calls";

struct PendingKeyFile {
    path: PathBuf,
    armed: bool,
}

impl Drop for PendingKeyFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn load_hash_key(ledger_dir: &Path) -> Result<SecretBox<[u8; KEY_BYTES]>> {
    load_key_bytes(ledger_dir).map(|key| SecretBox::new(Box::new(key)))
}

fn load_key_bytes(ledger_dir: &Path) -> Result<[u8; KEY_BYTES]> {
    std::fs::create_dir_all(ledger_dir).map_err(io("creating the ledger directory"))?;
    lock_down_key_dir(ledger_dir)?;
    checked_ledger_dir(ledger_dir)?;
    sweep_stale_temporaries(ledger_dir);
    let path = args_key_path(ledger_dir);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => return read_checked(&path, &metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot inspect {}: {}",
                file_label(&path),
                error.kind()
            )));
        }
    }
    let key = random_bytes::<KEY_BYTES>()?;
    let tag = random_bytes::<TAG_BYTES>()?;
    let temporary = ledger_dir.join(format!(
        "{TEMPORARY_PREFIX}{}-{}",
        std::process::id(),
        hex::encode(tag)
    ));
    let mut temporary_guard = PendingKeyFile {
        path: temporary.clone(),
        armed: true,
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(io("creating the ledger's arguments key"))?;
    file.write_all(&key)
        .map_err(io("writing the ledger's arguments key"))?;
    file.sync_all()
        .map_err(io("writing the ledger's arguments key"))?;
    drop(file);
    let linked = std::fs::hard_link(&temporary, &path);
    let _ = std::fs::remove_file(&temporary);
    temporary_guard.armed = false;
    match linked {
        Ok(()) => {
            sync_dir(ledger_dir);
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(io("reading the ledger's arguments key"))?;
            read_checked(&path, &metadata)
        }
        Err(error) => Err(Error::Config(format!(
            "cannot put {} in place: {}",
            file_label(&path),
            error.kind()
        ))),
    }
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|error| Error::Config(format!("os random: {error}")))?;
    Ok(bytes)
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
            "{} is readable or writable by another user; make it owner-only, or remove it on purpose to make a new key: {REMOVE_ON_PURPOSE}",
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
    let runner = crate::config::effective_uid();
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
    let Ok(entries) = std::fs::read_dir(ledger_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let is_temporary = entry.file_name().to_str().is_some_and(is_key_temporary);
        if !is_temporary {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .filter(Metadata::is_file)
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_TEMPORARY_AGE);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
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
    fn a_key_file_owned_by_another_user_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let ledger_dir = fresh_dir("owner");
        let path = args_key_path(&ledger_dir);
        std::fs::write(&path, [0u8; KEY_BYTES]).expect("key file");
        let own_key = std::fs::metadata(&path).expect("key metadata");
        assert_eq!(own_key.uid(), crate::config::effective_uid());
        assert!(check_owner(&path, &own_key).is_ok());
        let foreign = std::fs::metadata("/").expect("root metadata");
        if foreign.uid() != crate::config::effective_uid() {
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
}
