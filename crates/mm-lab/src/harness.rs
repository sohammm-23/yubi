// TODO(skeleton): bodies are filled in by the harness worker.
#![allow(dead_code, unused_variables)]

//! Runs scenarios, in parallel but collected in input order.

use mm_sim::market::RunLog;

use crate::config::Config;
use crate::theta::Scenario;

/// One scenario run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub scenario: String,
    pub seed: u64,
    pub pnl: i64,
    pub log: RunLog,
}

/// Run one scenario.
pub fn run_one(cfg: &Config, sc: &Scenario, seed: u64) -> RunResult {
    todo!()
}

/// Run every `(scenario, seed)` job, results in input order.
pub fn run_all(cfg: &Config, jobs: &[(Scenario, u64)]) -> Vec<RunResult> {
    todo!()
}
