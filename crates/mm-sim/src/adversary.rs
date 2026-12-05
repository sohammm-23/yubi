// TODO(skeleton): bodies are filled in by the simulator adversary worker.
#![allow(dead_code, unused_variables)]

//! Adversarial flow generators. Only adversaries receive an oracle.

use mm_core::domain::{BookView, Px, Qty, Side};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::book::Tif;
use crate::value::Oracle;

/// An action chosen by an adversary for this step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvAction {
    Submit {
        side: Side,
        px: Px,
        qty: Qty,
        tif: Tif,
        post_only: bool,
    },
    CancelAll,
}

/// Rests a ladder around the true value with a lag and a wide spread.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundParams {
    pub levels: u32,
    pub size: u32,
    pub spread_ticks: i64,
    pub lag_steps: u32,
    pub refresh_steps: u32,
}

/// Poisson arrivals taking at the value plus an exponential distance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoiseParams {
    pub rate: f64,
    pub size: u32,
    pub distance_ticks: f64,
}

/// Sees the value `horizon` steps ahead and takes when the future value is
/// beyond our quote.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InformedParams {
    pub rate: f64,
    pub horizon: u32,
    pub size: u32,
    pub min_edge_ticks: i64,
}

/// Takes any quote whose price the true value has already moved through.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatencyArbParams {
    pub latency_us: u32,
    pub size: u32,
}

/// Takes several levels at once.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweeperParams {
    pub rate: f64,
    pub size: u32,
    pub levels: u32,
}

/// Rests large size near the touch to move the microprice, then cancels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpooferParams {
    pub rate: f64,
    pub size: u32,
    pub distance_ticks: i64,
    pub cancel_after_steps: u32,
}

/// Pushes one way for `push_len` steps to bend the flow signal, then trades
/// the other way.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowManipulatorParams {
    pub rate: f64,
    pub size: u32,
    pub push_len: u32,
    pub push_ticks: i64,
}

/// One configured adversary.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Adversary {
    Background(BackgroundParams),
    Noise(NoiseParams),
    Informed(InformedParams),
    LatencyArb(LatencyArbParams),
    Sweeper(SweeperParams),
    Spoofer(SpooferParams),
    FlowManipulator(FlowManipulatorParams),
}

impl Adversary {
    /// Choose this step's actions.
    pub fn act(
        &mut self,
        step: u32,
        oracle: &Oracle,
        book: &BookView,
        rng: &mut ChaCha8Rng,
        out: &mut Vec<AdvAction>,
    ) {
        todo!()
    }
}
