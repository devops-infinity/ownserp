use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::error::{Error, Result, code, io};
use crate::file_safety::{
    create_new_private_file, create_private_dir, open_regular_no_follow, sync_dir,
};
use crate::outbound::{AnswerLimit, Outbound};
use crate::stale_files::{is_temporary_of, remove_stale_files, temporary_name};

pub(super) const MODEL_REPOSITORY_URL: &str =
    "https://huggingface.co/cross-encoder/ettin-reranker-32m-v1/resolve";
pub(super) const MODEL_REVISION: &str = "b33e5ceb5110773ea9cf5e00c9bedc83a8c2afdd";
pub(super) const REVISION_FILE: &str = "revision";
const MAX_REVISION_BYTES: u64 = 256;
pub(super) const DOWNLOAD_SILENCE: Duration = Duration::from_secs(60);
const QUEUED_CHUNKS: usize = 16;
const CONNECT_TIMEOUT_SECS: u64 = 10;
const MAX_REDIRECTS: usize = 5;
const STALE_TEMPORARY_AGE: Duration = Duration::from_secs(3_600);
const WRITING: &str = "writing a passage model file";
const RECORDING_REVISION: &str = "recording the passage model revision";
const RESYNC_REMEDY: &str = "Nothing was saved for this file. Run ownserp passage-model sync again; it keeps every file it already verified.";

#[derive(Debug, Clone, Copy)]
pub(super) struct ModelFile {
    pub(super) remote_path: &'static str,
    pub(super) name: &'static str,
    pub(super) byte_count: u64,
    pub(super) sha256: &'static str,
}

pub(super) const TRANSFORMER_FILE: ModelFile = ModelFile {
    remote_path: "onnx/model.onnx",
    name: "model.onnx",
    byte_count: 127_737_036,
    sha256: "31061d9f54e8303f5d95cf3433dcf99f50d5f6de283c3b8357452be8c824142f",
};
pub(super) const TOKENIZER_FILE: ModelFile = ModelFile {
    remote_path: "tokenizer.json",
    name: "tokenizer.json",
    byte_count: 3_583_327,
    sha256: "28c5e078e4c52aa37cf0e6de1a212878f3dbd58dd1c70466298efe0b6b86db35",
};
pub(super) const DENSE_LAYER_FILE: ModelFile = ModelFile {
    remote_path: "2_Dense/model.safetensors",
    name: "dense.safetensors",
    byte_count: 589_912,
    sha256: "ae4d8431b8ed8afeda16dd51608c4cb7e0f810724a91423dbbb867c047285000",
};
pub(super) const NORM_LAYER_FILE: ModelFile = ModelFile {
    remote_path: "3_LayerNorm/model.safetensors",
    name: "norm.safetensors",
    byte_count: 3_224,
    sha256: "3e8b5ae0d2716b538d0cdd8664bef438f20a09a1b79654fc09f19560197d3274",
};
pub(super) const OUTPUT_LAYER_FILE: ModelFile = ModelFile {
    remote_path: "4_Dense/model.safetensors",
    name: "output.safetensors",
    byte_count: 1_684,
    sha256: "03aa39279659756a52fb02cd569b97f2d1fb0d8036ab74d45c4736f358389e01",
};
pub(super) const MODEL_FILES: [ModelFile; 5] = [
    TRANSFORMER_FILE,
    TOKENIZER_FILE,
    DENSE_LAYER_FILE,
    NORM_LAYER_FILE,
    OUTPUT_LAYER_FILE,
];

/// One pinned file of the passage model, and whether a sync downloaded it or would download it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PassageModelFileReport {
    /// File name inside the passage-model folder.
    pub name: &'static str,
    /// Pinned size in bytes.
    pub byte_count: u64,
    /// Whether no verified copy was saved, so the sync downloaded the file or would download it.
    pub needs_download: bool,
}

/// How complete and intact the saved passage model is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PassageModelState {
    /// No model file is saved.
    Absent,
    /// Some files are missing or do not have their pinned size.
    Partial,
    /// Every file has its pinned size, and one does not match its pinned SHA-256.
    Damaged {
        /// Which file failed and why.
        reason: String,
    },
    /// The files were saved from an older pinned revision and do not match this one.
    Outdated,
    /// Every file matches its pin, and the model still cannot be loaded.
    Unloadable {
        /// What failed while loading.
        reason: String,
    },
    /// Every file matches its pinned size and SHA-256, and the model loads.
    Ready,
}

/// Lists each pinned file and whether a sync would download it, and writes nothing.
pub fn passage_model_plan(directory: &Path) -> Vec<PassageModelFileReport> {
    plan_of(directory, &MODEL_FILES)
}

/// Removes temporary files that an interrupted sync left in `directory` more than an hour ago.
pub fn remove_stale_passage_model_downloads(directory: &Path) {
    remove_stale_temporaries(directory, &MODEL_FILES, SystemTime::now());
}

pub(super) fn remove_stale_temporaries(directory: &Path, files: &[ModelFile], now: SystemTime) {
    remove_stale_files(directory, now, STALE_TEMPORARY_AGE, |name| {
        is_temporary_of(name, REVISION_FILE)
            || files.iter().any(|file| is_temporary_of(name, file.name))
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoundFiles {
    NoFile,
    Incomplete,
    Complete,
}

fn found_files(directory: &Path, files: &[ModelFile]) -> FoundFiles {
    if !files.iter().any(|file| directory.join(file.name).exists()) {
        return FoundFiles::NoFile;
    }
    let holds_every_file = files.iter().all(|file| has_pinned_size(directory, file));
    if holds_every_file {
        FoundFiles::Complete
    } else {
        FoundFiles::Incomplete
    }
}

fn has_pinned_size(directory: &Path, file: &ModelFile) -> bool {
    std::fs::metadata(directory.join(file.name))
        .is_ok_and(|found| found.is_file() && found.len() == file.byte_count)
}

fn verified_payload(directory: &Path, file: &ModelFile) -> std::result::Result<Vec<u8>, String> {
    let mut payload = Vec::new();
    open_regular_no_follow(&directory.join(file.name))
        .and_then(|mut handle| handle.read_to_end(&mut payload))
        .map_err(|error| format!("{} cannot be read: {error}", file.name))?;
    if !is_verified(&payload, file) {
        return Err(format!("{} does not match its pinned SHA-256", file.name));
    }
    Ok(payload)
}

// Payloads in the order of `files`, or the state that keeps them from loading.
pub(super) fn verified_files(
    directory: &Path,
    files: &[ModelFile],
    revision: &str,
) -> std::result::Result<Vec<Vec<u8>>, PassageModelState> {
    let found = found_files(directory, files);
    if found == FoundFiles::NoFile {
        return Err(PassageModelState::Absent);
    }
    let is_older = recorded_revision(directory).is_some_and(|recorded| recorded != revision);
    if found == FoundFiles::Incomplete {
        return Err(if is_older {
            PassageModelState::Outdated
        } else {
            PassageModelState::Partial
        });
    }
    files
        .iter()
        .map(|file| {
            verified_payload(directory, file).map_err(|reason| {
                if is_older {
                    PassageModelState::Outdated
                } else {
                    PassageModelState::Damaged { reason }
                }
            })
        })
        .collect()
}

#[cfg(test)]
pub(super) fn state_of(directory: &Path, files: &[ModelFile], revision: &str) -> PassageModelState {
    match verified_files(directory, files, revision) {
        Ok(_) => PassageModelState::Ready,
        Err(state) => state,
    }
}

fn recorded_revision(directory: &Path) -> Option<String> {
    let handle = open_regular_no_follow(&directory.join(REVISION_FILE)).ok()?;
    if handle.metadata().ok()?.len() > MAX_REVISION_BYTES {
        return None;
    }
    let mut text = String::new();
    handle
        .take(MAX_REVISION_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn holds_older_revision(directory: &Path) -> bool {
    recorded_revision(directory).is_some_and(|recorded| recorded != MODEL_REVISION)
}

fn record_revision(directory: &Path, revision: &str) -> Result<()> {
    let temporary = TemporaryFile::new(directory.join(temporary_name(REVISION_FILE, stamp())));
    let mut output = create_new_private_file(temporary.path()).map_err(io(RECORDING_REVISION))?;
    output
        .write_all(revision.as_bytes())
        .and_then(|()| output.sync_all())
        .map_err(io(RECORDING_REVISION))?;
    drop(output);
    std::fs::rename(temporary.path(), directory.join(REVISION_FILE))
        .map_err(io(RECORDING_REVISION))?;
    temporary.keep();
    sync_dir(directory);
    Ok(())
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
}

pub(super) fn plan_of(directory: &Path, files: &[ModelFile]) -> Vec<PassageModelFileReport> {
    files
        .iter()
        .map(|file| report(file, !holds_verified_copy(directory, file)))
        .collect()
}

fn holds_verified_copy(directory: &Path, file: &ModelFile) -> bool {
    has_pinned_size(directory, file) && verified_payload(directory, file).is_ok()
}

fn is_verified(payload: &[u8], file: &ModelFile) -> bool {
    u64::try_from(payload.len()).is_ok_and(|length| length == file.byte_count)
        && hex::encode(Sha256::digest(payload)) == file.sha256
}

const fn report(file: &ModelFile, needs_download: bool) -> PassageModelFileReport {
    PassageModelFileReport {
        name: file.name,
        byte_count: file.byte_count,
        needs_download,
    }
}

pub(super) fn download_client(silence: Duration) -> Result<Outbound> {
    Outbound::new(
        AnswerLimit::Silence(silence),
        Duration::from_secs(CONNECT_TIMEOUT_SECS),
        || reqwest::redirect::Policy::limited(MAX_REDIRECTS),
        "building the passage model client",
    )
}

pub(super) async fn sync_files(
    client: &Outbound,
    base_url: &str,
    directory: &Path,
    files: &[ModelFile],
    revision: &str,
    starting: impl Fn(&PassageModelFileReport),
) -> Result<Vec<PassageModelFileReport>> {
    create_private_dir(directory).map_err(io("creating the passage model folder"))?;
    remove_stale_temporaries(directory, files, SystemTime::now());
    let mut reports = Vec::with_capacity(files.len());
    for file in files {
        let needs_download = lacks_verified_copy(directory, file).await?;
        if needs_download {
            starting(&report(file, needs_download));
            let url = format!("{base_url}/{}", file.remote_path);
            download(client, &url, directory, file).await?;
        }
        reports.push(report(file, needs_download));
    }
    record_revision(directory, revision)?;
    Ok(reports)
}

// Hashing the largest file takes a while, so it never runs on a thread that serves requests.
async fn lacks_verified_copy(directory: &Path, file: &ModelFile) -> Result<bool> {
    let (directory, file) = (directory.to_path_buf(), *file);
    tokio::task::spawn_blocking(move || !holds_verified_copy(&directory, &file))
        .await
        .map_err(|error| io("checking a passage model file")(std::io::Error::other(error)))
}

async fn download(client: &Outbound, url: &str, directory: &Path, file: &ModelFile) -> Result<()> {
    let mut response = client
        .send(true, |http| http.get(url))
        .await
        .map_err(|error| Error::network("downloading the passage model", error))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(refused(format!("{} answered HTTP {status}", file.name)));
    }
    if response
        .content_length()
        .is_some_and(|length| length > file.byte_count)
    {
        return Err(larger_than_pinned(file));
    }
    let (chunks, received) = mpsc::channel(QUEUED_CHUNKS);
    let (directory, pinned) = (directory.to_path_buf(), *file);
    let writing = tokio::task::spawn_blocking(move || save_verified(received, &directory, &pinned));
    let read = send_chunks(&mut response, chunks, file).await;
    let written = writing
        .await
        .map_err(|error| io(WRITING)(std::io::Error::other(error)))?;
    read.and(written)
}

async fn send_chunks(
    response: &mut reqwest::Response,
    chunks: mpsc::Sender<Bytes>,
    file: &ModelFile,
) -> Result<()> {
    let mut length: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Error::network("reading the passage model", error))?
    {
        length = length.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if length > file.byte_count {
            return Err(larger_than_pinned(file));
        }
        if chunks.send(chunk).await.is_err() {
            // The writer stopped, and its own error says why.
            return Ok(());
        }
    }
    Ok(())
}

// Removed when dropped, so an error or an interrupted download leaves no partial file.
#[derive(Debug)]
pub(super) struct TemporaryFile {
    path: PathBuf,
    is_kept: bool,
}

impl TemporaryFile {
    pub(super) const fn new(path: PathBuf) -> Self {
        Self {
            path,
            is_kept: false,
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn keep(mut self) {
        self.is_kept = true;
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if !self.is_kept {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// Writing and hashing the largest file takes a while, so this runs on a thread that serves no request.
fn save_verified(
    mut chunks: mpsc::Receiver<Bytes>,
    directory: &Path,
    file: &ModelFile,
) -> Result<()> {
    let temporary = TemporaryFile::new(directory.join(temporary_name(file.name, stamp())));
    let mut output = create_new_private_file(temporary.path()).map_err(io(WRITING))?;
    let mut hasher = Sha256::new();
    let mut length: u64 = 0;
    while let Some(chunk) = chunks.blocking_recv() {
        length = length.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        hasher.update(&chunk);
        output.write_all(&chunk).map_err(io(WRITING))?;
    }
    if length != file.byte_count || hex::encode(hasher.finalize()) != file.sha256 {
        return Err(refused(format!(
            "{} does not match its pinned size and SHA-256, so it was not saved",
            file.name
        )));
    }
    output.sync_all().map_err(io(WRITING))?;
    drop(output);
    std::fs::rename(temporary.path(), directory.join(file.name)).map_err(io(WRITING))?;
    temporary.keep();
    sync_dir(directory);
    Ok(())
}

fn larger_than_pinned(file: &ModelFile) -> Error {
    refused(format!(
        "{} is larger than its pinned {} bytes, so it was not saved",
        file.name, file.byte_count
    ))
}

fn refused(message: String) -> Error {
    Error::Refused {
        code: code::UPSTREAM_FAILED,
        message: format!("the passage model download was refused: {message}"),
        remedy: RESYNC_REMEDY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch_dir::ScratchDir;

    #[test]
    fn a_revision_written_over_an_older_one_holds_exactly_the_new_revision() {
        let folder = ScratchDir::new("passage-record-revision");
        std::fs::write(
            folder.join(REVISION_FILE),
            "an-older-and-much-longer-revision",
        )
        .expect("older revision");
        record_revision(&folder, "new").expect("record");
        assert_eq!(
            std::fs::read_to_string(folder.join(REVISION_FILE)).expect("revision"),
            "new"
        );
        let names: Vec<std::ffi::OsString> = std::fs::read_dir(folder.path())
            .expect("folder")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, [REVISION_FILE]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_model_file_or_revision_is_not_followed() {
        let folder = ScratchDir::new("passage-linked-files");
        let elsewhere = folder.join("elsewhere");
        std::fs::write(&elsewhere, "payload").expect("target");
        let file = ModelFile {
            remote_path: "model.bin",
            name: "model.bin",
            byte_count: 7,
            sha256: "0",
        };
        std::os::unix::fs::symlink(&elsewhere, folder.join(file.name)).expect("model link");
        let reason = verified_payload(&folder, &file).expect_err("refused");
        assert_eq!(
            reason,
            "model.bin cannot be read: it is a symbolic link, which ownserp does not follow"
        );
        std::os::unix::fs::symlink(&elsewhere, folder.join(REVISION_FILE)).expect("link");
        assert_eq!(recorded_revision(&folder), None);
        std::fs::remove_file(folder.join(REVISION_FILE)).expect("unlink");
        std::fs::write(folder.join(REVISION_FILE), "abc\n").expect("revision");
        assert_eq!(recorded_revision(&folder).as_deref(), Some("abc"));
    }
}
