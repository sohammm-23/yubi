// TODO(skeleton): `run` is filled in by the simulator market worker.
#![allow(dead_code, unused_variables)]

//! Deterministic event loop and run log.

use mm_core::config::AgentConfig;
use mm_core::domain::{Nanos, Px, Side};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::adversary::Adversary;
use crate::value::ValueParams;

/// Everything needed to reproduce one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketSpec {
    pub seed: u64,
    pub steps: u32,
    pub step_ns: u64,
    pub value: ValueParams,
    pub informed_schedule: Vec<(u32, f64)>,
    pub maker_fee_ticks: i64,
    pub taker_fee_ticks: i64,
    pub our_latency_ns: u64,
    pub rival_latency_ns: u64,
    pub adversaries: Vec<Adversary>,
    /// Index 0 is ours.
    pub makers: Vec<AgentConfig>,
}

/// One maker's final result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MakerOutcome {
    pub cash: i64,
    pub position: i64,
    pub final_mark: i64,
    pub fills: u32,
    pub fees: i64,
    pub violations: u32,
    pub pnl: i64,
}

/// One fill, for attribution and reporting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FillRecord {
    pub maker: u32,
    pub at: Nanos,
    pub side: Side,
    pub px: Px,
    pub qty: u32,
    pub fee: i64,
    pub fair_at_fill: f64,
    pub fair_after5: f64,
}

/// The output of one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunLog {
    pub outcomes: Vec<MakerOutcome>,
    pub fills: Vec<FillRecord>,
    /// Maker 0 mark-to-market equity per step.
    pub equity: Vec<i64>,
    pub events_processed: u64,
}

/// A per-participant RNG stream, independent of every other participant.
pub fn participant_rng(seed: u64, participant: u32) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(seed ^ u64::from(participant).wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

/// Run one market to completion.
pub fn run(spec: &MarketSpec) -> RunLog {
    todo!()
}
