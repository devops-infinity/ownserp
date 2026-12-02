pub(crate) use super::scratch_dir::ScratchDir;

use crate::config::{Overrides, Settings};

pub(crate) fn test_settings(
    scratch: &ScratchDir,
    env: &[(&'static str, &'static str)],
    enable_batch: bool,
) -> Settings {
    let env = env.to_vec();
    Settings::load_with_keychain(
        Overrides {
            profile: Some(scratch.profile()),
            ledger_dir: Some(scratch.path().to_path_buf()),
            cache_ttl_secs: Some(0),
            enable_batch: Some(enable_batch),
            ..Overrides::default()
        },
        move |name| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        },
        || Ok(None),
    )
    .expect("settings load")
}
