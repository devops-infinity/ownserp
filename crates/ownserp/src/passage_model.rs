use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::Context;
use clap::{Args, Subcommand};
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    PassageModelDownload, PassageModelFileReport, PassageModelState, ShutdownSignals,
    passage_model_directory, passage_model_download, passage_model_download_is_unfinished,
    passage_model_plan, passage_model_state, sync_passage_model,
};

use crate::exit::CommandExit;
use crate::help_text::{JSON_HELP, OUTPUT};
use crate::output::{commands_in, print, tell};
use crate::runtime;
use crate::ui::{Check, Page, Row, Section, Status};

pub(crate) const HEADING: &str = "Passage model";
const MODEL_NAME: &str = "cross-encoder/ettin-reranker-32m-v1 (Apache-2.0)";
const WORD_MATCH_FALLBACK: &str = "research picks passages by word match";
const INTERRUPTED: &str = "the passage model sync was interrupted, and the file it was downloading was removed; run ownserp passage-model sync again, and it keeps every file already verified";
const USED_NEXT: &str = "a running server uses the model from its next research call.";
const BYTES_PER_MB: u64 = 1_000_000;
const DETACHED_SYNC_ARGUMENTS: [&str; 3] = ["passage-model", "sync", "--json"];

#[derive(Debug, Args)]
pub(crate) struct PassageModelArgs {
    #[command(subcommand)]
    pub(crate) command: PassageModelCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum PassageModelCommand {
    #[command(
        about = "Download the model",
        long_about = "Download the passage model that research uses to pick passages: cross-encoder/ettin-reranker-32m-v1 (Apache-2.0), about 132 MB from huggingface.co at a pinned revision, into passage-model/ in the data folder. Each file is checked against its pinned size and SHA-256 before it replaces anything, and a file that does not match is refused and not saved. A file already saved and verified is kept. The first research call that reads pages starts the same download in the background, and research picks passages by word match until it ends."
    )]
    Sync {
        #[arg(
            long = "dry-run",
            help_heading = "Safety",
            help = "Show what would happen, change nothing",
            long_help = "List each file and whether it would be downloaded, and download nothing."
        )]
        dry_run: bool,
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
    #[command(
        about = "Show whether the model is installed",
        long_about = "Show whether the passage model is installed, and its folder."
    )]
    Status {
        #[arg(long, help_heading = OUTPUT, help = JSON_HELP)]
        json: bool,
    },
}

pub(crate) fn run(args: PassageModelArgs) -> anyhow::Result<()> {
    let directory = passage_model_directory().context("finding the passage model folder")?;
    let (reports, dry_run, json) = match args.command {
        PassageModelCommand::Status { json } => {
            let state = passage_model_state(&directory);
            let download = passage_model_download(&directory);
            return print(json, &doctor_json(&state, &download, &directory), |page| {
                draw_status(page, &state, &download, &directory);
            });
        }
        PassageModelCommand::Sync {
            dry_run: true,
            json,
        } => (passage_model_plan(&directory), true, json),
        PassageModelCommand::Sync {
            dry_run: false,
            json,
        } => {
            let synced = async {
                sync_passage_model(&directory, |file| {
                    tell(|page| page.sentence(&download_line(file)));
                })
                .await
                .context("downloading the passage model")
            };
            let reports = runtime::block_on_and_stop(
                runtime::current_thread()?,
                until_stopped(synced, async { ShutdownSignals::register().next().await }),
            )?;
            (reports, false, json)
        }
    };
    print(json, &files_json(&reports, &directory, dry_run), |page| {
        draw_files(page, &reports, &directory, dry_run);
    })
}

/// Hands a download that this process started and cannot finish to a process of its own, so a short command still installs the model.
pub(crate) fn finish_download_detached() {
    if !passage_model_download_is_unfinished() {
        return;
    }
    if let Err(error) = ownserp_core::program_file().and_then(start_detached_sync) {
        tracing::warn!(%error, "the passage model download was cut off; the next research call starts it again");
    }
}

// Its own process group keeps a Ctrl-C at the terminal away from it.
fn start_detached_sync(binary: PathBuf) -> std::io::Result<Child> {
    let mut command = Command::new(binary);
    command
        .args(DETACHED_SYNC_ARGUMENTS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn()
}

fn size_text(byte_count: u64) -> String {
    if byte_count < BYTES_PER_MB {
        format!("{byte_count} bytes")
    } else {
        format!("{} MB", byte_count.div_ceil(BYTES_PER_MB))
    }
}

fn download_line(file: &PassageModelFileReport) -> String {
    format!(
        "passage-model: downloading {} ({})",
        file.name,
        size_text(file.byte_count)
    )
}

// Dropping the sync on a stop signal removes the temporary file it was writing.
async fn until_stopped<T>(
    work: impl Future<Output = anyhow::Result<T>>,
    stop: impl Future<Output = u8>,
) -> anyhow::Result<T> {
    tokio::select! {
        outcome = work => outcome,
        code = stop => Err(CommandExit::error(code, INTERRUPTED)),
    }
}

fn state_detail(state: &PassageModelState, download: &PassageModelDownload) -> String {
    let detail = state.detail();
    match download {
        _ if *state == PassageModelState::Ready => detail,
        PassageModelDownload::Running => format!("{detail}, and being downloaded now"),
        PassageModelDownload::Failed { failed_at, reason } => {
            format!("{detail}; the last download failed at {failed_at}: {reason}")
        }
        PassageModelDownload::Interrupted { started_at } => {
            format!("{detail}; the download that started at {started_at} was cut off")
        }
        _ => detail,
    }
}

const fn download_word(download: &PassageModelDownload) -> &'static str {
    match download {
        PassageModelDownload::Running => "running",
        PassageModelDownload::Failed { .. } => "failed",
        PassageModelDownload::Interrupted { .. } => "interrupted",
        _ => "idle",
    }
}

fn state_words(
    state: &PassageModelState,
    download: &PassageModelDownload,
) -> (&'static str, String) {
    let detail = state_detail(state, download);
    let step = state
        .next_step()
        .filter(|_| *download != PassageModelDownload::Running);
    let words = match step {
        None if *state != PassageModelState::Ready => format!("{detail}; {WORD_MATCH_FALLBACK}"),
        None => detail,
        Some(step) => format!("{detail}; {WORD_MATCH_FALLBACK}; {step}"),
    };
    (state.name(), words)
}

pub(crate) fn doctor_section(
    state: &PassageModelState,
    download: &PassageModelDownload,
    directory: &Path,
) -> Section {
    let status = if doctor_warning(state, download, directory).is_none() {
        Status::Ok
    } else {
        Status::Warning
    };
    Section {
        heading: HEADING,
        checks: vec![Check {
            status,
            name: "model".to_owned(),
            value: format!(
                "{}, at {}",
                state_detail(state, download),
                directory.display()
            ),
        }],
        note: if *state == PassageModelState::Ready {
            String::new()
        } else {
            format!("Without it, {WORD_MATCH_FALLBACK}.")
        },
    }
}

pub(crate) fn doctor_json(
    state: &PassageModelState,
    download: &PassageModelDownload,
    directory: &Path,
) -> Value {
    let (state_name, detail) = state_words(state, download);
    json!({
        "state": state_name,
        "download": download_word(download),
        "detail": detail,
        "folder": directory.display().to_string(),
    })
}

pub(crate) fn doctor_warning(
    state: &PassageModelState,
    download: &PassageModelDownload,
    directory: &Path,
) -> Option<String> {
    let is_fault = match (state, download) {
        (PassageModelState::Ready, _) | (_, PassageModelDownload::Running) => false,
        (PassageModelState::Absent, download) => {
            matches!(
                download,
                PassageModelDownload::Failed { .. } | PassageModelDownload::Interrupted { .. }
            )
        }
        _ => true,
    };
    let step = state.next_step().filter(|_| is_fault)?;
    Some(format!(
        "the passage model at {} is {}, so {WORD_MATCH_FALLBACK}; {step}",
        directory.display(),
        state_detail(state, download)
    ))
}

fn draw_status(
    page: &mut Page,
    state: &PassageModelState,
    download: &PassageModelDownload,
    directory: &Path,
) {
    let mut rows = vec![
        Row::new("Model", MODEL_NAME),
        Row::new("State", &state_detail(state, download)),
        Row::path("Folder", directory),
    ];
    if *state != PassageModelState::Ready {
        rows.push(Row::new("Without it", &format!("{WORD_MATCH_FALLBACK}.")));
    }
    page.record(&[("", rows)]);
    let step = state
        .next_step()
        .filter(|_| *download != PassageModelDownload::Running);
    if let Some(step) = step {
        page.blank();
        page.sentence(&crate::output::as_sentence(&step));
        for command in commands_in(&step) {
            page.command(2, &command);
        }
    }
}

const fn outcome_words(needs_download: bool, dry_run: bool) -> &'static str {
    match (needs_download, dry_run) {
        (true, true) => "would be downloaded and verified",
        (true, false) => "downloaded and verified",
        (false, _) => "already saved and verified",
    }
}

fn draw_files(
    page: &mut Page,
    reports: &[PassageModelFileReport],
    directory: &Path,
    dry_run: bool,
) {
    let rows: Vec<Vec<String>> = reports
        .iter()
        .map(|file| {
            vec![
                file.name.to_owned(),
                size_text(file.byte_count),
                outcome_words(file.needs_download, dry_run).to_owned(),
            ]
        })
        .collect();
    page.table(0, &["File", "Size", "Outcome"], &rows);
    let mut details = vec![Row::path("Folder", directory)];
    let words = if dry_run {
        "Nothing was downloaded, because this is a dry run."
    } else {
        details.push(Row::new("Next", USED_NEXT));
        "The passage model is installed."
    };
    page.blank();
    page.change(words, details);
}

fn files_json(reports: &[PassageModelFileReport], directory: &Path, dry_run: bool) -> Value {
    let files: Vec<Value> = reports
        .iter()
        .map(|file| {
            json!({
                "name": file.name,
                "byteCount": file.byte_count,
                "needsDownload": file.needs_download,
            })
        })
        .collect();
    json!({
        "dryRun": dry_run,
        "folder": directory.display().to_string(),
        "files": files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::fixtures::{at_both_widths, drawn};

    const IDLE: PassageModelDownload = PassageModelDownload::Idle;

    fn report(name: &'static str, needs_download: bool) -> PassageModelFileReport {
        let mut report = PassageModelFileReport::default();
        report.name = name;
        report.byte_count = 7;
        report.needs_download = needs_download;
        report
    }

    #[test]
    fn a_sync_names_each_file_its_outcome_and_the_folder() {
        let mut large = report("model.onnx", true);
        large.byte_count = 127_737_036;
        assert_eq!(
            download_line(&large),
            "passage-model: downloading model.onnx (128 MB)"
        );
        let reports = [large, report("tokenizer.json", false)];
        let folder = Path::new("/data/passage-model");
        let shown = [
            at_both_widths(|page| draw_files(page, &reports, folder, false)),
            at_both_widths(|page| draw_files(page, &reports, folder, true)),
            at_both_widths(|page| draw_status(page, &PassageModelState::Absent, &IDLE, folder)),
        ];
        insta::assert_snapshot!("passage-model", shown.join("\n"));
        let document = files_json(&reports, folder, true);
        assert_eq!(document["dryRun"], true);
        assert_eq!(document["files"][0]["byteCount"], 127_737_036);
        assert_eq!(document["files"][1]["needsDownload"], false);
    }

    #[cfg(unix)]
    #[test]
    fn a_cut_off_download_goes_on_in_a_process_group_of_its_own() {
        use std::os::unix::fs::PermissionsExt;
        let folder = crate::scratch::scratch_folder("passage-model", "hand-off");
        let binary = folder.join("ownserp");
        std::fs::write(
            &binary,
            "#!/bin/sh\necho \"$*\" >\"$0.words\"\nps -o pgid= -p $$ >\"$0.group\"\n",
        )
        .expect("a stand-in for the binary");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        let mut child = start_detached_sync(binary.clone()).expect("started");
        assert!(child.wait().expect("ended").success());
        let written = |suffix: &str| {
            std::fs::read_to_string(binary.with_extension(suffix)).expect("the stand-in ran")
        };
        assert_eq!(written("words").trim(), DETACHED_SYNC_ARGUMENTS.join(" "));
        assert_eq!(written("group").trim(), child.id().to_string());
        crate::cli::command(None)
            .expect("commands")
            .try_get_matches_from(std::iter::once("ownserp").chain(DETACHED_SYNC_ARGUMENTS))
            .expect("the binary takes these words");
    }

    #[tokio::test]
    async fn a_stop_signal_ends_the_sync_with_the_signal_exit_code() {
        let stopped = until_stopped(std::future::pending::<anyhow::Result<()>>(), async { 130 })
            .await
            .expect_err("stopped");
        let exit = stopped.downcast_ref::<CommandExit>().expect("exit");
        assert_eq!(exit.code, 130);
        assert!(
            exit.message
                .as_deref()
                .is_some_and(|message| message.contains("removed")),
            "{stopped}"
        );
        let finished = until_stopped(async { Ok(7) }, std::future::pending::<u8>()).await;
        assert_eq!(finished.expect("finished"), 7);
    }

    #[test]
    fn a_model_that_cannot_load_or_is_outdated_warns_with_its_own_step() {
        let folder = Path::new("/data/passage-model");
        let outdated =
            doctor_warning(&PassageModelState::Outdated, &IDLE, folder).expect("outdated");
        assert!(outdated.contains("older pinned revision"), "{outdated}");
        assert!(
            outdated.contains("ownserp passage-model sync"),
            "{outdated}"
        );
        let unloadable = PassageModelState::Unloadable {
            reason: "the network cannot be loaded".to_owned(),
        };
        let warning = doctor_warning(&unloadable, &IDLE, folder).expect("unloadable");
        assert!(warning.contains("verified but cannot load"), "{warning}");
        assert!(
            warning.contains("https://github.com/devops-infinity/ownserp/issues"),
            "{warning}"
        );
        assert!(!warning.contains("passage-model sync"), "{warning}");
        let (name, detail) = state_words(&unloadable, &IDLE);
        assert_eq!(name, "cannotLoad");
        assert!(detail.contains(ownserp_core::VERSION), "{detail}");
    }

    #[test]
    fn doctor_warns_only_about_an_incomplete_or_damaged_model() {
        let folder = Path::new("/data/passage-model");
        assert_eq!(
            doctor_warning(&PassageModelState::Ready, &IDLE, folder),
            None
        );
        assert_eq!(
            doctor_warning(&PassageModelState::Absent, &IDLE, folder),
            None
        );
        let partial = doctor_warning(&PassageModelState::Partial, &IDLE, folder).expect("partial");
        assert!(partial.contains("incomplete"), "{partial}");
        assert!(partial.contains("ownserp passage-model sync"), "{partial}");
        let damaged = PassageModelState::Damaged {
            reason: "model.onnx does not match its pinned SHA-256".to_owned(),
        };
        let damaged = doctor_warning(&damaged, &IDLE, folder).expect("damaged");
        assert!(damaged.contains("pinned SHA-256"), "{damaged}");
    }

    #[test]
    fn each_model_state_has_its_words_and_only_installed_skips_the_fallback() {
        let folder = Path::new("/data/passage-model");
        let damaged = PassageModelState::Damaged {
            reason: "model.onnx does not match its pinned SHA-256".to_owned(),
        };
        for (state, name) in [
            (PassageModelState::Ready, "installed"),
            (PassageModelState::Absent, "notInstalled"),
            (PassageModelState::Partial, "incomplete"),
            (damaged, "damaged"),
        ] {
            let (state_name, detail) = state_words(&state, &IDLE);
            assert_eq!(state_name, name);
            assert_eq!(
                detail.contains("word match"),
                state != PassageModelState::Ready,
                "{detail}"
            );
            let document = doctor_json(&state, &IDLE, folder);
            assert_eq!(document["state"], name);
            assert_eq!(document["folder"], "/data/passage-model");
            let section = doctor_section(&state, &IDLE, folder);
            assert!(
                section.checks[0]
                    .value
                    .ends_with(", at /data/passage-model"),
                "{section:?}"
            );
            assert_eq!(
                section.note.contains("word match"),
                state != PassageModelState::Ready,
                "{section:?}"
            );
        }
        let status = drawn(None, |page| {
            draw_status(page, &PassageModelState::Absent, &IDLE, folder);
        });
        assert!(status.contains("ettin-reranker-32m-v1"), "{status}");
        assert!(
            status.contains("  ownserp passage-model sync\n"),
            "{status}"
        );
    }
}
