//! Runs scenarios, in parallel but collected in input order.
//!
//! Determinism (spec section 4, rule 6): each `(scenario, seed)` job runs on one
//! thread from start to finish, `rayon`'s indexed `par_iter().map().collect()`
//! returns results in input order, and every reduction over the results is
//! done sequentially by the caller. No float is ever summed in parallel.

use mm_sim::market::{RunLog, run};
use rayon::prelude::*;

use crate::config::Config;
use crate::theta::Scenario;

/// One scenario run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub scenario: String,
    pub seed: u64,
    /// Our maker's (maker 0) integer PnL in ticks x lots.
    pub pnl: i64,
    pub log: RunLog,
}

/// Run one scenario.
pub fn run_one(cfg: &Config, sc: &Scenario, seed: u64) -> RunResult {
    let spec = sc.to_market(seed, cfg);
    let log = run(&spec);
    let pnl = log.outcomes.first().map_or(0, |o| o.pnl);
    RunResult {
        scenario: sc.name.clone(),
        seed,
        pnl,
        log,
    }
}

/// Run every `(scenario, seed)` job, results in input order.
pub fn run_all(cfg: &Config, jobs: &[(Scenario, u64)]) -> Vec<RunResult> {
    jobs.par_iter()
        .map(|(sc, seed)| run_one(cfg, sc, *seed))
        .collect()
}

/// Only our maker's PnL from each job, in input order. Cheaper than `run_all`
/// when the logs are not needed (the red team calls this in its inner loop).
pub fn pnl_all(cfg: &Config, jobs: &[(Scenario, u64)]) -> Vec<i64> {
    jobs.par_iter()
        .map(|(sc, seed)| run_one(cfg, sc, *seed).pnl)
        .collect()
}
