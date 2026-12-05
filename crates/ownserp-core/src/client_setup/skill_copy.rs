use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::client::{ClientScope, ClientTool};
use crate::skill::{SKILL_NAME, skill_markdown};

/// File in a skills folder that names the ownserp build that wrote the skill there.
pub const SKILL_BUILD_RECORD: &str = ".ownserp-skill-build";
/// File name of the skill inside its folder.
pub const SKILL_FILE_NAME: &str = "SKILL.md";

/// State of the skill copy in one skills folder, compared with the skill built into this binary.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkillCopy {
    /// No copy is installed.
    Missing,
    /// The copy matches the built-in skill.
    Current,
    /// The copy differs from the built-in skill.
    Differs {
        /// The release that wrote the copy, when that release is newer than this build.
        newer_build: Option<String>,
    },
}

/// Text of the build record for `content`, written by this build.
#[must_use]
pub fn skill_build_record(content: &[u8]) -> String {
    record_text(crate::VERSION, content)
}

fn record_text(build: &str, content: &[u8]) -> String {
    format!("{build}\nsha256:{}\n", hex::encode(Sha256::digest(content)))
}

/// The build named in the skills folder's record, when that record describes `content`.
#[must_use]
pub fn recorded_skill_build(skills_folder: &Path, content: &[u8]) -> Option<String> {
    let record = std::fs::read(skills_folder.join(SKILL_BUILD_RECORD)).ok()?;
    let record = String::from_utf8(record).ok()?;
    record
        .lines()
        .next()
        .filter(|build| record == record_text(build, content))
        .map(str::to_owned)
}

fn release_numbers(build: &str) -> Option<Vec<u64>> {
    build
        .split(['-', '+'])
        .next()?
        .split('.')
        .map(|number| number.parse().ok())
        .collect()
}

/// Whether `build` is a release above this build.
#[must_use]
pub fn is_newer_build(build: &str) -> bool {
    matches!(
        (release_numbers(build), release_numbers(crate::VERSION)),
        (Some(theirs), Some(ours)) if theirs > ours
    )
}

/// Compares the skill copy in a skills folder with the built-in skill.
pub fn inspect_skill_copy(skills_folder: &Path) -> std::io::Result<SkillCopy> {
    let file = skills_folder.join(SKILL_NAME).join(SKILL_FILE_NAME);
    let present = match std::fs::read(&file) {
        Ok(present) => present,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(SkillCopy::Missing),
        Err(error) => return Err(error),
    };
    if present == skill_markdown().as_bytes() {
        return Ok(SkillCopy::Current);
    }
    Ok(SkillCopy::Differs {
        newer_build: recorded_skill_build(skills_folder, &present)
            .filter(|build| is_newer_build(build)),
    })
}

/// The user skills folder of every client whose folder is under `home`.
#[must_use]
pub fn auto_install_folders(home: &Path) -> Vec<(ClientTool, PathBuf)> {
    ClientTool::ALL
        .into_iter()
        .filter(|tool| tool.is_present(home))
        .filter_map(|tool| {
            tool.skills_folder(&ClientScope::User, Some(home))
                .map(|folder| (tool, folder))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    fn seed(skills_folder: &Path, content: &str, record: Option<String>) {
        let folder = skills_folder.join(SKILL_NAME);
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join(SKILL_FILE_NAME), content).expect("skill");
        if let Some(record) = record {
            std::fs::write(skills_folder.join(SKILL_BUILD_RECORD), record).expect("record");
        }
    }

    #[test]
    fn only_a_higher_release_counts_as_a_newer_build() {
        assert!(is_newer_build("9999.0.0"));
        assert!(is_newer_build("9999.0.0-rc.1"));
        for build in [crate::VERSION, "0.0.1", "", "next", "1.x"] {
            assert!(!is_newer_build(build), "{build}");
        }
    }

    #[test]
    fn the_record_names_this_build_and_the_digest_of_the_text() {
        let record = skill_build_record(b"text");
        assert!(record.starts_with(&format!("{}\nsha256:", crate::VERSION)));
        let skills = ScratchDir::new("skill-record");
        std::fs::write(skills.join(SKILL_BUILD_RECORD), &record).expect("record");
        assert_eq!(
            recorded_skill_build(&skills, b"text"),
            Some(crate::VERSION.to_owned())
        );
        assert_eq!(recorded_skill_build(&skills, b"edited"), None);
    }

    #[test]
    fn each_copy_state_is_told_apart() {
        let skills = ScratchDir::new("skill-copy-states");
        assert_eq!(
            inspect_skill_copy(&skills).expect("missing"),
            SkillCopy::Missing
        );
        seed(&skills, skill_markdown(), None);
        assert_eq!(
            inspect_skill_copy(&skills).expect("current"),
            SkillCopy::Current
        );
        seed(&skills, "# edited\n", None);
        assert_eq!(
            inspect_skill_copy(&skills).expect("differs"),
            SkillCopy::Differs { newer_build: None }
        );
        seed(
            &skills,
            "# older\n",
            Some(record_text("0.0.1", b"# older\n")),
        );
        assert_eq!(
            inspect_skill_copy(&skills).expect("older"),
            SkillCopy::Differs { newer_build: None }
        );
        seed(
            &skills,
            "# newer\n",
            Some(record_text("9999.0.0", b"# newer\n")),
        );
        assert_eq!(
            inspect_skill_copy(&skills).expect("newer"),
            SkillCopy::Differs {
                newer_build: Some("9999.0.0".to_owned())
            }
        );
        std::fs::write(
            skills.join(SKILL_NAME).join(SKILL_FILE_NAME),
            "# hand edit\n",
        )
        .expect("edit");
        assert_eq!(
            inspect_skill_copy(&skills).expect("edited after"),
            SkillCopy::Differs { newer_build: None }
        );
    }

    #[test]
    fn auto_install_follows_the_client_folders_present() {
        let home = ScratchDir::new("skill-auto-folders");
        assert!(auto_install_folders(&home).is_empty());
        std::fs::create_dir(home.join(".claude")).expect("claude");
        std::fs::create_dir(home.join(".codex")).expect("codex");
        assert_eq!(
            auto_install_folders(&home),
            [
                (ClientTool::ClaudeCode, home.join(".claude").join("skills")),
                (ClientTool::Codex, home.join(".agents").join("skills")),
            ]
        );
        std::fs::create_dir(home.join(".commandcode")).expect("command code");
        assert_eq!(auto_install_folders(&home).len(), 3);
    }
}
