use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::KNOBS;
use super::dirs::config_dir_from;
use super::resolve::{Resolver, setting_env};
use crate::error::{Error, Result};
#[cfg(unix)]
use crate::file_safety::effective_uid;
use crate::fs_read::read_capped_text;
use crate::text::hide_long_words;
use crate::types::{PackTier, TimeFilter};

const MAX_PROFILE_BYTES: u64 = 64 * 1024;
const REMOVED_PROFILE_KEYS: &[(&str, &str)] = &[
    (
        "trusted_proxies",
        "the server reads each client address from its own TCP connection; delete the key",
    ),
    (
        "require_token",
        "serve --http now requires a bearer token on every bind, loopback included; delete the key, then run ownserp token create <name> and give the token to each HTTP client, or connect the client over stdio (ownserp serve without --http), which needs no token",
    ),
];

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    #[serde(default, rename = "version")]
    _version: Option<serde::de::IgnoredAny>,
    pub(super) pack: Option<PackTier>,
    pub(super) usd_per_1k: Option<f64>,
    pub(super) cache_ttl_secs: Option<u64>,
    pub(super) cache_max_bytes: Option<usize>,
    pub(super) ledger_dir: Option<PathBuf>,
    pub(super) per_call_credit_ceiling: Option<u32>,
    pub(super) session_budget_credits: Option<u64>,
    pub(super) enable_batch: Option<bool>,
    pub(super) allowed_tools: Option<Vec<String>>,
    pub(super) http: Option<bool>,
    pub(super) bind: Option<String>,
    pub(super) token_store: Option<PathBuf>,
    pub(super) allowed_hosts: Option<Vec<String>>,
    pub(super) rate_limit_per_minute: Option<u32>,
    pub(super) request_timeout_secs: Option<u64>,
    #[serde(default, deserialize_with = "freshness_from_toml")]
    pub(super) default_freshness: Option<TimeFilter>,
    pub(super) auto_resolve_links: Option<bool>,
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

pub(super) fn resolve_profile(
    resolver: &mut Resolver<'_>,
    flag: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(Option<PathBuf>, Profile)> {
    let profile_env = setting_env(env, "profile").map(|(_, path)| PathBuf::from(path));
    let requested = resolver.choose("profile", flag, profile_env, None);
    let is_path_given = requested.is_some();
    let path = match requested {
        Some(path) => Some(path),
        None => config_dir_from(env).map(|dir| dir.join("profile.toml")),
    };
    let profile = resolver
        .tolerate("profile", load_profile(path.as_deref(), is_path_given))?
        .unwrap_or_default();
    Ok((path, profile))
}

fn load_profile(path: Option<&Path>, is_path_given: bool) -> Result<Profile> {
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
    } else if is_path_given {
        Err(Error::Config(format!(
            "profile {} does not exist; fix --profile or OWNSERP_PROFILE",
            path.display()
        )))
    } else {
        Ok(Profile::default())
    }
}

fn read_profile(path: &Path) -> Result<Profile> {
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
    let unreadable = |error: std::io::Error| {
        Error::Config(format!(
            "cannot read profile {}: {error}; fix its permissions or remove it",
            path.display()
        ))
    };
    let file = std::fs::File::open(path).map_err(unreadable)?;
    let opened = file.metadata().map_err(unreadable)?;
    if let Some(reason) = access_problem(&opened) {
        return Err(Error::Config(format!(
            "profile {} {reason}",
            path.display()
        )));
    }
    let Some(raw) = read_capped_text(file, MAX_PROFILE_BYTES).map_err(unreadable)? else {
        return Err(Error::Config(format!(
            "profile {} grew past the {MAX_PROFILE_BYTES} byte cap while it was read; shorten it",
            path.display()
        )));
    };
    let table: toml::Table =
        toml::from_str(&raw).map_err(|error| parse_problem(path, &raw, &error))?;
    match table.get("version") {
        None | Some(toml::Value::Integer(1)) => {}
        Some(toml::Value::Integer(version)) if *version > 1 => {
            return Err(Error::Config(format!(
                "{} is version {version}, newer than this binary supports (1); upgrade ownserp or set version = 1",
                path.display()
            )));
        }
        Some(_) => {
            return Err(Error::Config(format!(
                "profile {} has a version other than 1, the only one there is; set version = 1 or delete the line",
                path.display()
            )));
        }
    }
    if let Some((key, reason)) = REMOVED_PROFILE_KEYS
        .iter()
        .find(|(key, _)| table.contains_key(*key))
    {
        return Err(Error::Config(format!(
            "profile {} sets {key}, which is removed because {reason}",
            path.display()
        )));
    }
    toml::from_str::<Profile>(&raw).map_err(|error| parse_problem(path, &raw, &error))
}

// The error's Display quotes the source line, which may hold a pasted key.
fn parse_problem(path: &Path, raw: &str, error: &toml::de::Error) -> Error {
    let place = error
        .span()
        .and_then(|span| raw.get(..span.start))
        .map_or_else(String::new, |before| {
            let line = before.split('\n').count();
            let column = before
                .rsplit('\n')
                .next()
                .map_or(0, |last| last.chars().count())
                + 1;
            format!(" at line {line}, column {column}")
        });
    let key = error
        .span()
        .and_then(|span| known_key_at(raw, span.start))
        .map_or_else(String::new, |key| format!(" in {key}"));
    Error::Config(format!(
        "profile {}: TOML error{place}{key}: {}",
        path.display(),
        hide_long_words(error.message())
    ))
}

// Only a registered key name is repeated, so pasted text on the line stays hidden.
fn known_key_at(raw: &str, start: usize) -> Option<&'static str> {
    let line_start = raw
        .get(..start)?
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let (written, _) = raw.get(line_start..)?.split_once('=')?;
    KNOBS
        .iter()
        .filter_map(|knob| knob.profile_key)
        .find(|key| *key == written.trim())
}

#[cfg(unix)]
fn access_problem(metadata: &std::fs::Metadata) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt;
    let owner = metadata.uid();
    if owner != effective_uid() && owner != 0 {
        return Some(
            "is owned by another user, who could change its budget, token store, and bind; chown it to the user that runs ownserp",
        );
    }
    (metadata.mode() & 0o022 != 0).then_some(
        "is writable by the group or other users, who could change its budget, token store, and bind; run chmod 644 or chmod 600 on it",
    )
}

#[cfg(not(unix))]
const fn access_problem(_metadata: &std::fs::Metadata) -> Option<&'static str> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Overrides;
    use crate::config::test_support::{base_overrides, load, load_overrides};
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn the_cache_ttl_comes_from_the_profile_when_no_flag_is_given() {
        let settings = load(
            "ttl",
            "cache_ttl_secs = 30\n",
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_CACHE_TTL_SECS", "99"),
            ],
            Overrides {
                cache_ttl_secs: None,
                ..base_overrides()
            },
        )
        .expect("settings");
        assert_eq!(settings.cache_ttl_secs(), 30);
        assert_eq!(
            settings.source("cache_ttl_secs"),
            crate::config::SettingSource::Profile
        );
    }

    #[test]
    fn an_explicit_profile_that_is_missing_is_refused() {
        let scratch = ScratchDir::new("profile-missing");
        let error = load_overrides(
            Overrides {
                profile: Some(scratch.join("absent.toml")),
                ledger_dir: Some(scratch.join("ledger")),
                ..Overrides::default()
            },
            &[("SERPER_API_KEY", "test-key")],
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("does not exist"));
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
    fn a_profile_parse_error_never_echoes_the_source_line() {
        let pasted = "0123456789abcdef".repeat(3);
        for body in [
            format!("version = 1\n{pasted}\n"),
            format!("version = 1\nsession_budget_credits = \"{pasted}\"\n"),
            format!("version = 1\n{pasted} = 1\n"),
        ] {
            let error = load("pasted-line", &body, &[], base_overrides())
                .expect_err("must fail")
                .to_string();
            assert!(!error.contains(&pasted), "{error}");
            assert!(error.contains("at line 2, column "), "{error}");
        }
        let named = load("named-key", "enable_batch = 7\n", &[], base_overrides())
            .expect_err("must fail")
            .to_string();
        assert!(named.contains(" in enable_batch: "), "{named}");
    }

    #[test]
    fn each_removed_profile_key_is_refused_with_its_own_reason() {
        let cases = [
            (
                "trusted_proxies = [\"10.0.0.0/8\"]\n",
                "sets trusted_proxies, which is removed because the server reads each client address from its own TCP connection; delete the key",
            ),
            (
                "require_token = false\n",
                "sets require_token, which is removed because serve --http now requires a bearer token on every bind, loopback included; delete the key, then run ownserp token create <name>",
            ),
        ];
        for (body, expected) in cases {
            let text = load(
                "removed-key",
                body,
                &[("SERPER_API_KEY", "test-key")],
                base_overrides(),
            )
            .expect_err("a removed key is refused")
            .to_string();
            assert!(text.contains(expected), "{text}");
        }
        let text = load(
            "removed-require-token",
            "require_token = true\n",
            &[],
            base_overrides(),
        )
        .expect_err("a removed key is refused whatever its value")
        .to_string();
        assert!(
            text.contains("ownserp serve without --http), which needs no token"),
            "{text}"
        );
    }

    #[test]
    fn a_profile_version_other_than_one_is_refused() {
        let read = |body: &str| {
            load(
                "profile-version",
                body,
                &[("SERPER_API_KEY", "test-key")],
                base_overrides(),
            )
        };
        for version in ["0", "-1", "\"1\"", "1.0"] {
            let error = read(&format!("version = {version}\n")).expect_err("refused");
            assert_eq!(error.code(), "ownserp.config_error", "{version}");
            assert!(error.to_string().contains("set version = 1"), "{error}");
        }
        assert!(read("version = 1\n").is_ok());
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
        let settings =
            load_overrides(base_overrides(), &[("SERPER_API_KEY", "test-key")]).expect("settings");
        assert_eq!(settings.profile_path.as_deref(), None);
    }

    #[test]
    fn an_empty_profile_variable_is_ignored() {
        let scratch = ScratchDir::new("xdg");
        let config = scratch.join("ownserp");
        std::fs::create_dir_all(&config).expect("dir");
        std::fs::write(config.join("profile.toml"), "cache_ttl_secs = 9\n").expect("profile");
        let xdg = scratch.display().to_string();
        let settings = load_overrides(
            Overrides {
                ledger_dir: Some(scratch.join("ledger")),
                ..Overrides::default()
            },
            &[
                ("SERPER_API_KEY", "test-key"),
                ("OWNSERP_PROFILE", "  "),
                ("XDG_CONFIG_HOME", &xdg),
            ],
        )
        .expect("settings");
        assert_eq!(settings.cache_ttl_secs(), 9);
        let expected = config.join("profile.toml");
        assert_eq!(settings.profile_path.as_deref(), Some(expected.as_path()));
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
    fn a_profile_that_is_not_a_regular_file_is_refused() {
        let scratch = ScratchDir::new("profile-dir");
        let error = load_overrides(
            Overrides {
                profile: Some(scratch.to_path_buf()),
                ledger_dir: Some(scratch.join("ledger")),
                cache_ttl_secs: Some(0),
                ..Overrides::default()
            },
            &[("SERPER_API_KEY", "test-key")],
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("not a regular file"));
    }

    #[cfg(unix)]
    fn load_with_mode(
        scratch: &ScratchDir,
        name: &str,
        mode: u32,
    ) -> Result<crate::config::Settings> {
        use std::os::unix::fs::PermissionsExt;
        let profile = scratch.join(name);
        std::fs::write(&profile, "cache_ttl_secs = 7\n").expect("profile");
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(mode)).expect("chmod");
        load_overrides(
            Overrides {
                profile: Some(profile),
                ledger_dir: Some(scratch.join("ledger")),
                ..Overrides::default()
            },
            &[("SERPER_API_KEY", "test-key")],
        )
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_others_can_write_is_refused() {
        let scratch = ScratchDir::new("profile-mode");
        for (name, mode) in [
            ("open.toml", 0o666),
            ("group.toml", 0o664),
            ("other.toml", 0o602),
        ] {
            let error = load_with_mode(&scratch, name, mode).expect_err("must fail");
            let text = error.to_string();
            assert!(
                text.contains("is writable by the group or other users"),
                "{mode:o}: {text}"
            );
            assert!(text.contains("chmod 644"), "{mode:o}: {text}");
        }
        for (name, mode) in [
            ("shared.toml", 0o644),
            ("private.toml", 0o600),
            ("read.toml", 0o444),
        ] {
            let settings =
                load_with_mode(&scratch, name, mode).expect("readable by others is fine");
            assert_eq!(settings.cache_ttl_secs(), 7, "{mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_profile_is_judged_by_its_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let scratch = ScratchDir::new("profile-link-mode");
        let target = scratch.join("real.toml");
        std::fs::write(&target, "cache_ttl_secs = 5\n").expect("target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o666)).expect("chmod");
        let link = scratch.join("profile.toml");
        symlink(&target, &link).expect("link");
        let error = load_overrides(
            Overrides {
                profile: Some(link),
                ledger_dir: Some(scratch.join("ledger")),
                ..Overrides::default()
            },
            &[("SERPER_API_KEY", "test-key")],
        )
        .expect_err("a writable target is refused through the link");
        assert!(
            error
                .to_string()
                .contains("writable by the group or other users"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_profile_is_followed() {
        use std::os::unix::fs::symlink;
        let scratch = ScratchDir::new("profile-link");
        let target = scratch.join("real.toml");
        std::fs::write(&target, "cache_ttl_secs = 5\n").expect("target");
        let link = scratch.join("profile.toml");
        symlink(&target, &link).expect("link");
        let settings = load_overrides(
            Overrides {
                profile: Some(link),
                ledger_dir: Some(scratch.join("ledger")),
                ..Overrides::default()
            },
            &[("SERPER_API_KEY", "test-key")],
        )
        .expect("a symlink to a regular profile is allowed");
        assert_eq!(settings.cache_ttl_secs(), 5);
    }
}
