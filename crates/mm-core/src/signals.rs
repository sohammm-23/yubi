// TODO(skeleton): bodies are filled in by the signals worker.
#![allow(dead_code, unused_variables)]

//! Signal estimators. Every update is O(1).

use serde::{Deserialize, Serialize};

use crate::config::SignalConfig;
use crate::domain::{BookView, Px, Qty, Side, TapeTrade};

/// The snapshot the policies see at each decision.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Signals {
    pub fair: f64,
    pub microprice: f64,
    pub sigma: f64,
    pub flow: f64,
    pub flow_impact: f64,
    pub a: f64,
    pub k: f64,
    pub adverse_bid: f64,
    pub adverse_ask: f64,
    pub jump_guard: bool,
    pub best_bid: Option<Px>,
    pub best_ask: Option<Px>,
}

/// A realised markout observation for one own fill.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Markout {
    pub side: Side,
    pub px: Px,
    pub fair_at_fill: f64,
    pub h1: f64,
    pub h5: f64,
    pub h20: f64,
}

#[derive(Debug, Clone, Copy)]
struct PendingMarkout {
    side: Side,
    px: Px,
    fair_at_fill: f64,
    filled_at_event: u32,
    h1: Option<f64>,
    h5: Option<f64>,
}

/// Incremental market-state estimates.
#[derive(Debug, Clone)]
pub struct SignalState {
    cfg: SignalConfig,
    last_bid: Option<Px>,
    last_ask: Option<Px>,
    microprice: f64,
    previous_microprice: f64,
    fair: f64,
    sigma2: f64,
    sigma: f64,
    flow: f64,
    flow_impact: f64,
    a: f64,
    k: f64,
    adverse_bid: f64,
    adverse_ask: f64,
    jump_guard_until: u32,
    event_index: u32,
    quoting_bid_delta: Option<f64>,
    quoting_ask_delta: Option<f64>,
    pending_markouts: Vec<PendingMarkout>,
    markouts: Vec<Markout>,
}

impl SignalState {
    /// Create an estimator with the supplied configuration.
    pub fn new(cfg: &SignalConfig) -> Self {
        todo!()
    }

    /// Process a new top-of-book view.
    pub fn on_book(&mut self, view: &BookView) {
        todo!()
    }

    /// Process a public tape print.
    pub fn on_trade(&mut self, t: &TapeTrade) {
        todo!()
    }

    /// Record one of our own fills.
    pub fn on_own_fill(&mut self, side: Side, px: Px, qty: Qty) {
        todo!()
    }

    /// Record the distances at which we were quoting since the last call.
    pub fn on_quoting(&mut self, bid_delta: Option<f64>, ask_delta: Option<f64>) {
        todo!()
    }

    /// A snapshot, or `None` while the estimators are warming up.
    pub fn snapshot(&self) -> Option<Signals> {
        todo!()
    }

    /// Drain completed markouts into `out`.
    pub fn take_markouts(&mut self, out: &mut Vec<Markout>) {
        todo!()
    }
}
