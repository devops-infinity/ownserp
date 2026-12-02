use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::dirs::config_dir_from;
use super::resolve::{Resolver, non_empty_env};
use crate::error::{Error, Result};
use crate::types::{PackTier, TimeFilter};

const MAX_PROFILE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    #[serde(default = "profile_version", rename = "version")]
    _version: u32,
    pub(super) pack: Option<PackTier>,
    pub(super) usd_per_1k: Option<f64>,
    pub(super) cache_ttl_secs: Option<u64>,
    pub(super) cache_max_bytes: Option<usize>,
    pub(super) ledger_dir: Option<PathBuf>,
    pub(super) per_call_credit_ceiling: Option<u32>,
    pub(super) session_budget_credits: Option<u64>,
    pub(super) enable_batch: Option<bool>,
    pub(super) http: Option<bool>,
    pub(super) bind: Option<String>,
    pub(super) require_token: Option<bool>,
    pub(super) allowed_hosts: Option<Vec<String>>,
    pub(super) trusted_proxies: Option<ProxyList>,
    pub(super) request_timeout_secs: Option<u64>,
    #[serde(default, deserialize_with = "freshness_from_toml")]
    pub(super) default_freshness: Option<TimeFilter>,
    pub(super) auto_resolve_links: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum ProxyList {
    Joined(String),
    Entries(Vec<String>),
}

const fn profile_version() -> u32 {
    1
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Overrides;
    use crate::config::test_support::{ScratchDir, base_overrides, load, load_overrides};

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
        assert_eq!(settings.profile_path(), None);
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
        assert_eq!(settings.profile_path(), Some(expected.as_path()));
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
