mod file;
mod live;

use std::path::Path;
use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::{MAX_TOKEN_NAME_CHARS, valid_token_name};
use crate::error::{Error, Result};

pub(crate) use live::{LiveTokens, name_clash_message};

pub(crate) const TOKEN_PREFIX: &str = "ownserp_";
pub(crate) const TOKEN_STORE_FILE: &str = "tokens.json";
pub const MAX_EXPIRY_DAYS: u32 = 3650;
const ID_BYTES: usize = 4;
const SECRET_BYTES: usize = 32;
const DIGEST_BYTES: usize = 32;
const SECONDS_PER_DAY: u64 = 86_400;
const BASE64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

type Digest32 = [u8; DIGEST_BYTES];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum TokenStatus {
    Active,
    Expired,
    Revoked,
}

impl TokenStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct StoredToken {
    id: String,
    name: Arc<str>,
    hash: Digest32,
    created_at: u64,
    expires_at: Option<u64>,
    revoked_at: Option<u64>,
}

impl StoredToken {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn created_at(&self) -> u64 {
        self.created_at
    }

    pub const fn expires_at(&self) -> Option<u64> {
        self.expires_at
    }

    pub const fn revoked_at(&self) -> Option<u64> {
        self.revoked_at
    }

    pub fn status(&self, now: u64) -> TokenStatus {
        if self.revoked_at.is_some() {
            TokenStatus::Revoked
        } else if self.expires_at.is_some_and(|expiry| expiry <= now) {
            TokenStatus::Expired
        } else {
            TokenStatus::Active
        }
    }

    pub fn expires_within(&self, now: u64, seconds: u64) -> bool {
        self.status(now) == TokenStatus::Active
            && self
                .expires_at
                .is_some_and(|expiry| expiry <= now.saturating_add(seconds))
    }

    fn matches(&self, id_or_name: &str) -> bool {
        self.id == id_or_name || &*self.name == id_or_name
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenStore {
    tokens: Vec<StoredToken>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StoreVerdict {
    Accepted(Arc<str>),
    Refused { id: String, status: TokenStatus },
    Unknown,
}

impl TokenStore {
    pub fn load(path: &Path) -> Result<Self> {
        file::read_store(path)
    }

    pub fn tokens(&self) -> &[StoredToken] {
        &self.tokens
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn find(&self, id_or_name: &str) -> Option<&StoredToken> {
        self.tokens.iter().find(|token| token.matches(id_or_name))
    }

    pub fn usable(&self, now: u64) -> usize {
        self.tokens
            .iter()
            .filter(|token| token.status(now) == TokenStatus::Active)
            .count()
    }

    pub(crate) fn name_clash<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Option<String> {
        names
            .into_iter()
            .find(|name| self.tokens.iter().any(|token| &*token.name == *name))
            .map(str::to_owned)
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

pub struct CreatedToken {
    entry: StoredToken,
    token: SecretString,
}

impl CreatedToken {
    pub const fn entry(&self) -> &StoredToken {
        &self.entry
    }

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

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Revocation {
    Revoked(StoredToken),
    AlreadyRevoked(StoredToken),
    NotFound,
}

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
    if static_names.iter().any(|known| known == name) {
        return Err(Error::InvalidArgs(format!(
            "the name {name} is already taken by a token in OWNSERP_BEARER_TOKENS or the bearer token file; pick another name"
        )));
    }
    file::update(path, |tokens| {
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
            expires_at: expires_in_days
                .map(|days| now.saturating_add(u64::from(days) * SECONDS_PER_DAY)),
            revoked_at: None,
        };
        tokens.push(entry.clone());
        Ok(CreatedToken { entry, token })
    })
}

pub fn revoke_token(path: &Path, id_or_name: &str, now: u64) -> Result<Revocation> {
    if !path_holds_file(path)? {
        return Ok(Revocation::NotFound);
    }
    file::update(path, |tokens| {
        let Some(token) = tokens.iter_mut().find(|token| token.matches(id_or_name)) else {
            return Ok(Revocation::NotFound);
        };
        if token.revoked_at.is_some() {
            return Ok(Revocation::AlreadyRevoked(token.clone()));
        }
        token.revoked_at = Some(now);
        Ok(Revocation::Revoked(token.clone()))
    })
}

pub fn remove_token(path: &Path, id_or_name: &str) -> Result<Option<StoredToken>> {
    if !path_holds_file(path)? {
        return Ok(None);
    }
    file::update(path, |tokens| {
        let position = tokens.iter().position(|token| token.matches(id_or_name));
        Ok(position.map(|index| tokens.remove(index)))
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
    if valid_token_name(name) {
        Ok(())
    } else {
        Err(Error::InvalidArgs(format!(
            "the token name {name:?} is not 1 to {MAX_TOKEN_NAME_CHARS} characters of a-z, 0-9, _ and -"
        )))
    }
}

fn generate(taken: impl Fn(&str) -> bool) -> Result<(String, SecretString)> {
    let mut secret = [0_u8; SECRET_BYTES];
    getrandom::fill(&mut secret)
        .map_err(|error| Error::Config(format!("the OS random source failed: {error}")))?;
    loop {
        let mut id_bytes = [0_u8; ID_BYTES];
        getrandom::fill(&mut id_bytes)
            .map_err(|error| Error::Config(format!("the OS random source failed: {error}")))?;
        let id = hex::encode(id_bytes);
        if !taken(&id) {
            let token = format!("{TOKEN_PREFIX}{id}_{}", base64url(&secret));
            return Ok((id, SecretString::from(token)));
        }
    }
}

fn token_id(presented: &str) -> Option<&str> {
    let rest = presented.strip_prefix(TOKEN_PREFIX)?;
    let (id, secret) = rest.split_once('_')?;
    let id_ok = id.len() == ID_BYTES * 2 && valid_id(id);
    let secret_ok = secret.len() == base64url_len(SECRET_BYTES)
        && secret
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    (id_ok && secret_ok).then_some(id)
}

fn valid_id(id: &str) -> bool {
    id.len() == ID_BYTES * 2
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest_of(text: &str) -> Digest32 {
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
