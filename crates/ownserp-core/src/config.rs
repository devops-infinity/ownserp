use std::any::TypeId;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::types::{ApiKeySource, PackTier, TimeFilter};

pub const KEYRING_SERVICE: &str = "ownserp";
pub const KEYRING_USER: &str = "serper-api-key";

const DEFAULT_BIND: &str = "127.0.0.1:8777";
const DEFAULT_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const MIN_BEARER_TOKEN_CHARS: usize = 32;
const MAX_BEARER_FILE_BYTES: u64 = 64 * 1024;
const BEARER_TOKENS_ENV: &str = "OWNSERP_BEARER_TOKENS";
const BEARER_TOKEN_FILE_ENV: &str = "OWNSERP_BEARER_TOKEN_FILE";
const REQUIRE_TOKEN_ENV: &str = "OWNSERP_REQUIRE_TOKEN";
const KEYCHAIN_DEADLINE: Duration = Duration::from_secs(5);

const REMOVED_VARIABLES: &[(&str, &str)] = &[
    ("OWN_SERPER_PROFILE", "OWNSERP_PROFILE"),
    ("OWN_SERPER_BIND", "OWNSERP_BIND"),
    ("OWN_SERPER_BEARER_TOKENS", "OWNSERP_BEARER_TOKENS"),
    ("OWN_SERPER_ALLOWED_HOSTS", "OWNSERP_ALLOWED_HOSTS"),
    ("OWN_SERPER_CACHE_TTL_SECS", "OWNSERP_CACHE_TTL_SECS"),
    ("OWN_SERPER_LEDGER_DIR", "OWNSERP_LEDGER_DIR"),
    (
        "OWN_SERPER_PER_CALL_CREDIT_CEILING",
        "OWNSERP_PER_CALL_CREDIT_CEILING",
    ),
    (
        "OWN_SERPER_SESSION_BUDGET_CREDITS",
        "OWNSERP_SESSION_BUDGET_CREDITS",
    ),
    ("OWN_SERPER_DEFAULT_FRESHNESS", "OWNSERP_DEFAULT_FRESHNESS"),
    (
        "OWN_SERPER_AUTO_RESOLVE_LINKS",
        "OWNSERP_AUTO_RESOLVE_LINKS",
    ),
    ("OWN_SERPER_LOG_FORMAT", "OWNSERP_LOG_FORMAT"),
    ("OWN_SERPER_IN_CONTAINER", "OWNSERP_IN_CONTAINER"),
    ("SERPER_USD_PER_1K", "OWNSERP_USD_PER_1K"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeychainDeletion {
    Removed,
    NoStoredKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeychainLookup {
    Stored,
    Empty,
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub http: Option<bool>,
    pub bind: Option<String>,
    pub profile: Option<PathBuf>,
    pub ledger_dir: Option<PathBuf>,
    pub pack: Option<PackTier>,
    pub cache_ttl_secs: Option<u64>,
    pub enable_batch: Option<bool>,
    pub bearer_token_file: Option<PathBuf>,
    pub require_token: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SettingSource {
    Default,
    Profile,
    Environment,
    Flag,
    Keychain,
    File,
    Fallback,
}

impl SettingSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Profile => "profile",
            Self::Environment => "environment",
            Self::Flag => "flag",
            Self::Keychain => "keychain",
            Self::File => "token file",
            Self::Fallback => "default, after a problem",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingRow {
    pub name: &'static str,
    pub value: String,
    pub source: SettingSource,
    pub set_by: Option<&'static str>,
    pub env_var: Option<&'static str>,
    pub profile_key: Option<&'static str>,
    pub flag: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

struct Knob {
    name: &'static str,
    env_var: Option<&'static str>,
    profile_key: Option<&'static str>,
    flag: Option<&'static str>,
}

const fn knob(
    name: &'static str,
    env_var: Option<&'static str>,
    profile_key: Option<&'static str>,
    flag: Option<&'static str>,
) -> Knob {
    Knob {
        name,
        env_var,
        profile_key,
        flag,
    }
}

const KNOBS: &[Knob] = &[
    knob("profile", Some("OWNSERP_PROFILE"), None, Some("--profile")),
    knob("api_key", Some("SERPER_API_KEY"), None, None),
    knob("http", None, Some("http"), Some("--http/--no-http")),
    knob("bind", Some("OWNSERP_BIND"), Some("bind"), Some("--bind")),
    knob(
        "bearer_token_file",
        Some(BEARER_TOKEN_FILE_ENV),
        None,
        Some("--bearer-token-file"),
    ),
    knob("bearer_tokens", Some(BEARER_TOKENS_ENV), None, None),
    knob(
        "require_token",
        Some(REQUIRE_TOKEN_ENV),
        Some("require_token"),
        Some("--require-token"),
    ),
    knob(
        "allowed_hosts",
        Some("OWNSERP_ALLOWED_HOSTS"),
        Some("allowed_hosts"),
        None,
    ),
    knob(
        "trusted_proxies",
        Some("OWNSERP_TRUSTED_PROXIES"),
        Some("trusted_proxies"),
        None,
    ),
    knob("pack", Some("OWNSERP_PACK"), Some("pack"), Some("--pack")),
    knob(
        "usd_per_1k",
        Some("OWNSERP_USD_PER_1K"),
        Some("usd_per_1k"),
        None,
    ),
    knob(
        "cache_ttl_secs",
        Some("OWNSERP_CACHE_TTL_SECS"),
        Some("cache_ttl_secs"),
        Some("--cache-ttl"),
    ),
    knob(
        "cache_max_bytes",
        Some("OWNSERP_CACHE_MAX_BYTES"),
        Some("cache_max_bytes"),
        None,
    ),
    knob(
        "ledger_dir",
        Some("OWNSERP_LEDGER_DIR"),
        Some("ledger_dir"),
        Some("--ledger-dir"),
    ),
    knob(
        "per_call_credit_ceiling",
        Some("OWNSERP_PER_CALL_CREDIT_CEILING"),
        Some("per_call_credit_ceiling"),
        None,
    ),
    knob(
        "session_budget_credits",
        Some("OWNSERP_SESSION_BUDGET_CREDITS"),
        Some("session_budget_credits"),
        None,
    ),
    knob(
        "enable_batch",
        Some("OWNSERP_ENABLE_BATCH"),
        Some("enable_batch"),
        Some("--enable-batch/--no-batch"),
    ),
    knob(
        "request_timeout_secs",
        Some("OWNSERP_REQUEST_TIMEOUT_SECS"),
        Some("request_timeout_secs"),
        None,
    ),
    knob(
        "default_freshness",
        Some("OWNSERP_DEFAULT_FRESHNESS"),
        Some("default_freshness"),
        None,
    ),
    knob(
        "auto_resolve_links",
        Some("OWNSERP_AUTO_RESOLVE_LINKS"),
        Some("auto_resolve_links"),
        None,
    ),
];

struct Resolver<'a> {
    tolerated: Option<&'a mut Vec<Error>>,
    sources: Vec<(&'static str, SettingSource)>,
    failed: Vec<&'static str>,
}

impl<'a> Resolver<'a> {
    fn new(tolerated: Option<&'a mut Vec<Error>>) -> Self {
        Self {
            tolerated,
            sources: Vec::new(),
            failed: Vec::new(),
        }
    }

    fn refuse(&mut self, name: &'static str, error: Error) -> Result<()> {
        match self.tolerated.as_deref_mut() {
            Some(problems) => {
                problems.push(error);
                self.failed.push(name);
                Ok(())
            }
            None => Err(error),
        }
    }

    fn tolerate<T>(&mut self, name: &'static str, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) => self.refuse(name, error).map(|()| None),
        }
    }

    fn record(&mut self, name: &'static str, source: SettingSource) {
        self.sources.push((name, source));
    }

    fn choose<T>(
        &mut self,
        name: &'static str,
        flag: Option<T>,
        env: Option<T>,
        profile: Option<T>,
    ) -> Option<T> {
        let (value, source) = match (flag, env, profile) {
            (Some(value), _, _) => (Some(value), SettingSource::Flag),
            (None, Some(value), _) => (Some(value), SettingSource::Environment),
            (None, None, Some(value)) => (Some(value), SettingSource::Profile),
            (None, None, None) => (None, SettingSource::Default),
        };
        self.record(name, source);
        value
    }

    fn mark_profile_defaults_as_fallback(&mut self) {
        if !self.failed.contains(&"profile") {
            return;
        }
        for knob in KNOBS.iter().filter(|knob| knob.profile_key.is_some()) {
            let defaulted = matches!(
                self.sources
                    .iter()
                    .rev()
                    .find(|(known, _)| *known == knob.name),
                None | Some((_, SettingSource::Default))
            );
            if defaulted && !self.failed.contains(&knob.name) {
                self.failed.push(knob.name);
            }
        }
    }

    fn origin(&self, name: &'static str) -> &'static str {
        let knob = KNOBS.iter().find(|knob| knob.name == name);
        let env_var = knob.and_then(|knob| knob.env_var);
        match self.sources.iter().rev().find(|(known, _)| *known == name) {
            Some((_, SettingSource::Environment)) => env_var.unwrap_or(name),
            _ => knob.and_then(|knob| knob.profile_key).unwrap_or(name),
        }
    }
}

#[derive(Clone)]
pub struct Settings {
    api_key: Option<SecretString>,
    api_key_source: ApiKeySource,
    api_key_error: Option<String>,
    http: bool,
    bind: String,
    bearer_tokens: Vec<(String, SecretString)>,
    bearer_token_file: Option<PathBuf>,
    ignored_token_variable: bool,
    require_token: bool,
    allowed_hosts: Option<Vec<String>>,
    trusted_proxies: Vec<IpNetwork>,
    pack: PackTier,
    usd_per_1k: Option<f64>,
    cache_ttl_secs: u64,
    cache_max_bytes: usize,
    ledger_dir: PathBuf,
    per_call_credit_ceiling: Option<u32>,
    session_budget_credits: Option<u64>,
    enable_batch: bool,
    request_timeout_secs: u64,
    default_freshness: Option<TimeFilter>,
    auto_resolve_links: bool,
    profile_path: Option<PathBuf>,
    removed_variables: Vec<(String, String)>,
    sources: Vec<(&'static str, SettingSource)>,
    failed: Vec<&'static str>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    #[serde(default = "profile_version", rename = "version")]
    _version: u32,
    pack: Option<PackTier>,
    usd_per_1k: Option<f64>,
    cache_ttl_secs: Option<u64>,
    cache_max_bytes: Option<usize>,
    ledger_dir: Option<PathBuf>,
    per_call_credit_ceiling: Option<u32>,
    session_budget_credits: Option<u64>,
    enable_batch: Option<bool>,
    http: Option<bool>,
    bind: Option<String>,
    require_token: Option<bool>,
    allowed_hosts: Option<Vec<String>>,
    trusted_proxies: Option<ProxyList>,
    request_timeout_secs: Option<u64>,
    #[serde(default, deserialize_with = "freshness_from_toml")]
    default_freshness: Option<TimeFilter>,
    auto_resolve_links: Option<bool>,
}

fn freshness_from_toml<'de, D>(deserializer: D) -> std::result::Result<Option<TimeFilter>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    raw.map(|name| {
        TimeFilter::from_name(&name).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "{name} is not hour, day, week, month, year, or all"
            ))
        })
    })
    .transpose()
}

impl Settings {
    pub fn load(overrides: Overrides) -> Result<Self> {
        Self::load_with(overrides, |name| std::env::var(name).ok())
    }

    pub fn load_with<F>(overrides: Overrides, env: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::load_with_keychain(overrides, env, keychain_get)
    }

    pub fn load_with_keychain<F, K>(overrides: Overrides, env: F, keychain: K) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
        K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
    {
        Self::build(overrides, &env, keychain, None)
    }

    pub fn ledger_dir_only(overrides: Overrides) -> Result<PathBuf> {
        Self::ledger_dir_only_with(overrides, |name| std::env::var(name).ok())
    }

    pub fn ledger_dir_only_with<F>(overrides: Overrides, env: F) -> Result<PathBuf>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut resolver = Resolver::new(None);
        if let Some(flag) = overrides.ledger_dir {
            return ledger_dir(&mut resolver, Some(flag), &env, None);
        }
        let (_, profile) = resolve_profile(&mut resolver, overrides.profile, &env)?;
        ledger_dir(&mut resolver, None, &env, profile.ledger_dir)
    }

    pub fn load_tolerant(overrides: Overrides) -> Result<(Self, Vec<String>)> {
        Self::load_tolerant_with(overrides, |name| std::env::var(name).ok())
    }

    pub fn load_tolerant_with<F>(overrides: Overrides, env: F) -> Result<(Self, Vec<String>)>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::load_tolerant_with_keychain(overrides, env, keychain_get)
    }

    pub fn load_tolerant_with_keychain<F, K>(
        overrides: Overrides,
        env: F,
        keychain: K,
    ) -> Result<(Self, Vec<String>)>
    where
        F: Fn(&str) -> Option<String>,
        K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
    {
        let mut problems = Vec::new();
        let settings = Self::build(overrides, &env, keychain, Some(&mut problems))?;
        Ok((settings, problems.iter().map(ToString::to_string).collect()))
    }

    fn build<F, K>(
        overrides: Overrides,
        env: &F,
        keychain: K,
        tolerated: Option<&mut Vec<Error>>,
    ) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
        K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
    {
        let mut resolver = Resolver::new(tolerated);
        let removed_variables = REMOVED_VARIABLES
            .iter()
            .filter(|(old, _)| env(old).is_some())
            .map(|(old, new)| ((*old).to_owned(), (*new).to_owned()))
            .collect();
        let (profile_path, profile) = resolve_profile(&mut resolver, overrides.profile, env)?;

        let (api_key, api_key_source, api_key_error) = match non_empty_env(env, "SERPER_API_KEY") {
            Some(value) => match resolver.tolerate("api_key", checked_key(value))? {
                Some(key) => (Some(key), ApiKeySource::Environment, None),
                None => (None, ApiKeySource::Missing, None),
            },
            None => match keychain_within(keychain, KEYCHAIN_DEADLINE) {
                Ok(Some(key)) => (Some(key), ApiKeySource::Keychain, None),
                Ok(None) => (None, ApiKeySource::Missing, None),
                Err(text) => (None, ApiKeySource::Missing, Some(text)),
            },
        };
        resolver.record(
            "api_key",
            match api_key_source {
                ApiKeySource::Environment => SettingSource::Environment,
                ApiKeySource::Keychain => SettingSource::Keychain,
                ApiKeySource::Missing => SettingSource::Default,
            },
        );

        let http = resolver
            .choose("http", overrides.http, None, profile.http)
            .unwrap_or(false);
        let bind = resolver
            .choose(
                "bind",
                overrides.bind,
                non_empty_env(env, "OWNSERP_BIND"),
                profile.bind,
            )
            .unwrap_or_else(|| DEFAULT_BIND.to_owned());

        let (bearer_token_file, bearer_tokens) =
            bearer_tokens(&mut resolver, overrides.bearer_token_file, env)?;
        let ignored_token_variable =
            bearer_token_file.is_some() && non_empty_env(env, BEARER_TOKENS_ENV).is_some();
        let require_env = resolver
            .tolerate("require_token", env_parse::<bool>(env, REQUIRE_TOKEN_ENV))?
            .flatten();
        let require_token = resolver
            .choose(
                "require_token",
                overrides.require_token,
                require_env,
                profile.require_token,
            )
            .unwrap_or(false);

        let env_hosts = env("OWNSERP_ALLOWED_HOSTS")
            .map(|raw| parse_host_list(&raw))
            .filter(|hosts| !hosts.is_empty());
        let profile_hosts = match (&env_hosts, profile.allowed_hosts) {
            (None, Some(hosts)) => {
                resolver.tolerate("allowed_hosts", clean_profile_hosts(hosts))?
            }
            _ => None,
        };
        let allowed_hosts = resolver.choose("allowed_hosts", None, env_hosts, profile_hosts);

        let trusted_proxies = trusted_proxies(&mut resolver, env, profile.trusted_proxies)?;

        let pack_env = resolver.tolerate("pack", env_pack(env))?.flatten();
        let pack = resolver
            .choose("pack", overrides.pack, pack_env, profile.pack)
            .unwrap_or_default();

        let usd_env = resolver
            .tolerate("usd_per_1k", env_parse::<f64>(env, "OWNSERP_USD_PER_1K"))?
            .flatten();
        let mut usd_per_1k = resolver.choose("usd_per_1k", None, usd_env, profile.usd_per_1k);
        if let Some(rate) = usd_per_1k
            && (!rate.is_finite() || rate < 0.0)
        {
            resolver.refuse(
                "usd_per_1k",
                Error::Config(format!(
                    "the USD rate {rate} is not a finite, non-negative number; set OWNSERP_USD_PER_1K or usd_per_1k"
                )),
            )?;
            usd_per_1k = None;
        }

        let cache_ttl_env = resolver
            .tolerate(
                "cache_ttl_secs",
                env_parse::<u64>(env, "OWNSERP_CACHE_TTL_SECS"),
            )?
            .flatten();
        let cache_ttl_secs = resolver
            .choose(
                "cache_ttl_secs",
                overrides.cache_ttl_secs,
                cache_ttl_env,
                profile.cache_ttl_secs,
            )
            .unwrap_or(0);

        let cache_bytes_env = resolver
            .tolerate(
                "cache_max_bytes",
                env_parse::<usize>(env, "OWNSERP_CACHE_MAX_BYTES"),
            )?
            .flatten();
        let mut cache_max_bytes = resolver
            .choose(
                "cache_max_bytes",
                None,
                cache_bytes_env,
                profile.cache_max_bytes,
            )
            .unwrap_or(DEFAULT_CACHE_MAX_BYTES);
        if cache_max_bytes > MAX_CACHE_BYTES {
            let origin = resolver.origin("cache_max_bytes");
            resolver.refuse(
                "cache_max_bytes",
                Error::Config(format!(
                    "{origin} is {cache_max_bytes}; the cap is {MAX_CACHE_BYTES} bytes (1 GiB)"
                )),
            )?;
            cache_max_bytes = DEFAULT_CACHE_MAX_BYTES;
        }

        let ledger_dir = ledger_dir(&mut resolver, overrides.ledger_dir, env, profile.ledger_dir)?;

        let ceiling_env = resolver
            .tolerate(
                "per_call_credit_ceiling",
                env_parse::<u32>(env, "OWNSERP_PER_CALL_CREDIT_CEILING"),
            )?
            .flatten();
        let per_call_credit_ceiling = resolver.choose(
            "per_call_credit_ceiling",
            None,
            ceiling_env,
            profile.per_call_credit_ceiling,
        );
        let budget_env = resolver
            .tolerate(
                "session_budget_credits",
                env_parse::<u64>(env, "OWNSERP_SESSION_BUDGET_CREDITS"),
            )?
            .flatten();
        let session_budget_credits = resolver.choose(
            "session_budget_credits",
            None,
            budget_env,
            profile.session_budget_credits,
        );

        let batch_env = resolver
            .tolerate(
                "enable_batch",
                env_parse::<bool>(env, "OWNSERP_ENABLE_BATCH"),
            )?
            .flatten();
        let enable_batch = resolver
            .choose(
                "enable_batch",
                overrides.enable_batch,
                batch_env,
                profile.enable_batch,
            )
            .unwrap_or(false);

        let timeout_env = resolver
            .tolerate(
                "request_timeout_secs",
                env_parse::<u64>(env, "OWNSERP_REQUEST_TIMEOUT_SECS"),
            )?
            .flatten();
        let mut request_timeout_secs = resolver
            .choose(
                "request_timeout_secs",
                None,
                timeout_env,
                profile.request_timeout_secs,
            )
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS);
        if !(1..=MAX_REQUEST_TIMEOUT_SECS).contains(&request_timeout_secs) {
            let origin = resolver.origin("request_timeout_secs");
            resolver.refuse(
                "request_timeout_secs",
                Error::Config(format!(
                    "{origin} is {request_timeout_secs}; use 1 to {MAX_REQUEST_TIMEOUT_SECS}"
                )),
            )?;
            request_timeout_secs = DEFAULT_REQUEST_TIMEOUT_SECS;
        }

        let freshness_env = match non_empty_env(env, "OWNSERP_DEFAULT_FRESHNESS") {
            Some(raw) => resolver
                .tolerate(
                    "default_freshness",
                    TimeFilter::from_name(&raw).ok_or_else(|| {
                        Error::Config(format!(
                            "OWNSERP_DEFAULT_FRESHNESS is {raw}; use hour, day, week, month, year, or all"
                        ))
                    }),
                )?,
            None => None,
        };
        let default_freshness = match resolver.choose(
            "default_freshness",
            None,
            freshness_env,
            profile.default_freshness,
        ) {
            None => Some(TimeFilter::Year),
            Some(TimeFilter::All) => None,
            Some(filter) => Some(filter),
        };

        let auto_resolve_env = resolver
            .tolerate(
                "auto_resolve_links",
                env_parse::<bool>(env, "OWNSERP_AUTO_RESOLVE_LINKS"),
            )?
            .flatten();
        let auto_resolve_links = resolver
            .choose(
                "auto_resolve_links",
                None,
                auto_resolve_env,
                profile.auto_resolve_links,
            )
            .unwrap_or(true);

        resolver.mark_profile_defaults_as_fallback();

        Ok(Self {
            api_key,
            api_key_source,
            api_key_error,
            http,
            bind,
            bearer_tokens,
            bearer_token_file,
            ignored_token_variable,
            require_token,
            allowed_hosts,
            trusted_proxies,
            pack,
            usd_per_1k,
            cache_ttl_secs,
            cache_max_bytes,
            ledger_dir,
            per_call_credit_ceiling,
            session_budget_credits,
            enable_batch,
            request_timeout_secs,
            default_freshness,
            auto_resolve_links,
            profile_path,
            removed_variables,
            sources: resolver.sources,
            failed: resolver.failed,
        })
    }

    pub fn removed_variables(&self) -> Vec<(String, String)> {
        self.removed_variables.clone()
    }

    pub fn api_key(&self) -> Option<&SecretString> {
        self.api_key.as_ref()
    }

    pub fn require_api_key(&self) -> Result<&SecretString> {
        self.api_key.as_ref().ok_or_else(|| Error::MissingApiKey {
            cause: self.api_key_error.clone(),
        })
    }

    pub const fn api_key_source(&self) -> ApiKeySource {
        self.api_key_source
    }

    pub fn api_key_error(&self) -> Option<&str> {
        self.api_key_error.as_deref()
    }

    pub fn http(&self) -> bool {
        self.http
    }

    pub fn bind(&self) -> &str {
        &self.bind
    }

    pub fn bearer_tokens(&self) -> &[(String, SecretString)] {
        &self.bearer_tokens
    }

    pub fn bearer_token_file(&self) -> Option<&Path> {
        self.bearer_token_file.as_deref()
    }

    pub fn require_token(&self) -> bool {
        self.require_token
    }

    pub fn allowed_hosts(&self) -> Option<&[String]> {
        self.allowed_hosts.as_deref()
    }

    pub(crate) fn trusted_proxies(&self) -> &[IpNetwork] {
        &self.trusted_proxies
    }

    pub fn pack(&self) -> PackTier {
        self.pack
    }

    pub fn usd_per_1k(&self) -> Option<f64> {
        self.usd_per_1k
    }

    pub fn cache_ttl_secs(&self) -> u64 {
        self.cache_ttl_secs
    }

    pub fn cache_max_bytes(&self) -> usize {
        self.cache_max_bytes
    }

    pub fn ledger_dir(&self) -> &Path {
        &self.ledger_dir
    }

    pub fn per_call_credit_ceiling(&self) -> Option<u32> {
        self.per_call_credit_ceiling
    }

    pub fn session_budget_credits(&self) -> Option<u64> {
        self.session_budget_credits
    }

    pub fn spending_is_capped(&self) -> bool {
        self.session_budget_credits.is_some() || self.per_call_credit_ceiling.is_some()
    }

    pub fn enable_batch(&self) -> bool {
        self.enable_batch
    }

    pub fn request_timeout_secs(&self) -> u64 {
        self.request_timeout_secs
    }

    pub fn default_freshness(&self) -> Option<TimeFilter> {
        self.default_freshness
    }

    pub fn auto_resolve_links(&self) -> bool {
        self.auto_resolve_links
    }

    pub fn profile_path(&self) -> Option<&Path> {
        self.profile_path.as_deref()
    }

    pub fn masked_key(&self) -> String {
        match self.api_key.as_ref() {
            Some(key) => mask(key.expose_secret()),
            None => "<unset>".to_owned(),
        }
    }

    pub fn source(&self, name: &str) -> SettingSource {
        if self.failed.contains(&name) {
            return SettingSource::Fallback;
        }
        self.sources
            .iter()
            .rev()
            .find(|(known, _)| *known == name)
            .map_or(SettingSource::Default, |(_, source)| *source)
    }

    pub fn describe(&self) -> Vec<SettingRow> {
        KNOBS
            .iter()
            .map(|knob| {
                let source = self.source(knob.name);
                let set_by = match source {
                    SettingSource::Environment => knob.env_var,
                    SettingSource::Profile => knob.profile_key,
                    SettingSource::Flag => knob.flag,
                    SettingSource::File => Some("bearer_token_file"),
                    SettingSource::Default | SettingSource::Keychain | SettingSource::Fallback => {
                        None
                    }
                };
                SettingRow {
                    name: knob.name,
                    value: self.display_value(knob.name),
                    source,
                    set_by,
                    env_var: knob.env_var,
                    profile_key: knob.profile_key,
                    flag: knob.flag,
                    note: self.note(knob.name),
                }
            })
            .collect()
    }

    fn note(&self, name: &str) -> Option<String> {
        match name {
            "bearer_tokens" if self.ignored_token_variable => Some(format!(
                "{BEARER_TOKENS_ENV} is set and ignored, because the bearer token file is in use"
            )),
            _ => None,
        }
    }

    fn set_by(&self, name: &'static str) -> &'static str {
        let knob = KNOBS.iter().find(|knob| knob.name == name);
        let chosen = match self.source(name) {
            SettingSource::Environment => knob.and_then(|knob| knob.env_var),
            SettingSource::Profile => knob.and_then(|knob| knob.profile_key),
            SettingSource::Flag => knob.and_then(|knob| knob.flag),
            SettingSource::Default
            | SettingSource::Keychain
            | SettingSource::File
            | SettingSource::Fallback => None,
        };
        chosen.unwrap_or(name)
    }

    fn display_value(&self, name: &str) -> String {
        let unset = || "<unset>".to_owned();
        match name {
            "profile" => self.profile_path.as_deref().map_or_else(
                || "<none>".to_owned(),
                |path| {
                    let state = if path.exists() { "" } else { " (not present)" };
                    format!("{}{state}", path.display())
                },
            ),
            "api_key" => self.masked_key(),
            "http" => self.http.to_string(),
            "bind" => self.bind.clone(),
            "bearer_token_file" => self
                .bearer_token_file
                .as_deref()
                .map_or_else(|| "<none>".to_owned(), |path| path.display().to_string()),
            "bearer_tokens" if self.bearer_tokens.is_empty() => "<none>".to_owned(),
            "bearer_tokens" => self
                .bearer_tokens
                .iter()
                .map(|(token_name, _)| token_name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            "require_token" => self.require_token.to_string(),
            "allowed_hosts" => self.allowed_hosts.as_deref().map_or_else(
                || "<from the bind address>".to_owned(),
                |hosts| hosts.join(", "),
            ),
            "trusted_proxies" if self.trusted_proxies.is_empty() => "<none>".to_owned(),
            "trusted_proxies" => self
                .trusted_proxies
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            "pack" => pack_name(self.pack).to_owned(),
            "usd_per_1k" => self.usd_per_1k.map_or_else(
                || match self.pack.usd_per_1k() {
                    Some(rate) => format!(
                        "<unset; the {} pack rate ${rate:.2} applies>",
                        pack_name(self.pack)
                    ),
                    None => "<unset; set OWNSERP_USD_PER_1K for the custom pack>".to_owned(),
                },
                |rate| rate.to_string(),
            ),
            "cache_ttl_secs" => self.cache_ttl_secs.to_string(),
            "cache_max_bytes" => self.cache_max_bytes.to_string(),
            "ledger_dir" if self.ledger_dir.as_os_str().is_empty() => "<unresolved>".to_owned(),
            "ledger_dir" => self.ledger_dir.display().to_string(),
            "per_call_credit_ceiling" => self
                .per_call_credit_ceiling
                .map_or_else(unset, |value| value.to_string()),
            "session_budget_credits" => self
                .session_budget_credits
                .map_or_else(unset, |value| value.to_string()),
            "enable_batch" => self.enable_batch.to_string(),
            "request_timeout_secs" => self.request_timeout_secs.to_string(),
            "default_freshness" => self
                .default_freshness
                .map_or("all", TimeFilter::name)
                .to_owned(),
            "auto_resolve_links" => self.auto_resolve_links.to_string(),
            _ => unset(),
        }
    }

    pub fn serve_refusals(&self) -> Vec<Error> {
        if self.http {
            self.http_refusals()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn http_refusals(&self) -> Vec<Error> {
        let mut refusals = Vec::new();
        if self.bearer_tokens.is_empty() {
            let remedy = match &self.bearer_token_file {
                Some(path) => format!(
                    "the bearer token file {} gave no token; fix the problem reported for it, or add a name:token line to it",
                    path.display()
                ),
                None => format!(
                    "set {BEARER_TOKENS_ENV}, {BEARER_TOKEN_FILE_ENV}, or serve --bearer-token-file"
                ),
            };
            if !bind_is_loopback(&self.bind) {
                refusals.push(Error::Config(format!(
                    "bind {} reaches beyond this machine, so the server needs a bearer token; {remedy}",
                    self.bind
                )));
            } else if self.require_token {
                refusals.push(Error::Config(format!(
                    "{} is set and no bearer token is configured; {remedy}",
                    self.set_by("require_token")
                )));
            }
        }
        for (name, token) in &self.bearer_tokens {
            let token = token.expose_secret();
            if token.chars().count() < MIN_BEARER_TOKEN_CHARS {
                refusals.push(Error::Config(format!(
                    "bearer token {name} is shorter than {MIN_BEARER_TOKEN_CHARS} characters; use a random value from a password manager"
                )));
            } else if !token
                .chars()
                .all(|character| ('\u{21}'..='\u{7e}').contains(&character))
            {
                refusals.push(Error::Config(format!(
                    "bearer token {name} has a character outside the printable ASCII range 0x21 to 0x7E; a header value cannot carry it"
                )));
            }
        }
        refusals
    }
}

pub fn parse_pack_name(raw: &str) -> Option<PackTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "starter" => Some(PackTier::Starter),
        "standard" => Some(PackTier::Standard),
        "scale" => Some(PackTier::Scale),
        "ultimate" => Some(PackTier::Ultimate),
        "custom" => Some(PackTier::Custom),
        _ => None,
    }
}

const fn pack_name(pack: PackTier) -> &'static str {
    match pack {
        PackTier::Starter => "starter",
        PackTier::Standard => "standard",
        PackTier::Scale => "scale",
        PackTier::Ultimate => "ultimate",
        PackTier::Custom => "custom",
    }
}

fn env_pack(env: &impl Fn(&str) -> Option<String>) -> Result<Option<PackTier>> {
    let Some(raw) = non_empty_env(env, "OWNSERP_PACK") else {
        return Ok(None);
    };
    parse_pack_name(&raw).map(Some).ok_or_else(|| {
        Error::Config(format!(
            "OWNSERP_PACK is {raw:?}; use starter, standard, scale, ultimate, or custom"
        ))
    })
}

fn checked_key(value: String) -> Result<SecretString> {
    match key_shape_error(&value) {
        Some(problem) => Err(Error::Config(problem)),
        None => Ok(SecretString::from(value)),
    }
}

pub(crate) fn bind_host(bind: &str) -> &str {
    let bind = bind.trim();
    if let Some(rest) = bind.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    if bind.parse::<IpAddr>().is_ok() {
        return bind;
    }
    bind.rsplit_once(':').map_or(bind, |(host, _)| host)
}

pub fn bind_is_loopback(bind: &str) -> bool {
    let trimmed = bind.trim();
    if let Ok(address) = trimmed.parse::<SocketAddr>() {
        return address.ip().to_canonical().is_loopback();
    }
    let host = bind_host(trimmed);
    match host.parse::<IpAddr>() {
        Ok(address) => address.to_canonical().is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

fn resolve_profile(
    resolver: &mut Resolver<'_>,
    flag: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(Option<PathBuf>, Profile)> {
    let profile_env = non_empty_env(env, "OWNSERP_PROFILE").map(PathBuf::from);
    let requested = resolver.choose("profile", flag, profile_env, None);
    let requested_given = requested.is_some();
    let path = match requested {
        Some(path) => Some(path),
        None => config_dir_from(env).map(|dir| dir.join("profile.toml")),
    };
    let profile = resolver
        .tolerate("profile", load_profile(path.as_deref(), requested_given))?
        .unwrap_or_default();
    Ok((path, profile))
}

fn load_profile(path: Option<&Path>, requested: bool) -> Result<Profile> {
    let Some(path) = path else {
        return Ok(Profile::default());
    };
    let present = match path.try_exists() {
        Ok(found) => found,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot check profile {}: {error}",
                path.display()
            )));
        }
    };
    if present || std::fs::symlink_metadata(path).is_ok() {
        read_profile(path)
    } else if requested {
        Err(Error::Config(format!(
            "profile {} does not exist; fix --profile or OWNSERP_PROFILE",
            path.display()
        )))
    } else {
        Ok(Profile::default())
    }
}

type BearerTokens = Vec<(String, SecretString)>;

fn bearer_tokens(
    resolver: &mut Resolver<'_>,
    flag_file: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(Option<PathBuf>, BearerTokens)> {
    let env_file = non_empty_env(env, BEARER_TOKEN_FILE_ENV).map(PathBuf::from);
    let label_base = if flag_file.is_some() {
        "--bearer-token-file"
    } else {
        BEARER_TOKEN_FILE_ENV
    };
    let file = resolver.choose("bearer_token_file", flag_file, env_file, None);
    if let Some(path) = file {
        resolver.record("bearer_tokens", SettingSource::File);
        let label = format!("{label_base} {}", path.display());
        let tokens = resolver
            .tolerate(
                "bearer_tokens",
                read_token_file(&path, &label).and_then(|raw| parse_bearer_tokens(&label, &raw)),
            )?
            .unwrap_or_default();
        return Ok((Some(path), tokens));
    }
    let Some(raw) = non_empty_env(env, BEARER_TOKENS_ENV) else {
        resolver.record("bearer_tokens", SettingSource::Default);
        return Ok((None, Vec::new()));
    };
    resolver.record("bearer_tokens", SettingSource::Environment);
    let tokens = resolver
        .tolerate(
            "bearer_tokens",
            parse_bearer_tokens(BEARER_TOKENS_ENV, &raw),
        )?
        .unwrap_or_default();
    Ok((None, tokens))
}

fn read_token_file(path: &Path, label: &str) -> Result<String> {
    use std::io::Read as _;

    let refused = |reason: String| Error::Config(format!("{label} {reason}"));
    let link = std::fs::symlink_metadata(path)
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    if link.file_type().is_symlink() {
        return Err(refused(
            "is a symbolic link; point the setting at the real file".to_owned(),
        ));
    }
    if !link.is_file() {
        return Err(refused("is not a regular file".to_owned()));
    }
    let file = std::fs::File::open(path)
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    let metadata = file
        .metadata()
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    if !same_file(&link, &metadata) {
        return Err(refused(
            "changed while it was opened; check who else writes to it".to_owned(),
        ));
    }
    if file_shared_with_others(&metadata) {
        return Err(refused(
            "is readable or writable by the group or other users; run chmod 600 on it".to_owned(),
        ));
    }
    if let Some(reason) = owner_problem(&metadata, path) {
        return Err(refused(reason));
    }
    if metadata.len() > MAX_BEARER_FILE_BYTES {
        return Err(refused(format!(
            "is larger than {MAX_BEARER_FILE_BYTES} bytes"
        )));
    }
    let mut raw = String::new();
    file.take(MAX_BEARER_FILE_BYTES.saturating_add(1))
        .read_to_string(&mut raw)
        .map_err(|error| refused(format!("cannot be read: {}", error.kind())))?;
    if raw.len() as u64 > MAX_BEARER_FILE_BYTES {
        return Err(refused(format!(
            "grew past {MAX_BEARER_FILE_BYTES} bytes while it was read"
        )));
    }
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join(","))
}

#[cfg(unix)]
fn same_file(first: &std::fs::Metadata, second: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    first.dev() == second.dev() && first.ino() == second.ino()
}

#[cfg(not(unix))]
fn same_file(_first: &std::fs::Metadata, _second: &std::fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
pub(crate) fn file_shared_with_others(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o077 != 0
}

#[cfg(not(unix))]
pub(crate) fn file_shared_with_others(_metadata: &std::fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn owner_problem(metadata: &std::fs::Metadata, _path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    (metadata.uid() != effective_uid())
        .then(|| "is owned by another user; chown it to the user that runs ownserp".to_owned())
}

#[cfg(not(unix))]
fn owner_problem(_metadata: &std::fs::Metadata, path: &Path) -> Option<String> {
    tracing::warn!(
        path = %path.display(),
        "this platform does not let ownserp check the bearer token file permissions or owner; keep it in a folder only you can read"
    );
    None
}

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn trusted_proxies(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<ProxyList>,
) -> Result<Vec<IpNetwork>> {
    let parsed = match non_empty_env(env, "OWNSERP_TRUSTED_PROXIES") {
        Some(raw) => {
            resolver.record("trusted_proxies", SettingSource::Environment);
            parse_networks("OWNSERP_TRUSTED_PROXIES", raw.split(','))
        }
        None => match &profile {
            Some(ProxyList::Joined(raw)) => {
                resolver.record("trusted_proxies", SettingSource::Profile);
                parse_networks("trusted_proxies", raw.split(','))
            }
            Some(ProxyList::Entries(entries)) => {
                resolver.record("trusted_proxies", SettingSource::Profile);
                parse_networks("trusted_proxies", entries.iter().map(String::as_str))
            }
            None => {
                resolver.record("trusted_proxies", SettingSource::Default);
                Ok(Vec::new())
            }
        },
    };
    Ok(resolver
        .tolerate("trusted_proxies", parsed)?
        .unwrap_or_default())
}

fn ledger_dir(
    resolver: &mut Resolver<'_>,
    flag: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<PathBuf>,
) -> Result<PathBuf> {
    let default = || data_dir_from(env).map(|dir| dir.join("ledger"));
    let chosen = resolver.choose(
        "ledger_dir",
        flag,
        non_empty_env(env, "OWNSERP_LEDGER_DIR").map(PathBuf::from),
        profile,
    );
    let dir = match chosen {
        Some(dir) => dir,
        None => match default() {
            Some(dir) => dir,
            None => {
                resolver.refuse(
                    "ledger_dir",
                    Error::Config(
                        "no absolute base directory for the default ledger; set HOME, XDG_CONFIG_HOME, or XDG_DATA_HOME, or pass an explicit ledger directory"
                            .to_owned(),
                    ),
                )?;
                return Ok(PathBuf::new());
            }
        },
    };
    if !dir.is_absolute() {
        resolver.refuse(
            "ledger_dir",
            Error::Config(format!(
                "ledger_dir {} must be an absolute path",
                dir.display()
            )),
        )?;
        return Ok(default().unwrap_or_default());
    }
    Ok(dir)
}

pub fn mask(secret: &str) -> String {
    let count = secret.chars().count();
    if count <= 4 {
        return "****".to_owned();
    }
    let tail: String = secret.chars().skip(count.saturating_sub(4)).collect();
    format!("****{tail}")
}

fn env_parse<T: std::str::FromStr>(
    env: &impl Fn(&str) -> Option<String>,
    name: &str,
) -> Result<Option<T>> {
    let Some(raw) = env(name) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse::<T>().map(Some).map_err(|_| {
        Error::Config(format!(
            "{name} is set to {trimmed:?}, which is not a valid {}",
            std::any::type_name::<T>()
        ))
    })
}

fn non_empty_env(env: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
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

fn parse_host_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn clean_profile_hosts(hosts: Vec<String>) -> Result<Vec<String>> {
    let cleaned: Vec<String> = hosts
        .iter()
        .map(|host| host.trim())
        .filter(|host| !host.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if cleaned.is_empty() {
        return Err(Error::Config(
            "allowed_hosts holds no host after trimming; name at least one host or remove the key"
                .to_owned(),
        ));
    }
    Ok(cleaned)
}

const MAX_TOKEN_NAME_CHARS: usize = 32;

fn parse_bearer_tokens(source: &str, raw: &str) -> Result<Vec<(String, SecretString)>> {
    let mut tokens: Vec<(String, SecretString)> = Vec::new();
    let entries = raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty());
    for (index, entry) in entries.enumerate() {
        let position = index + 1;
        let Some((name, token)) = entry.split_once(':') else {
            return Err(Error::Config(format!(
                "{source} entry {position} has no name; write every entry as name:token, for example ci:<token>"
            )));
        };
        let name = name.trim();
        if !valid_token_name(name) {
            return Err(Error::Config(format!(
                "{source} entry {position} has a name that is not 1 to {MAX_TOKEN_NAME_CHARS} characters of a-z, 0-9, _ and -; write every entry as name:token"
            )));
        }
        if tokens.iter().any(|(known, _)| known == name) {
            return Err(Error::Config(format!(
                "{source} names {name} more than once; give every token its own name"
            )));
        }
        let token = token.trim();
        if token.is_empty() {
            return Err(Error::Config(format!(
                "{source} entry {name} has no token after the colon"
            )));
        }
        if let Some((other, _)) = tokens
            .iter()
            .find(|(_, known)| known.expose_secret() == token)
        {
            return Err(Error::Config(format!(
                "{source} gives {name} the same token as {other}; give every name its own token"
            )));
        }
        tokens.push((name.to_owned(), SecretString::from(token)));
    }
    Ok(tokens)
}

fn valid_token_name(name: &str) -> bool {
    (1..=MAX_TOKEN_NAME_CHARS).contains(&name.chars().count())
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-')
        })
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ProxyList {
    Joined(String),
    Entries(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IpNetwork {
    network: IpAddr,
    prefix: u8,
}

impl IpNetwork {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address.trim(), Some(prefix.trim())),
            None => (text.trim(), None),
        };
        let parsed: IpAddr = address.parse().ok()?;
        let full = if parsed.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix.parse::<u8>().ok().filter(|prefix| *prefix <= full)?,
            None => full,
        };
        match parsed {
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => prefix.checked_sub(96).map(|prefix| Self {
                    network: IpAddr::V4(v4),
                    prefix,
                }),
                None => Some(Self {
                    network: parsed,
                    prefix,
                }),
            },
            IpAddr::V4(_) => Some(Self {
                network: parsed,
                prefix,
            }),
        }
    }

    pub(crate) fn contains(&self, address: IpAddr) -> bool {
        match (self.network, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(network) & mask == u32::from(address) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(network) & mask == u128::from(address) & mask
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for IpNetwork {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}/{}", self.network, self.prefix)
    }
}

fn parse_networks<'a>(
    source: &str,
    entries: impl Iterator<Item = &'a str>,
) -> Result<Vec<IpNetwork>> {
    entries
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            IpNetwork::parse(entry).ok_or_else(|| {
                Error::Config(format!(
                    "{source} entry {entry:?} is not an IP address or a CIDR range such as 10.0.0.0/8 or fd00::/8"
                ))
            })
        })
        .collect()
}

const fn profile_version() -> u32 {
    1
}

const MAX_PROFILE_BYTES: u64 = 64 * 1024;
const MAX_CACHE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_REQUEST_TIMEOUT_SECS: u64 = 600;

fn key_shape_error(key: &str) -> Option<String> {
    if key.chars().count() > 512 {
        return Some(
            "SERPER_API_KEY is longer than 512 characters; copy the key from https://serper.dev/api-keys again"
                .to_owned(),
        );
    }
    if key
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Some(
            "SERPER_API_KEY holds whitespace or a control character; quote the value or copy the key again"
                .to_owned(),
        );
    }
    None
}

fn read_profile(path: &Path) -> Result<Profile> {
    use std::io::Read as _;

    let metadata = std::fs::metadata(path).map_err(|error| {
        Error::Config(format!(
            "cannot inspect profile {}: {error}; fix its permissions or remove it",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(Error::Config(format!(
            "profile {} is not a regular file; replace it with a TOML file or remove it",
            path.display()
        )));
    }
    if metadata.len() > MAX_PROFILE_BYTES {
        return Err(Error::Config(format!(
            "profile {} is {} bytes, above the {MAX_PROFILE_BYTES} byte cap; shorten it",
            path.display(),
            metadata.len()
        )));
    }
    let file = std::fs::File::open(path).map_err(|error| {
        Error::Config(format!(
            "cannot read profile {}: {error}; fix its permissions or remove it",
            path.display()
        ))
    })?;
    let mut raw = String::new();
    file.take(MAX_PROFILE_BYTES.saturating_add(1))
        .read_to_string(&mut raw)
        .map_err(|error| {
            Error::Config(format!(
                "cannot read profile {}: {error}; fix its permissions or remove it",
                path.display()
            ))
        })?;
    if raw.len() as u64 > MAX_PROFILE_BYTES {
        return Err(Error::Config(format!(
            "profile {} grew past the {MAX_PROFILE_BYTES} byte cap while it was read; shorten it",
            path.display()
        )));
    }
    let table: toml::Table = toml::from_str(&raw)
        .map_err(|error| Error::Config(format!("profile {}: {error}", path.display())))?;
    if let Some(toml::Value::Integer(version)) = table.get("version")
        && *version > 1
    {
        return Err(Error::Config(format!(
            "{} is version {version}, newer than this binary supports (1); upgrade ownserp or set version = 1",
            path.display()
        )));
    }
    toml::from_str::<Profile>(&raw)
        .map_err(|error| Error::Config(format!("profile {}: {error}", path.display())))
}

pub fn default_config_dir() -> PathBuf {
    config_dir_from(&environment_value).unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_data_dir() -> PathBuf {
    data_dir_from(&environment_value).unwrap_or_else(|| PathBuf::from("."))
}

fn config_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    base_dir(env, "XDG_CONFIG_HOME", ".config", "APPDATA").map(|base| base.join("ownserp"))
}

fn data_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    base_dir(env, "XDG_DATA_HOME", ".local/share", "LOCALAPPDATA").map(|base| base.join("ownserp"))
}

fn environment_value(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn base_dir(
    env: &impl Fn(&str) -> Option<String>,
    variable: &str,
    fallback: &str,
    windows_variable: &str,
) -> Option<PathBuf> {
    if let Some(path) = env(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(path);
    }
    if let Some(home) = env("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(home.join(fallback));
    }
    #[cfg(windows)]
    if let Some(path) = env(windows_variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(path);
    }
    #[cfg(not(windows))]
    let _ = windows_variable;
    None
}

pub fn keychain_get() -> Result<Option<SecretString>> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|error| Error::keychain("using the OS keychain", error))?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(SecretString::from(secret))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(Error::keychain("using the OS keychain", error)),
    }
}

pub fn keychain_set(secret: &SecretString) -> Result<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|error| Error::keychain("using the OS keychain", error))?;
    entry
        .set_password(secret.expose_secret())
        .map_err(|error| Error::keychain("using the OS keychain", error))
}

pub fn keychain_delete() -> Result<KeychainDeletion> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|error| Error::keychain("using the OS keychain", error))?;
    match entry.delete_credential() {
        Ok(()) => Ok(KeychainDeletion::Removed),
        Err(keyring::Error::NoEntry) => Ok(KeychainDeletion::NoStoredKey),
        Err(error) => Err(Error::keychain("using the OS keychain", error)),
    }
}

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

static ABANDONED_READERS: Mutex<Vec<(TypeId, u64)>> = Mutex::new(Vec::new());
static NEXT_READER_ID: AtomicU64 = AtomicU64::new(0);

fn abandoned_readers() -> MutexGuard<'static, Vec<(TypeId, u64)>> {
    ABANDONED_READERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

struct ReaderExit {
    id: u64,
    finished: Arc<AtomicBool>,
}

impl Drop for ReaderExit {
    fn drop(&mut self) {
        let mut readers = abandoned_readers();
        self.finished.store(true, Ordering::Release);
        readers.retain(|(_, id)| *id != self.id);
    }
}

fn keychain_within<K>(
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
    // Gated per reader type, so an injected test reader never blocks the OS keychain gate.
    let source = TypeId::of::<K>();
    if abandoned_readers()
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
            let mut readers = abandoned_readers();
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

impl std::fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Settings")
            .field(
                "api_key",
                &if self.api_key.is_some() {
                    "<set>"
                } else {
                    "<unset>"
                },
            )
            .field("api_key_source", &self.api_key_source)
            .field("api_key_error", &self.api_key_error)
            .field("http", &self.http)
            .field("bind", &self.bind)
            .field("bearer_tokens", &self.bearer_tokens.len())
            .field("bearer_token_file", &self.bearer_token_file)
            .field("require_token", &self.require_token)
            .field("allowed_hosts", &self.allowed_hosts)
            .field(
                "trusted_proxies",
                &self
                    .trusted_proxies
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
            )
            .field("pack", &self.pack)
            .field("usd_per_1k", &self.usd_per_1k)
            .field("cache_ttl_secs", &self.cache_ttl_secs)
            .field("cache_max_bytes", &self.cache_max_bytes)
            .field("ledger_dir", &self.ledger_dir)
            .field("per_call_credit_ceiling", &self.per_call_credit_ceiling)
            .field("session_budget_credits", &self.session_budget_credits)
            .field("enable_batch", &self.enable_batch)
            .field("request_timeout_secs", &self.request_timeout_secs)
            .field("default_freshness", &self.default_freshness)
            .field("auto_resolve_links", &self.auto_resolve_links)
            .field("profile_path", &self.profile_path)
            .field("removed_variables", &self.removed_variables)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn profile_file(label: &str, body: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ownserp-config-{}-{label}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("profile.toml");
        std::fs::write(&path, body).expect("profile");
        path
    }

    fn load(
        label: &str,
        body: &str,
        pairs: &[(&str, &str)],
        overrides: Overrides,
    ) -> Result<Settings> {
        let map = environment(pairs);
        Settings::load_with(
            Overrides {
                profile: Some(profile_file(label, body)),
                ..overrides
            },
            |name| map.get(name).cloned(),
        )
    }

    fn base_overrides() -> Overrides {
        Overrides {
            ledger_dir: Some(std::env::temp_dir().join("ownserp-config-ledger")),
            cache_ttl_secs: Some(0),
            ..Overrides::default()
        }
    }

    #[test]
    fn a_search_keeps_a_year_of_freshness_unless_told_otherwise() {
        let settings = load("freshness-default", "", &[], base_overrides()).expect("settings");
        assert_eq!(settings.default_freshness(), Some(TimeFilter::Year));

        let env_set = load(
            "freshness-env",
            "",
            &[("OWNSERP_DEFAULT_FRESHNESS", "month")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(env_set.default_freshness(), Some(TimeFilter::Month));

        let profile_set = load(
            "freshness-profile",
            "default_freshness = \"week\"\n",
            &[],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(profile_set.default_freshness(), Some(TimeFilter::Week));

        let off = load(
            "freshness-off",
            "default_freshness = \"all\"\n",
            &[],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(off.default_freshness(), None);

        let bad = load(
            "freshness-bad",
            "",
            &[("OWNSERP_DEFAULT_FRESHNESS", "decade")],
            base_overrides(),
        );
        assert!(bad.is_err());
    }

    #[test]
    fn the_environment_beats_the_profile_for_bind() {
        let settings = load(
            "bind",
            "bind = \"127.0.0.1:1111\"\n",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_BIND", "127.0.0.1:2222"),
            ],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(settings.bind(), "127.0.0.1:2222");
    }

    #[test]
    fn an_absent_variable_falls_back_to_the_profile() {
        let settings = load(
            "ttl",
            "cache_ttl_secs = 30\n",
            &[("SERPER_API_KEY", "test-key")],
            Overrides {
                cache_ttl_secs: None,
                ..base_overrides()
            },
        )
        .expect("settings");
        assert_eq!(settings.cache_ttl_secs(), 30);
    }

    #[test]
    fn the_usd_override_reads_from_the_environment() {
        let settings = load(
            "usd",
            "",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_USD_PER_1K", "0.42"),
            ],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(settings.usd_per_1k(), Some(0.42));
    }

    #[test]
    fn an_explicit_profile_that_is_missing_is_refused() {
        let map = environment(&[("SERPER_API_KEY", "test-key")]);
        let error = Settings::load_with(
            Overrides {
                profile: Some(
                    std::env::temp_dir().join("ownserp-profile-missing-do-not-create.toml"),
                ),
                ledger_dir: Some(std::env::temp_dir().join("ownserp-config-ledger")),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("does not exist"));
    }

    #[test]
    fn allowed_hosts_come_from_the_environment_first() {
        let settings = load(
            "hosts",
            "allowed_hosts = [\"profile.example\"]\n",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_ALLOWED_HOSTS", " one.example , two.example "),
            ],
            base_overrides(),
        )
        .expect("settings");
        let hosts = settings.allowed_hosts().expect("hosts");
        assert_eq!(
            hosts,
            vec!["one.example".to_owned(), "two.example".to_owned()]
        );
    }

    #[test]
    fn a_non_finite_rate_is_refused() {
        let error = load(
            "usdnan",
            "",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_USD_PER_1K", "NaN"),
            ],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("OWNSERP_USD_PER_1K"));
    }

    #[test]
    fn bearer_tokens_are_split_and_trimmed() {
        let settings = load(
            "tokens",
            "",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_BEARER_TOKENS", " ci:one , ops-2:t:w:o ,, "),
            ],
            base_overrides(),
        )
        .expect("settings");
        let tokens = settings.bearer_tokens();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].0, "ci");
        assert_eq!(tokens[0].1.expose_secret(), "one");
        assert_eq!(tokens[1].0, "ops-2");
        assert_eq!(tokens[1].1.expose_secret(), "t:w:o");
    }

    #[test]
    fn a_bare_bearer_token_is_refused_without_echoing_it() {
        let error = load(
            "tokens-bare",
            "",
            &[("OWNSERP_BEARER_TOKENS", "ci:first,secretvalue")],
            base_overrides(),
        )
        .expect_err("must fail");
        let text = error.to_string();
        assert!(text.contains("entry 2 has no name"), "{text}");
        assert!(!text.contains("secretvalue"), "{text}");
    }

    #[test]
    fn a_bad_or_repeated_token_name_is_refused() {
        let long = format!("{}:value", "a".repeat(33));
        for (label, raw, expected) in [
            ("tokens-upper", "CI:value", "a-z, 0-9"),
            ("tokens-long", long.as_str(), "a-z, 0-9"),
            ("tokens-empty-name", ":value", "a-z, 0-9"),
            ("tokens-twice", "ci:one,ci:two", "more than once"),
            ("tokens-no-token", "ci:", "no token"),
        ] {
            let error = load(
                label,
                "",
                &[("OWNSERP_BEARER_TOKENS", raw)],
                base_overrides(),
            )
            .expect_err("must fail");
            assert!(error.to_string().contains(expected), "{label}: {error}");
        }
    }

    #[test]
    fn trusted_proxies_come_from_the_environment_first() {
        let settings = load(
            "proxies-env",
            "trusted_proxies = [\"192.0.2.0/24\"]\n",
            &[(
                "OWNSERP_TRUSTED_PROXIES",
                " 10.0.0.0/8 , fd00::/8 ,127.0.0.1",
            )],
            base_overrides(),
        )
        .expect("settings");
        let proxies = settings.trusted_proxies();
        assert_eq!(proxies.len(), 3);
        assert!(proxies[0].contains("10.20.30.40".parse().expect("ip")));
        assert!(!proxies[0].contains("11.0.0.1".parse().expect("ip")));
        assert!(proxies[1].contains("fd12::1".parse().expect("ip")));
        assert!(proxies[2].contains("::ffff:127.0.0.1".parse().expect("ip")));
        assert!(!proxies[2].contains("127.0.0.2".parse().expect("ip")));
    }

    #[test]
    fn trusted_proxies_read_from_the_profile_as_a_list_or_a_string() {
        for (label, body) in [
            (
                "proxies-list",
                "trusted_proxies = [\"192.0.2.0/24\", \"::1\"]\n",
            ),
            (
                "proxies-string",
                "trusted_proxies = \"192.0.2.0/24, ::1\"\n",
            ),
        ] {
            let settings = load(label, body, &[], base_overrides()).expect("settings");
            let proxies = settings.trusted_proxies();
            assert_eq!(proxies.len(), 2, "{label}");
            assert!(proxies[0].contains("192.0.2.77".parse().expect("ip")));
            assert!(proxies[1].contains("::1".parse().expect("ip")));
        }
        let empty = load("proxies-none", "", &[], base_overrides()).expect("settings");
        assert!(empty.trusted_proxies().is_empty());
    }

    #[test]
    fn a_bad_trusted_proxy_entry_is_refused_by_name() {
        for (label, raw) in [
            ("proxies-word", "proxy.example"),
            ("proxies-prefix", "10.0.0.0/33"),
            ("proxies-v6-prefix", "fd00::/129"),
        ] {
            let error = load(
                label,
                "",
                &[("OWNSERP_TRUSTED_PROXIES", raw)],
                base_overrides(),
            )
            .expect_err("must fail");
            let text = error.to_string();
            assert!(text.contains("OWNSERP_TRUSTED_PROXIES"), "{text}");
            assert!(text.contains("CIDR"), "{text}");
        }
    }

    #[test]
    fn a_zero_prefix_network_holds_every_address_of_its_family() {
        let any_ipv4 = IpNetwork::parse("0.0.0.0/0").expect("network");
        assert!(any_ipv4.contains("203.0.113.9".parse().expect("ip")));
        assert!(!any_ipv4.contains("2001:db8::1".parse().expect("ip")));
        assert_eq!(any_ipv4.to_string(), "0.0.0.0/0");
    }

    #[test]
    fn a_newer_profile_version_is_refused() {
        let error = load(
            "newer-profile",
            "version = 2\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("version 2"));
    }

    #[test]
    fn a_profile_with_an_unknown_key_is_rejected() {
        let error = load(
            "unknown",
            "bogus = 1\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("unknown field"));
    }

    #[test]
    fn a_newer_profile_version_is_refused_before_an_unknown_key() {
        let error = load(
            "newer-profile-unknown",
            "version = 2\nnew_key = true\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("version 2"));
        assert!(!error.to_string().contains("unknown field"));
    }

    #[test]
    fn an_unresolvable_config_directory_skips_the_default_profile() {
        let map = environment(&[("SERPER_API_KEY", "test-key")]);
        let settings = Settings::load_with(
            Overrides {
                ledger_dir: Some(std::env::temp_dir().join("ownserp-config-ledger")),
                cache_ttl_secs: Some(0),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
        )
        .expect("settings");
        assert_eq!(settings.profile_path(), None);
    }

    #[test]
    fn an_unresolvable_data_directory_is_refused_by_name() {
        let map = environment(&[("SERPER_API_KEY", "test-key")]);
        let error = Settings::load_with(Overrides::default(), |name| map.get(name).cloned())
            .expect_err("must fail");
        let text = error.to_string();
        assert!(text.contains("HOME"));
        assert!(text.contains("XDG_CONFIG_HOME"));
        assert!(text.contains("XDG_DATA_HOME"));
    }

    #[test]
    fn a_keychain_error_names_its_cause() {
        let error = Error::keychain(
            "using the OS keychain",
            std::io::Error::other("the secret service is not running"),
        );
        assert!(keychain_error_text(&error).contains("the secret service is not running"));
    }

    #[test]
    fn an_empty_bind_variable_falls_back_to_the_default() {
        let settings = load(
            "empty-bind",
            "",
            &[("SERPER_API_KEY", "test-key"), ("OWNSERP_BIND", "  ")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(settings.bind(), "127.0.0.1:8777");
    }

    #[test]
    fn an_empty_ledger_dir_variable_falls_back_to_the_profile() {
        let ledger = std::env::temp_dir().join("ownserp-config-ledger-from-profile");
        let body = format!("ledger_dir = {ledger:?}\n");
        let settings = load(
            "empty-ledger",
            &body,
            &[("SERPER_API_KEY", "test-key"), ("OWNSERP_LEDGER_DIR", " ")],
            Overrides {
                ledger_dir: None,
                cache_ttl_secs: Some(0),
                ..Overrides::default()
            },
        )
        .expect("settings");
        assert_eq!(settings.ledger_dir(), ledger.as_path());
    }

    #[test]
    fn an_empty_profile_variable_is_ignored() {
        let dir = std::env::temp_dir().join(format!("ownserp-config-xdg-{}", std::process::id()));
        let config = dir.join("ownserp");
        std::fs::create_dir_all(&config).expect("dir");
        std::fs::write(config.join("profile.toml"), "cache_ttl_secs = 9\n").expect("profile");
        let xdg = dir.display().to_string();
        let map = environment(&[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_PROFILE", "  "),
            ("XDG_CONFIG_HOME", &xdg),
        ]);
        let settings = Settings::load_with(
            Overrides {
                ledger_dir: Some(dir.join("ledger")),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
        )
        .expect("settings");
        assert_eq!(settings.cache_ttl_secs(), 9);
        let expected = config.join("profile.toml");
        assert_eq!(settings.profile_path(), Some(expected.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_profile_host_list_is_trimmed_and_lowercased() {
        let settings = load(
            "profile-hosts",
            "allowed_hosts = [\" API.Example.COM \", \"\", \"edge.example\"]\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect("settings");
        let expected = vec!["api.example.com".to_owned(), "edge.example".to_owned()];
        assert_eq!(settings.allowed_hosts(), Some(expected.as_slice()));
    }

    #[test]
    fn an_empty_profile_host_list_is_refused() {
        let error = load(
            "empty-hosts",
            "allowed_hosts = [\"\", \"  \"]\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("allowed_hosts"));
    }

    #[test]
    fn the_credit_limits_come_from_the_environment() {
        let settings = load(
            "limits-env",
            "per_call_credit_ceiling = 9\nsession_budget_credits = 90\n",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_PER_CALL_CREDIT_CEILING", "3"),
                ("OWNSERP_SESSION_BUDGET_CREDITS", "30"),
            ],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(settings.per_call_credit_ceiling(), Some(3));
        assert_eq!(settings.session_budget_credits(), Some(30));
    }

    #[test]
    fn a_non_numeric_credit_limit_is_refused() {
        let error = load(
            "limits-bad",
            "",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_PER_CALL_CREDIT_CEILING", "many"),
            ],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(
            error
                .to_string()
                .contains("OWNSERP_PER_CALL_CREDIT_CEILING")
        );
    }

    #[test]
    fn an_oversized_cache_cap_is_refused() {
        let error = load(
            "cachebig",
            "cache_max_bytes = 1073741825\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("cache_max_bytes"));
    }

    #[test]
    fn a_timeout_outside_one_to_six_hundred_is_refused() {
        for (label, body) in [
            ("timeout-zero", "request_timeout_secs = 0\n"),
            ("timeout-big", "request_timeout_secs = 601\n"),
        ] {
            let error = load(
                label,
                body,
                &[("SERPER_API_KEY", "test-key")],
                base_overrides(),
            )
            .expect_err("must fail");
            assert!(error.to_string().contains("request_timeout_secs"));
        }
    }

    #[test]
    fn a_relative_ledger_directory_is_refused() {
        let error = load(
            "relative",
            "",
            &[("SERPER_API_KEY", "test-key")],
            Overrides {
                ledger_dir: Some(PathBuf::from("ownserp-ledger")),
                ..base_overrides()
            },
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("absolute"));
    }

    #[test]
    fn a_profile_past_the_size_cap_is_refused() {
        let body = format!("# {}\n", "a".repeat(MAX_PROFILE_BYTES as usize));
        let error = load(
            "bigprofile",
            &body,
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("byte cap"));
    }

    #[test]
    fn the_debug_output_never_carries_the_key() {
        let settings = load(
            "debug",
            "",
            &[("SERPER_API_KEY", "super-secret-value")],
            base_overrides(),
        )
        .expect("settings");
        let rendered = format!("{settings:?}");
        assert!(!rendered.contains("super-secret-value"));
        assert!(rendered.contains("<set>"));
    }

    #[test]
    fn a_profile_that_is_not_a_regular_file_is_refused() {
        let dir = std::env::temp_dir().join(format!("ownserp-profile-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let map = environment(&[("SERPER_API_KEY", "test-key")]);
        let error = Settings::load_with(
            Overrides {
                profile: Some(dir.clone()),
                ledger_dir: Some(dir.join("ledger")),
                cache_ttl_secs: Some(0),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("not a regular file"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_profile_is_followed() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("ownserp-profile-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let target = dir.join("real.toml");
        std::fs::write(&target, "cache_ttl_secs = 5\n").expect("target");
        let link = dir.join("profile.toml");
        symlink(&target, &link).expect("link");
        let map = environment(&[("SERPER_API_KEY", "test-key")]);
        let settings = Settings::load_with(
            Overrides {
                profile: Some(link),
                ledger_dir: Some(dir.join("ledger")),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
        )
        .expect("a symlink to a regular profile is allowed");
        assert_eq!(settings.cache_ttl_secs(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_loopback_rule_reads_every_bind_spelling() {
        for (bind, loopback) in [
            ("::1", true),
            ("[::1]:1", true),
            ("127.0.0.1:1", true),
            ("127.0.0.2:1", true),
            ("[::ffff:127.0.0.1]:1", true),
            ("localhost:1", true),
            ("LOCALHOST:1", true),
            ("[::1]", true),
            ("127.0.0.1", true),
            ("0.0.0.0:1", false),
            ("[::]:1", false),
            ("10.0.0.5:1", false),
            ("localhost.example:1", false),
            ("example.com:1", false),
        ] {
            assert_eq!(bind_is_loopback(bind), loopback, "{bind}");
        }
        assert_eq!(bind_host("::1"), "::1");
        assert_eq!(bind_host("[::1]:8777"), "::1");
        assert_eq!(bind_host("localhost:8777"), "localhost");
        assert_eq!(bind_host("0.0.0.0"), "0.0.0.0");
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
    fn the_debug_output_names_the_search_defaults() {
        let settings = load("debug-defaults", "", &[], base_overrides()).expect("settings");
        let rendered = format!("{settings:?}");
        assert!(
            rendered.contains("default_freshness: Some(Year)"),
            "{rendered}"
        );
        assert!(rendered.contains("auto_resolve_links: true"), "{rendered}");
    }

    #[test]
    fn a_relative_ledger_directory_falls_back_in_a_tolerant_load() {
        let map = environment(&[("SERPER_API_KEY", "test-key"), ("HOME", "/home/someone")]);
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            Overrides {
                profile: Some(profile_file("tolerant-ledger", "")),
                ledger_dir: Some(PathBuf::from("relative-ledger")),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
            || Ok(None),
        )
        .expect("tolerant");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("must be an absolute path"));
        assert_eq!(
            settings.ledger_dir(),
            Path::new("/home/someone/.local/share/ownserp/ledger")
        );
        assert_eq!(settings.source("ledger_dir"), SettingSource::Fallback);
    }

    #[test]
    fn a_pack_name_parses_without_regard_to_case() {
        assert_eq!(parse_pack_name(" Scale "), Some(PackTier::Scale));
        assert_eq!(parse_pack_name("gold"), None);
        assert_eq!(pack_name(PackTier::Custom), "custom");
    }

    #[test]
    fn masking_keeps_only_the_tail() {
        assert_eq!(mask("abcdefgh"), "****efgh");
        assert_eq!(mask("abc"), "****");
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

    #[cfg(unix)]
    #[test]
    fn a_token_file_owned_by_another_user_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let path = profile_file("owner", "");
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

    #[test]
    fn the_old_usd_rate_variable_is_named_as_removed() {
        let settings = load(
            "removed-usd",
            "",
            &[("SERPER_API_KEY", "test-key"), ("SERPER_USD_PER_1K", "1.5")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(
            settings.removed_variables(),
            vec![(
                "SERPER_USD_PER_1K".to_owned(),
                "OWNSERP_USD_PER_1K".to_owned()
            )]
        );
        assert_eq!(settings.usd_per_1k(), None);
    }

    #[test]
    fn spending_is_capped_by_a_budget_or_a_per_call_ceiling() {
        let pairs = [("SERPER_API_KEY", "test-key")];
        let open = load("cap-none", "", &pairs, base_overrides()).expect("settings");
        assert!(!open.spending_is_capped());
        let budget = load(
            "cap-budget",
            "session_budget_credits = 10\n",
            &pairs,
            base_overrides(),
        )
        .expect("settings");
        assert!(budget.spending_is_capped());
        let ceiling = load(
            "cap-ceiling",
            "per_call_credit_ceiling = 2\n",
            &pairs,
            base_overrides(),
        )
        .expect("settings");
        assert!(ceiling.spending_is_capped());
    }
}
