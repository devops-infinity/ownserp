//! Tests setting sources, bounds, tolerant loads, removed variables, and the API key sources.
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the helpers outside the test functions fail loudly on a value they did not expect"
)]

mod common;
#[path = "common/setting_loads.rs"]
mod setting_loads;

use std::path::{Path, PathBuf};

use common::{ScratchDir, environment};
use ownserp_core::{
    ApiKeySource, ExposeSecret, Overrides, PackTier, SecretString, SettingRow, SettingSource,
    Settings, TimeFilter,
};
use setting_loads::{no_keychain, overrides, row, strict, tolerant};

#[test]
fn each_value_names_where_it_came_from() {
    let dir = ScratchDir::new("sources");
    let settings = strict(
        {
            let mut built = overrides(&dir, "cache_ttl_secs = 30\nbind = \"127.0.0.1:1111\"\n");
            built.pack = Some(PackTier::Scale);
            built
        },
        &[
            ("SERPER_API_KEY", "abcdefgh-test-key"),
            ("OWNSERP_BIND", "127.0.0.1:2222"),
        ],
    )
    .expect("settings");
    assert_eq!(settings.source("pack"), SettingSource::Flag);
    assert_eq!(settings.source("bind"), SettingSource::Environment);
    assert_eq!(settings.source("cache_ttl_secs"), SettingSource::Profile);
    assert_eq!(
        settings.source("request_timeout_secs"),
        SettingSource::Default
    );
    assert_eq!(settings.source("api_key"), SettingSource::Environment);
    assert_eq!(settings.source("ledger_dir"), SettingSource::Flag);
    let rows = settings.describe();
    let bind = row(&rows, "bind");
    assert_eq!(bind.value, "127.0.0.1:2222");
    assert_eq!(bind.set_by, Some("OWNSERP_BIND"));
    assert_eq!(bind.env_var, Some("OWNSERP_BIND"));
    assert_eq!(bind.profile_key, Some("bind"));
    assert_eq!(row(&rows, "cache_ttl_secs").set_by, Some("cache_ttl_secs"));
    assert_eq!(row(&rows, "pack").value, "scale");
    assert_eq!(row(&rows, "pack").set_by, Some("--pack"));
    assert_eq!(row(&rows, "request_timeout_secs").set_by, None);
}

#[test]
fn the_described_rows_never_carry_a_secret() {
    let dir = ScratchDir::new("secrets");
    let settings = strict(
        overrides(&dir, ""),
        &[
            ("SERPER_API_KEY", "abcdefgh-very-secret-key"),
            (
                "OWNSERP_BEARER_TOKENS",
                "ci:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa,ops:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            ),
        ],
    )
    .expect("settings");
    let rows = settings.describe();
    let rendered = format!("{rows:?}");
    assert!(!rendered.contains("very-secret"), "{rendered}");
    assert!(!rendered.contains("aaaaaaaa"), "{rendered}");
    assert!(!rendered.contains("bbbbbbbb"), "{rendered}");
    assert_eq!(row(&rows, "api_key").value, "****-key");
    assert_eq!(row(&rows, "bearer_tokens").value, "ci, ops");
    assert_eq!(
        row(&rows, "bearer_tokens").source,
        SettingSource::Environment
    );
}

#[test]
fn every_knob_has_one_row() {
    let dir = ScratchDir::new("rows");
    let settings =
        strict(overrides(&dir, ""), &[("SERPER_API_KEY", "test-key")]).expect("settings");
    let rows = settings.describe();
    for name in [
        "profile",
        "api_key",
        "http",
        "bind",
        "bearer_token_file",
        "bearer_tokens",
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
        "allowed_tools",
        "request_timeout_secs",
        "default_freshness",
        "auto_resolve_links",
    ] {
        assert_eq!(
            rows.iter().filter(|row| row.name == name).count(),
            1,
            "{name}"
        );
    }
}

#[test]
fn the_rate_limit_defaults_to_600_and_reads_the_profile() {
    let dir = ScratchDir::new("rate-limit");
    let default = strict(overrides(&dir, ""), &[]).expect("settings");
    assert_eq!(default.rate_limit_per_minute(), 600);
    assert_eq!(
        default.source("rate_limit_per_minute"),
        SettingSource::Default
    );
    let rows = default.describe();
    let rate = row(&rows, "rate_limit_per_minute");
    assert_eq!(rate.value, "600");
    assert_eq!(rate.env_var, None);
    assert_eq!(rate.profile_key, Some("rate_limit_per_minute"));
    assert_eq!(rate.flag, None);

    let body = "rate_limit_per_minute = 1200\n";
    let profiled = strict(overrides(&dir, body), &[]).expect("settings");
    assert_eq!(profiled.rate_limit_per_minute(), 1200);
    assert_eq!(
        profiled.source("rate_limit_per_minute"),
        SettingSource::Profile
    );
    let off = strict(overrides(&dir, "rate_limit_per_minute = 0\n"), &[]).expect("settings");
    assert_eq!(off.rate_limit_per_minute(), 0, "0 turns the limit off");
    assert_eq!(off.source("rate_limit_per_minute"), SettingSource::Profile);
    let ceiling =
        strict(overrides(&dir, "rate_limit_per_minute = 100000\n"), &[]).expect("settings");
    assert_eq!(ceiling.rate_limit_per_minute(), 100_000);
}

#[test]
fn a_rate_limit_outside_its_bounds_is_refused() {
    let dir = ScratchDir::new("rate-limit-bounds");
    let error =
        strict(overrides(&dir, "rate_limit_per_minute = 100001\n"), &[]).expect_err("too high");
    assert_eq!(
        error.to_string(),
        "configuration: rate_limit_per_minute is 100001; use 0 to 100000, where 0 turns the limit off"
    );
    let error = strict(overrides(&dir, "rate_limit_per_minute = -1\n"), &[]).expect_err("negative");
    assert!(
        error.to_string().contains("rate_limit_per_minute"),
        "{error}"
    );
    let (settings, problems) =
        tolerant(overrides(&dir, "rate_limit_per_minute = \"often\"\n"), &[]);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains(" in rate_limit_per_minute: "),
        "{problems:?}"
    );
    assert_eq!(settings.rate_limit_per_minute(), 600);
    assert_eq!(
        settings.source("rate_limit_per_minute"),
        SettingSource::Fallback
    );
}

#[test]
fn the_flag_ranks_above_the_profile() {
    let dir = ScratchDir::new("flag-rank");
    let body = "request_timeout_secs = 45\ncache_max_bytes = 2048\ncache_ttl_secs = 60\npack = \"ultimate\"\nenable_batch = true\n";
    let env = [("SERPER_API_KEY", "test-key")];
    let settings = strict(overrides(&dir, body), &env).expect("settings");
    assert_eq!(settings.request_timeout_secs(), 45);
    assert_eq!(settings.cache_max_bytes(), 2048);
    assert_eq!(settings.cache_ttl_secs(), 60);
    assert_eq!(settings.pack(), PackTier::Ultimate);
    assert!(settings.enable_batch());
    for name in [
        "request_timeout_secs",
        "cache_max_bytes",
        "cache_ttl_secs",
        "pack",
        "enable_batch",
    ] {
        assert_eq!(settings.source(name), SettingSource::Profile, "{name}");
    }
    let flagged = strict(
        {
            let mut built = overrides(&dir, body);
            built.pack = Some(PackTier::Scale);
            built.enable_batch = Some(false);
            built.cache_ttl_secs = Some(5);
            built
        },
        &env,
    )
    .expect("settings");
    assert_eq!(flagged.pack(), PackTier::Scale);
    assert!(!flagged.enable_batch());
    assert_eq!(flagged.cache_ttl_secs(), 5);
    for name in ["pack", "enable_batch", "cache_ttl_secs"] {
        assert_eq!(flagged.source(name), SettingSource::Flag, "{name}");
    }
    assert_eq!(flagged.request_timeout_secs(), 45);
    assert_eq!(flagged.cache_max_bytes(), 2048);
    let defaulted = strict(overrides(&dir, ""), &env).expect("settings");
    assert_eq!(defaulted.request_timeout_secs(), 30);
    assert_eq!(defaulted.pack(), PackTier::Starter);
    assert!(defaulted.enable_batch());
    assert_eq!(defaulted.source("pack"), SettingSource::Default);
}

#[test]
fn a_profile_value_outside_its_bounds_is_refused_by_its_key() {
    let dir = ScratchDir::new("bounds");
    for (body, expected) in [
        (
            "request_timeout_secs = 0\n",
            "configuration: request_timeout_secs is 0; use 1 to 600",
        ),
        ("request_timeout_secs = 601\n", "use 1 to 600"),
        (
            "request_timeout_secs = \"soon\"\n",
            " in request_timeout_secs: ",
        ),
        (
            "cache_max_bytes = 1073741825\n",
            "cache_max_bytes is 1073741825",
        ),
        ("pack = \"gold\"\n", "unknown variant `gold`"),
        ("enable_batch = \"yes\"\n", " in enable_batch: "),
        (
            "default_freshness = \"decade\"\n",
            "decade is not hour, day, week, month, year, or all",
        ),
    ] {
        let error = strict(overrides(&dir, body), &[("SERPER_API_KEY", "test-key")])
            .expect_err("must fail");
        assert!(error.to_string().contains(expected), "{body}: {error}");
    }
}

#[test]
fn a_tolerant_load_collects_every_problem_and_keeps_the_rest() {
    let dir = ScratchDir::new("tolerant");
    let (settings, problems) = tolerant(
        overrides(
            &dir,
            "cache_ttl_secs = 12\nrequest_timeout_secs = 0\nusd_per_1k = nan\ncache_max_bytes = 1073741825\nrate_limit_per_minute = 100001\n",
        ),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BEARER_TOKENS", "bare-secret-value"),
        ],
    );
    assert_eq!(problems.len(), 4, "{problems:?}");
    let joined = format!(
        "{}\n{}",
        problems.join("\n"),
        settings.skipped_entries().join("\n")
    );
    for expected in [
        "request_timeout_secs is 0; use 1 to 600",
        "USD rate",
        "cache_max_bytes is 1073741825",
        "rate_limit_per_minute is 100001",
        "OWNSERP_BEARER_TOKENS entry 1 has no name",
    ] {
        assert!(joined.contains(expected), "{expected}: {joined}");
    }
    assert!(!joined.contains("bare-secret-value"));
    assert_eq!(settings.cache_ttl_secs(), 12);
    assert_eq!(settings.source("cache_ttl_secs"), SettingSource::Profile);
    assert_eq!(settings.request_timeout_secs(), 30);
    assert_eq!(
        settings.source("request_timeout_secs"),
        SettingSource::Fallback
    );
    assert_eq!(settings.source("usd_per_1k"), SettingSource::Fallback);
    assert_eq!(
        row(&settings.describe(), "usd_per_1k").value,
        "<unset; the starter pack rate $1.00 applies>"
    );
    assert_eq!(settings.cache_max_bytes(), 16 * 1024 * 1024);
    assert_eq!(settings.rate_limit_per_minute(), 600);
    assert_eq!(settings.default_freshness(), Some(TimeFilter::Year));
    assert!(settings.bearer_tokens().is_empty());
}

#[test]
fn a_tolerant_load_of_a_clean_configuration_matches_the_strict_one() {
    let dir = ScratchDir::new("clean");
    let env = [
        ("SERPER_API_KEY", "test-key"),
        ("OWNSERP_BIND", "127.0.0.1:3333"),
    ];
    let (settings, problems) = tolerant(overrides(&dir, ""), &env);
    assert!(problems.is_empty(), "{problems:?}");
    let strict = strict(overrides(&dir, ""), &env).expect("settings");
    assert_eq!(settings.describe(), strict.describe());
}

#[test]
fn a_tolerant_load_survives_a_broken_profile_and_a_bad_key() {
    let dir = ScratchDir::new("broken-profile");
    let (settings, problems) = tolerant(
        overrides(&dir, "bogus = 1\n"),
        &[
            ("SERPER_API_KEY", "two words"),
            ("OWNSERP_BIND", "127.0.0.1:4444"),
        ],
    );
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("unknown field"))
    );
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("whitespace"))
    );
    assert!(settings.api_key().is_none());
    assert_eq!(settings.bind(), "127.0.0.1:4444");
}

#[test]
fn a_tolerant_load_without_a_home_still_describes_the_ledger() {
    let variables = environment(&[("SERPER_API_KEY", "test-key")]);
    let (settings, problems) = Settings::load_tolerant_with_keychain(
        Overrides::default(),
        |name| variables.get(name).cloned(),
        no_keychain,
    )
    .expect("tolerant load");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("XDG_DATA_HOME"));
    assert_eq!(
        row(&settings.describe(), "ledger_dir").value,
        "<unresolved>"
    );
}

#[test]
fn removed_tuning_variables_are_named_and_never_read() {
    let dir = ScratchDir::new("removed-tuning");
    let settings = strict(
        overrides(&dir, "cache_ttl_secs = 30\n"),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_CACHE_TTL_SECS", "900"),
            ("OWNSERP_REQUEST_TIMEOUT_SECS", "soon"),
        ],
    )
    .expect("settings");
    assert_eq!(settings.cache_ttl_secs(), 30);
    assert_eq!(settings.source("cache_ttl_secs"), SettingSource::Profile);
    assert_eq!(settings.request_timeout_secs(), 30);
    assert_eq!(
        settings.source("request_timeout_secs"),
        SettingSource::Default
    );
    assert_eq!(
        settings.removed_variables(),
        vec![
            (
                "OWNSERP_CACHE_TTL_SECS".to_owned(),
                Some("the cache_ttl_secs profile key".to_owned())
            ),
            (
                "OWNSERP_REQUEST_TIMEOUT_SECS".to_owned(),
                Some("the request_timeout_secs profile key".to_owned())
            ),
        ]
    );
    let rows = settings.describe();
    let ttl = row(&rows, "cache_ttl_secs");
    assert_eq!(ttl.value, "30");
    assert_eq!(ttl.set_by, Some("cache_ttl_secs"));
    assert_eq!(ttl.env_var, None);
    assert_eq!(row(&rows, "request_timeout_secs").env_var, None);
    let defaulted = strict(
        overrides(&dir, ""),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_CACHE_TTL_SECS", "900"),
        ],
    )
    .expect("settings");
    assert_eq!(defaulted.cache_ttl_secs(), 21_600);
    assert_eq!(defaulted.source("cache_ttl_secs"), SettingSource::Default);
}

#[test]
fn renamed_variables_are_named_and_never_read() {
    let dir = ScratchDir::new("renamed");
    let settings = strict(
        overrides(&dir, ""),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8"),
            ("OWNSERP_SESSION_BUDGET_CREDITS", "3"),
            ("OWNSERP_NOT_A_SETTING", "1"),
        ],
    )
    .expect("settings");
    assert_eq!(
        settings.removed_variables(),
        vec![
            ("OWNSERP_TRUSTED_PROXIES".to_owned(), None),
            (
                "OWNSERP_SESSION_BUDGET_CREDITS".to_owned(),
                Some("the session_budget_credits profile key".to_owned())
            ),
        ]
    );
    assert_eq!(settings.bind(), "127.0.0.1:8777");
    assert_eq!(settings.session_budget_credits(), None);
    let clean = strict(overrides(&dir, ""), &[("SERPER_API_KEY", "test-key")]).expect("settings");
    assert!(clean.removed_variables().is_empty());
}

#[test]
fn the_ledger_directory_resolves_without_tokens_or_a_key() {
    let dir = ScratchDir::new("ledger-only");
    let profile = dir.join("profile.toml");
    std::fs::write(&profile, "ledger_dir = \"/profile/ledger\"\n").expect("profile");
    let noisy = [
        ("OWNSERP_BEARER_TOKEN_FILE", "/absent/tokens"),
        ("OWNSERP_BEARER_TOKENS", "bare-secret"),
        ("SERPER_API_KEY", "two words"),
        ("HOME", "/home/someone"),
    ];
    let resolve = |flag: Option<&str>, extra: &[(&str, &str)]| {
        let mut pairs = noisy.to_vec();
        pairs.extend_from_slice(extra);
        let variables = environment(&pairs);
        Settings::ledger_dir_only_with(
            {
                let mut overrides = Overrides::default();
                overrides.profile = Some(profile.clone());
                overrides.ledger_dir = flag.map(PathBuf::from);
                overrides
            },
            |name| variables.get(name).cloned(),
        )
    };
    assert_eq!(
        resolve(None, &[]).expect("profile"),
        Path::new("/profile/ledger")
    );
    assert_eq!(
        resolve(None, &[("OWNSERP_LEDGER_DIR", "/env/ledger")]).expect("env"),
        Path::new("/env/ledger")
    );
    assert_eq!(
        resolve(
            Some("/flag/ledger"),
            &[("OWNSERP_LEDGER_DIR", "/env/ledger")]
        )
        .expect("flag"),
        Path::new("/flag/ledger")
    );
    assert!(resolve(Some("relative"), &[]).is_err());
    std::fs::write(&profile, "").expect("empty profile");
    assert_eq!(
        resolve(None, &[]).expect("default"),
        Path::new("/home/someone/.local/share/ownserp/ledger")
    );
    std::fs::write(&profile, "bogus = 1\n").expect("broken profile");
    assert!(resolve(None, &[]).is_err());
    assert_eq!(
        resolve(Some("/flag/ledger"), &[]).expect("a flag skips the profile"),
        Path::new("/flag/ledger")
    );
}

#[test]
fn values_after_a_discarded_profile_are_marked_as_fallbacks() {
    let dir = ScratchDir::new("discarded-profile");
    let (settings, problems) = tolerant(
        overrides(&dir, "cache_ttl_secs = 30\nbogus = 1\n"),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BIND", "127.0.0.1:5555"),
        ],
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(settings.source("profile"), SettingSource::Fallback);
    assert_eq!(settings.source("cache_ttl_secs"), SettingSource::Fallback);
    assert_eq!(settings.source("pack"), SettingSource::Fallback);
    assert_eq!(settings.source("bind"), SettingSource::Environment);
    assert_eq!(settings.source("ledger_dir"), SettingSource::Flag);
    assert_eq!(settings.source("api_key"), SettingSource::Environment);
    assert_eq!(SettingSource::Fallback.label(), "default, after a problem");
}

#[derive(Debug, Clone, Copy)]
enum KeyState {
    EnvGood,
    EnvBad,
    Stored,
    Empty,
    Failed,
}

type Keychain = fn() -> ownserp_core::Result<Option<SecretString>>;

fn key_environment(state: KeyState) -> &'static [(&'static str, &'static str)] {
    match state {
        KeyState::EnvGood => &[("SERPER_API_KEY", "abcdefgh-env-key")],
        KeyState::EnvBad => &[("SERPER_API_KEY", "two words")],
        KeyState::Stored | KeyState::Empty | KeyState::Failed => &[],
    }
}

fn key_keychain(state: KeyState) -> Keychain {
    match state {
        KeyState::EnvGood | KeyState::EnvBad | KeyState::Stored => {
            || Ok(Some(SecretString::from("abcdefgh-stored-key")))
        }
        KeyState::Failed => || Err(ownserp_core::Error::Config("locked".to_owned())),
        KeyState::Empty => || Ok(None),
    }
}

fn check_key_state(state: KeyState, settings: &Settings, problems: &[String]) {
    let rows = settings.describe();
    let key = row(&rows, "api_key");
    match state {
        KeyState::EnvGood => check_env_good(settings, problems, key),
        KeyState::EnvBad => check_env_bad(settings, problems, key),
        KeyState::Stored => check_stored(settings, problems, key),
        KeyState::Empty => check_empty(settings, problems, key),
        KeyState::Failed => check_failed(settings, problems),
    }
}

fn check_env_good(settings: &Settings, problems: &[String], key: &SettingRow) {
    assert!(problems.is_empty());
    assert_eq!(settings.api_key_source(), ApiKeySource::Environment);
    assert_eq!(key.value, "****-key");
    assert_eq!(key.set_by, Some("SERPER_API_KEY"));
    assert!(settings.require_api_key().is_ok());
}

fn check_env_bad(settings: &Settings, problems: &[String], key: &SettingRow) {
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems
            .iter()
            .all(|problem| !problem.contains("two words"))
    );
    assert_eq!(settings.api_key_source(), ApiKeySource::Missing);
    assert_eq!(key.source, SettingSource::Fallback);
    assert!(settings.require_api_key().is_err());
}

fn check_stored(settings: &Settings, problems: &[String], key: &SettingRow) {
    assert!(problems.is_empty());
    assert_eq!(settings.api_key_source(), ApiKeySource::Keychain);
    assert_eq!(key.source, SettingSource::Keychain);
    assert_eq!(key.value, "****-key");
    assert!(settings.api_key_error().is_none());
}

fn check_empty(settings: &Settings, problems: &[String], key: &SettingRow) {
    assert!(problems.is_empty());
    assert_eq!(settings.api_key_source(), ApiKeySource::Missing);
    assert_eq!(key.value, "<unset>");
    assert!(settings.api_key_error().is_none());
    let error = settings.require_api_key().expect_err("missing");
    assert_eq!(error.code(), "ownserp.auth_missing");
}

fn check_failed(settings: &Settings, problems: &[String]) {
    assert!(problems.is_empty());
    assert_eq!(settings.api_key_source(), ApiKeySource::Missing);
    assert!(
        settings
            .api_key_error()
            .is_some_and(|text| text.contains("keychain failure")),
        "{:?}",
        settings.api_key_error()
    );
    assert!(settings.require_api_key().is_err());
}

#[test]
fn every_key_state_resolves_to_one_source_and_one_message() {
    for state in [
        KeyState::EnvGood,
        KeyState::EnvBad,
        KeyState::Stored,
        KeyState::Empty,
        KeyState::Failed,
    ] {
        let dir = ScratchDir::new(&format!("key-state-{state:?}"));
        let variables = environment(key_environment(state));
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            overrides(&dir, ""),
            |name| variables.get(name).cloned(),
            key_keychain(state),
        )
        .expect("tolerant load");
        check_key_state(state, &settings, &problems);
        let rendered = format!("{:?}{settings:?}", settings.describe());
        assert!(!rendered.contains("abcdefgh-env-key"), "{state:?}");
        assert!(!rendered.contains("abcdefgh-stored-key"), "{state:?}");
    }
}

fn tolerant_with_stored_key(label: &str, stored: &'static str) -> (Settings, Vec<String>) {
    let dir = ScratchDir::new(label);
    Settings::load_tolerant_with_keychain(
        overrides(&dir, ""),
        |_| None,
        move || Ok(Some(SecretString::from(stored))),
    )
    .expect("tolerant load")
}

#[test]
fn a_keychain_key_with_a_bad_shape_is_refused_by_the_keychain_name() {
    for (label, stored, problem) in [
        (
            "keychain-newline",
            "abcdefgh\nstored-key",
            "holds whitespace or a control character",
        ),
        (
            "keychain-accent",
            "abcdefgh-stor\u{e9}d-key",
            "holds a character an HTTP header cannot carry",
        ),
    ] {
        let (settings, problems) = tolerant_with_stored_key(label, stored);
        assert_eq!(
            problems,
            vec![format!(
                "configuration: the API key in the OS keychain {problem}; store it again with `ownserp config set-api-key`"
            )]
        );
        assert_eq!(settings.api_key_source(), ApiKeySource::Missing);
        assert!(settings.require_api_key().is_err());
    }
}

#[test]
fn a_keychain_key_is_trimmed_and_a_blank_one_counts_as_missing() {
    for stored in ["", " \n"] {
        let (settings, problems) = tolerant_with_stored_key("keychain-blank", stored);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            settings.api_key_source(),
            ApiKeySource::Missing,
            "{stored:?}"
        );
        let error = settings.require_api_key().expect_err("missing");
        assert_eq!(error.code(), "ownserp.auth_missing");
    }
    let (settings, problems) =
        tolerant_with_stored_key("keychain-trailing-newline", "abcdefgh-stored-key\n");
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(settings.api_key_source(), ApiKeySource::Keychain);
    let key = settings.require_api_key().expect("key");
    assert_eq!(key.expose_secret(), "abcdefgh-stored-key");
}
