// TODO(skeleton): bodies are filled in by the reports worker.
#![allow(dead_code, unused_variables)]

//! Statistical reports and attribution.

use mm_sim::market::RunLog;
use serde::{Deserialize, Serialize};

/// Mean and 95% bootstrap confidence interval.
pub fn bootstrap_ci(xs: &[i64], resamples: u32, seed: u64) -> (f64, f64, f64) {
    todo!()
}

/// Mean over standard deviation of per-run PnL.
pub fn sharpe(xs: &[i64]) -> f64 {
    todo!()
}

/// Largest peak-to-trough fall in an equity curve.
pub fn max_drawdown(equity: &[i64]) -> i64 {
    todo!()
}

/// Signed PnL decomposition over a run's fills.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Attribution {
    pub spread: f64,
    pub adverse: f64,
    pub fees: i64,
    pub inventory_residual: f64,
    pub total: i64,
}

/// Attribute one maker's fills.
pub fn attribute(log: &RunLog, maker: u32) -> Attribution {
    todo!()
}

/// Latency percentiles in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub p50_ns: u64,
    pub p99_ns: u64,
    pub p999_ns: u64,
    pub count: u64,
}
