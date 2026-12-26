use std::any::TypeId;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};

use crate::error::{Error, Result};
use crate::sync::lock;

const KEYRING_SERVICE: &str = "ownserp";
const KEYRING_USER: &str = "serper-api-key";

pub(super) const KEYCHAIN_DEADLINE: Duration = Duration::from_secs(5);

/// Outcome of removing the API key from the OS keychain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeychainDeletion {
    /// The stored key was deleted.
    Removed,
    /// The keychain held no key to delete.
    NoStoredKey,
}

/// Outcome of checking the OS keychain for an API key.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeychainLookup {
    /// A key is stored.
    Stored,
    /// No key is stored.
    Empty,
    /// The keychain returned an error or did not answer in time; holds the reason.
    Failed(String),
}

fn open_entry() -> Result<keyring::Entry> {
    if let Err(cause) = keyring::Entry::store_status() {
        return Err(keychain_failure(cause));
    }
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|error| keychain_failure(&error))
}

fn keychain_failure(error: &keyring::Error) -> Error {
    Error::keychain(
        "using the OS keychain",
        std::io::Error::other(error.to_string()),
    )
}

pub(crate) fn keychain_get() -> Result<Option<SecretString>> {
    let entry = open_entry()?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(SecretString::from(secret))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(keychain_failure(&error)),
    }
}

/// Stores the Serper API key in the OS keychain, replacing any stored key.
pub fn keychain_set(secret: &SecretString) -> Result<()> {
    let entry = open_entry()?;
    entry
        .set_password(secret.expose_secret())
        .map_err(|error| keychain_failure(&error))
}

/// Deletes the Serper API key from the OS keychain.
pub fn keychain_delete() -> Result<KeychainDeletion> {
    let entry = open_entry()?;
    match entry.delete_credential() {
        Ok(()) => Ok(KeychainDeletion::Removed),
        Err(keyring::Error::NoEntry) => Ok(KeychainDeletion::NoStoredKey),
        Err(error) => Err(keychain_failure(&error)),
    }
}

pub(crate) type KeyReader = Arc<dyn Fn() -> Result<Option<SecretString>> + Send + Sync>;

pub(crate) fn read_stored_key(
    reader: KeyReader,
) -> std::result::Result<Option<SecretString>, String> {
    let found = keychain_within(move || reader(), KEYCHAIN_DEADLINE)?
        .map(|key| key.expose_secret().trim().to_owned())
        .filter(|key| !key.is_empty());
    match found.as_deref().and_then(super::api_key_problem) {
        Some(problem) => Err(format!("the key in the OS keychain {problem}")),
        None => Ok(found.map(SecretString::from)),
    }
}

/// Checks whether the OS keychain holds an API key, giving up after five seconds.
pub fn keychain_lookup() -> KeychainLookup {
    lookup_within(keychain_get, KEYCHAIN_DEADLINE)
}

fn lookup_within<K>(keychain: K, deadline: Duration) -> KeychainLookup
where
    K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
{
    match keychain_within(keychain, deadline) {
        Ok(Some(_)) => KeychainLookup::Stored,
        Ok(None) => KeychainLookup::Empty,
        Err(text) => KeychainLookup::Failed(text),
    }
}

fn keychain_error_text(error: &Error) -> String {
    let causes = error.causes();
    if causes.is_empty() {
        "keychain failure while using the OS keychain".to_owned()
    } else {
        format!(
            "keychain failure while using the OS keychain: {}",
            causes.join(": ")
        )
    }
}

static ABANDONED_READERS: Mutex<Vec<(TypeId, u64)>> = Mutex::new(Vec::new());
static NEXT_READER_ID: AtomicU64 = AtomicU64::new(0);

struct ReaderExit {
    id: u64,
    finished: Arc<AtomicBool>,
}

impl Drop for ReaderExit {
    fn drop(&mut self) {
        let mut readers = lock(&ABANDONED_READERS);
        self.finished.store(true, Ordering::Release);
        readers.retain(|(_, id)| *id != self.id);
    }
}

pub(super) fn keychain_within<K>(
    keychain: K,
    deadline: Duration,
) -> std::result::Result<Option<SecretString>, String>
where
    K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
{
    let timed_out = || {
        format!(
            "the keychain did not answer within {} seconds",
            deadline.as_secs()
        )
    };
    let source = TypeId::of::<K>();
    if lock(&ABANDONED_READERS)
        .iter()
        .any(|(stuck, _)| *stuck == source)
    {
        return Err(timed_out());
    }
    let id = NEXT_READER_ID.fetch_add(1, Ordering::Relaxed);
    let finished = Arc::new(AtomicBool::new(false));
    let exit = ReaderExit {
        id,
        finished: Arc::clone(&finished),
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new()
        .name("ownserp-keychain".to_owned())
        .spawn(move || {
            let _exit = exit;
            let _ = sender.send(keychain());
        });
    if let Err(error) = started {
        return Err(format!(
            "keychain failure while using the OS keychain: the reader thread did not start: {error}"
        ));
    }
    match receiver.recv_timeout(deadline) {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(error)) => Err(keychain_error_text(&error)),
        Err(RecvTimeoutError::Timeout) => {
            let mut readers = lock(&ABANDONED_READERS);
            if !finished.load(Ordering::Acquire) {
                readers.push((source, id));
            }
            Err(timed_out())
        }
        Err(RecvTimeoutError::Disconnected) => Err(
            "keychain failure while using the OS keychain: the reader stopped without an answer"
                .to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keychain_error_names_its_cause() {
        let error = Error::keychain(
            "using the OS keychain",
            std::io::Error::other("the secret service is not running"),
        );
        assert!(keychain_error_text(&error).contains("the secret service is not running"));
    }

    #[test]
    fn a_keychain_failure_is_told_once() {
        let error = keychain_failure(&keyring::Error::PlatformFailure(
            std::io::Error::other("the session bus is gone").into(),
        ));
        assert_eq!(
            error.causes(),
            ["Platform failure: the session bus is gone".to_owned()]
        );
    }

    #[test]
    fn a_keychain_that_never_answers_is_abandoned_after_the_deadline() {
        let started = std::time::Instant::now();
        let lookup = lookup_within(
            || {
                std::thread::sleep(Duration::from_secs(30));
                Ok(None)
            },
            Duration::from_millis(200),
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            lookup,
            KeychainLookup::Failed("the keychain did not answer within 0 seconds".to_owned())
        );
        assert_eq!(
            lookup_within(|| Ok(Some(SecretString::from("stored"))), KEYCHAIN_DEADLINE),
            KeychainLookup::Stored
        );
        assert_eq!(
            lookup_within(|| Ok(None), KEYCHAIN_DEADLINE),
            KeychainLookup::Empty
        );
    }

    #[test]
    fn a_stuck_keychain_reader_is_never_joined_by_a_second_one() {
        let reader = |hold: std::sync::mpsc::Receiver<()>| {
            move || -> Result<Option<SecretString>> {
                let _ = hold.recv();
                Ok(None)
            }
        };
        let (release, hold) = std::sync::mpsc::channel();
        assert_eq!(
            lookup_within(reader(hold), Duration::from_millis(100)),
            KeychainLookup::Failed("the keychain did not answer within 0 seconds".to_owned())
        );
        let (_unused, never_released) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        assert_eq!(
            lookup_within(reader(never_released), Duration::from_secs(5)),
            KeychainLookup::Failed("the keychain did not answer within 5 seconds".to_owned())
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        release.send(()).expect("release the stuck reader");
        let cleared = (0..200).any(|_| {
            let (ready, answered) = std::sync::mpsc::channel();
            ready.send(()).expect("ready");
            let lookup = lookup_within(reader(answered), Duration::from_secs(5));
            if lookup == KeychainLookup::Empty {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        assert!(cleared, "the gate must open once the stuck reader returns");
    }
}
