mod dirs;
mod keychain;
mod network;
mod profile;
mod resolve;
#[cfg(test)]
pub(crate) mod test_support;
mod tokens;

use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::token_store::{TokenStore, name_clash_message};
use crate::types::{ApiKeySource, PackTier, TimeFilter};
use crate::utc::unix_now;

pub(crate) use dirs::default_data_dir;
pub(crate) use dirs::process_env;
pub(crate) use dirs::{config_dir_from, local_app_data_dir_from};
pub use keychain::{
    KeychainDeletion, KeychainLookup, keychain_delete, keychain_lookup, keychain_set,
};
pub(crate) use network::{HostIdentity, bind_host, bind_is_loopback, parse_host};
pub use resolve::{api_key_problem, removed_variables_set};
pub(crate) use tokens::{MAX_TOKEN_NAME_CHARS, read_private_text_retrying, valid_token_name};

/// The environment variable that holds the Serper API key.
pub const API_KEY_ENV: &str = "SERPER_API_KEY";
const MIN_BEARER_TOKEN_CHARS: usize = 32;
const MIN_BEARER_TOKEN_DISTINCT_CHARS: usize = 10;
const MAX_BEARER_TOKEN_RUN: usize = 8;
const BEARER_TOKENS_ENV: &str = "OWNSERP_BEARER_TOKENS";
const BEARER_TOKEN_FILE_ENV: &str = "OWNSERP_BEARER_TOKEN_FILE";
const TOKEN_STORE_ENV: &str = "OWNSERP_TOKEN_STORE";
const SESSION_BUDGET_ENV: &str = "OWNSERP_SESSION_BUDGET_CREDITS";
const PER_CALL_CEILING_ENV: &str = "OWNSERP_PER_CALL_CREDIT_CEILING";
const ALLOWED_TOOLS_SETTING: &str = "allowed_tools";

/// Settings given as command-line flags; each one wins over the environment and the profile.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Overrides {
    /// Serve Streamable HTTP instead of stdio.
    pub http: Option<bool>,
    /// Address and port the HTTP server listens on.
    pub bind: Option<String>,
    /// Path of the TOML profile file.
    pub profile: Option<PathBuf>,
    /// Directory that holds the cost ledger.
    pub ledger_dir: Option<PathBuf>,
    /// Serper credit pack, which sets the price per 1,000 credits.
    pub pack: Option<PackTier>,
    /// How long a cached response stays fresh, in seconds.
    pub cache_ttl_secs: Option<u64>,
    /// Turns on the batch search tool.
    pub enable_batch: Option<bool>,
    /// Names of the only tools the server lists and runs.
    pub allowed_tools: Option<Vec<String>>,
    /// File that lists the static bearer tokens for HTTP callers.
    pub bearer_token_file: Option<PathBuf>,
    /// Path of the managed bearer token store.
    pub token_store: Option<PathBuf>,
}

/// Where bearer tokens come from: the managed store and the static tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TokenSources {
    /// Path of the managed token store file.
    pub store: PathBuf,
    /// Names of the tokens from OWNSERP_BEARER_TOKENS or the bearer token file that could be read.
    pub static_names: Vec<String>,
    /// Problems with OWNSERP_BEARER_TOKENS or the bearer token file; empty when both read cleanly.
    pub static_problems: Vec<String>,
}

#[derive(Debug, Default)]
struct TokenCensus {
    usable: usize,
    problems: Vec<String>,
}

/// Where a setting's value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SettingSource {
    /// No source set it, so the built-in default applies.
    Default,
    /// Set by a key in the profile file.
    Profile,
    /// Set by an environment variable.
    Environment,
    /// Set by a command-line flag.
    Flag,
    /// Read from the OS keychain.
    Keychain,
    /// Read from the bearer token file.
    File,
    /// The configured value was invalid, so the default applies.
    Fallback,
}

impl SettingSource {
    /// Short text for this source, as shown in the settings report.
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

/// One row of the settings report: a value and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SettingRow {
    /// Setting name in snake_case.
    pub name: &'static str,
    /// Value as shown to the user, with secrets masked.
    pub value: String,
    /// Where the value came from.
    pub source: SettingSource,
    /// Environment variable, profile key, or flag that set the value, or `bearer_token_file` for a token file.
    pub set_by: Option<&'static str>,
    /// Environment variable that sets this setting, if any.
    pub env_var: Option<&'static str>,
    /// Profile key that sets this setting, if any.
    pub profile_key: Option<&'static str>,
    /// Command-line flag that sets this setting, if any.
    pub flag: Option<&'static str>,
    /// Extra remark about the value, such as a variable that is set and ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

struct Knob {
    name: &'static str,
    env_var: Option<&'static str>,
    profile_key: Option<&'static str>,
    flag: Option<&'static str>,
    display: fn(&Settings) -> String,
}

const fn knob(
    name: &'static str,
    env_var: Option<&'static str>,
    profile_key: Option<&'static str>,
    flag: Option<&'static str>,
    display: fn(&Settings) -> String,
) -> Knob {
    Knob {
        name,
        env_var,
        profile_key,
        flag,
        display,
    }
}

const KNOBS: &[Knob] = &[
    knob(
        "profile",
        Some("OWNSERP_PROFILE"),
        None,
        Some("--profile"),
        show_profile,
    ),
    knob(
        "api_key",
        Some(API_KEY_ENV),
        None,
        None,
        Settings::masked_key,
    ),
    knob(
        "http",
        None,
        Some("http"),
        Some("--http/--no-http"),
        show_http,
    ),
    knob(
        "bind",
        Some("OWNSERP_BIND"),
        Some("bind"),
        Some("--bind"),
        show_bind,
    ),
    knob(
        "bearer_token_file",
        Some(BEARER_TOKEN_FILE_ENV),
        None,
        Some("--bearer-token-file"),
        show_bearer_token_file,
    ),
    knob(
        "bearer_tokens",
        Some(BEARER_TOKENS_ENV),
        None,
        None,
        show_bearer_tokens,
    ),
    knob(
        "require_token",
        Some("OWNSERP_REQUIRE_TOKEN"),
        Some("require_token"),
        None,
        show_require_token,
    ),
    knob(
        "token_store",
        Some(TOKEN_STORE_ENV),
        Some("token_store"),
        Some("--token-store"),
        show_token_store,
    ),
    knob(
        "allowed_hosts",
        Some("OWNSERP_ALLOWED_HOSTS"),
        Some("allowed_hosts"),
        None,
        show_allowed_hosts,
    ),
    knob(
        "rate_limit_per_minute",
        Some("OWNSERP_RATE_LIMIT_PER_MINUTE"),
        Some("rate_limit_per_minute"),
        None,
        show_rate_limit_per_minute,
    ),
    knob(
        "pack",
        Some("OWNSERP_PACK"),
        Some("pack"),
        Some("--pack"),
        show_pack,
    ),
    knob(
        "usd_per_1k",
        Some("OWNSERP_USD_PER_1K"),
        Some("usd_per_1k"),
        None,
        show_usd_per_1k,
    ),
    knob(
        "cache_ttl_secs",
        Some("OWNSERP_CACHE_TTL_SECS"),
        Some("cache_ttl_secs"),
        Some("--cache-ttl"),
        show_cache_ttl_secs,
    ),
    knob(
        "cache_max_bytes",
        Some("OWNSERP_CACHE_MAX_BYTES"),
        Some("cache_max_bytes"),
        None,
        show_cache_max_bytes,
    ),
    knob(
        "ledger_dir",
        Some("OWNSERP_LEDGER_DIR"),
        Some("ledger_dir"),
        Some("--ledger-dir"),
        show_ledger_dir,
    ),
    knob(
        "per_call_credit_ceiling",
        Some(PER_CALL_CEILING_ENV),
        Some("per_call_credit_ceiling"),
        None,
        show_per_call_credit_ceiling,
    ),
    knob(
        "session_budget_credits",
        Some(SESSION_BUDGET_ENV),
        Some("session_budget_credits"),
        None,
        show_session_budget_credits,
    ),
    knob(
        "enable_batch",
        Some("OWNSERP_ENABLE_BATCH"),
        Some("enable_batch"),
        Some("--enable-batch/--no-batch"),
        show_enable_batch,
    ),
    knob(
        ALLOWED_TOOLS_SETTING,
        Some("OWNSERP_ALLOWED_TOOLS"),
        Some("allowed_tools"),
        Some("--allowed-tools"),
        show_allowed_tools,
    ),
    knob(
        "request_timeout_secs",
        Some("OWNSERP_REQUEST_TIMEOUT_SECS"),
        Some("request_timeout_secs"),
        None,
        show_request_timeout_secs,
    ),
    knob(
        "default_freshness",
        Some("OWNSERP_DEFAULT_FRESHNESS"),
        Some("default_freshness"),
        None,
        show_default_freshness,
    ),
    knob(
        "auto_resolve_links",
        Some("OWNSERP_AUTO_RESOLVE_LINKS"),
        Some("auto_resolve_links"),
        None,
        show_auto_resolve_links,
    ),
];

fn knob_named(name: &str) -> Option<&'static Knob> {
    KNOBS.iter().find(|knob| knob.name == name)
}

fn env_var_named(name: &str) -> Option<&'static str> {
    knob_named(name).and_then(|knob| knob.env_var)
}

const fn set_by_for(knob: &Knob, source: SettingSource) -> Option<&'static str> {
    match source {
        SettingSource::Environment => knob.env_var,
        SettingSource::Profile => knob.profile_key,
        SettingSource::Flag => knob.flag,
        SettingSource::File => Some("bearer_token_file"),
        SettingSource::Default | SettingSource::Keychain | SettingSource::Fallback => None,
    }
}

fn show_profile(settings: &Settings) -> String {
    settings
        .profile_path
        .as_deref()
        .map_or_else(|| "<none>".to_owned(), path_and_presence)
}

fn path_and_presence(path: &Path) -> String {
    let state = if path.exists() { "" } else { " (not present)" };
    format!("{}{state}", path.display())
}

fn show_http(settings: &Settings) -> String {
    settings.access.http.to_string()
}

fn show_bind(settings: &Settings) -> String {
    settings.access.bind.clone()
}

fn show_bearer_token_file(settings: &Settings) -> String {
    settings
        .bearer_token_file()
        .map_or_else(|| "<none>".to_owned(), |path| path.display().to_string())
}

fn show_bearer_tokens(settings: &Settings) -> String {
    listed_or_none(
        settings
            .bearer_tokens()
            .iter()
            .map(|(token_name, _)| token_name.clone())
            .collect(),
    )
}

fn show_require_token(settings: &Settings) -> String {
    settings.access.require_token.to_string()
}

fn show_token_store(settings: &Settings) -> String {
    settings.access.token_store.as_deref().map_or_else(
        || "<none; no config directory>".to_owned(),
        path_and_presence,
    )
}

fn show_allowed_hosts(settings: &Settings) -> String {
    settings.access.allowed_hosts.as_deref().map_or_else(
        || "<from the bind address>".to_owned(),
        |hosts| hosts.join(", "),
    )
}

fn show_rate_limit_per_minute(settings: &Settings) -> String {
    settings.access.rate_limit_per_minute.to_string()
}

fn show_pack(settings: &Settings) -> String {
    pack_name(settings.costs.pack).to_owned()
}

fn show_usd_per_1k(settings: &Settings) -> String {
    settings.costs.usd_per_1k.map_or_else(
        || match settings.costs.pack.usd_per_1k() {
            Some(rate) => format!(
                "<unset; the {} pack rate ${rate:.2} applies>",
                pack_name(settings.costs.pack)
            ),
            None => "<unset; set OWNSERP_USD_PER_1K for the custom pack>".to_owned(),
        },
        |rate| rate.to_string(),
    )
}

fn show_cache_ttl_secs(settings: &Settings) -> String {
    settings.costs.cache_ttl_secs.to_string()
}

fn show_cache_max_bytes(settings: &Settings) -> String {
    settings.costs.cache_max_bytes.to_string()
}

fn show_ledger_dir(settings: &Settings) -> String {
    if settings.costs.ledger_dir.as_os_str().is_empty() {
        "<unresolved>".to_owned()
    } else {
        settings.costs.ledger_dir.display().to_string()
    }
}

fn show_per_call_credit_ceiling(settings: &Settings) -> String {
    unset_or(settings.costs.per_call_credit_ceiling)
}

fn show_session_budget_credits(settings: &Settings) -> String {
    unset_or(settings.costs.session_budget_credits)
}

fn show_enable_batch(settings: &Settings) -> String {
    settings.tools.enable_batch.to_string()
}

fn show_allowed_tools(settings: &Settings) -> String {
    settings.tools.allowed_tools.as_deref().map_or_else(
        || "<every tool the other settings turn on>".to_owned(),
        |names| names.join(", "),
    )
}

fn show_request_timeout_secs(settings: &Settings) -> String {
    settings.tools.request_timeout_secs.to_string()
}

fn show_default_freshness(settings: &Settings) -> String {
    settings
        .default_freshness()
        .map_or("all", TimeFilter::name)
        .to_owned()
}

fn show_auto_resolve_links(settings: &Settings) -> String {
    settings.tools.auto_resolve_links.to_string()
}

fn listed_or_none(entries: Vec<String>) -> String {
    if entries.is_empty() {
        "<none>".to_owned()
    } else {
        entries.join(", ")
    }
}

fn unset_or(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "<unset>".to_owned(), |value| value.to_string())
}

/// Resolved configuration, built from flags, the environment, the profile, and the OS keychain.
#[derive(Clone)]
pub struct Settings {
    api_key: Option<SecretString>,
    api_key_source: ApiKeySource,
    api_key_error: Option<String>,
    access: Access,
    costs: Costs,
    tools: ToolDefaults,
    profile_path: Option<PathBuf>,
    removed_variables: Vec<(String, Option<String>)>,
    sources: Vec<(&'static str, SettingSource)>,
    failed: Vec<&'static str>,
}

#[derive(Clone)]
struct Access {
    http: bool,
    bind: String,
    bearer_tokens: Vec<(String, SecretString)>,
    bearer_token_file: Option<PathBuf>,
    ignored_token_variable: bool,
    require_token: bool,
    token_store: Option<PathBuf>,
    allowed_hosts: Option<Vec<String>>,
    rate_limit_per_minute: u32,
}

#[derive(Clone)]
struct Costs {
    pack: PackTier,
    usd_per_1k: Option<f64>,
    cache_ttl_secs: u64,
    cache_max_bytes: usize,
    ledger_dir: PathBuf,
    per_call_credit_ceiling: Option<u32>,
    session_budget_credits: Option<u64>,
}

#[derive(Clone)]
struct ToolDefaults {
    enable_batch: bool,
    allowed_tools: Option<Vec<String>>,
    request_timeout_secs: u64,
    default_freshness: Option<TimeFilter>,
    auto_resolve_links: bool,
}

impl Settings {
    /// Removed environment variables that are still set, each with the name that replaced it when there is one.
    pub fn removed_variables(&self) -> Vec<(String, Option<String>)> {
        self.removed_variables.clone()
    }

    /// Serper API key, when one was found.
    pub fn api_key(&self) -> Option<&SecretString> {
        self.api_key.as_ref()
    }

    /// Serper API key, or a missing-key error that carries the keychain failure when there was one.
    pub fn require_api_key(&self) -> Result<&SecretString> {
        self.api_key.as_ref().ok_or_else(|| Error::MissingApiKey {
            cause: self.api_key_error.clone(),
        })
    }

    /// Where the API key came from, or that none was found.
    pub const fn api_key_source(&self) -> ApiKeySource {
        self.api_key_source
    }

    /// Reason the keychain lookup failed, when it did.
    pub fn api_key_error(&self) -> Option<&str> {
        self.api_key_error.as_deref()
    }

    /// Whether the server runs over Streamable HTTP instead of stdio.
    pub fn http(&self) -> bool {
        self.access.http
    }

    /// Address and port the HTTP server listens on.
    pub fn bind(&self) -> &str {
        &self.access.bind
    }

    /// Static bearer tokens as name and secret pairs.
    pub fn bearer_tokens(&self) -> &[(String, SecretString)] {
        &self.access.bearer_tokens
    }

    /// Bearer token file in use, when one is set.
    pub fn bearer_token_file(&self) -> Option<&Path> {
        self.access.bearer_token_file.as_deref()
    }

    /// The require_token setting; when false, a bind or allowed host beyond this machine still requires a token.
    pub fn require_token(&self) -> bool {
        self.access.require_token
    }

    /// Path of the managed bearer token store, when one could be resolved.
    pub fn token_store(&self) -> Option<&Path> {
        self.access.token_store.as_deref()
    }

    pub(crate) fn allowed_hosts(&self) -> Option<&[String]> {
        self.access.allowed_hosts.as_deref()
    }

    /// Requests each HTTP caller may make per minute; 0 turns the limit off.
    pub fn rate_limit_per_minute(&self) -> u32 {
        self.access.rate_limit_per_minute
    }

    /// Serper credit pack used to price calls in US dollars.
    pub fn pack(&self) -> PackTier {
        self.costs.pack
    }

    pub(crate) fn usd_per_1k(&self) -> Option<f64> {
        self.costs.usd_per_1k
    }

    /// How long a cached response stays fresh, in seconds.
    pub fn cache_ttl_secs(&self) -> u64 {
        self.costs.cache_ttl_secs
    }

    /// Most bytes the response cache may hold.
    pub fn cache_max_bytes(&self) -> usize {
        self.costs.cache_max_bytes
    }

    /// Directory that holds the cost ledger.
    pub fn ledger_dir(&self) -> &Path {
        &self.costs.ledger_dir
    }

    pub(crate) fn per_call_credit_ceiling(&self) -> Option<u32> {
        self.costs.per_call_credit_ceiling
    }

    /// Most credits all callers may spend together in the current ledger chain, when a cap is set.
    pub fn session_budget_credits(&self) -> Option<crate::Credits> {
        self.costs.session_budget_credits.map(crate::Credits::new)
    }

    /// Warning shown when no session budget caps spending.
    pub const UNCAPPED_SPEND_WARNING: &'static str = "spending is not capped; set session_budget_credits to cap what all callers spend together, because per_call_credit_ceiling alone caps only one call";

    /// Whether a session budget is set.
    pub fn spending_is_capped(&self) -> bool {
        self.costs.session_budget_credits.is_some()
    }

    /// Warning for an HTTP server reachable beyond this machine that has a session budget but no per-call ceiling.
    pub fn per_call_ceiling_warning(&self) -> Option<String> {
        if !self.access.http
            || self.costs.session_budget_credits.is_none()
            || self.costs.per_call_credit_ceiling.is_some()
        {
            return None;
        }
        self.reach_beyond_this_machine().map(|reason| {
            format!(
                "{reason} and per_call_credit_ceiling is not set, so one call may spend the whole session budget; set per_call_credit_ceiling ({PER_CALL_CEILING_ENV}, or the per_call_credit_ceiling profile key)"
            )
        })
    }

    pub(crate) fn reach_beyond_this_machine(&self) -> Option<String> {
        if !bind_is_loopback(&self.access.bind) {
            return Some(format!(
                "bind {} reaches beyond this machine",
                self.access.bind
            ));
        }
        let outside_host = self
            .access
            .allowed_hosts
            .iter()
            .flatten()
            .find(|host| !bind_is_loopback(host))?;
        Some(format!(
            "{} names the host {outside_host}, so callers beyond this machine reach the server by that name",
            self.set_by("allowed_hosts")
        ))
    }

    /// Whether the batch search tool is turned on.
    pub fn enable_batch(&self) -> bool {
        self.tools.enable_batch
    }

    /// Names of the only tools the server lists and runs, or None when allowed_tools is unset.
    pub fn allowed_tools(&self) -> Option<&[String]> {
        self.tools.allowed_tools.as_deref()
    }

    pub(crate) fn allows_tool(&self, name: &str) -> bool {
        self.tools
            .allowed_tools
            .as_ref()
            .is_none_or(|names| names.iter().any(|allowed| allowed == name))
    }

    pub(crate) fn disabled_by(
        &self,
        name: &str,
        switch: Option<&'static str>,
    ) -> Option<&'static str> {
        if !self.allows_tool(name) {
            return Some(ALLOWED_TOOLS_SETTING);
        }
        switch.filter(|_| !self.tools.enable_batch)
    }

    /// Time limit for one request to Serper, in seconds.
    pub fn request_timeout_secs(&self) -> u64 {
        self.tools.request_timeout_secs
    }

    /// Freshness filter applied to searches that set none, or None for no filter.
    pub fn default_freshness(&self) -> Option<TimeFilter> {
        self.tools.default_freshness
    }

    pub(crate) fn auto_resolve_links(&self) -> bool {
        self.tools.auto_resolve_links
    }

    pub(crate) fn masked_key(&self) -> String {
        match self.api_key.as_ref() {
            Some(key) => mask(key.expose_secret()),
            None => "<unset>".to_owned(),
        }
    }

    /// Where the named setting's value came from.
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

    /// Every setting with its value, its source, and the variable, key, and flag that set it.
    pub fn describe(&self) -> Vec<SettingRow> {
        KNOBS
            .iter()
            .map(|knob| {
                let source = self.source(knob.name);
                SettingRow {
                    name: knob.name,
                    value: (knob.display)(self),
                    source,
                    set_by: set_by_for(knob, source),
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
            "bearer_tokens" if self.access.ignored_token_variable => Some(format!(
                "{BEARER_TOKENS_ENV} is set and ignored, because the bearer token file is in use"
            )),
            _ => None,
        }
    }

    fn set_by(&self, name: &'static str) -> &'static str {
        knob_named(name)
            .and_then(|knob| set_by_for(knob, self.source(name)))
            .unwrap_or(name)
    }

    /// Problems that stop the server from starting; always empty for stdio.
    pub fn serve_refusals(&self) -> Vec<Error> {
        if self.access.http {
            self.http_refusals()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn http_refusals(&self) -> Vec<Error> {
        let reach = self.reach_beyond_this_machine();
        let census = self.token_census(unix_now());
        let mut refusals: Vec<Error> = census.problems.into_iter().map(Error::Config).collect();
        if census.usable == 0 {
            let remedy = self.missing_token_remedy();
            if let Some(reason) = &reach {
                refusals.push(Error::Config(format!(
                    "{reason}, so the server needs a bearer token; {remedy}"
                )));
            } else if self.access.require_token {
                refusals.push(Error::Config(format!(
                    "{} and no usable bearer token is configured; {remedy}; to serve HTTP without a token on purpose, set OWNSERP_REQUIRE_TOKEN=false or require_token = false in the profile; the stdio transport needs no token",
                    self.require_token_origin()
                )));
            }
        }
        if let (None, Some(reason)) = (self.costs.session_budget_credits, &reach) {
            refusals.push(Error::Config(spend_cap_problem(reason, &self.access.bind)));
        }
        refusals.extend(
            self.access
                .bearer_tokens
                .iter()
                .filter_map(|(name, token)| token_problem(name, token.expose_secret()))
                .map(Error::Config),
        );
        refusals
    }

    pub(crate) fn usable_token_count(&self) -> usize {
        self.token_census(unix_now()).usable
    }

    pub(crate) fn token_always_required(&self) -> bool {
        self.access.require_token
            || self.reach_beyond_this_machine().is_some()
            || !self.access.bearer_tokens.is_empty()
    }

    /// Whether serve --http admits a request with no token, given the token store as read now.
    pub fn runs_open(&self, store: Option<&TokenStore>) -> bool {
        !self.token_always_required() && store.is_none_or(TokenStore::is_empty)
    }

    pub(crate) fn static_token_names(&self) -> Vec<String> {
        self.access
            .bearer_tokens
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn token_census(&self, now: u64) -> TokenCensus {
        let mut census = TokenCensus {
            usable: self.access.bearer_tokens.len(),
            problems: Vec::new(),
        };
        let Some(path) = &self.access.token_store else {
            return census;
        };
        match TokenStore::load(path) {
            Ok(store) => {
                census.usable = census.usable.saturating_add(store.usable(now));
                let names = self.static_token_names();
                if let Some(name) = store.name_clash(names.iter().map(String::as_str)) {
                    census.problems.push(name_clash_message(path, &name));
                }
            }
            Err(Error::Config(message)) => census.problems.push(message),
            Err(other) => census.problems.push(other.to_string()),
        }
        census
    }

    fn require_token_origin(&self) -> String {
        match self.source("require_token") {
            SettingSource::Default | SettingSource::Fallback => {
                "require_token is on by default".to_owned()
            }
            _ => format!("{} turns require_token on", self.set_by("require_token")),
        }
    }

    fn missing_token_remedy(&self) -> String {
        match &self.access.bearer_token_file {
            Some(path) => format!(
                "the bearer token file {} gave no token; fix the problem reported for it, add a name:token line to it, or create a token with ownserp token create <name>",
                path.display()
            ),
            None => format!(
                "create one with ownserp token create <name>, or set {BEARER_TOKENS_ENV}, {BEARER_TOKEN_FILE_ENV}, or serve --bearer-token-file"
            ),
        }
    }
}

fn token_problem(name: &str, token: &str) -> Option<String> {
    let remedy = "generate one with openssl rand -base64 48";
    if token.chars().count() < MIN_BEARER_TOKEN_CHARS {
        return Some(format!(
            "bearer token {name} is shorter than {MIN_BEARER_TOKEN_CHARS} characters; {remedy}"
        ));
    }
    if !token
        .chars()
        .all(|character| ('\u{21}'..='\u{7e}').contains(&character))
    {
        return Some(format!(
            "bearer token {name} has a character outside the printable ASCII range 0x21 to 0x7E; a header value cannot carry it"
        ));
    }
    let distinct: std::collections::BTreeSet<char> = token.chars().collect();
    if distinct.len() < MIN_BEARER_TOKEN_DISTINCT_CHARS {
        return Some(format!(
            "bearer token {name} has fewer than {MIN_BEARER_TOKEN_DISTINCT_CHARS} distinct characters, so it is easy to guess; {remedy}"
        ));
    }
    let characters: Vec<char> = token.chars().collect();
    if let Some(period) = repeated_block(&characters) {
        return Some(format!(
            "bearer token {name} repeats one block of {period} characters, so it is easy to guess; {remedy}"
        ));
    }
    has_sequential_run(&characters).then(|| {
        format!(
            "bearer token {name} has a run of {MAX_BEARER_TOKEN_RUN} or more consecutive characters, such as abcdefgh or 87654321, so it is easy to guess; {remedy}"
        )
    })
}

fn repeated_block(characters: &[char]) -> Option<usize> {
    let mut borders = vec![0usize; characters.len()];
    for index in 1..characters.len() {
        let mut length = borders.get(index - 1).copied().unwrap_or(0);
        while length > 0 && characters.get(index) != characters.get(length) {
            length = borders.get(length - 1).copied().unwrap_or(0);
        }
        if characters.get(index) == characters.get(length) {
            length = length.saturating_add(1);
        }
        if let Some(border) = borders.get_mut(index) {
            *border = length;
        }
    }
    let longest_border = borders.last().copied().unwrap_or(0);
    let period = characters.len().saturating_sub(longest_border);
    (period <= characters.len() / 2).then_some(period)
}

fn has_sequential_run(characters: &[char]) -> bool {
    let directions: [fn(u32, u32) -> bool; 2] = [
        |first, second| second.checked_sub(first) == Some(1),
        |first, second| first.checked_sub(second) == Some(1),
    ];
    directions.into_iter().any(|follows| {
        let mut length = 1usize;
        characters.windows(2).any(|pair| {
            length = match pair {
                [first, second] if follows(u32::from(*first), u32::from(*second)) => {
                    length.saturating_add(1)
                }
                _ => 1,
            };
            length >= MAX_BEARER_TOKEN_RUN
        })
    })
}

pub(crate) fn spend_cap_problem(reason: &str, bind: &str) -> String {
    format!(
        "{reason}, so the server needs a spending cap; set session_budget_credits ({SESSION_BUDGET_ENV}, or the session_budget_credits profile key) to the most credits all callers may spend together, and per_call_credit_ceiling ({PER_CALL_CEILING_ENV}, or the per_call_credit_ceiling profile key) to cap one call, then check the result with ownserp doctor --http --bind {bind}; a loopback bind such as 127.0.0.1:8777 may run uncapped with a warning when no outside allowed host is set"
    )
}

/// Parses a credit pack name such as starter or scale, ignoring case and surrounding spaces.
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

pub(crate) fn mask(secret: &str) -> String {
    let count = secret.chars().count();
    if count <= 4 {
        return "****".to_owned();
    }
    let tail: String = secret.chars().skip(count.saturating_sub(4)).collect();
    format!("****{tail}")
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
            .field("http", &self.access.http)
            .field("bind", &self.access.bind)
            .field("bearer_tokens", &self.access.bearer_tokens.len())
            .field("bearer_token_file", &self.access.bearer_token_file)
            .field("require_token", &self.access.require_token)
            .field("token_store", &self.access.token_store)
            .field("allowed_hosts", &self.access.allowed_hosts)
            .field("rate_limit_per_minute", &self.access.rate_limit_per_minute)
            .field("pack", &self.costs.pack)
            .field("usd_per_1k", &self.costs.usd_per_1k)
            .field("cache_ttl_secs", &self.costs.cache_ttl_secs)
            .field("cache_max_bytes", &self.costs.cache_max_bytes)
            .field("ledger_dir", &self.costs.ledger_dir)
            .field(
                "per_call_credit_ceiling",
                &self.costs.per_call_credit_ceiling,
            )
            .field("session_budget_credits", &self.costs.session_budget_credits)
            .field("enable_batch", &self.tools.enable_batch)
            .field("allowed_tools", &self.tools.allowed_tools)
            .field("request_timeout_secs", &self.tools.request_timeout_secs)
            .field("default_freshness", &self.tools.default_freshness)
            .field("auto_resolve_links", &self.tools.auto_resolve_links)
            .field("profile_path", &self.profile_path)
            .field("removed_variables", &self.removed_variables)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{base_overrides, load};
    use super::*;
    use crate::scratch_dir::ScratchDir;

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
    fn spending_is_capped_only_by_a_session_budget() {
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
        assert!(!ceiling.spending_is_capped());
    }

    #[test]
    fn an_outside_host_on_a_loopback_bind_without_a_budget_lists_every_missing_setting_at_once() {
        let settings = load(
            "outside-host-missing",
            "allowed_hosts = [\"search.example.com\"]\n",
            &[],
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
        )
        .expect("settings");
        assert!(bind_is_loopback(settings.bind()));
        let refusals: Vec<String> = settings
            .serve_refusals()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(refusals.len(), 2, "{refusals:?}");
        for refusal in &refusals {
            assert!(
                refusal.contains("allowed_hosts names the host search.example.com"),
                "{refusal}"
            );
        }
        assert!(
            refusals[0].contains("needs a bearer token; create one with ownserp token create"),
            "{refusals:?}"
        );
        assert!(
            refusals[1].contains("needs a spending cap; set session_budget_credits"),
            "{refusals:?}"
        );
        let local = load(
            "outside-host-none",
            "",
            &[
                ("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8"),
                ("OWNSERP_REQUIRE_TOKEN", "false"),
            ],
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
        )
        .expect("settings");
        assert!(local.serve_refusals().is_empty());
        assert!(local.reach_beyond_this_machine().is_none());
    }

    #[test]
    fn a_require_token_refusal_names_the_setting_that_turned_it_on() {
        let settings = load(
            "refusal-set-by",
            "require_token = true\n",
            &[],
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
        )
        .expect("settings");
        assert_eq!(settings.set_by("require_token"), "require_token");
        let refusal = settings.serve_refusals()[0].to_string();
        assert!(
            refusal.starts_with("configuration: require_token turns require_token on"),
            "{refusal}"
        );
        let from_env = load(
            "refusal-set-by-env",
            "",
            &[("OWNSERP_REQUIRE_TOKEN", "true")],
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
        )
        .expect("settings");
        let refusal = from_env.serve_refusals()[0].to_string();
        assert!(
            refusal.starts_with("configuration: OWNSERP_REQUIRE_TOKEN turns require_token on"),
            "{refusal}"
        );
    }

    #[test]
    fn http_refuses_to_start_by_default_without_a_token_and_names_the_create_command() {
        let settings = load(
            "require-default",
            "",
            &[],
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
        )
        .expect("settings");
        assert!(settings.require_token());
        assert_eq!(settings.source("require_token"), SettingSource::Default);
        let refusals: Vec<String> = settings
            .serve_refusals()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        let text = &refusals[0];
        for expected in [
            "require_token is on by default and no usable bearer token is configured",
            "ownserp token create <name>",
            "OWNSERP_BEARER_TOKENS",
            "OWNSERP_REQUIRE_TOKEN=false",
            "the stdio transport needs no token",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        let stdio = load("require-default-stdio", "", &[], base_overrides()).expect("settings");
        assert!(stdio.serve_refusals().is_empty());
        let open = load(
            "require-off",
            "require_token = false\n",
            &[],
            Overrides {
                http: Some(true),
                ..base_overrides()
            },
        )
        .expect("settings");
        assert!(!open.require_token());
        assert!(open.serve_refusals().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_token_file_owned_by_another_user_is_refused() {
        use std::os::unix::fs::MetadataExt;
        let scratch = ScratchDir::new("owner");
        let path = scratch.join("tokens");
        std::fs::write(&path, "").expect("file");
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
}
