use std::path::Path;

#[cfg(not(target_os = "linux"))]
const PS: &str = "/bin/ps";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OldBuild {
    pub(crate) pid: u32,
    pub(crate) arguments: String,
}

pub(crate) fn running(binary: &Path) -> Vec<OldBuild> {
    #[cfg(target_os = "linux")]
    {
        from_proc(Path::new("/proc"), binary, std::process::id())
    }
    #[cfg(not(target_os = "linux"))]
    {
        from_ps(binary)
    }
}

pub(crate) fn warning(old_builds: &[OldBuild], binary: &Path) -> Option<String> {
    if old_builds.is_empty() {
        return None;
    }
    let listed = old_builds
        .iter()
        .map(|process| {
            format!(
                "{} ({})",
                process.pid,
                ownserp_core::sanitize(&process.arguments)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let (subject, pronoun) = if old_builds.len() == 1 {
        (
            "1 ownserp process still runs the build this install replaced".to_owned(),
            "it",
        )
    } else {
        (
            format!(
                "{} ownserp processes still run the build this install replaced",
                old_builds.len()
            ),
            "each one",
        )
    };
    let other_way = if is_local_install(binary) {
        ", or run scripts/install.sh in the ownserp checkout, which stops old ownserp servers"
    } else {
        ", or stop the processes listed here"
    };
    Some(format!(
        "{subject}: {listed}; restart the client session that started {pronoun}, because an older process cannot read the ledger rows this build writes{other_way}"
    ))
}

// scripts/install.sh installs into ~/.local/bin; npm, Homebrew, and Docker use other folders.
fn is_local_install(binary: &Path) -> bool {
    binary
        .parent()
        .is_some_and(|folder| folder.ends_with(".local/bin"))
}

#[cfg(target_os = "linux")]
fn from_proc(root: &Path, binary: &Path, own_pid: u32) -> Vec<OldBuild> {
    let replaced = format!("{} (deleted)", binary.display());
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut old_builds: Vec<OldBuild> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            if pid == own_pid {
                return None;
            }
            let target = std::fs::read_link(entry.path().join("exe")).ok()?;
            if target.as_os_str() != replaced.as_str() {
                return None;
            }
            let raw = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
            let arguments = raw
                .split(|byte| *byte == 0)
                .filter(|part| !part.is_empty())
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ");
            Some(OldBuild { pid, arguments })
        })
        .collect();
    old_builds.sort_by_key(|process| process.pid);
    old_builds
}

#[cfg(not(target_os = "linux"))]
fn from_ps(binary: &Path) -> Vec<OldBuild> {
    let Ok(modified) = std::fs::metadata(binary).and_then(|meta| meta.modified()) else {
        return Vec::new();
    };
    let Ok(installed_ago) = modified.elapsed() else {
        return Vec::new();
    };
    let Ok(output) = std::process::Command::new(PS)
        .args(["-axo", "pid=,etime=,comm="])
        .output()
    else {
        return Vec::new();
    };
    let own_pid = std::process::id();
    let wanted = binary.display().to_string();
    let mut old_builds: Vec<OldBuild> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| ps_line(line))
        .filter(|(pid, elapsed, command)| {
            *pid != own_pid && *command == wanted && *elapsed > installed_ago.as_secs()
        })
        .map(|(pid, _, _)| OldBuild {
            pid,
            arguments: arguments_of(pid),
        })
        .collect();
    old_builds.sort_by_key(|process| process.pid);
    old_builds
}

#[cfg(not(target_os = "linux"))]
fn arguments_of(pid: u32) -> String {
    std::process::Command::new(PS)
        .args(["-o", "args=", "-p", &pid.to_string()])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

#[cfg(any(not(target_os = "linux"), test))]
fn ps_line(line: &str) -> Option<(u32, u64, String)> {
    let mut parts = line.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let elapsed = elapsed_secs(parts.next()?)?;
    let command = parts.collect::<Vec<_>>().join(" ");
    (!command.is_empty()).then_some((pid, elapsed, command))
}

#[cfg(any(not(target_os = "linux"), test))]
fn elapsed_secs(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let fields = clock
        .split(':')
        .map(|field| field.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let (hours, minutes, seconds) = match fields.as_slice() {
        [minutes, seconds] => (0, *minutes, *seconds),
        [hours, minutes, seconds] => (*hours, *minutes, *seconds),
        _ => return None,
    };
    Some(days * 86_400 + hours * 3_600 + minutes * 60 + seconds)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{OldBuild, elapsed_secs, ps_line, warning};

    #[test]
    fn ps_elapsed_times_read_in_every_form() {
        assert_eq!(elapsed_secs("05:07"), Some(307));
        assert_eq!(elapsed_secs("01:00:00"), Some(3_600));
        assert_eq!(elapsed_secs("2-03:04:05"), Some(183_845));
        assert_eq!(elapsed_secs("soon"), None);
        assert_eq!(elapsed_secs("1:2:3:4"), None);
        assert_eq!(
            ps_line("  4242  01:00:00 /usr/local/bin/ownserp"),
            Some((4242, 3_600, "/usr/local/bin/ownserp".to_owned()))
        );
        assert_eq!(ps_line("4242 01:00:00"), None);
    }

    #[test]
    fn the_warning_names_each_old_process_and_a_fix_the_reader_has() {
        let local = Path::new("/home/sam/.local/bin/ownserp");
        let brew = Path::new("/opt/homebrew/bin/ownserp");
        let process = |pid, arguments: &str| OldBuild {
            pid,
            arguments: arguments.to_owned(),
        };
        assert_eq!(warning(&[], local), None);
        let one = warning(&[process(7, "ownserp serve")], local).expect("one old process");
        assert!(
            one.starts_with(
                "1 ownserp process still runs the build this install replaced: 7 (ownserp serve);"
            ),
            "{one}"
        );
        assert!(
            one.contains("restart the client session that started it"),
            "{one}"
        );
        assert!(one.contains("scripts/install.sh"), "{one}");
        let two = warning(
            &[
                process(7, "ownserp serve"),
                process(9, "ownserp serve --http\u{1b}[2J"),
            ],
            brew,
        )
        .expect("two old processes");
        assert!(
            two.starts_with("2 ownserp processes still run the build this install replaced: 7 (ownserp serve), 9 (ownserp serve --http"),
            "{two}"
        );
        assert!(two.contains("each one"), "{two}");
        assert!(!two.contains('\u{1b}'), "{two}");
        assert!(!two.contains("install-local.sh"), "{two}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_process_whose_binary_this_install_replaced_is_old() {
        use std::os::unix::fs::symlink;
        let scratch = crate::scratch::scratch_folder("ownserp", "old-builds");
        let root = scratch.join("proc");
        let binary = std::path::Path::new("/opt/bin/ownserp");
        for (pid, exe, cmdline) in [
            ("101", "/opt/bin/ownserp (deleted)", "ownserp\0serve\0"),
            ("102", "/opt/bin/ownserp", "ownserp\0serve\0"),
            (
                "103",
                "/home/dev/target/debug/ownserp (deleted)",
                "ownserp\0serve\0",
            ),
            (
                "104",
                "/opt/bin/ownserp (deleted)",
                "ownserp\0research\0q\0",
            ),
            ("self", "/opt/bin/ownserp (deleted)", "ownserp\0"),
        ] {
            let folder = root.join(pid);
            std::fs::create_dir_all(&folder).expect("process folder");
            symlink(exe, folder.join("exe")).expect("exe link");
            std::fs::write(folder.join("cmdline"), cmdline).expect("cmdline");
        }
        assert_eq!(
            super::from_proc(&root, binary, 104),
            vec![OldBuild {
                pid: 101,
                arguments: "ownserp serve".to_owned(),
            }],
            "the running build, a build at another path, this process, and a non-numeric entry are not old"
        );
    }
}
