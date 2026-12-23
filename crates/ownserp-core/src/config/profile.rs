use std::path::{Path, PathBuf};
use std::sync::Once;

use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeSeed, IgnoredAny, IntoDeserializer, MapAccess, Visitor};

use super::KNOBS;
use super::dirs::config_dir_from;
use super::resolve::{Resolver, setting_env};
use super::upkeep::table::gone_key;
use crate::error::{Error, Result};
#[cfg(unix)]
use crate::file_safety::{effective_uid, restrict_to_owner, writable_by_others};
use crate::fs_read::read_capped_text;
use crate::text::{hide_long_words, sanitize};
use crate::types::{PackTier, TimeFilter};

const MAX_PROFILE_BYTES: u64 = 64 * 1024;
const VERSION_KEY: &str = "version";
const REQUEST_LIMIT_KEY: &str = "rate_limit_per_minute";
static IDLE_KEYS_LOG: Once = Once::new();

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    #[serde(default, rename = "version")]
    _version: Option<IgnoredAny>,
    pub(super) pack: Option<PackTier>,
    pub(super) usd_per_1k: Option<f64>,
    pub(super) cache_ttl_secs: Option<u64>,
    pub(super) cache_max_bytes: Option<usize>,
    pub(super) ledger_dir: Option<PathBuf>,
    pub(super) per_call_credit_ceiling: Option<toml::Value>,
    pub(super) session_budget_credits: Option<toml::Value>,
    pub(super) enable_batch: Option<bool>,
    pub(super) allowed_tools: Option<Vec<String>>,
    pub(super) http: Option<bool>,
    pub(super) bind: Option<String>,
    pub(super) token_store: Option<PathBuf>,
    pub(super) allowed_hosts: Option<Vec<String>>,
    #[serde(default, rename = "rate_limit_per_minute")]
    _rate_limit_per_minute: Option<IgnoredAny>,
    pub(super) request_timeout_secs: Option<u64>,
    #[serde(default, deserialize_with = "freshness_from_toml")]
    pub(super) default_freshness: Option<TimeFilter>,
    pub(super) auto_resolve_links: Option<bool>,
    #[serde(skip)]
    pub(super) idle_keys_warning: Option<String>,
}

/// A profile of another version, read by its known keys, with the names of the others.
struct OtherVersionProfile {
    profile: Profile,
    unknown_keys: Vec<String>,
}

impl<'de> Deserialize<'de> for OtherVersionProfile {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_map(KnownKeysVisitor)
    }
}

struct KnownKeysVisitor;

impl<'de> Visitor<'de> for KnownKeysVisitor {
    type Value = OtherVersionProfile;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a table of profile keys")
    }

    fn visit_map<A: MapAccess<'de>>(
        self,
        entries: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut unknown_keys = Vec::new();
        let known_entries = KnownEntries {
            entries,
            unknown_keys: &mut unknown_keys,
        };
        let profile = Profile::deserialize(MapAccessDeserializer::new(known_entries))?;
        Ok(OtherVersionProfile {
            profile,
            unknown_keys,
        })
    }
}

struct KnownEntries<'a, A> {
    entries: A,
    unknown_keys: &'a mut Vec<String>,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for KnownEntries<'_, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, Self::Error> {
        while let Some(key) = self.entries.next_key::<String>()? {
            if key == VERSION_KEY
                || KNOBS
                    .iter()
                    .any(|knob| knob.profile_key == Some(key.as_str()))
            {
                return seed.deserialize(key.into_deserializer()).map(Some);
            }
            self.entries.next_value::<IgnoredAny>()?;
            self.unknown_keys.push(key);
        }
        Ok(None)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, Self::Error> {
        self.entries.next_value_seed(seed)
    }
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

/// The profile that these flags and variables name, or the default one.
pub(super) fn chosen_path(
    flag: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    flag.or_else(|| setting_env(env, "profile").map(|(_, path)| PathBuf::from(path)))
        .or_else(|| default_path(env))
}

fn default_path(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    config_dir_from(env).map(|dir| dir.join("profile.toml"))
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
        None => default_path(env),
    };
    let profile = resolver
        .tolerate("profile", load_profile(path.as_deref(), is_path_given))?
        .unwrap_or_default();
    if let Some(warning) = &profile.idle_keys_warning
        && resolver.is_strict()
    {
        // One command can read the profile several times, and one warning is enough.
        IDLE_KEYS_LOG.call_once(|| tracing::warn!("{warning}"));
    }
    Ok((path, profile))
}

pub(super) fn load_profile(path: Option<&Path>, is_path_given: bool) -> Result<Profile> {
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
    if let Some(reason) = access_problem(path, &file, &opened) {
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
    if !matches!(table.get(VERSION_KEY), None | Some(toml::Value::Integer(1))) {
        let OtherVersionProfile {
            mut profile,
            unknown_keys,
        } = toml::from_str(&raw).map_err(|error| parse_problem(path, &raw, &error))?;
        profile.idle_keys_warning = unknown_keys_warning(path, &unknown_keys);
        return Ok(profile);
    }
    if let Some(gone) = table
        .keys()
        .filter(|key| *key != REQUEST_LIMIT_KEY)
        .find_map(|key| gone_key(key))
    {
        let step = if gone.step.is_empty() { "" } else { ", then " };
        return Err(Error::Config(format!(
            "profile {} sets {}, which is removed because {}; delete the key{step}{}",
            path.display(),
            gone.key,
            gone.why,
            gone.step
        )));
    }
    let mut profile: Profile =
        toml::from_str(&raw).map_err(|error| parse_problem(path, &raw, &error))?;
    profile.idle_keys_warning = table.contains_key(REQUEST_LIMIT_KEY).then(|| {
        format!(
            "profile {} sets {REQUEST_LIMIT_KEY}, which does nothing any more, because ownserp does not limit requests; delete the key",
            path.display()
        )
    });
    Ok(profile)
}

fn unknown_keys_warning(path: &Path, unknown_keys: &[String]) -> Option<String> {
    let names: Vec<String> = unknown_keys
        .iter()
        .map(|key| hide_long_words(&sanitize(key)))
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "profile {} has a version other than 1, so ownserp uses the keys it knows and ignores {}; run ownserp update to see if a newer release knows more",
            path.display(),
            names.join(", ")
        )
    })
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
fn access_problem(
    path: &Path,
    file: &std::fs::File,
    metadata: &std::fs::Metadata,
) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt;
    let owner = metadata.uid();
    if owner != effective_uid() && owner != 0 {
        return Some(
            "is owned by another user, who could change its tool list, token store, and bind; chown it to the user that runs ownserp",
        );
    }
    if !writable_by_others(metadata) {
        return None;
    }
    if owner != effective_uid() || restrict_to_owner(file).is_err() {
        return Some(
            "is writable by the group or other users, who could change its tool list, token store, and bind; run chmod 644 or chmod 600 on it",
        );
    }
    tracing::warn!(
        profile = %path.display(),
        "the group or other users could write the profile, so its mode was set to 600; check its settings if another user may have changed them"
    );
    crate::file_safety::keep_shared_file("the profile");
    None
}

#[cfg(not(unix))]
const fn access_problem(
    _path: &Path,
    _file: &std::fs::File,
    _metadata: &std::fs::Metadata,
) -> Option<&'static str> {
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
            format!("version = 1\ncache_ttl_secs = \"{pasted}\"\n"),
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

    fn load_text(body: &str) -> Result<crate::config::Settings> {
        load(
            "profile-version",
            body,
            &[("SERPER_API_KEY", "test-key")],
            base_overrides(),
        )
    }

    #[test]
    fn a_profile_of_any_version_loads_with_the_keys_it_shares() {
        for version in ["0", "-1", "1", "2", "99", "\"1\"", "1.0"] {
            let settings = load_text(&format!(
                "version = {version}\nsession_budget_credits = 50\nbind = \"127.0.0.1:9000\"\n"
            ))
            .expect(version);
            assert_eq!(
                settings.session_budget_credits().map(crate::Credits::get),
                Some(50),
                "{version}"
            );
            assert_eq!(settings.bind(), "127.0.0.1:9000", "{version}");
            assert_eq!(settings.profile_warning(), None, "{version}");
        }
    }

    #[test]
    fn every_unknown_key_of_another_version_is_named_in_one_warning() {
        let pasted = "0123456789abcdef".repeat(3);
        let settings = load_text(&format!(
            "new_key = true\nversion = 2\nenable_batch = true\nrequire_token = false\n{pasted} = 1\n[search]\nengine = \"next\"\n"
        ))
        .expect("loads");
        assert!(settings.enable_batch());
        let warning = settings.profile_warning().expect("a warning");
        assert!(
            warning.contains(
                "has a version other than 1, so ownserp uses the keys it knows and ignores <hidden>, new_key, require_token, search; run ownserp update"
            ),
            "{warning}"
        );
    }

    #[test]
    fn a_bad_value_of_a_known_key_is_refused_in_every_version_with_its_place() {
        for version in [1, 2] {
            let error = load_text(&format!("version = {version}\nenable_batch = 7\n"))
                .expect_err("refused")
                .to_string();
            assert!(
                error.contains("at line 2, column 16 in enable_batch: "),
                "{error}"
            );
        }
    }

    #[test]
    fn every_profile_key_of_the_settings_table_is_known_in_another_version() {
        for key in KNOBS.iter().filter_map(|knob| knob.profile_key) {
            let text = match load_text(&format!("version = 2\n{key} = {{}}\n")) {
                Ok(settings) => settings.skipped_entries().join("; "),
                Err(error) => error.to_string(),
            };
            assert!(text.contains(key), "{key}: {text}");
            assert!(!text.contains("unknown field"), "{text}");
        }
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
    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_of_this_user_that_others_can_write_is_closed_and_used() {
        let scratch = ScratchDir::new("profile-mode");
        for (name, mode, expected) in [
            ("open.toml", 0o666, 0o600),
            ("group.toml", 0o664, 0o600),
            ("other.toml", 0o602, 0o600),
            ("shared.toml", 0o644, 0o644),
            ("private.toml", 0o600, 0o600),
            ("read.toml", 0o444, 0o444),
        ] {
            let warnings = crate::audit::capture::warnings_during(|| {
                let settings = load_with_mode(&scratch, name, mode).expect("the profile loads");
                assert_eq!(settings.cache_ttl_secs(), 7, "{mode:o}");
            });
            assert_eq!(mode_of(&scratch.join(name)), expected, "{mode:o}");
            let named = warnings
                .iter()
                .filter(|warning| warning["message"].to_string().contains("set to 600"))
                .count();
            assert_eq!(named, usize::from(mode != expected), "{warnings:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_writable_profile_of_another_owner_is_refused_and_keeps_its_mode() {
        use std::os::unix::fs::MetadataExt;
        let root_owned = std::path::Path::new("/tmp");
        let metadata = std::fs::metadata(root_owned).expect("stat");
        if metadata.uid() == effective_uid() || !writable_by_others(&metadata) {
            return;
        }
        let opened = std::fs::File::open(root_owned).expect("open");
        assert!(
            access_problem(root_owned, &opened, &metadata)
                .is_some_and(|reason| reason.contains("chmod 644"))
        );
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
        load_overrides(
            Overrides {
                profile: Some(link),
                ledger_dir: Some(scratch.join("ledger")),
                ..Overrides::default()
            },
            &[("SERPER_API_KEY", "test-key")],
        )
        .expect("the profile loads through the link");
        assert_eq!(mode_of(&target), 0o600, "the target is closed");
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
