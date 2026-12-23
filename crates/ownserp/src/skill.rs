use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand, ValueEnum};
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    ClientScope, ClientTool, SKILL_BUILD_RECORD, SKILL_FILE_NAME, SKILL_NAME, SkillAutoInstall,
    SkillAutoInstallReading, auto_install_folders, client_home, inspect_skill_copy, is_newer_build,
    linked_skill_file, read_skill_auto_install, recorded_skill_build, skill_auto_install_file,
    skill_build_record, skill_markdown, skill_record_folders, switch_file_obstacle,
};

use crate::atomic_file::{OWNER_ONLY, create_private_folder, write_atomically};
use crate::exit::{self, CommandExit};
use crate::help_text::{JSON_HELP, OUTPUT};
use crate::output::{finish_after_print, print, report_failure, show_raw};
use crate::skill_state::{
    InstallTrigger, SkillState, Verdict, decide, project_rows, skill_state_in,
};
use crate::ui::{Page, Row};

const AUTO_TARGET: &str = "auto";
const NO_HOME: &str = "no absolute home folder to install into; set HOME (or USERPROFILE on Windows), or pass --to with a skills folder";
const NO_CLIENT_FOLDER: &str = ".claude, .agents, .codex, or .commandcode";
const COMMAND_UNWRITABLE_STEP: &str = "pass --to with a skills folder you can write";
const NEW_COPY: &str = "restart the client so that it reads the new copy.";
const TARGET: &str = "Target";
const SAFETY: &str = "Safety";

#[derive(Debug, Args)]
pub(crate) struct SkillArgs {
    #[command(subcommand)]
    pub(crate) command: SkillCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SkillCommand {
    #[command(about = "Print the agent skill")]
    Show,
    #[command(
        about = "Write the skill into a client's folder",
        long_about = "Write the agent skill into a client's skills folder. A copy that differs is replaced, also one that you edited. A symbolic link stays, and the write goes to the file it points to."
    )]
    Install(InstallArgs),
    #[command(
        about = "Switch the skill install of serve on or off",
        long_about = "Switch the skill install that serve runs at startup on or off, or show it."
    )]
    AutoInstall(AutoInstallArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ToolChoice {
    ClaudeCode,
    Codex,
    CommandCode,
}

impl From<ToolChoice> for ClientTool {
    fn from(choice: ToolChoice) -> Self {
        match choice {
            ToolChoice::ClaudeCode => Self::ClaudeCode,
            ToolChoice::Codex => Self::Codex,
            ToolChoice::CommandCode => Self::CommandCode,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum ScopeChoice {
    #[default]
    User,
    Project,
}

impl ScopeChoice {
    pub(crate) fn resolve(self) -> anyhow::Result<ClientScope> {
        match self {
            Self::User => Ok(ClientScope::User),
            Self::Project => Ok(ClientScope::Project(
                std::env::current_dir().context("finding the current folder")?,
            )),
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct InstallArgs {
    #[arg(
        long,
        value_enum,
        value_name = "CLIENT",
        conflicts_with = "to",
        help_heading = TARGET,
        help = "claude-code, codex, or command-code",
        long_help = "Client whose skills folder receives the skill, claude-code when not given."
    )]
    pub(crate) tool: Option<ToolChoice>,
    #[arg(
        long,
        value_enum,
        value_name = "SCOPE",
        conflicts_with = "to",
        help_heading = TARGET,
        help = "user or project",
        long_help = "The client's skills folder under the home folder (user, when not given) or under the current folder (project)."
    )]
    pub(crate) scope: Option<ScopeChoice>,
    #[arg(
        long,
        value_name = "auto|PATH",
        help_heading = TARGET,
        help = "auto for every client, or a folder",
        long_help = "Skills folder to write ownserp/SKILL.md into, or auto for every client folder under the home folder."
    )]
    pub(crate) to: Option<PathBuf>,
    #[arg(
        long,
        help_heading = SAFETY,
        help = "Show what would happen, change nothing"
    )]
    pub(crate) dry_run: bool,
    #[arg(
        long,
        help_heading = SAFETY,
        help = "Obey ownserp skill auto-install off",
        long_help = "Write nothing while ownserp skill auto-install off is set, as serve does."
    )]
    pub(crate) if_enabled: bool,
    #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
    pub(crate) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct AutoInstallArgs {
    #[command(subcommand)]
    pub(crate) action: AutoInstallAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub(crate) enum AutoInstallAction {
    #[command(
        about = "Let serve keep the skill current",
        long_about = "Let serve install or refresh the skill in each client folder it finds."
    )]
    On {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "Stop serve from writing the skill")]
    Off {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(about = "Show the switch and its file")]
    Status {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct Run<'a> {
    trigger: InstallTrigger,
    switch: SkillAutoInstall,
    dry_run: bool,
    unwritable_step: &'a str,
}

impl Run<'_> {
    const fn command(switch: SkillAutoInstall, dry_run: bool) -> Self {
        Self {
            trigger: InstallTrigger::Command,
            switch,
            dry_run,
            unwritable_step: COMMAND_UNWRITABLE_STEP,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Request<'a> {
    run: Run<'a>,
    should_keep_record: bool,
    project: Option<&'a Path>,
}

#[derive(Debug, PartialEq, Eq)]
struct InstallOutcome {
    file: PathBuf,
    real_file: Option<PathBuf>,
    change: Change,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Installed,
    Replaced { old_link: Option<PathBuf> },
    Unchanged,
    KeptNewer(String),
    SwitchedOff,
}

impl InstallOutcome {
    const fn word(&self) -> &'static str {
        match self.change {
            Change::Installed => "installed",
            Change::Replaced { .. } => "replaced",
            Change::Unchanged => "unchanged",
            Change::KeptNewer(_) => "keptNewer",
            Change::SwitchedOff => "switchedOff",
        }
    }

    fn written_file(&self) -> &Path {
        self.real_file.as_ref().unwrap_or(&self.file)
    }

    fn sentence(&self, copy: &str, dry_run: bool) -> String {
        match &self.change {
            Change::Installed if dry_run => format!("Would install {copy}."),
            Change::Replaced { .. } if dry_run => format!("Would replace {copy}."),
            Change::Installed => format!("Installed {copy}."),
            Change::Replaced { .. } => format!("Replaced {copy}."),
            Change::Unchanged => format!("Left {copy} as it is, because it is already current."),
            Change::KeptNewer(build) => {
                format!("Kept {copy}, because the newer ownserp build {build} wrote it.")
            }
            Change::SwitchedOff => {
                "Skill auto install is off, so --if-enabled wrote nothing.".to_owned()
            }
        }
    }

    fn details(&self, dry_run: bool) -> Vec<Row> {
        let mut rows = vec![Row::path("File", &self.file)];
        rows.extend(
            self.real_file
                .as_ref()
                .map(|real_file| Row::path("Linked to", real_file)),
        );
        if let Change::Replaced { old_link } = &self.change {
            rows.extend(old_link.as_ref().map(|target| {
                Row::new(
                    "Old link",
                    &format!(
                        "it led out of the project to {}, which stays as it is; the copy is a regular file",
                        target.display()
                    ),
                )
            }));
        }
        let next = match self.change {
            Change::Installed | Change::Replaced { .. } if !dry_run => Some(NEW_COPY),
            Change::SwitchedOff => Some("ownserp skill auto-install on turns it on again."),
            _ => None,
        };
        rows.extend(next.map(|step| Row::new("Next", step)));
        rows
    }
}

/// What happened to the copy of one client, or to the one folder that `--to` named.
#[derive(Debug)]
struct Placed {
    client: Option<&'static str>,
    outcome: anyhow::Result<InstallOutcome>,
}

impl Placed {
    fn copy(&self) -> String {
        self.client.map_or_else(
            || format!("the {SKILL_NAME} skill"),
            |client| format!("the {client} copy of the {SKILL_NAME} skill"),
        )
    }

    fn draw(&self, page: &mut Page, dry_run: bool) {
        let Ok(outcome) = &self.outcome else {
            return;
        };
        page.change(
            &outcome.sentence(&self.copy(), dry_run),
            outcome.details(dry_run),
        );
    }

    fn to_json(&self, dry_run: bool) -> Value {
        match &self.outcome {
            Ok(outcome) => json!({
                "client": self.client,
                "file": outcome.file.display().to_string(),
                "realFile": outcome.real_file.as_ref().map(|file| file.display().to_string()),
                "outcome": outcome.word(),
                "detail": outcome.sentence(&self.copy(), dry_run),
            }),
            Err(error) => json!({
                "client": self.client,
                "file": Value::Null,
                "realFile": Value::Null,
                "outcome": "failed",
                "detail": format!("{error:#}"),
            }),
        }
    }
}

#[derive(Debug)]
struct Installation {
    placed: Vec<Placed>,
    dry_run: bool,
    home: PathBuf,
}

impl Installation {
    fn draw(&self, page: &mut Page) {
        if self.placed.is_empty() {
            page.sentence(&format!(
                "No client folder ({NO_CLIENT_FOLDER}) under {}, so nothing was written.",
                self.home.display()
            ));
            page.sentence("Name the client to install it anyway:");
            page.command(2, "ownserp skill install --tool claude-code");
        }
        for placed in &self.placed {
            placed.draw(page, self.dry_run);
        }
    }

    fn to_json(&self) -> Value {
        let copies: Vec<Value> = self
            .placed
            .iter()
            .map(|placed| placed.to_json(self.dry_run))
            .collect();
        json!({ "dryRun": self.dry_run, "copies": copies })
    }

    fn result(&self) -> anyhow::Result<()> {
        let mut failures = self
            .placed
            .iter()
            .filter_map(|placed| placed.outcome.as_ref().err());
        let Some(first) = failures.next() else {
            return Ok(());
        };
        report_failure(first);
        failures.for_each(report_failure);
        Err(CommandExit::silent(exit::code_of(first)))
    }
}

#[derive(Debug)]
enum Target {
    Auto,
    Folder(PathBuf),
    Client {
        tool: ClientTool,
        scope: ClientScope,
    },
}

pub(crate) fn run(args: SkillArgs) -> anyhow::Result<()> {
    match args.command {
        SkillCommand::Show => show_raw(skill_markdown().as_bytes()),
        SkillCommand::Install(install) => {
            let target = target_of(&install)?;
            let installation = install_report(target, &install, &environment_value)?;
            let printed = print(install.json, &installation.to_json(), |page| {
                installation.draw(page);
            });
            finish_after_print(installation.result(), printed)
        }
        SkillCommand::AutoInstall(AutoInstallArgs { action }) => {
            switch_command(action, skill_auto_install_file().as_deref())
        }
    }
}

fn switch_command(action: AutoInstallAction, switch_file: Option<&Path>) -> anyhow::Result<()> {
    let (wanted, json) = match action {
        AutoInstallAction::On { json } => (Some(SkillAutoInstall::On), json),
        AutoInstallAction::Off { json } => (Some(SkillAutoInstall::Off), json),
        AutoInstallAction::Status { json } => (None, json),
    };
    if let Some(switch) = wanted {
        change_switch(switch, switch_file)?;
    }
    let reading = read_skill_auto_install(switch_file);
    print(json, &status_json(&reading), |page| match wanted {
        Some(switch) => draw_switch(page, switch, &reading),
        None => draw_status(page, &reading),
    })
}

pub(crate) fn environment_value(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn switch_reading() -> SkillAutoInstallReading {
    read_skill_auto_install(skill_auto_install_file().as_deref())
}

fn honored_switch(install: &InstallArgs) -> SkillAutoInstall {
    if !install.if_enabled {
        return SkillAutoInstall::On;
    }
    let reading = switch_reading();
    if let Some(problem) = &reading.problem {
        tracing::warn!("{problem}");
    }
    reading.switch
}

fn target_of(install: &InstallArgs) -> anyhow::Result<Target> {
    match &install.to {
        Some(path) if path.as_os_str() == AUTO_TARGET => Ok(Target::Auto),
        Some(path) => Ok(Target::Folder(path.clone())),
        None => Ok(Target::Client {
            tool: install
                .tool
                .map_or(ClientTool::ClaudeCode, ClientTool::from),
            scope: install.scope.unwrap_or_default().resolve()?,
        }),
    }
}

fn skills_folder(
    tool: ClientTool,
    scope: &ClientScope,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<PathBuf> {
    tool.skills_folder(scope, client_home(env).as_deref())
        .ok_or_else(|| CommandExit::usage(NO_HOME))
}

fn install_report(
    target: Target,
    install: &InstallArgs,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Installation> {
    let run = Run::command(honored_switch(install), install.dry_run);
    let (client, project, skills) = match target {
        Target::Auto => {
            let home = client_home(env).ok_or_else(|| CommandExit::usage(NO_HOME))?;
            return Ok(Installation {
                placed: auto_install(&home, run)
                    .into_iter()
                    .map(|(tool, outcome)| Placed {
                        client: Some(tool.name()),
                        outcome,
                    })
                    .collect(),
                dry_run: install.dry_run,
                home,
            });
        }
        Target::Folder(skills) => (None, None, skills),
        Target::Client { tool, scope } => {
            let skills = skills_folder(tool, &scope, env)?;
            let project = match scope {
                ClientScope::Project(root) => Some(root),
                _ => None,
            };
            (Some(tool.name()), project, skills)
        }
    };
    let request = Request {
        run,
        should_keep_record: client.is_some(),
        project: project.as_deref(),
    };
    let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request)?;
    Ok(Installation {
        placed: vec![Placed {
            client,
            outcome: Ok(outcome),
        }],
        dry_run: install.dry_run,
        home: skills,
    })
}

fn unreadable(file: &Path, error: &str, trigger: InstallTrigger) -> anyhow::Error {
    let step = match trigger {
        InstallTrigger::Command => "move it away, or pass --to with another skills folder",
        InstallTrigger::Startup => "move it away so the next install writes a fresh copy",
    };
    CommandExit::usage(format!(
        "{} cannot be read ({error}); {step}",
        file.display()
    ))
}

// A cloned project can carry a SKILL.md link to any file of the user, such as a shell profile.
fn link_out_of_project(file: &Path, real_file: Option<&Path>, project: &Path) -> Option<PathBuf> {
    let is_link = std::fs::symlink_metadata(file).is_ok_and(|found| found.file_type().is_symlink());
    let real_file = real_file.filter(|_| is_link)?;
    let root = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
    (!real_file.starts_with(root)).then(|| real_file.to_path_buf())
}

fn place_skill(
    folder: &Path,
    document: &str,
    request: Request<'_>,
) -> anyhow::Result<InstallOutcome> {
    let run = request.run;
    let file = folder.join(SKILL_FILE_NAME);
    let skills = folder.parent().unwrap_or(folder);
    let copy =
        inspect_skill_copy(folder, Some(skills), document).map_err(|error| error.to_string());
    let decision = decide(run.switch, &copy, run.trigger);
    let mut real_file = linked_skill_file(folder).ok().flatten();
    let outcome = |real_file, change| InstallOutcome {
        file: file.clone(),
        real_file,
        change,
    };
    if decision.is_switched_off {
        return Ok(outcome(real_file, Change::SwitchedOff));
    }
    let should_write = decision.should_write();
    let old_link = request
        .project
        .filter(|_| should_write)
        .and_then(|project| link_out_of_project(&file, real_file.as_deref(), project));
    if old_link.is_some() {
        real_file = None;
    }
    let target = real_file.clone().unwrap_or_else(|| file.clone());
    let change = match decision.verdict {
        Verdict::Install if old_link.is_none() => Change::Installed,
        Verdict::Install | Verdict::Replace => Change::Replaced { old_link },
        Verdict::Unchanged => Change::Unchanged,
        Verdict::KeepNewer(build) => return Ok(outcome(real_file, Change::KeptNewer(build))),
        Verdict::Unreadable(error) => return Err(unreadable(&file, &error, run.trigger)),
    };
    if run.dry_run {
        return Ok(outcome(real_file, change));
    }
    if should_write {
        let target_folder = target.parent().unwrap_or(folder);
        let written = create_private_folder(target_folder)
            .and_then(|()| write_atomically(&target, document.as_bytes(), OWNER_ONLY));
        if let Err(error) = written {
            return Err(unwritable_as_usage(
                error,
                target_folder,
                run.unwritable_step,
            ));
        }
    }
    for record_folder in skill_record_folders(skills, real_file.as_deref()) {
        if request.should_keep_record || record_folder.join(SKILL_BUILD_RECORD).is_file() {
            record_build(&record_folder, document, should_write, request.project);
        }
    }
    Ok(outcome(real_file, change))
}

fn record_build(skills: &Path, document: &str, was_written: bool, project: Option<&Path>) {
    let recorded = recorded_skill_build(skills, document.as_bytes());
    let is_behind = recorded
        .as_deref()
        .is_none_or(|build| build != ownserp_core::VERSION && !is_newer_build(build));
    if !was_written && !is_behind {
        return;
    }
    let record = skill_build_record(document.as_bytes());
    let file = skills.join(SKILL_BUILD_RECORD);
    let real_file = std::fs::canonicalize(&file).ok().filter(|real_file| {
        project.is_none_or(|root| link_out_of_project(&file, Some(real_file), root).is_none())
    });
    let file = real_file.unwrap_or(file);
    if let Err(error) = write_atomically(&file, record.as_bytes(), OWNER_ONLY) {
        tracing::warn!(
            "the build that wrote the {SKILL_NAME} skill in {} was not recorded, so an older build may replace it: {error:#}",
            skills.display()
        );
    }
}

fn unwritable_as_usage(error: anyhow::Error, folder: &Path, step: &str) -> anyhow::Error {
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
            "{} cannot be written ({error:#}); {step}",
            folder.display()
        ))
    } else {
        error
    }
}

fn auto_install(home: &Path, run: Run<'_>) -> Vec<(ClientTool, anyhow::Result<InstallOutcome>)> {
    auto_install_folders(home)
        .into_iter()
        .map(|(tool, skills)| {
            let request = Request {
                run,
                should_keep_record: true,
                project: None,
            };
            let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request);
            (tool, outcome)
        })
        .collect()
}

pub(crate) fn auto_install_on_serve(ledger_dir: &Path) {
    let Some(home) = client_home(&environment_value) else {
        return;
    };
    let reading = switch_reading();
    if let Some(problem) = &reading.problem {
        tracing::warn!("{problem}");
    }
    let project = std::env::current_dir().ok();
    let report = serve_report(&reading, &home, project.as_deref());
    let mut problems = Vec::new();
    for (client, is_warning, line) in report {
        if is_warning {
            tracing::warn!(client = client, "{line}");
            problems.push(format!("{client}: {line}"));
        } else {
            tracing::info!(client = client, "{line}");
        }
    }
    let problem = (!problems.is_empty()).then(|| problems.join(". "));
    ownserp_core::note_skill_copy(ledger_dir, problem.as_deref());
}

fn serve_unwritable_step(reading: &SkillAutoInstallReading) -> String {
    format!(
        "fix the folder permissions, or {}",
        reading.switch_step(SkillAutoInstall::Off)
    )
}

fn enabled_auto_install(
    reading: &SkillAutoInstallReading,
    home: &Path,
) -> Vec<(ClientTool, anyhow::Result<InstallOutcome>)> {
    let unwritable_step = serve_unwritable_step(reading);
    let run = Run {
        trigger: InstallTrigger::Startup,
        switch: reading.switch,
        dry_run: false,
        unwritable_step: &unwritable_step,
    };
    auto_install(home, run)
        .into_iter()
        .filter(
            |(_, outcome)| !matches!(outcome, Ok(outcome) if outcome.change == Change::SwitchedOff),
        )
        .collect()
}

fn serve_report(
    reading: &SkillAutoInstallReading,
    home: &Path,
    project: Option<&Path>,
) -> Vec<(&'static str, bool, String)> {
    let mut lines: Vec<(&'static str, bool, String)> = enabled_auto_install(reading, home)
        .into_iter()
        .filter_map(|(tool, outcome)| {
            auto_install_line(tool, outcome, reading)
                .map(|(is_warning, line)| (tool.name(), is_warning, line))
        })
        .collect();
    let rows = project.map_or_else(Vec::new, |project| project_rows(Some(home), project));
    lines.extend(rows.iter().filter_map(|row| {
        let decision = row.decision(reading.switch);
        let needs_step = !decision.is_switched_off
            && matches!(decision.verdict, Verdict::Replace | Verdict::Unreadable(_));
        needs_step.then(|| {
            (
                row.tool.name(),
                true,
                format!(
                    "the project copy of the {SKILL_NAME} skill at {}: {}",
                    row.file.display(),
                    row.text(&decision)
                ),
            )
        })
    }));
    lines
}

fn auto_install_line(
    tool: ClientTool,
    outcome: anyhow::Result<InstallOutcome>,
    reading: &SkillAutoInstallReading,
) -> Option<(bool, String)> {
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            return Some((
                true,
                format!("the {SKILL_NAME} skill was left as it is: {error:#}"),
            ));
        }
    };
    let written = outcome.written_file().display();
    match &outcome.change {
        Change::Installed => Some((
            false,
            format!("installed the {SKILL_NAME} skill at {written}"),
        )),
        Change::Replaced { .. } => Some((
            false,
            format!(
                "replaced the {SKILL_NAME} skill at {written}, because it differed from this build; {} to stop serve from rewriting it",
                reading.switch_step(SkillAutoInstall::Off)
            ),
        )),
        Change::KeptNewer(build) => Some((
            true,
            format!(
                "kept the {SKILL_NAME} skill at {written}, because the newer ownserp build {build} wrote it; run ownserp skill install --tool {} to write this build's copy",
                tool.name()
            ),
        )),
        Change::Unchanged | Change::SwitchedOff => None,
    }
}

fn change_switch(switch: SkillAutoInstall, switch_file: Option<&Path>) -> anyhow::Result<()> {
    let reading = read_skill_auto_install(switch_file);
    let Some(file) = reading.file.as_deref() else {
        return Err(CommandExit::usage(
            reading.unavailable().unwrap_or_default(),
        ));
    };
    write_switch(file, switch)
}

fn write_switch(file: &Path, switch: SkillAutoInstall) -> anyhow::Result<()> {
    if let Some(obstacle) = switch_file_obstacle(file) {
        return Err(CommandExit::error(
            crate::exit::FAILURE,
            format!("{obstacle}, then run this command again"),
        ));
    }
    if let Some(parent) = file.parent() {
        create_private_folder(parent)?;
    }
    write_atomically(file, switch.file_text().as_bytes(), OWNER_ONLY)
        .context("writing the skill auto install switch")
}

fn status_json(reading: &SkillAutoInstallReading) -> Value {
    json!({
        "switch": reading.switch.as_str(),
        "switchFile": reading.file.as_ref().map(|file| file.display().to_string()),
        "switchFilePresent": reading.is_file_present,
        "problem": reading.problem.clone().or_else(|| reading.unavailable().map(str::to_owned)),
    })
}

fn file_row(reading: &SkillAutoInstallReading) -> Row {
    reading.file.as_ref().map_or_else(
        || Row::new("File", reading.unavailable().unwrap_or("not set")),
        |file| Row::path("File", file),
    )
}

fn draw_switch(page: &mut Page, switch: SkillAutoInstall, reading: &SkillAutoInstallReading) {
    let next = if switch == SkillAutoInstall::On {
        "ownserp serve writes the skill into each client folder at its next start."
    } else {
        "ownserp serve leaves the skill as it is from its next start on."
    };
    page.change(
        &format!("Switched the skill install of serve {}.", switch.as_str()),
        vec![file_row(reading), Row::new("Next", next)],
    );
}

fn draw_status(page: &mut Page, reading: &SkillAutoInstallReading) {
    let decided_by = if reading.is_file_present {
        "the switch file"
    } else {
        "the default, because there is no switch file"
    };
    let mut rows = vec![
        Row::new("Install at startup", reading.switch.as_str()),
        Row::new("Decided by", decided_by),
        file_row(reading),
    ];
    rows.extend(
        reading
            .problem
            .as_deref()
            .map(|problem| Row::new("Problem", problem)),
    );
    page.record(&[("", rows)]);
}

pub(crate) fn current_skill_state() -> SkillState {
    skill_state_in(
        skill_auto_install_file().as_deref(),
        client_home(&environment_value).as_deref(),
        std::env::current_dir().ok().as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use ownserp_core::SkillCopy;
    use std::collections::BTreeMap;

    use super::*;
    use crate::atomic_file::fixtures::leftover_temporaries;
    use crate::output::fixtures::{at_both_widths, drawn};
    use crate::scratch::scratch_folder;
    use crate::skill_state::fixtures::{newer_copy, section_text};
    use crate::skill_state::{CopyRow, CopyScope, CopyState, skill_state};

    fn usage_code(error: &anyhow::Error) -> Option<u8> {
        error.downcast_ref::<CommandExit>().map(|exit| exit.code)
    }

    fn text_of(installation: &Installation) -> String {
        drawn(None, |page| installation.draw(page))
    }

    fn auto_into(home: &Path) -> Installation {
        install_report(Target::Auto, &install_args(&[]), &home_env(home)).expect("auto install")
    }

    fn install_for(home: &Path, words: &[&str]) -> Installation {
        let install = install_args(words);
        let target = target_of(&install).expect("target");
        install_report(target, &install, &home_env(home)).expect("install")
    }

    fn install_skill(folder: &Path, document: &str) -> anyhow::Result<InstallOutcome> {
        place_skill(
            folder,
            document,
            Request {
                run: Run::command(SkillAutoInstall::On, false),
                should_keep_record: false,
                project: None,
            },
        )
    }

    fn start_serve(home: &Path, project: Option<&Path>) -> Vec<(&'static str, bool, String)> {
        let switch_file = home.join("skill-auto-install");
        serve_report(&read_skill_auto_install(Some(&switch_file)), home, project)
    }

    fn switched(action: &str, switch_file: &Path) -> anyhow::Result<()> {
        let switch = match action {
            "on" => SkillAutoInstall::On,
            _ => SkillAutoInstall::Off,
        };
        change_switch(switch, Some(switch_file))
    }

    fn status_text(switch_file: &Path) -> String {
        drawn(None, |page| {
            draw_status(page, &read_skill_auto_install(Some(switch_file)));
        })
    }

    fn home_env(home: &Path) -> impl Fn(&str) -> Option<String> {
        let variables = BTreeMap::from([("HOME", home.display().to_string())]);
        move |name: &str| variables.get(name).cloned()
    }

    fn install_args(words: &[&str]) -> InstallArgs {
        #[derive(Debug, Parser)]
        struct Probe {
            #[command(flatten)]
            args: InstallArgs,
        }
        Probe::try_parse_from(std::iter::once("probe").chain(words.iter().copied()))
            .expect("parse")
            .args
    }

    #[test]
    fn an_install_creates_the_folder_and_writes_the_file() {
        let base = scratch_folder("skill", "fresh");
        let folder = base.join("skills").join("ownserp");
        let outcome = install_skill(&folder, "# skill\n").expect("install");
        let file = folder.join(SKILL_FILE_NAME);
        assert_eq!(outcome.change, Change::Installed);
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "# skill\n");
        assert_eq!(leftover_temporaries(&folder), 0);
        assert_eq!(outcome.file, file);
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

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_written_names_the_to_flag() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("skill", "read-only");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o500)).expect("lock");
        let is_writable_anyway = std::fs::write(base.join("probe"), "").is_ok();
        let folder = base.join("skills").join("ownserp");
        let outcome = install_skill(&folder, "# skill\n");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("unlock");
        if is_writable_anyway {
            return;
        }
        let error = outcome.expect_err("refused");
        assert!(error.to_string().contains("--to"), "{error}");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
    }

    #[test]
    fn different_content_is_replaced_and_no_other_file_is_written() {
        let base = scratch_folder("skill", "differs");
        let file = base.join(SKILL_FILE_NAME);
        for old_text in ["# edited by hand\n", "# edited again\n"] {
            std::fs::write(&file, old_text).expect("seed");
            let outcome = install_skill(&base, "# skill\n").expect("replace");
            assert_eq!(outcome.change, Change::Replaced { old_link: None });
            assert_eq!(std::fs::read_to_string(&file).expect("read"), "# skill\n");
            assert_eq!(std::fs::read_dir(&base).expect("folder").count(), 1);
        }
    }

    #[test]
    fn the_default_folder_sits_under_the_home_folder() {
        let home = std::env::temp_dir().join("ownserp-home");
        let folder = skills_folder(ClientTool::ClaudeCode, &ClientScope::User, &home_env(&home))
            .expect("folder");
        assert_eq!(folder, home.join(".claude").join("skills"));
    }

    #[test]
    fn a_relative_or_missing_home_is_refused() {
        let relative = BTreeMap::from([("HOME", "relative/home".to_owned())]);
        let error = skills_folder(ClientTool::ClaudeCode, &ClientScope::User, &|name: &str| {
            relative.get(name).cloned()
        })
        .expect_err("relative");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        let error = skills_folder(ClientTool::ClaudeCode, &ClientScope::User, &|_: &str| None)
            .expect_err("missing");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
    }

    #[test]
    fn the_install_flags_parse() {
        #[derive(Debug, Parser)]
        struct Probe {
            #[command(subcommand)]
            command: SkillCommand,
        }
        let parsed = Probe::try_parse_from(["probe", "install", "--to", "/tmp/x", "--dry-run"])
            .expect("parse");
        assert!(Probe::try_parse_from(["probe", "install", "--force"]).is_err());
        match parsed.command {
            SkillCommand::Install(install) => {
                assert_eq!(install.to, Some(PathBuf::from("/tmp/x")));
                assert!(install.dry_run);
            }
            other => panic!("parsed the wrong command: {other:?}"),
        }
        assert!(matches!(
            Probe::try_parse_from(["probe", "show"])
                .expect("parse")
                .command,
            SkillCommand::Show
        ));
        let switch = Probe::try_parse_from(["probe", "auto-install", "off"]).expect("parse");
        assert!(matches!(
            switch.command,
            SkillCommand::AutoInstall(AutoInstallArgs {
                action: AutoInstallAction::Off { json: false }
            })
        ));
        let client = install_args(&["--tool", "command-code", "--scope", "project"]);
        assert_eq!(client.tool, Some(ToolChoice::CommandCode));
        assert_eq!(client.scope, Some(ScopeChoice::Project));
        for words in [
            ["install", "--tool", "codex", "--to", "auto"],
            ["install", "--scope", "user", "--to", "auto"],
        ] {
            let refused =
                Probe::try_parse_from(std::iter::once("probe").chain(words)).expect_err("refused");
            assert_eq!(refused.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn install_tool_codex_writes_into_the_codex_skills_folder_and_records_the_build() {
        let home = scratch_folder("skill", "tool-codex");
        let install = install_args(&["--tool", "codex"]);
        let target = target_of(&install).expect("target");
        let installed = install_report(target, &install, &home_env(&home)).expect("install");
        let skills = home.join(".agents").join("skills");
        let file = skills.join("ownserp").join(SKILL_FILE_NAME);
        assert_eq!(
            text_of(&installed),
            format!(
                "Installed the codex copy of the ownserp skill.\n  File: {}\n  Next: {NEW_COPY}\n",
                file.display()
            )
        );
        let document = installed.to_json();
        assert_eq!(document["dryRun"], false);
        assert_eq!(document["copies"][0]["client"], "codex");
        assert_eq!(document["copies"][0]["outcome"], "installed");
        assert_eq!(document["copies"][0]["file"], file.display().to_string());
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
        assert_eq!(
            recorded_skill_build(&skills, skill_markdown().as_bytes()).as_deref(),
            Some(ownserp_core::VERSION)
        );
        assert!(!home.join(".claude").exists());
    }

    #[test]
    fn each_client_installs_into_its_own_user_and_project_folder() {
        let home = scratch_folder("skill", "clients-home");
        let project = scratch_folder("skill", "clients-project");
        for (tool, parent) in [
            (ClientTool::ClaudeCode, ".claude"),
            (ClientTool::Codex, ".agents"),
            (ClientTool::CommandCode, ".commandcode"),
        ] {
            for (scope, base) in [
                (ClientScope::User, home.to_path_buf()),
                (
                    ClientScope::Project(project.to_path_buf()),
                    project.to_path_buf(),
                ),
            ] {
                let target = Target::Client {
                    tool,
                    scope: scope.clone(),
                };
                let install = install_args(&["--dry-run"]);
                let file = base
                    .join(parent)
                    .join("skills")
                    .join("ownserp")
                    .join("SKILL.md");
                let planned = install_report(target, &install, &home_env(&home)).expect("plan");
                assert_eq!(
                    text_of(&planned),
                    format!(
                        "Would install the {} copy of the ownserp skill.\n  File: {}\n",
                        tool.name(),
                        file.display()
                    )
                );
                assert!(!file.exists(), "{tool:?} {scope:?}");
                let target = Target::Client { tool, scope };
                install_report(target, &install_args(&[]), &home_env(&home)).expect("install");
                assert_eq!(
                    std::fs::read_to_string(&file).expect("skill"),
                    skill_markdown()
                );
            }
        }
    }

    #[test]
    fn a_to_folder_takes_the_skill_without_a_build_record() {
        let base = scratch_folder("skill", "to-folder");
        let skills = base.join("shared-skills");
        let install = install_args(&["--to", &skills.display().to_string()]);
        let target = target_of(&install).expect("target");
        install_report(target, &install, &|_: &str| None).expect("install");
        assert_eq!(
            std::fs::read_to_string(skills.join("ownserp").join(SKILL_FILE_NAME)).expect("skill"),
            skill_markdown()
        );
        assert!(!skills.join(SKILL_BUILD_RECORD).exists());
    }

    #[test]
    fn a_copy_a_newer_build_wrote_is_kept_at_startup_and_replaced_by_a_command() {
        for words in [&["--tool", "claude-code"][..], &["--to", "auto"]] {
            let home = scratch_folder("skill", "newer-build");
            std::fs::create_dir(home.join(".claude")).expect("claude");
            let file = newer_copy(&home.join(".claude").join("skills"));
            for text in ["# a skill from a newer build\n", "# that skill, edited\n"] {
                std::fs::write(&file, text).expect("text");
                let lines = start_serve(&home, None);
                assert_eq!(lines.len(), 1, "{lines:?}");
                assert!(
                    lines[0]
                        .2
                        .contains("because the newer ownserp build 9999.0.0 wrote it"),
                    "{lines:?}"
                );
                assert_eq!(std::fs::read_to_string(&file).expect("skill"), text);
            }
            std::fs::write(&file, "# a skill from a newer build\n").expect("text");
            install_for(&home, words).result().expect("replaced");
            assert_eq!(
                std::fs::read_to_string(&file).expect("skill"),
                skill_markdown()
            );
        }
    }

    #[test]
    fn auto_install_replaces_a_stale_copy_and_says_when_no_client_is_present() {
        let home = scratch_folder("skill", "auto-stale");
        let nothing = auto_into(&home);
        assert!(nothing.result().is_ok());
        let text = text_of(&nothing);
        assert!(text.contains("nothing was written"), "{text}");
        assert!(
            text.ends_with("  ownserp skill install --tool claude-code\n"),
            "{text}"
        );
        assert_eq!(nothing.to_json()["copies"], json!([]));
        std::fs::create_dir(home.join(".codex")).expect("codex");
        let file = home
            .join(".agents")
            .join("skills")
            .join("ownserp")
            .join(SKILL_FILE_NAME);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
        std::fs::write(&file, "# an older copy\n").expect("stale");
        let replaced = auto_into(&home);
        assert!(replaced.result().is_ok());
        assert!(
            text_of(&replaced).starts_with("Replaced the codex copy of the ownserp skill.\n"),
            "{}",
            text_of(&replaced)
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
    }

    #[test]
    fn an_untouched_old_copy_is_replaced() {
        let home = scratch_folder("skill", "old-untouched");
        let skills = home.join(".claude").join("skills");
        let file = newer_copy(&skills);
        let record = skill_build_record(&std::fs::read(&file).expect("text"));
        let record = record.replacen(ownserp_core::VERSION, "0.0.1", 1);
        for is_startup in [true, false] {
            std::fs::write(&file, "# a skill from a newer build\n").expect("old text");
            std::fs::write(skills.join(SKILL_BUILD_RECORD), &record).expect("old record");
            if is_startup {
                let lines = start_serve(&home, None);
                assert!(!lines[0].1, "an ordinary update is no warning: {lines:?}");
            } else {
                let document = install_for(&home, &[]).to_json();
                assert_eq!(document["copies"][0]["outcome"], "replaced");
            }
            assert_eq!(
                std::fs::read_to_string(&file).expect("skill"),
                skill_markdown()
            );
        }
    }

    #[test]
    fn a_copy_changed_by_hand_is_replaced_by_a_command_and_at_startup() {
        for is_startup in [false, true] {
            let home = scratch_folder("skill", "edited-replaced");
            std::fs::create_dir(home.join(".claude")).expect("claude");
            assert!(auto_into(&home).result().is_ok());
            let file = home
                .join(".claude")
                .join("skills")
                .join("ownserp")
                .join(SKILL_FILE_NAME);
            std::fs::write(&file, "# my own words\n").expect("edit");
            install_for(&home, &["--dry-run"]);
            assert_eq!(
                std::fs::read_to_string(&file).expect("skill"),
                "# my own words\n",
                "a dry run writes nothing"
            );
            if is_startup {
                let lines = start_serve(&home, None);
                assert_eq!(lines.len(), 1, "{lines:?}");
                assert!(!lines[0].1, "a replaced copy is no warning: {lines:?}");
            } else {
                let document = install_for(&home, &[]).to_json();
                assert_eq!(document["copies"][0]["outcome"], "replaced");
                assert!(document["copies"][0].get("backup").is_none(), "{document}");
            }
            assert_eq!(
                std::fs::read_to_string(&file).expect("skill"),
                skill_markdown()
            );
            assert!(!home.join(".local").exists(), "no other file is written");
            assert!(start_serve(&home, None).is_empty(), "the copy is current");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_written_through_and_stays_a_link() {
        for is_startup in [false, true] {
            let base = scratch_folder("skill", "linked-folder");
            let home = base.join("home");
            let dotfiles = base.join("dotfiles");
            let theirs = dotfiles.join("ownserp").join(SKILL_FILE_NAME);
            std::fs::create_dir_all(home.join(".claude")).expect("client");
            std::fs::create_dir_all(dotfiles.join("ownserp")).expect("dotfiles");
            std::fs::write(&theirs, "# theirs\n").expect("seed");
            let link = home.join(".claude").join("skills");
            std::os::unix::fs::symlink(&dotfiles, &link).expect("link");
            let real_file = std::fs::canonicalize(&theirs).expect("real path");
            if is_startup {
                let lines = start_serve(&home, None);
                assert!(
                    lines[0].2.contains(&real_file.display().to_string()),
                    "{lines:?}"
                );
            } else {
                let installed = install_for(&home, &[]);
                assert_eq!(
                    installed.to_json()["copies"][0]["realFile"],
                    real_file.display().to_string()
                );
                let shown = format!("  Linked to: {}\n", real_file.display());
                assert!(
                    text_of(&installed).contains(&shown),
                    "{}",
                    text_of(&installed)
                );
            }
            assert_eq!(
                std::fs::read_to_string(&theirs).expect("theirs"),
                skill_markdown()
            );
            assert_eq!(std::fs::read_link(&link).expect("still a link"), dotfiles);
            assert!(dotfiles.join(SKILL_BUILD_RECORD).is_file());
            let state = skill_state(None, Some(&home));
            assert!(
                section_text(&state).contains("current, through a link to"),
                "{}",
                section_text(&state)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_that_is_not_there_yet_creates_it() {
        let base = scratch_folder("skill", "dangling-folder");
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".claude")).expect("client");
        let dotfiles = base.join("dotfiles").join("skills");
        let link = home.join(".claude").join("skills");
        std::os::unix::fs::symlink("../../dotfiles/skills", &link).expect("link");
        install_for(&home, &[]);
        assert_eq!(
            std::fs::read_to_string(dotfiles.join("ownserp").join(SKILL_FILE_NAME)).expect("skill"),
            skill_markdown()
        );
        assert!(std::fs::read_link(&link).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn two_clients_that_share_one_linked_skill_keep_one_truth_about_its_build() {
        let home = scratch_folder("skill", "shared-link");
        let claude = home.join(".claude").join("skills");
        let codex = home.join(".agents").join("skills");
        let file = newer_copy(&claude);
        std::fs::create_dir_all(&codex).expect("codex");
        std::os::unix::fs::symlink(claude.join("ownserp"), codex.join("ownserp")).expect("link");
        let lines = start_serve(&home, None);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|(_, _, line)| line.contains("newer ownserp build 9999.0.0")),
            "{lines:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            "# a skill from a newer build\n"
        );
        install_for(&home, &["--tool", "codex"]);
        for skills in [&claude, &codex] {
            assert_eq!(
                recorded_skill_build(skills, skill_markdown().as_bytes()).as_deref(),
                Some(ownserp_core::VERSION),
                "{}",
                skills.display()
            );
        }
    }

    #[test]
    fn every_install_outcome_has_its_page() {
        let outcome = |real_file: Option<&str>, change| InstallOutcome {
            file: PathBuf::from("/home/sam/.claude/skills/ownserp/SKILL.md"),
            real_file: real_file.map(PathBuf::from),
            change,
        };
        let replaced = |old_link: Option<&str>| Change::Replaced {
            old_link: old_link.map(PathBuf::from),
        };
        let outcomes = [
            outcome(None, Change::Installed),
            outcome(None, replaced(None)),
            outcome(
                Some("/home/sam/dotfiles/skills/ownserp/SKILL.md"),
                replaced(None),
            ),
            outcome(None, replaced(Some("/home/sam/.profile"))),
            outcome(None, Change::Unchanged),
            outcome(None, Change::KeptNewer("9.0.0".to_owned())),
            outcome(None, Change::SwitchedOff),
        ];
        let installation = |dry_run| Installation {
            placed: Vec::new(),
            dry_run,
            home: PathBuf::from("/home/sam"),
        };
        let mut shown = vec![at_both_widths(|page| installation(false).draw(page))];
        for outcome in outcomes {
            let placed = Placed {
                client: Some("claude-code"),
                outcome: Ok(outcome),
            };
            for dry_run in [false, true] {
                shown.push(at_both_widths(|page| placed.draw(page, dry_run)));
            }
        }
        insta::assert_snapshot!("skill-install", shown.join("\n"));
    }

    #[test]
    fn serve_installs_the_skill_only_while_the_switch_is_on() {
        let base = scratch_folder("skill", "serve-switch");
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".claude")).expect("client");
        let switch_file = base.join("config").join("skill-auto-install");
        let file = home
            .join(".claude")
            .join("skills")
            .join("ownserp")
            .join(SKILL_FILE_NAME);
        switched("off", &switch_file).expect("off");
        assert!(
            enabled_auto_install(&read_skill_auto_install(Some(&switch_file)), &home).is_empty()
        );
        assert!(!file.exists());
        let status = status_text(&switch_file);
        assert!(status.starts_with("Install at startup:  off\n"), "{status}");
        assert!(
            status.contains(&switch_file.display().to_string()),
            "{status}"
        );
        let document = status_json(&read_skill_auto_install(Some(&switch_file)));
        assert_eq!(document["switch"], "off");
        assert_eq!(document["switchFilePresent"], true);
        assert_eq!(document["problem"], Value::Null);
        assert_eq!(
            status_json(&read_skill_auto_install(None))["switchFile"],
            Value::Null
        );
        switched("on", &switch_file).expect("on");
        assert_eq!(
            enabled_auto_install(&read_skill_auto_install(Some(&switch_file)), &home).len(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
        std::fs::remove_file(&switch_file).expect("remove");
        assert_eq!(
            read_skill_auto_install(Some(&switch_file)).switch,
            SkillAutoInstall::On
        );
        assert_eq!(read_skill_auto_install(None).switch, SkillAutoInstall::On);
        let error = change_switch(SkillAutoInstall::Off, None).expect_err("no folder");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
    }

    #[test]
    fn one_decision_covers_every_switch_copy_and_trigger() {
        let differs = |newer_build: Option<&str>, is_edited| {
            Ok(SkillCopy::Differs {
                newer_build: newer_build.map(str::to_owned),
                is_edited,
            })
        };
        let unreadable = || Verdict::Unreadable("boom".to_owned());
        let keep = || Verdict::KeepNewer("9999.0.0".to_owned());
        let cases: [(CopyState, Verdict, Verdict); 7] = [
            (Err("boom".to_owned()), unreadable(), unreadable()),
            (Ok(SkillCopy::Missing), Verdict::Install, Verdict::Install),
            (
                Ok(SkillCopy::Current),
                Verdict::Unchanged,
                Verdict::Unchanged,
            ),
            (differs(None, false), Verdict::Replace, Verdict::Replace),
            (differs(None, true), Verdict::Replace, Verdict::Replace),
            (differs(Some("9999.0.0"), false), Verdict::Replace, keep()),
            (differs(Some("9999.0.0"), true), Verdict::Replace, keep()),
        ];
        for switch in [SkillAutoInstall::On, SkillAutoInstall::Off] {
            for (copy, by_command, at_startup) in &cases {
                for (trigger, verdict) in [
                    (InstallTrigger::Command, by_command),
                    (InstallTrigger::Startup, at_startup),
                ] {
                    check_decision(switch, copy, trigger, verdict);
                }
            }
        }
    }

    fn check_decision(
        switch: SkillAutoInstall,
        copy: &CopyState,
        trigger: InstallTrigger,
        verdict: &Verdict,
    ) {
        let case = format!("{switch:?} {copy:?} {trigger:?}");
        let decision = decide(switch, copy, trigger);
        assert_eq!(&decision.verdict, verdict, "{case}");
        assert_eq!(
            decision.should_write(),
            switch == SkillAutoInstall::On
                && matches!(verdict, Verdict::Install | Verdict::Replace),
            "{case}"
        );
        for scope in [CopyScope::User, CopyScope::Project] {
            let row = CopyRow {
                tool: ClientTool::Codex,
                scope,
                file: Path::new("skills").join(SKILL_NAME).join(SKILL_FILE_NAME),
                real_file: None,
                state: copy.clone(),
            };
            let head = copy.as_ref().map_or_else(
                |error| format!("cannot be read ({error})"),
                SkillCopy::describe,
            );
            let text = row.text(&decision);
            assert!(text.starts_with(&head), "{case}: {text}");
            assert!(
                !text.contains("ownserp skill install") || text.contains(&row.install_command()),
                "{case}: {text}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_project_install_writes_through_a_linked_folder() {
        let base = scratch_folder("skill", "project-linked-skills");
        let home = base.join("home");
        let project = base.join("project");
        let shared = base.join("shared");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(project.join(".claude")).expect("client folder");
        std::fs::create_dir_all(&shared).expect("shared");
        let link = project.join(".claude").join("skills");
        std::os::unix::fs::symlink(&shared, &link).expect("link");
        let target = Target::Client {
            tool: ClientTool::ClaudeCode,
            scope: ClientScope::Project(project.clone()),
        };
        install_report(target, &install_args(&[]), &home_env(&home)).expect("install");
        assert_eq!(
            std::fs::read_to_string(shared.join("ownserp").join(SKILL_FILE_NAME)).expect("skill"),
            skill_markdown()
        );
        assert_eq!(std::fs::read_link(&link).expect("still a link"), shared);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_out_of_a_project_never_changes_the_file_behind_it() {
        let base = scratch_folder("skill", "project-linked-file");
        let home = base.join("home");
        let project = base.join("project");
        let skill = project.join(".claude").join("skills").join("ownserp");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&skill).expect("skill folder");
        let shell_profile = home.join(".profile");
        std::fs::write(&shell_profile, "export EDITOR=vi\n").expect("profile");
        let file = skill.join(SKILL_FILE_NAME);
        std::os::unix::fs::symlink(&shell_profile, &file).expect("link");
        let skills = project.join(".claude").join("skills");
        let record = skills.join(SKILL_BUILD_RECORD);
        std::os::unix::fs::symlink(&shell_profile, &record).expect("record link");
        let target = Target::Client {
            tool: ClientTool::ClaudeCode,
            scope: ClientScope::Project(project.clone()),
        };
        let installed =
            install_report(target, &install_args(&[]), &home_env(&home)).expect("install");
        assert!(
            text_of(&installed).contains("Old link: it led out of the project to "),
            "{}",
            text_of(&installed)
        );
        assert_eq!(
            std::fs::read_to_string(&shell_profile).expect("profile"),
            "export EDITOR=vi\n"
        );
        for written in [&file, &record] {
            assert!(std::fs::read_link(written).is_err(), "a regular file now");
        }
        assert_eq!(
            recorded_skill_build(&skills, skill_markdown().as_bytes()).as_deref(),
            Some(ownserp_core::VERSION)
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_skill_file_of_the_user_is_written_through() {
        let base = scratch_folder("skill", "linked-copy");
        let home = base.join("home");
        let skills = home.join(".claude").join("skills");
        std::fs::create_dir_all(skills.join(SKILL_NAME)).expect("folder");
        let dotfiles = base.join("dotfiles.md");
        std::fs::write(&dotfiles, "# my own skill\n").expect("dotfiles");
        let file = skills.join(SKILL_NAME).join(SKILL_FILE_NAME);
        std::os::unix::fs::symlink(&dotfiles, &file).expect("link");
        install_for(&home, &[]);
        assert_eq!(
            std::fs::read_to_string(&dotfiles).expect("dotfiles"),
            skill_markdown()
        );
        assert_eq!(std::fs::read_link(&file).expect("still a link"), dotfiles);
    }

    #[cfg(unix)]
    #[test]
    fn serve_names_the_folder_permissions_and_the_switch_when_it_cannot_write() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("skill", "serve-unwritable");
        let home = base.join("home");
        let client = home.join(".claude");
        std::fs::create_dir_all(&client).expect("client");
        std::fs::set_permissions(&client, std::fs::Permissions::from_mode(0o500)).expect("lock");
        let is_writable_anyway = std::fs::write(client.join("probe"), "").is_ok();
        let lines = start_serve(&home, None);
        std::fs::set_permissions(&client, std::fs::Permissions::from_mode(0o700)).expect("unlock");
        if is_writable_anyway {
            return;
        }
        assert_eq!(lines.len(), 1, "{lines:?}");
        let (_, is_warning, line) = &lines[0];
        assert!(*is_warning, "{line}");
        assert!(
            line.contains("fix the folder permissions, or run ownserp skill auto-install off"),
            "{line}"
        );
        assert!(!line.contains("--to"), "{line}");
    }

    #[test]
    fn stale_project_copies_are_reported_with_the_reinstall_command() {
        let base = scratch_folder("skill", "project-copies");
        let home = base.join("home");
        let project = base.join("project");
        std::fs::create_dir_all(&home).expect("home");
        let stale = project.join(".claude").join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(&stale).expect("stale folder");
        std::fs::write(stale.join(SKILL_FILE_NAME), "# an older copy\n").expect("stale");
        let current = project.join(".agents").join("skills").join(SKILL_NAME);
        std::fs::create_dir_all(&current).expect("current folder");
        std::fs::write(current.join(SKILL_FILE_NAME), skill_markdown()).expect("current");
        let switch_file = base.join("skill-auto-install");
        let state = skill_state_in(Some(&switch_file), Some(&home), Some(&project));
        let text = section_text(&state);
        assert!(
            text.contains(
                "claude-code (project)  holds text that ownserp has no record of writing; run ownserp skill install --tool claude-code --scope project to write this build's copy"
            ),
            "{text}"
        );
        assert!(
            text.contains("  ok       codex (project)        current\n"),
            "{text}"
        );
        assert!(!text.contains("command-code (project)"), "{text}");
        let document = state.to_json();
        let states: Vec<&str> = document["projectCopies"]
            .as_array()
            .expect("project copies")
            .iter()
            .filter_map(|row| row["state"].as_str())
            .collect();
        assert_eq!(states, ["edited", "current"]);
        assert!(state.problems().is_empty(), "{:?}", state.problems());
        let warnings = serve_report(
            &read_skill_auto_install(Some(&switch_file)),
            &home,
            Some(&project),
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let (client, is_warning, line) = &warnings[0];
        assert_eq!(*client, "claude-code");
        assert!(*is_warning, "{line}");
        assert!(
            line.contains("ownserp skill install --tool claude-code --scope project to write"),
            "{line}"
        );
        std::fs::write(&switch_file, "off\n").expect("off");
        let quiet = serve_report(
            &read_skill_auto_install(Some(&switch_file)),
            &home,
            Some(&project),
        );
        assert!(quiet.is_empty(), "{quiet:?}");
        let unreadable = project
            .join(".commandcode")
            .join("skills")
            .join(SKILL_NAME)
            .join(SKILL_FILE_NAME);
        std::fs::create_dir_all(&unreadable).expect("folder in place of the file");
        let problems = skill_state_in(None, Some(&home), Some(&project)).problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("ownserp skill install --tool command-code --scope project"),
            "{problems:?}"
        );
        assert!(project_rows(Some(&project), &project).is_empty());
        assert!(
            skill_state_in(None, Some(&project), Some(&project))
                .project_copies
                .is_empty()
        );
    }

    #[test]
    fn a_blocked_switch_file_puts_the_move_away_step_before_every_switch_command() {
        let base = scratch_folder("skill", "switch-blocked");
        let switch_file = base.join("skill-auto-install");
        std::fs::create_dir_all(&switch_file).expect("folder in place of the switch");
        let move_away = "is a folder, not the switch file; move that folder away, then run";
        let reading = read_skill_auto_install(Some(&switch_file));
        let replaced = InstallOutcome {
            file: base.join(SKILL_FILE_NAME),
            real_file: None,
            change: Change::Replaced { old_link: None },
        };
        let (_, line) = auto_install_line(ClientTool::Codex, Ok(replaced), &reading).expect("line");
        assert!(
            line.contains(&format!(
                "{move_away} ownserp skill auto-install off to stop serve"
            )),
            "{line}"
        );
        let step = serve_unwritable_step(&reading);
        assert!(
            step.contains(&format!("{move_away} ownserp skill auto-install off")),
            "{step}"
        );
        let doctor = skill_state(Some(&switch_file), None);
        let problems = doctor.problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains(&format!("{move_away} `ownserp skill auto-install on`")),
            "{problems:?}"
        );
        assert!(section_text(&doctor).contains("  failed   auto install"));
        let status = status_text(&switch_file);
        assert!(status.contains(move_away), "{status}");
        let error = switched("off", &switch_file).expect_err("blocked");
        assert!(
            error
                .to_string()
                .contains("move that folder away, then run this command again"),
            "{error}"
        );
    }
}
