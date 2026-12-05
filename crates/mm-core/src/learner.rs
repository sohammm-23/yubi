// TODO(skeleton): bodies are filled in by the learner worker.
#![allow(dead_code, unused_variables)]

//! Hedge learner over a portfolio of quoting policies.

use crate::config::LearnerConfig;
use crate::domain::{Position, Px, Qty, Quotes, Side, TapeTrade};
use crate::policy::Policy;
use crate::signals::Signals;

/// One expert's counterfactual book.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShadowBook {
    pub inventory: i64,
    pub cash_ticks: f64,
    pub last_mark: f64,
}

/// Exponential-weights learner with forgetting.
#[derive(Debug, Clone)]
pub struct Learner {
    cfg: LearnerConfig,
    max_position: i64,
    books: Vec<ShadowBook>,
    last_quotes: Vec<Quotes>,
    losses: Vec<f64>,
    weights: Vec<f64>,
    scale: f64,
    last_fair: f64,
}

impl Learner {
    pub fn new(cfg: &LearnerConfig, max_position: i64) -> Self {
        todo!()
    }

    /// Score every expert against a public tape print.
    pub fn on_trade(&mut self, t: &TapeTrade) {
        todo!()
    }

    /// Score every expert against one of our fills (`use_tape = false` mode).
    pub fn on_own_fill(&mut self, side: Side, px: Px, qty: Qty) {
        todo!()
    }

    /// Update the weights and return the combined float quote targets.
    pub fn decide(&mut self, s: &Signals, position: Position) -> Quotes {
        todo!()
    }

    /// Current expert weights, in portfolio order.
    pub fn weights(&self) -> &[f64] {
        &self.weights
    }

    /// The configured portfolio.
    pub fn policies(&self) -> &[Policy] {
        &self.cfg.portfolio
    }
}
