use std::path::{Path, PathBuf};

/// An agent client that reads skills from a skills folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientTool {
    /// Claude Code, which reads `.claude/skills`.
    ClaudeCode,
    /// Codex, which reads `.agents/skills`.
    Codex,
    /// Command Code, which reads `.commandcode/skills`.
    CommandCode,
}

/// Whether a client folder sits under the home folder or under a project root.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientScope {
    /// The folder under the user's home folder.
    User,
    /// The folder under this project root.
    Project(PathBuf),
}

impl ClientTool {
    /// Every client, in the order reports list them.
    pub const ALL: [Self; 3] = [Self::ClaudeCode, Self::Codex, Self::CommandCode];

    /// Name of the client as the command line spells it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::CommandCode => "command-code",
        }
    }

    const fn skills_parent(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".claude",
            Self::Codex => ".agents",
            Self::CommandCode => ".commandcode",
        }
    }

    const fn signs(self) -> &'static [&'static str] {
        match self {
            Self::ClaudeCode => &[".claude"],
            Self::Codex => &[".agents", ".codex"],
            Self::CommandCode => &[".commandcode"],
        }
    }

    /// Skills folder of this client, or `None` for the user scope without an absolute home folder.
    #[must_use]
    pub fn skills_folder(self, scope: &ClientScope, home: Option<&Path>) -> Option<PathBuf> {
        let base = match scope {
            ClientScope::User => home.filter(|home| home.is_absolute())?,
            ClientScope::Project(root) => root.as_path(),
        };
        Some(base.join(self.skills_parent()).join("skills"))
    }

    /// Whether this client has left its folder under the home folder.
    #[must_use]
    pub fn is_present(self, home: &Path) -> bool {
        self.signs().iter().any(|sign| home.join(sign).is_dir())
    }
}

/// The absolute home folder from `HOME`, or `USERPROFILE` on Windows.
pub fn client_home(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn every_client_has_its_own_user_and_project_skills_folder() {
        let home = std::env::temp_dir().join("ownserp-tester");
        let root = PathBuf::from("work").join("app");
        let project = ClientScope::Project(root.clone());
        let expected = [
            (ClientTool::ClaudeCode, "claude-code", ".claude"),
            (ClientTool::Codex, "codex", ".agents"),
            (ClientTool::CommandCode, "command-code", ".commandcode"),
        ];
        assert_eq!(expected.len(), ClientTool::ALL.len());
        for (tool, name, parent) in expected {
            assert_eq!(tool.name(), name);
            assert_eq!(
                tool.skills_folder(&ClientScope::User, Some(&home)),
                Some(home.join(parent).join("skills"))
            );
            assert_eq!(
                tool.skills_folder(&project, None),
                Some(root.join(parent).join("skills"))
            );
            assert_eq!(tool.skills_folder(&ClientScope::User, None), None);
            assert_eq!(
                tool.skills_folder(&ClientScope::User, Some(Path::new("relative"))),
                None
            );
        }
    }

    #[test]
    fn a_client_is_present_when_one_of_its_folders_is() {
        let home = ScratchDir::new("client-present");
        for tool in ClientTool::ALL {
            assert!(!tool.is_present(&home), "{tool:?}");
        }
        std::fs::create_dir(home.join(".codex")).expect("codex");
        assert!(ClientTool::Codex.is_present(&home));
        assert!(!ClientTool::ClaudeCode.is_present(&home));
        std::fs::write(home.join(".commandcode"), "a file").expect("file");
        assert!(!ClientTool::CommandCode.is_present(&home));
    }

    #[test]
    fn the_home_folder_must_be_absolute() {
        let home = std::env::temp_dir().join("ownserp-tester");
        let variables = BTreeMap::from([("HOME", home.display().to_string())]);
        assert_eq!(
            client_home(&|name: &str| variables.get(name).cloned()),
            Some(home)
        );
        let relative = BTreeMap::from([("HOME", "relative".to_owned())]);
        assert_eq!(client_home(&|name: &str| relative.get(name).cloned()), None);
        assert_eq!(client_home(&|_: &str| None), None);
    }
}
