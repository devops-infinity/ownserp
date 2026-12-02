use std::fmt::Display;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use secrecy::SecretString;

use super::dirs::{checked_process_env, ledger_dir, process_env};
use super::keychain::{KEYCHAIN_DEADLINE, keychain_get, keychain_within};
use super::network::trusted_proxies;
use super::profile::{Profile, resolve_profile};
use super::tokens::bearer_tokens;
use super::{
    Access, BEARER_TOKENS_ENV, Costs, KNOBS, Overrides, REQUIRE_TOKEN_ENV, SettingSource, Settings,
    ToolDefaults, in_container_from, parse_pack_name,
};
use crate::error::{Error, Result};
use crate::types::{ApiKeySource, PackTier, TimeFilter};

const DEFAULT_BIND: &str = "127.0.0.1:8777";
const DEFAULT_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const MAX_CACHE_BYTES: usize = 1024 * 1024 * 1024;
const MAX_REQUEST_TIMEOUT_SECS: u64 = 600;
const API_KEY_MAX_CHARS: usize = 512;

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
        env_var: &str,
        flag: Option<T>,
        profile: Option<T>,
    ) -> Result<Option<T>> {
        let from_env = self.tolerate(name, env_parse::<T>(env, env_var))?.flatten();
        Ok(self.choose(name, flag, from_env, profile))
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

impl Settings {
    pub fn load(overrides: Overrides) -> Result<Self> {
        checked_process_env()?;
        Self::load_with(overrides, process_env)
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
        checked_process_env()?;
        Self::ledger_dir_only_with(overrides, process_env)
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
        checked_process_env()?;
        Self::load_tolerant_with(overrides, process_env)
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
        let removed_variables = REMOVED_VARIABLES
            .iter()
            .filter(|(old, _)| env(old).is_some())
            .map(|(old, new)| ((*old).to_owned(), (*new).to_owned()))
            .collect();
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
            in_container: in_container_from(env),
            profile_path,
            removed_variables,
            sources: resolver.sources,
            failed: resolver.failed,
        })
    }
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
    let (key, source, error) = match non_empty_env(env, "SERPER_API_KEY") {
        Some(value) => match resolver.tolerate("api_key", checked_key(value))? {
            Some(key) => (Some(key), ApiKeySource::Environment, None),
            None => (None, ApiKeySource::Missing, None),
        },
        None => match keychain_within(keychain, deadline) {
            Ok(Some(key)) => (Some(key), ApiKeySource::Keychain, None),
            Ok(None) => (None, ApiKeySource::Missing, None),
            Err(text) => (None, ApiKeySource::Missing, Some(text)),
        },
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
    let bind_env = non_empty_env(env, "OWNSERP_BIND");
    let bind = resolver.choose("bind", overrides.bind.take(), bind_env, profile.bind.take());
    let (bearer_token_file, bearer_tokens) =
        bearer_tokens(resolver, overrides.bearer_token_file.take(), env)?;
    let require_token = resolver.pick(
        env,
        "require_token",
        REQUIRE_TOKEN_ENV,
        overrides.require_token,
        profile.require_token,
    )?;
    Ok(Access {
        http: http.unwrap_or(false),
        bind: bind.unwrap_or_else(|| DEFAULT_BIND.to_owned()),
        ignored_token_variable: bearer_token_file.is_some()
            && non_empty_env(env, BEARER_TOKENS_ENV).is_some(),
        bearer_tokens,
        bearer_token_file,
        require_token: require_token.unwrap_or(false),
        allowed_hosts: resolve_allowed_hosts(resolver, env, profile.allowed_hosts.take())?,
        trusted_proxies: trusted_proxies(resolver, env, profile.trusted_proxies.take())?,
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
        "OWNSERP_CACHE_TTL_SECS",
        overrides.cache_ttl_secs,
        profile.cache_ttl_secs,
    )?;
    let cache_max_bytes = resolver.pick(
        env,
        "cache_max_bytes",
        "OWNSERP_CACHE_MAX_BYTES",
        None,
        profile.cache_max_bytes,
    )?;
    let cache_max_bytes = check_bound(
        resolver,
        "cache_max_bytes",
        cache_max_bytes.unwrap_or(DEFAULT_CACHE_MAX_BYTES),
        0..=MAX_CACHE_BYTES,
        &format!("the cap is {MAX_CACHE_BYTES} bytes (1 GiB)"),
        DEFAULT_CACHE_MAX_BYTES,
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
            "OWNSERP_PER_CALL_CREDIT_CEILING",
            None,
            profile.per_call_credit_ceiling,
        )?,
        session_budget_credits: resolver.pick(
            env,
            "session_budget_credits",
            "OWNSERP_SESSION_BUDGET_CREDITS",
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
        "OWNSERP_ENABLE_BATCH",
        overrides.enable_batch,
        profile.enable_batch,
    )?;
    let request_timeout_secs = resolver.pick(
        env,
        "request_timeout_secs",
        "OWNSERP_REQUEST_TIMEOUT_SECS",
        None,
        profile.request_timeout_secs,
    )?;
    let request_timeout_secs = check_bound(
        resolver,
        "request_timeout_secs",
        request_timeout_secs.unwrap_or(DEFAULT_REQUEST_TIMEOUT_SECS),
        1..=MAX_REQUEST_TIMEOUT_SECS,
        &format!("use 1 to {MAX_REQUEST_TIMEOUT_SECS}"),
        DEFAULT_REQUEST_TIMEOUT_SECS,
    )?;
    let default_freshness = resolve_freshness(resolver, env, profile.default_freshness)?;
    let auto_resolve_links = resolver.pick(
        env,
        "auto_resolve_links",
        "OWNSERP_AUTO_RESOLVE_LINKS",
        None,
        profile.auto_resolve_links,
    )?;
    Ok(ToolDefaults {
        enable_batch: enable_batch.unwrap_or(false),
        request_timeout_secs,
        default_freshness,
        auto_resolve_links: auto_resolve_links.unwrap_or(true),
    })
}

fn resolve_allowed_hosts(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile_hosts: Option<Vec<String>>,
) -> Result<Option<Vec<String>>> {
    let env_hosts = env("OWNSERP_ALLOWED_HOSTS")
        .map(|raw| parse_host_list(&raw))
        .filter(|hosts| !hosts.is_empty());
    let profile_hosts = match (&env_hosts, profile_hosts) {
        (None, Some(hosts)) => resolver.tolerate("allowed_hosts", clean_profile_hosts(hosts))?,
        _ => None,
    };
    Ok(resolver.choose("allowed_hosts", None, env_hosts, profile_hosts))
}

fn resolve_usd_rate(
    resolver: &mut Resolver<'_>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<f64>,
) -> Result<Option<f64>> {
    let rate = resolver.pick(env, "usd_per_1k", "OWNSERP_USD_PER_1K", None, profile)?;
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
    let from_env = match non_empty_env(env, "OWNSERP_DEFAULT_FRESHNESS") {
        Some(raw) => resolver.tolerate(
            "default_freshness",
            TimeFilter::from_name(&raw).ok_or_else(|| {
                Error::Config(format!(
                    "OWNSERP_DEFAULT_FRESHNESS is {raw}; use hour, day, week, month, year, or all"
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

fn check_bound<T: PartialOrd + Display>(
    resolver: &mut Resolver<'_>,
    name: &'static str,
    value: T,
    valid: RangeInclusive<T>,
    rule: &str,
    default: T,
) -> Result<T> {
    if valid.contains(&value) {
        return Ok(value);
    }
    let origin = resolver.origin(name);
    resolver.refuse(name, Error::Config(format!("{origin} is {value}; {rule}")))?;
    Ok(default)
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

fn key_shape_error(key: &str) -> Option<String> {
    if key.chars().count() > API_KEY_MAX_CHARS {
        return Some(format!(
            "SERPER_API_KEY is longer than {API_KEY_MAX_CHARS} characters; copy the key from https://serper.dev/api-keys again"
        ));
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

fn env_parse<T: FromStr>(env: &impl Fn(&str) -> Option<String>, name: &str) -> Result<Option<T>> {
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

pub(super) fn non_empty_env(env: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{base_overrides, load};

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
        assert!(key_shape_error(&"k".repeat(API_KEY_MAX_CHARS)).is_none());
        let problem = key_shape_error(&long).expect("too long");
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
                "OWNSERP_USD_PER_1K".to_owned()
            )]
        );
        assert_eq!(settings.usd_per_1k(), None);
    }
}
