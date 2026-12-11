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
use crate::output::{finish_after_print, print, removed_variables_warning, setting_lines};
use crate::runtime;

const LARGE_LEDGER_BYTES: u64 = 64 * 1024 * 1024;
const UNCAPPED_SPEND_WARNING: &str = Settings::UNCAPPED_SPEND_WARNING;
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

fn health_line(health: &HealthProbe) -> String {
    match health {
        HealthProbe::Answered(body) => format!("upstream status: {body}"),
        HealthProbe::Rejected { status } => {
            format!("upstream status: api.serper.dev/health answered {status}")
        }
        HealthProbe::Failed { reason } => {
            format!("upstream status: no answer from api.serper.dev/health ({reason})")
        }
        _ => "upstream status: no answer from api.serper.dev/health".to_owned(),
    }
}

fn account_line(account: &AccountProbe) -> String {
    match account {
        AccountProbe::Answered { status, .. } if key_rejected(account) => {
            format!("account balance: the key was rejected (HTTP {status})")
        }
        AccountProbe::Answered {
            credits: Some(credits),
            ..
        } => format!("account balance: {credits} credits"),
        AccountProbe::Answered { status, .. } => format!(
            "account balance: not reported; GET /account answered {status} without a balance"
        ),
        AccountProbe::NoKey => "account balance: not reported; no API key is attached".to_owned(),
        AccountProbe::Failed { reason } => {
            format!("account balance: not reported; GET /account failed ({reason})")
        }
        _ => "account balance: not reported; the probe was cancelled".to_owned(),
    }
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
    key_missing: bool,
    upstream: Upstream,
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
    let skill = crate::skill::current_skill_state();
    report.problems.extend(skill.problems());
    let passage_model = passage_model_rows();
    report.warnings.extend(passage_model.2);
    report.warnings.extend(shadowing_binary_warning(
        std::env::var_os("PATH").as_deref(),
        std::env::current_exe().ok().as_deref(),
    ));
    if let Ok(binary) = std::env::current_exe() {
        report
            .warnings
            .extend(crate::old_builds::warning(&crate::old_builds::running(
                &binary,
            )));
    }
    let mut extra_lines = skill.text_lines();
    extra_lines.extend(passage_model.0);
    let lines = with_skill_lines(report.text_lines(), extra_lines);
    let mut document = with_skill_json(report.to_json(), skill.to_json());
    if let Value::Object(fields) = &mut document {
        fields.insert("passageModel".to_owned(), passage_model.1);
    }
    let printed = print(json, &document, &lines);
    finish_after_print(report.outcome(), printed)
}

fn with_skill_lines(mut lines: Vec<String>, skill: Vec<String>) -> Vec<String> {
    let at = lines
        .iter()
        .position(|line| line.starts_with("problems:"))
        .unwrap_or(lines.len());
    lines.splice(at..at, skill);
    lines
}

fn passage_model_rows() -> (Vec<String>, Value, Option<String>) {
    match ownserp_core::passage_model_directory() {
        Ok(directory) => {
            let state = ownserp_core::passage_model_state(&directory);
            (
                crate::passage_model::doctor_lines(&state, &directory),
                crate::passage_model::doctor_json(&state, &directory),
                crate::passage_model::doctor_warning(&state, &directory),
            )
        }
        Err(error) => (
            vec![
                "passage model:".to_owned(),
                format!("  not checked; {error}"),
            ],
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

fn with_skill_json(mut document: Value, skill: Value) -> Value {
    if let Value::Object(fields) = &mut document {
        fields.insert("skill".to_owned(), skill);
    }
    document
}

enum Resolved {
    Ready(Box<Settings>, Report),
    Done(Report),
}

fn resolve(
    overrides: Overrides,
    load: impl FnOnce(Overrides) -> ownserp_core::Result<(Settings, Vec<String>)>,
) -> Resolved {
    let (settings, mut problems) = match load(overrides) {
        Ok(pair) => pair,
        Err(error) => {
            return Resolved::Done(Report {
                rows: Vec::new(),
                keychain_error: None,
                problems: vec![error.to_string()],
                warnings: Vec::new(),
                notes: Vec::new(),
                key_missing: false,
                upstream: Upstream::Skipped("the settings could not be resolved"),
            });
        }
    };
    problems.extend(settings.serve_refusals().iter().map(ToString::to_string));
    name_store_consequence(&mut problems, &settings);
    problems.extend(bind_problem(&settings));
    let mut warnings: Vec<String> = removed_variables_warning(&settings.removed_variables())
        .into_iter()
        .collect();
    if !settings.spending_is_capped() {
        warnings.push(UNCAPPED_SPEND_WARNING.to_owned());
    }
    warnings.extend(settings.per_call_ceiling_warning());
    warnings.extend(
        ownserp_core::tools_closed_by_limits(&settings)
            .into_iter()
            .map(|(tool, reason)| {
                format!(
                    "{tool} {reason}, so every {tool} call is refused before it is sent; raise the limit, or turn {tool} off with allowed_tools"
                )
            }),
    );
    let ledger_dir = settings.ledger_dir();
    let mut notes = Vec::new();
    if !ledger_dir.as_os_str().is_empty() {
        let findings = ledger_checks(ledger_dir);
        problems.extend(findings.problems);
        warnings.extend(findings.warnings);
        notes = findings.notes;
    }
    let tokens = token_findings(&settings, unix_now());
    problems.extend(tokens.problems);
    warnings.extend(tokens.warnings);
    notes.extend(tokens.notes);
    match ownserp_core::caller_policy_note(&settings) {
        Ok(note) => notes.push(note),
        Err(error) if settings.http() => problems.push(error.to_string()),
        Err(error) => warnings.push(format!(
            "{error}; serve --http refuses to start until it is fixed"
        )),
    }
    let key_missing = settings.api_key_source() == ApiKeySource::Missing;
    let report = Report {
        rows: settings.describe(),
        keychain_error: settings.api_key_error().map(str::to_owned),
        key_missing,
        upstream: Upstream::Skipped("the settings have problems; fix them first"),
        problems,
        warnings,
        notes,
    };
    if !report.problems.is_empty() {
        return Resolved::Done(report);
    }
    if key_missing {
        return Resolved::Done(Report {
            upstream: Upstream::Skipped("no API key is configured"),
            ..report
        });
    }
    Resolved::Ready(Box::new(settings), report)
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
                Ok(Some(store))
            }
            Err(_) if settings.http() => Err(()),
            Err(error) => {
                findings.warnings.push(format!(
                    "{error}; serve --http refuses to start until it is fixed; {STORE_UNREADABLE_CONSEQUENCE}"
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

const STORE_UNREADABLE_CONSEQUENCE: &str = "a server already running on this store keeps its last good copy for 60 seconds, then refuses store tokens and its /readyz answers 503 with ownserp.token_store_unreadable until the store reads again";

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
                "run `ownserp audit rotate` to archive it and start a fresh chain, which also resets the session budget",
                flag.as_deref()
            )
        ));
    }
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
    } else if chain.state == LedgerState::RepairableTail {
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
    fn text_lines(&self) -> Vec<String> {
        let mut lines = vec![format!("OwnSERP {}", env!("CARGO_PKG_VERSION"))];
        if !self.rows.is_empty() {
            lines.push("settings:".to_owned());
            lines.extend(self.rows.iter().flat_map(setting_lines));
        }
        if let Some(error) = &self.keychain_error {
            lines.push(format!("keychain error: {error}"));
        }
        if self.problems.is_empty() {
            lines.push("problems: none".to_owned());
        } else {
            lines.push(format!("problems: {}", self.problems.len()));
            lines.extend(self.problems.iter().map(|problem| format!("  - {problem}")));
        }
        if !self.warnings.is_empty() {
            lines.push(format!("warnings: {}", self.warnings.len()));
            lines.extend(self.warnings.iter().map(|warning| format!("  - {warning}")));
        }
        if !self.notes.is_empty() {
            lines.push(format!("notes: {}", self.notes.len()));
            lines.extend(self.notes.iter().map(|note| format!("  - {note}")));
        }
        match &self.upstream {
            Upstream::Skipped(reason) => lines.push(format!("upstream probe: skipped, {reason}")),
            Upstream::Probed { health, account } => {
                lines.push(health_line(health));
                lines.push(account_line(account));
            }
        }
        if self.problems.is_empty() && self.key_missing {
            lines.push(format!("result: {}", self.missing_key_message()));
        }
        lines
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
        if self.key_missing {
            return Some((exit::AUTH, self.missing_key_message()));
        }
        match &self.upstream {
            Upstream::Probed { account, .. } if key_rejected(account) => Some((
                exit::AUTH,
                "the API key was rejected; set a valid one".to_owned(),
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

    fn outcome(&self) -> anyhow::Result<()> {
        match self.outcome_code() {
            Some((code, message)) => Err(CommandExit::error(code, message)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use ownserp_core::{ExposeSecret, SecretString};

    use super::*;
    use crate::scratch::scratch_folder;

    fn report(label: &str, pairs: &[(&str, &str)], overrides: Overrides) -> Resolved {
        report_with_profile(label, pairs, "", overrides)
    }

    fn report_with_profile(
        label: &str,
        pairs: &[(&str, &str)],
        profile_text: &str,
        overrides: Overrides,
    ) -> Resolved {
        let map: BTreeMap<String, String> = pairs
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
                |name| map.get(name).cloned(),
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
        let text = report.text_lines().join("\n");
        assert!(
            text.contains("request_timeout_secs is 0; use 1 to 600"),
            "{text}"
        );
        assert!(text.contains("cache_max_bytes is 2147483648"), "{text}");
        assert!(
            text.contains("bind: 127.0.0.1:2222 (environment, OWNSERP_BIND)"),
            "{text}"
        );
        assert!(text.contains("request_timeout_secs: 30 (default, after a problem)"));
        assert!(!text.contains("abcdefgh-test-key"));
        assert!(text.contains("upstream probe: skipped"));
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
        assert!(joined.contains("needs a spending cap"), "{joined}");
        assert!(!joined.contains("short-secret-value"), "{joined}");
        let text = report.text_lines().join("\n");
        assert!(text.contains("bearer_tokens: ci (environment"), "{text}");
        assert!(!text.contains("short-secret-value"), "{text}");
    }

    #[test]
    fn a_missing_key_exits_with_the_auth_code() {
        let report = finished(report("nokey", &[], Overrides::default()));
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(report.outcome_code().map(|(code, _)| code), Some(3));
        let text = report.text_lines().join("\n");
        assert!(text.contains("result: no API key"));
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
    fn the_skill_rows_sit_before_the_problems_and_in_the_json_document() {
        let report = finished(report("skill-rows", &[], Overrides::default()));
        let skill = vec!["skill:".to_owned(), "  codex: current".to_owned()];
        let lines = with_skill_lines(report.text_lines(), skill.clone());
        let at = lines
            .iter()
            .position(|line| line == "skill:")
            .expect("skill");
        assert_eq!(lines.get(at + 1), skill.get(1));
        assert!(
            lines
                .get(at + 2)
                .is_some_and(|line| line.starts_with("problems:"))
        );
        let document = with_skill_json(report.to_json(), json!({"autoInstall": "off"}));
        assert_eq!(document["skill"]["autoInstall"], "off");
        assert!(document["settings"].is_array());
    }

    #[test]
    fn a_probe_result_decides_the_exit_code() {
        let base = || Report {
            rows: Vec::new(),
            keychain_error: None,
            problems: Vec::new(),
            warnings: Vec::new(),
            notes: Vec::new(),
            key_missing: false,
            upstream: Upstream::Skipped("test"),
        };
        let answered = |status, credits| AccountProbe::Answered { status, credits };
        let up = || HealthProbe::Answered(json!({"status": "ok"}));
        let rejected = Report {
            upstream: Upstream::Probed {
                health: up(),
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
            silent.text_lines().contains(
                &"upstream status: no answer from api.serper.dev/health (connection refused)"
                    .to_owned()
            )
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
        assert!(refused.text_lines().contains(
            &"account balance: not reported; GET /account failed (timed out)".to_owned()
        ));
        let healthy = Report {
            upstream: Upstream::Probed {
                health: up(),
                account: answered(200, Some(10)),
            },
            ..base()
        };
        assert!(healthy.outcome_code().is_none());
        assert_eq!(healthy.to_json()["upstream"]["balanceCredits"], 10);
        assert!(healthy.text_lines().join("\n").contains("10 credits"));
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
        let text = report.text_lines().join("\n");
        assert!(text.contains("keychain error:"), "{text}");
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
    fn uncapped_spending_is_one_warning_and_leaves_the_exit_code_alone() {
        let open = finished(report(
            "uncapped",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            Overrides::default(),
        ));
        assert!(open.problems.is_empty(), "{:?}", open.problems);
        assert_eq!(open.warnings, vec![UNCAPPED_SPEND_WARNING.to_owned()]);
        assert!(open.outcome_code().is_none());
        let text = open.text_lines().join("\n");
        assert!(text.contains("warnings: 1"), "{text}");
        assert!(text.contains(UNCAPPED_SPEND_WARNING), "{text}");
        assert_eq!(open.to_json()["warnings"][0], UNCAPPED_SPEND_WARNING);
        let capped = finished(report_with_profile(
            "capped-budget",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            "session_budget_credits = 10\n",
            Overrides::default(),
        ));
        assert!(capped.warnings.is_empty(), "{:?}", capped.warnings);
        let ceiling_only = finished(report_with_profile(
            "capped-ceiling",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            "per_call_credit_ceiling = 10\n",
            Overrides::default(),
        ));
        assert_eq!(
            ceiling_only.warnings,
            vec![UNCAPPED_SPEND_WARNING.to_owned()]
        );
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
    fn spend_cap_the_http_preview_refuses_an_open_bind_without_a_budget() {
        let uncapped = open_bind_report("spend-cap-uncapped", "");
        assert_eq!(uncapped.problems.len(), 1, "{:?}", uncapped.problems);
        let problem = &uncapped.problems[0];
        for expected in [
            "set the session_budget_credits profile key",
            "the per_call_credit_ceiling profile key to cap one call",
            "ownserp doctor --http --bind 0.0.0.0:8777",
            "loopback bind",
        ] {
            assert!(problem.contains(expected), "{expected}: {problem}");
        }
        assert_eq!(uncapped.outcome_code().map(|(code, _)| code), Some(1));
    }

    #[test]
    fn spend_cap_a_budget_lifts_the_open_bind_refusal_and_the_loopback_only_warns() {
        let budget_only = open_bind_report("spend-cap-budget", "session_budget_credits = 500\n");
        assert!(
            budget_only.problems.is_empty(),
            "{:?}",
            budget_only.problems
        );
        assert_eq!(budget_only.warnings.len(), 1, "{:?}", budget_only.warnings);
        assert!(
            budget_only.warnings[0].contains("set the per_call_credit_ceiling profile key"),
            "{:?}",
            budget_only.warnings
        );

        let both = open_bind_report(
            "spend-cap-both",
            "session_budget_credits = 500\nper_call_credit_ceiling = 100\n",
        );
        assert!(both.problems.is_empty(), "{:?}", both.problems);
        assert!(both.warnings.is_empty(), "{:?}", both.warnings);

        let loopback = finished(report(
            "spend-cap-loopback",
            &[("SERPER_API_KEY", "abcdefgh-test-key"), DOCTOR_TOKEN],
            {
                let mut overrides = Overrides::default();
                overrides.http = Some(true);
                overrides
            },
        ));
        assert!(loopback.problems.is_empty(), "{:?}", loopback.problems);
        assert_eq!(loopback.warnings, vec![UNCAPPED_SPEND_WARNING.to_owned()]);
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
        let text = report.text_lines().join("\n");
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
        std::fs::write(
            ledger_dir.join("calls.reservations.jsonl"),
            "{not a record}\n",
        )
        .expect("damage");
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
            let warned = state == LedgerState::RepairableTail;
            assert_eq!(!findings.warnings.is_empty(), warned, "{state}");
            if warned {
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
            reason: "it ends with a partial line".to_owned(),
            path: PathBuf::from("/ledger/calls.reservations.jsonl"),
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
    fn a_damaged_reservation_file_on_disk_is_a_doctor_problem() {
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
                .problems
                .iter()
                .any(|problem| problem.contains("ownserp audit clear-reservations")),
            "{findings:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_bad_arguments_key_is_a_problem() {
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
        assert!(problems().contains("chmod 600"), "{}", problems());
        std::fs::write(&key, [7_u8; 31]).expect("short key");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(problems().contains("31 bytes"), "{}", problems());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).expect("chmod");
        assert!(problems().contains("chmod go-w"), "{}", problems());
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
        assert!(!private.text_lines().join("\n").contains(&secret));
        std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let shared = finished(report(
            "token-shared",
            &[("SERPER_API_KEY", "abcdefgh-test-key")],
            with_file(),
        ));
        let joined = shared.problems.join("\n");
        assert!(joined.contains("chmod 600"), "{joined}");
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
            !joined.contains("keeps its last good copy"),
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
        assert!(problem.contains("/readyz answers 503"), "{problem}");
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
    fn the_caller_policy_is_a_note_when_it_reads_and_a_problem_for_http_when_it_does_not() {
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
        let bad = http("caller-policy-bad");
        let problems = bad.problems.join("\n");
        assert!(problems.contains("gamma"), "{problems}");
    }
}
