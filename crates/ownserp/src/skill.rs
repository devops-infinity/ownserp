use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, Subcommand, ValueEnum};
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    ClientScope, ClientTool, SKILL_BUILD_RECORD, SKILL_FILE_NAME, SKILL_NAME, SkillAutoInstall,
    SkillAutoInstallReading, SkillCopy, auto_install_folders, client_home, inspect_skill_copy,
    is_newer_build, read_skill_auto_install, recorded_skill_build, skill_auto_install_file,
    skill_build_record, skill_markdown,
};

use crate::atomic_file::{OWNER_ONLY, write_atomically};
use crate::exit::CommandExit;
use crate::output::{emit, write_output};

const AUTO_TARGET: &str = "auto";
const NO_HOME: &str = "no absolute home folder to install into; set HOME (or USERPROFILE on Windows), or pass --to with a skills folder";
const NO_CLIENT_FOLDER: &str = ".claude, .agents, .codex, or .commandcode";
const STOP_STEP: &str = "run ownserp skill auto-install off to stop serve from rewriting it";
const NO_SWITCH_FOLDER: &str = "no absolute config folder holds the switch file; set HOME or XDG_CONFIG_HOME (APPDATA on Windows)";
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
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Named { force: bool },
    Automatic,
}

#[derive(Debug, Clone, Copy)]
struct Request<'a> {
    placement: Placement,
    dry_run: bool,
    record: Option<&'a Path>,
}

#[derive(Debug, PartialEq, Eq)]
enum InstallOutcome {
    Installed(PathBuf),
    Replaced(PathBuf),
    Unchanged(PathBuf),
    KeptNewer { file: PathBuf, build: String },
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

fn named_request<'a>(install: &InstallArgs, record: Option<&'a Path>) -> Request<'a> {
    Request {
        placement: Placement::Named {
            force: install.force,
        },
        dry_run: install.dry_run,
        record,
    }
}

fn install_report(
    target: Target,
    install: &InstallArgs,
    env: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<(Vec<String>, Option<anyhow::Error>)> {
    let skills = match target {
        Target::Auto => {
            if install.force {
                return Err(CommandExit::usage(
                    "--force applies to one named skills folder; --to auto keeps a copy that a newer build wrote",
                ));
            }
            let home = client_home(env).ok_or_else(|| CommandExit::usage(NO_HOME))?;
            return Ok(auto_lines(&home, install.dry_run));
        }
        Target::Folder(skills) => {
            let request = named_request(install, None);
            let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request)?;
            return Ok((vec![outcome.line(install.dry_run)], None));
        }
        Target::Client { tool, scope } => skills_folder(tool, &scope, env)?,
    };
    let request = named_request(install, Some(&skills));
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
            dry_run: false,
            record: None,
        },
    )
}

fn read_regular(file: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(file) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(CommandExit::usage(format!(
            "{} is a symbolic link; remove it or pass --to with another skills folder",
            file.display()
        ))),
        Ok(metadata) if !metadata.is_file() => Err(CommandExit::usage(format!(
            "{} exists and is not a regular file; remove it or pass --to with another skills folder",
            file.display()
        ))),
        Ok(_) => Ok(Some(
            std::fs::read(file).with_context(|| format!("reading {}", file.display()))?,
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(anyhow::Error::from(error).context(format!("inspecting {}", file.display())))
        }
    }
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

fn planned_outcome(
    file: &Path,
    document: &str,
    request: Request<'_>,
) -> anyhow::Result<InstallOutcome> {
    let Some(current) = read_regular(file)? else {
        return Ok(InstallOutcome::Installed(file.to_path_buf()));
    };
    if current.as_slice() == document.as_bytes() {
        return Ok(InstallOutcome::Unchanged(file.to_path_buf()));
    }
    let newer_build = request
        .record
        .and_then(|skills| recorded_skill_build(skills, &current))
        .filter(|build| is_newer_build(build));
    match (request.placement, newer_build) {
        (Placement::Automatic, Some(build)) => Ok(InstallOutcome::KeptNewer {
            file: file.to_path_buf(),
            build,
        }),
        (Placement::Automatic, None) | (Placement::Named { force: true }, _) => {
            Ok(InstallOutcome::Replaced(file.to_path_buf()))
        }
        (Placement::Named { force: false }, build) => Err(differs_refusal(file, build.as_deref())),
    }
}

fn place_skill(
    folder: &Path,
    document: &str,
    request: Request<'_>,
) -> anyhow::Result<InstallOutcome> {
    let file = folder.join(SKILL_FILE_NAME);
    let outcome = planned_outcome(&file, document, request)?;
    if request.dry_run {
        return Ok(outcome);
    }
    let wrote = matches!(
        outcome,
        InstallOutcome::Installed(_) | InstallOutcome::Replaced(_)
    );
    if wrote {
        create_folder(folder)
            .and_then(|()| write_atomically(&file, document.as_bytes(), OWNER_ONLY))
            .map_err(|error| unwritable_as_usage(error, folder))?;
    }
    if let Some(skills) = request.record
        && !matches!(outcome, InstallOutcome::KeptNewer { .. })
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
            "{} cannot be written ({error:#}); pass --to with a skills folder you can write",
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

fn auto_install(home: &Path, dry_run: bool) -> Vec<(ClientTool, anyhow::Result<InstallOutcome>)> {
    auto_install_folders(home)
        .into_iter()
        .map(|(tool, skills)| {
            let request = Request {
                placement: Placement::Automatic,
                dry_run,
                record: Some(&skills),
            };
            let outcome = place_skill(&skills.join(SKILL_NAME), skill_markdown(), request);
            (tool, outcome)
        })
        .collect()
}

fn auto_lines(home: &Path, dry_run: bool) -> (Vec<String>, Option<anyhow::Error>) {
    let outcomes = auto_install(home, dry_run);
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
            Ok(outcome) => lines.push(format!("{}: {}", tool.name(), outcome.line(dry_run))),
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
    let switch_file = skill_auto_install_file();
    for (tool, outcome) in enabled_auto_install(switch_file.as_deref(), &home) {
        log_auto_install(tool.name(), outcome);
    }
}

fn log_auto_install(client: &str, outcome: anyhow::Result<InstallOutcome>) {
    match auto_install_line(outcome) {
        Some((true, line)) => tracing::warn!(client = client, "{line}"),
        Some((false, line)) => tracing::info!(client = client, "{line}"),
        None => {}
    }
}

fn auto_install_line(outcome: anyhow::Result<InstallOutcome>) -> Option<(bool, String)> {
    match outcome {
        Ok(InstallOutcome::Installed(file)) => Some((
            false,
            format!("installed the {SKILL_NAME} skill at {}", file.display()),
        )),
        Ok(InstallOutcome::Replaced(file)) => Some((
            false,
            format!(
                "replaced the {SKILL_NAME} skill at {}, because it differed from this build; {STOP_STEP}",
                file.display()
            ),
        )),
        Ok(outcome @ InstallOutcome::KeptNewer { .. }) => Some((true, outcome.summary())),
        Ok(InstallOutcome::Unchanged(_)) => None,
        Err(error) => Some((
            true,
            format!("the {SKILL_NAME} skill was left as it is: {error:#}"),
        )),
    }
}

fn enabled_auto_install(
    switch_file: Option<&Path>,
    home: &Path,
) -> Vec<(ClientTool, anyhow::Result<InstallOutcome>)> {
    if !is_auto_install_on(switch_file) {
        return Vec::new();
    }
    auto_install(home, false)
}

fn is_auto_install_on(switch_file: Option<&Path>) -> bool {
    let Some(file) = switch_file else {
        return true;
    };
    let reading = read_skill_auto_install(file);
    if let Some(problem) = &reading.problem {
        tracing::warn!("{problem}");
    }
    reading.switch != SkillAutoInstall::Off
}

fn switch_line(action: AutoInstallAction, switch_file: Option<&Path>) -> anyhow::Result<String> {
    let Some(file) = switch_file else {
        if action == AutoInstallAction::Status {
            return Ok(format!("skill auto install: on; {NO_SWITCH_FOLDER}"));
        }
        return Err(CommandExit::usage(NO_SWITCH_FOLDER));
    };
    let (switch, line) = match action {
        AutoInstallAction::Status => return Ok(status_text(&read_skill_auto_install(file), file)),
        AutoInstallAction::On => (SkillAutoInstall::On, SWITCHED_ON),
        AutoInstallAction::Off => (SkillAutoInstall::Off, SWITCHED_OFF),
    };
    write_switch(file, switch)?;
    Ok(line.to_owned())
}

fn write_switch(file: &Path, switch: SkillAutoInstall) -> anyhow::Result<()> {
    if let Some(parent) = file.parent() {
        create_folder(parent)?;
    }
    write_atomically(file, switch.file_text().as_bytes(), OWNER_ONLY)
        .context("writing the skill auto install switch")
}

fn status_text(reading: &SkillAutoInstallReading, file: &Path) -> String {
    let text = format!(
        "skill auto install: {} [{}]",
        reading.summary(),
        file.display()
    );
    match &reading.problem {
        Some(problem) => format!("{text}\nproblem: {problem}"),
        None => text,
    }
}

#[derive(Debug)]
struct CopyRow {
    tool: ClientTool,
    file: PathBuf,
    state: Result<SkillCopy, String>,
}

#[derive(Debug)]
pub(crate) struct SkillState {
    switch: Option<(PathBuf, SkillAutoInstallReading)>,
    copies: Option<Vec<CopyRow>>,
}

pub(crate) fn current_skill_state() -> SkillState {
    skill_state(
        skill_auto_install_file().as_deref(),
        client_home(&environment_value).as_deref(),
    )
}

fn skill_state(switch_file: Option<&Path>, home: Option<&Path>) -> SkillState {
    let switch = switch_file.map(|file| (file.to_path_buf(), read_skill_auto_install(file)));
    let copies = home.map(|home| {
        ClientTool::ALL
            .into_iter()
            .filter_map(|tool| {
                let skills = tool.skills_folder(&ClientScope::User, Some(home))?;
                Some(CopyRow {
                    tool,
                    file: skills.join(SKILL_NAME).join(SKILL_FILE_NAME),
                    state: inspect_skill_copy(&skills).map_err(|error| error.to_string()),
                })
            })
            .collect()
    });
    SkillState { switch, copies }
}

fn copy_words(row: &CopyRow) -> (&'static str, String) {
    let force_step = format!(
        "serve replaces it while auto install is on, or run ownserp skill install --tool {} --force",
        row.tool.name()
    );
    match &row.state {
        Ok(SkillCopy::Missing) => ("missing", "not installed".to_owned()),
        Ok(SkillCopy::Current) => ("current", "current".to_owned()),
        Ok(SkillCopy::Differs {
            newer_build: Some(build),
        }) => (
            "newer",
            format!("written by the newer build {build}, so serve keeps it"),
        ),
        Ok(_) => ("differs", format!("differs from this build; {force_step}")),
        Err(error) => ("unreadable", format!("cannot be read ({error})")),
    }
}

impl SkillState {
    pub(crate) fn text_lines(&self) -> Vec<String> {
        let mut lines = vec!["skill:".to_owned()];
        match &self.switch {
            Some((file, reading)) => {
                lines.push(format!(
                    "  auto_install: {} [{}]",
                    reading.summary(),
                    file.display()
                ));
                if let Some(problem) = &reading.problem {
                    lines.push(format!("  auto_install problem: {problem}"));
                }
            }
            None => lines.push(format!("  auto_install: on; {NO_SWITCH_FOLDER}")),
        }
        match &self.copies {
            Some(copies) => lines.extend(copies.iter().map(|row| {
                format!(
                    "  {}: {}, at {}",
                    row.tool.name(),
                    copy_words(row).1,
                    row.file.display()
                )
            })),
            None => lines.push("  copies: not checked; HOME is not an absolute path".to_owned()),
        }
        lines
    }

    pub(crate) fn to_json(&self) -> Value {
        let (switch, file, present, problem) = match &self.switch {
            Some((file, reading)) => (
                reading.switch.as_str(),
                Some(file.display().to_string()),
                reading.is_file_present,
                reading.problem.clone(),
            ),
            None => (SkillAutoInstall::On.as_str(), None, false, None),
        };
        let copies = self.copies.as_ref().map(|copies| {
            copies
                .iter()
                .map(|row| {
                    let (state, detail) = copy_words(row);
                    json!({
                        "client": row.tool.name(),
                        "file": row.file.display().to_string(),
                        "state": state,
                        "detail": detail,
                    })
                })
                .collect::<Vec<Value>>()
        });
        json!({
            "autoInstall": switch,
            "switchFile": file,
            "switchFilePresent": present,
            "problem": problem,
            "copies": copies,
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
            let outcomes = auto_install(&home, dry_run);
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
        let (lines, failure) = auto_lines(&home, false);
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
        let (lines, failure) = auto_lines(&home, false);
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
        assert!(enabled_auto_install(Some(&switch_file), &home).is_empty());
        assert!(!file.exists());
        let status = switch_line(AutoInstallAction::Status, Some(&switch_file)).expect("status");
        assert_eq!(
            status,
            format!("skill auto install: off [{}]", switch_file.display())
        );
        switch_line(AutoInstallAction::On, Some(&switch_file)).expect("on");
        assert_eq!(enabled_auto_install(Some(&switch_file), &home).len(), 1);
        assert_eq!(
            std::fs::read_to_string(&file).expect("skill"),
            skill_markdown()
        );
        std::fs::remove_file(&switch_file).expect("remove");
        assert!(is_auto_install_on(Some(&switch_file)));
        assert!(is_auto_install_on(None));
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
}
