// TODO(skeleton): bodies are filled in by the policy/learner worker.
#![allow(unused_variables)]

//! Quoting policies.

use serde::{Deserialize, Serialize};

use crate::domain::{Position, Quotes};
use crate::signals::Signals;

/// A closed set of quoting policies. The learner's portfolio is plain data.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Policy {
    Glft(GlftParams),
    Defensive(DefensiveParams),
}

/// Guéant (2017) closed-form market-making parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlftParams {
    pub gamma: f64,
    pub spread_mult: f64,
    pub flow_weight: f64,
    pub toxicity_weight: f64,
    pub jump_widen_sigmas: f64,
    pub size: u32,
}

/// A fixed-width fallback quote.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefensiveParams {
    pub half_spread_sigmas: f64,
    pub size: u32,
}

/// Guéant's closed-form half-spreads.
///
/// Returns `(delta_bid, delta_ask)` in ticks for inventory `q`.
pub fn glft_deltas(gamma: f64, sigma: f64, a: f64, k: f64, q: f64) -> (f64, f64) {
    todo!()
}

impl Policy {
    /// Quote both sides given the current signals and inventory.
    pub fn quote(&self, s: &Signals, position: Position, max_position: i64) -> Quotes {
        todo!()
    }

    /// The configured size for one side.
    pub fn size(&self) -> u32 {
        todo!()
    }
}
