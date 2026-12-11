//! Tests setting sources, bounds, start refusals, token strength, spend caps, and the token store.
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the helpers outside the test functions fail loudly on a value they did not expect"
)]

mod common;

use std::path::{Path, PathBuf};

use common::{ScratchDir, environment};
use ownserp_core::{
    ApiKeySource, ExposeSecret, Overrides, PackTier, SecretString, SettingRow, SettingSource,
    Settings, TimeFilter,
};

const SPEND_CAP_PROFILE: &str = "session_budget_credits = 500\n";

fn overrides(dir: &Path, profile_body: &str) -> Overrides {
    let profile = dir.join("profile.toml");
    std::fs::write(&profile, profile_body).expect("profile");
    {
        let mut overrides = Overrides::default();
        overrides.profile = Some(profile);
        overrides.ledger_dir = Some(dir.join("ledger"));
        overrides
    }
}

fn no_keychain() -> ownserp_core::Result<Option<SecretString>> {
    Ok(None)
}

fn strict(overrides: Overrides, pairs: &[(&str, &str)]) -> ownserp_core::Result<Settings> {
    let map = environment(pairs);
    Settings::load_with_keychain(overrides, |name| map.get(name).cloned(), no_keychain)
}

fn tolerant(overrides: Overrides, pairs: &[(&str, &str)]) -> (Settings, Vec<String>) {
    let map = environment(pairs);
    Settings::load_tolerant_with_keychain(overrides, |name| map.get(name).cloned(), no_keychain)
        .expect("tolerant load")
}

fn row<'a>(rows: &'a [SettingRow], name: &str) -> &'a SettingRow {
    rows.iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("no row {name}"))
}

#[cfg(unix)]
fn write_private(path: &Path, body: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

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
        "require_token",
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
    assert!(!defaulted.enable_batch());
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
    assert_eq!(problems.len(), 5, "{problems:?}");
    let joined = problems.join("\n");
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
    let map = environment(&[("SERPER_API_KEY", "test-key")]);
    let (settings, problems) = Settings::load_tolerant_with_keychain(
        Overrides::default(),
        |name| map.get(name).cloned(),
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
fn the_serve_checks_refuse_an_open_bind_a_short_token_and_a_missing_required_token() {
    let dir = ScratchDir::new("refusals");
    let base = overrides(&dir, SPEND_CAP_PROFILE);
    let open = strict(
        {
            let mut overrides = base.clone();
            overrides.http = Some(true);
            overrides.bind = Some("0.0.0.0:8777".to_owned());
            overrides
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    let refusals = open.serve_refusals();
    assert_eq!(refusals.len(), 1);
    assert!(
        refusals[0]
            .to_string()
            .contains("reaches beyond this machine")
    );

    let short = strict(
        {
            let mut overrides = base.clone();
            overrides.http = Some(true);
            overrides
        },
        &[("OWNSERP_BEARER_TOKENS", "ci:tiny-secret")],
    )
    .expect("settings");
    let refusals = short.serve_refusals();
    assert_eq!(refusals.len(), 1);
    let text = refusals[0].to_string();
    assert!(
        text.contains("bearer token ci is shorter than 32"),
        "{text}"
    );
    assert!(!text.contains("tiny-secret"), "{text}");

    let required = strict(
        {
            let mut overrides = base.clone();
            overrides.http = Some(true);
            overrides
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    assert!(required.require_token());
    let refusals = required.serve_refusals();
    assert_eq!(refusals.len(), 1);
    let text = refusals[0].to_string();
    assert!(text.contains("require_token is on by default"), "{text}");
    assert!(text.contains("ownserp token create <name>"), "{text}");

    let stdio = strict(base, &[("OWNSERP_BEARER_TOKENS", "ci:tiny-secret")]).expect("settings");
    assert!(stdio.serve_refusals().is_empty());

    let loopback = strict(
        {
            let mut overrides =
                overrides(&dir, &format!("{SPEND_CAP_PROFILE}require_token = false\n"));
            overrides.http = Some(true);
            overrides.bind = Some("[::1]:8777".to_owned());
            overrides
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    assert!(!loopback.require_token());
    assert!(loopback.serve_refusals().is_empty());
}

#[test]
fn a_non_ascii_bearer_token_is_refused_at_startup() {
    let dir = ScratchDir::new("non-ascii-token");
    let token = format!("ci:{}", "é".repeat(32));
    let settings = strict(
        {
            let mut built = overrides(&dir, "");
            built.http = Some(true);
            built
        },
        &[("OWNSERP_BEARER_TOKENS", token.as_str())],
    )
    .expect("settings");
    let refusals = settings.serve_refusals();
    assert_eq!(refusals.len(), 1);
    let text = refusals[0].to_string();
    assert!(text.contains("0x21"), "{text}");
    assert!(text.contains("bearer token ci"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_token_file_ranks_above_the_token_variable() {
    let dir = ScratchDir::new("token-file");
    let file = dir.join("tokens");
    write_private(
        &file,
        "# deploy tokens\n\nci:cccccccccccccccccccccccccccccccccccc\nops:dddddddddddddddddddddddddddddddd, web:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n",
        0o600,
    );
    let env = [
        ("SERPER_API_KEY", "test-key"),
        (
            "OWNSERP_BEARER_TOKENS",
            "env:ffffffffffffffffffffffffffffffffffff",
        ),
    ];
    let settings = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(file.clone());
            built
        },
        &env,
    )
    .expect("settings");
    let names: Vec<&str> = settings
        .bearer_tokens()
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["ci", "ops", "web"]);
    assert_eq!(settings.bearer_token_file(), Some(file.as_path()));
    assert_eq!(settings.source("bearer_tokens"), SettingSource::File);
    assert_eq!(settings.source("bearer_token_file"), SettingSource::Flag);

    let file_text = file.display().to_string();
    let from_env = strict(
        overrides(&dir, ""),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_BEARER_TOKEN_FILE", file_text.as_str()),
            (
                "OWNSERP_BEARER_TOKENS",
                "env:ffffffffffffffffffffffffffffffffffff",
            ),
        ],
    )
    .expect("settings");
    assert_eq!(from_env.bearer_tokens().len(), 3);
    assert_eq!(
        from_env.source("bearer_token_file"),
        SettingSource::Environment
    );
}

#[cfg(unix)]
#[test]
fn a_shared_or_linked_token_file_is_refused() {
    let dir = ScratchDir::new("token-file-refused");
    let file = dir.join("tokens");
    write_private(&file, "ci:cccccccccccccccccccccccccccccccccccc\n", 0o640);
    let error = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(file.clone());
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("group readable");
    let text = error.to_string();
    assert!(text.contains("--bearer-token-file"), "{text}");
    assert!(text.contains("chmod 600"), "{text}");
    assert!(!text.contains("cccccccc"), "{text}");

    write_private(&file, "ci:cccccccccccccccccccccccccccccccccccc\n", 0o600);
    let link = dir.join("tokens-link");
    std::os::unix::fs::symlink(&file, &link).expect("link");
    let error = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(link);
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("symlink");
    assert!(error.to_string().contains("symbolic link"), "{error}");

    write_private(
        &file,
        "ci:cccccccccccccccccccccccccccccccccccc\nnaked-secret\n",
        0o600,
    );
    let error = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(file);
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("bad entry");
    let text = error.to_string();
    assert!(text.contains("entry 2 has no name"), "{text}");
    assert!(!text.contains("naked-secret"), "{text}");

    let missing = strict(
        {
            let mut built = overrides(&dir, "");
            built.bearer_token_file = Some(dir.join("absent"));
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect_err("missing");
    assert!(missing.to_string().contains("cannot be read"), "{missing}");
}

#[test]
fn two_names_with_one_token_are_refused_without_echoing_it() {
    let dir = ScratchDir::new("duplicate-secret");
    let error = strict(
        overrides(&dir, ""),
        &[(
            "OWNSERP_BEARER_TOKENS",
            "ci:gggggggggggggggggggggggggggggggggggg,ops:gggggggggggggggggggggggggggggggggggg",
        )],
    )
    .expect_err("duplicate secret");
    let text = error.to_string();
    assert!(text.contains("gives ops the same token as ci"), "{text}");
    assert!(!text.contains("gggggggg"), "{text}");
}

#[test]
fn require_token_reads_the_profile_and_defaults_to_on() {
    let dir = ScratchDir::new("require-token");
    let http = |body: &str| {
        let mut built = overrides(&dir, body);
        built.http = Some(true);
        built
    };
    let from_profile = strict(http("require_token = true\n"), &[]).expect("settings");
    assert!(from_profile.require_token());
    assert_eq!(from_profile.source("require_token"), SettingSource::Profile);
    let refusal = from_profile.serve_refusals()[0].to_string();
    assert!(
        refusal.starts_with("configuration: require_token turns require_token on"),
        "{refusal}"
    );
    let by_default = strict(http(""), &[]).expect("settings");
    assert!(by_default.require_token());
    assert_eq!(by_default.source("require_token"), SettingSource::Default);
    let off = strict(http("require_token = false\n"), &[]).expect("settings");
    assert!(!off.require_token());
    assert!(off.serve_refusals().is_empty());

    let ignored = strict(
        http("require_token = true\n"),
        &[("OWNSERP_REQUIRE_TOKEN", "false")],
    )
    .expect("settings");
    assert!(ignored.require_token());
    assert_eq!(ignored.source("require_token"), SettingSource::Profile);
    assert_eq!(ignored.serve_refusals().len(), 1);
    assert_eq!(
        ignored.removed_variables(),
        vec![(
            "OWNSERP_REQUIRE_TOKEN".to_owned(),
            Some("the require_token profile key".to_owned())
        )]
    );

    assert_eq!(require_flag(&from_profile.describe()), None);
    let rows = from_profile.describe();
    let require = row(&rows, "require_token");
    assert_eq!(require.value, "true");
    assert_eq!(require.set_by, Some("require_token"));
    assert_eq!(require.env_var, None);
    assert_eq!(require.profile_key, Some("require_token"));

    let error = strict(http("require_token = \"sometimes\"\n"), &[]).expect_err("bad");
    assert!(error.to_string().contains(" in require_token: "), "{error}");
}

fn require_flag(rows: &[SettingRow]) -> Option<&'static str> {
    row(rows, "require_token").flag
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
    assert_eq!(defaulted.cache_ttl_secs(), 0);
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
        let map = environment(&pairs);
        Settings::ledger_dir_only_with(
            {
                let mut overrides = Overrides::default();
                overrides.profile = Some(profile.clone());
                overrides.ledger_dir = flag.map(PathBuf::from);
                overrides
            },
            |name| map.get(name).cloned(),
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
        let map = environment(key_environment(state));
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            overrides(&dir, ""),
            |name| map.get(name).cloned(),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenSet {
    None,
    Variable,
    File,
    FileAndVariable,
    EmptyFile,
    FailedFile,
}

#[cfg(unix)]
#[test]
fn every_token_set_meets_every_bind() {
    const TOKEN: &str = "ci:hhhhhhhh-0918273645AKBLCMDNEOFPGQHR";
    for set in [
        TokenSet::None,
        TokenSet::Variable,
        TokenSet::File,
        TokenSet::FileAndVariable,
        TokenSet::EmptyFile,
        TokenSet::FailedFile,
    ] {
        for bind in ["127.0.0.1:8777", "0.0.0.0:8777"] {
            for require in [false, true] {
                let dir = ScratchDir::new(&format!("token-set-{set:?}-{}-{require}", bind.len()));
                let file = dir.join("tokens");
                match set {
                    TokenSet::File | TokenSet::FileAndVariable => {
                        write_private(&file, &format!("{TOKEN}\n"), 0o600);
                    }
                    TokenSet::EmptyFile => write_private(&file, "# none yet\n", 0o600),
                    TokenSet::FailedFile => write_private(&file, &format!("{TOKEN}\n"), 0o644),
                    TokenSet::None | TokenSet::Variable => {}
                }
                let mut env = vec![("SERPER_API_KEY", "test-key")];
                if matches!(set, TokenSet::Variable | TokenSet::FileAndVariable) {
                    env.push((
                        "OWNSERP_BEARER_TOKENS",
                        "env:iiiiiiii-0918273645AKBLCMDNEOFPGQHR",
                    ));
                }
                let uses_file = !matches!(set, TokenSet::None | TokenSet::Variable);
                let (settings, problems) = tolerant(
                    {
                        let mut built = overrides(
                            &dir,
                            &format!("{SPEND_CAP_PROFILE}require_token = {require}\n"),
                        );
                        built.http = Some(true);
                        built.bind = Some(bind.to_owned());
                        built.bearer_token_file = uses_file.then(|| file.clone());
                        built
                    },
                    &env,
                );
                let label = format!("{set:?} {bind} require={require}");
                assert_eq!(settings.require_token(), require, "{label}");
                assert_eq!(
                    problems.len(),
                    usize::from(set == TokenSet::FailedFile),
                    "{label}: {problems:?}"
                );
                let has_tokens = matches!(
                    set,
                    TokenSet::Variable | TokenSet::File | TokenSet::FileAndVariable
                );
                assert_eq!(settings.bearer_tokens().is_empty(), !has_tokens, "{label}");
                if set == TokenSet::FileAndVariable {
                    let names: Vec<&str> = settings
                        .bearer_tokens()
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect();
                    assert_eq!(names, ["ci"], "{label}");
                }
                let rows = settings.describe();
                let note = row(&rows, "bearer_tokens").note.clone();
                assert_eq!(
                    note.is_some(),
                    set == TokenSet::FileAndVariable,
                    "{label}: {note:?}"
                );
                let refusals: Vec<String> = settings
                    .serve_refusals()
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                let expect_refusal = !has_tokens && (bind.starts_with("0.") || require);
                assert_eq!(
                    refusals.len(),
                    usize::from(expect_refusal),
                    "{label}: {refusals:?}"
                );
                for refusal in &refusals {
                    assert_eq!(
                        refusal.contains("set OWNSERP_BEARER_TOKENS"),
                        !uses_file,
                        "{label}: {refusal}"
                    );
                    assert!(
                        refusal.contains("ownserp token create"),
                        "{label}: {refusal}"
                    );
                }
                let rendered = format!("{rows:?}{refusals:?}{problems:?}");
                assert!(!rendered.contains("hhhhhhhh"), "{label}");
                assert!(!rendered.contains("iiiiiiii"), "{label}");
            }
        }
    }
}

fn open_bind(dir: &Path, profile_body: &str) -> Overrides {
    let mut built = overrides(dir, profile_body);
    built.http = Some(true);
    built.bind = Some("0.0.0.0:8777".to_owned());
    built
}

const SPEND_CAP_TOKEN: (&str, &str) = (
    "OWNSERP_BEARER_TOKENS",
    "ci:jjjjjjjj-0918273645AKBLCMDNEOFPGQHR",
);

#[test]
fn spend_cap_an_open_bind_without_a_budget_is_refused_with_every_way_to_set_one() {
    let dir = ScratchDir::new("spend-cap-refused");
    let settings = strict(
        open_bind(&dir, ""),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    let refusals: Vec<String> = settings
        .serve_refusals()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let refusal = &refusals[0];
    for expected in [
        "bind 0.0.0.0:8777 reaches beyond this machine, so the server needs a spending cap",
        "set the session_budget_credits profile key to the most credits all callers may spend together",
        "the per_call_credit_ceiling profile key to cap one call",
        "ownserp doctor --http --bind 0.0.0.0:8777",
        "a loopback bind such as 127.0.0.1:8777 may run uncapped with a warning",
    ] {
        assert!(refusal.contains(expected), "{expected}: {refusal}");
    }
    assert!(!refusal.contains("jjjjjjjj"), "{refusal}");
    assert!(
        !refusal.contains("OWNSERP_SESSION_BUDGET_CREDITS"),
        "{refusal}"
    );
    assert!(
        !refusal.contains("OWNSERP_PER_CALL_CREDIT_CEILING"),
        "{refusal}"
    );
}

#[test]
fn spend_cap_an_open_bind_reports_every_problem_together() {
    let dir = ScratchDir::new("spend-cap-all");
    let settings = strict(
        open_bind(&dir, "per_call_credit_ceiling = 100\n"),
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    assert_eq!(
        row(&settings.describe(), "per_call_credit_ceiling").value,
        "100"
    );
    let refusals: Vec<String> = settings
        .serve_refusals()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(refusals.len(), 2, "{refusals:?}");
    assert!(
        refusals[0].contains("the server needs a bearer token"),
        "{refusals:?}"
    );
    assert!(
        refusals[1].contains("the server needs a spending cap"),
        "{refusals:?}"
    );
}

#[test]
fn spend_cap_a_budget_in_the_profile_lets_an_open_bind_serve() {
    let dir = ScratchDir::new("spend-cap-sources");
    let from_profile = strict(
        open_bind(&dir, SPEND_CAP_PROFILE),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    assert!(from_profile.serve_refusals().is_empty());
    let warning = from_profile.per_call_ceiling_warning().expect("warning");
    assert!(
        warning.contains("set the per_call_credit_ceiling profile key"),
        "{warning}"
    );

    let with_ceiling = strict(
        open_bind(
            &dir,
            "session_budget_credits = 500\nper_call_credit_ceiling = 100\n",
        ),
        &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
    )
    .expect("settings");
    assert!(with_ceiling.serve_refusals().is_empty());
    assert!(with_ceiling.per_call_ceiling_warning().is_none());
    assert_eq!(
        row(&with_ceiling.describe(), "per_call_credit_ceiling").value,
        "100"
    );
}

#[test]
fn spend_cap_a_loopback_bind_and_stdio_may_run_uncapped() {
    let dir = ScratchDir::new("spend-cap-loopback");
    for bind in ["127.0.0.1:8777", "[::1]:8777", "localhost:8777"] {
        let loopback = strict(
            {
                let mut built = overrides(&dir, "");
                built.http = Some(true);
                built.bind = Some(bind.to_owned());
                built
            },
            &[("SERPER_API_KEY", "test-key"), SPEND_CAP_TOKEN],
        )
        .expect("settings");
        assert!(loopback.serve_refusals().is_empty(), "{bind}");
        assert!(!loopback.spending_is_capped(), "{bind}");
        assert!(loopback.per_call_ceiling_warning().is_none(), "{bind}");
    }
    let stdio = strict(
        {
            let mut built = overrides(&dir, "");
            built.bind = Some("0.0.0.0:8777".to_owned());
            built
        },
        &[("SERPER_API_KEY", "test-key")],
    )
    .expect("settings");
    assert!(stdio.serve_refusals().is_empty());
    assert!(stdio.per_call_ceiling_warning().is_none());
}

fn refusal_texts(settings: &Settings) -> Vec<String> {
    settings
        .serve_refusals()
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn review_a_loopback_bind_with_an_outside_host_needs_a_token_and_a_budget() {
    let dir = ScratchDir::new("review-reach");
    let loopback = |body: &str| {
        let mut built = overrides(&dir, body);
        built.http = Some(true);
        built.bind = Some("127.0.0.1:8777".to_owned());
        built
    };
    let named = "OWNSERP_ALLOWED_HOSTS names the host search.example.com";
    let pairs = [("OWNSERP_ALLOWED_HOSTS", "localhost,search.example.com")];
    let settings = strict(loopback(""), &pairs).expect("settings");
    let refusals = refusal_texts(&settings);
    assert_eq!(refusals.len(), 2, "{refusals:?}");
    assert!(
        refusals[0].contains(&format!("{named}, so callers beyond this machine")),
        "{refusals:?}"
    );
    assert!(
        refusals[0].contains("the server needs a bearer token"),
        "{refusals:?}"
    );
    assert!(refusals[1].contains(named), "{refusals:?}");
    assert!(
        refusals[1].contains("the server needs a spending cap"),
        "{refusals:?}"
    );
    let mut ready = pairs.to_vec();
    ready.push(SPEND_CAP_TOKEN);
    let settings = strict(loopback(SPEND_CAP_PROFILE), &ready).expect("settings");
    assert!(refusal_texts(&settings).is_empty());
    assert!(settings.per_call_ceiling_warning().is_some());
    let local_hosts = strict(
        loopback("require_token = false\n"),
        &[
            ("SERPER_API_KEY", "test-key"),
            ("OWNSERP_ALLOWED_HOSTS", "localhost:8777,127.0.0.1,[::1]"),
        ],
    )
    .expect("settings");
    assert!(refusal_texts(&local_hosts).is_empty());
}

#[test]
fn the_removed_trusted_proxies_setting_never_changes_the_access_rules() {
    let dir = ScratchDir::new("removed-proxies");
    let settings = strict(
        {
            let mut built = overrides(&dir, "require_token = false\n");
            built.http = Some(true);
            built.bind = Some("127.0.0.1:8777".to_owned());
            built
        },
        &[("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8")],
    )
    .expect("settings");
    assert!(refusal_texts(&settings).is_empty());
    assert!(settings.per_call_ceiling_warning().is_none());
    assert_eq!(
        settings.removed_variables(),
        vec![("OWNSERP_TRUSTED_PROXIES".to_owned(), None)]
    );
    let error = strict(overrides(&dir, "trusted_proxies = [\"10.0.0.0/8\"]\n"), &[])
        .expect_err("the removed profile key is refused");
    let text = error.to_string();
    assert!(text.contains("trusted_proxies"), "{text}");
    assert!(text.contains("delete the key"), "{text}");
}

#[test]
fn review_a_bearer_token_with_few_distinct_characters_is_refused() {
    let dir = ScratchDir::new("review-weak-token");
    let nine = "abcdefghi".repeat(7);
    let ten = "0918273645AKBLCMDNEOFPGQHRxwyvzu";
    let weak = format!("ci:{nine}");
    let strong = format!("ci:{ten}");
    let http = || {
        let mut built = overrides(&dir, "");
        built.http = Some(true);
        built
    };
    let refusals = refusal_texts(
        &strict(http(), &[("OWNSERP_BEARER_TOKENS", weak.as_str())]).expect("settings"),
    );
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let text = &refusals[0];
    assert!(
        text.contains("bearer token ci has fewer than 10 distinct characters"),
        "{text}"
    );
    assert!(text.contains("openssl rand -base64 48"), "{text}");
    assert!(!text.contains(&nine), "{text}");
    let accepted = strict(http(), &[("OWNSERP_BEARER_TOKENS", strong.as_str())]).expect("settings");
    assert!(refusal_texts(&accepted).is_empty());
}

fn token_refusals(dir: &ScratchDir, token: &str) -> Vec<String> {
    let entry = format!("ci:{token}");
    let settings = strict(
        {
            let mut built = overrides(dir, "");
            built.http = Some(true);
            built
        },
        &[("OWNSERP_BEARER_TOKENS", entry.as_str())],
    )
    .expect("settings");
    refusal_texts(&settings)
}

#[test]
fn review_a_bearer_token_that_repeats_one_block_is_refused() {
    let dir = ScratchDir::new("review-repeated-token");
    for (token, period) in [
        ("0123456789".repeat(4), 10),
        ("Xk9#mQ2$vL".repeat(4), 10),
        ("Rk7#pW2$xN4@".repeat(3), 12),
        (format!("{}Rk7#pW2$xN4", "Rk7#pW2$xN4@".repeat(2)), 12),
    ] {
        let refusals = token_refusals(&dir, &token);
        assert_eq!(refusals.len(), 1, "{token}: {refusals:?}");
        let text = &refusals[0];
        assert!(
            text.contains(&format!(
                "bearer token ci repeats one block of {period} characters"
            )),
            "{text}"
        );
        assert!(text.contains("openssl rand -base64 48"), "{text}");
        assert!(!text.contains(&token), "{text}");
    }
}

#[test]
fn review_a_bearer_token_with_a_sequential_run_is_refused() {
    let dir = ScratchDir::new("review-run-token");
    for token in [
        "abcdefghijklmnopqrstuvwxyz012345",
        "Q7#mK2$pL9@nR4!bzyxwvutsW6&cT8^d",
        "Q7#mK2$pL9@nR4!b01234567W6&cT8^d",
        "Q7#mK2$pL9@nR4!bHGFEDCBAW6&cT8^d",
    ] {
        let refusals = token_refusals(&dir, token);
        assert_eq!(refusals.len(), 1, "{token}: {refusals:?}");
        let text = &refusals[0];
        assert!(
            text.contains("bearer token ci has a run of 8 or more consecutive characters"),
            "{text}"
        );
        assert!(text.contains("openssl rand -base64 48"), "{text}");
        assert!(!text.contains(token), "{text}");
    }
    for token in [
        "Q7#mK2$pL9@nR4!babcdefgW6&cT8^dX",
        "Q7#mK2$pL9@nR4!bgfedcbaW6&cT8^dX",
        "aaaaaaaaQ7#mK2$pL9@nR4!bW6&cT8^d",
    ] {
        assert!(token_refusals(&dir, token).is_empty(), "{token}");
    }
}

#[test]
fn review_a_per_call_ceiling_alone_leaves_spending_uncapped() {
    let dir = ScratchDir::new("review-ceiling-only");
    let ceiling_only =
        strict(overrides(&dir, "per_call_credit_ceiling = 10\n"), &[]).expect("settings");
    assert_eq!(
        row(&ceiling_only.describe(), "per_call_credit_ceiling").value,
        "10"
    );
    assert!(!ceiling_only.spending_is_capped());
    assert!(Settings::UNCAPPED_SPEND_WARNING.contains("session_budget_credits"));
    let budget = strict(overrides(&dir, SPEND_CAP_PROFILE), &[]).expect("settings");
    assert!(budget.spending_is_capped());
}

fn store_overrides(dir: &Path, store: &Path) -> Overrides {
    let mut built = overrides(dir, "");
    built.http = Some(true);
    built.token_store = Some(store.to_path_buf());
    built
}

#[test]
fn the_token_store_path_comes_from_the_flag_the_variable_the_profile_or_the_config_folder() {
    let dir = ScratchDir::new("store-path");
    let xdg = dir.join("xdg");
    let xdg_text = xdg.display().to_string();
    let by_default =
        strict(overrides(&dir, ""), &[("XDG_CONFIG_HOME", &xdg_text)]).expect("settings");
    assert_eq!(
        by_default.token_store(),
        Some(xdg.join("ownserp").join("tokens.json").as_path())
    );
    assert_eq!(by_default.source("token_store"), SettingSource::Default);
    let profile_path = dir.join("profile-store.json");
    let from_profile = strict(
        overrides(
            &dir,
            &format!("token_store = {:?}\n", profile_path.display().to_string()),
        ),
        &[],
    )
    .expect("settings");
    assert_eq!(from_profile.token_store(), Some(profile_path.as_path()));
    assert_eq!(from_profile.source("token_store"), SettingSource::Profile);
    let env_path = dir.join("env-store.json");
    let env_text = env_path.display().to_string();
    let from_env =
        strict(overrides(&dir, ""), &[("OWNSERP_TOKEN_STORE", &env_text)]).expect("settings");
    assert_eq!(from_env.token_store(), Some(env_path.as_path()));
    let rows = from_env.describe();
    let store_row = row(&rows, "token_store");
    assert_eq!(store_row.env_var, Some("OWNSERP_TOKEN_STORE"));
    assert_eq!(store_row.profile_key, Some("token_store"));
    assert_eq!(store_row.flag, Some("--token-store"));
    assert!(
        store_row.value.ends_with("(not present)"),
        "{}",
        store_row.value
    );
    let flag_path = dir.join("flag-store.json");
    let from_flag = strict(
        {
            let mut built = overrides(&dir, "");
            built.token_store = Some(flag_path.clone());
            built
        },
        &[("OWNSERP_TOKEN_STORE", &env_text)],
    )
    .expect("settings");
    assert_eq!(from_flag.token_store(), Some(flag_path.as_path()));
    let error = strict(
        overrides(&dir, ""),
        &[("OWNSERP_TOKEN_STORE", "relative.json")],
    )
    .expect_err("relative");
    assert!(
        error.to_string().contains("must be an absolute path"),
        "{error}"
    );
    let unresolved = strict(overrides(&dir, ""), &[]).expect("settings");
    assert_eq!(unresolved.token_store(), None);
}

#[test]
fn an_active_store_token_satisfies_the_token_rule_and_only_dead_ones_do_not() {
    let dir = ScratchDir::new("store-census");
    let store = dir.join("config").join("tokens.json");
    let settings = || strict(store_overrides(&dir, &store), &[]).expect("settings");
    assert_eq!(refusal_texts(&settings()).len(), 1);
    ownserp_core::create_token(
        &store,
        "old",
        Some(1),
        ownserp_core::unix_now() - 2 * 86_400,
        &[],
    )
    .expect("expired");
    ownserp_core::create_token(&store, "gone", None, ownserp_core::unix_now(), &[])
        .expect("create");
    ownserp_core::revoke_token(&store, "gone", ownserp_core::unix_now()).expect("revoke");
    let refusals = refusal_texts(&settings());
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(
        refusals[0].contains("no usable bearer token"),
        "{refusals:?}"
    );
    ownserp_core::create_token(&store, "ci", None, ownserp_core::unix_now(), &[]).expect("create");
    assert!(refusal_texts(&settings()).is_empty());
}

#[test]
fn a_store_name_that_a_static_token_also_uses_is_refused() {
    let dir = ScratchDir::new("store-clash");
    let store = dir.join("config").join("tokens.json");
    ownserp_core::create_token(&store, "ci", None, ownserp_core::unix_now(), &[]).expect("create");
    let settings = strict(store_overrides(&dir, &store), &[SPEND_CAP_TOKEN]).expect("settings");
    let refusals = refusal_texts(&settings);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(
        refusals[0].contains("the token name ci is used both by the token store"),
        "{refusals:?}"
    );
    assert!(!refusals[0].contains("jjjjjjjj"), "{refusals:?}");
}

#[cfg(unix)]
#[test]
fn a_store_that_others_can_read_or_a_symlinked_store_refuses_the_http_start() {
    use std::os::unix::fs::PermissionsExt;
    let dir = ScratchDir::new("store-shared");
    let store = dir.join("config").join("tokens.json");
    ownserp_core::create_token(&store, "ci", None, ownserp_core::unix_now(), &[]).expect("create");
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let refusals = refusal_texts(&strict(store_overrides(&dir, &store), &[]).expect("settings"));
    assert_eq!(refusals.len(), 2, "{refusals:?}");
    assert!(refusals[0].contains("run chmod 600 on it"), "{refusals:?}");
    assert!(
        refusals[1].contains("no usable bearer token"),
        "{refusals:?}"
    );
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let link = dir.join("config").join("linked.json");
    std::os::unix::fs::symlink(&store, &link).expect("link");
    let refusals = refusal_texts(&strict(store_overrides(&dir, &link), &[]).expect("settings"));
    assert!(refusals[0].contains("is a symbolic link"), "{refusals:?}");
}

#[test]
fn token_sources_name_the_store_and_the_static_token_names() {
    let dir = ScratchDir::new("store-sources");
    let map = environment(&[SPEND_CAP_TOKEN, ("XDG_CONFIG_HOME", "/srv/conf")]);
    let sources = Settings::token_sources_with(overrides(&dir, ""), |name| map.get(name).cloned())
        .expect("sources");
    assert_eq!(
        sources.store,
        PathBuf::from("/srv/conf/ownserp/tokens.json")
    );
    assert_eq!(sources.static_names, vec!["ci".to_owned()]);
    assert!(sources.static_problems.is_empty());
    let error = Settings::token_sources_with(overrides(&dir, ""), |_| None).expect_err("no home");
    assert!(error.to_string().contains("--token-store"), "{error}");
}

#[test]
fn a_malformed_static_token_variable_never_blocks_the_token_store() {
    let dir = ScratchDir::new("store-sources-malformed");
    let map = environment(&[
        ("OWNSERP_BEARER_TOKENS", "ci:first-token-value,leakedvalue"),
        ("XDG_CONFIG_HOME", "/srv/conf"),
    ]);
    let lookup = |name: &str| map.get(name).cloned();
    let store = Settings::token_store_path_with(overrides(&dir, ""), lookup).expect("store path");
    assert_eq!(store, PathBuf::from("/srv/conf/ownserp/tokens.json"));
    let sources = Settings::token_sources_with(overrides(&dir, ""), lookup).expect("sources");
    assert_eq!(sources.store, store);
    assert_eq!(sources.static_names, vec!["ci".to_owned()]);
    assert_eq!(
        sources.static_problems.len(),
        1,
        "{:?}",
        sources.static_problems
    );
    assert!(
        sources.static_problems[0].contains("entry 2 has no name"),
        "{:?}",
        sources.static_problems
    );
    assert!(!sources.static_problems[0].contains("leakedvalue"));
}
