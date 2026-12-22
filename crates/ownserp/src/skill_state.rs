use std::path::{Path, PathBuf};

use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    ClientScope, ClientTool, SKILL_FILE_NAME, SKILL_NAME, SkillAutoInstall,
    SkillAutoInstallReading, SkillCopy, inspect_skill_copy, linked_skill_file,
    read_skill_auto_install, skill_markdown,
};

use crate::ui::{Check, Section, Status};

/// Whether a person asked for the install or `serve` runs it at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallTrigger {
    Command,
    Startup,
}

pub(crate) type CopyState = Result<SkillCopy, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Install,
    Replace,
    Unchanged,
    KeepNewer(String),
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decision {
    pub(crate) verdict: Verdict,
    pub(crate) is_switched_off: bool,
}

impl Decision {
    pub(crate) const fn should_write(&self) -> bool {
        !self.is_switched_off && matches!(self.verdict, Verdict::Install | Verdict::Replace)
    }
}

pub(crate) fn decide(
    switch: SkillAutoInstall,
    copy: &CopyState,
    trigger: InstallTrigger,
) -> Decision {
    let verdict = match (copy, trigger) {
        (Err(error), _) => Verdict::Unreadable(error.clone()),
        (Ok(SkillCopy::Missing), _) => Verdict::Install,
        (Ok(SkillCopy::Current), _) => Verdict::Unchanged,
        (
            Ok(SkillCopy::Differs {
                newer_build: Some(build),
                ..
            }),
            InstallTrigger::Startup,
        ) => Verdict::KeepNewer(build.clone()),
        (Ok(SkillCopy::Differs { .. }), _) => Verdict::Replace,
        (Ok(other), _) => Verdict::Unreadable(other.describe()),
    };
    Decision {
        verdict,
        is_switched_off: switch == SkillAutoInstall::Off,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyScope {
    User,
    Project,
}

#[derive(Debug)]
pub(crate) struct CopyRow {
    pub(crate) tool: ClientTool,
    pub(crate) scope: CopyScope,
    pub(crate) file: PathBuf,
    pub(crate) real_file: Option<PathBuf>,
    pub(crate) state: CopyState,
}

impl CopyRow {
    fn inspect(tool: ClientTool, scope: CopyScope, skills: &Path) -> Self {
        let folder = skills.join(SKILL_NAME);
        Self {
            tool,
            scope,
            file: folder.join(SKILL_FILE_NAME),
            real_file: linked_skill_file(&folder).ok().flatten(),
            state: inspect_skill_copy(&folder, Some(skills), skill_markdown())
                .map_err(|error| error.to_string()),
        }
    }

    const fn trigger(&self) -> InstallTrigger {
        match self.scope {
            CopyScope::User => InstallTrigger::Startup,
            CopyScope::Project => InstallTrigger::Command,
        }
    }

    pub(crate) fn decision(&self, switch: SkillAutoInstall) -> Decision {
        decide(switch, &self.state, self.trigger())
    }

    pub(crate) fn install_command(&self) -> String {
        match self.scope {
            CopyScope::User => format!("ownserp skill install --tool {}", self.tool.name()),
            CopyScope::Project => format!(
                "ownserp skill install --tool {} --scope project",
                self.tool.name()
            ),
        }
    }

    fn state_word(&self) -> &'static str {
        self.state.as_ref().map_or("unreadable", SkillCopy::as_str)
    }

    pub(crate) fn text(&self, decision: &Decision) -> String {
        let state = match &self.state {
            Ok(copy) => copy.describe(),
            Err(error) => format!("cannot be read ({error})"),
        };
        let head = match &self.real_file {
            Some(real) => format!("{state}, through a link to {}", real.display()),
            None => state,
        };
        let command = self.install_command();
        let step = match (&decision.verdict, self.scope) {
            (Verdict::Install | Verdict::Unchanged | Verdict::Unreadable(_), _) => return head,
            (Verdict::Replace, CopyScope::User) => {
                format!("serve replaces it while auto install is on, or run {command}")
            }
            (Verdict::Replace, CopyScope::Project) => {
                format!("run {command} to write this build's copy")
            }
            (Verdict::KeepNewer(_), _) => {
                format!("serve keeps it; run {command} to write this build's copy")
            }
        };
        format!("{head}; {step}")
    }

    fn label(&self) -> String {
        match self.scope {
            CopyScope::User => self.tool.name().to_owned(),
            CopyScope::Project => format!("{} (project)", self.tool.name()),
        }
    }

    fn problem(&self) -> Option<String> {
        self.state.as_ref().err().map(|error| {
            format!(
                "the {} skill copy at {} cannot be read ({error}); move it away, then run {}",
                self.label(),
                self.file.display(),
                self.install_command()
            )
        })
    }

    fn check(&self, switch: SkillAutoInstall) -> Option<Check> {
        let status = match self.decision(switch).verdict {
            Verdict::Install => return None,
            Verdict::Unchanged | Verdict::KeepNewer(_) => Status::Ok,
            Verdict::Replace => Status::Warning,
            Verdict::Unreadable(_) => Status::Failed,
        };
        Some(Check {
            status,
            name: self.label(),
            value: self.text(&self.decision(switch)),
        })
    }

    fn to_json(&self, switch: SkillAutoInstall) -> Value {
        json!({
            "client": self.tool.name(),
            "file": self.file.display().to_string(),
            "realFile": self.real_file.as_ref().map(|file| file.display().to_string()),
            "state": self.state_word(),
            "detail": self.text(&self.decision(switch)),
        })
    }
}

#[derive(Debug)]
pub(crate) struct SkillState {
    switch: SkillAutoInstallReading,
    copies: Option<Vec<CopyRow>>,
    pub(crate) project_copies: Vec<CopyRow>,
}

#[cfg(test)]
pub(crate) fn skill_state(switch_file: Option<&Path>, home: Option<&Path>) -> SkillState {
    skill_state_in(switch_file, home, None)
}

pub(crate) fn skill_state_in(
    switch_file: Option<&Path>,
    home: Option<&Path>,
    project: Option<&Path>,
) -> SkillState {
    let copies = home.map(|home| {
        ClientTool::ALL
            .into_iter()
            .filter_map(|tool| {
                let skills = tool.skills_folder(&ClientScope::User, Some(home))?;
                Some(CopyRow::inspect(tool, CopyScope::User, &skills))
            })
            .collect()
    });
    SkillState {
        switch: read_skill_auto_install(switch_file),
        copies,
        project_copies: project.map_or_else(Vec::new, |project| project_rows(home, project)),
    }
}

fn is_same_folder(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (std::fs::canonicalize(left), std::fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

pub(crate) fn project_rows(home: Option<&Path>, project: &Path) -> Vec<CopyRow> {
    if home.is_some_and(|home| is_same_folder(home, project)) {
        return Vec::new();
    }
    let scope = ClientScope::Project(project.to_path_buf());
    ClientTool::ALL
        .into_iter()
        .filter_map(|tool| {
            let skills = tool.skills_folder(&scope, None)?;
            let row = CopyRow::inspect(tool, CopyScope::Project, &skills);
            (row.state != Ok(SkillCopy::Missing)).then_some(row)
        })
        .collect()
}

impl SkillState {
    fn rows(&self) -> impl Iterator<Item = &CopyRow> {
        self.copies.iter().flatten().chain(&self.project_copies)
    }

    pub(crate) fn problems(&self) -> Vec<String> {
        let mut problems: Vec<String> = self
            .switch
            .problem
            .iter()
            .map(|problem| match &self.switch.file {
                Some(file) => format!(
                    "the skill auto install switch at {} is broken: {problem}",
                    file.display()
                ),
                None => format!("the skill auto install switch is broken: {problem}"),
            })
            .collect();
        problems.extend(self.rows().filter_map(CopyRow::problem));
        problems
    }

    pub(crate) fn section(&self) -> Section {
        let switch = self.switch.switch;
        let mut checks = vec![Check {
            status: if self.switch.problem.is_some() {
                Status::Failed
            } else {
                Status::Ok
            },
            name: "auto install".to_owned(),
            value: self.switch.describe(),
        }];
        checks.extend(self.rows().filter_map(|row| row.check(switch)));
        let missing: Vec<String> = self
            .rows()
            .filter(|row| row.state == Ok(SkillCopy::Missing))
            .map(CopyRow::label)
            .collect();
        let note = if self.copies.is_none() {
            "No copy was checked, because HOME is not an absolute path.".to_owned()
        } else if missing.is_empty() {
            String::new()
        } else {
            format!("No copy here for: {}.", missing.join(", "))
        };
        Section {
            heading: "Agent skill",
            checks,
            note,
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        let switch = self.switch.switch;
        let copies = self.copies.as_ref().map(|copies| {
            copies
                .iter()
                .map(|row| row.to_json(switch))
                .collect::<Vec<Value>>()
        });
        let project_copies: Vec<Value> = self
            .project_copies
            .iter()
            .map(|row| row.to_json(switch))
            .collect();
        json!({
            "autoInstall": switch.as_str(),
            "switchFile": self.switch.file.as_ref().map(|file| file.display().to_string()),
            "switchFilePresent": self.switch.is_file_present,
            "problem": self.switch.problem,
            "copies": copies,
            "projectCopies": project_copies,
        })
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::path::{Path, PathBuf};

    use ownserp_core::{SKILL_BUILD_RECORD, SKILL_FILE_NAME, SKILL_NAME, skill_build_record};

    pub(crate) fn section_text(state: &super::SkillState) -> String {
        crate::output::fixtures::drawn(None, |page| {
            page.report(&crate::ui::Report {
                title: "skill".to_owned(),
                sections: vec![state.section()],
                not_run: Vec::new(),
                not_run_reason: String::new(),
                problems: Vec::new(),
                result: crate::ui::Status::Ok,
            });
        })
    }

    pub(crate) fn newer_copy(skills: &Path) -> PathBuf {
        let file = skills.join(SKILL_NAME).join(SKILL_FILE_NAME);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
        let text = "# a skill from a newer build\n";
        std::fs::write(&file, text).expect("newer");
        let record =
            skill_build_record(text.as_bytes()).replacen(ownserp_core::VERSION, "9999.0.0", 1);
        std::fs::write(skills.join(SKILL_BUILD_RECORD), record).expect("record");
        file
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{newer_copy, section_text};
    use super::*;
    use crate::scratch::scratch_folder;

    #[test]
    fn doctor_rows_report_the_switch_and_each_client_copy() {
        let base = scratch_folder("skill", "doctor-state");
        let home = base.join("home");
        let switch_file = base.join("skill-auto-install");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::write(&switch_file, "off\n").expect("switch");
        let claude = home.join(".claude").join("skills");
        std::fs::create_dir_all(claude.join("ownserp")).expect("claude");
        std::fs::write(
            claude.join("ownserp").join(SKILL_FILE_NAME),
            skill_markdown(),
        )
        .expect("current");
        newer_copy(&home.join(".agents").join("skills"));
        let command_code = home.join(".commandcode").join("skills").join("ownserp");
        std::fs::create_dir_all(&command_code).expect("command code");
        std::fs::write(command_code.join(SKILL_FILE_NAME), "# edited\n").expect("edited");
        let state = skill_state(Some(&switch_file), Some(&home));
        let text = section_text(&state);
        assert!(text.contains("  ok       auto install  off ["), "{text}");
        assert!(
            text.contains("  ok       claude-code   current\n"),
            "{text}"
        );
        assert!(
            text.contains("  ok       codex         written by the newer build 9999.0.0"),
            "{text}"
        );
        assert!(
            text.contains("  warning  command-code  holds text that ownserp has no record of"),
            "{text}"
        );
        assert!(!text.contains("--force"), "{text}");
        let document = state.to_json();
        assert_eq!(document["autoInstall"], "off");
        assert_eq!(document["switchFilePresent"], true);
        let states: Vec<&str> = document["copies"]
            .as_array()
            .expect("copies")
            .iter()
            .filter_map(|row| row["state"].as_str())
            .collect();
        assert_eq!(states, ["current", "newer", "edited"]);
        assert!(state.problems().is_empty(), "{:?}", state.problems());
        std::fs::write(&switch_file, "maybe\n").expect("broken switch");
        let unreadable = home
            .join(".claude")
            .join("skills")
            .join("ownserp")
            .join(SKILL_FILE_NAME);
        std::fs::remove_file(&unreadable).expect("remove");
        std::fs::create_dir_all(&unreadable).expect("folder in place of the file");
        let broken = skill_state(Some(&switch_file), Some(&home)).problems();
        assert_eq!(broken.len(), 2, "{broken:?}");
        assert!(broken[0].contains("switch"), "{broken:?}");
        assert!(
            broken[1].contains("skill install --tool claude-code"),
            "{broken:?}"
        );
        let missing = section_text(&skill_state(None, Some(&base.join("empty-home"))));
        assert!(
            missing.contains("  No copy here for: claude-code, codex, command-code.\n"),
            "{missing}"
        );
        let no_home = section_text(&skill_state(None, None));
        assert!(no_home.contains("No copy was checked"), "{no_home}");
    }

    #[test]
    fn doctor_says_that_serve_replaces_a_copy_changed_by_hand() {
        let home = scratch_folder("skill", "doctor-edited");
        let skills = home.join(".claude").join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(&skills).expect("folder");
        std::fs::write(skills.join(SKILL_FILE_NAME), "# my own words\n").expect("edit");
        let state = skill_state(None, Some(&home));
        let document = state.to_json();
        let copy = &document["copies"][0];
        assert_eq!(copy["state"], "edited");
        assert_eq!(copy["realFile"], Value::Null);
        let detail = copy["detail"].as_str().expect("detail");
        assert!(
            detail.contains("serve replaces it while auto install is on"),
            "{detail}"
        );
        assert_eq!(
            crate::output::commands_in(detail),
            ["ownserp skill install --tool claude-code"]
        );
        assert!(state.problems().is_empty(), "{:?}", state.problems());
    }
}
