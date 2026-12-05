use std::path::Path;

use anyhow::Context;
use clap::{Args, Subcommand};
use ownserp_core::serde_json::{Value, json};
use ownserp_core::{
    PassageModelFileReport, PassageModelState, passage_model_directory, passage_model_plan,
    passage_model_state, sync_passage_model,
};

use crate::output::emit_lines;
use crate::runtime;

const MODEL_NAME: &str = "cross-encoder/ettin-reranker-32m-v1 (Apache-2.0)";
const WORD_MATCH_FALLBACK: &str =
    "research picks passages by word match until ownserp passage-model sync runs";

#[derive(Debug, Args)]
pub(crate) struct PassageModelArgs {
    #[command(subcommand)]
    pub(crate) command: PassageModelCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum PassageModelCommand {
    #[command(
        about = "Download the passage model that research uses to pick passages",
        long_about = "Download the passage model that research uses to pick passages: cross-encoder/ettin-reranker-32m-v1 (Apache-2.0), about 132 MB from huggingface.co at a pinned revision, into passage-model/ in the data folder. Each file is checked against its pinned size and SHA-256 before it replaces anything, and a file that does not match is refused and not saved. A file already saved and verified is kept. The server never downloads the model; without it, research picks passages by word match."
    )]
    Sync {
        #[arg(
            long = "dry-run",
            help = "List each file and whether it would be downloaded, and download nothing"
        )]
        dry_run: bool,
    },
    #[command(about = "Show whether the passage model is installed, and its folder")]
    Status,
}

pub(crate) fn run(args: PassageModelArgs) -> anyhow::Result<()> {
    let directory = passage_model_directory().context("finding the passage model folder")?;
    let lines = match args.command {
        PassageModelCommand::Status => status_lines(&passage_model_state(&directory), &directory),
        PassageModelCommand::Sync { dry_run: true } => {
            file_lines(&passage_model_plan(&directory), &directory, true)
        }
        PassageModelCommand::Sync { dry_run: false } => {
            let reports = runtime::block_on_and_stop(
                runtime::current_thread()?,
                sync_passage_model(&directory),
            )
            .context("downloading the passage model")?;
            file_lines(&reports, &directory, false)
        }
    };
    Ok(emit_lines(&lines)?)
}

fn state_words(state: &PassageModelState) -> (&'static str, String) {
    let (name, fault) = match state {
        PassageModelState::Ready => return ("installed", "installed".to_owned()),
        PassageModelState::Absent => ("notInstalled", "not installed".to_owned()),
        PassageModelState::Partial => ("incomplete", "incomplete".to_owned()),
        PassageModelState::Damaged { reason } => ("damaged", format!("damaged ({reason})")),
        _ => ("unknown", "unknown".to_owned()),
    };
    (name, format!("{fault}; {WORD_MATCH_FALLBACK}"))
}

pub(crate) fn doctor_lines(state: &PassageModelState, directory: &Path) -> Vec<String> {
    vec![
        "passage model:".to_owned(),
        format!("  {}, at {}", state_words(state).1, directory.display()),
    ]
}

pub(crate) fn doctor_json(state: &PassageModelState, directory: &Path) -> Value {
    let (state_name, detail) = state_words(state);
    json!({
        "state": state_name,
        "detail": detail,
        "folder": directory.display().to_string(),
    })
}

fn status_lines(state: &PassageModelState, directory: &Path) -> Vec<String> {
    vec![
        format!("passage model: {MODEL_NAME}"),
        format!("state: {}", state_words(state).1),
        format!("folder: {}", directory.display()),
    ]
}

fn file_lines(reports: &[PassageModelFileReport], directory: &Path, dry_run: bool) -> Vec<String> {
    let mut lines: Vec<String> = reports
        .iter()
        .map(|file| {
            let outcome = match (file.needs_download, dry_run) {
                (true, true) => "would be downloaded and verified",
                (true, false) => "downloaded and verified",
                (false, _) => "already saved and verified",
            };
            format!("{}: {outcome} ({} bytes)", file.name, file.byte_count)
        })
        .collect();
    lines.push(format!("folder: {}", directory.display()));
    let closing = if dry_run {
        "dry run: nothing was downloaded"
    } else {
        "a running server uses the model from its next research call"
    };
    lines.push(closing.to_owned());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(name: &'static str, needs_download: bool) -> PassageModelFileReport {
        PassageModelFileReport {
            name,
            byte_count: 7,
            needs_download,
        }
    }

    #[test]
    fn a_sync_names_each_file_its_outcome_and_the_folder() {
        let reports = [report("model.onnx", true), report("tokenizer.json", false)];
        let folder = Path::new("/data/passage-model");
        assert_eq!(
            file_lines(&reports, folder, false),
            [
                "model.onnx: downloaded and verified (7 bytes)",
                "tokenizer.json: already saved and verified (7 bytes)",
                "folder: /data/passage-model",
                "a running server uses the model from its next research call",
            ]
        );
        let planned = file_lines(&reports, folder, true);
        assert_eq!(
            planned.first().map(String::as_str),
            Some("model.onnx: would be downloaded and verified (7 bytes)")
        );
        assert_eq!(
            planned.last().map(String::as_str),
            Some("dry run: nothing was downloaded")
        );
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
            let (state_name, detail) = state_words(&state);
            assert_eq!(state_name, name);
            assert_eq!(
                detail.contains("word match"),
                state != PassageModelState::Ready,
                "{detail}"
            );
            let document = doctor_json(&state, folder);
            assert_eq!(document["state"], name);
            assert_eq!(document["folder"], "/data/passage-model");
            let lines = doctor_lines(&state, folder);
            assert_eq!(lines.first().map(String::as_str), Some("passage model:"));
            assert!(
                lines
                    .get(1)
                    .is_some_and(|line| line.ends_with(", at /data/passage-model")),
                "{lines:?}"
            );
        }
        let status = status_lines(&PassageModelState::Absent, folder);
        assert!(
            status
                .iter()
                .any(|line| line.contains("ettin-reranker-32m-v1"))
        );
        assert!(
            status
                .iter()
                .any(|line| line == "folder: /data/passage-model")
        );
    }
}
