mod client;
mod json_merge;
mod skill_copy;
mod switch;
mod toml_merge;

pub use client::{ClientScope, ClientTool, client_home};
pub use json_merge::{json_server_entry, merge_json_server};
pub use skill_copy::{
    SKILL_BUILD_RECORD, SKILL_FILE_NAME, SkillCopy, auto_install_folders, inspect_skill_copy,
    is_newer_build, linked_skill_file, recorded_skill_build, skill_build_record,
    skill_record_folders,
};
pub use switch::{
    SkillAutoInstall, SkillAutoInstallReading, read_skill_auto_install, skill_auto_install_file,
    switch_file_obstacle,
};
pub use toml_merge::{merge_toml_table, without_table};

/// Why a client config file was left as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEditRefusal {
    message: String,
}

impl ConfigEditRefusal {
    fn new(reason: String) -> Self {
        Self {
            message: format!(
                "the config file {reason}, so nothing was written; edit the file by hand"
            ),
        }
    }

    fn unmanaged_shape() -> Self {
        Self::new("holds the entry in a form this command does not rewrite".to_owned())
    }
}

impl std::fmt::Display for ConfigEditRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConfigEditRefusal {}
