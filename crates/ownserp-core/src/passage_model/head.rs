use super::unusable;
use crate::error::Result;

const LAYER_NORM_EPSILON: f32 = 1e-5;

#[derive(Debug)]
pub(super) struct ScoringHead {
    dense_weights: Vec<f32>,
    norm_gains: Vec<f32>,
    norm_shifts: Vec<f32>,
    output_weights: Vec<f32>,
    output_bias: f32,
}

impl ScoringHead {
    pub(super) fn from_tensors(
        dense_payload: &[u8],
        norm_payload: &[u8],
        output_payload: &[u8],
    ) -> Result<Self> {
        let head = Self {
            dense_weights: tensor_floats(dense_payload, "linear.weight")?,
            norm_gains: tensor_floats(norm_payload, "norm.weight")?,
            norm_shifts: tensor_floats(norm_payload, "norm.bias")?,
            output_weights: tensor_floats(output_payload, "linear.weight")?,
            output_bias: tensor_floats(output_payload, "linear.bias")?
                .first()
                .copied()
                .ok_or_else(|| unusable("the output layer has no bias"))?,
        };
        let width = head.width();
        if width == 0
            || head.dense_weights.len() != width.saturating_mul(width)
            || head.norm_shifts.len() != width
            || head.output_weights.len() != width
        {
            return Err(unusable("the scoring layers do not agree on their size"));
        }
        Ok(head)
    }

    pub(super) fn width(&self) -> usize {
        self.norm_gains.len()
    }

    pub(super) fn score(&self, first_token_embedding: &[f32]) -> f32 {
        let activations: Vec<f32> = self
            .dense_weights
            .chunks_exact(self.width().max(1))
            .map(|row| gelu(dot(row, first_token_embedding)))
            .collect();
        let activation_count = activations.len().max(1) as f32;
        let mean = activations.iter().sum::<f32>() / activation_count;
        let variance = activations
            .iter()
            .map(|activation| (activation - mean) * (activation - mean))
            .sum::<f32>()
            / activation_count;
        let spread = (variance + LAYER_NORM_EPSILON).sqrt();
        activations
            .iter()
            .zip(&self.norm_gains)
            .zip(&self.norm_shifts)
            .zip(&self.output_weights)
            .map(|(((activation, gain), shift), weight)| {
                ((activation - mean) / spread * gain + shift) * weight
            })
            .sum::<f32>()
            + self.output_bias
    }
}

fn dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter().zip(right).map(|(one, other)| one * other).sum()
}

// The exact error-function GELU, through the Abramowitz and Stegun 7.1.26 approximation of erf.
pub(super) fn gelu(x: f32) -> f32 {
    let scaled = x / std::f32::consts::SQRT_2;
    let magnitude = scaled.abs();
    let reciprocal = 1.0 / (1.0 + 0.327_591_1 * magnitude);
    let polynomial = ((((1.061_405_4 * reciprocal - 1.453_152_1) * reciprocal + 1.421_413_8)
        * reciprocal
        - 0.284_496_72)
        * reciprocal
        + 0.254_829_6)
        * reciprocal;
    let error_function = (1.0 - polynomial * (-magnitude * magnitude).exp()).copysign(scaled);
    0.5 * x * (1.0 + error_function)
}

pub(super) fn tensor_floats(payload: &[u8], name: &str) -> Result<Vec<f32>> {
    let tensors = safetensors::SafeTensors::deserialize(payload)
        .map_err(|error| unusable(&format!("a scoring layer cannot be read: {error}")))?;
    let tensor = tensors
        .tensor(name)
        .map_err(|error| unusable(&format!("a scoring layer lacks {name}: {error}")))?;
    if tensor.dtype() != safetensors::Dtype::F32 {
        return Err(unusable(&format!("{name} is not 32-bit floating point")));
    }
    let (words, rest) = tensor.data().as_chunks::<4>();
    if !rest.is_empty() {
        return Err(unusable(&format!("{name} ends inside a number")));
    }
    Ok(words.iter().copied().map(f32::from_le_bytes).collect())
}
