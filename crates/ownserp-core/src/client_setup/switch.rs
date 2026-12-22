use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::config::{config_dir_from, process_env};
use crate::file_safety::open_regular_no_follow;
use crate::fs_read::read_capped_text;

const SWITCH_FILE: &str = "skill-auto-install";
const SWITCH_CAP_BYTES: u64 = 64;
const REWRITE_STEP: &str =
    "run `ownserp skill auto-install on` or `ownserp skill auto-install off` to rewrite it";
const NO_SWITCH_FOLDER: &str = "no absolute config folder holds the switch file; set HOME or XDG_CONFIG_HOME (APPDATA on Windows)";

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
    /// The switch file read, or `None` when no config folder resolves.
    pub file: Option<PathBuf>,
    obstacle: Option<String>,
}

impl SkillAutoInstallReading {
    fn from_file(file: &Path, switch: SkillAutoInstall, is_file_present: bool) -> Self {
        Self {
            switch,
            is_file_present,
            problem: None,
            file: Some(file.to_path_buf()),
            obstacle: None,
        }
    }

    /// Why no switch file can be written, when no config folder resolves.
    #[must_use]
    pub const fn unavailable(&self) -> Option<&'static str> {
        match self.file {
            Some(_) => None,
            None => Some(NO_SWITCH_FOLDER),
        }
    }

    /// The switch with the file that holds it, for a report line.
    #[must_use]
    pub fn describe(&self) -> String {
        match &self.file {
            Some(file) => format!("{} [{}]", self.summary(), file.display()),
            None => format!("{}; {NO_SWITCH_FOLDER}", self.switch.as_str()),
        }
    }

    /// The step that sets the switch to `switch`, after the step that clears what blocks its file.
    #[must_use]
    pub fn switch_step(&self, switch: SkillAutoInstall) -> String {
        let command = format!("run ownserp skill auto-install {}", switch.as_str());
        match &self.obstacle {
            Some(obstacle) => format!("{obstacle}, then {command}"),
            None => command,
        }
    }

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
    read_capped_text(open_regular_no_follow(file)?, SWITCH_CAP_BYTES)
}

/// What stands where the switch file or its config folder belongs, with the step that clears it.
#[must_use]
pub fn switch_file_obstacle(file: &Path) -> Option<String> {
    if std::fs::metadata(file).is_ok_and(|metadata| metadata.is_dir()) {
        return Some(format!(
            "{} is a folder, not the switch file; move that folder away",
            file.display()
        ));
    }
    let mut parent = file.parent();
    while let Some(folder) = parent.filter(|folder| !folder.as_os_str().is_empty()) {
        match std::fs::metadata(folder) {
            Ok(metadata) if metadata.is_dir() => return None,
            Ok(_) => {
                return Some(format!(
                    "{} is a file where the config folder belongs; move that file away",
                    folder.display()
                ));
            }
            Err(_) => parent = folder.parent(),
        }
    }
    None
}

/// Reads the switch file; a missing file, or no config folder to hold one, means on.
#[must_use]
pub fn read_skill_auto_install(file: Option<&Path>) -> SkillAutoInstallReading {
    let Some(file) = file else {
        return SkillAutoInstallReading {
            switch: SkillAutoInstall::On,
            is_file_present: false,
            problem: None,
            file: None,
            obstacle: None,
        };
    };
    let broken = |cause: String| SkillAutoInstallReading {
        problem: Some(format!(
            "{cause}, so the skill auto install stays on; {REWRITE_STEP}"
        )),
        ..SkillAutoInstallReading::from_file(file, SkillAutoInstall::On, true)
    };
    if let Some(obstacle) = switch_file_obstacle(file) {
        return SkillAutoInstallReading {
            problem: Some(format!(
                "{obstacle}, then {REWRITE_STEP}; until then the skill auto install stays on"
            )),
            obstacle: Some(obstacle),
            ..SkillAutoInstallReading::from_file(file, SkillAutoInstall::On, true)
        };
    }
    let text = match read_switch_text(file) {
        Ok(Some(text)) => text,
        Ok(None) => return broken(format!("{} is too large", file.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return SkillAutoInstallReading::from_file(file, SkillAutoInstall::On, false);
        }
        Err(error) => return broken(format!("{} could not be read ({error})", file.display())),
    };
    match text.trim() {
        "on" => SkillAutoInstallReading::from_file(file, SkillAutoInstall::On, true),
        "off" => SkillAutoInstallReading::from_file(file, SkillAutoInstall::Off, true),
        _ => broken(format!("{} holds neither on nor off", file.display())),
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
        let reading = read_skill_auto_install(Some(&folder.join(SWITCH_FILE)));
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
            let reading = read_skill_auto_install(Some(&file));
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
        let reading = read_skill_auto_install(Some(&file));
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
        let problem = read_skill_auto_install(Some(&file))
            .problem
            .expect("problem");
        assert!(
            problem.contains("is a folder, not the switch file; move that folder away"),
            "{problem}"
        );
        assert!(
            problem.contains("ownserp skill auto-install on"),
            "{problem}"
        );
        std::fs::remove_dir(&file).expect("remove");
        std::fs::write(&file, "x".repeat(200)).expect("large");
        let problem = read_skill_auto_install(Some(&file))
            .problem
            .expect("problem");
        assert!(problem.contains("too large"), "{problem}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_switch_file_is_not_followed_and_names_the_link() {
        let folder = ScratchDir::new("switch-link");
        let target = folder.join("elsewhere");
        std::fs::write(&target, SkillAutoInstall::Off.file_text()).expect("target");
        let file = folder.join(SWITCH_FILE);
        std::os::unix::fs::symlink(&target, &file).expect("link");
        let reading = read_skill_auto_install(Some(&file));
        assert_eq!(reading.switch, SkillAutoInstall::On);
        let problem = reading.problem.expect("problem");
        assert!(
            problem.contains("it is a symbolic link, which ownserp does not follow"),
            "{problem}"
        );
    }

    #[test]
    fn a_file_in_place_of_the_config_folder_is_named() {
        let folder = ScratchDir::new("switch-parent-file");
        let config = folder.join("ownserp");
        std::fs::write(&config, "not a folder").expect("file");
        let file = config.join(SWITCH_FILE);
        let obstacle = switch_file_obstacle(&file).expect("obstacle");
        assert!(
            obstacle.contains("is a file where the config folder belongs"),
            "{obstacle}"
        );
        let problem = read_skill_auto_install(Some(&file))
            .problem
            .expect("problem");
        assert!(problem.starts_with(&obstacle), "{problem}");
        assert_eq!(
            switch_file_obstacle(&folder.join("fresh").join(SWITCH_FILE)),
            None
        );
    }

    #[test]
    fn no_config_folder_means_on_and_names_why_the_switch_cannot_be_set() {
        let reading = read_skill_auto_install(None);
        assert_eq!(reading.switch, SkillAutoInstall::On);
        assert!(!reading.is_file_present);
        assert!(reading.problem.is_none());
        assert_eq!(reading.unavailable(), Some(NO_SWITCH_FOLDER));
        assert_eq!(reading.describe(), format!("on; {NO_SWITCH_FOLDER}"));
        let folder = ScratchDir::new("switch-described");
        let file = folder.join(SWITCH_FILE);
        std::fs::write(&file, "off\n").expect("write");
        let reading = read_skill_auto_install(Some(&file));
        assert_eq!(reading.unavailable(), None);
        assert_eq!(reading.describe(), format!("off [{}]", file.display()));
    }

    #[test]
    fn the_switch_step_puts_the_move_away_step_first() {
        let folder = ScratchDir::new("switch-step");
        let file = folder.join(SWITCH_FILE);
        assert_eq!(
            read_skill_auto_install(Some(&file)).switch_step(SkillAutoInstall::Off),
            "run ownserp skill auto-install off"
        );
        std::fs::create_dir(&file).expect("folder");
        let reading = read_skill_auto_install(Some(&file));
        let obstacle = switch_file_obstacle(&file).expect("obstacle");
        for switch in [SkillAutoInstall::On, SkillAutoInstall::Off] {
            assert_eq!(
                reading.switch_step(switch),
                format!(
                    "{obstacle}, then run ownserp skill auto-install {}",
                    switch.as_str()
                )
            );
        }
        let problem = reading.problem.expect("problem");
        assert!(problem.starts_with(&obstacle), "{problem}");
        let config = folder.join("config");
        std::fs::write(&config, "a file").expect("file");
        let under_file = read_skill_auto_install(Some(&config.join(SWITCH_FILE)));
        assert!(
            under_file
                .switch_step(SkillAutoInstall::Off)
                .starts_with(&format!(
                    "{} is a file where the config folder belongs",
                    config.display()
                )),
            "{under_file:?}"
        );
    }

    #[test]
    fn the_switch_file_sits_in_the_config_folder() {
        let config = std::env::temp_dir().join("ownserp-config-home");
        let variables = BTreeMap::from([("XDG_CONFIG_HOME", config.display().to_string())]);
        assert_eq!(
            switch_file_from(&|name: &str| variables.get(name).cloned()),
            Some(config.join("ownserp").join(SWITCH_FILE))
        );
        assert_eq!(switch_file_from(&|_: &str| None), None);
    }
}
