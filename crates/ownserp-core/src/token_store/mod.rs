mod file;
mod live;

use std::path::Path;
use std::sync::Arc;

use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::utc::{LATEST_RFC3339_SECS, SECONDS_PER_DAY, rfc3339};

use live::name_clash_message;
pub(crate) use live::{LiveTokens, StoreView};

/// The text every token made by the token store starts with.
pub const TOKEN_PREFIX: &str = "ownserp_";
pub(crate) const TOKEN_STORE_FILE: &str = "tokens.json";
/// Longest lifetime a managed token may have, in days.
pub const MAX_EXPIRY_DAYS: u32 = 3650;
pub(crate) const MAX_TOKEN_NAME_CHARS: usize = 32;
const ID_BYTES: usize = 4;
const SECRET_BYTES: usize = 32;
const DIGEST_BYTES: usize = 32;
const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

type TokenDigest = [u8; DIGEST_BYTES];

/// Whether a managed token can still be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum TokenStatus {
    /// Neither revoked nor expired.
    Active,
    /// Past its expiry time.
    Expired,
    /// Revoked by the operator.
    Revoked,
}

impl TokenStatus {
    /// Lowercase name of the status, as shown in listings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

/// Managed bearer token as kept in the store; holds a digest, never the secret.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredToken {
    id: String,
    name: Arc<str>,
    hash: TokenDigest,
    created_at: u64,
    expires_at: Option<u64>,
    revoked_at: Option<u64>,
}

impl StoredToken {
    /// Short identifier that is also part of the token text.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Name the operator gave the token.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Creation time, in Unix seconds.
    pub const fn created_at(&self) -> u64 {
        self.created_at
    }

    /// Expiry time in Unix seconds, or None when the token never expires.
    pub const fn expires_at(&self) -> Option<u64> {
        self.expires_at
    }

    /// Revocation time in Unix seconds, when the token was revoked.
    pub const fn revoked_at(&self) -> Option<u64> {
        self.revoked_at
    }

    /// Status of the token at the given Unix time.
    pub fn status(&self, now: u64) -> TokenStatus {
        if self.revoked_at.is_some() {
            TokenStatus::Revoked
        } else if self.expires_at.is_some_and(|expiry| expiry <= now) {
            TokenStatus::Expired
        } else {
            TokenStatus::Active
        }
    }

    /// Whether an active token expires within the given number of seconds.
    pub fn expires_within(&self, now: u64, seconds: u64) -> bool {
        self.status(now) == TokenStatus::Active
            && self
                .expires_at
                .is_some_and(|expiry| expiry <= now.saturating_add(seconds))
    }
}

fn position_of(tokens: &[StoredToken], id_or_name: &str) -> Option<usize> {
    tokens
        .iter()
        .position(|token| token.id == id_or_name)
        .or_else(|| tokens.iter().position(|token| &*token.name == id_or_name))
}

impl std::fmt::Debug for StoredToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoredToken")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .finish_non_exhaustive()
    }
}

/// Managed bearer tokens read from the token store file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenStore {
    tokens: Vec<StoredToken>,
    skipped_tokens: Vec<SkippedToken>,
}

#[derive(Clone, PartialEq, Eq)]
struct SkippedToken {
    reason: String,
    raw: serde_json::Value,
}

impl SkippedToken {
    fn is_called(&self, id_or_name: &str) -> bool {
        ["id", "name"].iter().any(|member| {
            self.raw.get(member).and_then(serde_json::Value::as_str) == Some(id_or_name)
        })
    }
}

impl std::fmt::Debug for SkippedToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SkippedToken")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoreVerdict {
    Accepted(Arc<str>),
    Refused { id: String, status: TokenStatus },
    Unknown,
}

impl TokenStore {
    /// Reads the token store at the path.
    pub fn load(path: &Path) -> Result<Self> {
        file::read_store(path)
    }

    /// Every token in the store, usable or not.
    pub fn tokens(&self) -> &[StoredToken] {
        &self.tokens
    }

    /// Why each entry that could not be used was skipped; the entries stay in the file and let nobody in.
    pub fn skipped(&self) -> impl Iterator<Item = &str> {
        self.skipped_tokens
            .iter()
            .map(|entry| entry.reason.as_str())
    }

    pub(crate) fn skip_static_names(&mut self, path: &Path, static_names: &[String]) {
        let (clashing, kept) = std::mem::take(&mut self.tokens)
            .into_iter()
            .partition::<Vec<_>, _>(|token| static_names.iter().any(|name| **name == *token.name));
        self.tokens = kept;
        for token in clashing {
            self.skipped_tokens.push(SkippedToken {
                reason: name_clash_message(path, &token.name),
                raw: file::encoded(&token).unwrap_or_default(),
            });
        }
    }

    /// Whether the store holds no tokens.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Token with this ID, or else the token with this name.
    pub fn find(&self, id_or_name: &str) -> Option<&StoredToken> {
        position_of(&self.tokens, id_or_name).and_then(|index| self.tokens.get(index))
    }

    /// Number of active tokens at the given Unix time.
    pub fn usable(&self, now: u64) -> usize {
        self.tokens
            .iter()
            .filter(|token| token.status(now) == TokenStatus::Active)
            .count()
    }

    /// Deletes the run-once answers of a name no active or static token keeps; returns how many.
    pub fn forget_run_once_answers(
        &self,
        name: &str,
        ledger_dir: &Path,
        static_names: &[String],
        now: u64,
    ) -> Result<usize> {
        let is_kept = name.is_empty()
            || static_names.iter().any(|known| known == name)
            || self
                .tokens
                .iter()
                .any(|token| &*token.name == name && token.status(now) == TokenStatus::Active);
        if is_kept {
            return Ok(0);
        }
        crate::server::run_once::RunOnceStore::in_ledger_dir(ledger_dir).forget_caller(name)
    }

    // A skipped entry with the same id or name would let its holder in once the first one is gone.
    fn drop_skipped(&mut self, gone: &StoredToken) {
        self.skipped_tokens
            .retain(|entry| !entry.is_called(&gone.id) && !entry.is_called(&gone.name));
    }

    pub(crate) fn verify(&self, presented: &str, now: u64) -> StoreVerdict {
        let digest = digest_of(presented);
        let id = token_id(presented);
        let entry = self.tokens.iter().fold(None, |found, token| {
            let same_id = id.is_some_and(|id| constant_time_eq(id.as_bytes(), token.id.as_bytes()));
            found.or(same_id.then_some(token))
        });
        let expected = entry.map_or(&[0_u8; DIGEST_BYTES], |token| &token.hash);
        let equal = constant_time_eq(&digest, expected);
        match entry {
            Some(token) if equal => match token.status(now) {
                TokenStatus::Active => StoreVerdict::Accepted(Arc::clone(&token.name)),
                status => StoreVerdict::Refused {
                    id: token.id.clone(),
                    status,
                },
            },
            _ => StoreVerdict::Unknown,
        }
    }
}

/// Newly created token: its store entry and the secret, which is shown only once.
pub struct CreatedToken {
    entry: StoredToken,
    token: SecretString,
}

impl CreatedToken {
    /// Store entry for the new token.
    pub const fn entry(&self) -> &StoredToken {
        &self.entry
    }

    /// Secret token text to hand to the caller.
    pub const fn token(&self) -> &SecretString {
        &self.token
    }
}

impl std::fmt::Debug for CreatedToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CreatedToken")
            .field("entry", &self.entry)
            .field("token", &"<hidden>")
            .finish()
    }
}

/// Outcome of revoking a token.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Revocation {
    /// The token is now revoked.
    Revoked(StoredToken),
    /// The token was revoked earlier and is left as it was.
    AlreadyRevoked(StoredToken),
    /// No token has that ID or name.
    NotFound,
}

/// Creates a named token in the store and returns it with its secret; refuses a name already in use.
pub fn create_token(
    path: &Path,
    name: &str,
    expires_in_days: Option<u32>,
    now: u64,
    static_names: &[String],
) -> Result<CreatedToken> {
    check_name(name)?;
    if let Some(days) = expires_in_days
        && !(1..=MAX_EXPIRY_DAYS).contains(&days)
    {
        return Err(Error::InvalidArgs(format!(
            "--expires-in-days is {days}; use 1 to {MAX_EXPIRY_DAYS}"
        )));
    }
    let expires_at =
        expires_in_days.map(|days| now.saturating_add(u64::from(days) * SECONDS_PER_DAY));
    if expires_at.unwrap_or(now).max(now) > LATEST_RFC3339_SECS {
        return Err(Error::InvalidArgs(format!(
            "the token would be stamped after {}, the latest time the store holds; check the system clock or pass a smaller --expires-in-days",
            rfc3339(LATEST_RFC3339_SECS)
        )));
    }
    if static_names.iter().any(|known| known == name) {
        return Err(Error::InvalidArgs(format!(
            "the name {name} is already taken by a token in OWNSERP_BEARER_TOKENS or the bearer token file; pick another name"
        )));
    }
    file::update(path, file::ADDING, |store| {
        let tokens = &mut store.tokens;
        if tokens.iter().any(|token| &*token.name == name) {
            return Err(Error::InvalidArgs(format!(
                "the token store already holds a token named {name}; pick another name, or run ownserp token remove {name} --yes first"
            )));
        }
        let (id, token) = generate(|id| tokens.iter().any(|token| token.id == id))?;
        let entry = StoredToken {
            hash: digest_of(token.expose_secret()),
            id,
            name: Arc::from(name),
            created_at: now,
            expires_at,
            revoked_at: None,
        };
        tokens.push(entry.clone());
        Ok((CreatedToken { entry, token }, true))
    })
}

/// Marks the token with this ID or name as revoked at the given Unix time.
pub fn revoke_token(path: &Path, id_or_name: &str, now: u64) -> Result<Revocation> {
    if !path_holds_file(path)? {
        return Ok(Revocation::NotFound);
    }
    file::update(path, file::REVOKING, |store| {
        let found = position_of(&store.tokens, id_or_name);
        let Some(token) = found.and_then(|index| store.tokens.get_mut(index)) else {
            return Ok((Revocation::NotFound, false));
        };
        if token.revoked_at.is_some() {
            return Ok((Revocation::AlreadyRevoked(token.clone()), false));
        }
        token.revoked_at = Some(now);
        Ok((Revocation::Revoked(token.clone()), true))
    })
}

/// Deletes the token with this ID or name and returns it, or None when no token matches.
pub fn remove_token(path: &Path, id_or_name: &str) -> Result<Option<StoredToken>> {
    if !path_holds_file(path)? {
        return Ok(None);
    }
    file::update(path, file::REMOVING, |store| {
        let removed =
            position_of(&store.tokens, id_or_name).map(|index| store.tokens.remove(index));
        if let Some(token) = &removed {
            store.drop_skipped(token);
        }
        let is_changed = removed.is_some();
        Ok((removed, is_changed))
    })
}

fn path_holds_file(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::Config(format!(
            "token store {} cannot be read: {}",
            path.display(),
            error.kind()
        ))),
    }
}

fn check_name(name: &str) -> Result<()> {
    if !valid_token_name(name) {
        return Err(Error::InvalidArgs(format!(
            "the token name {name:?} is not 1 to {MAX_TOKEN_NAME_CHARS} characters of a-z, 0-9, _ and -"
        )));
    }
    if valid_id(name) {
        return Err(Error::InvalidArgs(format!(
            "the token name {name} has the shape of a token id, 8 characters of 0-9 and a-f; pick a name that revoke and remove cannot mistake for an id"
        )));
    }
    Ok(())
}

pub(crate) fn looks_like_store_token(presented: &str) -> bool {
    token_id(presented).is_some()
}

fn generate(taken: impl Fn(&str) -> bool) -> Result<(String, SecretString)> {
    let mut secret = Zeroizing::new([0_u8; SECRET_BYTES]);
    getrandom::fill(secret.as_mut_slice())
        .map_err(|error| Error::Config(format!("the OS random source failed: {error}")))?;
    loop {
        let mut id_bytes = [0_u8; ID_BYTES];
        getrandom::fill(&mut id_bytes)
            .map_err(|error| Error::Config(format!("the OS random source failed: {error}")))?;
        let id = hex::encode(id_bytes);
        if !taken(&id) {
            let token = token_text(&id, secret.as_slice());
            return Ok((id, token));
        }
    }
}

fn token_text(id: &str, secret: &[u8]) -> SecretString {
    let encoded = Zeroizing::new(base64url(secret));
    let mut token = String::with_capacity(TOKEN_PREFIX.len() + id.len() + 1 + encoded.len());
    token.push_str(TOKEN_PREFIX);
    token.push_str(id);
    token.push('_');
    token.push_str(&encoded);
    SecretString::from(token)
}

fn token_id(presented: &str) -> Option<&str> {
    let rest = presented.strip_prefix(TOKEN_PREFIX)?;
    let (id, secret) = rest.split_once('_')?;
    let is_id_valid = id.len() == ID_BYTES * 2 && valid_id(id);
    let is_secret_valid = secret.len() == base64url_len(SECRET_BYTES)
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    (is_id_valid && is_secret_valid).then_some(id)
}

pub(crate) fn valid_token_name(name: &str) -> bool {
    (1..=MAX_TOKEN_NAME_CHARS).contains(&name.chars().count())
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-')
        })
}

fn valid_id(id: &str) -> bool {
    id.len() == ID_BYTES * 2
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest_of(text: &str) -> TokenDigest {
    Sha256::digest(text.as_bytes()).into()
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

const fn base64url_len(bytes: usize) -> usize {
    (bytes * 8).div_ceil(6)
}

fn base64url(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(base64url_len(bytes.len()));
    for chunk in bytes.chunks(3) {
        let mut block = [0_u8; 3];
        for (slot, byte) in block.iter_mut().zip(chunk) {
            *slot = *byte;
        }
        let [first, second, third] = block;
        let packed = u32::from(first) << 16 | u32::from(second) << 8 | u32::from(third);
        let symbols = chunk.len() + 1;
        for index in 0..symbols {
            let shift = 18 - 6 * u32::try_from(index).unwrap_or(0);
            let value = usize::try_from((packed >> shift) & 0x3f).unwrap_or(0);
            if let Some(symbol) = BASE64URL.get(value) {
                text.push(char::from(*symbol));
            }
        }
    }
    text
}

#[cfg(test)]
mod tests;
