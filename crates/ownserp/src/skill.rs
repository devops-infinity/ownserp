use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand};
use ownserp_core::{SKILL_NAME, skill_markdown};

use crate::atomic_file::{OWNER_ONLY, write_atomically};
use crate::exit::CommandExit;
use crate::output::{emit, write_output};

const SKILL_FILE_NAME: &str = "SKILL.md";

#[derive(Debug, Args)]
pub(crate) struct SkillArgs {
    #[command(subcommand)]
    pub(crate) command: SkillCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SkillCommand {
    #[command(about = "Print the built-in agent skill file")]
    Show,
    #[command(about = "Write the built-in agent skill file into a skill folder")]
    Install(InstallArgs),
}

#[derive(Debug, Args)]
pub(crate) struct InstallArgs {
    #[arg(
        long,
        value_name = "DIR",
        help = "Folder to write SKILL.md into [default: ~/.claude/skills/ownserp]"
    )]
    pub(crate) dir: Option<PathBuf>,
    #[arg(
        long,
        help = "Replace an existing SKILL.md whose content differs from the built-in file"
    )]
    pub(crate) force: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum InstallOutcome {
    Installed(PathBuf),
    Replaced(PathBuf),
    Unchanged(PathBuf),
}

impl InstallOutcome {
    fn summary(&self) -> String {
        match self {
            Self::Installed(path) => {
                format!("installed the {SKILL_NAME} skill at {}", path.display())
            }
            Self::Replaced(path) => {
                format!("replaced the {SKILL_NAME} skill at {}", path.display())
            }
            Self::Unchanged(path) => format!(
                "the {SKILL_NAME} skill at {} is already current",
                path.display()
            ),
        }
    }
}

pub(crate) fn run(args: SkillArgs) -> anyhow::Result<()> {
    match args.command {
        SkillCommand::Show => write_output(io::stdout().lock(), skill_markdown().as_bytes()),
        SkillCommand::Install(install) => {
            let folder = match install.dir {
                Some(dir) => dir,
                None => default_folder(&environment_value)?,
            };
            let outcome = install_skill(&folder, skill_markdown(), install.force)?;
            emit(&outcome.summary())?;
            Ok(())
        }
    }
}

fn environment_value(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn home_dir(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        env(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    if let Some(home) = absolute("HOME") {
        return Some(home);
    }
    if cfg!(windows) {
        absolute("USERPROFILE")
    } else {
        None
    }
}

fn default_folder(env: &impl Fn(&str) -> Option<String>) -> anyhow::Result<PathBuf> {
    let Some(home) = home_dir(env) else {
        return Err(CommandExit::usage(
            "no absolute home folder to install into; set HOME (or USERPROFILE on Windows), or pass --dir",
        ));
    };
    Ok(home.join(".claude").join("skills").join(SKILL_NAME))
}

fn install_skill(folder: &Path, document: &str, force: bool) -> anyhow::Result<InstallOutcome> {
    let file = folder.join(SKILL_FILE_NAME);
    let existing = match std::fs::symlink_metadata(&file) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(CommandExit::usage(format!(
                "{} is a symbolic link; remove it or pass --dir with another folder",
                file.display()
            )));
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(CommandExit::usage(format!(
                "{} exists and is not a regular file; remove it or pass --dir with another folder",
                file.display()
            )));
        }
        Ok(_) => Some(std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(
                anyhow::Error::from(error).context(format!("inspecting {}", file.display()))
            );
        }
    };
    if let Some(current) = &existing {
        if current.as_slice() == document.as_bytes() {
            return Ok(InstallOutcome::Unchanged(file));
        }
        if !force {
            return Err(CommandExit::usage(format!(
                "{} already exists with different content; pass --force to replace it",
                file.display()
            )));
        }
    }
    create_folder(folder)
        .and_then(|()| write_atomically(&file, document.as_bytes(), OWNER_ONLY))
        .map_err(|error| unwritable_as_usage(error, folder))?;
    Ok(if existing.is_some() {
        InstallOutcome::Replaced(file)
    } else {
        InstallOutcome::Installed(file)
    })
}

fn unwritable_as_usage(error: anyhow::Error, folder: &Path) -> anyhow::Error {
    let denied = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|cause| {
            matches!(
                cause.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            )
        });
    if denied {
        CommandExit::usage(format!(
            "{} cannot be written ({error:#}); pass --dir with a folder you can write",
            folder.display()
        ))
    } else {
        error
    }
}

fn create_folder(folder: &Path) -> anyhow::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(folder)
        .with_context(|| format!("creating {}", folder.display()))
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use std::collections::BTreeMap;

    use super::*;
    use crate::atomic_file::fixtures::leftover_temporaries;
    use crate::exit;
    use crate::scratch::scratch_folder;

    fn usage_code(error: &anyhow::Error) -> Option<u8> {
        error.downcast_ref::<CommandExit>().map(|exit| exit.code)
    }

    #[test]
    fn an_install_creates_the_folder_and_writes_the_file() {
        let base = scratch_folder("skill", "fresh");
        let folder = base.join("skills").join("ownserp");
        let outcome = install_skill(&folder, "# skill\n", false).expect("install");
        let file = folder.join(SKILL_FILE_NAME);
        assert_eq!(outcome, InstallOutcome::Installed(file.clone()));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "# skill\n");
        assert_eq!(leftover_temporaries(&folder), 0);
        assert!(outcome.summary().contains(&file.display().to_string()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&folder)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "the new folder is open to others");
        }
    }

    #[test]
    fn different_content_is_refused_without_force() {
        let base = scratch_folder("skill", "differs");
        let file = base.join(SKILL_FILE_NAME);
        std::fs::write(&file, "# edited by hand\n").expect("seed");
        let error = install_skill(&base, "# skill\n", false).expect_err("refused");
        assert!(error.to_string().contains("--force"), "{error}");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "# edited by hand\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_written_names_the_dir_flag() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("skill", "read-only");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o500)).expect("lock");
        let folder = base.join("skills").join("ownserp");
        let error = install_skill(&folder, "# skill\n", false).expect_err("refused");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("unlock");
        assert!(error.to_string().contains("--dir"), "{error}");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
    }

    #[test]
    fn force_replaces_different_content() {
        let base = scratch_folder("skill", "force");
        let file = base.join(SKILL_FILE_NAME);
        std::fs::write(&file, "# edited by hand\n").expect("seed");
        let outcome = install_skill(&base, "# skill\n", true).expect("replace");
        assert_eq!(outcome, InstallOutcome::Replaced(file.clone()));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "# skill\n");
        assert_eq!(leftover_temporaries(&base), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_at_the_target_is_never_followed() {
        let base = scratch_folder("skill", "link");
        let outside = base.join("outside.md");
        std::fs::write(&outside, "# outside\n").expect("outside");
        let folder = base.join("skill");
        std::fs::create_dir_all(&folder).expect("folder");
        std::os::unix::fs::symlink(&outside, folder.join(SKILL_FILE_NAME)).expect("link");
        let error = install_skill(&folder, "# skill\n", true).expect_err("refused");
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        assert_eq!(
            std::fs::read_to_string(&outside).expect("read"),
            "# outside\n"
        );
    }

    #[test]
    fn the_default_folder_sits_under_the_home_folder() {
        let home = std::env::temp_dir().join("ownserp-home");
        let map = BTreeMap::from([("HOME", home.display().to_string())]);
        let folder = default_folder(&|name: &str| map.get(name).cloned()).expect("folder");
        assert_eq!(folder, home.join(".claude").join("skills").join("ownserp"));
    }

    #[test]
    fn a_relative_or_missing_home_is_refused() {
        let relative = BTreeMap::from([("HOME", "relative/home".to_owned())]);
        let error =
            default_folder(&|name: &str| relative.get(name).cloned()).expect_err("relative");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        let error = default_folder(&|_: &str| None).expect_err("missing");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
    }

    #[test]
    fn the_install_flags_parse() {
        #[derive(Debug, Parser)]
        struct Probe {
            #[command(subcommand)]
            command: SkillCommand,
        }
        let parsed = Probe::try_parse_from(["probe", "install", "--dir", "/tmp/x", "--force"])
            .expect("parse");
        match parsed.command {
            SkillCommand::Install(install) => {
                assert_eq!(install.dir, Some(PathBuf::from("/tmp/x")));
                assert!(install.force);
            }
            SkillCommand::Show => panic!("parsed the wrong command"),
        }
        assert!(matches!(
            Probe::try_parse_from(["probe", "show"])
                .expect("parse")
                .command,
            SkillCommand::Show
        ));
    }
}
