//! Tests the token store path, its tokens, and its file checks.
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
use ownserp_core::{Overrides, SettingSource, Settings};
use setting_loads::{SPEND_CAP_TOKEN, overrides, refusal_texts, row, strict};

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
        refusals[0].contains("needs a bearer token on every bind"),
        "{refusals:?}"
    );
    let create = format!(
        "ownserp token create <name> --token-store {}",
        store.display()
    );
    assert!(refusals[0].contains(&create), "{refusals:?}");
    assert!(!refusals[0].contains("require_token"), "{refusals:?}");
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
    assert!(refusals[0].contains("ownserp doctor"), "{refusals:?}");
    assert!(
        refusals[1].contains("needs a bearer token on every bind"),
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
    let variables = environment(&[SPEND_CAP_TOKEN, ("XDG_CONFIG_HOME", "/srv/conf")]);
    let sources =
        Settings::token_sources_with(overrides(&dir, ""), |name| variables.get(name).cloned())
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
    let variables = environment(&[
        ("OWNSERP_BEARER_TOKENS", "ci:first-token-value,leakedvalue"),
        ("XDG_CONFIG_HOME", "/srv/conf"),
    ]);
    let lookup = |name: &str| variables.get(name).cloned();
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
