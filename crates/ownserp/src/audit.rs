use std::path::{Path, PathBuf};

use anyhow::Context;
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{Error, Ledger, LedgerInspection, LedgerState, Overrides, Settings};

use crate::cli::{AuditAction, AuditArgs};
use crate::exit::{self, CommandExit};
use crate::output::{emit, emit_lines, finish_after_print, print};

const LEDGER_FILE: &str = "calls.jsonl";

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
    }
}

fn remove(dir: &Path, yes: bool) -> anyhow::Result<()> {
    if !yes {
        let planned = planned_removals(dir)?;
        if planned.is_empty() {
            emit(&format!("nothing to remove in {}", dir.display()))?;
            return Ok(());
        }
        let lines: Vec<String> = planned
            .iter()
            .map(|path| format!("would remove {}", path.display()))
            .collect();
        emit_lines(&lines)?;
        return Err(CommandExit::usage(
            "nothing was removed; pass --yes to remove the files listed above",
        ));
    }
    let (removed, failure) = ownserp_core::remove(dir);
    let mut lines: Vec<String> = removed
        .iter()
        .map(|path| format!("removed {}", path.display()))
        .collect();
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

#[derive(Debug)]
enum Verification {
    NoLedgerYet(PathBuf),
    Missing(PathBuf),
    Inspected {
        path: PathBuf,
        inspection: LedgerInspection,
    },
    Unresolved(Error),
}

fn verification(ledger_file: Option<PathBuf>, overrides: Overrides) -> Verification {
    let given = ledger_file.is_some();
    let path = match ledger_file {
        Some(path) => path,
        None => match Settings::ledger_dir_only(overrides) {
            Ok(dir) => dir.join(LEDGER_FILE),
            Err(error) => return Verification::Unresolved(error),
        },
    };
    let inspection = Ledger::inspect(&path);
    match inspection.state {
        LedgerState::Absent if given => Verification::Missing(path),
        LedgerState::Absent => Verification::NoLedgerYet(path),
        _ => Verification::Inspected { path, inspection },
    }
}

impl Verification {
    fn healthy(&self) -> bool {
        match self {
            Self::NoLedgerYet(_) => true,
            Self::Inspected { inspection, .. } => inspection.state.is_usable(),
            Self::Missing(_) | Self::Unresolved(_) => false,
        }
    }

    fn text_lines(&self) -> Vec<String> {
        match self {
            Self::NoLedgerYet(path) => vec![format!("no ledger yet at {}", path.display())],
            Self::Missing(path) => vec![format!("no ledger at {}", path.display())],
            Self::Inspected { path, inspection }
                if matches!(inspection.state, LedgerState::Healthy) =>
            {
                vec![format!(
                    "ledger verified: {} rows, hash chain intact at {}",
                    inspection.rows,
                    path.display()
                )]
            }
            Self::Inspected { path, inspection } if self.healthy() => vec![
                format!(
                    "ledger usable: {} complete rows at {}: {}",
                    inspection.rows,
                    path.display(),
                    inspection.detail
                ),
                format!("next step: {}", inspection.next_step),
            ],
            Self::Inspected { path, inspection } => vec![
                format!(
                    "ledger check failed at {}: {}",
                    path.display(),
                    inspection.detail
                ),
                format!("next step: {}", inspection.next_step),
            ],
            Self::Unresolved(error) => vec![
                format!("the ledger directory could not be resolved: {error}"),
                format!("next step: {}", error.remedy()),
            ],
        }
    }

    fn to_json(&self) -> Value {
        let (path, rows, exists) = match self {
            Self::NoLedgerYet(path) | Self::Missing(path) => (Some(path), None, false),
            Self::Inspected { path, inspection } => (Some(path), Some(inspection.rows), true),
            Self::Unresolved(_) => (None, None, false),
        };
        let error = match self {
            Self::Inspected { inspection, .. } if !self.healthy() => json!({
                "code": "ownserp.ledger_fault",
                "message": inspection.detail,
                "nextStep": inspection.next_step,
            }),
            Self::Unresolved(error) => error.to_json(),
            Self::Missing(path) => json!({
                "code": "ownserp.ledger_fault",
                "message": format!("no ledger at {}", path.display()),
                "nextStep": "check the --file path, or leave it out to use the ledger directory",
            }),
            Self::NoLedgerYet(_) | Self::Inspected { .. } => Value::Null,
        };
        let state = match self {
            Self::NoLedgerYet(_) | Self::Missing(_) => Some(LedgerState::Absent.as_str()),
            Self::Inspected { inspection, .. } => Some(inspection.state.as_str()),
            Self::Unresolved(_) => None,
        };
        json!({
            "verified": self.healthy(),
            "state": state,
            "path": path.map(|path| path.display().to_string()),
            "exists": exists,
            "rows": rows,
            "error": error,
        })
    }

    fn result(&self) -> anyhow::Result<()> {
        match self {
            _ if self.healthy() => Ok(()),
            Self::Unresolved(error) => Err(CommandExit::silent(exit::code_for_error(error))),
            _ => Err(CommandExit::silent(exit::FAILURE)),
        }
    }
}

fn resolve(ledger_file: Option<PathBuf>, overrides: Overrides) -> anyhow::Result<PathBuf> {
    match ledger_file {
        Some(path) => Ok(path),
        None => Ok(Settings::ledger_dir_only(overrides)
            .context("resolving the ledger directory")?
            .join(LEDGER_FILE)),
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
        CallRecord {
            tool: "search".to_owned(),
            endpoint: "/search".to_owned(),
            args_hash: "0".repeat(64),
            credits_estimated: 1,
            credits_actual: None,
            batch_multiplier: 1,
            duration_ms: 2,
            status: "ok".to_owned(),
            response_bytes: 10,
            tokens: 2,
            tokens_saved: 1,
            cache_hit: false,
        }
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
    fn a_partial_remove_names_what_is_gone_and_fails() {
        let dir = scratch_folder("audit", "partial-remove");
        let key = dir.join("args.key");
        std::fs::write(&key, [7_u8; 32]).expect("seed key");
        std::fs::create_dir_all(dir.join("calls.jsonl").join("inner")).expect("blocking folder");
        let error = remove(&dir, true).expect_err("partial");
        let message = format!("{error:#}");
        assert!(message.contains("stopped after 1 of them"), "{message}");
        assert!(message.contains("calls.jsonl"), "{message}");
        assert!(error.downcast_ref::<CommandExit>().is_none(), "{message}");
        assert!(!key.exists(), "the removable file stayed");
    }
}
