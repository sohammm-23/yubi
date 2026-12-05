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
    pub quote: QuoteConfig,
}

/// How targets become resting orders. [`QuoteConfig::NEUTRAL`] reproduces the
/// original behaviour (requote on any change, no minimum distance, own orders
/// included in the book the signals see).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuoteConfig {
    /// Keep a resting order whose price is within this many ticks of the new
    /// target instead of cancelling and replacing it (0 = requote on any change).
    pub requote_ticks: i64,
    /// A quote is never placed closer than this many ticks to fair value.
    pub min_quote_ticks: i64,
    /// Remove our own resting size from the book before the signals see it,
    /// so the microprice is not pulled toward our own quotes.
    pub exclude_own_from_book: bool,
}

impl QuoteConfig {
    /// The original behaviour, used by tests that predate these knobs.
    pub const NEUTRAL: QuoteConfig = QuoteConfig {
        requote_ticks: 0,
        min_quote_ticks: 0,
        exclude_own_from_book: false,
    };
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
    /// Upper clamp on sigma, in ticks per event, so a corrupted estimate
    /// cannot blow up quote distances (neutral: a huge value).
    pub max_sigma: f64,
    /// Fair value is clamped to within this many ticks of the observed mid
    /// (neutral: a huge value).
    pub fair_clamp_ticks: f64,
    /// Weight of the +20-event markout in the per-side toxicity EWMA; the
    /// +5-event markout gets `1 - toxicity_long_weight` (neutral: 0.0).
    pub toxicity_long_weight: f64,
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
    /// Absolute cap on |px - fair| in ticks, applied on top of the
    /// sigma-scaled band, so a corrupted sigma cannot open the band
    /// (neutral: a huge value).
    pub max_band_ticks: i64,
}
