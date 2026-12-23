use std::fmt::Display;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use secrecy::{ExposeSecret, SecretString};

use super::dirs::{checked_process_env, data_dir_from, ledger_dir, process_env, token_store};
use super::keychain::{KEYCHAIN_DEADLINE, keychain_get, keychain_within};
use super::network::is_host_entry;
use super::profile::{Profile, chosen_path, load_profile, resolve_profile};
use super::tokens::{bearer_tokens, readable_static_names};
use super::upkeep::Upkeep;
use super::upkeep::table::TABLE;
use super::{
    API_KEY_ENV, Access, BEARER_TOKENS_ENV, Costs, KNOBS, Overrides, SettingSource, Settings,
    TOKEN_STORE_ENV, TokenSources, ToolDefaults, env_var_named, knob_named,
};
use crate::error::{Error, Result};
use crate::types::{ApiKeySource, TimeFilter};

const DEFAULT_BIND: &str = "127.0.0.1:8777";
const DEFAULT_CACHE_TTL_SECS: u64 = 21_600;
const DEFAULT_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const MAX_CACHE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_REQUEST_TIMEOUT_SECS: u64 = 600;
const API_KEY_MAX_CHARS: usize = 512;
const KEYCHAIN_KEY: &str = "the API key in the OS keychain";

const REMOVED_VARIABLES: &[(&str, Option<&str>)] = &[
    ("OWNSERP_TRUSTED_PROXIES", None),
    ("OWNSERP_PACK", Some("the pack profile key")),
    ("OWNSERP_USD_PER_1K", Some("the usd_per_1k profile key")),
    (
        "OWNSERP_CACHE_TTL_SECS",
        Some("the cache_ttl_secs profile key"),
    ),
    (
        "OWNSERP_CACHE_MAX_BYTES",
        Some("the cache_max_bytes profile key"),
    ),
    (
        "OWNSERP_PER_CALL_CREDIT_CEILING",
        Some("the per_call_credit_ceiling profile key"),
    ),
    (
        "OWNSERP_SESSION_BUDGET_CREDITS",
        Some("the session_budget_credits profile key"),
    ),
    ("OWNSERP_RATE_LIMIT_PER_MINUTE", None),
    ("OWNSERP_ENABLE_BATCH", Some("the enable_batch profile key")),
    (
        "OWNSERP_ALLOWED_TOOLS",
        Some("the allowed_tools profile key"),
    ),
    (
        "OWNSERP_DEFAULT_FRESHNESS",
        Some("the default_freshness profile key"),
    ),
    (
        "OWNSERP_AUTO_RESOLVE_LINKS",
        Some("the auto_resolve_links profile key"),
    ),
    (
        "OWNSERP_REQUEST_TIMEOUT_SECS",
        Some("the request_timeout_secs profile key"),
    ),
    ("OWNSERP_REQUIRE_TOKEN", None),
];

static SKIPPED_ENTRIES_LOG: std::sync::Once = std::sync::Once::new();

type ApiKeyResolution = (Option<SecretString>, ApiKeySource, Option<String>);

pub(super) struct Resolver<'a> {
    tolerated: Option<&'a mut Vec<Error>>,
    sources: Vec<(&'static str, SettingSource)>,
    failed: Vec<&'static str>,
    skipped_entries: Vec<String>,
}

impl<'a> Resolver<'a> {
    pub(super) fn new(tolerated: Option<&'a mut Vec<Error>>) -> Self {
        Self {
            tolerated,
            sources: Vec::new(),
            failed: Vec::new(),
            skipped_entries: Vec::new(),
        }
    }

    pub(super) fn take_skipped_entries(&mut self) -> Vec<String> {
        std::mem::take(&mut self.skipped_entries)
    }

    pub(super) fn skip(&mut self, note: String) {
        self.skipped_entries.push(note);
    }

    pub(super) fn refuse(&mut self, name: &'static str, error: Error) -> Result<()> {
        match self.tolerated.as_deref_mut() {
            Some(problems) => {
                problems.push(error);
                self.failed.push(name);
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

    pub(super) const fn is_strict(&self) -> bool {
        self.tolerated.is_none()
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

    fn pick<T>(&mut self, name: &'static str, flag: Option<T>, profile: Option<T>) -> Option<T> {
        self.choose(name, flag, None, profile)
    }

    fn pick_bounded<T: PartialOrd + Display + Copy>(
        &mut self,
        name: &'static str,
        profile: Option<T>,
        default: T,
        valid: RangeInclusive<T>,
        rule: &str,
    ) -> Result<T> {
        let value = self.pick(name, None, profile).unwrap_or(default);
        if valid.contains(&value) {
            return Ok(value);
        }
        let origin = self.origin(name);
        self.refuse(name, Error::Config(format!("{origin} is {value}; {rule}")))?;
        Ok(default)
    }

    fn reference_number(
        &mut self,
        name: &'static str,
        profile: Option<toml::Value>,
    ) -> Option<u64> {
        let given = profile.and_then(|value| {
            let number = value
                .as_integer()
                .and_then(|number| u64::try_from(number).ok());
            if number.is_none() {
                self.skip(format!(
                    "{name} is not a whole number of 0 or more, so it is left out"
                ));
            }
            number
        });
        self.pick(name, None, given)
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

/// Checks the environment of this process and brings its settings file up to date, before anything reads it.
fn prepare_process(overrides: &Overrides) -> Result<()> {
    checked_process_env()?;
    keep_settings_up_to_date(overrides, &process_env);
    Ok(())
}

pub(super) fn keep_settings_up_to_date(
    overrides: &Overrides,
    env: &impl Fn(&str) -> Option<String>,
) {
    let (Some(profile), Some(state_dir)) = (
        chosen_path(overrides.profile.clone(), env),
        data_dir_from(env),
    ) else {
        return;
    };
    let upkeep = Upkeep {
        version: crate::VERSION,
        table: &TABLE,
        state_dir: &state_dir,
    };
    let Some(update) = upkeep.bring_up_to_date(&profile, SystemTime::now()) else {
        return;
    };
    let ledger_dir = Settings::ledger_dir_only_with(overrides.clone(), env).unwrap_or_default();
    crate::work_states::note_updated_settings(&ledger_dir, &update.message, &update.effect);
}

impl Settings {
    /// Resolves the settings from the flags, the process environment, the profile, and the OS keychain.
    pub fn load(overrides: Overrides) -> Result<Self> {
        prepare_process(&overrides)?;
        let mut settings = Self::load_with(overrides, process_env)?;
        settings.key_reader = Some(std::sync::Arc::new(keychain_get));
        Ok(settings)
    }

    /// Resolves the settings like `load`, but never looks into the OS keychain, for a command that sends nothing.
    pub fn load_without_keychain(overrides: Overrides) -> Result<Self> {
        prepare_process(&overrides)?;
        Self::load_with_keychain(overrides, process_env, || Ok(None))
    }

    /// Resolves the settings of a stdio server, which starts in any case. The error, when there is one, says why its paid
    /// tools stay closed: the list of allowed tools or the ledger folder is not known.
    pub fn load_for_stdio(overrides: Overrides) -> Result<(Self, Option<Error>)> {
        let refused = match Self::load(overrides.clone()) {
            Ok(settings) => return Ok((settings, None)),
            Err(error) => error,
        };
        if checked_process_env().is_err() {
            return Ok((Self::closed()?, Some(refused)));
        }
        let mut settings = Self::tolerating(overrides, process_env, keychain_get)?;
        settings.key_reader = Some(std::sync::Arc::new(keychain_get));
        let fault = settings.close_what_is_unknown().then_some(refused);
        Ok((settings, fault))
    }

    fn closed() -> Result<Self> {
        let mut settings = Self::tolerating(Overrides::default(), |_| None, || Ok(None))?;
        settings.close_what_is_unknown();
        Ok(settings)
    }

    fn tolerating<F, K>(overrides: Overrides, env: F, keychain: K) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
        K: FnOnce() -> Result<Option<SecretString>> + Send + 'static,
    {
        let mut problems = Vec::new();
        let is_key_given = setting_env(&env, "api_key").is_some();
        let mut settings = Self::build(overrides, &env, keychain, Some(&mut problems))?;
        for problem in problems.iter().map(Error::problem_text) {
            if problem.starts_with(API_KEY_ENV) || problem.starts_with(KEYCHAIN_KEY) {
                settings.api_key_error = Some(problem);
            } else {
                settings.skipped_entries.push(problem);
            }
        }
        if is_key_given {
            // A key in the keychain can belong to another account, so it never replaces a broken one of the environment.
            settings.api_key_source = ApiKeySource::Environment;
        }
        Ok(settings)
    }

    // A default here could open a tool that the operator closed, or write to another ledger.
    fn close_what_is_unknown(&mut self) -> bool {
        let is_unknown = |name: &str| self.failed.contains(&name);
        let is_closed = ["allowed_tools", "enable_batch", "ledger_dir"]
            .into_iter()
            .any(is_unknown);
        if is_unknown("ledger_dir") {
            self.costs.ledger_dir = PathBuf::new();
        }
        is_closed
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
        prepare_process(&overrides)?;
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
        prepare_process(&overrides)?;
        Self::token_sources_with(overrides, process_env)
    }

    /// Resolves the token sources with a custom environment lookup; a static token problem is reported, not raised.
    pub fn token_sources_with<F>(mut overrides: Overrides, env: F) -> Result<TokenSources>
    where
        F: Fn(&str) -> Option<String>,
    {
        let store = store_path(&mut overrides, &env)?;
        let flag_file = overrides.bearer_token_file.take();
        let static_names = readable_static_names(flag_file.as_deref(), &env);
        let mut resolver = Resolver::new(None);
        let _ = bearer_tokens(&mut resolver, false, flag_file, &env);
        Ok(TokenSources {
            store,
            static_names,
            static_problems: resolver.skipped_entries,
        })
    }

    /// Resolves only the token store path, without reading the static bearer tokens.
    pub fn token_store_path(overrides: Overrides) -> Result<PathBuf> {
        prepare_process(&overrides)?;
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
        prepare_process(&overrides)?;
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
        let removed_variables = removed_variables_in(|name| env(name).is_some());
        let (profile_path, mut profile) =
            resolve_profile(&mut resolver, overrides.profile.take(), env)?;
        let (api_key, api_key_source, api_key_error) =
            resolve_api_key(&mut resolver, env, keychain, KEYCHAIN_DEADLINE)?;
        let access = resolve_access(&mut resolver, env, &mut overrides, &mut profile)?;
        let costs = resolve_costs(&mut resolver, env, &mut overrides, &mut profile)?;
        let tools = resolve_tool_defaults(&mut resolver, &overrides, &profile)?;
        resolver.mark_profile_defaults_as_fallback();
        if resolver.is_strict() && !resolver.skipped_entries.is_empty() {
            // One command can read the settings several times, and one warning is enough.
            SKIPPED_ENTRIES_LOG
                .call_once(|| tracing::warn!("{}", resolver.skipped_entries.join("; ")));
        }
        Ok(Self {
            api_key,
            api_key_source,
            api_key_error,
            access,
            costs,
            tools,
            profile_path,
            profile_warning: profile.idle_keys_warning.take(),
            removed_variables,
            sources: resolver.sources,
            failed: resolver.failed,
            skipped_entries: resolver.skipped_entries,
            ignored_words: Vec::new(),
            key_reader: None,
        })
    }
}

impl Settings {
    /// These settings under the profile as it is now; a key that a running server cannot change keeps its value.
    pub(crate) fn with_profile_edits(&self) -> Result<Self> {
        let is_path_given = self.source("profile") != SettingSource::Default;
        let mut profile = load_profile(self.profile_path.as_deref(), is_path_given)?;
        let mut resolver = Resolver::new(None);
        checked_cache_bytes(&mut resolver, &profile)?;
        checked_request_timeout(&mut resolver, &profile)?;
        resolver.sources.clear();
        let mut edited = self.clone();
        let is_fixed = |name: &str| {
            matches!(
                self.source(name),
                SettingSource::Flag | SettingSource::Environment
            )
        };
        if !is_fixed("pack") {
            edited.costs.pack = resolver
                .pick("pack", None, profile.pack)
                .unwrap_or_default();
        }
        edited.costs.usd_per_1k = resolve_usd_rate(&mut resolver, profile.usd_per_1k)?;
        edited.costs.per_call_credit_ceiling = resolver.reference_number(
            "per_call_credit_ceiling",
            profile.per_call_credit_ceiling.take(),
        );
        edited.costs.session_budget_credits = resolver.reference_number(
            "session_budget_credits",
            profile.session_budget_credits.take(),
        );
        if !is_fixed("enable_batch") {
            edited.tools.enable_batch = resolver
                .pick("enable_batch", None, profile.enable_batch)
                .unwrap_or(true);
        }
        if !is_fixed("allowed_tools") {
            edited.tools.allowed_tools =
                resolve_allowed_tools(&mut resolver, None, profile.allowed_tools.take())?;
        }
        if !is_fixed("allowed_hosts") {
            edited.access.allowed_hosts =
                resolve_allowed_hosts(&mut resolver, &|_| None, profile.allowed_hosts.take())?;
        }
        edited.tools.default_freshness =
            resolve_freshness(&mut resolver, profile.default_freshness);
        edited.tools.auto_resolve_links = resolver
            .pick("auto_resolve_links", None, profile.auto_resolve_links)
            .unwrap_or(true);
        let skipped = resolver.take_skipped_entries();
        if skipped
            .iter()
            .any(|entry| !self.skipped_entries.contains(entry))
        {
            tracing::warn!("{}", skipped.join("; "));
        }
        edited.skipped_entries = self.access.skipped_tokens.clone();
        edited.skipped_entries.extend(skipped);
        edited
            .sources
            .retain(|(name, _)| !resolver.sources.iter().any(|(read, _)| read == name));
        edited.sources.extend(resolver.sources);
        edited.profile_warning = profile.idle_keys_warning.take();
        Ok(edited)
    }
}

fn checked_cache_bytes(resolver: &mut Resolver<'_>, profile: &Profile) -> Result<usize> {
    resolver.pick_bounded(
        "cache_max_bytes",
        profile.cache_max_bytes,
        DEFAULT_CACHE_MAX_BYTES,
        0..=MAX_CACHE_BYTES,
        &format!("the cap is {MAX_CACHE_BYTES} bytes (1 GiB)"),
    )
}

fn checked_request_timeout(resolver: &mut Resolver<'_>, profile: &Profile) -> Result<u64> {
    resolver.pick_bounded(
        "request_timeout_secs",
        profile.request_timeout_secs,
        DEFAULT_REQUEST_TIMEOUT_SECS,
        1..=MAX_REQUEST_TIMEOUT_SECS,
        &format!("use 1 to {MAX_REQUEST_TIMEOUT_SECS}"),
    )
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
    let (bearer_token_file, bearer_tokens) = bearer_tokens(
        resolver,
        http.unwrap_or(false),
        overrides.bearer_token_file.take(),
        env,
    );
    let skipped_tokens = resolver.skipped_entries.clone();
    let token_store = token_store(
        resolver,
        overrides.token_store.take(),
        env,
        profile.token_store.take(),
    )?;
    Ok(Access {
        http: http.unwrap_or(false),
        bind: bind.unwrap_or_else(|| DEFAULT_BIND.to_owned()),
        has_ignored_token_variable: bearer_token_file.is_some()
            && non_empty_env(env, BEARER_TOKENS_ENV).is_some(),
        bearer_tokens,
        bearer_token_file,
        skipped_tokens,
        token_store,
        allowed_hosts: resolve_allowed_hosts(resolver, env, profile.allowed_hosts.take())?,
    })
}

fn resolve_costs(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    overrides: &mut Overrides,
    profile: &mut Profile,
) -> Result<Costs> {
    let pack = resolver.pick("pack", overrides.pack, profile.pack);
    let usd_per_1k = resolve_usd_rate(resolver, profile.usd_per_1k)?;
    let cache_ttl_secs = resolver.pick(
        "cache_ttl_secs",
        overrides.cache_ttl_secs,
        profile.cache_ttl_secs,
    );
    let cache_max_bytes = checked_cache_bytes(resolver, profile)?;
    let ledger_dir = ledger_dir(
        resolver,
        overrides.ledger_dir.take(),
        env,
        profile.ledger_dir.take(),
    )?;
    Ok(Costs {
        pack: pack.unwrap_or_default(),
        usd_per_1k,
        cache_ttl_secs: cache_ttl_secs.unwrap_or(DEFAULT_CACHE_TTL_SECS),
        cache_max_bytes,
        ledger_dir,
        per_call_credit_ceiling: resolver.reference_number(
            "per_call_credit_ceiling",
            profile.per_call_credit_ceiling.take(),
        ),
        session_budget_credits: resolver.reference_number(
            "session_budget_credits",
            profile.session_budget_credits.take(),
        ),
    })
}

fn resolve_tool_defaults(
    resolver: &mut Resolver<'_>,
    overrides: &Overrides,
    profile: &Profile,
) -> Result<ToolDefaults> {
    let enable_batch = resolver.pick("enable_batch", overrides.enable_batch, profile.enable_batch);
    let request_timeout_secs = checked_request_timeout(resolver, profile)?;
    let allowed_tools = resolve_allowed_tools(
        resolver,
        overrides.allowed_tools.clone(),
        profile.allowed_tools.clone(),
    )?;
    let default_freshness = resolve_freshness(resolver, profile.default_freshness);
    let auto_resolve_links = resolver.pick("auto_resolve_links", None, profile.auto_resolve_links);
    Ok(ToolDefaults {
        enable_batch: enable_batch.unwrap_or(true),
        allowed_tools,
        request_timeout_secs,
        default_freshness,
        auto_resolve_links: auto_resolve_links.unwrap_or(true),
    })
}

fn resolve_allowed_tools(
    resolver: &mut Resolver<'_>,
    flag: Option<Vec<String>>,
    profile: Option<Vec<String>>,
) -> Result<Option<Vec<String>>> {
    let is_flag_given = flag.is_some();
    let Some(names) = resolver.pick("allowed_tools", flag, profile) else {
        return Ok(None);
    };
    let origin = if is_flag_given {
        "--allowed-tools"
    } else {
        resolver.origin("allowed_tools")
    };
    let checked = checked_tool_names(resolver, origin, &names);
    resolver.tolerate("allowed_tools", checked)
}

fn checked_tool_names(
    resolver: &mut Resolver<'_>,
    origin: &str,
    names: &[String],
) -> Result<Vec<String>> {
    let mut unknown_names: Vec<String> = Vec::new();
    let mut checked_names: Vec<String> = Vec::new();
    for name in names
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if crate::tools::specs::find(name).is_none() {
            unknown_names.push(crate::text::tool_label(name));
            continue;
        }
        if !checked_names
            .iter()
            .any(|checked_name| checked_name == name)
        {
            checked_names.push(name.to_owned());
        }
    }
    let unknown_names_message = (!unknown_names.is_empty()).then(|| {
        let known_names: Vec<&str> = crate::tools::specs::SPECS
            .iter()
            .map(|spec| spec.name)
            .collect();
        format!(
            "{origin} names {}, which is not a tool; use only these names: {}",
            unknown_names.join(", "),
            known_names.join(", ")
        )
    });
    if checked_names.is_empty() {
        if let Some(message) = unknown_names_message {
            return Err(Error::Config(message));
        }
        return Err(Error::Config(format!(
            "{origin} names no tool; name at least one tool, or unset it to serve every tool the other settings turn on"
        )));
    }
    if let Some(message) = unknown_names_message {
        resolver.skip(format!("{message}; the unknown name is skipped"));
    }
    Ok(checked_names)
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
    let Some(hosts) = hosts else {
        return Ok(None);
    };
    let origin = resolver.origin("allowed_hosts");
    let (valid_hosts, invalid_hosts): (Vec<String>, Vec<String>) =
        hosts.into_iter().partition(|entry| is_host_entry(entry));
    let problems: Vec<String> = invalid_hosts
        .iter()
        .map(|entry| {
            format!(
                "{origin} holds {entry:?}, which is not a host or host:port; write a name such as api.example.com or api.example.com:443, and an IPv6 address in brackets such as [::1], with no scheme, path, or wildcard"
            )
        })
        .collect();
    if valid_hosts.is_empty() {
        for problem in problems {
            resolver.refuse("allowed_hosts", Error::Config(problem))?;
        }
        return Ok(None);
    }
    for problem in problems {
        resolver.skip(format!("{problem}; that entry is skipped"));
    }
    Ok(Some(valid_hosts))
}

fn without_userinfo(entry: String) -> String {
    match entry.rsplit_once('@') {
        Some((_, host)) => format!("<hidden>@{host}"),
        None => entry,
    }
}

fn resolve_usd_rate(resolver: &mut Resolver<'_>, profile: Option<f64>) -> Result<Option<f64>> {
    let rate = resolver.pick("usd_per_1k", None, profile);
    match rate {
        Some(rate) if !rate.is_finite() || rate < 0.0 => {
            resolver.refuse(
                "usd_per_1k",
                Error::Config(format!(
                    "the USD rate {rate} is not a finite, non-negative number; set the usd_per_1k profile key"
                )),
            )?;
            Ok(None)
        }
        rate => Ok(rate),
    }
}

fn resolve_freshness(
    resolver: &mut Resolver<'_>,
    profile: Option<TimeFilter>,
) -> Option<TimeFilter> {
    match resolver.pick("default_freshness", None, profile) {
        None => Some(TimeFilter::Year),
        Some(TimeFilter::All) => None,
        Some(filter) => Some(filter),
    }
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
        format!("{KEYCHAIN_KEY} {problem}; store it again with `ownserp config set-api-key`")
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

/// The removed variables set in this process's environment, each with its new name when it has one.
pub fn removed_variables_set() -> Vec<(String, Option<String>)> {
    removed_variables_in(|name| std::env::var_os(name).is_some())
}

fn removed_variables_in(is_set: impl Fn(&str) -> bool) -> Vec<(String, Option<String>)> {
    REMOVED_VARIABLES
        .iter()
        .filter(|(old, _)| is_set(old))
        .map(|(old, new)| ((*old).to_owned(), new.map(str::to_owned)))
        .collect()
}

pub(super) fn is_removed_variable(name: &str) -> bool {
    REMOVED_VARIABLES.iter().any(|(old, _)| *old == name)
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
    let env_var = env_var_named(name)?;
    non_empty_env(env, env_var).map(|value| (env_var, value))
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
    fn a_profile_value_of_the_wrong_type_names_its_key() {
        let error = load(
            "enable-batch-text",
            "enable_batch = \"yes\"\n",
            &[],
            base_overrides(),
        )
        .expect_err("not a bool");
        assert_eq!(error.code(), "ownserp.config_error");
        let text = error.to_string();
        assert!(text.contains(" in enable_batch: "), "{text}");
        assert!(text.contains("a boolean"), "{text}");
    }

    #[test]
    fn a_setting_reads_its_variable_name_from_the_knob_table() {
        let env = |name: &str| match name {
            "OWNSERP_BIND" => Some(" 127.0.0.1:9000 ".to_owned()),
            "OWNSERP_PACK" => Some("scale".to_owned()),
            _ => None,
        };
        assert_eq!(
            setting_env(&env, "bind"),
            Some(("OWNSERP_BIND", "127.0.0.1:9000".to_owned()))
        );
        assert_eq!(setting_env(&env, "pack"), None);
        assert_eq!(setting_env(&env, "http"), None);
        assert_eq!(setting_env(&env, "no_such_setting"), None);
    }

    #[test]
    fn only_the_bootstrap_settings_have_a_variable() {
        for name in [
            "profile",
            "api_key",
            "bind",
            "token_store",
            "allowed_hosts",
            "ledger_dir",
        ] {
            assert!(env_var_named(name).is_some(), "{name}");
        }
        for name in [
            "pack",
            "usd_per_1k",
            "cache_ttl_secs",
            "cache_max_bytes",
            "per_call_credit_ceiling",
            "session_budget_credits",
            "enable_batch",
            "allowed_tools",
            "default_freshness",
            "auto_resolve_links",
            "request_timeout_secs",
        ] {
            assert_eq!(env_var_named(name), None, "{name}");
            let removed_name = format!("OWNSERP_{}", name.to_ascii_uppercase());
            let replacement = format!("the {name} profile key");
            let expected = (removed_name.as_str(), Some(replacement.as_str()));
            assert!(REMOVED_VARIABLES.contains(&expected), "{removed_name}");
        }
        assert!(knob_named("require_token").is_none());
        assert!(REMOVED_VARIABLES.contains(&("OWNSERP_REQUIRE_TOKEN", None)));
    }

    #[test]
    fn every_removed_variable_names_a_setting_that_exists_and_is_never_read() {
        for (removed_name, new) in REMOVED_VARIABLES {
            assert!(
                KNOBS.iter().all(|knob| knob.env_var != Some(*removed_name)),
                "{removed_name} is removed and still read"
            );
            let Some(text) = new else {
                continue;
            };
            let knob = KNOBS
                .iter()
                .find(|knob| knob.env_var == Some(*text))
                .or_else(|| {
                    let key = text.strip_prefix("the ")?.strip_suffix(" profile key")?;
                    KNOBS.iter().find(|knob| knob.profile_key == Some(key))
                })
                .unwrap_or_else(|| panic!("{removed_name} points at {text}, which no setting has"));
            let settings = load(
                &format!("removed-{}", knob.name),
                "",
                &[(removed_name, "not a value")],
                base_overrides(),
            )
            .unwrap_or_else(|error| panic!("{removed_name} was read: {error}"));
            assert_eq!(
                settings.removed_variables(),
                vec![((*removed_name).to_owned(), Some((*text).to_owned()))]
            );
            assert!(
                !settings
                    .sources
                    .iter()
                    .any(|(name, source)| *name == knob.name
                        && *source == SettingSource::Environment),
                "{removed_name} set {} from the environment",
                knob.name
            );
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
        let mut problems = Vec::new();
        let mut resolver = Resolver::new(Some(&mut problems));
        let kept = resolver
            .pick_bounded(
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
                "request_timeout_secs",
                Some(700_u64),
                30,
                1..=600,
                "use 1 to 600",
            )
            .expect("tolerated");
        assert_eq!(fallback, 30);
        let unset = resolver
            .pick_bounded("request_timeout_secs", None, 30, 1..=600, "use 1 to 600")
            .expect("unset");
        assert_eq!(unset, 30);
        assert_eq!(
            problems.iter().map(ToString::to_string).collect::<Vec<_>>(),
            vec!["configuration: request_timeout_secs is 700; use 1 to 600".to_owned()]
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
        assert_eq!(env_set.default_freshness(), Some(TimeFilter::Year));
        assert_eq!(
            env_set.removed_variables(),
            vec![(
                "OWNSERP_DEFAULT_FRESHNESS".to_owned(),
                Some("the default_freshness profile key".to_owned())
            )]
        );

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
            "default_freshness = \"decade\"\n",
            &[],
            base_overrides(),
        )
        .expect_err("not a freshness name")
        .to_string();
        assert!(
            bad.contains("decade is not hour, day, week, month, year, or all"),
            "{bad}"
        );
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
    fn the_usd_override_reads_from_the_profile_and_never_from_the_environment() {
        let settings = load(
            "usd",
            "usd_per_1k = 0.42\n",
            &[("SERPER_API_KEY", "test-key"), ("OWNSERP_USD_PER_1K", "9")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(settings.usd_per_1k(), Some(0.42));
        assert_eq!(settings.source("usd_per_1k"), SettingSource::Profile);
        assert_eq!(
            settings.removed_variables(),
            vec![(
                "OWNSERP_USD_PER_1K".to_owned(),
                Some("the usd_per_1k profile key".to_owned())
            )]
        );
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
    fn a_non_finite_or_negative_rate_is_refused() {
        for (label, body, shown) in [
            ("usdnan", "usd_per_1k = nan\n", "NaN"),
            ("usdneg", "usd_per_1k = -1.5\n", "-1.5"),
        ] {
            let error = load(
                label,
                body,
                &[("SERPER_API_KEY", "test-key")],
                base_overrides(),
            )
            .expect_err("must fail");
            assert_eq!(
                error.to_string(),
                format!(
                    "configuration: the USD rate {shown} is not a finite, non-negative number; set the usd_per_1k profile key"
                )
            );
        }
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
    fn a_host_entry_that_could_never_match_is_skipped_by_name_and_refused_when_it_is_the_only_one()
    {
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
            .expect("the good host loads");
            assert_eq!(
                from_env.allowed_hosts(),
                Some(&["localhost".to_owned()][..])
            );
            assert!(
                from_env
                    .http_refusals()
                    .iter()
                    .all(|refusal| !refusal.to_string().contains(entry)),
                "a host says nothing about tokens"
            );
            let text = from_env.skipped_entries().join("\n");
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
    fn a_tolerated_host_list_with_no_good_entry_is_a_problem_and_names_no_host() {
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            base_overrides(),
            |name| (name == "OWNSERP_ALLOWED_HOSTS").then(|| "https://api.example.com".to_owned()),
            || Ok(None),
        )
        .expect("tolerant");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("is not a host or host:port"),
            "{problems:?}"
        );
        assert_eq!(settings.allowed_hosts(), None);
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
    fn the_credit_limits_come_from_the_profile_and_never_from_the_environment() {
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
        assert_eq!(settings.per_call_credit_ceiling(), Some(9));
        assert_eq!(
            settings.session_budget_credits(),
            Some(crate::Credits::new(90))
        );
        assert_eq!(
            settings.removed_variables(),
            vec![
                (
                    "OWNSERP_PER_CALL_CREDIT_CEILING".to_owned(),
                    Some("the per_call_credit_ceiling profile key".to_owned())
                ),
                (
                    "OWNSERP_SESSION_BUDGET_CREDITS".to_owned(),
                    Some("the session_budget_credits profile key".to_owned())
                ),
            ]
        );
    }

    #[test]
    fn a_credit_number_that_cannot_be_used_is_named_and_stops_no_start() {
        let settings = load(
            "numbers-bad",
            "per_call_credit_ceiling = \"many\"\nsession_budget_credits = -5\n",
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
        .expect("the settings load");
        assert_eq!(settings.per_call_credit_ceiling(), None);
        assert_eq!(settings.session_budget_credits(), None);
        assert_eq!(
            settings.skipped_entries(),
            [
                "per_call_credit_ceiling is not a whole number of 0 or more, so it is left out",
                "session_budget_credits is not a whole number of 0 or more, so it is left out"
            ]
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
            "cache_max_bytes = 1073741825\n",
            &[("OWNSERP_CACHE_MAX_BYTES", "1024")],
            base_overrides(),
        )
        .expect_err("must fail");
        assert_eq!(
            error.to_string(),
            "configuration: cache_max_bytes is 1073741825; the cap is 1073741824 bytes (1 GiB)"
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
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_USD_PER_1K", "1.5"),
            ],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(
            settings.removed_variables(),
            vec![(
                "OWNSERP_USD_PER_1K".to_owned(),
                Some("the usd_per_1k profile key".to_owned())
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
    fn the_removed_require_token_variable_is_named_with_no_replacement() {
        let settings = load(
            "removed-require-token",
            "",
            &[("OWNSERP_REQUIRE_TOKEN", "false")],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(
            settings.removed_variables(),
            vec![("OWNSERP_REQUIRE_TOKEN".to_owned(), None)]
        );
        assert!(
            settings
                .describe()
                .iter()
                .all(|row| row.name != "require_token")
        );
    }

    #[test]
    fn allowed_tools_reads_the_flag_then_the_profile_and_never_the_environment() {
        let profile = "allowed_tools = [\"search\", \"usage\"]\n";
        let from_profile =
            load("allowed-profile", profile, &[], base_overrides()).expect("settings");
        assert_eq!(
            from_profile.allowed_tools(),
            Some(&["search".to_owned(), "usage".to_owned()][..])
        );
        assert_eq!(from_profile.source("allowed_tools"), SettingSource::Profile);
        let env = [("OWNSERP_ALLOWED_TOOLS", "news")];
        let env_ignored = load("allowed-env", profile, &env, base_overrides()).expect("settings");
        assert_eq!(
            env_ignored.allowed_tools(),
            Some(&["search".to_owned(), "usage".to_owned()][..])
        );
        assert_eq!(
            env_ignored.removed_variables(),
            vec![(
                "OWNSERP_ALLOWED_TOOLS".to_owned(),
                Some("the allowed_tools profile key".to_owned())
            )]
        );
        let untidy = load(
            "allowed-untidy",
            "allowed_tools = [\" news \", \"search\", \"news\"]\n",
            &[],
            base_overrides(),
        )
        .expect("settings");
        assert_eq!(
            untidy.allowed_tools(),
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
    fn allowed_tools_skips_an_unknown_name_and_refuses_a_list_with_no_tool_left() {
        let mixed = load(
            "allowed-mixed",
            "allowed_tools = [\"search\", \"crawl\"]\n",
            &[],
            base_overrides(),
        )
        .expect("the known tool loads");
        assert_eq!(mixed.allowed_tools(), Some(&["search".to_owned()][..]));
        assert_eq!(mixed.skipped_entries().len(), 1);
        assert!(mixed.skipped_entries()[0].contains("names crawl, which is not a tool"));
        let unknown = load(
            "allowed-unknown",
            "allowed_tools = [\"crawl\"]\n",
            &[],
            base_overrides(),
        )
        .expect_err("an unknown tool is a config error");
        assert_eq!(unknown.code(), "ownserp.config_error");
        let message = unknown.to_string();
        assert!(
            message.starts_with("configuration: allowed_tools names crawl, which is not a tool"),
            "{message}"
        );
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
            "allowed_tools = [\"search\", \"batch\"]\nenable_batch = false\n",
            &[],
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
