use std::fmt::Display;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};

use super::dirs::{checked_process_env, ledger_dir, process_env, token_store};
use super::keychain::{KEYCHAIN_DEADLINE, keychain_get, keychain_within};
use super::network::is_host_entry;
use super::profile::{Profile, resolve_profile};
use super::tokens::{bearer_tokens, readable_static_names};
use super::{
    API_KEY_ENV, Access, BEARER_TOKENS_ENV, Costs, KNOBS, Overrides, SettingSource, Settings,
    TOKEN_STORE_ENV, TokenSources, ToolDefaults, env_var_named, knob_named, parse_pack_name,
};
use crate::error::{Error, Result};
use crate::types::{ApiKeySource, PackTier, TimeFilter};

const DEFAULT_BIND: &str = "127.0.0.1:8777";
const DEFAULT_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const MAX_CACHE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_REQUEST_TIMEOUT_SECS: u64 = 600;
const DEFAULT_RATE_LIMIT_PER_MINUTE: u32 = 600;
const MAX_RATE_LIMIT_PER_MINUTE: u32 = 100_000;
const API_KEY_MAX_CHARS: usize = 512;

const REMOVED_VARIABLES: &[(&str, Option<&str>)] = &[
    ("OWN_SERPER_PROFILE", Some("OWNSERP_PROFILE")),
    ("OWN_SERPER_BIND", Some("OWNSERP_BIND")),
    ("OWN_SERPER_BEARER_TOKENS", Some("OWNSERP_BEARER_TOKENS")),
    ("OWN_SERPER_ALLOWED_HOSTS", Some("OWNSERP_ALLOWED_HOSTS")),
    ("OWN_SERPER_CACHE_TTL_SECS", Some("OWNSERP_CACHE_TTL_SECS")),
    ("OWN_SERPER_LEDGER_DIR", Some("OWNSERP_LEDGER_DIR")),
    (
        "OWN_SERPER_PER_CALL_CREDIT_CEILING",
        Some("OWNSERP_PER_CALL_CREDIT_CEILING"),
    ),
    (
        "OWN_SERPER_SESSION_BUDGET_CREDITS",
        Some("OWNSERP_SESSION_BUDGET_CREDITS"),
    ),
    (
        "OWN_SERPER_DEFAULT_FRESHNESS",
        Some("OWNSERP_DEFAULT_FRESHNESS"),
    ),
    (
        "OWN_SERPER_AUTO_RESOLVE_LINKS",
        Some("OWNSERP_AUTO_RESOLVE_LINKS"),
    ),
    ("OWN_SERPER_LOG_FORMAT", Some("OWNSERP_LOG_FORMAT")),
    ("OWN_SERPER_IN_CONTAINER", Some("OWNSERP_IN_CONTAINER")),
    ("SERPER_USD_PER_1K", Some("OWNSERP_USD_PER_1K")),
    ("OWNSERP_TRUSTED_PROXIES", None),
];

type ApiKeyResolution = (Option<SecretString>, ApiKeySource, Option<String>);

pub(super) struct Resolver<'a> {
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

    pub(super) fn refuse(&mut self, name: &'static str, error: Error) -> Result<()> {
        self.report(error)?;
        self.failed.push(name);
        Ok(())
    }

    // Unlike refuse, the value stays in use, so the startup refusals that read it still show.
    fn report(&mut self, error: Error) -> Result<()> {
        match self.tolerated.as_deref_mut() {
            Some(problems) => {
                problems.push(error);
                Ok(())
            }
            None => Err(error),
        }
    }

    pub(super) fn tolerate<T>(
        &mut self,
        name: &'static str,
        result: Result<T>,
    ) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) => self.refuse(name, error).map(|()| None),
        }
    }

    pub(super) fn record(&mut self, name: &'static str, source: SettingSource) {
        self.sources.push((name, source));
    }

    pub(super) fn choose<T>(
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

    fn pick<T: FromStr>(
        &mut self,
        env: &impl Fn(&str) -> Option<String>,
        name: &'static str,
        flag: Option<T>,
        profile: Option<T>,
    ) -> Result<Option<T>> {
        let from_env = match env_parse::<T>(env, name) {
            Ok(value) => value,
            Err(error) if flag.is_some() || profile.is_some() => {
                self.report(error)?;
                None
            }
            Err(error) => {
                self.refuse(name, error)?;
                None
            }
        };
        Ok(self.choose(name, flag, from_env, profile))
    }

    fn pick_bounded<T: FromStr + PartialOrd + Display + Copy>(
        &mut self,
        env: &impl Fn(&str) -> Option<String>,
        name: &'static str,
        profile: Option<T>,
        default: T,
        valid: RangeInclusive<T>,
        rule: &str,
    ) -> Result<T> {
        let value = self.pick(env, name, None, profile)?.unwrap_or(default);
        if valid.contains(&value) {
            return Ok(value);
        }
        let origin = self.origin(name);
        self.refuse(name, Error::Config(format!("{origin} is {value}; {rule}")))?;
        Ok(default)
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
        let knob = knob_named(name);
        let env_var = knob.and_then(|knob| knob.env_var);
        match self.sources.iter().rev().find(|(known, _)| *known == name) {
            Some((_, SettingSource::Environment)) => env_var.unwrap_or(name),
            _ => knob.and_then(|knob| knob.profile_key).unwrap_or(name),
        }
    }
}

impl Settings {
    /// Resolves the settings from the flags, the process environment, the profile, and the OS keychain.
    pub fn load(overrides: Overrides) -> Result<Self> {
        checked_process_env()?;
        Self::load_with(overrides, process_env)
    }

    /// Resolves the settings with a custom environment lookup.
    pub fn load_with<F>(overrides: Overrides, env: F) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::load_with_keychain(overrides, env, keychain_get)
    }

    /// Resolves the settings with a custom environment lookup and keychain reader.
    pub fn load_with_keychain<F, K>(overrides: Overrides, env: F, keychain: K) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
        K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
    {
        Self::build(overrides, &env, keychain, None)
    }

    /// Resolves only the ledger directory, without reading the API key.
    pub fn ledger_dir_only(overrides: Overrides) -> Result<PathBuf> {
        checked_process_env()?;
        Self::ledger_dir_only_with(overrides, process_env)
    }

    /// Resolves only the ledger directory, with a custom environment lookup.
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

    /// Resolves the token store path and the names of the static bearer tokens.
    pub fn token_sources(overrides: Overrides) -> Result<TokenSources> {
        checked_process_env()?;
        Self::token_sources_with(overrides, process_env)
    }

    /// Resolves the token sources with a custom environment lookup; a static token problem is reported, not raised.
    pub fn token_sources_with<F>(mut overrides: Overrides, env: F) -> Result<TokenSources>
    where
        F: Fn(&str) -> Option<String>,
    {
        let store = store_path(&mut overrides, &env)?;
        let mut problems = Vec::new();
        let flag_file = overrides.bearer_token_file.take();
        let names: Vec<String> = {
            let mut resolver = Resolver::new(Some(&mut problems));
            let (_, tokens) = bearer_tokens(&mut resolver, flag_file.clone(), &env)?;
            tokens.into_iter().map(|(name, _)| name).collect()
        };
        let static_names = if problems.is_empty() {
            names
        } else {
            readable_static_names(flag_file.as_deref(), &env)
        };
        Ok(TokenSources {
            store,
            static_names,
            static_problems: problems.iter().map(ToString::to_string).collect(),
        })
    }

    /// Resolves only the token store path, without reading the static bearer tokens.
    pub fn token_store_path(overrides: Overrides) -> Result<PathBuf> {
        checked_process_env()?;
        Self::token_store_path_with(overrides, process_env)
    }

    /// Resolves only the token store path, with a custom environment lookup.
    pub fn token_store_path_with<F>(mut overrides: Overrides, env: F) -> Result<PathBuf>
    where
        F: Fn(&str) -> Option<String>,
    {
        store_path(&mut overrides, &env)
    }

    /// Resolves the settings, replacing each invalid value with its default; returns the settings and the problems found.
    pub fn load_tolerant(overrides: Overrides) -> Result<(Self, Vec<String>)> {
        checked_process_env()?;
        Self::load_tolerant_with(overrides, process_env)
    }

    /// Tolerant load with a custom environment lookup.
    pub fn load_tolerant_with<F>(overrides: Overrides, env: F) -> Result<(Self, Vec<String>)>
    where
        F: Fn(&str) -> Option<String>,
    {
        Self::load_tolerant_with_keychain(overrides, env, keychain_get)
    }

    /// Tolerant load with a custom environment lookup and keychain reader.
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
        mut overrides: Overrides,
        env: &F,
        keychain: K,
        tolerated: Option<&mut Vec<Error>>,
    ) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
        K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
    {
        let mut resolver = Resolver::new(tolerated);
        let removed_variables = removed_variables_in(env);
        let (profile_path, mut profile) =
            resolve_profile(&mut resolver, overrides.profile.take(), env)?;
        let (api_key, api_key_source, api_key_error) =
            resolve_api_key(&mut resolver, env, keychain, KEYCHAIN_DEADLINE)?;
        let access = resolve_access(&mut resolver, env, &mut overrides, &mut profile)?;
        let costs = resolve_costs(&mut resolver, env, &mut overrides, &mut profile)?;
        let tools = resolve_tool_defaults(&mut resolver, env, &overrides, &profile)?;
        resolver.mark_profile_defaults_as_fallback();
        Ok(Self {
            api_key,
            api_key_source,
            api_key_error,
            access,
            costs,
            tools,
            profile_path,
            removed_variables,
            sources: resolver.sources,
            failed: resolver.failed,
        })
    }
}

fn store_path(overrides: &mut Overrides, env: &impl Fn(&str) -> Option<String>) -> Result<PathBuf> {
    let mut resolver = Resolver::new(None);
    let profile_store = match overrides.token_store {
        Some(_) => None,
        None => {
            resolve_profile(&mut resolver, overrides.profile.take(), env)?
                .1
                .token_store
        }
    };
    token_store(&mut resolver, overrides.token_store.take(), env, profile_store)?.ok_or_else(|| {
        Error::Config(format!(
            "no absolute base directory for the token store; set HOME or XDG_CONFIG_HOME, or set {TOKEN_STORE_ENV} or --token-store to an absolute path"
        ))
    })
}

fn resolve_api_key<K>(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    keychain: K,
    deadline: Duration,
) -> Result<ApiKeyResolution>
where
    K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
{
    let (found, error) = match setting_env(env, "api_key") {
        Some((_, value)) => (Some((value, ApiKeySource::Environment)), None),
        None => match keychain_within(keychain, deadline) {
            Ok(stored) => (
                stored
                    .map(|key| key.expose_secret().trim().to_owned())
                    .filter(|key| !key.is_empty())
                    .map(|key| (key, ApiKeySource::Keychain)),
                None,
            ),
            Err(text) => (None, Some(text)),
        },
    };
    let (key, source) = match found {
        Some((value, source)) => match resolver.tolerate("api_key", checked_key(source, value))? {
            Some(key) => (Some(key), source),
            None => (None, ApiKeySource::Missing),
        },
        None => (None, ApiKeySource::Missing),
    };
    resolver.record(
        "api_key",
        match source {
            ApiKeySource::Environment => SettingSource::Environment,
            ApiKeySource::Keychain => SettingSource::Keychain,
            ApiKeySource::Missing => SettingSource::Default,
        },
    );
    Ok((key, source, error))
}

fn resolve_access(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    overrides: &mut Overrides,
    profile: &mut Profile,
) -> Result<Access> {
    let http = resolver.choose("http", overrides.http, None, profile.http);
    let bind_env = setting_env(env, "bind").map(|(_, bind)| bind);
    let bind = resolver.choose("bind", overrides.bind.take(), bind_env, profile.bind.take());
    let (bearer_token_file, bearer_tokens) =
        bearer_tokens(resolver, overrides.bearer_token_file.take(), env)?;
    let require_token = resolver.pick(env, "require_token", None, profile.require_token)?;
    let token_store = token_store(
        resolver,
        overrides.token_store.take(),
        env,
        profile.token_store.take(),
    )?;
    let rate_limit_per_minute = resolver.pick_bounded(
        env,
        "rate_limit_per_minute",
        profile.rate_limit_per_minute,
        DEFAULT_RATE_LIMIT_PER_MINUTE,
        0..=MAX_RATE_LIMIT_PER_MINUTE,
        &format!("use 0 to {MAX_RATE_LIMIT_PER_MINUTE}, where 0 turns the limit off"),
    )?;
    Ok(Access {
        http: http.unwrap_or(false),
        bind: bind.unwrap_or_else(|| DEFAULT_BIND.to_owned()),
        ignored_token_variable: bearer_token_file.is_some()
            && non_empty_env(env, BEARER_TOKENS_ENV).is_some(),
        bearer_tokens,
        bearer_token_file,
        require_token: require_token.unwrap_or(true),
        token_store,
        allowed_hosts: resolve_allowed_hosts(resolver, env, profile.allowed_hosts.take())?,
        rate_limit_per_minute,
    })
}

fn resolve_costs(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    overrides: &mut Overrides,
    profile: &mut Profile,
) -> Result<Costs> {
    let pack_env = resolver.tolerate("pack", env_pack(env))?.flatten();
    let pack = resolver.choose("pack", overrides.pack, pack_env, profile.pack);
    let usd_per_1k = resolve_usd_rate(resolver, env, profile.usd_per_1k)?;
    let cache_ttl_secs = resolver.pick(
        env,
        "cache_ttl_secs",
        overrides.cache_ttl_secs,
        profile.cache_ttl_secs,
    )?;
    let cache_max_bytes = resolver.pick_bounded(
        env,
        "cache_max_bytes",
        profile.cache_max_bytes,
        DEFAULT_CACHE_MAX_BYTES,
        0..=MAX_CACHE_BYTES,
        &format!("the cap is {MAX_CACHE_BYTES} bytes (1 GiB)"),
    )?;
    let ledger_dir = ledger_dir(
        resolver,
        overrides.ledger_dir.take(),
        env,
        profile.ledger_dir.take(),
    )?;
    Ok(Costs {
        pack: pack.unwrap_or_default(),
        usd_per_1k,
        cache_ttl_secs: cache_ttl_secs.unwrap_or(0),
        cache_max_bytes,
        ledger_dir,
        per_call_credit_ceiling: resolver.pick(
            env,
            "per_call_credit_ceiling",
            None,
            profile.per_call_credit_ceiling,
        )?,
        session_budget_credits: resolver.pick(
            env,
            "session_budget_credits",
            None,
            profile.session_budget_credits,
        )?,
    })
}

fn resolve_tool_defaults(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    overrides: &Overrides,
    profile: &Profile,
) -> Result<ToolDefaults> {
    let enable_batch = resolver.pick(
        env,
        "enable_batch",
        overrides.enable_batch,
        profile.enable_batch,
    )?;
    let request_timeout_secs = resolver.pick_bounded(
        env,
        "request_timeout_secs",
        profile.request_timeout_secs,
        DEFAULT_REQUEST_TIMEOUT_SECS,
        1..=MAX_REQUEST_TIMEOUT_SECS,
        &format!("use 1 to {MAX_REQUEST_TIMEOUT_SECS}"),
    )?;
    let allowed_tools = resolve_allowed_tools(
        resolver,
        env,
        overrides.allowed_tools.clone(),
        profile.allowed_tools.clone(),
    )?;
    let default_freshness = resolve_freshness(resolver, env, profile.default_freshness)?;
    let auto_resolve_links =
        resolver.pick(env, "auto_resolve_links", None, profile.auto_resolve_links)?;
    Ok(ToolDefaults {
        enable_batch: enable_batch.unwrap_or(false),
        allowed_tools,
        request_timeout_secs,
        default_freshness,
        auto_resolve_links: auto_resolve_links.unwrap_or(true),
    })
}

fn resolve_allowed_tools(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    flag: Option<Vec<String>>,
    profile: Option<Vec<String>>,
) -> Result<Option<Vec<String>>> {
    let flag_given = flag.is_some();
    let from_env = setting_env(env, "allowed_tools")
        .map(|(_, raw)| raw.split(',').map(str::to_owned).collect::<Vec<_>>());
    let Some(names) = resolver.choose("allowed_tools", flag, from_env, profile) else {
        return Ok(None);
    };
    let origin = if flag_given {
        "--allowed-tools"
    } else {
        resolver.origin("allowed_tools")
    };
    resolver.tolerate("allowed_tools", checked_tool_names(origin, &names))
}

fn checked_tool_names(origin: &str, names: &[String]) -> Result<Vec<String>> {
    let mut checked: Vec<String> = Vec::new();
    for name in names
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if crate::tools::specs::find(name).is_none() {
            let known: Vec<&str> = crate::tools::specs::SPECS
                .iter()
                .map(|spec| spec.name)
                .collect();
            return Err(Error::Config(format!(
                "{origin} names {}, which is not a tool; use only these names: {}",
                crate::text::tool_label(name),
                known.join(", ")
            )));
        }
        if !checked.iter().any(|known| known == name) {
            checked.push(name.to_owned());
        }
    }
    if checked.is_empty() {
        return Err(Error::Config(format!(
            "{origin} names no tool; name at least one tool, or unset it to serve every tool the other settings turn on"
        )));
    }
    Ok(checked)
}

fn resolve_allowed_hosts(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile_hosts: Option<Vec<String>>,
) -> Result<Option<Vec<String>>> {
    let env_hosts = setting_env(env, "allowed_hosts")
        .map(|(_, raw)| normalized_hosts(raw.split(',')))
        .filter(|hosts| !hosts.is_empty());
    let profile_hosts = match (&env_hosts, profile_hosts) {
        (None, Some(hosts)) => resolver.tolerate("allowed_hosts", clean_profile_hosts(hosts))?,
        _ => None,
    };
    let hosts = resolver
        .choose("allowed_hosts", None, env_hosts, profile_hosts)
        .map(|hosts| hosts.into_iter().map(without_userinfo).collect::<Vec<_>>());
    let origin = resolver.origin("allowed_hosts");
    for entry in hosts.iter().flatten().filter(|entry| !is_host_entry(entry)) {
        resolver.report(Error::Config(format!(
            "{origin} holds {entry:?}, which is not a host or host:port; write a name such as api.example.com or api.example.com:443, and an IPv6 address in brackets such as [::1], with no scheme, path, or wildcard"
        )))?;
    }
    Ok(hosts)
}

fn without_userinfo(entry: String) -> String {
    match entry.rsplit_once('@') {
        Some((_, host)) => format!("<hidden>@{host}"),
        None => entry,
    }
}

fn resolve_usd_rate(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<f64>,
) -> Result<Option<f64>> {
    let rate = resolver.pick(env, "usd_per_1k", None, profile)?;
    match rate {
        Some(rate) if !rate.is_finite() || rate < 0.0 => {
            resolver.refuse(
                "usd_per_1k",
                Error::Config(format!(
                    "the USD rate {rate} is not a finite, non-negative number; set OWNSERP_USD_PER_1K or usd_per_1k"
                )),
            )?;
            Ok(None)
        }
        rate => Ok(rate),
    }
}

fn resolve_freshness(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<TimeFilter>,
) -> Result<Option<TimeFilter>> {
    let from_env = match setting_env(env, "default_freshness") {
        Some((var, raw)) => resolver.tolerate(
            "default_freshness",
            TimeFilter::from_name(&raw).ok_or_else(|| {
                Error::Config(format!(
                    "{var} is {raw}; use hour, day, week, month, year, or all"
                ))
            }),
        )?,
        None => None,
    };
    Ok(
        match resolver.choose("default_freshness", None, from_env, profile) {
            None => Some(TimeFilter::Year),
            Some(TimeFilter::All) => None,
            Some(filter) => Some(filter),
        },
    )
}

fn env_pack(env: &impl Fn(&str) -> Option<String>) -> Result<Option<PackTier>> {
    let Some((var, raw)) = setting_env(env, "pack") else {
        return Ok(None);
    };
    parse_pack_name(&raw).map(Some).ok_or_else(|| {
        Error::Config(format!(
            "{var} is {raw:?}; use starter, standard, scale, ultimate, or custom"
        ))
    })
}

fn checked_key(source: ApiKeySource, value: String) -> Result<SecretString> {
    match key_shape_error(source, &value) {
        Some(problem) => Err(Error::Config(problem)),
        None => Ok(SecretString::from(value)),
    }
}

/// Says why `key` cannot be sent as a Serper API key, as the rest of a sentence that starts "the key".
pub fn api_key_problem(key: &str) -> Option<String> {
    if key.chars().count() > API_KEY_MAX_CHARS {
        Some(format!("is longer than {API_KEY_MAX_CHARS} characters"))
    } else if key
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        Some("holds whitespace or a control character".to_owned())
    } else if !key.is_ascii() {
        Some("holds a character an HTTP header cannot carry".to_owned())
    } else {
        None
    }
}

fn key_shape_error(source: ApiKeySource, key: &str) -> Option<String> {
    let problem = api_key_problem(key)?;
    Some(if source == ApiKeySource::Keychain {
        format!(
            "the API key in the OS keychain {problem}; store it again with `ownserp config set-api-key`"
        )
    } else {
        let step = if key.chars().count() > API_KEY_MAX_CHARS {
            "copy the key from https://serper.dev/api-keys again"
        } else if key.is_ascii() {
            "quote the value or copy the key again"
        } else {
            "copy the key again"
        };
        format!("{API_KEY_ENV} {problem}; {step}")
    })
}

fn env_parse<T: FromStr>(env: &impl Fn(&str) -> Option<String>, name: &str) -> Result<Option<T>> {
    let Some((var, raw)) = setting_env(env, name) else {
        return Ok(None);
    };
    raw.parse::<T>().map(Some).map_err(|_| {
        Error::Config(format!(
            "{var} is set to {raw:?}; set it to {}, or unset it",
            accepted_form::<T>()
        ))
    })
}

/// The removed variables set in this process's environment, each with its new name when it has one.
pub fn removed_variables_set() -> Vec<(String, Option<String>)> {
    removed_variables_in(&super::process_env)
}

fn removed_variables_in(env: &impl Fn(&str) -> Option<String>) -> Vec<(String, Option<String>)> {
    REMOVED_VARIABLES
        .iter()
        .filter(|(old, _)| env(old).is_some())
        .map(|(old, new)| ((*old).to_owned(), new.map(str::to_owned)))
        .collect()
}

fn accepted_form<T>() -> &'static str {
    match std::any::type_name::<T>() {
        "bool" => "true or false",
        "u8" | "u16" | "u32" | "u64" | "usize" => "a whole number of 0 or more",
        "f32" | "f64" => "a number",
        other => other,
    }
}

pub(super) fn non_empty_env(env: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(super) fn setting_env(
    env: &impl Fn(&str) -> Option<String>,
    name: &str,
) -> Option<(&'static str, String)> {
    let var = env_var_named(name)?;
    non_empty_env(env, var).map(|value| (var, value))
}

fn normalized_hosts<'a>(hosts: impl Iterator<Item = &'a str>) -> Vec<String> {
    hosts
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn clean_profile_hosts(hosts: Vec<String>) -> Result<Vec<String>> {
    let cleaned = normalized_hosts(hosts.iter().map(String::as_str));
    if cleaned.is_empty() {
        return Err(Error::Config(
            "allowed_hosts holds no host after trimming; name at least one host or remove the key"
                .to_owned(),
        ));
    }
    Ok(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{base_overrides, load};

    #[test]
    fn a_value_that_does_not_parse_names_the_accepted_form() {
        let env = |name: &str| (name == "OWNSERP_REQUIRE_TOKEN").then(|| "yes".to_owned());
        let error = env_parse::<bool>(&env, "require_token").expect_err("not a bool");
        let text = error.to_string();
        assert!(text.contains("OWNSERP_REQUIRE_TOKEN"), "{text}");
        assert!(text.contains("true or false"), "{text}");
        assert_eq!(accepted_form::<u32>(), "a whole number of 0 or more");
        assert_eq!(accepted_form::<f64>(), "a number");
    }

    #[test]
    fn a_setting_reads_its_variable_name_from_the_knob_table() {
        let env = |name: &str| (name == "OWNSERP_PACK").then(|| " scale ".to_owned());
        assert_eq!(
            setting_env(&env, "pack"),
            Some(("OWNSERP_PACK", "scale".to_owned()))
        );
        assert_eq!(setting_env(&env, "bind"), None);
        assert_eq!(setting_env(&env, "http"), None);
        assert_eq!(setting_env(&env, "no_such_setting"), None);
    }

    #[test]
    fn every_setting_read_by_name_has_a_variable() {
        for name in [
            "profile",
            "api_key",
            "bind",
            "require_token",
            "token_store",
            "allowed_hosts",
            "rate_limit_per_minute",
            "pack",
            "usd_per_1k",
            "cache_ttl_secs",
            "cache_max_bytes",
            "ledger_dir",
            "per_call_credit_ceiling",
            "session_budget_credits",
            "enable_batch",
            "request_timeout_secs",
            "default_freshness",
            "auto_resolve_links",
        ] {
            assert!(env_var_named(name).is_some(), "{name}");
        }
    }

    #[test]
    fn hosts_are_trimmed_and_lowercased_and_blank_ones_dropped() {
        assert_eq!(
            normalized_hosts([" A.Example ", "", "  ", "b.example"].into_iter()),
            vec!["a.example".to_owned(), "b.example".to_owned()]
        );
    }

    #[test]
    fn a_bounded_pick_keeps_a_value_in_range_and_falls_back_on_one_outside() {
        let env = |name: &str| (name == "OWNSERP_REQUEST_TIMEOUT_SECS").then(|| "700".to_owned());
        let mut problems = Vec::new();
        let mut resolver = Resolver::new(Some(&mut problems));
        let kept = resolver
            .pick_bounded(
                &|_: &str| None,
                "request_timeout_secs",
                Some(5_u64),
                30,
                1..=600,
                "use 1 to 600",
            )
            .expect("kept");
        assert_eq!(kept, 5);
        let fallback = resolver
            .pick_bounded(
                &env,
                "request_timeout_secs",
                None,
                30,
                1..=600,
                "use 1 to 600",
            )
            .expect("tolerated");
        assert_eq!(fallback, 30);
        assert_eq!(
            problems.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["configuration: OWNSERP_REQUEST_TIMEOUT_SECS is 700; use 1 to 600".to_owned()]
        );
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
    fn a_host_entry_that_could_never_match_is_refused_by_name() {
        for entry in [
            "https://api.example.com",
            "::1",
            "api.example.com/",
            "*.example.com",
            "api.example.com:https",
        ] {
            let raw = format!("localhost,{entry}");
            let from_env = load(
                "bad-host-env",
                "",
                &[("OWNSERP_ALLOWED_HOSTS", raw.as_str())],
                base_overrides(),
            )
            .expect_err("must fail");
            assert_eq!(from_env.code(), "ownserp.config_error");
            let text = from_env.to_string();
            assert!(
                text.contains(&format!("OWNSERP_ALLOWED_HOSTS holds {entry:?}")),
                "{text}"
            );
            let body = format!("allowed_hosts = [\"{entry}\"]\n");
            let from_profile = load("bad-host-profile", &body, &[], base_overrides())
                .expect_err("must fail")
                .to_string();
            assert!(
                from_profile.contains(&format!("allowed_hosts holds {entry:?}")),
                "{from_profile}"
            );
        }
    }

    #[test]
    fn a_host_entry_with_a_password_is_refused_without_echoing_it() {
        let error = load(
            "host-userinfo",
            "",
            &[(
                "OWNSERP_ALLOWED_HOSTS",
                "https://admin:hunter2@api.example.com",
            )],
            base_overrides(),
        )
        .expect_err("must fail")
        .to_string();
        assert!(error.contains("<hidden>@api.example.com"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
    }

    #[test]
    fn a_tolerated_bad_host_entry_keeps_the_outside_host_refusals() {
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
            |name| (name == "OWNSERP_ALLOWED_HOSTS").then(|| "https://api.example.com".to_owned()),
            || Ok(None),
        )
        .expect("tolerant");
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("is not a host or host:port")),
            "{problems:?}"
        );
        let refusals: Vec<String> = settings
            .serve_refusals()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(
            refusals
                .iter()
                .any(|refusal| refusal.contains("names the host https://api.example.com")),
            "{refusals:?}"
        );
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
        assert_eq!(
            settings.session_budget_credits(),
            Some(crate::Credits::new(30))
        );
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
    fn a_value_out_of_bounds_names_its_origin_and_rule() {
        let error = load(
            "bound-text",
            "request_timeout_secs = 601\n",
            &[],
            base_overrides(),
        )
        .expect_err("must fail");
        assert_eq!(
            error.to_string(),
            "configuration: request_timeout_secs is 601; use 1 to 600"
        );
        let error = load(
            "bound-text-cache",
            "",
            &[("OWNSERP_CACHE_MAX_BYTES", "1073741825")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert_eq!(
            error.to_string(),
            "configuration: OWNSERP_CACHE_MAX_BYTES is 1073741825; the cap is 1073741824 bytes (1 GiB)"
        );
    }

    #[test]
    fn an_api_key_past_the_length_cap_is_refused() {
        let long = "k".repeat(API_KEY_MAX_CHARS + 1);
        let source = ApiKeySource::Environment;
        assert!(key_shape_error(source, &"k".repeat(API_KEY_MAX_CHARS)).is_none());
        let problem = key_shape_error(source, &long).expect("too long");
        assert!(problem.contains("longer than 512 characters"), "{problem}");
        assert!(!problem.contains(&long));
    }

    #[test]
    fn a_keychain_that_hangs_leaves_the_key_missing_with_its_cause() {
        let mut resolver = Resolver::new(None);
        let started = std::time::Instant::now();
        let (key, source, error) = resolve_api_key(
            &mut resolver,
            &|_: &str| None,
            || {
                std::thread::sleep(Duration::from_secs(30));
                Ok(None)
            },
            Duration::from_millis(200),
        )
        .expect("resolved");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(key.is_none());
        assert_eq!(source, ApiKeySource::Missing);
        assert_eq!(
            error.as_deref(),
            Some("the keychain did not answer within 0 seconds")
        );
        assert_eq!(resolver.sources, vec![("api_key", SettingSource::Default)]);
    }

    #[test]
    fn a_removed_usd_rate_variable_is_named_and_never_read() {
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
                Some("OWNSERP_USD_PER_1K".to_owned())
            )]
        );
        assert_eq!(settings.usd_per_1k(), None);
    }

    #[test]
    fn the_removed_trusted_proxies_variable_is_named_with_no_replacement() {
        let settings = load(
            "removed-proxies",
            "",
            &[("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(
            settings.removed_variables(),
            vec![("OWNSERP_TRUSTED_PROXIES".to_owned(), None)]
        );
        assert!(
            settings
                .describe()
                .iter()
                .all(|row| row.env_var != Some("OWNSERP_TRUSTED_PROXIES"))
        );
    }

    #[test]
    fn allowed_tools_reads_the_flag_the_variable_and_the_profile_in_that_order() {
        let profile = "allowed_tools = [\"search\", \"usage\"]\n";
        let from_profile =
            load("allowed-profile", profile, &[], base_overrides()).expect("settings");
        assert_eq!(
            from_profile.allowed_tools(),
            Some(&["search".to_owned(), "usage".to_owned()][..])
        );
        assert_eq!(from_profile.source("allowed_tools"), SettingSource::Profile);
        let env = [("OWNSERP_ALLOWED_TOOLS", " news , search,news ")];
        let from_env = load("allowed-env", profile, &env, base_overrides()).expect("settings");
        assert_eq!(
            from_env.allowed_tools(),
            Some(&["news".to_owned(), "search".to_owned()][..])
        );
        let flagged = load(
            "allowed-flag",
            profile,
            &env,
            Overrides {
                allowed_tools: Some(vec!["status".to_owned()]),
                ..base_overrides()
            },
        )
        .expect("settings");
        assert_eq!(flagged.allowed_tools(), Some(&["status".to_owned()][..]));
        assert_eq!(flagged.source("allowed_tools"), SettingSource::Flag);
        let open = load("allowed-unset", "", &[], base_overrides()).expect("settings");
        assert_eq!(open.allowed_tools(), None);
        assert!(open.allows_tool("news"));
    }

    #[test]
    fn allowed_tools_refuses_an_unknown_name_and_an_empty_list() {
        let unknown = load(
            "allowed-unknown",
            "",
            &[("OWNSERP_ALLOWED_TOOLS", "search,crawl")],
            base_overrides(),
        )
        .expect_err("an unknown tool is a config error");
        assert_eq!(unknown.code(), "ownserp.config_error");
        let message = unknown.to_string();
        assert!(message.contains("OWNSERP_ALLOWED_TOOLS"), "{message}");
        assert!(message.contains("crawl"), "{message}");
        let empty = load(
            "allowed-empty",
            "allowed_tools = []\n",
            &[],
            base_overrides(),
        )
        .expect_err("an empty list is a config error");
        assert!(empty.to_string().contains("allowed_tools"), "{empty}");
        let flagged = load(
            "allowed-flag-unknown",
            "",
            &[],
            Overrides {
                allowed_tools: Some(vec!["Search".to_owned()]),
                ..base_overrides()
            },
        )
        .expect_err("names are matched exactly");
        assert!(flagged.to_string().contains("--allowed-tools"), "{flagged}");
    }

    #[test]
    fn a_tool_left_out_of_allowed_tools_names_that_setting_as_its_switch() {
        let settings = load(
            "allowed-switch",
            "",
            &[("OWNSERP_ALLOWED_TOOLS", "search,batch")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(settings.disabled_by("news", None), Some("allowed_tools"));
        assert_eq!(settings.disabled_by("search", None), None);
        assert_eq!(
            settings.disabled_by("batch", Some("enable_batch")),
            Some("enable_batch")
        );
    }
}
