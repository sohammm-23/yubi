//! The agent. No I/O, no clock, no threads, no randomness.

// The spec fixes `&mut Vec` in the hot-path signatures: the agent reuses one
// scratch buffer, so a slice would hide the allocation contract.
#![allow(clippy::ptr_arg)]

pub mod agent;
pub mod checker;
pub mod config;
pub mod domain;
pub mod learner;
pub mod oms;
pub mod policy;
pub mod risk;
pub mod signals;

pub use agent::Agent;
pub use config::{AgentConfig, LearnerConfig, RiskConfig, SignalConfig};
pub use domain::{
    Approved, BookView, Cash, Command, Event, Level, Nanos, OrderId, Position, Px, Qty, QuoteSide,
    Quotes, RejectReason, Side, TapeTrade, TargetTicks,
};
pub use learner::{Learner, ShadowBook};
pub use oms::{Exposure, Oms, Order, OrderState, OwnFill, Terminal, Violation};
pub use policy::{DefensiveParams, GlftParams, Policy};
pub use risk::{GateState, RiskContext, RiskGate};
pub use signals::{Markout, SignalState, Signals};
