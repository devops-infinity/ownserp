use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::config::{config_dir_from, process_env};
use crate::fs_read::read_capped_text;

const SWITCH_FILE: &str = "skill-auto-install";
const SWITCH_CAP_BYTES: u64 = 64;
const REWRITE_STEP: &str =
    "run `ownserp skill auto-install on` or `ownserp skill auto-install off` to rewrite it";

/// Whether `serve` writes the agent skill into each client folder it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkillAutoInstall {
    /// `serve` installs or refreshes the skill.
    On,
    /// `serve` leaves the skill as it is.
    Off,
}

impl SkillAutoInstall {
    /// The word the switch file holds.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// The full text of the switch file.
    #[must_use]
    pub const fn file_text(self) -> &'static str {
        match self {
            Self::On => "on\n",
            Self::Off => "off\n",
        }
    }
}

/// The switch as read from its file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkillAutoInstallReading {
    /// The switch in force; a missing or broken file leaves it on.
    pub switch: SkillAutoInstall,
    /// Whether the switch file exists.
    pub is_file_present: bool,
    /// Why the file could not be used, with the step that fixes it.
    pub problem: Option<String>,
}

impl SkillAutoInstallReading {
    /// One-line summary of the switch for a report.
    #[must_use]
    pub fn summary(&self) -> String {
        match (&self.problem, self.is_file_present) {
            (Some(_), _) => {
                "on (the switch file is broken, so the skill is still installed)".to_owned()
            }
            (None, false) => "on (no switch file)".to_owned(),
            (None, true) => self.switch.as_str().to_owned(),
        }
    }
}

/// Path of the switch file in the ownserp config folder, or `None` when no config folder resolves.
#[must_use]
pub fn skill_auto_install_file() -> Option<PathBuf> {
    switch_file_from(&process_env)
}

fn switch_file_from(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    config_dir_from(env).map(|dir| dir.join(SWITCH_FILE))
}

fn read_switch_text(file: &Path) -> std::io::Result<Option<String>> {
    let handle = std::fs::File::open(file)?;
    if !handle.metadata()?.is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "it is not a regular file",
        ));
    }
    read_capped_text(handle, SWITCH_CAP_BYTES)
}

/// Reads the switch file; a missing file means on.
#[must_use]
pub fn read_skill_auto_install(file: &Path) -> SkillAutoInstallReading {
    let broken = |cause: String| SkillAutoInstallReading {
        switch: SkillAutoInstall::On,
        is_file_present: true,
        problem: Some(format!(
            "{cause}, so the skill auto install stays on; {REWRITE_STEP}"
        )),
    };
    let text = match read_switch_text(file) {
        Ok(Some(text)) => text,
        Ok(None) => return broken(format!("{} is too large", file.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return SkillAutoInstallReading {
                switch: SkillAutoInstall::On,
                is_file_present: false,
                problem: None,
            };
        }
        Err(error) => return broken(format!("{} could not be read ({error})", file.display())),
    };
    let switch = match text.trim() {
        "on" => SkillAutoInstall::On,
        "off" => SkillAutoInstall::Off,
        _ => return broken(format!("{} holds neither on nor off", file.display())),
    };
    SkillAutoInstallReading {
        switch,
        is_file_present: true,
        problem: None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn a_missing_switch_file_means_on() {
        let folder = ScratchDir::new("switch-missing");
        let reading = read_skill_auto_install(&folder.join(SWITCH_FILE));
        assert_eq!(reading.switch, SkillAutoInstall::On);
        assert!(!reading.is_file_present);
        assert!(reading.problem.is_none());
        assert_eq!(reading.summary(), "on (no switch file)");
    }

    #[test]
    fn each_word_is_read_back() {
        let folder = ScratchDir::new("switch-words");
        let file = folder.join(SWITCH_FILE);
        for switch in [SkillAutoInstall::Off, SkillAutoInstall::On] {
            std::fs::write(&file, switch.file_text()).expect("write");
            let reading = read_skill_auto_install(&file);
            assert_eq!(reading.switch, switch);
            assert!(reading.is_file_present);
            assert_eq!(reading.summary(), switch.as_str());
        }
    }

    #[test]
    fn a_broken_switch_file_stays_on_and_names_the_fix() {
        let folder = ScratchDir::new("switch-broken");
        let file = folder.join(SWITCH_FILE);
        std::fs::write(&file, "maybe\n").expect("write");
        let reading = read_skill_auto_install(&file);
        assert_eq!(reading.switch, SkillAutoInstall::On);
        assert!(
            reading
                .summary()
                .starts_with("on (the switch file is broken")
        );
        let problem = reading.problem.expect("problem");
        assert!(problem.contains("neither on nor off"), "{problem}");
        assert!(
            problem.contains("ownserp skill auto-install off"),
            "{problem}"
        );
        std::fs::remove_file(&file).expect("remove");
        std::fs::create_dir(&file).expect("folder");
        let problem = read_skill_auto_install(&file).problem.expect("problem");
        assert!(problem.contains("could not be read"), "{problem}");
        std::fs::remove_dir(&file).expect("remove");
        std::fs::write(&file, "x".repeat(200)).expect("large");
        let problem = read_skill_auto_install(&file).problem.expect("problem");
        assert!(problem.contains("too large"), "{problem}");
    }

    #[test]
    fn the_switch_file_sits_in_the_config_folder() {
        let config = std::env::temp_dir().join("ownserp-config-home");
        let map = BTreeMap::from([("XDG_CONFIG_HOME", config.display().to_string())]);
        assert_eq!(
            switch_file_from(&|name: &str| map.get(name).cloned()),
            Some(config.join("ownserp").join(SWITCH_FILE))
        );
        assert_eq!(switch_file_from(&|_: &str| None), None);
    }
}
