use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::error::{Error, Result, code, io};
use crate::ledger::{no_follow, sync_dir};
use crate::stale_files::{is_temporary_of, remove_stale_files, temporary_name};

const MODEL_BASE_URL: &str = "https://huggingface.co/cross-encoder/ettin-reranker-32m-v1/resolve/b33e5ceb5110773ea9cf5e00c9bedc83a8c2afdd";
const DOWNLOAD_TIMEOUT_SECS: u64 = 900;
const CONNECT_TIMEOUT_SECS: u64 = 10;
const MAX_REDIRECTS: usize = 5;
const STALE_TEMPORARY_AGE: Duration = Duration::from_secs(3_600);
const WRITING: &str = "writing a passage model file";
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Every file matches its pinned size and SHA-256.
    Ready,
}

/// Reads the saved passage model files and reports whether research can use them.
pub fn passage_model_state(directory: &Path) -> PassageModelState {
    state_of(directory, &MODEL_FILES)
}

/// Lists each pinned file and whether a sync would download it, and writes nothing.
pub fn passage_model_plan(directory: &Path) -> Vec<PassageModelFileReport> {
    plan_of(directory, &MODEL_FILES)
}

/// Downloads each pinned file that has no verified copy and saves it only after its size and SHA-256 match.
pub async fn sync_passage_model(directory: &Path) -> Result<Vec<PassageModelFileReport>> {
    sync_files(&download_client()?, MODEL_BASE_URL, directory, &MODEL_FILES).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FoundFiles {
    NoFile,
    Incomplete,
    Complete,
}

pub(super) fn found_files(directory: &Path, files: &[ModelFile]) -> FoundFiles {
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

pub(super) fn verified_payload(
    directory: &Path,
    file: &ModelFile,
) -> std::result::Result<Vec<u8>, String> {
    let payload = std::fs::read(directory.join(file.name))
        .map_err(|error| format!("{} cannot be read: {}", file.name, error.kind()))?;
    if !is_verified(&payload, file) {
        return Err(format!("{} does not match its pinned SHA-256", file.name));
    }
    Ok(payload)
}

pub(super) fn state_of(directory: &Path, files: &[ModelFile]) -> PassageModelState {
    match found_files(directory, files) {
        FoundFiles::NoFile => PassageModelState::Absent,
        FoundFiles::Incomplete => PassageModelState::Partial,
        FoundFiles::Complete => files
            .iter()
            .find_map(|file| verified_payload(directory, file).err())
            .map_or(PassageModelState::Ready, |reason| {
                PassageModelState::Damaged { reason }
            }),
    }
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

fn download_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(DOWNLOAD_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .user_agent(format!("ownserp/{}", crate::VERSION))
        .tls_backend_preconfigured(crate::client::tls_client_config()?)
        .no_proxy()
        .build()
        .map_err(|error| Error::network("building the passage model client", error))
}

pub(super) async fn sync_files(
    client: &reqwest::Client,
    base_url: &str,
    directory: &Path,
    files: &[ModelFile],
) -> Result<Vec<PassageModelFileReport>> {
    create_private_directory(directory)?;
    remove_stale_files(directory, SystemTime::now(), STALE_TEMPORARY_AGE, |name| {
        files.iter().any(|file| is_temporary_of(name, file.name))
    });
    let mut reports = Vec::with_capacity(files.len());
    for file in files {
        let needs_download = !holds_verified_copy(directory, file);
        if needs_download {
            let url = format!("{base_url}/{}", file.remote_path);
            download(client, &url, directory, file).await?;
        }
        reports.push(report(file, needs_download));
    }
    Ok(reports)
}

fn create_private_directory(directory: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(directory)
        .map_err(io("creating the passage model folder"))
}

async fn download(
    client: &reqwest::Client,
    url: &str,
    directory: &Path,
    file: &ModelFile,
) -> Result<()> {
    let mut response = client
        .get(url)
        .send()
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
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temporary = directory.join(temporary_name(file.name, stamp));
    let saved = save_verified(&mut response, &temporary, file)
        .await
        .and_then(|()| std::fs::rename(&temporary, directory.join(file.name)).map_err(io(WRITING)));
    if saved.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    saved?;
    sync_dir(directory);
    Ok(())
}

async fn save_verified(
    response: &mut reqwest::Response,
    temporary: &Path,
    file: &ModelFile,
) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    no_follow(&mut options);
    let mut output = options.open(temporary).map_err(io(WRITING))?;
    let mut hasher = Sha256::new();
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
        hasher.update(&chunk);
        output.write_all(&chunk).map_err(io(WRITING))?;
    }
    output.sync_all().map_err(io(WRITING))?;
    if length != file.byte_count || hex::encode(hasher.finalize()) != file.sha256 {
        return Err(refused(format!(
            "{} does not match its pinned size and SHA-256, so it was not saved",
            file.name
        )));
    }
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
