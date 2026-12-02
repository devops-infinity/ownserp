use crate::config::test_support::settings_in;
use crate::config::{Overrides, Settings};
use crate::scratch_dir::ScratchDir;

pub(crate) fn test_settings(
    scratch: &ScratchDir,
    env: &[(&str, &str)],
    enable_batch: bool,
) -> Settings {
    settings_in(scratch, env, |overrides| Overrides {
        enable_batch: Some(enable_batch),
        ..overrides
    })
}
