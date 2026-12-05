mod files;
mod head;
mod tokens;

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rten::Model;
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, Tensor};
use rten_text::tokenizer::Tokenizer;
use tokio_util::sync::CancellationToken;

pub use files::{
    PassageModelFileReport, PassageModelState, passage_model_plan, passage_model_state,
    sync_passage_model,
};

use crate::error::{Error, Result, code};
use files::{
    DENSE_LAYER_FILE, FoundFiles, MODEL_FILES, ModelFile, NORM_LAYER_FILE, OUTPUT_LAYER_FILE,
    TOKENIZER_FILE, TRANSFORMER_FILE, found_files, verified_payload,
};
use head::ScoringHead;
use tokens::{PaddedBatch, build_tokenizer, padded, paired_tokens, with_unused_byte_entries};

const PASSAGE_MODEL_DIRECTORY: &str = "passage-model";
const BATCH_SIZE: usize = 16;
const SCORING_AT_ONCE: usize = 2;
const NOT_INSTALLED: &str = "the passage model is not installed";
const REPAIR_REMEDY: &str = "Run ownserp passage-model sync to download the passage model again; research picks passages by word match until then.";

static LOADED: Mutex<BTreeMap<PathBuf, Arc<PassageModel>>> = Mutex::new(BTreeMap::new());
static LOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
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

pub(crate) fn research_directory() -> Option<PathBuf> {
    // Unit tests never load a model that a developer synced into the real data folder.
    if cfg!(test) {
        return None;
    }
    passage_model_directory().ok()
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
    fn load(directory: &Path) -> Result<Option<Self>> {
        match found_files(directory, &MODEL_FILES) {
            FoundFiles::NoFile => return Ok(None),
            FoundFiles::Incomplete => return Err(unusable("its files are incomplete")),
            FoundFiles::Complete => {}
        }
        let read = |file: &ModelFile| {
            verified_payload(directory, file).map_err(|reason| unusable(&reason))
        };
        let saved_tokenizer = String::from_utf8(read(&TOKENIZER_FILE)?)
            .map_err(|error| unusable(&format!("the tokenizer is not text: {error}")))?;
        let tokenizer_json = with_unused_byte_entries(&saved_tokenizer)?;
        build_tokenizer(&tokenizer_json)?;
        let head = ScoringHead::from_tensors(
            &read(&DENSE_LAYER_FILE)?,
            &read(&NORM_LAYER_FILE)?,
            &read(&OUTPUT_LAYER_FILE)?,
        )?;
        let transformer = Model::load(read(&TRANSFORMER_FILE)?)
            .map_err(|error| unusable(&format!("the network cannot be loaded: {error}")))?;
        Ok(Some(Self {
            transformer,
            tokenizer_json,
            head,
        }))
    }

    fn session(&self) -> Result<ScoringSession<'_>> {
        Ok(ScoringSession {
            model: self,
            tokenizer: build_tokenizer(&self.tokenizer_json)?,
        })
    }

    fn batch_scores(&self, batch: &PaddedBatch) -> Result<Vec<f32>> {
        let shape = [batch.row_count, batch.tokens_per_row];
        let token_ids = NdTensor::from_data(shape, batch.token_ids.clone());
        let attention_mask = NdTensor::from_data(shape, batch.attention_mask.clone());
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
        let floats_per_row = batch.tokens_per_row.saturating_mul(width);
        if flat_states.len() != batch.row_count.saturating_mul(floats_per_row) {
            return Err(unusable("the network returned an unexpected shape"));
        }
        Ok(flat_states
            .chunks_exact(floats_per_row.max(1))
            .filter_map(|row| row.get(..width))
            .map(|first_token_embedding| self.head.score(first_token_embedding))
            .collect())
    }
}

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
                    question_tokens.clone(),
                    tokens::tokens(&self.tokenizer, passage)?,
                ))
            })
            .collect::<Result<Vec<Vec<u32>>>>()?;
        let mut scores = Vec::with_capacity(rows.len());
        for batch in rows.chunks(BATCH_SIZE) {
            scores.extend(self.model.batch_scores(&padded(batch))?);
        }
        Ok(scores)
    }
}

type ScoreFn<'a> = Box<dyn Fn(&str, &[String]) -> Result<Vec<f32>> + 'a>;

/// Scores passages with the model until a failure, a cancel, or the time budget stops it, then keeps the reason.
pub(crate) struct ModelJudge<'a> {
    score: ScoreFn<'a>,
    cancellation: CancellationToken,
    started: Instant,
    budget: Duration,
    failure: OnceCell<String>,
}

impl<'a> ModelJudge<'a> {
    fn new(score: ScoreFn<'a>, cancellation: CancellationToken, budget: Duration) -> Self {
        Self {
            score,
            cancellation,
            started: Instant::now(),
            budget,
            failure: OnceCell::new(),
        }
    }

    pub(crate) fn judge(&self, question: &str, passages: &[String]) -> Option<Vec<f32>> {
        if self.failure.get().is_some() {
            return None;
        }
        let judged = match self.stop_reason() {
            Some(reason) => Err(reason),
            None => (self.score)(question, passages).map_err(|error| error.to_string()),
        };
        match judged {
            Ok(scores) if scores.len() == passages.len() => Some(scores),
            Ok(_) => {
                let _ = self.failure.set(
                    "the passage model returned a score count that does not match the passages"
                        .to_owned(),
                );
                None
            }
            Err(reason) => {
                let _ = self.failure.set(reason);
                None
            }
        }
    }

    fn stop_reason(&self) -> Option<String> {
        if self.cancellation.is_cancelled() {
            return Some("the call was cancelled".to_owned());
        }
        (self.started.elapsed() >= self.budget).then(|| {
            format!(
                "scoring passages passed its {} second budget",
                self.budget.as_secs()
            )
        })
    }

    fn into_failure(self) -> Option<String> {
        self.failure.into_inner()
    }
}

fn cached(directory: &Path) -> Option<Arc<PassageModel>> {
    LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(directory)
        .cloned()
}

async fn shared_model(directory: Option<&Path>) -> std::result::Result<Arc<PassageModel>, String> {
    let directory = directory.ok_or_else(|| NOT_INSTALLED.to_owned())?;
    if let Some(model) = cached(directory) {
        return Ok(model);
    }
    let _loading = LOADING.lock().await;
    if let Some(model) = cached(directory) {
        return Ok(model);
    }
    let owned = directory.to_path_buf();
    match tokio::task::spawn_blocking(move || PassageModel::load(&owned)).await {
        Ok(Ok(Some(model))) => {
            let model = Arc::new(model);
            LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(directory.to_path_buf(), Arc::clone(&model));
            Ok(model)
        }
        Ok(Ok(None)) => Err(NOT_INSTALLED.to_owned()),
        Ok(Err(error)) => {
            tracing::warn!(%error, "the passage model was not loaded");
            Err(error.to_string())
        }
        Err(error) => Err(format!("loading the passage model stopped: {error}")),
    }
}

/// Runs `work` with the shared model on a blocking thread, at most two at a time.
/// Err names why the model did not run; the second value names why it stopped partway.
pub(crate) async fn judged<T: Send + 'static>(
    directory: Option<&Path>,
    budget: Duration,
    cancellation: &CancellationToken,
    work: impl FnOnce(&ModelJudge<'_>) -> T + Send + 'static,
) -> std::result::Result<(T, Option<String>), String> {
    let model = shared_model(directory).await?;
    let permit = SCORING_PERMITS
        .acquire()
        .await
        .map_err(|error| format!("scoring passages stopped: {error}"))?;
    let cancellation = cancellation.clone();
    tokio::task::spawn_blocking(
        move || -> std::result::Result<(T, Option<String>), String> {
            let _permit = permit;
            let session = model.session().map_err(|error| error.to_string())?;
            let judge = ModelJudge::new(
                Box::new(|question: &str, passages: &[String]| session.scores(question, passages)),
                cancellation,
                budget,
            );
            let value = work(&judge);
            Ok((value, judge.into_failure()))
        },
    )
    .await
    .unwrap_or_else(|error| Err(format!("scoring passages stopped: {error}")))
}

#[cfg(test)]
pub(crate) fn judge_for_test<'a>(
    score: impl Fn(&str, &[String]) -> Result<Vec<f32>> + 'a,
    cancellation: CancellationToken,
    budget: Duration,
) -> ModelJudge<'a> {
    ModelJudge::new(Box::new(score), cancellation, budget)
}

#[cfg(test)]
pub(crate) fn failure_for_test(judge: ModelJudge<'_>) -> Option<String> {
    judge.into_failure()
}

#[cfg(test)]
mod tests;
