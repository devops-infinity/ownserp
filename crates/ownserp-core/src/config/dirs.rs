use std::ffi::OsString;
use std::path::PathBuf;

use super::API_KEY_ENV;
use super::resolve::{Resolver, is_removed_variable, setting_env};
use crate::error::{Error, Result};
use crate::token_store::TOKEN_STORE_FILE;

pub(crate) fn default_data_dir() -> PathBuf {
    data_dir_from(&process_env).unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn config_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    base_dir(env, "XDG_CONFIG_HOME", ".config", "APPDATA").map(|base| base.join("ownserp"))
}

pub(super) fn data_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    base_dir(env, "XDG_DATA_HOME", ".local/share", LOCAL_APP_DATA).map(|base| base.join("ownserp"))
}

pub(crate) fn local_app_data_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env(LOCAL_APP_DATA).map(|base| PathBuf::from(base).join("ownserp"))
}

pub(crate) fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

pub(super) fn checked_process_env() -> Result<()> {
    refuse_non_utf8(std::env::vars_os())
}

const LOCATION_VARIABLES: [&str; 5] = [
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "APPDATA",
    LOCAL_APP_DATA,
];

const LOCAL_APP_DATA: &str = "LOCALAPPDATA";

fn refuse_non_utf8(variables: impl Iterator<Item = (OsString, OsString)>) -> Result<()> {
    let mut named: Vec<String> = variables
        .filter(|(_, value)| value.to_str().is_none())
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| {
            (name.starts_with("OWNSERP_") && !is_removed_variable(name))
                || name == API_KEY_ENV
                || LOCATION_VARIABLES.contains(&name.as_str())
        })
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    named.sort_unstable();
    Err(Error::Config(format!(
        "{} holds bytes that are not UTF-8, so ownserp cannot read it; set it again as UTF-8 text or unset it",
        named.join(", ")
    )))
}

fn base_dir(
    env: &impl Fn(&str) -> Option<String>,
    variable: &str,
    fallback: &str,
    windows_variable: &str,
) -> Option<PathBuf> {
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    if let Some(path) = absolute(variable) {
        return Some(path);
    }
    if let Some(home) = absolute("HOME") {
        return Some(home.join(fallback));
    }
    #[cfg(windows)]
    if let Some(path) = absolute(windows_variable) {
        return Some(path);
    }
    #[cfg(not(windows))]
    let _ = windows_variable;
    None
}

pub(super) fn ledger_dir(
    resolver: &mut Resolver<'_>,
    flag: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<PathBuf>,
) -> Result<PathBuf> {
    let default = || data_dir_from(env).map(|dir| dir.join("ledger"));
    let chosen = resolver.choose(
        "ledger_dir",
        flag,
        setting_env(env, "ledger_dir").map(|(_, dir)| PathBuf::from(dir)),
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
                        "no absolute base directory for the default ledger; set HOME or XDG_DATA_HOME (LOCALAPPDATA on Windows), or name the ledger directory with --ledger-dir or OWNSERP_LEDGER_DIR"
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

pub(super) fn token_store(
    resolver: &mut Resolver<'_>,
    flag: Option<PathBuf>,
    env: &impl Fn(&str) -> Option<String>,
    profile: Option<PathBuf>,
) -> Result<Option<PathBuf>> {
    let default = || config_dir_from(env).map(|dir| dir.join(TOKEN_STORE_FILE));
    let chosen = resolver.choose(
        "token_store",
        flag,
        setting_env(env, "token_store").map(|(_, path)| PathBuf::from(path)),
        profile,
    );
    let Some(path) = chosen else {
        return Ok(default());
    };
    if path.is_absolute() {
        return Ok(Some(path));
    }
    resolver.refuse(
        "token_store",
        Error::Config(format!(
            "token_store {} must be an absolute path",
            path.display()
        )),
    )?;
    Ok(default())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use crate::config::test_support::{base_overrides, environment, load, load_overrides};
    use crate::config::{Overrides, SettingSource, Settings};
    use crate::scratch_dir::ScratchDir;

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_ownserp_variable_is_refused_by_name_without_its_value() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad = || OsString::from_vec(vec![b'/', b't', 0xff, b'x']);
        let error = super::refuse_non_utf8(
            [
                (OsString::from("OWNSERP_LEDGER_DIR"), bad()),
                (OsString::from("SERPER_API_KEY"), bad()),
                (
                    OsString::from("OWNSERP_BIND"),
                    OsString::from("127.0.0.1:8777"),
                ),
                (OsString::from("LANG"), bad()),
            ]
            .into_iter(),
        )
        .expect_err("must fail");
        let text = error.to_string();
        assert!(
            text.contains("OWNSERP_LEDGER_DIR, SERPER_API_KEY"),
            "{text}"
        );
        assert!(!text.contains("OWNSERP_BIND"), "{text}");
        assert!(!text.contains("LANG"), "{text}");
        assert!(!text.contains("/t"), "{text}");
        assert!(
            super::refuse_non_utf8(
                [
                    (OsString::from("LANG"), bad()),
                    (OsString::from("OWNSERP_BIND"), OsString::from(":8777"))
                ]
                .into_iter()
            )
            .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_removed_variable_is_never_read_so_it_never_blocks_a_command() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad = || OsString::from_vec(vec![b's', 0xff]);
        assert!(
            super::refuse_non_utf8(
                [
                    (OsString::from("OWNSERP_PACK"), bad()),
                    (OsString::from("OWNSERP_TRUSTED_PROXIES"), bad()),
                ]
                .into_iter()
            )
            .is_ok()
        );
        let live = super::refuse_non_utf8(
            [
                (OsString::from("OWNSERP_PACK"), bad()),
                (OsString::from("OWNSERP_BIND"), bad()),
            ]
            .into_iter(),
        )
        .expect_err("a live variable is still refused");
        assert!(live.to_string().contains("OWNSERP_BIND"), "{live}");
        assert!(!live.to_string().contains("OWNSERP_PACK"), "{live}");
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_location_variable_is_refused_by_name_without_its_value() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad = || OsString::from_vec(vec![b'/', b'h', 0xfe, b'q']);
        for name in super::LOCATION_VARIABLES {
            let error = super::refuse_non_utf8(
                [
                    (OsString::from(name), bad()),
                    (OsString::from("LANG"), bad()),
                ]
                .into_iter(),
            )
            .expect_err("must fail");
            let text = error.to_string();
            assert!(
                text.contains(&format!("{name} holds bytes that are not UTF-8")),
                "{text}"
            );
            assert!(!text.contains("LANG"), "{text}");
            assert!(!text.contains("/h"), "{text}");
        }
        let error = super::refuse_non_utf8(
            [
                (OsString::from("XDG_DATA_HOME"), bad()),
                (OsString::from("HOME"), bad()),
            ]
            .into_iter(),
        )
        .expect_err("must fail");
        assert!(error.to_string().contains("HOME, XDG_DATA_HOME"), "{error}");
        assert!(
            super::refuse_non_utf8(
                [(OsString::from("HOME"), OsString::from("/home/someone"))].into_iter()
            )
            .is_ok()
        );
    }

    #[test]
    fn an_unresolvable_data_directory_is_refused_by_name() {
        let error = load_overrides(Overrides::default(), &[("SERPER_API_KEY", "test-key")])
            .expect_err("must fail");
        let text = error.to_string();
        assert!(text.contains("HOME"));
        assert!(!text.contains("XDG_CONFIG_HOME"), "{text}");
        assert!(text.contains("XDG_DATA_HOME"));
        assert!(text.contains("LOCALAPPDATA"));
        assert!(text.contains("--ledger-dir"));
        assert!(text.contains("OWNSERP_LEDGER_DIR"));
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
    fn a_bad_profile_value_names_the_source_whose_value_is_used_in_a_tolerant_load() {
        let scratch = ScratchDir::new("tolerant-bad-value");
        let good = scratch.join("good.toml");
        std::fs::write(&good, "cache_ttl_secs = 60\n").expect("good profile");
        let bad = scratch.join("bad.toml");
        std::fs::write(&bad, "cache_ttl_secs = \"abc\"\n").expect("bad profile");
        let variables = environment(&[
            ("SERPER_API_KEY", "test-key"),
            ("HOME", "/home/someone"),
            ("OWNSERP_CACHE_TTL_SECS", "abc"),
        ]);
        for (profile, flag, expected_problems, expected_source, expected_ttl) in [
            (good, None, 0, SettingSource::Profile, 60),
            (bad.clone(), None, 1, SettingSource::Fallback, 21_600),
            (bad, Some(5), 1, SettingSource::Flag, 5),
        ] {
            let (settings, problems) = Settings::load_tolerant_with_keychain(
                Overrides {
                    profile: Some(profile),
                    cache_ttl_secs: flag,
                    ..Overrides::default()
                },
                |name| variables.get(name).cloned(),
                || Ok(None),
            )
            .expect("tolerant");
            assert_eq!(problems.len(), expected_problems, "{problems:?}");
            assert!(
                problems
                    .iter()
                    .all(|problem| problem.contains(" in cache_ttl_secs: ")),
                "{problems:?}"
            );
            assert_eq!(
                settings.removed_variables(),
                vec![(
                    "OWNSERP_CACHE_TTL_SECS".to_owned(),
                    Some("the cache_ttl_secs profile key".to_owned())
                )]
            );
            assert_eq!(settings.source("cache_ttl_secs"), expected_source);
            assert_eq!(settings.cache_ttl_secs(), expected_ttl);
        }
    }

    #[test]
    fn a_relative_ledger_directory_falls_back_in_a_tolerant_load() {
        let variables = environment(&[("SERPER_API_KEY", "test-key"), ("HOME", "/home/someone")]);
        let scratch = ScratchDir::new("tolerant-ledger");
        let profile = scratch.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            Overrides {
                profile: Some(profile),
                ledger_dir: Some(PathBuf::from("relative-ledger")),
                ..Overrides::default()
            },
            |name| variables.get(name).cloned(),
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
}
