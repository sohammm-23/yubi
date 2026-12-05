//! Typed configuration. All structs reject unknown fields so typos surface
//! instead of silently taking a default.

use serde::{Deserialize, Serialize};

use crate::policy::Policy;

/// The complete agent configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    pub signals: SignalConfig,
    pub learner: LearnerConfig,
    pub risk: RiskConfig,
}

/// Signal estimator knobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalConfig {
    /// Each top-of-book quantity is capped at this many lots.
    pub depth_cap: u32,
    pub vol_halflife_events: f64,
    pub flow_halflife_events: f64,
    pub impact_horizon_events: u32,
    pub impact_halflife_events: f64,
    pub flow_impact_max: f64,
    pub intensity_refit_events: u32,
    pub intensity_min_fills: u32,
    pub default_a: f64,
    pub default_k: f64,
    pub markout_halflife_events: f64,
    pub jump_sigmas: f64,
    pub jump_cooldown_events: u32,
    pub warmup_events: u32,
    pub min_sigma: f64,
}

/// Learner knobs and the policy portfolio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LearnerConfig {
    pub eta: f64,
    pub forget: f64,
    pub scale_halflife: f64,
    /// When false, experts are scored on our own fills instead of the tape.
    pub use_tape: bool,
    pub portfolio: Vec<Policy>,
}

/// Risk gate knobs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskConfig {
    pub max_position: i64,
    pub max_order_qty: u32,
    pub max_open_orders: u32,
    pub price_band_sigmas: f64,
    pub min_band_ticks: i64,
    pub max_msgs_per_sec: u32,
    pub stale_after_ns: u64,
    pub max_drawdown: i64,
}
