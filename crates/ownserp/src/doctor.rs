use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    AccountProbe, ApiKeySource, CancellationToken, HealthProbe, Ledger, LedgerCheck, LedgerState,
    Overrides, ReservationState, SerperClient, SettingRow, Settings, TokenStatus, TokenStore,
    ledger_file_path, rfc3339, unix_now,
};

use crate::audit::{ledger_flag, scoped};
use crate::cli::DoctorArgs;
use crate::exit::{self, CommandExit};
use crate::output::{
    as_sentence, commands_in, finish_after_print, plural, print, problem_from,
    removed_variables_warning,
};
use crate::runtime;
use crate::ui::{self, Check, Page, Problem, Section, Status};

const LARGE_LEDGER_BYTES: u64 = 64 * 1024 * 1024;
const EXPIRY_WARNING_SECS: u64 = 7 * 86_400;

const fn key_rejected(account: &AccountProbe) -> bool {
    matches!(
        account,
        AccountProbe::Answered {
            status: 401 | 403,
            ..
        }
    )
}

const fn reported_credits(account: &AccountProbe) -> Option<u64> {
    match account {
        AccountProbe::Answered { credits, .. } if !key_rejected(account) => *credits,
        _ => None,
    }
}

const HEALTH_ROUTE: &str = "api.serper.dev/health";
const DASHBOARD_URL: &str = "https://serper.dev/dashboard";

fn health_check(health: &HealthProbe) -> Check {
    let (status, value) = match health {
        HealthProbe::Answered(body) => {
            let word = body
                .get("status")
                .and_then(Value::as_str)
                .map_or_else(|| body.to_string(), str::to_owned);
            (Status::Ok, format!("{HEALTH_ROUTE} answered {word}"))
        }
        HealthProbe::Rejected { status } => {
            (Status::Failed, format!("{HEALTH_ROUTE} answered {status}"))
        }
        HealthProbe::Failed { reason } => (
            Status::Failed,
            format!("no answer from {HEALTH_ROUTE} ({reason})"),
        ),
        _ => (Status::Failed, format!("no answer from {HEALTH_ROUTE}")),
    };
    Check {
        status,
        name: "Serper API".to_owned(),
        value,
    }
}

fn unread_balance(account: &AccountProbe) -> Option<String> {
    match account {
        AccountProbe::Answered {
            status,
            credits: None,
        } if !key_rejected(account) => {
            Some(format!("GET /account answered {status} without a balance"))
        }
        AccountProbe::Failed { reason } => Some(format!("GET /account failed ({reason})")),
        _ => None,
    }
}

fn account_check(account: &AccountProbe) -> Check {
    let (status, value) = match account {
        AccountProbe::Answered { status, .. } if key_rejected(account) => (
            Status::Failed,
            format!("the key was rejected (HTTP {status})"),
        ),
        AccountProbe::Answered {
            credits: Some(credits),
            ..
        } => {
            let status = if *credits == 0 {
                Status::Warning
            } else {
                Status::Ok
            };
            (status, format!("{credits} credits"))
        }
        AccountProbe::NoKey => (
            Status::Warning,
            "not reported, because no API key is attached".to_owned(),
        ),
        _ => (
            Status::Warning,
            unread_balance(account).unwrap_or_else(|| "not reported".to_owned()),
        ),
    };
    Check {
        status,
        name: "account balance".to_owned(),
        value,
    }
}

fn account_warning(account: &AccountProbe) -> Option<String> {
    if reported_credits(account) == Some(0) {
        return Some(format!(
            "the Serper account holds 0 credits, so every paid call fails with ownserp.credits_exhausted; top up the account at {DASHBOARD_URL}"
        ));
    }
    unread_balance(account).map(|reason| {
        format!(
            "the account balance could not be read: {reason}; read it on the dashboard at {DASHBOARD_URL}, because a paid call fails without credits"
        )
    })
}

#[derive(Debug)]
enum Upstream {
    Skipped(&'static str),
    Probed {
        health: HealthProbe,
        account: AccountProbe,
    },
}

#[derive(Debug)]
struct Report {
    rows: Vec<SettingRow>,
    keychain_error: Option<String>,
    problems: Vec<String>,
    warnings: Vec<String>,
    notes: Vec<String>,
    is_key_missing: bool,
    upstream: Upstream,
    groups: Vec<Group>,
    recorded: Vec<ownserp_core::Problem>,
}

/// One row of the report: what was checked, and what its findings say.
#[derive(Debug)]
struct Group {
    heading: &'static str,
    name: &'static str,
    fine: String,
    problem_count: usize,
    warning_count: usize,
    notes: Vec<String>,
}

const SETUP: &str = "Setup";
const API: &str = "API key and account";
const MONEY: &str = "Credits and ledger";
const ACCESS: &str = "Tokens and HTTP";

impl Group {
    fn new(
        heading: &'static str,
        name: &'static str,
        fine: impl Into<String>,
        findings: &Findings,
    ) -> Self {
        Self {
            heading,
            name,
            fine: fine.into(),
            problem_count: findings.problems.len(),
            warning_count: findings.warnings.len(),
            notes: findings.notes.clone(),
        }
    }

    /// The note that starts with `lead` becomes the value of a row without findings.
    fn stating(mut self, lead: &str) -> Self {
        if self.problem_count > 0 || self.warning_count > 0 {
            return self;
        }
        if let Some(position) = self.notes.iter().position(|note| note.starts_with(lead)) {
            let note = self.notes.remove(position);
            let fact = note.strip_prefix(lead).unwrap_or(&note);
            self.fine = fact.trim_start_matches([':', ' ']).to_owned();
        }
        self
    }

    fn check(&self) -> Check {
        let counted = |count: usize, one: &str| format!("{}, see below", plural(count, one));
        let (status, value) = match (self.problem_count, self.warning_count) {
            (0, 0) => (Status::Ok, self.fine.clone()),
            (0, warnings) => (Status::Warning, counted(warnings, "warning")),
            (problems, _) => (Status::Failed, counted(problems, "problem")),
        };
        Check {
            status,
            name: self.name.to_owned(),
            value,
        }
    }
}

#[derive(Debug, Default)]
struct Gathered {
    findings: Findings,
    groups: Vec<Group>,
}

impl Gathered {
    fn add(
        &mut self,
        heading: &'static str,
        name: &'static str,
        fine: impl Into<String>,
        found: Findings,
    ) {
        let group = Group::new(heading, name, fine, &found);
        self.groups
            .push(group.stating("token store").stating("caller policy"));
        self.findings.problems.extend(found.problems);
        self.findings.warnings.extend(found.warnings);
        self.findings.notes.extend(found.notes);
    }
}

#[derive(Debug, Default)]
pub(crate) struct Findings {
    pub(crate) problems: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) notes: Vec<String>,
}

pub(crate) fn run(args: DoctorArgs) -> anyhow::Result<()> {
    let json = args.json;
    let mut report = match resolve(args.into_overrides(), Settings::load_tolerant) {
        Resolved::Ready(settings, report) => Report {
            upstream: probe(&settings)?,
            ..report
        },
        Resolved::Done(report) => report,
    };
    if let Upstream::Probed { account, .. } = &report.upstream {
        report.warnings.extend(account_warning(account));
    }
    let skill = crate::skill::current_skill_state();
    report.problems.extend(skill.problems());
    let (model_section, model_json, model_warning) = passage_model_parts();
    report.warnings.extend(model_warning);
    let binary = binary_findings();
    report.groups.insert(
        0,
        Group::new(
            SETUP,
            "this program",
            crate::build_info::version_line(),
            &binary,
        ),
    );
    report.warnings.extend(binary.warnings);
    let mut document = report.to_json();
    if let Value::Object(fields) = &mut document {
        fields.insert("skill".to_owned(), skill.to_json());
        fields.insert("passageModel".to_owned(), model_json);
    }
    let page = report.page(vec![skill.section(), model_section]);
    let printed = print(json, &document, |shown: &mut Page| shown.report(&page));
    finish_after_print(report.outcome(json), printed)
}

fn binary_findings() -> Findings {
    let current = std::env::current_exe().ok();
    let mut findings = Findings::default();
    findings.warnings.extend(shadowing_binary_warning(
        std::env::var_os("PATH").as_deref(),
        current.as_deref(),
    ));
    if let Some(binary) = &current {
        let old_builds = crate::old_builds::running(binary);
        findings
            .warnings
            .extend(crate::old_builds::warning(&old_builds));
    }
    findings
}

fn passage_model_parts() -> (Section, Value, Option<String>) {
    match ownserp_core::passage_model_directory() {
        Ok(directory) => {
            let state = ownserp_core::passage_model_state(&directory);
            let download = ownserp_core::passage_model_download(&directory);
            (
                crate::passage_model::doctor_section(&state, &download, &directory),
                crate::passage_model::doctor_json(&state, &download, &directory),
                crate::passage_model::doctor_warning(&state, &download, &directory),
            )
        }
        Err(error) => (
            Section {
                heading: crate::passage_model::HEADING,
                checks: Vec::new(),
                note: format!("The model was not checked: {error}."),
            },
            json!({"state": "notChecked", "detail": error.to_string()}),
            None,
        ),
    }
}

fn first_on_path(path: &OsStr) -> Option<PathBuf> {
    let name = format!("ownserp{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(&name))
        .find(|candidate| candidate.is_file())
}

fn shadowing_binary_warning(path: Option<&OsStr>, current: Option<&Path>) -> Option<String> {
    let current = current?;
    let first = first_on_path(path?)?;
    let same = match (
        std::fs::canonicalize(&first),
        std::fs::canonicalize(current),
    ) {
        (Ok(first), Ok(current)) => first == current,
        _ => first == current,
    };
    if same {
        return None;
    }
    let folder = current
        .parent()
        .map_or_else(String::new, |folder| folder.display().to_string());
    Some(format!(
        "the shell runs {}, not this ownserp at {}, so a client that starts ownserp gets the other build; remove that copy, or put the folder first on PATH: export PATH=\"{folder}:$PATH\"",
        first.display(),
        current.display()
    ))
}

enum Resolved {
    Ready(Box<Settings>, Report),
    Done(Report),
}

fn resolve(
    overrides: Overrides,
    load: impl FnOnce(Overrides) -> ownserp_core::Result<(Settings, Vec<String>)>,
) -> Resolved {
    let mut gathered = Gathered::default();
    let (settings, problems) = match load(overrides) {
        Ok(pair) => pair,
        Err(error) => {
            let found = Findings {
                problems: vec![error.to_string()],
                ..Findings::default()
            };
            gathered.add(SETUP, "settings", "", found);
            return Resolved::Done(gathered.into_report(
                None,
                Upstream::Skipped("the settings could not be resolved"),
            ));
        }
    };
    gathered.add(
        SETUP,
        "settings",
        "every setting is valid; ownserp config show lists them",
        setting_findings(&settings, problems),
    );
    let numbers = ownserp_core::reference_numbers_text(&settings);
    if !numbers.is_empty() {
        let numbers = Findings {
            notes: numbers,
            ..Findings::default()
        };
        gathered.add(
            MONEY,
            "reference numbers",
            "read, and they refuse no call",
            numbers,
        );
    }
    let ledger_dir = settings.ledger_dir();
    let recorded = ownserp_core::recorded_problems(ledger_dir);
    if !ledger_dir.as_os_str().is_empty() {
        gathered.add(
            MONEY,
            "ledger",
            format!("readable and writable in {}", ledger_dir.display()),
            ledger_checks(ledger_dir),
        );
        gathered.add(
            MONEY,
            "recorded problems",
            "none is open",
            recorded_findings(&recorded),
        );
    }
    gathered.add(
        ACCESS,
        "bearer tokens",
        "the token store and the static tokens are readable",
        token_findings(&settings, unix_now()),
    );
    gathered.add(
        ACCESS,
        "caller policy",
        "no rule stops a caller by mistake",
        policy_findings(&settings),
    );
    let has_problems = !gathered.findings.problems.is_empty();
    let is_key_missing = settings.api_key_source() == ApiKeySource::Missing;
    let mut report = gathered.into_report(
        Some(&settings),
        Upstream::Skipped(if has_problems {
            "the settings have problems; fix them first"
        } else {
            "no API key is configured"
        }),
    );
    report.recorded = recorded;
    if has_problems || is_key_missing {
        return Resolved::Done(report);
    }
    Resolved::Ready(Box::new(settings), report)
}

impl Gathered {
    fn into_report(self, settings: Option<&Settings>, upstream: Upstream) -> Report {
        Report {
            rows: settings.map(Settings::describe).unwrap_or_default(),
            keychain_error: settings
                .and_then(Settings::api_key_error)
                .map(str::to_owned),
            is_key_missing: settings
                .is_some_and(|settings| settings.api_key_source() == ApiKeySource::Missing),
            upstream,
            problems: self.findings.problems,
            warnings: self.findings.warnings,
            notes: self.findings.notes,
            groups: self.groups,
            recorded: Vec::new(),
        }
    }
}

fn recorded_findings(recorded: &[ownserp_core::Problem]) -> Findings {
    let mut findings = Findings::default();
    for problem in recorded {
        let line = problem.line();
        if problem.is_open {
            findings.warnings.push(line);
        } else {
            findings.notes.push(line);
        }
    }
    findings
}

fn setting_findings(settings: &Settings, mut problems: Vec<String>) -> Findings {
    problems.extend(settings.serve_refusals().iter().map(ToString::to_string));
    name_store_consequence(&mut problems, settings);
    problems.extend(bind_problem(settings));
    Findings {
        problems,
        warnings: removed_variables_warning(&settings.removed_variables())
            .into_iter()
            .chain(settings.profile_warning().map(str::to_owned))
            .chain(settings.skipped_entries().iter().cloned())
            .collect(),
        notes: Vec::new(),
    }
}

fn policy_findings(settings: &Settings) -> Findings {
    let mut findings = Findings::default();
    match ownserp_core::caller_policy_note(settings) {
        Ok(note) => findings.notes.push(note),
        Err(error) => findings.warnings.push(format!(
            "{error}; a running serve --http keeps the last good version of it, and one that starts now lets no caller use a tool until it is fixed"
        )),
    }
    findings
        .warnings
        .extend(ownserp_core::caller_policy_problems(settings));
    findings
}

fn token_findings(settings: &Settings, now: u64) -> Findings {
    let mut findings = Findings::default();
    let store = match settings.token_store() {
        None => {
            findings.notes.push(
                "token store: none, because no config directory resolves; set OWNSERP_TOKEN_STORE to an absolute path to use ownserp token create".to_owned(),
            );
            Ok(None)
        }
        Some(path) => match TokenStore::load(path) {
            Ok(store) => {
                findings.notes.push(store_note(path, &store, now));
                findings.warnings.extend(expiring_soon(&store, now));
                findings.warnings.extend(store.skipped().map(str::to_owned));
                Ok(Some(store))
            }
            Err(_) if settings.http() && settings.bearer_tokens().is_empty() => Err(()),
            Err(error) => {
                findings.warnings.push(format!(
                    "{error}; until it is fixed serve --http accepts only a static bearer token, and refuses to start without one; {STORE_UNREADABLE_CONSEQUENCE}"
                ));
                Err(())
            }
        },
    };
    if let Ok(store) = store
        && !settings.http()
        && usable_tokens(settings, store.as_ref(), now) == 0
    {
        findings.notes.push(format!(
            "serve --http refuses to start: no usable bearer token; create one with {}",
            settings.token_create_command()
        ));
    }
    findings
}

fn usable_tokens(settings: &Settings, store: Option<&TokenStore>, now: u64) -> usize {
    settings
        .bearer_tokens()
        .len()
        .saturating_add(store.map_or(0, |store| store.usable(now)))
}

const STORE_UNREADABLE_CONSEQUENCE: &str = "a server already running on this store keeps its last good version, so a token revoked in the file since then still works until the file is fixed, and a server that starts now refuses its tokens with ownserp.token_store_unreadable";

fn name_store_consequence(problems: &mut [String], settings: &Settings) {
    let Some(path) = settings.token_store() else {
        return;
    };
    let marker = format!("token store {}", path.display());
    let store_problem = |line: &String| {
        line.contains(&marker) && !line.contains("needs a bearer token on every bind")
    };
    for problem in problems.iter_mut().filter(|line| store_problem(line)) {
        problem.push_str("; ");
        problem.push_str(STORE_UNREADABLE_CONSEQUENCE);
    }
}

fn store_note(path: &Path, store: &TokenStore, now: u64) -> String {
    if !path.exists() {
        return format!(
            "token store {}: not present yet; ownserp token create <name> makes it",
            path.display()
        );
    }
    let count = |wanted: TokenStatus| {
        store
            .tokens()
            .iter()
            .filter(|token| token.status(now) == wanted)
            .count()
    };
    format!(
        "token store {}: {} active, {} expired, {} revoked",
        path.display(),
        count(TokenStatus::Active),
        count(TokenStatus::Expired),
        count(TokenStatus::Revoked)
    )
}

fn expiring_soon(store: &TokenStore, now: u64) -> Vec<String> {
    store
        .tokens()
        .iter()
        .filter(|token| token.expires_within(now, EXPIRY_WARNING_SECS))
        .map(|token| {
            format!(
                "store token {} ({}) expires at {}; create a replacement with ownserp token create, then run ownserp token revoke {}",
                token.name(),
                token.id(),
                token.expires_at().map_or_else(String::new, rfc3339),
                token.id()
            )
        })
        .collect()
}

fn bind_problem(settings: &Settings) -> Option<String> {
    if !settings.http() {
        return None;
    }
    let bind = settings.bind();
    match std::net::ToSocketAddrs::to_socket_addrs(bind).map(|mut addresses| addresses.next()) {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!(
            "bind {bind} names no address to listen on; use host:port, such as 127.0.0.1:8777"
        )),
        Err(error) => Some(format!(
            "bind {bind} is not an address the server can listen on ({error}); use host:port, such as 127.0.0.1:8777"
        )),
    }
}

fn ledger_checks(ledger_dir: &Path) -> Findings {
    let ledger = ledger_file_path(ledger_dir);
    let flag = ledger_flag(&ledger);
    let mut findings = ledger_findings(&ledger, &Ledger::check(&ledger), flag.as_deref());
    let (unwritable, leftover) = writable_check(ledger_dir, |probe| std::fs::remove_file(probe));
    findings.problems.splice(0..0, unwritable);
    findings.warnings.extend(leftover);
    if let Ok(metadata) = std::fs::metadata(&ledger)
        && metadata.len() > LARGE_LEDGER_BYTES
    {
        findings.warnings.push(format!(
            "ledger {} is {} MiB; {}",
            ledger.display(),
            metadata.len() / (1024 * 1024),
            scoped(
                "run `ownserp audit rotate` to archive it and start a fresh chain, which also starts the credit count again",
                flag.as_deref()
            )
        ));
    }
    findings
        .notes
        .extend(ownserp_core::damaged_ledgers(&ledger).last().map(|archive| {
            format!(
                "ledger {}: it was damaged once and moved aside as {}; the chain after it carries the credits of every row that could still be read, and the file can be deleted when nobody needs it",
                ledger.display(),
                archive.display()
            )
        }));
    findings
        .warnings
        .extend(ownserp_core::args_key_damage(ledger_dir).map(|damage| {
            format!(
                "arguments key {} {damage}; nothing to do by hand: the next start moves it aside and makes a new one, the ledger chain goes on, and older argument hashes stop matching new calls",
                ownserp_core::args_key_path(ledger_dir).display()
            )
        }));
    findings
        .problems
        .extend(ownserp_core::args_key_refusal(ledger_dir).map(|refusal| {
            format!(
                "arguments key {}: {refusal}",
                ownserp_core::args_key_path(ledger_dir).display()
            )
        }));
    findings
}

pub(crate) fn ledger_findings(ledger: &Path, check: &LedgerCheck, flag: Option<&str>) -> Findings {
    let mut findings = Findings::default();
    let chain = &check.chain;
    let line = format!(
        "ledger {}: {}; {}",
        ledger.display(),
        chain.detail,
        scoped(&chain.next_step, flag)
    );
    if !chain.state.is_usable() {
        findings.problems.push(line);
    } else if matches!(
        chain.state,
        LedgerState::RepairableTail | LedgerState::DamagedChain
    ) {
        findings.warnings.push(line);
    }
    findings.notes.extend(
        chain
            .abandoned_text()
            .map(|text| format!("ledger {}: {}", ledger.display(), scoped(&text, flag))),
    );
    let reservations = &check.reservations;
    match reservations {
        ReservationState::Absent => {}
        ReservationState::Repairable { .. } => findings.warnings.push(format!(
            "reservation file {}; {}",
            reservations.detail(),
            reservations.next_step()
        )),
        ReservationState::Damaged { .. } | ReservationState::Newer { .. } => {
            findings.problems.push(format!(
                "reservation file {}; {}",
                scoped(&reservations.detail(), flag),
                scoped(reservations.next_step(), flag)
            ))
        }
        _ => findings
            .notes
            .push(format!("reservation file: {}", reservations.detail())),
    }
    findings
}

fn writable_check(
    ledger_dir: &Path,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> (Option<String>, Option<String>) {
    let Some(existing) = ledger_dir.ancestors().find(|folder| folder.exists()) else {
        return (None, None);
    };
    if !existing.is_dir() {
        let problem = format!(
            "ledger directory {}: {} is not a folder; point the ledger directory elsewhere",
            ledger_dir.display(),
            existing.display()
        );
        return (Some(problem), None);
    }
    let probe = existing.join(format!(".ownserp-doctor-{}.tmp", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let leftover = remove(&probe).err().map(|error| {
                format!(
                    "the write probe {} could not be removed ({}); delete it by hand",
                    probe.display(),
                    error.kind()
                )
            });
            (None, leftover)
        }
        Err(error) => {
            let problem = format!(
                "ledger directory {} cannot be written ({} in {}); fix its permissions or set OWNSERP_LEDGER_DIR to a folder you own",
                ledger_dir.display(),
                error.kind(),
                existing.display()
            );
            (Some(problem), None)
        }
    }
}

fn probe(settings: &Settings) -> anyhow::Result<Upstream> {
    let client = SerperClient::new(settings).context("building the client")?;
    let cancellation = CancellationToken::new();
    let (health, account) = runtime::block_on_and_stop(runtime::current_thread()?, async {
        tokio::join!(
            client.health(&cancellation),
            client.account_probe(&cancellation)
        )
    });
    Ok(Upstream::Probed { health, account })
}

impl Report {
    fn page(&self, more: Vec<Section>) -> ui::Report {
        let mut sections = vec![self.section(SETUP), self.api_section()];
        sections.extend([MONEY, ACCESS].map(|heading| self.section(heading)));
        sections.extend(more);
        let (not_run, not_run_reason) = match &self.upstream {
            Upstream::Skipped(reason) => (
                vec!["Serper API".to_owned(), "account balance".to_owned()],
                reason.split(';').next().unwrap_or(reason).to_owned(),
            ),
            Upstream::Probed { .. } => (Vec::new(), String::new()),
        };
        let mut problems: Vec<(Status, Problem)> = self
            .problems
            .iter()
            .map(|problem| (Status::Failed, setting_problem(problem)))
            .collect();
        problems.extend(
            self.verdict_problem()
                .map(|problem| (Status::Failed, problem)),
        );
        problems.extend(
            self.warnings
                .iter()
                .map(|warning| (Status::Warning, self.warning_problem(warning))),
        );
        let result = match (self.outcome_code(), problems.is_empty()) {
            (Some(_), _) => Status::Failed,
            (None, false) => Status::Warning,
            (None, true) => Status::Ok,
        };
        ui::Report {
            title: format!("ownserp {} doctor", ownserp_core::VERSION),
            sections,
            not_run,
            not_run_reason,
            problems,
            result,
        }
    }

    /// A warning as a problem of the page; a recorded problem keeps its own parts.
    fn warning_problem(&self, warning: &str) -> Problem {
        let recorded = self
            .recorded
            .iter()
            .find(|recorded| recorded.line() == warning);
        recorded.map_or_else(|| setting_problem(warning), recorded_problem)
    }

    fn section(&self, heading: &'static str) -> Section {
        let groups = || self.groups.iter().filter(|group| group.heading == heading);
        let notes: Vec<String> = groups()
            .flat_map(|group| &group.notes)
            .map(|note| format!("{}.", note.trim_end_matches('.')))
            .collect();
        Section {
            heading,
            checks: groups().map(Group::check).collect(),
            note: notes.join(" "),
        }
    }

    fn api_section(&self) -> Section {
        let mut checks = Vec::new();
        if let Some(row) = self.rows.iter().find(|row| row.name == "api_key") {
            checks.push(if self.is_key_missing {
                Check {
                    status: Status::Failed,
                    name: "API key".to_owned(),
                    value: "not set".to_owned(),
                }
            } else {
                Check {
                    status: Status::Ok,
                    name: "API key".to_owned(),
                    value: format!("{} from the {}", row.value, row.source.label()),
                }
            });
        }
        if let Upstream::Probed { health, account } = &self.upstream {
            checks.push(health_check(health));
            checks.push(account_check(account));
        }
        Section {
            heading: API,
            checks,
            note: String::new(),
        }
    }

    fn verdict_problem(&self) -> Option<Problem> {
        if !self.problems.is_empty() {
            return None;
        }
        let (code, message) = self.outcome_code()?;
        Some(Problem {
            causes: self
                .keychain_error
                .iter()
                .filter(|_| self.is_key_missing)
                .cloned()
                .collect(),
            code: match code {
                exit::AUTH if self.is_key_missing => "ownserp.auth_missing",
                exit::AUTH => "ownserp.auth_failed",
                _ => "ownserp.upstream_failed",
            }
            .to_owned(),
            ..problem_from(&message)
        })
    }

    fn missing_key_message(&self) -> String {
        match &self.keychain_error {
            Some(_) => "no API key, because the OS keychain could not be read; set SERPER_API_KEY in the environment".to_owned(),
            None => "no API key; set SERPER_API_KEY or run ownserp config set-api-key".to_owned(),
        }
    }

    fn to_json(&self) -> Value {
        let upstream = match &self.upstream {
            Upstream::Skipped(reason) => json!({"probed": false, "skipped": reason}),
            Upstream::Probed { health, account } => {
                let body = match health {
                    HealthProbe::Answered(body) => Some(body),
                    _ => None,
                };
                json!({
                    "probed": true,
                    "reachable": body.is_some(),
                    "status": body,
                    "keyRejected": key_rejected(account),
                    "balanceCredits": reported_credits(account),
                })
            }
        };
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "ok": self.outcome_code().is_none(),
            "settings": self.rows,
            "keychainError": self.keychain_error,
            "problems": self.problems,
            "warnings": self.warnings,
            "notes": self.notes,
            "recordedProblems": self.recorded,
            "upstream": upstream,
        })
    }

    fn outcome_code(&self) -> Option<(u8, String)> {
        if !self.problems.is_empty() {
            return Some((
                exit::FAILURE,
                format!(
                    "{} setting problem(s); fix each one named above",
                    self.problems.len()
                ),
            ));
        }
        if self.is_key_missing {
            return Some((exit::AUTH, self.missing_key_message()));
        }
        match &self.upstream {
            Upstream::Probed { account, .. } if key_rejected(account) => Some((
                exit::AUTH,
                "the API key was rejected; set a valid one from https://serper.dev/api-keys"
                    .to_owned(),
            )),
            Upstream::Probed {
                health: HealthProbe::Answered(_),
                ..
            }
            | Upstream::Skipped(_) => None,
            Upstream::Probed { health, .. } => Some((
                exit::UPSTREAM,
                match health {
                    HealthProbe::Rejected { status } => {
                        format!("api.serper.dev/health answered {status}")
                    }
                    _ => "api.serper.dev/health did not answer".to_owned(),
                },
            )),
        }
    }

    fn outcome(&self, json: bool) -> anyhow::Result<()> {
        match self.outcome_code() {
            Some((code, message)) if json => Err(CommandExit::error(code, message)),
            Some((code, _)) => Err(CommandExit::silent(code)),
            None => Ok(()),
        }
    }
}

fn recorded_problem(recorded: &ownserp_core::Problem) -> Problem {
    let times = if recorded.count == 1 {
        "once".to_owned()
    } else {
        format!("{} times", recorded.count)
    };
    let mut causes = vec![format!(
        "{} since {}, seen {times}, last at {}",
        recorded.level.as_str(),
        recorded.first_at,
        recorded.last_at
    )];
    causes.extend(recorded.place.iter().map(|place| format!("place: {place}")));
    causes.push(format!("effect: {}", recorded.effect));
    Problem {
        what: recorded.message.clone(),
        causes,
        fix: as_sentence(&recorded.remedy),
        commands: commands_in(&recorded.remedy),
        code: recorded.code.clone(),
        ..Problem::default()
    }
}

fn setting_problem(message: &str) -> Problem {
    problem_from(message.strip_prefix("configuration: ").unwrap_or(message))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use ownserp_core::{ExposeSecret, SecretString};

    use super::*;
    use crate::output::fixtures::{at_both_widths, drawn};
    use crate::scratch::scratch_folder;

    fn text_of(report: &Report) -> String {
        drawn(None, |page| page.report(&report.page(Vec::new())))
    }

    fn report(label: &str, pairs: &[(&str, &str)], overrides: Overrides) -> Resolved {
        report_with_profile(label, pairs, "", overrides)
    }

    fn report_with_profile(
        label: &str,
        pairs: &[(&str, &str)],
        profile_text: &str,
        overrides: Overrides,
    ) -> Resolved {
        let variables: BTreeMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        let dir = scratch_folder("doctor", label);
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, profile_text).expect("profile");
        let overrides = {
            let mut built = overrides;
            built.profile = Some(profile);
            built.ledger_dir = Some(dir.join("ledger"));
            built
        };
        resolve(overrides, |overrides| {
            Settings::load_tolerant_with_keychain(
                overrides,
                |name| variables.get(name).cloned(),
                || Ok(None::<SecretString>),
            )
        })
    }

    const DOCTOR_TOKEN: (&str, &str) = (
        "OWNSERP_BEARER_TOKENS",
        "ci:kkkkkkkk-0918273645AKBLCMDNEOFPGQHR",
    );

    fn finished(resolved: Resolved) -> Report {
        match resolved {
            Resolved::Done(report) => report,
            Resolved::Ready(_, report) => report,
        }
    }

    #[test]
    fn another_ownserp_first_on_path_is_a_warning() {
        let base = crate::scratch::scratch_folder("doctor", "shadowing");
        let early = base.join("early");
        let late = base.join("late");
        std::fs::create_dir_all(&early).expect("early");
        std::fs::create_dir_all(&late).expect("late");
        let name = format!("ownserp{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(early.join(&name), "old").expect("old");
        std::fs::write(late.join(&name), "new").expect("new");
        let path = std::env::join_paths([&early, &late]).expect("path");
        let warning =
            shadowing_binary_warning(Some(&path), Some(&late.join(&name))).expect("warning");
        assert!(
            warning.contains(&early.join(&name).display().to_string()),
            "{warning}"
        );
        assert!(warning.contains("export PATH="), "{warning}");
        assert_eq!(
            shadowing_binary_warning(Some(&path), Some(&early.join(&name))),
            None
        );
        let empty = std::env::join_paths([base.join("none")]).expect("path");
        assert_eq!(
            shadowing_binary_warning(Some(&empty), Some(&late.join(&name))),
            None
        );
    }

    #[test]
    fn every_bad_setting_is_listed_and_the_rest_still_print() {
        let report = finished(report_with_profile(
            "many",
            &[
                ("SERPER_API_KEY", "abcdefgh-test-key"),
                ("OWNSERP_BIND", "127.0.0.1:2222"),
            ],
            "request_timeout_secs = 0\ncache_max_bytes = 2147483648\n",
            Overrides::default(),
        ));
        assert_eq!(report.problems.len(), 2, "{:?}", report.problems);
        let text = text_of(&report);
        assert!(
            text.contains("failed: request_timeout_secs is 0\n     fix: Use 1 to 600"),
            "{text}"
        );
        assert!(text.contains("cache_max_bytes is 2147483648"), "{text}");
        assert!(text.contains("  failed   settings"), "{text}");
        assert!(text.contains("2 problems, see below"), "{text}");
        assert!(!text.contains("abcdefgh-test-key"));
        assert!(
            text.contains(
                "Not run, because the settings have problems: Serper API, account balance."
            ),
            "{text}"
        );
        assert_eq!(report.outcome_code().map(|(code, _)| code), Some(1));
    }

    #[test]
    fn the_http_preview_lists_the_refusals_serve_would_raise() {
        let report = finished(report(
            "preview",
            &[
                ("SERPER_API_KEY", "abcdefgh-test-key"),
                ("OWNSERP_BEARER_TOKENS", "ci:short-secret-value"),
            ],
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides.bind = Some("0.0.0.0:8777".to_owned());
                overrides
            },
        ));
        let joined = report.problems.join("\n");
        assert!(joined.contains("bearer token ci is shorter"), "{joined}");
        assert!(
            joined.contains("needs a bearer token on every bind"),
            "{joined}"
        );
        assert!(!joined.contains("spending cap"), "{joined}");
        assert!(!joined.contains("short-secret-value"), "{joined}");
        let text = text_of(&report);
        assert!(text.contains("  failed   settings"), "{text}");
        assert!(!text.contains("short-secret-value"), "{text}");
    }

    #[test]
    fn a_missing_key_exits_with_the_auth_code() {
        let report = finished(report("nokey", &[], Overrides::default()));
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(report.outcome_code().map(|(code, _)| code), Some(3));
        let text = text_of(&report);
        assert!(text.contains("  failed   API key"), "{text}");
        assert!(
            text.contains(". failed: no API key\n     fix: Set SERPER_API_KEY"),
            "{text}"
        );
        assert!(
            text.contains("       ownserp config set-api-key\n"),
            "{text}"
        );
    }

    #[test]
    fn a_clean_configuration_is_ready_to_probe() {
        let resolved = report(
            "clean",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            Overrides::default(),
        );
        assert!(matches!(resolved, Resolved::Ready(..)));
    }

    #[test]
    fn the_json_document_carries_rows_problems_and_the_probe() {
        let report = finished(report_with_profile(
            "json",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            "pack = \"gold\"\n",
            Overrides::default(),
        ));
        let value = report.to_json();
        assert_eq!(value["ok"], false);
        assert_eq!(value["upstream"]["probed"], false);
        let problems = value["problems"].as_array().expect("problems");
        assert_eq!(problems.len(), 1);
        let rows = value["settings"].as_array().expect("rows");
        let pack = rows
            .iter()
            .find(|row| row["name"] == "pack")
            .expect("pack row");
        assert_eq!(pack["source"], "fallback");
        assert!(pack["envVar"].is_null(), "{pack}");
        assert_eq!(pack["profileKey"], "pack");
        let key = rows
            .iter()
            .find(|row| row["name"] == "api_key")
            .expect("key row");
        assert_eq!(key["value"], "****-key");
        assert_eq!(key["setBy"], "SERPER_API_KEY");
    }

    #[test]
    fn the_report_is_pinned_with_a_missing_key_and_with_an_empty_account() {
        let group = |heading, name, fine: &str, findings: Findings| {
            Group::new(heading, name, fine, &findings)
        };
        let (Resolved::Ready(_, with_key), without_key) = (
            report(
                "pinned-key",
                &[("SERPER_API_KEY", "abcdefgh-test-key")],
                Overrides::default(),
            ),
            finished(report("pinned-no-key", &[], Overrides::default())),
        ) else {
            panic!("a key is all that is missing");
        };
        let base = |upstream, is_key_missing, rows| Report {
            rows,
            keychain_error: None,
            problems: Vec::new(),
            warnings: Vec::new(),
            notes: Vec::new(),
            is_key_missing,
            upstream,
            recorded: Vec::new(),
            groups: vec![
                group(
                    SETUP,
                    "settings",
                    "every setting is valid",
                    Findings::default(),
                ),
                group(
                    MONEY,
                    "ledger",
                    "readable and writable in /data/ledger",
                    Findings {
                        notes: vec!["reservation file: 1 live claim".to_owned()],
                        ..Findings::default()
                    },
                ),
            ],
        };
        let missing = base(
            Upstream::Skipped("no API key is configured"),
            true,
            without_key.rows,
        );
        let account = AccountProbe::Answered {
            status: 200,
            credits: Some(0),
        };
        let warning = account_warning(&account);
        let mut empty = base(
            Upstream::Probed {
                health: HealthProbe::Answered(json!({"status": "ok"})),
                account,
            },
            false,
            with_key.rows,
        );
        empty.warnings.extend(warning);
        let shown = [missing, empty]
            .iter()
            .map(|report| {
                let mut page = report.page(Vec::new());
                page.title = "ownserp 0.0.0 doctor".to_owned();
                at_both_widths(|shown| shown.report(&page))
            })
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!("doctor", shown);
    }

    #[test]
    fn an_empty_or_unread_account_is_a_warning_with_the_dashboard_address() {
        let answered = |status, credits| AccountProbe::Answered { status, credits };
        for account in [
            answered(200, Some(0)),
            answered(200, None),
            AccountProbe::Failed {
                reason: "timed out".to_owned(),
            },
        ] {
            let warning = account_warning(&account).expect("a warning");
            assert!(warning.contains(DASHBOARD_URL), "{warning}");
            assert_eq!(account_check(&account).status, Status::Warning);
        }
        for account in [
            answered(200, Some(3)),
            answered(401, None),
            AccountProbe::NoKey,
        ] {
            assert_eq!(account_warning(&account), None, "{account:?}");
        }
    }

    #[test]
    fn a_probe_result_decides_the_exit_code() {
        let base = || Report {
            rows: Vec::new(),
            keychain_error: None,
            problems: Vec::new(),
            warnings: Vec::new(),
            notes: Vec::new(),
            is_key_missing: false,
            upstream: Upstream::Skipped("test"),
            groups: Vec::new(),
            recorded: Vec::new(),
        };
        let answered = |status, credits| AccountProbe::Answered { status, credits };
        let health_answered = || HealthProbe::Answered(json!({"status": "ok"}));
        let rejected = Report {
            upstream: Upstream::Probed {
                health: health_answered(),
                account: answered(401, None),
            },
            ..base()
        };
        assert_eq!(rejected.outcome_code().map(|(code, _)| code), Some(3));
        assert_eq!(rejected.to_json()["upstream"]["keyRejected"], true);
        let silent = Report {
            upstream: Upstream::Probed {
                health: HealthProbe::Failed {
                    reason: "connection refused".to_owned(),
                },
                account: answered(200, Some(10)),
            },
            ..base()
        };
        assert_eq!(
            silent.outcome_code(),
            Some((5, "api.serper.dev/health did not answer".to_owned()))
        );
        assert_eq!(silent.to_json()["upstream"]["reachable"], false);
        assert!(
            text_of(&silent).contains("no answer from api.serper.dev/health (connection refused)")
        );
        let refused = Report {
            upstream: Upstream::Probed {
                health: HealthProbe::Rejected { status: 502 },
                account: AccountProbe::Failed {
                    reason: "timed out".to_owned(),
                },
            },
            ..base()
        };
        assert_eq!(
            refused.outcome_code(),
            Some((5, "api.serper.dev/health answered 502".to_owned()))
        );
        assert!(text_of(&refused).contains("GET /account failed (timed out)"));
        let healthy = Report {
            upstream: Upstream::Probed {
                health: health_answered(),
                account: answered(200, Some(10)),
            },
            ..base()
        };
        assert!(healthy.outcome_code().is_none());
        assert_eq!(healthy.to_json()["upstream"]["balanceCredits"], 10);
        assert!(text_of(&healthy).contains("10 credits"));
    }

    fn report_with_keychain(
        label: &str,
        keychain: fn() -> ownserp_core::Result<Option<SecretString>>,
    ) -> Report {
        let dir = scratch_folder("doctor", label);
        let profile = dir.join("profile.toml");
        std::fs::write(&profile, "").expect("profile");
        finished(resolve(
            {
                let mut overrides = Overrides::default();
                overrides.profile = Some(profile);
                overrides.ledger_dir = Some(dir.join("ledger"));
                overrides
            },
            |overrides| Settings::load_tolerant_with_keychain(overrides, |_| None, keychain),
        ))
    }

    #[test]
    fn a_keychain_failure_does_not_offer_the_keychain_again() {
        let report = report_with_keychain("keychain-error", || {
            Err(ownserp_core::Error::Config(
                "the keychain is locked".to_owned(),
            ))
        });
        let (code, message) = report.outcome_code().expect("missing key");
        assert_eq!(code, 3);
        assert!(message.contains("SERPER_API_KEY"), "{message}");
        assert!(!message.contains("set-api-key"), "{message}");
        let text = text_of(&report);
        assert!(text.contains("     cause: "), "{text}");
        assert!(!text.contains("set-api-key"), "{text}");
        let empty = report_with_keychain("keychain-empty", || Ok(None));
        let (_, message) = empty.outcome_code().expect("missing key");
        assert!(message.contains("set-api-key"), "{message}");
    }

    #[test]
    fn renamed_variables_are_one_warning_and_leave_the_exit_code_alone() {
        let report = finished(report_with_profile(
            "renamed",
            &[
                ("SERPER_API_KEY", "abcdefgh-test-key"),
                ("OWNSERP_CACHE_TTL_SECS", "900"),
                ("OWNSERP_SESSION_BUDGET_CREDITS", "50"),
            ],
            "session_budget_credits = 50\n",
            Overrides::default(),
        ));
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        let warning = &report.warnings[0];
        assert!(
            warning.contains("OWNSERP_CACHE_TTL_SECS is now the cache_ttl_secs profile key"),
            "{warning}"
        );
        assert!(
            warning.contains(
                "OWNSERP_SESSION_BUDGET_CREDITS is now the session_budget_credits profile key"
            ),
            "{warning}"
        );
        assert!(!warning.contains("0.0.0.0"), "{warning}");
        assert!(report.outcome_code().is_none());
        assert_eq!(
            report.to_json()["warnings"].as_array().map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn credit_numbers_are_shown_with_their_use_and_nothing_is_said_without_them() {
        let pairs = [("SERPER_API_KEY", "abcdefgh-test-key")];
        let open = finished(report("numbers-none", &pairs, Overrides::default()));
        assert!(open.problems.is_empty(), "{:?}", open.problems);
        assert!(open.warnings.is_empty(), "{:?}", open.warnings);
        assert!(!open.to_json().to_string().contains("reference numbers"));
        let set = finished(report_with_profile(
            "numbers-set",
            &pairs,
            "session_budget_credits = 10\nper_call_credit_ceiling = 3\n",
            Overrides::default(),
        ));
        assert!(set.warnings.is_empty(), "{:?}", set.warnings);
        let notes = set.notes.join("\n");
        for part in [
            "session_budget_credits is 10, with 0 used",
            "per_call_credit_ceiling is 3, with 0 used",
        ] {
            assert!(notes.contains(part), "{part}: {notes}");
            assert!(text_of(&set).contains(part), "{part}: {}", text_of(&set));
        }
    }

    const CI_TOKEN: (&str, &str) = (
        "OWNSERP_BEARER_TOKENS",
        "ci:cccccccc-0918273645AKBLCMDNEOFPGQHR",
    );

    fn open_bind_report(label: &str, profile_text: &str) -> Report {
        let pairs = [("SERPER_API_KEY", "abcdefgh-test-key"), CI_TOKEN];
        finished(report_with_profile(label, &pairs, profile_text, {
            let mut overrides = Overrides::default();
            overrides.http = Some(true);
            overrides.bind = Some("0.0.0.0:8777".to_owned());
            overrides
        }))
    }

    #[test]
    fn the_http_preview_of_an_open_bind_with_a_token_is_clean_with_or_without_numbers() {
        for (label, profile) in [
            ("open-bind", ""),
            ("open-bind-numbers", "session_budget_credits = 0\n"),
        ] {
            let report = open_bind_report(label, profile);
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        }
    }

    #[test]
    fn the_removed_trusted_proxies_variable_is_a_warning_and_changes_nothing() {
        let report = finished(report_with_profile(
            "removed-proxies",
            &[
                ("SERPER_API_KEY", "abcdefgh-test-key"),
                ("OWNSERP_TRUSTED_PROXIES", "10.0.0.0/8"),
                DOCTOR_TOKEN,
            ],
            "session_budget_credits = 10\n",
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides
            },
        ));
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        let warning = &report.warnings[0];
        assert!(
            warning.contains("OWNSERP_TRUSTED_PROXIES is removed with no replacement"),
            "{warning}"
        );
        assert!(!warning.contains("10.0.0.0/8"), "{warning}");
        let text = text_of(&report);
        assert!(!text.contains("trusted_proxies"), "{text}");
    }

    #[test]
    fn a_large_ledger_is_a_warning_with_the_rotate_hint() {
        let dir = scratch_folder("doctor", "large-ledger");
        let ledger_dir = dir.join("ledger");
        std::fs::create_dir_all(&ledger_dir).expect("ledger dir");
        let file = std::fs::File::create(ledger_dir.join("calls.jsonl")).expect("ledger");
        file.set_len(LARGE_LEDGER_BYTES + 1).expect("grow");
        let warnings = ledger_checks(&ledger_dir).warnings;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let flag = ledger_flag(&ledger_dir.join("calls.jsonl")).expect("not the default ledger");
        assert!(
            warnings[0].contains(&format!("`ownserp audit rotate {flag}`")),
            "{warnings:?}"
        );
    }

    #[test]
    fn next_step_commands_name_a_ledger_that_is_not_the_default() {
        let dir = scratch_folder("doctor", "scoped-commands");
        let ledger_dir = dir.join("ledger");
        std::fs::create_dir_all(&ledger_dir).expect("ledger dir");
        std::fs::write(ledger_dir.join("calls.jsonl"), "{not a ledger row}\n").expect("ledger");
        std::fs::create_dir(ledger_dir.join("calls.reservations.jsonl.tmp")).expect("blocked");
        let flag = ledger_flag(&ledger_dir.join("calls.jsonl")).expect("not the default ledger");
        let problems = ledger_checks(&ledger_dir).problems.join("\n");
        assert!(
            problems.contains(&format!("--archive-damaged {flag}`")),
            "{problems}"
        );
        assert!(
            problems.contains(&format!("clear-reservations --yes {flag}`")),
            "{problems}"
        );
    }

    #[test]
    fn a_damaged_ledger_is_previewed_with_its_next_step() {
        let dir = scratch_folder("doctor", "damaged-ledger");
        let ledger_dir = dir.join("ledger");
        std::fs::create_dir_all(&ledger_dir).expect("ledger dir");
        std::fs::write(ledger_dir.join("calls.jsonl"), "{not a ledger row}\n").expect("ledger");
        let problems = ledger_checks(&ledger_dir).problems;
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("calls.jsonl")),
            "{problems:?}"
        );
    }

    fn check_of(state: LedgerState, reservations: ReservationState) -> LedgerCheck {
        let mut check = ownserp_core::Ledger::check(Path::new("/ledger/calls.jsonl"));
        check.chain.state = state;
        check.chain.rows = 1;
        check.chain.detail = format!("{state} detail");
        check.chain.next_step = state.next_step().to_owned();
        check.chain.abandoned_rows = 0;
        check.chain.abandoned_credits = 0;
        check.reservations = reservations;
        check
    }

    #[test]
    fn abandoned_rows_in_the_chain_are_a_note() {
        let ledger = Path::new("/ledger/calls.jsonl");
        let mut check = check_of(LedgerState::Healthy, ReservationState::Absent);
        assert!(ledger_findings(ledger, &check, None).notes.is_empty());
        check.chain.abandoned_rows = 2;
        check.chain.abandoned_credits = 9;
        let findings = ledger_findings(ledger, &check, None);
        assert!(findings.problems.is_empty(), "{findings:?}");
        assert_eq!(findings.notes.len(), 1, "{findings:?}");
        assert!(
            findings.notes[0].contains("2 abandoned rows hold 9 credits"),
            "{findings:?}"
        );
        assert!(
            findings.notes[0].contains("ownserp audit rotate"),
            "{findings:?}"
        );
    }

    #[test]
    fn a_probe_file_that_cannot_be_removed_is_a_warning() {
        let dir = scratch_folder("doctor", "probe-left");
        let ledger_dir = dir.join("ledger");
        std::fs::create_dir_all(&ledger_dir).expect("ledger dir");
        let probe = ledger_dir.join(format!(".ownserp-doctor-{}.tmp", std::process::id()));
        let (problem, leftover) = writable_check(&ledger_dir, |_| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        assert_eq!(problem, None);
        let leftover = leftover.expect("a leftover probe is named");
        assert!(
            leftover.contains(&probe.display().to_string()),
            "{leftover}"
        );
        assert!(leftover.contains("delete it by hand"), "{leftover}");
        assert!(probe.exists(), "the probe was left behind");
        std::fs::remove_file(&probe).expect("clean up");
        let removed = writable_check(&ledger_dir, |path| std::fs::remove_file(path));
        assert_eq!(removed, (None, None));
        assert!(!probe.exists());
    }

    #[test]
    fn the_doctor_verdict_on_the_chain_follows_is_usable() {
        let ledger = Path::new("/ledger/calls.jsonl");
        for &state in LedgerState::ALL {
            let check = check_of(state, ReservationState::Absent);
            let findings = ledger_findings(ledger, &check, None);
            assert_eq!(findings.problems.is_empty(), state.is_usable(), "{state}");
            let is_warned = matches!(
                state,
                LedgerState::RepairableTail | LedgerState::DamagedChain
            );
            assert_eq!(!findings.warnings.is_empty(), is_warned, "{state}");
            if is_warned {
                assert!(
                    findings.warnings[0].contains(state.next_step()),
                    "{:?}",
                    findings.warnings
                );
            }
        }
    }

    #[test]
    fn a_reservation_file_is_a_problem_when_damaged_and_a_note_when_live() {
        let ledger = Path::new("/ledger/calls.jsonl");
        let damaged = ReservationState::Damaged {
            reason: "it is not a regular file".to_owned(),
            path: PathBuf::from("/ledger/calls.reservations.jsonl.tmp"),
        };
        let findings = ledger_findings(ledger, &check_of(LedgerState::Healthy, damaged), None);
        assert_eq!(findings.problems.len(), 1, "{findings:?}");
        assert!(findings.problems[0].contains("clear-reservations"));
        let live = ReservationState::Healthy {
            live_claims: 2,
            live_credits: 7,
            expired_claims: 0,
            soonest_expiry_secs: Some(540),
        };
        let findings = ledger_findings(ledger, &check_of(LedgerState::Healthy, live), None);
        assert!(findings.problems.is_empty(), "{findings:?}");
        assert_eq!(findings.notes.len(), 1, "{findings:?}");
        assert!(findings.notes[0].contains("2 live claims hold 7 credits"));
    }

    #[test]
    fn a_damaged_reservation_file_on_disk_is_a_warning_with_nothing_to_do() {
        let dir = scratch_folder("doctor", "damaged-reservations");
        let ledger_dir = dir.join("ledger");
        std::fs::create_dir_all(&ledger_dir).expect("ledger dir");
        std::fs::write(
            ledger_dir.join("calls.reservations.jsonl"),
            "{not a record}\n",
        )
        .expect("damage");
        let findings = ledger_checks(&ledger_dir);
        assert!(
            findings
                .warnings
                .iter()
                .any(|warning| warning.contains("Nothing to do by hand")),
            "{findings:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_bad_arguments_key_is_a_warning_and_an_open_folder_is_closed_by_the_next_start() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_folder("doctor", "args-key");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let key = dir.join("args.key");
        let problems = || ledger_checks(&dir).problems.join("\n");
        assert_eq!(problems(), "");
        assert!(!key.exists(), "doctor must not create the key");
        std::fs::write(&key, [7_u8; 32]).expect("key");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(problems(), "");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(problems(), "", "the next start closes it");
        std::fs::write(&key, [7_u8; 31]).expect("short key");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(problems(), "");
        let warnings = ledger_checks(&dir).warnings.join("\n");
        assert!(warnings.contains("31 bytes"), "{warnings}");
        assert!(warnings.contains("nothing to do by hand"), "{warnings}");
        assert_eq!(std::fs::read(&key).expect("key").len(), 31);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).expect("chmod");
        assert_eq!(problems(), "", "the next start closes it");
    }

    #[test]
    fn an_unparseable_bind_is_a_problem_only_for_http() {
        let bad = finished(report(
            "bad-bind",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides.bind = Some("127.0.0.1:notaport".to_owned());
                overrides
            },
        ));
        assert!(
            bad.problems
                .iter()
                .any(|problem| problem.contains("127.0.0.1:notaport")),
            "{:?}",
            bad.problems
        );
        let stdio = finished(report(
            "bad-bind-stdio",
            &[
                ("SERPER_API_KEY", "abcdefgh-test-key"),
                ("OWNSERP_BIND", "nowhere"),
            ],
            Overrides::default(),
        ));
        assert!(stdio.problems.is_empty(), "{:?}", stdio.problems);
    }

    #[cfg(unix)]
    #[test]
    fn a_bearer_token_file_is_checked_as_serve_would() {
        use std::os::unix::fs::PermissionsExt;
        let folder = scratch_folder("doctor", "token-file");
        let tokens = folder.join("tokens");
        let secret = format!("{}-0918273645AKBLCMDNEOFPGQHR", "c".repeat(8));
        std::fs::write(&tokens, format!("ci:{secret}\n")).expect("tokens");
        let with_file = || {
            let mut overrides = Overrides::default();
            overrides.http = Some(true);
            overrides.bearer_token_file = Some(tokens.clone());
            overrides
        };
        std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let private = finished(report(
            "token-private",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            with_file(),
        ));
        assert!(private.problems.is_empty(), "{:?}", private.problems);
        assert!(!text_of(&private).contains(&secret));
        std::fs::write(&tokens, format!("ci {secret}\n")).expect("a bad entry");
        let shared = finished(report(
            "token-shared",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            with_file(),
        ));
        let joined = shared.problems.join("\n");
        assert!(joined.contains("entry 1 has no name"), "{joined}");
        assert!(!joined.contains(&secret), "{joined}");
        assert!(!shared.to_json().to_string().contains(&secret));
        assert_eq!(shared.outcome_code().map(|(code, _)| code), Some(1));
    }

    #[test]
    fn the_token_store_is_counted_and_a_token_expiring_within_a_week_is_a_warning() {
        let folder = scratch_folder("doctor", "store");
        let store = folder.join("config").join("tokens.json");
        let now = unix_now();
        ownserp_core::create_token(&store, "ci", None, now, &[]).expect("create");
        let soon = ownserp_core::create_token(&store, "soon", Some(3), now, &[]).expect("create");
        ownserp_core::create_token(&store, "old", None, now, &[]).expect("create");
        ownserp_core::revoke_token(&store, "old", now).expect("revoke");
        let report = finished(report(
            "store-counts",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides.token_store = Some(store.clone());
                overrides
            },
        ));
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        let notes = report.notes.join("\n");
        assert!(
            notes.contains(&format!(
                "token store {}: 2 active, 0 expired, 1 revoked",
                store.display()
            )),
            "{notes}"
        );
        let warnings = report.warnings.join("\n");
        assert!(
            warnings.contains(&format!(
                "store token soon ({}) expires at",
                soon.entry().id()
            )),
            "{warnings}"
        );
        assert!(!warnings.contains("store token ci"), "{warnings}");
        let text = report.to_json().to_string();
        assert!(!text.contains(soon.token().expose_secret()), "{text}");
    }

    #[test]
    fn the_http_preview_names_the_create_command_when_no_token_is_usable() {
        let folder = scratch_folder("doctor", "store-empty");
        let store = folder.join("tokens.json");
        let report = finished(report(
            "store-empty",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides.token_store = Some(store.clone());
                overrides
            },
        ));
        let joined = report.problems.join("\n");
        assert!(
            joined.contains("serve --http needs a bearer token on every bind"),
            "{joined}"
        );
        let create = format!(
            "ownserp token create <name> --token-store {}",
            store.display()
        );
        assert!(joined.contains(&create), "{joined}");
        assert!(!joined.contains("require_token"), "{joined}");
        assert!(
            !joined.contains("keeps its last good version"),
            "a missing token is not a store read failure: {joined}"
        );
        assert!(
            report.notes.join("\n").contains("not present yet"),
            "{:?}",
            report.notes
        );
        let stdio = finished(report_stdio(&store));
        assert!(stdio.problems.is_empty(), "{:?}", stdio.problems);
        let note = format!(
            "serve --http refuses to start: no usable bearer token; create one with {create}"
        );
        assert!(stdio.notes.contains(&note), "{:?}", stdio.notes);
        assert!(
            !report
                .notes
                .iter()
                .any(|line| line.starts_with("serve --http refuses")),
            "the HTTP preview reports it once, as a problem: {:?}",
            report.notes
        );
    }

    #[test]
    fn an_unreadable_store_names_the_readiness_code_it_causes() {
        let folder = scratch_folder("doctor", "store-unreadable");
        let store = folder.join("config").join("tokens.json");
        ownserp_core::create_token(&store, "ci", None, unix_now(), &[]).expect("create");
        std::fs::write(&store, "{broken").expect("damage");
        let http = finished(report(
            "store-unreadable-http",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides.token_store = Some(store.clone());
                overrides
            },
        ));
        let problem = http
            .problems
            .iter()
            .find(|line| line.contains("is not valid token store JSON"))
            .expect("the store problem");
        assert!(
            problem.contains("ownserp.token_store_unreadable"),
            "{problem}"
        );
        assert!(problem.contains("keeps its last good version"), "{problem}");
        let stdio = finished(report_stdio(&store));
        let warning = stdio
            .warnings
            .iter()
            .find(|line| line.contains("is not valid token store JSON"))
            .expect("the store warning");
        assert!(
            warning.contains("ownserp.token_store_unreadable"),
            "{warning}"
        );
        let healthy = folder.join("healthy").join("tokens.json");
        ownserp_core::create_token(&healthy, "ci", None, unix_now(), &[]).expect("create");
        let fine = finished(report_stdio(&healthy));
        let all = format!("{:?}{:?}", fine.problems, fine.warnings);
        assert!(!all.contains("token_store_unreadable"), "{all}");
    }

    fn report_stdio(store: &Path) -> Resolved {
        report("store-stdio", &[("SERPER_API_KEY", "abcdefgh-test-key")], {
            let mut overrides = Overrides::default();
            overrides.token_store = Some(store.to_path_buf());
            overrides
        })
    }

    #[test]
    fn a_profile_that_sets_the_removed_require_token_key_is_a_problem_naming_token_create() {
        let report = finished(report_with_profile(
            "require-removed",
            &[("SERPER_API_KEY", "abcdefgh-test-key"), DOCTOR_TOKEN],
            "require_token = false\n",
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides
            },
        ));
        let joined = report.problems.join("\n");
        assert!(
            joined.contains("sets require_token, which is removed because serve --http now requires a bearer token on every bind"),
            "{joined}"
        );
        assert!(joined.contains("ownserp token create <name>"), "{joined}");
        assert!(
            !report
                .warnings
                .iter()
                .any(|line| line.contains("runs open")),
            "{:?}",
            report.warnings
        );
    }

    #[test]
    fn a_store_of_only_revoked_tokens_notes_that_serve_http_refuses_to_start() {
        let folder = scratch_folder("doctor", "store-revoked-only");
        let store = folder.join("config").join("tokens.json");
        let now = ownserp_core::unix_now();
        ownserp_core::create_token(&store, "old", None, now, &[]).expect("create");
        ownserp_core::revoke_token(&store, "old", now).expect("revoke");
        let stdio = finished(report_stdio(&store));
        assert!(
            stdio
                .notes
                .iter()
                .any(|note| note.starts_with("serve --http refuses to start")),
            "{:?}",
            stdio.notes
        );
        let with_static = finished(report(
            "store-revoked-static",
            &[("SERPER_API_KEY", "abcdefgh-test-key"), DOCTOR_TOKEN],
            {
                let mut overrides = Overrides::default();
                overrides.token_store = Some(store);
                overrides
            },
        ));
        assert!(
            !with_static
                .notes
                .iter()
                .any(|note| note.starts_with("serve --http refuses to start")),
            "{:?}",
            with_static.notes
        );
    }

    #[test]
    fn the_caller_policy_is_a_note_when_it_reads_and_a_warning_when_it_does_not() {
        let dir = scratch_folder("doctor", "caller-policy");
        let store = dir.join("tokens.json");
        let policy = dir.join("callers.json");
        let write = |body: &str| {
            std::fs::write(&policy, body).expect("policy");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&policy, std::fs::Permissions::from_mode(0o600))
                    .expect("owner-only policy");
            }
        };
        let http = |label: &str| {
            finished(report(
                label,
                &[("SERPER_API_KEY", "abcdefgh-test-key"), DOCTOR_TOKEN],
                {
                    let mut overrides = Overrides::default();
                    overrides.http = Some(true);
                    overrides.token_store = Some(store.clone());
                    overrides
                },
            ))
        };
        write(r#"{"callers": {"ci": {"tools": ["search"], "creditsPerDay": 50}}}"#);
        let good = http("caller-policy-good");
        let notes = good.notes.join("\n");
        assert!(notes.contains("callers.json: rules for 1 (ci)"), "{notes}");
        write(r#"{"callers": {"gamma": {"callsPerDay": 5}}}"#);
        let caller_without_token = http("caller-policy-unnamed");
        assert!(
            caller_without_token.problems.is_empty(),
            "{:?}",
            caller_without_token.problems
        );
        let notes = caller_without_token.notes.join("\n");
        assert!(notes.contains("no bearer token is named gamma"), "{notes}");
        write(r#"{"callers": {"ci": {"callsPerDay": "many", "creditsPerDay": 0}}}"#);
        let odd = http("caller-policy-odd-numbers");
        assert!(odd.problems.is_empty(), "{:?}", odd.problems);
        let notes = odd.notes.join("\n");
        assert!(notes.contains("callsPerDay of ci is \"many\""), "{notes}");
        assert!(
            notes.contains("for ci, creditsPerDay is 0, with 0 used"),
            "{notes}"
        );
        write(r#"{"callers": {"ci": {"tools": []}}}"#);
        let empty = http("caller-policy-empty");
        assert!(empty.problems.is_empty(), "{:?}", empty.problems);
        let warnings = empty.warnings.join("\n");
        assert!(
            warnings.contains("the entry of ci in callers.json: it holds an empty tools list"),
            "{warnings}"
        );
        write("{");
        let broken = http("caller-policy-broken");
        assert!(broken.problems.is_empty(), "{:?}", broken.problems);
        let warnings = broken.warnings.join("\n");
        assert!(warnings.contains("lets no caller use a tool"), "{warnings}");
    }
}
