use std::path::{Path, PathBuf};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    Error, Ledger, LedgerCheck, LedgerState, Overrides, ReservationState, Settings,
    ledger_file_path,
};

use crate::cli::{AuditAction, AuditArgs, PathArgs};
use crate::exit::{self, CommandExit};
use crate::output::{
    commands_in, core_problem, finish_after_print, plural, print, problem_from, shell_word,
};
use crate::ui::{Check, Page, Problem, Report, Row, Section, Status};

const REWRITE_NOTE: &str = "each running ownserp process that holds credits writes its claim again at its next heartbeat, within 60 seconds";
const NOTHING_REMOVED: &str = "nothing was removed; pass --yes to remove the files listed above";
const FRESH_COUNT: &str = "Counted per ledger chain, so the fresh chain starts the count at zero.";

pub(crate) fn run(args: AuditArgs) -> anyhow::Result<()> {
    match args.action {
        AuditAction::Verify {
            ledger_file,
            paths,
            json,
        } => {
            let outcome = verification(ledger_file, paths.into_overrides());
            let printed = print(json, &outcome.to_json(), |page| {
                page.report(&outcome.report())
            });
            finish_after_print(outcome.result(), printed)
        }
        AuditAction::Rotate {
            ledger_file,
            paths,
            archive_damaged,
            dry_run,
            json,
        } => {
            let path = resolve(ledger_file, paths.into_overrides())?;
            let rotation = if dry_run {
                Rotation::planned(path, archive_damaged)?
            } else {
                Rotation::done(path, archive_damaged)?
            };
            print(json, &rotation.to_json(), |page| rotation.draw(page))
        }
        AuditAction::Remove { paths, yes, json } => {
            let command = format!("ownserp audit remove{} --yes", typed_paths(&paths));
            let dir = Settings::ledger_dir_only(paths.into_overrides())
                .context("resolving the ledger directory")?;
            remove(&dir, yes, json, &command)
        }
        AuditAction::ClearReservations {
            ledger_file,
            paths,
            json,
            yes,
        } => {
            let path = resolve(ledger_file, paths.into_overrides())?;
            clear(&path, ledger_flag(&path).as_deref(), json, yes)
        }
    }
}

fn typed_paths(paths: &PathArgs) -> String {
    [
        ("--profile", &paths.profile),
        ("--ledger-dir", &paths.ledger_dir),
    ]
    .into_iter()
    .filter_map(|(flag, path)| Some(format!(" {flag} {}", path_word(path.as_deref()?))))
    .collect()
}

#[derive(Debug)]
struct Rotation {
    ledger: PathBuf,
    rows: u64,
    archive: Option<PathBuf>,
    archive_damaged: bool,
}

impl Rotation {
    fn done(ledger: PathBuf, archive_damaged: bool) -> anyhow::Result<Self> {
        let (rows, archive) = if archive_damaged {
            ownserp_core::rotate_damaged(&ledger).context("archiving the damaged ledger")?
        } else {
            ownserp_core::rotate(&ledger).context("rotating the ledger")?
        };
        Ok(Self {
            ledger,
            rows,
            archive: Some(archive),
            archive_damaged,
        })
    }

    fn planned(ledger: PathBuf, archive_damaged: bool) -> anyhow::Result<Self> {
        let chain = Ledger::check(&ledger).chain;
        let is_archivable = match chain.state {
            LedgerState::Absent => false,
            LedgerState::DamagedChain | LedgerState::Foreign => archive_damaged,
            state => state.is_usable(),
        };
        if !is_archivable {
            let message = if chain.state == LedgerState::Absent {
                format!(
                    "no ledger at {}; there is nothing to rotate",
                    ledger.display()
                )
            } else {
                format!(
                    "the ledger at {} cannot be rotated ({}); {}",
                    ledger.display(),
                    chain.detail,
                    scoped(&chain.next_step, ledger_flag(&ledger).as_deref())
                )
            };
            return Err(CommandExit::error(exit::FAILURE, message));
        }
        Ok(Self {
            ledger,
            rows: chain.rows,
            archive: None,
            archive_damaged,
        })
    }

    fn draw(&self, page: &mut Page) {
        let rows = if self.archive_damaged {
            format!("{} good rows counted", self.rows)
        } else {
            format!("{} rows verified, hash chain intact", self.rows)
        };
        let Some(archive) = &self.archive else {
            page.change(
                "Would archive the ledger and start a fresh one.",
                vec![
                    Row::path("File", &self.ledger),
                    Row::new("Rows", &rows),
                    Row::new("Credits", FRESH_COUNT),
                ],
            );
            return;
        };
        page.change(
            "Archived the ledger.",
            vec![
                Row::path("File", archive),
                Row::new("Rows", &rows),
                Row::new("Credits", FRESH_COUNT),
                Row::new("Next", &next_write_message(&self.ledger)),
            ],
        );
    }

    fn to_json(&self) -> Value {
        json!({
            "dryRun": self.archive.is_none(),
            "ledger": self.ledger.display().to_string(),
            "archive": self.archive.as_ref().map(|archive| archive.display().to_string()),
            "rows": self.rows,
            "archiveDamaged": self.archive_damaged,
        })
    }
}

pub(crate) fn ledger_flag(path: &Path) -> Option<String> {
    // Only a comparison, so it never brings the default profile up to date.
    let default =
        Settings::ledger_dir_only_with(Overrides::default(), |name| std::env::var(name).ok())
            .ok()
            .map(|dir| ledger_file_path(&dir));
    (default.as_deref() != Some(path)).then(|| format!("--ledger-file {}", path_word(path)))
}

fn path_word(path: &Path) -> String {
    shell_word(&path.display().to_string())
}

pub(crate) fn scoped(step: &str, flag: Option<&str>) -> String {
    let Some(flag) = flag else {
        return step.to_owned();
    };
    step.split('`')
        .enumerate()
        .map(|(index, piece)| {
            if index % 2 == 1 && piece.starts_with("ownserp audit ") {
                format!("{piece} {flag}")
            } else {
                piece.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("`")
}

fn draw_files(page: &mut Page, removed: &[PathBuf], planned: &[PathBuf], details: Vec<Row>) {
    let (words, files) = if removed.is_empty() {
        ("Would remove", planned)
    } else {
        ("Removed", removed)
    };
    let count = match files.len() {
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    };
    let rows = files.iter().map(|path| Row::path("File", path));
    page.change(&format!("{words} {count}."), rows.chain(details).collect());
}

fn remove(dir: &Path, yes: bool, json: bool, command: &str) -> anyhow::Result<()> {
    let (removed, planned, failure) = if yes {
        let (removed, failure) = ownserp_core::remove(dir);
        (removed, Vec::new(), failure)
    } else {
        (Vec::new(), planned_removals(dir)?, None)
    };
    let value = json!({
        "removed": displayed(&removed),
        "wouldRemove": displayed(&planned),
    });
    let is_empty = removed.is_empty() && planned.is_empty();
    let printed = if is_empty && failure.is_some() && !json {
        Ok(())
    } else {
        print(json, &value, |page| {
            if is_empty {
                page.sentence(&format!("There is nothing to remove in {}.", dir.display()));
            } else {
                draw_files(page, &removed, &planned, Vec::new());
            }
        })
    };
    let outcome = match failure {
        Some(error) => Err(anyhow::Error::from(error).context(format!(
            "removing the local ledger files stopped after {} of them; the lines above name what is already gone",
            removed.len()
        ))),
        None if planned.is_empty() => Ok(()),
        None => Err(CommandExit::with_commands(
            exit::USAGE,
            NOTHING_REMOVED,
            vec![command.to_owned()],
        )),
    };
    finish_after_print(outcome, printed)
}

fn planned_removals(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    ownserp_core::removable_files(dir)
        .with_context(|| format!("listing the ledger files in {}", dir.display()))
}

fn clear(ledger: &Path, flag: Option<&str>, json: bool, yes: bool) -> anyhow::Result<()> {
    let claims = Claims::inspect(ledger);
    let (removed, planned) = if yes {
        let removed = ownserp_core::clear_reservations(ledger).with_context(|| {
            format!("clearing the reservation file beside {}", ledger.display())
        })?;
        (removed, Vec::new())
    } else {
        (Vec::new(), ownserp_core::reservation_files(ledger))
    };
    let printed = print(json, &clear_json(&removed, &planned, &claims), |page| {
        draw_clear(page, ledger, &removed, &planned, &claims);
    });
    let outcome = if planned.is_empty() {
        Ok(())
    } else {
        let command = scoped("`ownserp audit clear-reservations --yes`", flag);
        Err(CommandExit::with_commands(
            exit::USAGE,
            NOTHING_REMOVED,
            commands_in(&command),
        ))
    };
    finish_after_print(outcome, printed)
}

fn draw_clear(
    page: &mut Page,
    ledger: &Path,
    removed: &[PathBuf],
    planned: &[PathBuf],
    claims: &Claims,
) {
    if removed.is_empty() && planned.is_empty() {
        page.sentence(&format!(
            "There is nothing to remove beside {}.",
            ledger.display()
        ));
        return;
    }
    let mut details = vec![Row::new("Claims", &claims.line(removed.is_empty()))];
    if !removed.is_empty() {
        details.push(Row::new("Next", &format!("{REWRITE_NOTE}.")));
    }
    draw_files(page, removed, planned, details);
}

fn clear_json(removed: &[PathBuf], planned: &[PathBuf], claims: &Claims) -> Value {
    json!({
        "removed": displayed(removed),
        "wouldRemove": displayed(planned),
        "note": (!removed.is_empty()).then_some(REWRITE_NOTE),
        "claims": claims.to_json(),
    })
}

#[derive(Debug)]
struct Claims {
    state: ReservationState,
    expired_credits: Option<u64>,
}

impl Claims {
    fn inspect(ledger: &Path) -> Self {
        Self {
            state: Ledger::inspect_reservations(ledger),
            expired_credits: Ledger::expired_reservation_credits(ledger)
                .map(ownserp_core::Credits::get),
        }
    }

    fn line(&self, is_preview: bool) -> String {
        let verb = if is_preview { "holds" } else { "held" };
        match &self.state {
            ReservationState::Healthy {
                live_claims,
                live_credits,
                expired_claims,
                ..
            } => format!(
                "the reservation file {verb} {} ({}) and {} ({})",
                plural(*live_claims, "live claim"),
                plural(*live_credits, "credit"),
                plural(*expired_claims, "expired claim"),
                plural(self.expired_credits.unwrap_or(0), "credit")
            ),
            ReservationState::Repairable { reason, .. } => format!(
                "the reservation file is damaged ({reason}); the next paid call keeps the claims that can be read"
            ),
            ReservationState::Damaged { reason, .. } => {
                format!(
                    "the reservation file is damaged ({reason}), so its claims cannot be counted"
                )
            }
            ReservationState::Newer { .. } => {
                format!("{}, so its claims cannot be counted", self.state.detail())
            }
            _ => "the reservation file holds no claims".to_owned(),
        }
    }

    fn to_json(&self) -> Value {
        match &self.state {
            ReservationState::Healthy {
                live_claims,
                live_credits,
                expired_claims,
                ..
            } => json!({
                "state": self.state.as_str(),
                "liveClaims": live_claims,
                "liveCredits": live_credits,
                "expiredClaims": expired_claims,
                "expiredCredits": self.expired_credits.unwrap_or(0),
            }),
            ReservationState::Repairable { reason, .. }
            | ReservationState::Damaged { reason, .. } => json!({
                "state": self.state.as_str(),
                "reason": reason,
            }),
            ReservationState::Newer { .. } => json!({
                "state": self.state.as_str(),
                "reason": self.state.detail(),
            }),
            _ => json!({
                "state": self.state.as_str(),
                "liveClaims": 0,
                "liveCredits": 0,
                "expiredClaims": 0,
                "expiredCredits": 0,
            }),
        }
    }
}

fn displayed(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect()
}

#[derive(Debug)]
enum Verification {
    Checked {
        path: PathBuf,
        is_given: bool,
        flag: Option<String>,
        check: LedgerCheck,
    },
    Unresolved(Error),
}

fn verification(ledger_file: Option<PathBuf>, overrides: Overrides) -> Verification {
    let is_given = ledger_file.is_some();
    let path = match ledger_file {
        Some(path) => path,
        None => match Settings::ledger_dir_only(overrides) {
            Ok(dir) => ledger_file_path(&dir),
            Err(error) => return Verification::Unresolved(error),
        },
    };
    let check = Ledger::check(&path);
    let flag = ledger_flag(&path);
    Verification::Checked {
        path,
        is_given,
        flag,
        check,
    }
}

impl Verification {
    fn missing(&self) -> bool {
        matches!(self, Self::Checked { is_given: true, check, .. } if check.chain.state == LedgerState::Absent)
    }

    fn healthy(&self) -> bool {
        match self {
            Self::Checked { check, .. } => {
                !self.missing()
                    && check.is_usable()
                    && check.chain.state != LedgerState::DamagedChain
            }
            Self::Unresolved(_) => false,
        }
    }

    fn flag(&self) -> Option<&str> {
        match self {
            Self::Checked { flag, .. } => flag.as_deref(),
            Self::Unresolved(_) => None,
        }
    }

    fn report(&self) -> Report {
        let title = format!("ownserp {} audit verify", ownserp_core::VERSION);
        let (path, check) = match self {
            Self::Checked { path, check, .. } => (path, check),
            Self::Unresolved(error) => {
                return Report {
                    title,
                    sections: Vec::new(),
                    not_run: vec!["hash chain".to_owned(), "reservations".to_owned()],
                    not_run_reason: "the ledger directory could not be resolved".to_owned(),
                    problems: vec![(Status::Failed, core_problem(error))],
                    result: Status::Failed,
                };
            }
        };
        let (chain, mut problems) = self.chain_check(path, check);
        let (reservations, problem) = self.reservation_check(&check.reservations);
        problems.extend(problem);
        let result = if !self.healthy() {
            Status::Failed
        } else if problems.is_empty() {
            Status::Ok
        } else {
            Status::Warning
        };
        Report {
            title,
            sections: vec![Section {
                heading: "Ledger",
                checks: vec![chain, reservations],
                note: String::new(),
            }],
            not_run: Vec::new(),
            not_run_reason: String::new(),
            problems,
            result,
        }
    }

    fn chain_check(&self, path: &Path, check: &LedgerCheck) -> (Check, Vec<(Status, Problem)>) {
        let chain = &check.chain;
        let place = path.display();
        let (status, value) = match chain.state {
            LedgerState::Absent if self.missing() => {
                (Status::Failed, format!("no ledger at {place}"))
            }
            LedgerState::Absent => (Status::Ok, format!("no ledger yet at {place}")),
            LedgerState::Healthy => (
                Status::Ok,
                format!("{} rows, hash chain intact at {place}", chain.rows),
            ),
            LedgerState::DamagedChain => (
                Status::Failed,
                format!("damaged after {} good rows at {place}", chain.rows),
            ),
            state if state.is_usable() => (
                Status::Warning,
                format!("{} complete rows at {place}", chain.rows),
            ),
            _ => (Status::Failed, format!("not readable at {place}")),
        };
        let mut problems = Vec::new();
        if self.missing() {
            problems.push((
                Status::Failed,
                Problem {
                    what: "the ledger file does not exist".to_owned(),
                    file: place.to_string(),
                    fix:
                        "Check the --ledger-file path, or leave it out to use the ledger directory."
                            .to_owned(),
                    ..Problem::default()
                },
            ));
        } else if status != Status::Ok {
            let fix = scoped(&chain.next_step, self.flag());
            problems.push((
                status,
                Problem {
                    what: chain.detail.clone(),
                    file: place.to_string(),
                    commands: commands_in(&fix),
                    fix,
                    code: "ownserp.ledger_fault".to_owned(),
                    ..Problem::default()
                },
            ));
        }
        problems.extend(
            chain
                .abandoned_text()
                .map(|text| (Status::Warning, problem_from(&scoped(&text, self.flag())))),
        );
        let check = Check {
            status,
            name: "hash chain".to_owned(),
            value,
        };
        (check, problems)
    }

    fn reservation_check(&self, state: &ReservationState) -> (Check, Option<(Status, Problem)>) {
        let status = match state {
            ReservationState::Repairable { .. } => Status::Warning,
            state if state.is_usable() => Status::Ok,
            _ => Status::Failed,
        };
        let fix = scoped(state.next_step(), self.flag());
        let problem = (status != Status::Ok).then(|| {
            (
                status,
                Problem {
                    what: "the reservation file check failed".to_owned(),
                    causes: vec![state.detail()],
                    commands: commands_in(&fix),
                    fix,
                    code: "ownserp.ledger_fault".to_owned(),
                    ..Problem::default()
                },
            )
        });
        let value = match state {
            ReservationState::Absent => "no process holds credits".to_owned(),
            _ if state.is_usable() => state.detail(),
            _ => "the file cannot be read".to_owned(),
        };
        let check = Check {
            status,
            name: "reservations".to_owned(),
            value,
        };
        (check, problem)
    }

    fn to_json(&self) -> Value {
        let (path, check) = match self {
            Self::Checked { path, check, .. } => (Some(path), Some(check)),
            Self::Unresolved(_) => (None, None),
        };
        let exists = check.is_some_and(|check| check.chain.state != LedgerState::Absent);
        json!({
            "verified": self.healthy(),
            "state": check.map(|check| check.chain.state.as_str()),
            "path": path.map(|path| path.display().to_string()),
            "exists": exists,
            "rows": check.filter(|_| exists).map(|check| check.chain.rows),
            "reservations": check.map(|check| reservation_json(&check.reservations, self.flag())),
            "error": self.error_json(),
        })
    }

    fn error_json(&self) -> Value {
        let (path, check) = match self {
            Self::Checked { path, check, .. } => (path, check),
            Self::Unresolved(error) => return error.to_json(),
        };
        if self.missing() {
            return json!({
                "code": "ownserp.ledger_fault",
                "message": format!("no ledger at {}", path.display()),
                "nextStep": "check the --ledger-file path, or leave it out to use the ledger directory",
            });
        }
        if !check.chain.state.is_usable() || check.chain.state == LedgerState::DamagedChain {
            return json!({
                "code": "ownserp.ledger_fault",
                "message": check.chain.detail,
                "nextStep": scoped(&check.chain.next_step, self.flag()),
            });
        }
        if !check.reservations.is_usable() {
            return json!({
                "code": "ownserp.ledger_fault",
                "message": check.reservations.detail(),
                "nextStep": scoped(check.reservations.next_step(), self.flag()),
            });
        }
        Value::Null
    }

    fn result(&self) -> anyhow::Result<()> {
        match self {
            _ if self.healthy() => Ok(()),
            Self::Unresolved(error) => Err(CommandExit::silent(exit::code_for_error(error))),
            Self::Checked { .. } => Err(CommandExit::silent(exit::FAILURE)),
        }
    }
}

fn reservation_json(state: &ReservationState, flag: Option<&str>) -> Value {
    json!({
        "state": state.as_str(),
        "detail": state.detail(),
        "nextStep": scoped(state.next_step(), flag),
    })
}

fn resolve(ledger_file: Option<PathBuf>, overrides: Overrides) -> anyhow::Result<PathBuf> {
    match ledger_file {
        Some(path) => Ok(path),
        None => Ok(ledger_file_path(
            &Settings::ledger_dir_only(overrides).context("resolving the ledger directory")?,
        )),
    }
}

fn next_write_message(path: &Path) -> String {
    format!(
        "the next write starts a fresh chain at {}. A running server on Linux or macOS picks it up on that write, and on Windows it needs a restart.",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::fixtures::{at_both_widths, drawn};
    use crate::scratch::scratch_folder;
    use ownserp_core::{CallRecord, Ledger};

    fn verify_args(ledger_file: PathBuf) -> AuditArgs {
        AuditArgs {
            action: AuditAction::Verify {
                ledger_file: Some(ledger_file),
                paths: PathArgs::default(),
                json: false,
            },
        }
    }

    fn rotate_args(ledger_file: PathBuf) -> AuditArgs {
        AuditArgs {
            action: AuditAction::Rotate {
                ledger_file: Some(ledger_file),
                paths: PathArgs::default(),
                archive_damaged: false,
                dry_run: false,
                json: false,
            },
        }
    }

    const REMOVE: &str = "ownserp audit remove --yes";

    fn text_of(outcome: &Verification) -> String {
        drawn(None, |page| page.report(&outcome.report()))
    }

    fn record() -> CallRecord {
        let mut record = CallRecord::default();
        record.tool = "search".to_owned();
        record.endpoint = "/search".to_owned();
        record.args_hash = "0".repeat(64);
        record.credits_estimated = 1;
        record.batch_multiplier = 1;
        record.duration_ms = 2;
        record.status = "ok".to_owned();
        record.response_bytes = 10;
        record.tokens = 2;
        record.tokens_saved = 1;
        record
    }

    #[test]
    fn verify_then_rotate_moves_the_file_and_leaves_the_chain_valid() {
        let dir = scratch_folder("audit", "rotate");
        let path = dir.join("calls.jsonl");
        {
            let ledger = Ledger::open(&path).expect("ledger");
            ledger.append(record()).expect("append");
        }
        run(verify_args(path.clone())).expect("verify");
        run(rotate_args(path.clone())).expect("rotate");
        assert!(!path.exists(), "live ledger is archived");
        let archived = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(Result::ok)
            .any(|entry| entry.file_name() != "calls.jsonl");
        assert!(archived, "an archive must exist");
    }

    #[test]
    fn the_rotation_message_names_the_next_write_the_restart_and_the_credit_count() {
        let message = next_write_message(std::path::Path::new("/tmp/calls.jsonl"));
        assert!(message.contains("next write"));
        assert!(!message.contains("next start"));
        assert!(message.contains("Windows it needs a restart"), "{message}");
        assert!(FRESH_COUNT.contains("starts the count at zero"));
    }

    #[test]
    fn a_dry_remove_lists_the_exact_paths_and_deletes_nothing() {
        let dir = scratch_folder("audit", "dry-remove");
        let ledger = dir.join("calls.jsonl");
        let archive = dir.join("calls-100.jsonl");
        let unrelated = dir.join("notes.txt");
        for path in [&ledger, &archive, &unrelated] {
            std::fs::write(path, "x\n").expect("seed");
        }
        let planned = planned_removals(&dir).expect("listing");
        assert!(planned.contains(&ledger), "{planned:?}");
        assert!(planned.contains(&archive), "{planned:?}");
        assert!(!planned.contains(&unrelated), "{planned:?}");
        let refused = remove(&dir, false, false, REMOVE).expect_err("needs --yes");
        assert_eq!(
            refused.downcast_ref::<CommandExit>().map(|exit| exit.code),
            Some(exit::USAGE)
        );
        assert!(ledger.exists() && archive.exists());
        std::fs::remove_dir_all(&dir).expect("remove the folder");
        assert!(planned_removals(&dir).expect("missing folder").is_empty());
        assert!(remove(&dir, false, false, REMOVE).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_ledger_folder_fails_the_preview() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_folder("audit", "unreadable");
        std::fs::write(dir.join("calls.jsonl"), "x\n").expect("seed");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let is_readable_anyway = std::fs::read_dir(&dir).is_ok();
        let outcome = planned_removals(&dir);
        let refused = remove(&dir, false, false, REMOVE);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        if is_readable_anyway {
            return;
        }
        let error = outcome.expect_err("unreadable");
        assert!(
            format!("{error:#}").contains("listing the ledger files"),
            "{error:#}"
        );
        let error = refused.expect_err("unreadable");
        assert!(error.downcast_ref::<CommandExit>().is_none(), "{error:#}");
    }

    #[test]
    fn a_verified_ledger_reads_as_one_json_document() {
        let dir = scratch_folder("audit", "json");
        let path = dir.join("calls.jsonl");
        {
            let ledger = Ledger::open(&path).expect("ledger");
            ledger.append(record()).expect("append");
        }
        let outcome = verification(Some(path.clone()), Overrides::default());
        let value = outcome.to_json();
        assert_eq!(value["verified"], true);
        assert_eq!(value["rows"], 1);
        assert_eq!(value["exists"], true);
        assert!(value["error"].is_null());
        assert!(outcome.result().is_ok());
    }

    #[test]
    fn a_broken_ledger_reports_its_code_and_exits_with_the_mapped_code() {
        let dir = scratch_folder("audit", "broken");
        let path = dir.join("calls.jsonl");
        std::fs::write(&path, "{not a ledger row}\n").expect("write");
        let outcome = verification(Some(path), Overrides::default());
        let value = outcome.to_json();
        assert_eq!(value["verified"], false);
        assert!(value["error"]["code"].as_str().is_some(), "{value}");
        let error = outcome.result().expect_err("broken");
        let code = error.downcast_ref::<CommandExit>().map(|exit| exit.code);
        assert_eq!(code, Some(exit::FAILURE));
    }

    fn exit_code_of(error: &anyhow::Error) -> Option<u8> {
        error.downcast_ref::<CommandExit>().map(|exit| exit.code)
    }

    #[test]
    fn a_missing_named_ledger_fails_and_names_its_path() {
        let dir = scratch_folder("audit", "missing");
        for path in [
            dir.join("calls.jsonl"),
            dir.join("ledger").join("ownserp-missing.jsonl"),
        ] {
            let outcome = verification(Some(path.clone()), Overrides::default());
            let text = text_of(&outcome);
            assert!(text.contains(&path.display().to_string()), "{text}");
            let value = outcome.to_json();
            assert_eq!(value["verified"], false);
            assert_eq!(value["exists"], false);
            assert_eq!(value["path"], path.display().to_string());
            assert_eq!(value["error"]["code"], "ownserp.ledger_fault");
            let error = run(verify_args(path)).expect_err("missing");
            assert_eq!(exit_code_of(&error), Some(exit::FAILURE));
        }
    }

    #[test]
    fn rotating_a_missing_ledger_fails_and_names_its_path() {
        let dir = scratch_folder("audit", "rotate-missing");
        let path = dir.join("calls.jsonl");
        let error = run(rotate_args(path.clone())).expect_err("missing");
        let message = format!("{error:#}");
        assert!(message.contains("rotating the ledger"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
        let core = error.downcast_ref::<Error>().expect("core error");
        assert_eq!(exit::code_for_error(core), exit::FAILURE);
    }

    #[test]
    fn an_unresolved_ledger_directory_fails_with_the_mapped_code() {
        let dir = scratch_folder("audit", "unresolved");
        let paths = PathArgs {
            profile: Some(dir.join("absent.toml")),
            ledger_dir: None,
        };
        let outcome = verification(None, paths.into_overrides());
        assert!(
            matches!(outcome, Verification::Unresolved(_)),
            "{outcome:?}"
        );
        let text = text_of(&outcome);
        assert!(text.contains("could not be resolved"), "{text}");
        assert!(text.contains("     fix: "), "{text}");
        let value = outcome.to_json();
        assert_eq!(value["verified"], false);
        assert!(value["path"].is_null(), "{value}");
        assert!(value["state"].is_null(), "{value}");
        assert_eq!(value["error"]["code"], "ownserp.config_error");
        let error = outcome.result().expect_err("unresolved");
        assert_eq!(exit_code_of(&error), Some(exit::FAILURE));
    }

    #[test]
    fn a_damaged_reservation_file_is_a_warning_that_repairs_itself() {
        let dir = scratch_folder("audit", "damaged-reservations");
        let path = dir.join("calls.jsonl");
        {
            let ledger = Ledger::open(&path).expect("ledger");
            ledger.append(record()).expect("append");
        }
        std::fs::write(dir.join("calls.reservations.jsonl"), "{not a record}\n").expect("damage");
        let outcome = verification(Some(path.clone()), Overrides::default());
        let text = text_of(&outcome);
        assert!(
            text.contains("  ok       hash chain    1 rows, hash chain intact"),
            "{text}"
        );
        assert!(text.contains("reservation file check failed"), "{text}");
        assert!(text.contains("Nothing to do by hand"), "{text}");
        let value = outcome.to_json();
        assert_eq!(value["verified"], true);
        assert_eq!(value["reservations"]["state"], "repairable");
        assert!(outcome.result().is_ok(), "the next paid call repairs it");
    }

    #[test]
    fn clear_reservations_lists_first_and_removes_only_with_yes() {
        let dir = scratch_folder("audit", "clear-reservations");
        let path = dir.join("calls.jsonl");
        let board = dir.join("calls.reservations.jsonl");
        std::fs::write(&board, "{not a record}\n").expect("damage");
        let dry = clear(&path, None, false, false).expect_err("needs --yes");
        assert_eq!(exit_code_of(&dry), Some(exit::USAGE));
        assert!(board.exists(), "a dry run removed the file");
        clear(&path, None, false, true).expect("clear");
        assert!(!board.exists());
        assert!(
            verification(Some(path.clone()), Overrides::default()).to_json()["reservations"]["state"]
                == "absent"
        );
        assert!(
            clear(&path, None, false, false).is_ok(),
            "nothing left to list"
        );
        assert!(
            clear(&path, None, true, true).is_ok(),
            "nothing left to remove"
        );
    }

    #[test]
    fn a_clear_preview_and_a_clear_share_one_shape_and_count_the_claims() {
        let dir = scratch_folder("audit", "clear-claims");
        let path = dir.join("calls.jsonl");
        let board = dir.join("calls.reservations.jsonl");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis();
        let expired = now - 700_000;
        std::fs::write(
            &board,
            format!(
                "{{\"v\":1,\"owner\":\"live\",\"credits\":4,\"ts_unix_ms\":{now}}}\n{{\"v\":1,\"owner\":\"killed\",\"credits\":6,\"ts_unix_ms\":{expired}}}\n"
            ),
        )
        .expect("plant claims");
        let claims = Claims::inspect(&path);
        let planned = ownserp_core::reservation_files(&path);
        let preview = clear_json(&[], &planned, &claims);
        let text = drawn(None, |page| draw_clear(page, &path, &[], &planned, &claims));
        assert!(text.starts_with("Would remove 1 file.\n"), "{text}");
        assert!(
            text.contains("1 live claim (4 credits) and 1 expired claim (6 credits)"),
            "{text}"
        );
        assert_eq!(preview["claims"]["expiredCredits"], 6);
        assert_eq!(preview["claims"]["liveCredits"], 4);
        assert!(preview["note"].is_null());
        let done = clear_json(&planned, &[], &claims);
        let keys = |value: &Value| {
            value
                .as_object()
                .map(|object| object.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        };
        assert_eq!(keys(&preview), keys(&done));
        assert_eq!(keys(&done), ["removed", "wouldRemove", "note", "claims"]);
        assert_eq!(done["note"], REWRITE_NOTE);
        let flag = ledger_flag(&path);
        assert!(flag.is_some(), "a scratch ledger is not the default one");
        let refused = clear(&path, flag.as_deref(), true, false).expect_err("needs --yes");
        assert_eq!(
            crate::output::problem_of(&refused).commands,
            [format!(
                "ownserp audit clear-reservations --yes --ledger-file {}",
                path_word(&path)
            )]
        );
    }

    #[test]
    fn a_rotation_preview_changes_nothing_and_names_the_credit_count() {
        let dir = scratch_folder("audit", "rotate-preview");
        let path = dir.join("calls.jsonl");
        assert_eq!(
            exit_code_of(&Rotation::planned(path.clone(), false).expect_err("no ledger")),
            Some(exit::FAILURE)
        );
        {
            let ledger = Ledger::open(&path).expect("ledger");
            ledger.append(record()).expect("append");
        }
        let planned = Rotation::planned(path.clone(), false).expect("a plan");
        assert!(path.exists());
        assert_eq!(planned.to_json()["dryRun"], true);
        assert_eq!(planned.to_json()["rows"], 1);
        assert!(planned.to_json()["archive"].is_null());
        std::fs::write(&path, "{not a ledger row}\n").expect("damage");
        let refused = Rotation::planned(path.clone(), false).expect_err("damaged");
        assert!(
            refused.to_string().contains("cannot be rotated"),
            "{refused}"
        );
    }

    #[test]
    fn the_change_commands_have_their_pages() {
        let ledger = PathBuf::from("/data/ledger/calls.jsonl");
        let rotation = |archive: Option<&str>| Rotation {
            ledger: ledger.clone(),
            rows: 12,
            archive: archive.map(PathBuf::from),
            archive_damaged: false,
        };
        let board = [PathBuf::from("/data/ledger/calls.reservations.jsonl")];
        let claims = Claims {
            state: ReservationState::Healthy {
                live_claims: 1,
                live_credits: 4,
                expired_claims: 1,
                soonest_expiry_secs: Some(300),
            },
            expired_credits: Some(6),
        };
        let shown = [
            at_both_widths(|page| rotation(None).draw(page)),
            at_both_widths(|page| rotation(Some("/data/ledger/calls-1.jsonl")).draw(page)),
            at_both_widths(|page| draw_clear(page, &ledger, &[], &board, &claims)),
            at_both_widths(|page| draw_clear(page, &ledger, &board, &[], &claims)),
            at_both_widths(|page| draw_clear(page, &ledger, &[], &[], &claims)),
        ];
        insta::assert_snapshot!("audit-changes", shown.join("\n"));
    }

    #[test]
    fn a_next_step_names_the_checked_ledger_when_it_is_not_the_default() {
        assert_eq!(
            scoped(
                "Run `ownserp audit rotate --archive-damaged` now; see `ownserp doctor`.",
                Some("--ledger-file /x/calls.jsonl")
            ),
            "Run `ownserp audit rotate --archive-damaged --ledger-file /x/calls.jsonl` now; see `ownserp doctor`."
        );
        assert_eq!(
            scoped("Run `ownserp audit verify`.", None),
            "Run `ownserp audit verify`."
        );
        assert_eq!(
            path_word(Path::new("/a b/it's.jsonl")),
            r"'/a b/it'\''s.jsonl'"
        );
        let dir = scratch_folder("audit", "scoped-next-step");
        let path = dir.join("calls.jsonl");
        std::fs::write(&path, "{not a ledger row}\n").expect("write");
        let outcome = verification(Some(path.clone()), Overrides::default());
        let expected = format!("--ledger-file {}", path_word(&path));
        let text = text_of(&outcome);
        assert!(
            text.contains(&format!("--archive-damaged {expected}`")),
            "{text}"
        );
        let value = outcome.to_json();
        assert!(
            value["error"]["nextStep"]
                .as_str()
                .is_some_and(|step| step.contains(&expected)),
            "{value}"
        );
    }

    #[test]
    fn doctor_and_audit_verify_agree_on_every_chain_and_reservation_state() {
        use ownserp_core::ReservationState;
        let boards = [
            ReservationState::Absent,
            ReservationState::Healthy {
                live_claims: 1,
                live_credits: 3,
                expired_claims: 0,
                soonest_expiry_secs: Some(300),
            },
            ReservationState::Healthy {
                live_claims: 0,
                live_credits: 0,
                expired_claims: 1,
                soonest_expiry_secs: None,
            },
            ReservationState::Repairable {
                reason: "line 1 is not a reservation record".to_owned(),
                path: PathBuf::from("/ledger/calls.reservations.jsonl"),
            },
            ReservationState::Damaged {
                reason: "it is not a regular file".to_owned(),
                path: PathBuf::from("/ledger/calls.reservations.jsonl.tmp"),
            },
        ];
        let path = PathBuf::from("/ledger/calls.jsonl");
        for &state in LedgerState::ALL {
            for board in &boards {
                let mut check = Ledger::check(&path);
                check.chain.state = state;
                check.chain.rows = 1;
                check.chain.detail = format!("{state} detail");
                check.chain.next_step = state.next_step().to_owned();
                check.chain.abandoned_rows = 0;
                check.chain.abandoned_credits = 0;
                check.reservations = board.clone();
                let doctor = crate::doctor::ledger_findings(&path, &check, None);
                let audit = Verification::Checked {
                    path: path.clone(),
                    is_given: false,
                    flag: None,
                    check,
                };
                let case = format!("{state} {}", board.as_str());
                // The next call repairs a damaged chain, and verify still says that it does not verify.
                let is_verified = doctor.problems.is_empty() && state != LedgerState::DamagedChain;
                assert_eq!(audit.healthy(), is_verified, "{case}");
                let text = text_of(&audit);
                if !audit.healthy() {
                    assert!(text.contains("     fix: "), "{case}: {text}");
                    assert!(!audit.error_json()["nextStep"].is_null(), "{case}");
                }
            }
        }
    }

    #[test]
    fn verify_names_the_abandoned_rows_already_in_the_chain() {
        let dir = scratch_folder("audit", "abandoned-rows");
        let path = dir.join("calls.jsonl");
        {
            let ledger = Ledger::open(&path).expect("ledger");
            ledger.append(record()).expect("append");
        }
        let clean = verification(Some(path.clone()), Overrides::default());
        assert!(!text_of(&clean).contains("abandoned rows"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis();
        std::fs::write(
            dir.join("calls.reservations.jsonl"),
            format!(
                "{{\"v\":1,\"owner\":\"killed\",\"credits\":6,\"ts_unix_ms\":{}}}\n",
                now - 700_000
            ),
        )
        .expect("plant an expired claim");
        let (_, archive) = ownserp_core::rotate(&path).expect("the rotate records the claim");
        let outcome = verification(Some(archive), Overrides::default());
        let text = text_of(&outcome);
        assert!(
            text.contains("  ok       hash chain    2 rows, hash chain intact"),
            "{text}"
        );
        assert!(text.contains("1 abandoned rows hold 6 credits"), "{text}");
        assert!(
            text.contains("`ownserp audit rotate --ledger-file "),
            "{text}"
        );
        assert!(outcome.result().is_ok(), "abandoned rows are not a fault");
    }

    #[test]
    fn a_partial_remove_names_what_is_gone_and_fails() {
        let dir = scratch_folder("audit", "partial-remove");
        let key = dir.join("args.key");
        std::fs::write(&key, [7_u8; 32]).expect("seed key");
        std::fs::create_dir_all(dir.join("calls-1.jsonl").join("inner")).expect("blocking folder");
        let error = remove(&dir, true, false, REMOVE).expect_err("partial");
        let message = format!("{error:#}");
        assert!(message.contains("stopped after 1 of them"), "{message}");
        assert!(message.contains("calls-1.jsonl"), "{message}");
        assert!(error.downcast_ref::<CommandExit>().is_none(), "{message}");
        assert!(!key.exists(), "the removable file stayed");
    }
}
