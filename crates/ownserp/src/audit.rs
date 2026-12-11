use std::path::{Path, PathBuf};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    Error, Ledger, LedgerCheck, LedgerState, Overrides, ReservationState, Settings,
    ledger_file_path,
};

use crate::cli::{AuditAction, AuditArgs};
use crate::exit::{self, CommandExit};
use crate::output::{emit, emit_lines, finish_after_print, print};

const REWRITE_NOTE: &str = "each running ownserp process that holds credits writes its claim again at its next heartbeat, within 60 seconds";
const NOTHING_REMOVED: &str = "nothing was removed; ";

pub(crate) fn run(args: AuditArgs) -> anyhow::Result<()> {
    match args.action {
        AuditAction::Verify {
            ledger_file,
            paths,
            json,
        } => {
            let outcome = verification(ledger_file, paths.into_overrides());
            let printed = print(json, &outcome.to_json(), &outcome.text_lines());
            finish_after_print(outcome.result(), printed)
        }
        AuditAction::Rotate {
            ledger_file,
            paths,
            archive_damaged,
        } => {
            let path = resolve(ledger_file, paths.into_overrides())?;
            let (rows, archive) = if archive_damaged {
                ownserp_core::rotate_damaged(&path).context("archiving the damaged ledger")?
            } else {
                ownserp_core::rotate(&path).context("rotating the ledger")?
            };
            let counted = if archive_damaged {
                format!("counted {rows} good rows before archiving")
            } else {
                format!("verified {rows} rows, hash chain intact")
            };
            emit_lines(&[
                counted,
                format!("archived to {}", archive.display()),
                next_write_message(&path),
            ])?;
            Ok(())
        }
        AuditAction::Remove { paths, yes } => remove(
            &Settings::ledger_dir_only(paths.into_overrides())
                .context("resolving the ledger directory")?,
            yes,
        ),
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

pub(crate) fn ledger_flag(path: &Path) -> Option<String> {
    let default = Settings::ledger_dir_only(Overrides::default())
        .ok()
        .map(|dir| ledger_file_path(&dir));
    (default.as_deref() != Some(path)).then(|| format!("--ledger-file {}", shell_word(path)))
}

fn shell_word(path: &Path) -> String {
    let text = path.display().to_string();
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "/._-+:@%=,".contains(character));
    if plain {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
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

fn planned_lines(removed: &[PathBuf], planned: &[PathBuf]) -> Vec<String> {
    removed
        .iter()
        .map(|path| format!("removed {}", path.display()))
        .chain(
            planned
                .iter()
                .map(|path| format!("would remove {}", path.display())),
        )
        .collect()
}

fn nothing_removed(how: &str) -> String {
    format!("{NOTHING_REMOVED}{how} to remove the files listed above")
}

fn remove(dir: &Path, yes: bool) -> anyhow::Result<()> {
    if !yes {
        let planned = planned_removals(dir)?;
        if planned.is_empty() {
            emit(&format!("nothing to remove in {}", dir.display()))?;
            return Ok(());
        }
        let printed = emit_lines(&planned_lines(&[], &planned));
        return finish_after_print(
            Err(CommandExit::usage(nothing_removed("pass --yes"))),
            printed,
        );
    }
    let (removed, failure) = ownserp_core::remove(dir);
    let mut lines = planned_lines(&removed, &[]);
    if removed.is_empty() && failure.is_none() {
        lines.push(format!("nothing to remove in {}", dir.display()));
    }
    let outcome = match failure {
        Some(error) => Err(anyhow::Error::from(error).context(format!(
            "removing the local ledger files stopped after {} of them; the lines above name what is already gone",
            removed.len()
        ))),
        None => Ok(()),
    };
    finish_after_print(outcome, emit_lines(&lines))
}

fn planned_removals(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    ownserp_core::removable_files(dir)
        .with_context(|| format!("listing the ledger files in {}", dir.display()))
}

fn clear(ledger: &Path, flag: Option<&str>, json: bool, yes: bool) -> anyhow::Result<()> {
    let claims = Claims::inspect(ledger);
    if !yes {
        let planned = ownserp_core::reservation_files(ledger);
        let (value, lines) = clear_report(ledger, &[], &planned, &claims);
        let printed = print(json, &value, &lines);
        let outcome = if planned.is_empty() {
            Ok(())
        } else {
            Err(CommandExit::usage(scoped(
                &nothing_removed("run `ownserp audit clear-reservations --yes`"),
                flag,
            )))
        };
        return finish_after_print(outcome, printed);
    }
    let removed = ownserp_core::clear_reservations(ledger)
        .with_context(|| format!("clearing the reservation file beside {}", ledger.display()))?;
    let (value, lines) = clear_report(ledger, &removed, &[], &claims);
    print(json, &value, &lines)?;
    Ok(())
}

fn clear_report(
    ledger: &Path,
    removed: &[PathBuf],
    planned: &[PathBuf],
    claims: &Claims,
) -> (Value, Vec<String>) {
    let mut lines = planned_lines(removed, planned);
    let note = (!removed.is_empty()).then_some(REWRITE_NOTE);
    if lines.is_empty() {
        lines.push(format!("nothing to remove beside {}", ledger.display()));
    } else {
        lines.push(claims.line(removed.is_empty()));
    }
    lines.extend(note.map(str::to_owned));
    let value = json!({
        "removed": displayed(removed),
        "wouldRemove": displayed(planned),
        "note": note,
        "claims": claims.to_json(),
    });
    (value, lines)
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

    fn line(&self, preview: bool) -> String {
        let verb = if preview { "holds" } else { "held" };
        match &self.state {
            ReservationState::Healthy {
                live_claims,
                live_credits,
                expired_claims,
                ..
            } => format!(
                "the reservation file {verb} {live_claims} live claims ({live_credits} credits) and {expired_claims} expired claims ({} credits)",
                self.expired_credits.unwrap_or(0)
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
            ReservationState::Damaged { reason, .. } => json!({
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
        given: bool,
        flag: Option<String>,
        check: LedgerCheck,
    },
    Unresolved(Error),
}

fn verification(ledger_file: Option<PathBuf>, overrides: Overrides) -> Verification {
    let given = ledger_file.is_some();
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
        given,
        flag,
        check,
    }
}

impl Verification {
    fn missing(&self) -> bool {
        matches!(self, Self::Checked { given: true, check, .. } if check.chain.state == LedgerState::Absent)
    }

    fn healthy(&self) -> bool {
        match self {
            Self::Checked { check, .. } => !self.missing() && check.is_usable(),
            Self::Unresolved(_) => false,
        }
    }

    fn flag(&self) -> Option<&str> {
        match self {
            Self::Checked { flag, .. } => flag.as_deref(),
            Self::Unresolved(_) => None,
        }
    }

    fn text_lines(&self) -> Vec<String> {
        let (path, check) = match self {
            Self::Checked { path, check, .. } => (path, check),
            Self::Unresolved(error) => {
                return vec![
                    format!("the ledger directory could not be resolved: {error}"),
                    format!("next step: {}", error.remedy()),
                ];
            }
        };
        let mut lines = self.chain_lines(path, check);
        lines.extend(
            check
                .chain
                .abandoned_text()
                .map(|text| scoped(&text, self.flag())),
        );
        lines.extend(reservation_lines(&check.reservations, self.flag()));
        lines
    }

    fn chain_lines(&self, path: &Path, check: &LedgerCheck) -> Vec<String> {
        let inspection = &check.chain;
        let next_step = scoped(&inspection.next_step, self.flag());
        match inspection.state {
            LedgerState::Absent if self.missing() => {
                vec![format!("no ledger at {}", path.display())]
            }
            LedgerState::Absent => vec![format!("no ledger yet at {}", path.display())],
            LedgerState::Healthy => vec![format!(
                "ledger verified: {} rows, hash chain intact at {}",
                inspection.rows,
                path.display()
            )],
            state if state.is_usable() => vec![
                format!(
                    "ledger usable: {} complete rows at {}: {}",
                    inspection.rows,
                    path.display(),
                    inspection.detail
                ),
                format!("next step: {next_step}"),
            ],
            _ => vec![
                format!(
                    "ledger check failed at {}: {}",
                    path.display(),
                    inspection.detail
                ),
                format!("next step: {next_step}"),
            ],
        }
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
        if !check.chain.state.is_usable() {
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

fn reservation_lines(state: &ReservationState, flag: Option<&str>) -> Vec<String> {
    match state {
        ReservationState::Absent => Vec::new(),
        ReservationState::Damaged { .. } | ReservationState::Newer { .. } => vec![
            format!("reservation file check failed: {}", state.detail()),
            format!("next step: {}", scoped(state.next_step(), flag)),
        ],
        _ => vec![format!("reservation file: {}", state.detail())],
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
        "the next write starts a fresh chain at {}; a running server on Linux or macOS picks it up on that write, and on Windows it needs a restart. The session budget counts per ledger chain, so the fresh chain starts the budget at zero",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{AuditAction, AuditArgs, PathArgs};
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
            },
        }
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
    fn the_rotation_message_names_the_next_write_the_restart_and_the_budget() {
        let message = next_write_message(std::path::Path::new("/tmp/calls.jsonl"));
        assert!(message.contains("next write"));
        assert!(!message.contains("next start"));
        assert!(message.contains("Windows it needs a restart"), "{message}");
        assert!(
            message.contains("budget counts per ledger chain"),
            "{message}"
        );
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
        let refused = remove(&dir, false).expect_err("needs --yes");
        assert_eq!(
            refused.downcast_ref::<CommandExit>().map(|exit| exit.code),
            Some(exit::USAGE)
        );
        assert!(ledger.exists() && archive.exists());
        std::fs::remove_dir_all(&dir).expect("remove the folder");
        assert!(planned_removals(&dir).expect("missing folder").is_empty());
        assert!(remove(&dir, false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_ledger_folder_fails_the_preview() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_folder("audit", "unreadable");
        std::fs::write(dir.join("calls.jsonl"), "x\n").expect("seed");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let readable_anyway = std::fs::read_dir(&dir).is_ok();
        let outcome = planned_removals(&dir);
        let refused = remove(&dir, false);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        if readable_anyway {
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
            let text = outcome.text_lines().join("\n");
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
        let text = outcome.text_lines().join("\n");
        assert!(text.contains("could not be resolved"), "{text}");
        assert!(text.contains("next step: "), "{text}");
        let value = outcome.to_json();
        assert_eq!(value["verified"], false);
        assert!(value["path"].is_null(), "{value}");
        assert!(value["state"].is_null(), "{value}");
        assert_eq!(value["error"]["code"], "ownserp.config_error");
        let error = outcome.result().expect_err("unresolved");
        assert_eq!(exit_code_of(&error), Some(exit::FAILURE));
    }

    #[test]
    fn a_damaged_reservation_file_fails_verify_with_its_next_step() {
        let dir = scratch_folder("audit", "damaged-reservations");
        let path = dir.join("calls.jsonl");
        {
            let ledger = Ledger::open(&path).expect("ledger");
            ledger.append(record()).expect("append");
        }
        std::fs::write(dir.join("calls.reservations.jsonl"), "{not a record}\n").expect("damage");
        let outcome = verification(Some(path.clone()), Overrides::default());
        let text = outcome.text_lines().join("\n");
        assert!(text.contains("ledger verified: 1 rows"), "{text}");
        assert!(text.contains("reservation file check failed"), "{text}");
        assert!(text.contains("ownserp audit clear-reservations"), "{text}");
        let value = outcome.to_json();
        assert_eq!(value["verified"], false);
        assert_eq!(value["reservations"]["state"], "damaged");
        assert!(
            value["error"]["nextStep"]
                .as_str()
                .is_some_and(|step| step.contains("clear-reservations")),
            "{value}"
        );
        let error = outcome.result().expect_err("damaged");
        assert_eq!(exit_code_of(&error), Some(exit::FAILURE));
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
                "{{\"owner\":\"live\",\"credits\":4,\"ts_unix_ms\":{now}}}\n{{\"owner\":\"killed\",\"credits\":6,\"ts_unix_ms\":{expired}}}\n"
            ),
        )
        .expect("plant claims");
        let claims = Claims::inspect(&path);
        let planned = ownserp_core::reservation_files(&path);
        let (preview, lines) = clear_report(&path, &[], &planned, &claims);
        let text = lines.join("\n");
        assert!(text.contains("would remove"), "{text}");
        assert!(
            text.contains("1 live claims (4 credits) and 1 expired claims (6 credits)"),
            "{text}"
        );
        assert_eq!(preview["claims"]["expiredCredits"], 6);
        assert_eq!(preview["claims"]["liveCredits"], 4);
        assert!(preview["note"].is_null());
        let (done, _) = clear_report(&path, &planned, &[], &claims);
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
        let message = refused
            .downcast_ref::<CommandExit>()
            .and_then(|exit| exit.message.clone())
            .unwrap_or_default();
        assert!(
            message.contains(&format!(
                "`ownserp audit clear-reservations --yes --ledger-file {}`",
                shell_word(&path)
            )),
            "{message}"
        );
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
            shell_word(Path::new("/a b/it's.jsonl")),
            r"'/a b/it'\''s.jsonl'"
        );
        let dir = scratch_folder("audit", "scoped-next-step");
        let path = dir.join("calls.jsonl");
        std::fs::write(&path, "{not a ledger row}\n").expect("write");
        let outcome = verification(Some(path.clone()), Overrides::default());
        let expected = format!("--ledger-file {}", shell_word(&path));
        let text = outcome.text_lines().join("\n");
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
            ReservationState::Damaged {
                reason: "line 1 is not a reservation record".to_owned(),
                path: PathBuf::from("/ledger/calls.reservations.jsonl"),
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
                    given: false,
                    flag: None,
                    check,
                };
                let case = format!("{state} {}", board.as_str());
                assert_eq!(audit.healthy(), doctor.problems.is_empty(), "{case}");
                let text = audit.text_lines().join("\n");
                if !audit.healthy() {
                    assert!(text.contains("next step: "), "{case}: {text}");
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
        assert!(!clean.text_lines().join("\n").contains("abandoned rows"));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis();
        std::fs::write(
            dir.join("calls.reservations.jsonl"),
            format!(
                "{{\"owner\":\"killed\",\"credits\":6,\"ts_unix_ms\":{}}}\n",
                now - 700_000
            ),
        )
        .expect("plant an expired claim");
        {
            let ledger = Ledger::open(&path).expect("ledger");
            drop(
                ledger
                    .reserve(
                        ownserp_core::Credits::new(1),
                        ownserp_core::Credits::new(100),
                    )
                    .expect("the reservation records the claim"),
            );
        }
        let outcome = verification(Some(path), Overrides::default());
        let text = outcome.text_lines().join("\n");
        assert!(text.contains("ledger verified: 2 rows"), "{text}");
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
        let error = remove(&dir, true).expect_err("partial");
        let message = format!("{error:#}");
        assert!(message.contains("stopped after 1 of them"), "{message}");
        assert!(message.contains("calls-1.jsonl"), "{message}");
        assert!(error.downcast_ref::<CommandExit>().is_none(), "{message}");
        assert!(!key.exists(), "the removable file stayed");
    }
}
