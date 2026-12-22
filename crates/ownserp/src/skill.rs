use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand, ValueEnum};
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    ClientScope, ClientTool, SKILL_BUILD_RECORD, SKILL_FILE_NAME, SKILL_NAME, SkillAutoInstall,
    SkillAutoInstallReading, auto_install_folders, client_home, inspect_skill_copy, is_newer_build,
    read_skill_auto_install, recorded_skill_build, skill_auto_install_file, skill_build_record,
    skill_markdown, switch_file_obstacle,
};

use crate::atomic_file::{
    OWNER_ONLY, create_private_folder, refuse_link_out_of_project, write_atomically,
};
use crate::exit::{self, CommandExit};
use crate::help_text::{JSON_HELP, OUTPUT};
use crate::output::{finish_after_print, print, report_failure, show_raw};
use crate::skill_state::{
    Decision, Placement, SkillState, Verdict, decide, project_rows, skill_state_in,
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
        long_about = "Write the agent skill into a client's skills folder. A copy that differs is replaced only with --force, and a symbolic link is never followed."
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
        help = "Replace a copy that differs",
        long_help = "Replace a copy whose text differs from the built-in skill, also one that you changed or that a newer build wrote."
    )]
    pub(crate) force: bool,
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
    switch: SkillAutoInstall,
    dry_run: bool,
    unwritable_step: &'a str,
}

impl Run<'static> {
    const fn command(switch: SkillAutoInstall, dry_run: bool) -> Self {
        Self {
            switch,
            dry_run,
            unwritable_step: COMMAND_UNWRITABLE_STEP,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Request<'a> {
    placement: Placement,
    run: Run<'a>,
    record: Option<&'a Path>,
}

#[derive(Debug, PartialEq, Eq)]
enum InstallOutcome {
    Installed(PathBuf),
    Replaced(PathBuf),
    Unchanged(PathBuf),
    KeptNewer { file: PathBuf, build: String },
    KeptEdited(PathBuf),
    Left { file: PathBuf, state: String },
    SwitchedOff(PathBuf),
}

impl InstallOutcome {
    const fn word(&self) -> &'static str {
        match self {
            Self::Installed(_) => "installed",
            Self::Replaced(_) => "replaced",
            Self::Unchanged(_) => "unchanged",
            Self::KeptNewer { .. } => "keptNewer",
            Self::KeptEdited(_) => "keptEdited",
            Self::Left { .. } => "left",
            Self::SwitchedOff(_) => "switchedOff",
        }
    }

    const fn file(&self) -> &PathBuf {
        match self {
            Self::Installed(file)
            | Self::Replaced(file)
            | Self::Unchanged(file)
            | Self::KeptNewer { file, .. }
            | Self::KeptEdited(file)
            | Self::Left { file, .. }
            | Self::SwitchedOff(file) => file,
        }
    }

    fn sentence(&self, copy: &str, dry_run: bool) -> String {
        match self {
            Self::Installed(_) if dry_run => format!("Would install {copy}."),
            Self::Replaced(_) if dry_run => format!("Would replace {copy}."),
            Self::Installed(_) => format!("Installed {copy}."),
            Self::Replaced(_) => format!("Replaced {copy}."),
            Self::Unchanged(_) => format!("Left {copy} as it is, because it is already current."),
            Self::KeptNewer { build, .. } => {
                format!("Kept {copy}, because the newer ownserp build {build} wrote it.")
            }
            Self::KeptEdited(_) => {
                format!("Kept {copy}, because it was changed by hand.")
            }
            Self::Left { state, .. } => format!("Left {copy} as it is, because it is {state}."),
            Self::SwitchedOff(_) => {
                "Skill auto install is off, so --if-enabled wrote nothing.".to_owned()
            }
        }
    }

    const fn next(&self, dry_run: bool) -> Option<&'static str> {
        match self {
            Self::Installed(_) | Self::Replaced(_) if !dry_run => Some(NEW_COPY),
            Self::KeptNewer { .. } => {
                Some("use that build, or name one client with --tool and pass --force.")
            }
            Self::KeptEdited(_) => {
                Some("name one client with --tool and pass --force to replace it.")
            }
            Self::Left { .. } => Some("remove the link to let ownserp keep a current copy there."),
            Self::SwitchedOff(_) => Some("ownserp skill auto-install on turns it on again."),
            Self::Installed(_) | Self::Replaced(_) | Self::Unchanged(_) => None,
        }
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
        let mut details = vec![Row::path("File", outcome.file())];
        details.extend(outcome.next(dry_run).map(|step| Row::new("Next", step)));
        page.change(&outcome.sentence(&self.copy(), dry_run), details);
    }

    fn to_json(&self, dry_run: bool) -> Value {
        match &self.outcome {
            Ok(outcome) => json!({
                "client": self.client,
                "file": outcome.file().display().to_string(),
                "outcome": outcome.word(),
                "detail": outcome.sentence(&self.copy(), dry_run),
            }),
            Err(error) => json!({
                "client": self.client,
                "file": Value::Null,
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

fn named_request<'a>(install: &InstallArgs, run: Run<'a>, record: Option<&'a Path>) -> Request<'a> {
    Request {
        placement: Placement::Named {
            force: install.force,
        },
        run,
        record,
    }
}

fn install_report(
    target: Target,
    install: &InstallArgs,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<Installation> {
    let run = Run::command(honored_switch(install), install.dry_run);
    let (client, record, skills) = match target {
        Target::Auto => {
            if install.force {
                return Err(CommandExit::usage(
                    "--force applies to one named skills folder; --to auto keeps a copy that a newer build wrote or that you changed",
                ));
            }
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
            refuse_link_out_of_project(&scope, &skills.join(SKILL_NAME))?;
            (Some(tool.name()), Some(skills.clone()), skills)
        }
    };
    let request = named_request(install, run, record.as_deref());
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

#[cfg(test)]
fn install_skill(folder: &Path, document: &str, force: bool) -> anyhow::Result<InstallOutcome> {
    place_skill(
        folder,
        document,
        Request {
            placement: Placement::Named { force },
            run: Run::command(SkillAutoInstall::On, false),
            record: None,
        },
    )
}

fn differs_refusal(file: &Path, newer_build: Option<&str>) -> anyhow::Error {
    CommandExit::usage(match newer_build {
        Some(build) => format!(
            "{} was written by the newer ownserp build {build}; use that build, or pass --force to replace it with this build's copy",
            file.display()
        ),
        None => format!(
            "{} already exists with different content; pass --force to replace it",
            file.display()
        ),
    })
}

fn outcome_of(
    file: &Path,
    decision: Decision,
    placement: Placement,
) -> anyhow::Result<InstallOutcome> {
    let file = file.to_path_buf();
    if decision.is_switched_off {
        return Ok(InstallOutcome::SwitchedOff(file));
    }
    match (decision.verdict, placement) {
        (Verdict::Install, _) => Ok(InstallOutcome::Installed(file)),
        (Verdict::Replace, _) => Ok(InstallOutcome::Replaced(file)),
        (Verdict::Unchanged, _) => Ok(InstallOutcome::Unchanged(file)),
        (Verdict::KeepNewer(build), _) => Ok(InstallOutcome::KeptNewer { file, build }),
        (Verdict::KeepEdited, _) => Ok(InstallOutcome::KeptEdited(file)),
        (Verdict::Leave(state), Placement::Automatic) => Ok(InstallOutcome::Left { file, state }),
        (Verdict::Leave(state), Placement::Named { .. }) => Err(CommandExit::usage(format!(
            "{} is {state}; remove it, or pass --to with another skills folder",
            file.display()
        ))),
        (Verdict::Refuse(newer_build), _) => Err(differs_refusal(&file, newer_build.as_deref())),
        (Verdict::Unreadable(error), Placement::Named { .. }) => Err(CommandExit::usage(format!(
            "{} cannot be read ({error}); move it away, or pass --to with another skills folder",
            file.display()
        ))),
        (Verdict::Unreadable(error), Placement::Automatic) => Err(CommandExit::usage(format!(
            "{} cannot be read ({error}); move it away so the next install writes a fresh copy",
            file.display()
        ))),
    }
}

fn place_skill(
    folder: &Path,
    document: &str,
    request: Request<'_>,
) -> anyhow::Result<InstallOutcome> {
    let file = folder.join(SKILL_FILE_NAME);
    let copy =
        inspect_skill_copy(folder, request.record, document).map_err(|error| error.to_string());
    let decision = decide(request.run.switch, &copy, request.placement);
    let wrote = decision.writes();
    let outcome = outcome_of(&file, decision, request.placement)?;
    if request.run.dry_run {
        return Ok(outcome);
    }
    if wrote {
        create_private_folder(folder)
            .and_then(|()| write_atomically(&file, document.as_bytes(), OWNER_ONLY))
            .map_err(|error| unwritable_as_usage(error, folder, request.run.unwritable_step))?;
    }
    if let Some(skills) = request.record
        && matches!(
            outcome,
            InstallOutcome::Installed(_)
                | InstallOutcome::Replaced(_)
                | InstallOutcome::Unchanged(_)
        )
    {
        record_build(skills, document, wrote);
    }
    Ok(outcome)
}

fn record_build(skills: &Path, document: &str, was_written: bool) {
    let recorded = recorded_skill_build(skills, document.as_bytes());
    let is_behind = recorded
        .as_deref()
        .is_none_or(|build| build != ownserp_core::VERSION && !is_newer_build(build));
    if !was_written && !is_behind {
        return;
    }
    let record = skill_build_record(document.as_bytes());
    if let Err(error) = write_atomically(
        &skills.join(SKILL_BUILD_RECORD),
        record.as_bytes(),
        OWNER_ONLY,
    ) {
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
                placement: Placement::Automatic,
                run,
                record: Some(&skills),
            };
            let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request);
            (tool, outcome)
        })
        .collect()
}

pub(crate) fn auto_install_on_serve() {
    let Some(home) = client_home(&environment_value) else {
        return;
    };
    let reading = switch_reading();
    if let Some(problem) = &reading.problem {
        tracing::warn!("{problem}");
    }
    let project = std::env::current_dir().ok();
    for (client, is_warning, line) in serve_report(&reading, &home, project.as_deref()) {
        if is_warning {
            tracing::warn!(client = client, "{line}");
        } else {
            tracing::info!(client = client, "{line}");
        }
    }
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
        switch: reading.switch,
        dry_run: false,
        unwritable_step: &unwritable_step,
    };
    auto_install(home, run)
        .into_iter()
        .filter(|(_, outcome)| !matches!(outcome, Ok(InstallOutcome::SwitchedOff(_))))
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
            auto_install_line(outcome, reading)
                .map(|(is_warning, line)| (tool.name(), is_warning, line))
        })
        .collect();
    let rows = project.map_or_else(Vec::new, |project| project_rows(Some(home), project));
    lines.extend(rows.iter().filter_map(|row| {
        let decision = row.decision(reading.switch);
        let needs_step = !decision.is_switched_off
            && matches!(
                decision.verdict,
                Verdict::Refuse(_) | Verdict::Unreadable(_)
            );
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
    outcome: anyhow::Result<InstallOutcome>,
    reading: &SkillAutoInstallReading,
) -> Option<(bool, String)> {
    match outcome {
        Ok(InstallOutcome::Installed(file)) => Some((
            false,
            format!("installed the {SKILL_NAME} skill at {}", file.display()),
        )),
        Ok(InstallOutcome::Replaced(file)) => Some((
            false,
            format!(
                "replaced the {SKILL_NAME} skill at {}, because it differed from this build; {} to stop serve from rewriting it",
                file.display(),
                reading.switch_step(SkillAutoInstall::Off)
            ),
        )),
        Ok(InstallOutcome::KeptNewer { file, build }) => Some((
            true,
            format!(
                "kept the {SKILL_NAME} skill at {}, because the newer ownserp build {build} wrote it; use that build, or pass --force to a named install to write this one",
                file.display()
            ),
        )),
        Ok(InstallOutcome::KeptEdited(file)) => Some((
            true,
            format!(
                "kept the {SKILL_NAME} skill at {}, because it was changed by hand, so it gets no update; ownserp doctor names the command that replaces it",
                file.display()
            ),
        )),
        Ok(InstallOutcome::Left { file, state }) => Some((
            false,
            format!(
                "left the {SKILL_NAME} skill at {} as it is, because it is {state}; remove it to let serve keep a current copy there",
                file.display()
            ),
        )),
        Ok(InstallOutcome::Unchanged(_) | InstallOutcome::SwitchedOff(_)) => None,
        Err(error) => Some((
            true,
            format!("the {SKILL_NAME} skill was left as it is: {error:#}"),
        )),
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
        let outcome = install_skill(&folder, "# skill\n", false).expect("install");
        let file = folder.join(SKILL_FILE_NAME);
        assert_eq!(outcome, InstallOutcome::Installed(file.clone()));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "# skill\n");
        assert_eq!(leftover_temporaries(&folder), 0);
        assert_eq!(outcome.file(), &file);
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
    fn a_folder_that_cannot_be_written_names_the_to_flag() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("skill", "read-only");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o500)).expect("lock");
        let is_writable_anyway = std::fs::write(base.join("probe"), "").is_ok();
        let folder = base.join("skills").join("ownserp");
        let outcome = install_skill(&folder, "# skill\n", false);
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("unlock");
        if is_writable_anyway {
            return;
        }
        let error = outcome.expect_err("refused");
        assert!(error.to_string().contains("--to"), "{error}");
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
        let parsed =
            Probe::try_parse_from(["probe", "install", "--to", "/tmp/x", "--force", "--dry-run"])
                .expect("parse");
        match parsed.command {
            SkillCommand::Install(install) => {
                assert_eq!(install.to, Some(PathBuf::from("/tmp/x")));
                assert!(install.force);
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
    fn a_copy_a_newer_build_wrote_is_kept_by_auto_install_and_refused_without_force() {
        let home = scratch_folder("skill", "newer-build");
        std::fs::create_dir(home.join(".claude")).expect("claude");
        let skills = home.join(".claude").join("skills");
        let file = newer_copy(&skills);
        for dry_run in [true, false] {
            let outcomes = auto_install(&home, Run::command(SkillAutoInstall::On, dry_run));
            assert_eq!(outcomes.len(), 1);
            for (_, outcome) in outcomes {
                assert!(matches!(
                    outcome.expect("kept"),
                    InstallOutcome::KeptNewer { build, .. } if build == "9999.0.0"
                ));
            }
        }
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            "# a skill from a newer build\n"
        );
        let install = install_args(&["--tool", "claude-code"]);
        let target = target_of(&install).expect("target");
        let error = install_report(target, &install, &home_env(&home)).expect_err("refused");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        assert!(
            error.to_string().contains("newer ownserp build 9999.0.0"),
            "{error}"
        );
        let forced = install_args(&["--tool", "claude-code", "--force"]);
        let target = target_of(&forced).expect("target");
        install_report(target, &forced, &home_env(&home)).expect("forced");
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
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
    fn a_copy_changed_by_hand_is_kept_by_auto_install_until_force_replaces_it() {
        let home = scratch_folder("skill", "edited-kept");
        std::fs::create_dir(home.join(".claude")).expect("claude");
        assert!(auto_into(&home).result().is_ok());
        let file = home
            .join(".claude")
            .join("skills")
            .join("ownserp")
            .join(SKILL_FILE_NAME);
        std::fs::write(&file, "# my own words\n").expect("edit");
        let kept = auto_into(&home);
        assert_eq!(kept.to_json()["copies"][0]["outcome"], "keptEdited");
        assert!(
            text_of(&kept).contains("changed by hand"),
            "{}",
            text_of(&kept)
        );
        let switch_file = home.join("skill-auto-install");
        let lines = serve_report(&read_skill_auto_install(Some(&switch_file)), &home, None);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].1, "a kept edit is a warning");
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            "# my own words\n"
        );
        let forced = install_args(&["--tool", "claude-code", "--force"]);
        let target = target_of(&forced).expect("target");
        install_report(target, &forced, &home_env(&home)).expect("forced");
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
        assert_eq!(
            auto_into(&home).to_json()["copies"][0]["outcome"],
            "unchanged"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_client_folder_is_left_alone_by_every_placement() {
        let base = scratch_folder("skill", "linked-folder");
        let home = base.join("home");
        let dotfiles = base.join("dotfiles");
        let theirs = dotfiles.join("ownserp").join(SKILL_FILE_NAME);
        std::fs::create_dir_all(home.join(".claude")).expect("client");
        std::fs::create_dir_all(dotfiles.join("ownserp")).expect("dotfiles");
        std::fs::write(&theirs, "# theirs\n").expect("seed");
        std::os::unix::fs::symlink(&dotfiles, home.join(".claude").join("skills")).expect("link");
        let left = auto_into(&home);
        assert_eq!(left.to_json()["copies"][0]["outcome"], "left");
        assert!(
            text_of(&left).contains("symbolic link"),
            "{}",
            text_of(&left)
        );
        let forced = install_args(&["--tool", "claude-code", "--force"]);
        let target = target_of(&forced).expect("target");
        let error = install_report(target, &forced, &home_env(&home)).expect_err("refused");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        assert_eq!(
            std::fs::read_to_string(&theirs).expect("theirs"),
            "# theirs\n"
        );
        assert!(!dotfiles.join(SKILL_BUILD_RECORD).exists());
    }

    #[test]
    fn every_install_outcome_has_its_page() {
        let file = || PathBuf::from("/home/sam/.claude/skills/ownserp/SKILL.md");
        let outcomes = [
            InstallOutcome::Installed(file()),
            InstallOutcome::Replaced(file()),
            InstallOutcome::Unchanged(file()),
            InstallOutcome::KeptNewer {
                file: file(),
                build: "9.0.0".to_owned(),
            },
            InstallOutcome::KeptEdited(file()),
            InstallOutcome::Left {
                file: file(),
                state: "a symbolic link, which ownserp leaves alone".to_owned(),
            },
            InstallOutcome::SwitchedOff(file()),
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
    fn one_decision_covers_every_switch_copy_placement_and_force() {
        let build = || "9999.0.0".to_owned();
        let link = || SkillCopy::Link {
            path: PathBuf::from("skills"),
        };
        let differs = |newer_build, is_edited| {
            Ok(SkillCopy::Differs {
                newer_build,
                is_edited,
            })
        };
        let copies: [CopyState; 7] = [
            Err("boom".to_owned()),
            Ok(SkillCopy::Missing),
            Ok(SkillCopy::Current),
            differs(None, false),
            differs(None, true),
            differs(Some(build()), false),
            Ok(link()),
        ];
        let placements = [
            Placement::Named { force: false },
            Placement::Named { force: true },
            Placement::Automatic,
        ];
        let unreadable = || Verdict::Unreadable("boom".to_owned());
        let leave = || Verdict::Leave(link().describe());
        let expected: [[Verdict; 3]; 7] = [
            [unreadable(), unreadable(), unreadable()],
            [Verdict::Install, Verdict::Install, Verdict::Install],
            [Verdict::Unchanged, Verdict::Unchanged, Verdict::Unchanged],
            [Verdict::Refuse(None), Verdict::Replace, Verdict::Replace],
            [Verdict::Refuse(None), Verdict::Replace, Verdict::KeepEdited],
            [
                Verdict::Refuse(Some(build())),
                Verdict::Replace,
                Verdict::KeepNewer(build()),
            ],
            [leave(), leave(), leave()],
        ];
        for switch in [SkillAutoInstall::On, SkillAutoInstall::Off] {
            for (copy, verdicts) in copies.iter().zip(&expected) {
                for (placement, verdict) in placements.iter().zip(verdicts) {
                    check_decision(switch, copy, *placement, verdict);
                }
            }
        }
    }

    fn is_refused(placement: Placement, verdict: &Verdict) -> bool {
        match placement {
            Placement::Automatic => matches!(verdict, Verdict::Unreadable(_)),
            Placement::Named { .. } => matches!(
                verdict,
                Verdict::Refuse(_) | Verdict::Leave(_) | Verdict::Unreadable(_)
            ),
        }
    }

    fn check_decision(
        switch: SkillAutoInstall,
        copy: &CopyState,
        placement: Placement,
        verdict: &Verdict,
    ) {
        let case = format!("{switch:?} {copy:?} {placement:?}");
        let is_off = switch == SkillAutoInstall::Off;
        let decision = decide(switch, copy, placement);
        assert_eq!(
            decision,
            Decision {
                verdict: verdict.clone(),
                is_switched_off: is_off,
            },
            "{case}"
        );
        assert_eq!(
            decision.writes(),
            !is_off && matches!(verdict, Verdict::Install | Verdict::Replace),
            "{case}"
        );
        let file = Path::new("skills").join(SKILL_NAME).join(SKILL_FILE_NAME);
        let is_refusal = !is_off && is_refused(placement, verdict);
        match outcome_of(&file, decision.clone(), placement) {
            Ok(InstallOutcome::SwitchedOff(path)) => assert!(is_off && path == file, "{case}"),
            Ok(placed) => assert!(!is_off && !is_refusal, "{case}: {placed:?}"),
            Err(error) => {
                assert!(is_refusal, "{case}: {error:#}");
                assert_eq!(usage_code(&error), Some(exit::USAGE), "{case}");
            }
        }
        for scope in [CopyScope::User, CopyScope::Project] {
            let row = CopyRow {
                tool: ClientTool::Codex,
                scope,
                file: file.clone(),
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
    fn a_project_install_refuses_a_linked_skills_folder_and_writes_nothing_outside() {
        let base = scratch_folder("skill", "project-linked-skills");
        let home = base.join("home");
        let project = base.join("project");
        let outside = base.join("outside");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(project.join(".claude")).expect("client folder");
        std::fs::create_dir_all(&outside).expect("outside");
        std::os::unix::fs::symlink(&outside, project.join(".claude").join("skills")).expect("link");
        let target = Target::Client {
            tool: ClientTool::ClaudeCode,
            scope: ClientScope::Project(project.clone()),
        };
        let error =
            install_report(target, &install_args(&[]), &home_env(&home)).expect_err("refused");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "the install wrote through the link"
        );
        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_copy_is_left_alone_and_every_surface_says_so() {
        let base = scratch_folder("skill", "linked-copy");
        let home = base.join("home");
        let skills = home.join(".claude").join("skills");
        std::fs::create_dir_all(skills.join(SKILL_NAME)).expect("folder");
        let dotfiles = base.join("dotfiles.md");
        std::fs::write(&dotfiles, "# my own skill\n").expect("dotfiles");
        let file = skills.join(SKILL_NAME).join(SKILL_FILE_NAME);
        std::os::unix::fs::symlink(&dotfiles, &file).expect("link");
        let switch_file = base.join("skill-auto-install");
        let lines = serve_report(&read_skill_auto_install(Some(&switch_file)), &home, None);
        assert_eq!(lines.len(), 1, "{lines:?}");
        let (client, is_warning, line) = &lines[0];
        assert_eq!(*client, "claude-code");
        assert!(!*is_warning, "{line}");
        assert!(
            line.contains("is a symbolic link, which ownserp leaves alone"),
            "{line}"
        );
        let left = text_of(&auto_into(&home));
        assert!(
            left.starts_with("Left the claude-code copy of the ownserp skill as it is"),
            "{left}"
        );
        let state = skill_state(Some(&switch_file), Some(&home));
        let text = section_text(&state);
        assert!(
            text.contains(
                "a symbolic link, which ownserp leaves alone; remove it, then run ownserp skill install --tool claude-code to replace it"
            ),
            "{text}"
        );
        assert_eq!(state.to_json()["copies"][0]["state"], "link");
        assert!(state.problems().is_empty(), "{:?}", state.problems());
        let install = install_args(&["--tool", "claude-code", "--force"]);
        let target = target_of(&install).expect("target");
        let error = install_report(target, &install, &home_env(&home)).expect_err("refused");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
        assert!(error.to_string().contains("symbolic link"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&dotfiles).expect("dotfiles"),
            "# my own skill\n"
        );
        assert!(
            std::fs::symlink_metadata(&file)
                .expect("link")
                .file_type()
                .is_symlink()
        );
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
        let reading = read_skill_auto_install(Some(&base.join("skill-auto-install")));
        let lines = serve_report(&reading, &home, None);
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
                "claude-code (project)  differs from this build; run ownserp skill install --tool claude-code --scope project --force"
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
        assert_eq!(states, ["differs", "current"]);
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
            line.contains("ownserp skill install --tool claude-code --scope project --force"),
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
        let replaced = InstallOutcome::Replaced(base.join(SKILL_FILE_NAME));
        let (_, line) = auto_install_line(Ok(replaced), &reading).expect("line");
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
