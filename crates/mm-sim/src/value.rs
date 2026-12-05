// TODO(skeleton): bodies are filled in by the simulator value-path worker.
#![allow(dead_code, unused_variables)]

//! Hidden true-value path.

use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

/// Parameters of the true value process.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueParams {
    pub start: i64,
    pub sigma: f64,
    pub jump_prob: f64,
    pub jump_size: i64,
    pub steps: u32,
}

/// A pre-generated true value path, one value per step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValuePath {
    pub values: Vec<f64>,
}

impl ValuePath {
    /// Generate a Gaussian random walk with occasional jumps.
    pub fn generate(p: &ValueParams, rng: &mut ChaCha8Rng) -> Self {
        todo!()
    }

    /// True value at `step`.
    pub fn at(&self, step: u32) -> f64 {
        todo!()
    }
}

/// A read-only oracle over a value path. Only adversaries receive one.
#[derive(Debug, Clone, Copy)]
pub struct Oracle<'a>(pub(crate) &'a ValuePath);

impl<'a> Oracle<'a> {
    /// True value at `step`.
    pub fn value(&self, step: u32) -> f64 {
        todo!()
    }

    /// True value `horizon` steps ahead.
    pub fn ahead(&self, step: u32, horizon: u32) -> f64 {
        todo!()
    }
}
