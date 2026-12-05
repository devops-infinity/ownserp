use rten_text::tokenizer::{EncodeOptions, EncoderInput, Tokenizer};

use super::unusable;
use crate::error::Result;

pub(super) const CLASSIFIER_TOKEN: u32 = 50_281;
pub(super) const SEPARATOR_TOKEN: u32 = 50_282;
pub(super) const PADDING_TOKEN: u32 = 50_283;
pub(super) const MAX_TOKENS: usize = 512;
const SPECIAL_TOKENS_PER_PAIR: usize = 3;
pub(super) const FIRST_UNUSED_TOKEN: u64 = 1_000_000;

// The byte-level alphabet of GPT-2 style tokenizers: printable bytes map to themselves, the rest to U+0100 onward.
pub(super) fn byte_symbols() -> Vec<char> {
    let mut substitute_code_point = 256u32;
    (0..256u32)
        .filter_map(|byte| {
            let is_printable = (0x21..=0x7e).contains(&byte)
                || (0xa1..=0xac).contains(&byte)
                || (0xae..=0xff).contains(&byte);
            if is_printable {
                return char::from_u32(byte);
            }
            let symbol = char::from_u32(substitute_code_point);
            substitute_code_point = substitute_code_point.saturating_add(1);
            symbol
        })
        .collect()
}

// rten-text refuses a byte-level vocabulary that lacks any byte symbol, and this tokenizer lacks a few.
pub(super) fn with_unused_byte_entries(tokenizer_json: &str) -> Result<String> {
    let mut document: serde_json::Value = serde_json::from_str(tokenizer_json)
        .map_err(|error| unusable(&format!("the tokenizer is not JSON: {error}")))?;
    let vocabulary = document
        .pointer_mut("/model/vocab")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| unusable("the tokenizer has no vocabulary"))?;
    for (offset, symbol) in (0u64..).zip(byte_symbols()) {
        vocabulary
            .entry(symbol.to_string())
            .or_insert_with(|| FIRST_UNUSED_TOKEN.saturating_add(offset).into());
    }
    Ok(document.to_string())
}

pub(super) fn paired_tokens(question_tokens: &[u32], passage_tokens: &[u32]) -> Vec<u32> {
    let room = MAX_TOKENS.saturating_sub(SPECIAL_TOKENS_PER_PAIR);
    let (question_count, passage_count) =
        kept_counts(question_tokens.len(), passage_tokens.len(), room);
    let mut tokens = Vec::with_capacity(
        question_count
            .saturating_add(passage_count)
            .saturating_add(SPECIAL_TOKENS_PER_PAIR),
    );
    tokens.push(CLASSIFIER_TOKEN);
    tokens.extend_from_slice(question_tokens.get(..question_count).unwrap_or_default());
    tokens.push(SEPARATOR_TOKEN);
    tokens.extend_from_slice(passage_tokens.get(..passage_count).unwrap_or_default());
    tokens.push(SEPARATOR_TOKEN);
    tokens
}

// The longer side is cut first; when both are long, they share the room evenly.
fn kept_counts(question: usize, passage: usize, room: usize) -> (usize, usize) {
    if question.saturating_add(passage) <= room {
        return (question, passage);
    }
    let shorter = question.min(passage);
    if shorter.saturating_mul(2) <= room {
        let longer = room.saturating_sub(shorter);
        return if question <= passage {
            (question, longer)
        } else {
            (longer, passage)
        };
    }
    (room.div_ceil(2), room / 2)
}

#[derive(Debug)]
pub(super) struct PaddedBatch {
    pub(super) row_count: usize,
    pub(super) tokens_per_row: usize,
    pub(super) token_ids: Vec<i32>,
    pub(super) attention_mask: Vec<i32>,
}

pub(super) fn padded(rows: &[Vec<u32>]) -> PaddedBatch {
    let tokens_per_row = rows.iter().map(Vec::len).max().unwrap_or_default();
    let mut token_ids = Vec::with_capacity(rows.len().saturating_mul(tokens_per_row));
    let mut attention_mask = Vec::with_capacity(rows.len().saturating_mul(tokens_per_row));
    for row in rows {
        let padding_count = tokens_per_row.saturating_sub(row.len());
        token_ids.extend(row.iter().map(|token| token.cast_signed()));
        token_ids.extend(std::iter::repeat_n(
            PADDING_TOKEN.cast_signed(),
            padding_count,
        ));
        attention_mask.extend(std::iter::repeat_n(1, row.len()));
        attention_mask.extend(std::iter::repeat_n(0, padding_count));
    }
    PaddedBatch {
        row_count: rows.len(),
        tokens_per_row,
        token_ids,
        attention_mask,
    }
}

pub(super) fn build_tokenizer(tokenizer_json: &str) -> Result<Tokenizer> {
    Tokenizer::from_json(tokenizer_json)
        .map_err(|error| unusable(&format!("the tokenizer cannot be built: {error}")))
}

pub(super) fn tokens(tokenizer: &Tokenizer, text: &str) -> Result<Vec<u32>> {
    let options = EncodeOptions {
        max_chunk_len: None,
        overlap: 0,
    };
    tokenizer
        .encode(EncoderInput::Item(text), Some(options))
        .map(|encoded| encoded.into_token_ids())
        .map_err(|error| unusable(&format!("a text cannot be tokenized: {error}")))
}
