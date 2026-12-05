// TODO(skeleton): bodies are filled in by the risk worker.
#![allow(dead_code, unused_variables)]

//! The risk gate. The only place an [`Approved`] command is constructed.

use std::collections::VecDeque;

use crate::config::RiskConfig;
use crate::domain::{Approved, Command, Nanos, Px};
use crate::oms::Exposure;

/// Whether the gate is accepting places.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GateState {
    #[default]
    Active,
    Killed,
}

/// Everything the gate needs for one decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RiskContext {
    pub now: Nanos,
    pub exposure: Exposure,
    pub fair: f64,
    pub sigma: f64,
    pub best_bid: Option<Px>,
    pub best_ask: Option<Px>,
    pub own_bid: Option<Px>,
    pub own_ask: Option<Px>,
    pub last_book_at: Option<Nanos>,
    pub equity: i64,
    pub has_violation: bool,
}

/// Filters commands, never adds or grows one.
#[derive(Debug, Clone)]
pub struct RiskGate {
    cfg: RiskConfig,
    state: GateState,
    message_times: VecDeque<Nanos>,
}

impl RiskGate {
    pub fn new(cfg: &RiskConfig) -> Self {
        todo!()
    }

    /// Check commands in order against a running copy of exposure.
    pub fn check(&mut self, cmds: &[Command], ctx: &RiskContext, out: &mut Vec<Approved>) {
        todo!()
    }

    pub fn state(&self) -> GateState {
        self.state
    }

    pub fn is_stale(&self, ctx: &RiskContext) -> bool {
        todo!()
    }
}
