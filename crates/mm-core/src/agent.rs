// TODO(skeleton): bodies are filled in by the agent worker.
#![allow(dead_code, unused_variables)]

//! The agent entry point.

use crate::config::AgentConfig;
use crate::domain::{Approved, Command, Event};
use crate::learner::Learner;
use crate::oms::Oms;
use crate::risk::{GateState, RiskGate};
use crate::signals::SignalState;

/// FNV-1a, used only for deterministic state fingerprints. Never used to
/// produce output; `std::collections::hash_map::RandomState` is deliberately
/// avoided because its seed differs between runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1a {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub(crate) fn write_u64(&mut self, value: u64) {
        self.write(&value.to_le_bytes());
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

/// The complete agent.
#[derive(Debug, Clone)]
pub struct Agent {
    cfg: AgentConfig,
    oms: Oms,
    signals: SignalState,
    learner: Learner,
    risk: RiskGate,
    scratch: Vec<Command>,
}

impl Agent {
    pub fn new(cfg: AgentConfig) -> Self {
        todo!()
    }

    /// The only entry point. Appends approved commands to `out`.
    pub fn on_event(&mut self, e: &Event, out: &mut Vec<Approved>) {
        todo!()
    }

    pub fn oms(&self) -> &Oms {
        &self.oms
    }

    pub fn signals(&self) -> &SignalState {
        &self.signals
    }

    pub fn learner(&self) -> &Learner {
        &self.learner
    }

    pub fn risk(&self) -> &RiskGate {
        &self.risk
    }

    /// Deterministic fingerprint of OMS and gate state, for the interleaving
    /// checker.
    pub fn fingerprint(&self) -> u64 {
        todo!()
    }

    pub fn gate_state(&self) -> GateState {
        self.risk.state()
    }
}
