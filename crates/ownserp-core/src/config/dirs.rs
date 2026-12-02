use std::path::PathBuf;

use super::resolve::{Resolver, non_empty_env};
use crate::error::{Error, Result};

pub fn default_config_dir() -> PathBuf {
    config_dir_from(&process_env).unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_data_dir() -> PathBuf {
    data_dir_from(&process_env).unwrap_or_else(|| PathBuf::from("."))
}

pub(super) fn config_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    base_dir(env, "XDG_CONFIG_HOME", ".config", "APPDATA").map(|base| base.join("ownserp"))
}

fn data_dir_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    base_dir(env, "XDG_DATA_HOME", ".local/share", "LOCALAPPDATA").map(|base| base.join("ownserp"))
}

pub(crate) fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn base_dir(
    env: &impl Fn(&str) -> Option<String>,
    variable: &str,
    fallback: &str,
    windows_variable: &str,
) -> Option<PathBuf> {
    if let Some(path) = env(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(path);
    }
    if let Some(home) = env("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(home.join(fallback));
    }
    #[cfg(windows)]
    if let Some(path) = env(windows_variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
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
        non_empty_env(env, "OWNSERP_LEDGER_DIR").map(PathBuf::from),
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
                        "no absolute base directory for the default ledger; set HOME, XDG_CONFIG_HOME, or XDG_DATA_HOME, or pass an explicit ledger directory"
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use crate::config::test_support::{
        ScratchDir, base_overrides, environment, load, load_overrides,
    };
    use crate::config::{Overrides, SettingSource, Settings};

    #[test]
    fn an_unresolvable_data_directory_is_refused_by_name() {
        let error = load_overrides(Overrides::default(), &[("SERPER_API_KEY", "test-key")])
            .expect_err("must fail");
        let text = error.to_string();
        assert!(text.contains("HOME"));
        assert!(text.contains("XDG_CONFIG_HOME"));
        assert!(text.contains("XDG_DATA_HOME"));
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
    fn a_relative_ledger_directory_falls_back_in_a_tolerant_load() {
        let map = environment(&[("SERPER_API_KEY", "test-key"), ("HOME", "/home/someone")]);
        let scratch = ScratchDir::new("tolerant-ledger");
        let profile = scratch.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        let (settings, problems) = Settings::load_tolerant_with_keychain(
            Overrides {
                profile: Some(profile),
                ledger_dir: Some(PathBuf::from("relative-ledger")),
                ..Overrides::default()
            },
            |name| map.get(name).cloned(),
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
