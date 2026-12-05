use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand, ValueEnum};
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    ClientScope, ClientTool, SKILL_BUILD_RECORD, SKILL_FILE_NAME, SKILL_NAME, SkillAutoInstall,
    SkillAutoInstallReading, SkillCopy, auto_install_folders, client_home, inspect_skill_copy,
    is_newer_build, read_skill_auto_install, recorded_skill_build, skill_auto_install_file,
    skill_build_record, skill_markdown, switch_file_obstacle,
};

use crate::atomic_file::{OWNER_ONLY, write_atomically};
use crate::exit::CommandExit;
use crate::output::{emit, write_output};

const AUTO_TARGET: &str = "auto";
const NO_HOME: &str = "no absolute home folder to install into; set HOME (or USERPROFILE on Windows), or pass --to with a skills folder";
const NO_CLIENT_FOLDER: &str = ".claude, .agents, .codex, or .commandcode";
const COMMAND_UNWRITABLE_STEP: &str = "pass --to with a skills folder you can write";
const SWITCHED_ON: &str = "skill auto install is on: serve installs or refreshes the ownserp skill in each client folder under the home folder";
const SWITCHED_OFF: &str = "skill auto install is off: serve leaves the ownserp skill as it is; run ownserp skill auto-install on to turn it on again";

#[derive(Debug, Args)]
pub(crate) struct SkillArgs {
    #[command(subcommand)]
    pub(crate) command: SkillCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SkillCommand {
    #[command(about = "Print the built-in agent skill file")]
    Show,
    #[command(about = "Write the built-in agent skill file into a client's skills folder")]
    Install(InstallArgs),
    #[command(about = "Turn on or off the skill install that serve runs at startup, or show it")]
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
        help = "Client whose skills folder receives the skill [default: claude-code]"
    )]
    pub(crate) tool: Option<ToolChoice>,
    #[arg(
        long,
        value_enum,
        value_name = "SCOPE",
        conflicts_with = "to",
        help = "The client's skills folder under the home folder (user) or the current folder (project) [default: user]"
    )]
    pub(crate) scope: Option<ScopeChoice>,
    #[arg(
        long,
        value_name = "auto|PATH",
        help = "Skills folder to write ownserp/SKILL.md into, or auto for every client folder under the home folder"
    )]
    pub(crate) to: Option<PathBuf>,
    #[arg(long, help = "Print what would be written and write nothing")]
    pub(crate) dry_run: bool,
    #[arg(
        long,
        help = "Replace an existing SKILL.md whose content differs from the built-in file"
    )]
    pub(crate) force: bool,
    #[arg(
        long,
        help = "Write nothing while ownserp skill auto-install off is set, as serve does"
    )]
    pub(crate) if_enabled: bool,
}

#[derive(Debug, Args)]
pub(crate) struct AutoInstallArgs {
    #[command(subcommand)]
    pub(crate) action: AutoInstallAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub(crate) enum AutoInstallAction {
    #[command(about = "Let serve install or refresh the skill in each client folder it finds")]
    On,
    #[command(about = "Stop serve from writing the skill")]
    Off,
    #[command(about = "Show the switch and the file that holds it")]
    Status {
        #[arg(long, help = crate::cli::JSON_HELP)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Named { force: bool },
    Automatic,
}

type CopyState = Result<SkillCopy, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    Install,
    Replace,
    Unchanged,
    KeepNewer(String),
    Leave(String),
    Refuse(Option<String>),
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Decision {
    verdict: Verdict,
    is_switched_off: bool,
}

impl Decision {
    const fn writes(&self) -> bool {
        !self.is_switched_off && matches!(self.verdict, Verdict::Install | Verdict::Replace)
    }
}

fn decide(switch: SkillAutoInstall, copy: &CopyState, placement: Placement) -> Decision {
    let verdict = match (copy, placement) {
        (Err(error), _) => Verdict::Unreadable(error.clone()),
        (Ok(SkillCopy::Missing), _) => Verdict::Install,
        (Ok(SkillCopy::Current), _) => Verdict::Unchanged,
        (
            Ok(SkillCopy::Differs {
                newer_build: Some(build),
            }),
            Placement::Automatic,
        ) => Verdict::KeepNewer(build.clone()),
        (
            Ok(SkillCopy::Differs { .. }),
            Placement::Automatic | Placement::Named { force: true },
        ) => Verdict::Replace,
        (Ok(SkillCopy::Differs { newer_build }), Placement::Named { force: false }) => {
            Verdict::Refuse(newer_build.clone())
        }
        (Ok(other), _) => Verdict::Leave(other.describe()),
    };
    Decision {
        verdict,
        is_switched_off: switch == SkillAutoInstall::Off,
    }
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
    Left { file: PathBuf, state: String },
    SwitchedOff(PathBuf),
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
            Self::KeptNewer { file, build } => format!(
                "kept the {SKILL_NAME} skill at {}, because the newer ownserp build {build} wrote it; use that build, or pass --force to a named install to write this one",
                file.display()
            ),
            Self::Left { file, state } => format!(
                "left {} as it is, because it is {state}; remove it to let ownserp keep a current copy there",
                file.display()
            ),
            Self::SwitchedOff(path) => format!(
                "skill auto install is off, so --if-enabled wrote nothing to {}; run ownserp skill auto-install on to turn it on again",
                path.display()
            ),
        }
    }

    fn line(&self, dry_run: bool) -> String {
        match (self, dry_run) {
            (Self::Installed(path), true) => format!(
                "dry run: would install the {SKILL_NAME} skill at {}",
                path.display()
            ),
            (Self::Replaced(path), true) => format!(
                "dry run: would replace the {SKILL_NAME} skill at {}",
                path.display()
            ),
            _ => self.summary(),
        }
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
        SkillCommand::Show => write_output(io::stdout().lock(), skill_markdown().as_bytes()),
        SkillCommand::Install(install) => {
            let target = target_of(&install)?;
            let (lines, failure) = install_report(target, &install, &environment_value)?;
            for line in &lines {
                emit(line)?;
            }
            failure.map_or(Ok(()), Err)
        }
        SkillCommand::AutoInstall(AutoInstallArgs {
            action: AutoInstallAction::Status { json: true },
        }) => {
            let document = status_json(skill_auto_install_file().as_deref());
            crate::output::print(true, &document, &[])?;
            Ok(())
        }
        SkillCommand::AutoInstall(switch) => {
            let line = switch_line(switch.action, skill_auto_install_file().as_deref())?;
            emit(&line)?;
            Ok(())
        }
    }
}

fn environment_value(name: &str) -> Option<String> {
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
) -> anyhow::Result<(Vec<String>, Option<anyhow::Error>)> {
    let run = Run::command(honored_switch(install), install.dry_run);
    let skills = match target {
        Target::Auto => {
            if install.force {
                return Err(CommandExit::usage(
                    "--force applies to one named skills folder; --to auto keeps a copy that a newer build wrote",
                ));
            }
            let home = client_home(env).ok_or_else(|| CommandExit::usage(NO_HOME))?;
            return Ok(auto_lines(&home, run));
        }
        Target::Folder(skills) => {
            let request = named_request(install, run, None);
            let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request)?;
            return Ok((vec![outcome.line(install.dry_run)], None));
        }
        Target::Client { tool, scope } => skills_folder(tool, &scope, env)?,
    };
    let request = named_request(install, run, Some(&skills));
    let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request)?;
    Ok((vec![outcome.line(install.dry_run)], None))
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
        create_folder(folder)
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

fn record_build(skills: &Path, document: &str, wrote: bool) {
    let recorded = recorded_skill_build(skills, document.as_bytes());
    let is_behind = recorded
        .as_deref()
        .is_none_or(|build| build != ownserp_core::VERSION && !is_newer_build(build));
    if !wrote && !is_behind {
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

fn create_folder(folder: &Path) -> anyhow::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(folder)
        .with_context(|| format!("creating {}", folder.display()))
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

fn auto_lines(home: &Path, run: Run<'_>) -> (Vec<String>, Option<anyhow::Error>) {
    let outcomes = auto_install(home, run);
    if outcomes.is_empty() {
        let line = format!(
            "no client folder ({NO_CLIENT_FOLDER}) under {}, so nothing was written; pass --tool or --to <folder> to pick one",
            home.display()
        );
        return (vec![line], None);
    }
    let mut lines = Vec::new();
    let mut failure = None;
    for (tool, outcome) in outcomes {
        match outcome {
            Ok(outcome) => lines.push(format!("{}: {}", tool.name(), outcome.line(run.dry_run))),
            Err(error) => {
                lines.push(format!("{}: left as it is: {error:#}", tool.name()));
                failure.get_or_insert(error);
            }
        }
    }
    (lines, failure)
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
        Ok(outcome @ InstallOutcome::KeptNewer { .. }) => Some((true, outcome.summary())),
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

fn switch_line(action: AutoInstallAction, switch_file: Option<&Path>) -> anyhow::Result<String> {
    let reading = read_skill_auto_install(switch_file);
    let (switch, line) = match action {
        AutoInstallAction::Status { .. } => return Ok(status_text(&reading)),
        AutoInstallAction::On => (SkillAutoInstall::On, SWITCHED_ON),
        AutoInstallAction::Off => (SkillAutoInstall::Off, SWITCHED_OFF),
    };
    let Some(file) = reading.file.as_deref() else {
        return Err(CommandExit::usage(
            reading.unavailable().unwrap_or_default(),
        ));
    };
    write_switch(file, switch)?;
    Ok(line.to_owned())
}

fn write_switch(file: &Path, switch: SkillAutoInstall) -> anyhow::Result<()> {
    if let Some(obstacle) = switch_file_obstacle(file) {
        return Err(CommandExit::error(
            crate::exit::FAILURE,
            format!("{obstacle}, then run this command again"),
        ));
    }
    if let Some(parent) = file.parent() {
        create_folder(parent)?;
    }
    write_atomically(file, switch.file_text().as_bytes(), OWNER_ONLY)
        .context("writing the skill auto install switch")
}

fn status_json(switch_file: Option<&Path>) -> Value {
    let reading = read_skill_auto_install(switch_file);
    json!({
        "switch": reading.switch.as_str(),
        "switchFile": reading.file.as_ref().map(|file| file.display().to_string()),
        "switchFilePresent": reading.is_file_present,
        "problem": reading.problem.clone().or_else(|| reading.unavailable().map(str::to_owned)),
    })
}

fn status_text(reading: &SkillAutoInstallReading) -> String {
    let text = format!("skill auto install: {}", reading.describe());
    match &reading.problem {
        Some(problem) => format!("{text}\nproblem: {problem}"),
        None => text,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyScope {
    User,
    Project,
}

#[derive(Debug)]
struct CopyRow {
    tool: ClientTool,
    scope: CopyScope,
    file: PathBuf,
    state: CopyState,
}

impl CopyRow {
    fn inspect(tool: ClientTool, scope: CopyScope, skills: &Path) -> Self {
        let folder = skills.join(SKILL_NAME);
        Self {
            tool,
            scope,
            file: folder.join(SKILL_FILE_NAME),
            state: inspect_skill_copy(&folder, Some(skills), skill_markdown())
                .map_err(|error| error.to_string()),
        }
    }

    const fn placement(&self) -> Placement {
        match self.scope {
            CopyScope::User => Placement::Automatic,
            CopyScope::Project => Placement::Named { force: false },
        }
    }

    fn decision(&self, switch: SkillAutoInstall) -> Decision {
        decide(switch, &self.state, self.placement())
    }

    fn install_command(&self) -> String {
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

    fn text(&self, decision: &Decision) -> String {
        let head = match &self.state {
            Ok(copy) => copy.describe(),
            Err(error) => format!("cannot be read ({error})"),
        };
        let command = self.install_command();
        let step = match &decision.verdict {
            Verdict::Install | Verdict::Unchanged | Verdict::Unreadable(_) => return head,
            Verdict::Replace => {
                format!("serve replaces it while auto install is on, or run {command} --force")
            }
            Verdict::KeepNewer(_) => "serve keeps it".to_owned(),
            Verdict::Leave(_) => format!("remove it, then run {command} to replace it"),
            Verdict::Refuse(Some(_)) => format!("use that build, or run {command} --force"),
            Verdict::Refuse(None) => format!("run {command} --force"),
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

    fn to_json(&self, switch: SkillAutoInstall) -> Value {
        json!({
            "client": self.tool.name(),
            "file": self.file.display().to_string(),
            "state": self.state_word(),
            "detail": self.text(&self.decision(switch)),
        })
    }
}

#[derive(Debug)]
pub(crate) struct SkillState {
    switch: SkillAutoInstallReading,
    copies: Option<Vec<CopyRow>>,
    project_copies: Vec<CopyRow>,
}

pub(crate) fn current_skill_state() -> SkillState {
    skill_state_in(
        skill_auto_install_file().as_deref(),
        client_home(&environment_value).as_deref(),
        std::env::current_dir().ok().as_deref(),
    )
}

#[cfg(test)]
fn skill_state(switch_file: Option<&Path>, home: Option<&Path>) -> SkillState {
    skill_state_in(switch_file, home, None)
}

fn skill_state_in(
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

fn project_rows(home: Option<&Path>, project: &Path) -> Vec<CopyRow> {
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

    pub(crate) fn text_lines(&self) -> Vec<String> {
        let mut lines = vec![
            "skill:".to_owned(),
            format!("  auto_install: {}", self.switch.describe()),
        ];
        if let Some(problem) = &self.switch.problem {
            lines.push(format!("  auto_install problem: {problem}"));
        }
        if self.copies.is_none() {
            lines.push("  copies: not checked; HOME is not an absolute path".to_owned());
        }
        lines.extend(self.rows().map(|row| {
            format!(
                "  {}: {}, at {}",
                row.label(),
                row.text(&row.decision(self.switch.switch)),
                row.file.display()
            )
        }));
        lines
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

    fn home_env(home: &Path) -> impl Fn(&str) -> Option<String> {
        let map = BTreeMap::from([("HOME", home.display().to_string())]);
        move |name: &str| map.get(name).cloned()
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

    fn newer_copy(skills: &Path) -> PathBuf {
        let file = skills.join(SKILL_NAME).join(SKILL_FILE_NAME);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
        let text = "# a skill from a newer build\n";
        std::fs::write(&file, text).expect("newer");
        let record =
            skill_build_record(text.as_bytes()).replacen(ownserp_core::VERSION, "9999.0.0", 1);
        std::fs::write(skills.join(SKILL_BUILD_RECORD), record).expect("record");
        file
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
    fn a_folder_that_cannot_be_written_names_the_to_flag() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch_folder("skill", "read-only");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o500)).expect("lock");
        let folder = base.join("skills").join("ownserp");
        let error = install_skill(&folder, "# skill\n", false).expect_err("refused");
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("unlock");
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
                action: AutoInstallAction::Off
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
        let (lines, _) = install_report(target, &install, &home_env(&home)).expect("install");
        let skills = home.join(".agents").join("skills");
        let file = skills.join("ownserp").join(SKILL_FILE_NAME);
        assert_eq!(
            lines,
            [format!("installed the ownserp skill at {}", file.display())]
        );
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
                let (planned, _) =
                    install_report(target, &install, &home_env(&home)).expect("plan");
                assert_eq!(
                    planned,
                    [format!(
                        "dry run: would install the ownserp skill at {}",
                        file.display()
                    )]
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
        let (lines, failure) = auto_lines(&home, Run::command(SkillAutoInstall::On, false));
        assert!(failure.is_none());
        assert!(
            lines
                .iter()
                .all(|line| line.contains("nothing was written")),
            "{lines:?}"
        );
        std::fs::create_dir(home.join(".codex")).expect("codex");
        let file = home
            .join(".agents")
            .join("skills")
            .join("ownserp")
            .join(SKILL_FILE_NAME);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("folder");
        std::fs::write(&file, "# an older copy\n").expect("stale");
        let (lines, failure) = auto_lines(&home, Run::command(SkillAutoInstall::On, false));
        assert!(failure.is_none());
        assert_eq!(
            lines,
            [format!(
                "codex: replaced the ownserp skill at {}",
                file.display()
            )]
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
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
        let off = switch_line(AutoInstallAction::Off, Some(&switch_file)).expect("off");
        assert!(off.starts_with("skill auto install is off"), "{off}");
        assert!(
            enabled_auto_install(&read_skill_auto_install(Some(&switch_file)), &home).is_empty()
        );
        assert!(!file.exists());
        let status = switch_line(
            AutoInstallAction::Status { json: false },
            Some(&switch_file),
        )
        .expect("status");
        assert_eq!(
            status,
            format!("skill auto install: off [{}]", switch_file.display())
        );
        let document = status_json(Some(&switch_file));
        assert_eq!(document["switch"], "off");
        assert_eq!(document["switchFilePresent"], true);
        assert_eq!(document["problem"], Value::Null);
        assert_eq!(status_json(None)["switchFile"], Value::Null);
        switch_line(AutoInstallAction::On, Some(&switch_file)).expect("on");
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
        let error = switch_line(AutoInstallAction::Off, None).expect_err("no folder");
        assert_eq!(usage_code(&error), Some(exit::USAGE));
    }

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
        let text = state.text_lines().join("\n");
        assert!(text.starts_with("skill:\n  auto_install: off ["), "{text}");
        assert!(text.contains("  claude-code: current, at "), "{text}");
        assert!(
            text.contains("  codex: written by the newer build 9999.0.0"),
            "{text}"
        );
        assert!(
            text.contains("  command-code: differs from this build; serve replaces it"),
            "{text}"
        );
        assert!(text.contains("--tool command-code --force"), "{text}");
        let document = state.to_json();
        assert_eq!(document["autoInstall"], "off");
        assert_eq!(document["switchFilePresent"], true);
        let states: Vec<&str> = document["copies"]
            .as_array()
            .expect("copies")
            .iter()
            .filter_map(|row| row["state"].as_str())
            .collect();
        assert_eq!(states, ["current", "newer", "differs"]);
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
        let missing = skill_state(None, Some(&base.join("empty-home")));
        assert!(
            missing
                .text_lines()
                .join("\n")
                .contains("codex: not installed")
        );
        let no_home = skill_state(None, None).text_lines().join("\n");
        assert!(no_home.contains("copies: not checked"), "{no_home}");
    }

    #[test]
    fn one_decision_covers_every_switch_copy_placement_and_force() {
        let build = || "9999.0.0".to_owned();
        let copies: [CopyState; 6] = [
            Err("boom".to_owned()),
            Ok(SkillCopy::Missing),
            Ok(SkillCopy::Current),
            Ok(SkillCopy::Differs { newer_build: None }),
            Ok(SkillCopy::Differs {
                newer_build: Some(build()),
            }),
            Ok(SkillCopy::Link),
        ];
        let placements = [
            Placement::Named { force: false },
            Placement::Named { force: true },
            Placement::Automatic,
        ];
        let unreadable = || Verdict::Unreadable("boom".to_owned());
        let leave = || Verdict::Leave(SkillCopy::Link.describe());
        let expected: [[Verdict; 3]; 6] = [
            [unreadable(), unreadable(), unreadable()],
            [Verdict::Install, Verdict::Install, Verdict::Install],
            [Verdict::Unchanged, Verdict::Unchanged, Verdict::Unchanged],
            [Verdict::Refuse(None), Verdict::Replace, Verdict::Replace],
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
        let refused = !is_off && is_refused(placement, verdict);
        match outcome_of(&file, decision.clone(), placement) {
            Ok(InstallOutcome::SwitchedOff(path)) => assert!(is_off && path == file, "{case}"),
            Ok(placed) => assert!(!is_off && !refused, "{case}: {placed:?}"),
            Err(error) => {
                assert!(refused, "{case}: {error:#}");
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
        let (lines, failure) = auto_lines(&home, Run::command(SkillAutoInstall::On, false));
        assert!(failure.is_none(), "{lines:?}");
        assert!(lines[0].starts_with("claude-code: left "), "{lines:?}");
        let state = skill_state(Some(&switch_file), Some(&home));
        let text = state.text_lines().join("\n");
        assert!(
            text.contains(&format!(
                "  claude-code: a symbolic link, which ownserp leaves alone; remove it, then run ownserp skill install --tool claude-code to replace it, at {}",
                file.display()
            )),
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
        let reading = read_skill_auto_install(Some(&base.join("skill-auto-install")));
        let lines = serve_report(&reading, &home, None);
        std::fs::set_permissions(&client, std::fs::Permissions::from_mode(0o700)).expect("unlock");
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
        let text = state.text_lines().join("\n");
        assert!(
            text.contains(&format!(
                "  claude-code (project): differs from this build; run ownserp skill install --tool claude-code --scope project --force, at {}",
                stale.join(SKILL_FILE_NAME).display()
            )),
            "{text}"
        );
        assert!(text.contains("  codex (project): current, at "), "{text}");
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
        let text = doctor.text_lines().join("\n");
        assert!(
            text.contains(&format!(
                "  auto_install problem: {}",
                switch_file.display()
            )),
            "{text}"
        );
        assert!(text.contains(move_away), "{text}");
        let status = switch_line(
            AutoInstallAction::Status { json: false },
            Some(&switch_file),
        )
        .expect("status");
        assert!(status.contains(move_away), "{status}");
        let error = switch_line(AutoInstallAction::Off, Some(&switch_file)).expect_err("blocked");
        assert!(
            error
                .to_string()
                .contains("move that folder away, then run this command again"),
            "{error}"
        );
    }
}
