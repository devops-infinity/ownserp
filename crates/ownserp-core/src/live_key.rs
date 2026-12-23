use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::HeaderValue;
use secrecy::{ExposeSecret, SecretString};

use crate::config::{KeyReader, Settings, read_stored_key};
use crate::error::{Error, Result};
use crate::sync::lock;

const REREAD_AFTER: Duration = Duration::from_secs(1);

pub(crate) struct ApiKey {
    pub(crate) secret: SecretString,
    pub(crate) header: HeaderValue,
}

impl ApiKey {
    fn new(secret: SecretString) -> Result<Self> {
        let mut header = HeaderValue::from_str(secret.expose_secret()).map_err(|_| {
            Error::Config(
                "the Serper API key holds a character an HTTP header cannot carry; copy the key again"
                    .into(),
            )
        })?;
        header.set_sensitive(true);
        Ok(Self { secret, header })
    }
}

#[derive(Default)]
struct KeyState {
    key: Option<Arc<ApiKey>>,
    error: Option<String>,
}

/// The API key in use, read again from the OS keychain when it is missing or refused.
pub(crate) struct LiveKey {
    state: Mutex<KeyState>,
    reader: Option<KeyReader>,
    last_read_at: tokio::sync::Mutex<Option<Instant>>,
}

impl LiveKey {
    pub(crate) fn from_settings(settings: &Settings) -> Result<Self> {
        Ok(Self {
            state: Mutex::new(KeyState {
                key: settings
                    .api_key()
                    .cloned()
                    .map(ApiKey::new)
                    .transpose()?
                    .map(Arc::new),
                error: settings.api_key_error().map(str::to_owned),
            }),
            reader: settings.key_reader(),
            last_read_at: tokio::sync::Mutex::new(None),
        })
    }

    pub(crate) fn current(&self) -> Option<Arc<ApiKey>> {
        lock(&self.state).key.clone()
    }

    pub(crate) fn problem(&self) -> Option<String> {
        let state = lock(&self.state);
        if state.key.is_some() {
            return None;
        }
        Some(state.error.as_ref().map_or_else(
            || "no Serper API key is set".to_owned(),
            |cause| format!("no usable Serper API key: {cause}"),
        ))
    }

    pub(crate) async fn require(&self) -> Result<()> {
        if self.current().is_some() || self.replacement_for(None).await.is_some() {
            return Ok(());
        }
        Err(Error::MissingApiKey {
            cause: lock(&self.state).error.clone(),
        })
    }

    /// A key other than the refused one: the one another call already found, or the one the keychain holds now.
    pub(crate) async fn replacement_for(&self, refused: Option<&ApiKey>) -> Option<Arc<ApiKey>> {
        let mut last_read_at = self.last_read_at.lock().await;
        if let Some(newer) = self.other_than(refused) {
            return Some(newer);
        }
        let reader = Arc::clone(self.reader.as_ref()?);
        if last_read_at.is_some_and(|last| last.elapsed() < REREAD_AFTER) {
            return None;
        }
        let read = tokio::task::spawn_blocking(move || read_stored_key(reader)).await;
        *last_read_at = Some(Instant::now());
        let found = match read {
            Ok(Ok(found)) => found,
            Ok(Err(cause)) => {
                lock(&self.state).error = Some(cause);
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, "the keychain read task failed");
                lock(&self.state).error =
                    Some("reading the OS keychain crashed inside ownserp".to_owned());
                return None;
            }
        };
        let Some(found) = found else {
            lock(&self.state).error = None;
            return None;
        };
        let key = match ApiKey::new(found) {
            Ok(key) => Arc::new(key),
            Err(error) => {
                lock(&self.state).error = Some(format!(
                    "the OS keychain holds a key, but {}",
                    error.problem_text()
                ));
                return None;
            }
        };
        {
            let mut state = lock(&self.state);
            state.error = None;
            state.key = Some(key);
        }
        let newer = self.other_than(refused);
        if newer.is_some() {
            tracing::info!("the API key was read again from the OS keychain");
        }
        newer
    }

    fn other_than(&self, refused: Option<&ApiKey>) -> Option<Arc<ApiKey>> {
        self.current().filter(|key| {
            refused
                .is_none_or(|refused| key.secret.expose_secret() != refused.secret.expose_secret())
        })
    }
}
