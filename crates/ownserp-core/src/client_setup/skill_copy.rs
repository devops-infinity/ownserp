use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Seek};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::client::{ClientScope, ClientTool};
use crate::file_safety::no_follow;
use crate::fs_read::read_capped;

const MAX_BUILD_RECORD_BYTES: u64 = 256;
const MAX_SKILL_COPY_BYTES: u64 = 1024 * 1024;
const RECORD_DIGEST_PREFIX: &str = "sha256:";
// The skill folder itself, the skills folder, and the client folder, such as .claude.
const CLIENT_FOLDER_DEPTH: usize = 3;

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
        /// Whether the text changed after an ownserp build wrote it.
        is_edited: bool,
    },
    /// The skill file or a folder that holds it is a symbolic link, which ownserp never writes through.
    Link {
        /// The link itself.
        path: PathBuf,
    },
}

impl SkillCopy {
    /// One word for the state, as reports and JSON documents name it.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Current => "current",
            Self::Differs {
                newer_build: Some(_),
                ..
            } => "newer",
            Self::Differs {
                is_edited: true, ..
            } => "edited",
            Self::Differs { .. } => "differs",
            Self::Link { .. } => "link",
        }
    }

    /// What the state means, in words a report can show.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Missing => "not installed".to_owned(),
            Self::Current => "current".to_owned(),
            Self::Differs {
                newer_build: Some(build),
                ..
            } => format!("written by the newer build {build}"),
            Self::Differs {
                is_edited: true, ..
            } => "changed by hand after ownserp wrote it".to_owned(),
            Self::Differs { .. } => "differs from this build".to_owned(),
            Self::Link { path }
                if path.file_name() == Some(std::ffi::OsStr::new(SKILL_FILE_NAME)) =>
            {
                "a symbolic link, which ownserp leaves alone".to_owned()
            }
            Self::Link { path } => format!(
                "behind the symbolic link {}, which ownserp leaves alone",
                path.display()
            ),
        }
    }
}

/// Text of the build record for `content`, written by this build.
#[must_use]
pub fn skill_build_record(content: &[u8]) -> String {
    record_text(crate::VERSION, content)
}

fn record_text(build: &str, content: &[u8]) -> String {
    format!("{build}\n{RECORD_DIGEST_PREFIX}{}\n", digest_of(content))
}

fn digest_of(content: &[u8]) -> String {
    hex::encode(Sha256::digest(content))
}

fn differs_from_record(record_folder: Option<&Path>, content: Option<&[u8]>) -> bool {
    let Some(folder) = record_folder else {
        return false;
    };
    let record = match open_no_follow(&folder.join(SKILL_BUILD_RECORD)) {
        Ok(file) => read_capped(file, MAX_BUILD_RECORD_BYTES),
        Err(error) if error.kind() == ErrorKind::NotFound => return false,
        Err(error) => Err(error),
    };
    let recorded = record
        .ok()
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix(RECORD_DIGEST_PREFIX))
                .map(str::to_owned)
        });
    recorded.is_none() || recorded != content.map(digest_of)
}

fn first_link(skill_folder: &Path, depth: usize) -> std::io::Result<Option<PathBuf>> {
    for folder in skill_folder.ancestors().take(depth) {
        match std::fs::symlink_metadata(folder) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Ok(Some(folder.to_path_buf()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// The build named in the skills folder's record, when that record describes `content`.
#[must_use]
pub fn recorded_skill_build(skills_folder: &Path, content: &[u8]) -> Option<String> {
    let file = open_no_follow(&skills_folder.join(SKILL_BUILD_RECORD)).ok()?;
    let record = read_capped(file, MAX_BUILD_RECORD_BYTES).ok()??;
    let record = String::from_utf8(record).ok()?;
    record
        .lines()
        .next()
        .filter(|build| record == record_text(build, content))
        .map(str::to_owned)
}

fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    options.open(path)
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

/// Compares the skill file in `skill_folder` with `document`, taking the build that wrote it from the record in `record_folder`.
pub fn inspect_skill_copy(
    skill_folder: &Path,
    record_folder: Option<&Path>,
    document: &str,
) -> std::io::Result<SkillCopy> {
    let depth = record_folder.map_or(1, |_| CLIENT_FOLDER_DEPTH);
    if let Some(path) = first_link(skill_folder, depth)? {
        return Ok(SkillCopy::Link { path });
    }
    let file = skill_folder.join(SKILL_FILE_NAME);
    match std::fs::symlink_metadata(&file) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Ok(SkillCopy::Link { path: file });
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "it is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(SkillCopy::Missing),
        Err(error) => return Err(error),
    }
    let mut handle = open_no_follow(&file)?;
    let cap = u64::try_from(document.len())
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let present = match read_capped(&mut handle, cap)? {
        Some(present) if present == document.as_bytes() => return Ok(SkillCopy::Current),
        Some(present) => Some(present),
        // A longer copy differs, but a newer build's copy still needs its digest checked.
        None => {
            handle.rewind()?;
            read_capped(&mut handle, MAX_SKILL_COPY_BYTES)?
        }
    };
    Ok(SkillCopy::Differs {
        is_edited: differs_from_record(record_folder, present.as_deref()),
        newer_build: present.and_then(|present| newer_build_of(record_folder, &present)),
    })
}

fn newer_build_of(record_folder: Option<&Path>, content: &[u8]) -> Option<String> {
    record_folder
        .and_then(|folder| recorded_skill_build(folder, content))
        .filter(|build| is_newer_build(build))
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
    use crate::skill::{SKILL_NAME, skill_markdown};

    fn seed(skills_folder: &Path, content: &str, record: Option<String>) {
        let folder = skills_folder.join(SKILL_NAME);
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join(SKILL_FILE_NAME), content).expect("skill");
        if let Some(record) = record {
            std::fs::write(skills_folder.join(SKILL_BUILD_RECORD), record).expect("record");
        }
    }

    fn inspect(skills_folder: &Path) -> std::io::Result<SkillCopy> {
        inspect_skill_copy(
            &skills_folder.join(SKILL_NAME),
            Some(skills_folder),
            skill_markdown(),
        )
    }

    fn position(copy: &SkillCopy) -> usize {
        match copy {
            SkillCopy::Missing => 0,
            SkillCopy::Current => 1,
            SkillCopy::Differs {
                newer_build: None,
                is_edited: false,
            } => 2,
            SkillCopy::Differs {
                newer_build: None,
                is_edited: true,
            } => 3,
            SkillCopy::Differs {
                newer_build: Some(_),
                ..
            } => 4,
            SkillCopy::Link { .. } => 5,
        }
    }

    fn every_state() -> Vec<SkillCopy> {
        let states = vec![
            SkillCopy::Missing,
            SkillCopy::Current,
            SkillCopy::Differs {
                newer_build: None,
                is_edited: false,
            },
            SkillCopy::Differs {
                newer_build: None,
                is_edited: true,
            },
            SkillCopy::Differs {
                newer_build: Some("9999.0.0".to_owned()),
                is_edited: false,
            },
            SkillCopy::Link {
                path: PathBuf::from("skills"),
            },
        ];
        let positions: Vec<usize> = states.iter().map(position).collect();
        assert_eq!(positions, (0..states.len()).collect::<Vec<usize>>());
        states
    }

    #[test]
    fn every_copy_state_has_its_own_word_and_description() {
        let states = every_state();
        let words: std::collections::BTreeSet<&str> =
            states.iter().map(SkillCopy::as_str).collect();
        assert_eq!(words.len(), states.len(), "{words:?}");
        let descriptions: std::collections::BTreeSet<String> =
            states.iter().map(SkillCopy::describe).collect();
        assert_eq!(descriptions.len(), states.len(), "{descriptions:?}");
        assert!(
            SkillCopy::Differs {
                newer_build: Some("9999.0.0".to_owned()),
                is_edited: false,
            }
            .describe()
            .contains("9999.0.0")
        );
        for path in ["skills", SKILL_FILE_NAME] {
            let path = PathBuf::from(path);
            assert!(
                SkillCopy::Link { path }
                    .describe()
                    .contains("symbolic link")
            );
        }
    }

    #[test]
    fn a_copy_that_differs_from_its_record_was_edited_and_one_that_matches_was_not() {
        let edited = |label: &str, text: &str, record: Option<String>| {
            let skills = ScratchDir::new(label);
            seed(&skills, text, record);
            inspect(&skills).expect("inspected")
        };
        let written = || Some(record_text("1.0.0", b"# written\n"));
        for (label, text, record, is_edited) in [
            ("skill-copy-old", "# written\n", written(), false),
            ("skill-copy-edited", "# mine\n", written(), true),
            ("skill-copy-unrecorded", "# mine\n", None, false),
            (
                "skill-copy-bad-record",
                "# mine\n",
                Some("1.0.0\n".to_owned()),
                true,
            ),
        ] {
            assert_eq!(
                edited(label, text, record),
                SkillCopy::Differs {
                    newer_build: None,
                    is_edited,
                },
                "{label}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_any_folder_of_the_client_is_reported_and_one_above_it_is_not() {
        let base = ScratchDir::new("skill-copy-folder-links");
        let real = base.join("real");
        seed(&real.join("skills"), "# theirs\n", None);
        let inspect_in = |client: &Path| inspect(&client.join("skills")).expect("inspected");
        let linked_client = base.join("home").join(".claude");
        std::fs::create_dir_all(base.join("home")).expect("home");
        std::os::unix::fs::symlink(&real, &linked_client).expect("client link");
        assert_eq!(
            inspect_in(&linked_client),
            SkillCopy::Link {
                path: linked_client.clone()
            }
        );
        let client = base.join("home").join(".agents");
        std::fs::create_dir_all(&client).expect("client");
        std::os::unix::fs::symlink(real.join("skills"), client.join("skills"))
            .expect("skills link");
        assert_eq!(
            inspect_in(&client),
            SkillCopy::Link {
                path: client.join("skills")
            }
        );
        let client = base.join("home").join(".commandcode");
        std::fs::create_dir_all(client.join("skills")).expect("skills");
        let folder = client.join("skills").join(SKILL_NAME);
        std::os::unix::fs::symlink(real.join("skills").join(SKILL_NAME), &folder)
            .expect("skill link");
        assert_eq!(inspect_in(&client), SkillCopy::Link { path: folder });
        let linked_home = base.join("linked-home");
        std::os::unix::fs::symlink(base.join("plain"), &linked_home).expect("home link");
        std::fs::create_dir_all(base.join("plain").join(".claude")).expect("plain home");
        assert_eq!(
            inspect_in(&linked_home.join(".claude")),
            SkillCopy::Missing,
            "a linked home folder is the user's own arrangement"
        );
    }

    #[test]
    fn a_folder_in_place_of_the_skill_file_is_an_error() {
        let skills = ScratchDir::new("skill-copy-folder");
        std::fs::create_dir_all(skills.join(SKILL_NAME).join(SKILL_FILE_NAME)).expect("folder");
        let error = inspect(&skills).expect_err("not a file");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("not a regular file"), "{error}");
    }

    #[test]
    fn a_newer_build_is_read_only_from_the_record_folder_given() {
        let skills = ScratchDir::new("skill-copy-no-record");
        seed(
            &skills,
            "# newer\n",
            Some(record_text("9999.0.0", b"# newer\n")),
        );
        assert_eq!(
            inspect_skill_copy(&skills.join(SKILL_NAME), None, skill_markdown())
                .expect("no record"),
            SkillCopy::Differs {
                newer_build: None,
                is_edited: false,
            }
        );
        assert_eq!(
            inspect_skill_copy(&skills.join(SKILL_NAME), None, "# newer\n").expect("same text"),
            SkillCopy::Current
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_skill_file_is_a_link_with_any_target() {
        let skills = ScratchDir::new("skill-copy-link");
        let folder = skills.join(SKILL_NAME);
        std::fs::create_dir_all(&folder).expect("folder");
        let current = skills.join("current.md");
        std::fs::write(&current, skill_markdown()).expect("current");
        let file = folder.join(SKILL_FILE_NAME);
        std::os::unix::fs::symlink(&current, &file).expect("link");
        assert_eq!(
            inspect(&skills).expect("current link"),
            SkillCopy::Link { path: file.clone() }
        );
        std::fs::remove_file(&file).expect("unlink");
        std::os::unix::fs::symlink(skills.join("absent.md"), &file).expect("dangling");
        assert_eq!(
            inspect(&skills).expect("dangling link"),
            SkillCopy::Link { path: file.clone() }
        );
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
        assert_eq!(inspect(&skills).expect("missing"), SkillCopy::Missing);
        seed(&skills, skill_markdown(), None);
        assert_eq!(inspect(&skills).expect("current"), SkillCopy::Current);
        seed(&skills, "# edited\n", None);
        assert_eq!(
            inspect(&skills).expect("differs"),
            SkillCopy::Differs {
                newer_build: None,
                is_edited: false,
            }
        );
        seed(
            &skills,
            "# older\n",
            Some(record_text("0.0.1", b"# older\n")),
        );
        assert_eq!(
            inspect(&skills).expect("older"),
            SkillCopy::Differs {
                newer_build: None,
                is_edited: false,
            }
        );
        seed(
            &skills,
            "# newer\n",
            Some(record_text("9999.0.0", b"# newer\n")),
        );
        assert_eq!(
            inspect(&skills).expect("newer"),
            SkillCopy::Differs {
                newer_build: Some("9999.0.0".to_owned()),
                is_edited: false,
            }
        );
        std::fs::write(
            skills.join(SKILL_NAME).join(SKILL_FILE_NAME),
            "# hand edit\n",
        )
        .expect("edit");
        assert_eq!(
            inspect(&skills).expect("edited after"),
            SkillCopy::Differs {
                newer_build: None,
                is_edited: true,
            }
        );
    }

    #[test]
    fn a_skill_copy_longer_than_the_built_in_skill_differs_and_keeps_its_newer_build() {
        let skills = ScratchDir::new("skill-copy-longer");
        let longer = format!("{}\n# a section from a newer build\n", skill_markdown());
        seed(
            &skills,
            &longer,
            Some(record_text("9999.0.0", longer.as_bytes())),
        );
        assert_eq!(
            inspect(&skills).expect("longer"),
            SkillCopy::Differs {
                newer_build: Some("9999.0.0".to_owned()),
                is_edited: false,
            }
        );
    }

    #[test]
    fn a_skill_copy_over_the_read_cap_is_kept_as_an_edited_one() {
        let skills = ScratchDir::new("skill-copy-over-cap");
        let huge = "x".repeat(usize::try_from(MAX_SKILL_COPY_BYTES).expect("cap") + 1);
        seed(
            &skills,
            &huge,
            Some(record_text("9999.0.0", huge.as_bytes())),
        );
        assert_eq!(
            inspect(&skills).expect("over the cap"),
            SkillCopy::Differs {
                newer_build: None,
                is_edited: true,
            }
        );
    }

    #[test]
    fn a_build_record_over_its_cap_is_no_record() {
        let skills = ScratchDir::new("skill-record-over-cap");
        let padded = format!(
            "{}{}",
            record_text("9999.0.0", b"text"),
            "\n".repeat(usize::try_from(MAX_BUILD_RECORD_BYTES).expect("cap"))
        );
        std::fs::write(skills.join(SKILL_BUILD_RECORD), padded).expect("record");
        assert_eq!(recorded_skill_build(&skills, b"text"), None);
        std::fs::write(
            skills.join(SKILL_BUILD_RECORD),
            record_text("9999.0.0", b"text"),
        )
        .expect("record");
        assert_eq!(
            recorded_skill_build(&skills, b"text"),
            Some("9999.0.0".to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_build_record_is_no_record() {
        let skills = ScratchDir::new("skill-record-link");
        let target = skills.join("elsewhere");
        std::fs::write(&target, record_text("9999.0.0", b"text")).expect("target");
        std::os::unix::fs::symlink(&target, skills.join(SKILL_BUILD_RECORD)).expect("link");
        assert_eq!(recorded_skill_build(&skills, b"text"), None);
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
