use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use ownserp_core::{ClientScope, is_temporary_of, remove_stale_files, temporary_name};

use crate::exit::CommandExit;

pub(crate) const OWNER_ONLY: u32 = 0o600;
pub(crate) const WORLD_READABLE: u32 = 0o644;

const STALE_AFTER: Duration = Duration::from_secs(60);

pub(crate) fn create_private_folder(folder: &Path) -> anyhow::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(folder)
        .with_context(|| format!("creating {}", folder.display()))
}

pub(crate) fn refuse_link_out_of_project(scope: &ClientScope, file: &Path) -> anyhow::Result<()> {
    let ClientScope::Project(root) = scope else {
        return Ok(());
    };
    let Ok(inside) = file.strip_prefix(root) else {
        return Ok(());
    };
    let mut path = root.clone();
    for part in inside.components() {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(found) if found.file_type().is_symlink() => {
                return Err(CommandExit::usage(format!(
                    "{} is a symbolic link, so the write could land outside {}; replace the link with a regular file or folder",
                    path.display(),
                    root.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("inspecting {}", path.display()));
            }
        }
    }
    Ok(())
}

pub(crate) fn write_atomically(file: &Path, bytes: &[u8], mode: u32) -> anyhow::Result<()> {
    let folder = match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let base = file
        .file_name()
        .with_context(|| format!("{} does not name a file", file.display()))?
        .to_string_lossy();
    remove_stale_temporaries(folder, &base, SystemTime::now());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temporary = folder.join(temporary_name(&base, stamp));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    #[cfg(not(unix))]
    let _ = mode;
    let written = options
        .open(&temporary)
        .and_then(|mut handle| {
            handle.write_all(bytes)?;
            handle.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, file));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(anyhow::Error::from(error).context(format!("writing {}", file.display())));
    }
    sync_folder(folder).with_context(|| format!("syncing {} after the write", folder.display()))
}

#[cfg(unix)]
fn sync_folder(folder: &Path) -> std::io::Result<()> {
    match std::fs::File::open(folder).and_then(|handle| handle.sync_all()) {
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

#[cfg(not(unix))]
fn sync_folder(_folder: &Path) -> std::io::Result<()> {
    Ok(())
}

fn remove_stale_temporaries(folder: &Path, base: &str, now: SystemTime) {
    remove_stale_files(folder, now, STALE_AFTER, |name| is_temporary_of(name, base));
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::path::Path;

    pub(crate) fn leftover_temporaries(folder: &Path) -> usize {
        std::fs::read_dir(folder)
            .expect("folder")
            .filter(|entry| {
                entry
                    .as_ref()
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::leftover_temporaries;
    use super::*;
    use crate::scratch::scratch_folder;

    #[test]
    fn the_output_file_is_written_whole() {
        let base = scratch_folder("atomic", "write");
        let file = base.join("ownserp.cdx.json");
        write_atomically(&file, b"{}\n", WORLD_READABLE).expect("write");
        assert_eq!(std::fs::read(&file).expect("read"), b"{}\n");
        assert_eq!(leftover_temporaries(&base), 0);
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn an_existing_file_is_replaced_whole() {
        let base = scratch_folder("atomic", "replace");
        let file = base.join("SKILL.md");
        std::fs::write(&file, "old content that is longer\n").expect("seed");
        write_atomically(&file, b"new\n", OWNER_ONLY).expect("write");
        assert_eq!(std::fs::read(&file).expect("read"), b"new\n");
        assert_eq!(leftover_temporaries(&base), 0);
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_project_path_through_a_symbolic_link_is_refused() {
        let base = scratch_folder("atomic", "project-link");
        let outside = base.join("outside");
        let root = base.join("project");
        std::fs::create_dir_all(outside.join(".cursor")).expect("outside");
        std::fs::create_dir_all(&root).expect("project");
        let project = ClientScope::Project(root.clone());
        let mcp_json = root.join(".mcp.json");
        refuse_link_out_of_project(&project, &mcp_json).expect("a missing file is accepted");
        std::os::unix::fs::symlink(outside.join("user.json"), &mcp_json).expect("file link");
        let cursor = root.join(".cursor").join("mcp.json");
        std::os::unix::fs::symlink(outside.join(".cursor"), root.join(".cursor"))
            .expect("folder link");
        for linked in [&mcp_json, &cursor] {
            let error = refuse_link_out_of_project(&project, linked).expect_err("link");
            let code = error.downcast_ref::<CommandExit>().map(|exit| exit.code);
            assert_eq!(code, Some(crate::exit::USAGE));
            assert!(error.to_string().contains("symbolic link"), "{error}");
        }
        refuse_link_out_of_project(&ClientScope::User, &mcp_json).expect("user scope follows");
        let codex = root.join(".codex").join("config.toml");
        std::fs::create_dir_all(root.join(".codex")).expect("codex folder");
        std::fs::write(&codex, "").expect("codex file");
        refuse_link_out_of_project(&project, &codex).expect("regular files are accepted");
        assert!(!outside.join("user.json").exists());
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_folder_and_its_missing_parents_are_closed_to_others() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("atomic", "private-folder");
        let parent = base.join("client");
        let folder = parent.join("skills");
        create_private_folder(&folder).expect("create");
        for created in [&parent, &folder] {
            let mode = std::fs::metadata(created)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(
                mode & 0o777,
                0o700,
                "{} is open to others",
                created.display()
            );
        }
        create_private_folder(&folder).expect("an existing folder is accepted");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn an_owner_only_file_is_closed_to_others() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("atomic", "mode");
        let file = base.join("SKILL.md");
        write_atomically(&file, b"text\n", OWNER_ONLY).expect("write");
        let mode = std::fs::metadata(&file).expect("meta").permissions().mode();
        assert_eq!(mode & 0o077, 0, "the new file is open to others");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn stale_temporaries_of_the_same_file_are_swept_and_fresh_ones_kept() {
        let base = scratch_folder("atomic", "sweep");
        let file = base.join("SKILL.md");
        let stale = base.join(".SKILL.md.1.1.tmp");
        let other = base.join(".OTHER.md.1.1.tmp");
        std::fs::write(&stale, "old").expect("stale");
        std::fs::write(&other, "old").expect("other");
        let later = SystemTime::now() + Duration::from_secs(120);
        remove_stale_temporaries(&base, "SKILL.md", SystemTime::now());
        assert!(
            stale.exists(),
            "a fresh temporary may belong to a running write"
        );
        remove_stale_temporaries(&base, "SKILL.md", later);
        assert!(!stale.exists());
        assert!(other.exists(), "another file's temporary is left alone");
        write_atomically(&file, b"text\n", OWNER_ONLY).expect("write");
        assert_eq!(std::fs::read(&file).expect("read"), b"text\n");
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn an_old_file_that_only_resembles_a_temporary_is_never_swept() {
        let base = scratch_folder("atomic", "lookalike");
        let kept = [
            ".SKILL.md.notes.tmp",
            ".SKILL.md.1.tmp",
            ".SKILL.md.1.old.tmp",
            ".SKILL.md.1.1.1.tmp",
            ".SKILL.md..1.tmp",
        ];
        for name in kept {
            std::fs::write(base.join(name), "mine").expect("seed");
        }
        remove_stale_temporaries(
            &base,
            "SKILL.md",
            SystemTime::now() + Duration::from_secs(120),
        );
        for name in kept {
            assert!(base.join(name).exists(), "{name} was swept");
        }
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn a_failed_replace_removes_the_temporary_file() {
        let base = scratch_folder("atomic", "failed");
        let target = base.join("occupied");
        std::fs::create_dir_all(target.join("inner")).expect("occupied folder");
        let error = write_atomically(&target, b"text\n", OWNER_ONLY).expect_err("refused");
        assert!(error.to_string().contains("writing"), "{error}");
        assert_eq!(leftover_temporaries(&base), 0);
        std::fs::remove_dir_all(&base).expect("cleanup");
    }
}
