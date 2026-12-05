mod fallback;
mod files;
mod head;
mod tokens;

use std::cell::{Cell, OnceCell};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rten::Model;
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, Tensor};
use rten_text::tokenizer::Tokenizer;
use tokio_util::sync::CancellationToken;

pub(crate) use fallback::Fallback;
pub use files::{
    PassageModelFileReport, PassageModelState, passage_model_plan,
    remove_stale_passage_model_downloads, sync_passage_model,
};

use crate::error::{Error, Result, code};
use files::{MODEL_FILES, MODEL_REVISION, REVISION_FILE, verified_files};
use head::ScoringHead;
use tokens::{PaddedBatch, build_tokenizer, padded, paired_tokens, with_unused_byte_entries};

const PASSAGE_MODEL_DIRECTORY: &str = "passage-model";
const BATCH_SIZE: usize = 16;
const SCORING_AT_ONCE: usize = 2;
const REPAIR_REMEDY: &str = "Run ownserp passage-model sync to download the passage model again; research picks passages by word match until then.";

static LOADED: Mutex<BTreeMap<PathBuf, Arc<PassageModel>>> = Mutex::new(BTreeMap::new());
static FAILED: Mutex<BTreeMap<PathBuf, (Fingerprint, PassageModelState)>> =
    Mutex::new(BTreeMap::new());
static LOAD_GUARD: Mutex<()> = Mutex::new(());
static SCORING_PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(SCORING_AT_ONCE);

/// The passage-model folder inside the data directory, where `passage-model sync` saves the model.
pub fn passage_model_directory() -> Result<PathBuf> {
    let data = crate::config::default_data_dir();
    if !data.is_absolute() {
        return Err(Error::Config(
            "no absolute data folder holds the passage model; set HOME or XDG_DATA_HOME (LOCALAPPDATA on Windows)"
                .to_owned(),
        ));
    }
    Ok(data.join(PASSAGE_MODEL_DIRECTORY))
}

/// Loads the saved passage model the way research does and reports whether research can use it.
pub fn passage_model_state(directory: &Path) -> PassageModelState {
    match load_model(directory) {
        Ok(_) => PassageModelState::Ready,
        Err(state) => state,
    }
}

pub(crate) fn research_directory() -> std::result::Result<PathBuf, Fallback> {
    // Unit tests never load a model that a developer synced into the real data folder.
    if cfg!(test) {
        return Err(Fallback::Model(PassageModelState::Absent));
    }
    passage_model_directory().map_err(|_| Fallback::NoDataFolder)
}

fn unusable(reason: &str) -> Error {
    Error::Refused {
        code: code::INTERNAL_ERROR,
        message: format!("the passage model cannot be used: {reason}"),
        remedy: REPAIR_REMEDY,
    }
}

pub(crate) struct PassageModel {
    transformer: Model,
    tokenizer_json: String,
    head: ScoringHead,
}

impl std::fmt::Debug for PassageModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PassageModel")
            .finish_non_exhaustive()
    }
}

impl PassageModel {
    fn load(directory: &Path) -> std::result::Result<Self, PassageModelState> {
        let payloads = verified_files(directory, &MODEL_FILES, MODEL_REVISION)?;
        let [transformer, tokenizer, dense, norm, output]: [Vec<u8>; 5] = payloads
            .try_into()
            .map_err(|_| PassageModelState::Unloadable {
                reason: "the model does not have five files".to_owned(),
            })?;
        Self::build(transformer, tokenizer, &dense, &norm, &output).map_err(|error| {
            PassageModelState::Unloadable {
                reason: error.to_string(),
            }
        })
    }

    fn build(
        transformer: Vec<u8>,
        tokenizer: Vec<u8>,
        dense: &[u8],
        norm: &[u8],
        output: &[u8],
    ) -> Result<Self> {
        let saved_tokenizer = String::from_utf8(tokenizer)
            .map_err(|error| unusable(&format!("the tokenizer is not text: {error}")))?;
        let tokenizer_json = with_unused_byte_entries(&saved_tokenizer)?;
        build_tokenizer(&tokenizer_json)?;
        let head = ScoringHead::from_tensors(dense, norm, output)?;
        let transformer = Model::load(transformer)
            .map_err(|error| unusable(&format!("the network cannot be loaded: {error}")))?;
        Ok(Self {
            transformer,
            tokenizer_json,
            head,
        })
    }

    fn session(&self) -> Result<ScoringSession<'_>> {
        Ok(ScoringSession {
            model: self,
            tokenizer: build_tokenizer(&self.tokenizer_json)?,
        })
    }

    fn batch_scores(&self, batch: PaddedBatch) -> Result<Vec<f32>> {
        let PaddedBatch {
            row_count,
            tokens_per_row,
            token_ids,
            attention_mask,
        } = batch;
        let shape = [row_count, tokens_per_row];
        let token_ids = NdTensor::from_data(shape, token_ids);
        let attention_mask = NdTensor::from_data(shape, attention_mask);
        let node_id = |name: &str| {
            self.transformer
                .node_id(name)
                .map_err(|error| unusable(&format!("the network lacks {name}: {error}")))
        };
        let output_id = self
            .transformer
            .output_ids()
            .first()
            .copied()
            .ok_or_else(|| unusable("the network has no output"))?;
        let hidden_states: Tensor<f32> = self
            .transformer
            .run(
                vec![
                    (node_id("input_ids")?, token_ids.view().into()),
                    (node_id("attention_mask")?, attention_mask.view().into()),
                ],
                &[output_id],
                None,
            )
            .map_err(|error| unusable(&format!("the network failed: {error}")))?
            .into_iter()
            .next()
            .and_then(|network_answer| network_answer.try_into().ok())
            .ok_or_else(|| unusable("the network returned no numbers"))?;
        let flat_states: Vec<f32> = hidden_states.iter().copied().collect();
        let width = self.head.width();
        let floats_per_row = tokens_per_row.saturating_mul(width);
        if flat_states.len() != row_count.saturating_mul(floats_per_row) {
            return Err(unusable("the network returned an unexpected shape"));
        }
        Ok(flat_states
            .chunks_exact(floats_per_row.max(1))
            .filter_map(|row| row.get(..width))
            .map(|first_token_embedding| self.head.score(first_token_embedding))
            .collect())
    }
}

// rten-text 0.28 tokenizers hold trait objects that are neither Send nor Sync, so each session builds its own.
struct ScoringSession<'model> {
    model: &'model PassageModel,
    tokenizer: Tokenizer,
}

impl ScoringSession<'_> {
    fn scores(&self, question: &str, passages: &[String]) -> Result<Vec<f32>> {
        let question_tokens = tokens::tokens(&self.tokenizer, question)?;
        let rows = passages
            .iter()
            .map(|passage| {
                Ok(paired_tokens(
                    &question_tokens,
                    &tokens::tokens(&self.tokenizer, passage)?,
                ))
            })
            .collect::<Result<Vec<Vec<u32>>>>()?;
        let mut scores = Vec::with_capacity(rows.len());
        for batch in rows.chunks(BATCH_SIZE) {
            scores.extend(self.model.batch_scores(padded(batch))?);
        }
        Ok(scores)
    }
}

type ScoreFn<'a> = Box<dyn Fn(&str, &[String]) -> Result<Vec<f32>> + 'a>;

/// Scores passages with the model until a failure, a cancel, or the time budget stops it, then keeps the reason.
pub(crate) struct ModelJudge<'a> {
    score: ScoreFn<'a>,
    cancellation: CancellationToken,
    deadline: Instant,
    budget: Duration,
    failure: OnceCell<Fallback>,
    unanswered: Cell<usize>,
}

impl<'a> ModelJudge<'a> {
    fn new(
        score: ScoreFn<'a>,
        cancellation: CancellationToken,
        deadline: Instant,
        budget: Duration,
    ) -> Self {
        Self {
            score,
            cancellation,
            deadline,
            budget,
            failure: OnceCell::new(),
            unanswered: Cell::new(0),
        }
    }

    pub(crate) fn judge(&self, question: &str, passages: &[String]) -> Option<Vec<f32>> {
        if self.failure.get().is_some() {
            return None;
        }
        let judged = match self.stop_reason() {
            Some(reason) => Err(reason),
            None => (self.score)(question, passages)
                .map_err(|error| Fallback::RuntimeFailed(error.to_string())),
        };
        match judged {
            Ok(scores) if scores.len() == passages.len() => Some(scores),
            Ok(_) => {
                let _ = self.failure.set(Fallback::RuntimeFailed(
                    "the passage model returned a score count that does not match the passages"
                        .to_owned(),
                ));
                None
            }
            Err(reason) => {
                let _ = self.failure.set(reason);
                None
            }
        }
    }

    pub(crate) fn count_unanswered(&self) {
        self.unanswered.set(self.unanswered.get().saturating_add(1));
    }

    fn stop_reason(&self) -> Option<Fallback> {
        if self.cancellation.is_cancelled() {
            return Some(Fallback::Cancelled);
        }
        (Instant::now() >= self.deadline).then_some(Fallback::BudgetSpent(self.budget))
    }

    fn finish(self) -> (Option<Fallback>, usize) {
        (self.failure.into_inner(), self.unanswered.get())
    }
}

/// What a model run returned, why it stopped partway if it did, and how many judged pages kept no passage.
#[derive(Debug)]
pub(crate) struct Judged<T> {
    pub(crate) value: T,
    pub(crate) fallback: Option<Fallback>,
    pub(crate) unanswered: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint(Vec<Option<(u64, Option<SystemTime>)>>);

fn fingerprint(directory: &Path) -> Fingerprint {
    Fingerprint(
        MODEL_FILES
            .iter()
            .map(|file| file.name)
            .chain([REVISION_FILE])
            .map(|name| {
                std::fs::metadata(directory.join(name))
                    .ok()
                    .map(|found| (found.len(), found.modified().ok()))
            })
            .collect(),
    )
}

fn cached(directory: &Path) -> Option<Arc<PassageModel>> {
    LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(directory)
        .cloned()
}

fn remembered_failure(directory: &Path, print: &Fingerprint) -> Option<PassageModelState> {
    FAILED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(directory)
        .filter(|(seen, _)| seen == print)
        .map(|(_, state)| state.clone())
}

// A failed load is remembered by the files' sizes and modified times, so unchanged files are not read again.
fn load_model(directory: &Path) -> std::result::Result<Arc<PassageModel>, PassageModelState> {
    let _loading = LOAD_GUARD.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(model) = cached(directory) {
        return Ok(model);
    }
    let print = fingerprint(directory);
    if let Some(state) = remembered_failure(directory, &print) {
        return Err(state);
    }
    match PassageModel::load(directory) {
        Ok(model) => {
            let model = Arc::new(model);
            LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(directory.to_path_buf(), Arc::clone(&model));
            FAILED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(directory);
            Ok(model)
        }
        Err(state) => {
            if state != PassageModelState::Absent {
                tracing::warn!(state = %state.detail(), "the passage model was not loaded");
            }
            FAILED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(directory.to_path_buf(), (print, state.clone()));
            Err(state)
        }
    }
}

async fn shared_model(directory: PathBuf) -> std::result::Result<Arc<PassageModel>, Fallback> {
    if let Some(model) = cached(&directory) {
        return Ok(model);
    }
    tokio::task::spawn_blocking(move || load_model(&directory))
        .await
        .map_err(|error| {
            Fallback::RuntimeFailed(format!("loading the passage model stopped: {error}"))
        })?
        .map_err(Fallback::Model)
}

async fn bounded<F: Future>(
    work: F,
    cancellation: &CancellationToken,
    deadline: Instant,
    budget: Duration,
) -> std::result::Result<F::Output, Fallback> {
    tokio::select! {
        biased;
        () = cancellation.cancelled() => Err(Fallback::Cancelled),
        () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
            Err(Fallback::BudgetSpent(budget))
        }
        output = work => Ok(output),
    }
}

/// Runs `work` with the shared model on a blocking thread, at most two at a time, within `budget`.
/// The model load and the wait for a scoring slot count inside the budget and stop on a cancel.
/// Err names why the model did not run at all.
pub(crate) async fn judged<T: Send + 'static>(
    directory: std::result::Result<PathBuf, Fallback>,
    budget: Duration,
    cancellation: &CancellationToken,
    work: impl FnOnce(&ModelJudge<'_>) -> T + Send + 'static,
) -> std::result::Result<Judged<T>, Fallback> {
    if cancellation.is_cancelled() {
        return Err(Fallback::Cancelled);
    }
    let deadline = Instant::now()
        .checked_add(budget)
        .filter(|_| !budget.is_zero())
        .ok_or(Fallback::BudgetSpent(budget))?;
    let directory = directory?;
    let model = bounded(shared_model(directory), cancellation, deadline, budget).await??;
    let permit = bounded(SCORING_PERMITS.acquire(), cancellation, deadline, budget)
        .await?
        .map_err(|error| Fallback::RuntimeFailed(format!("scoring passages stopped: {error}")))?;
    let cancellation = cancellation.clone();
    tokio::task::spawn_blocking(move || -> std::result::Result<Judged<T>, Fallback> {
        let _permit = permit;
        let session = model
            .session()
            .map_err(|error| Fallback::RuntimeFailed(error.to_string()))?;
        let judge = ModelJudge::new(
            Box::new(|question: &str, passages: &[String]| session.scores(question, passages)),
            cancellation,
            deadline,
            budget,
        );
        let value = work(&judge);
        let (fallback, unanswered) = judge.finish();
        Ok(Judged {
            value,
            fallback,
            unanswered,
        })
    })
    .await
    .unwrap_or_else(|error| {
        Err(Fallback::RuntimeFailed(format!(
            "scoring passages stopped: {error}"
        )))
    })
}

#[cfg(test)]
pub(crate) fn judge_for_test<'a>(
    score: impl Fn(&str, &[String]) -> Result<Vec<f32>> + 'a,
    cancellation: CancellationToken,
    budget: Duration,
) -> ModelJudge<'a> {
    let deadline = Instant::now() + budget;
    ModelJudge::new(Box::new(score), cancellation, deadline, budget)
}

#[cfg(test)]
pub(crate) fn failure_for_test(judge: ModelJudge<'_>) -> Option<String> {
    judge.finish().0.map(|fallback| fallback.reason())
}

#[cfg(test)]
pub(crate) fn unanswered_for_test(judge: &ModelJudge<'_>) -> usize {
    judge.unanswered.get()
}

#[cfg(test)]
mod tests;
