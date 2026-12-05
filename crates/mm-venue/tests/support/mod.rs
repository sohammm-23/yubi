//! Shared fixtures for the venue integration tests.
//!
//! Built in code because the venue crate has no `toml` dependency and must not
//! parse `config/default.toml` itself.
#![allow(dead_code)]

use mm_core::config::{AgentConfig, LearnerConfig, RiskConfig, SignalConfig};
use mm_core::policy::{DefensiveParams, Policy};

/// A small, fast agent: no warm-up, one defensive expert, a tight stale bound.
///
/// The wide `min_sigma` keeps the defensive quotes a few ticks away from the
/// mid, so both sides survive the post-only and price-band checks against the
/// test book (999 / 1001).
pub fn config() -> AgentConfig {
    AgentConfig {
        quote: mm_core::config::QuoteConfig::NEUTRAL,
        signals: SignalConfig {
            depth_cap: 10,
            vol_halflife_events: 100.0,
            flow_halflife_events: 50.0,
            impact_horizon_events: 5,
            impact_halflife_events: 500.0,
            flow_impact_max: 2.0,
            intensity_refit_events: 500,
            intensity_min_fills: 20,
            default_a: 1.0,
            default_k: 1.5,
            markout_halflife_events: 100.0,
            jump_sigmas: 5.0,
            jump_cooldown_events: 20,
            warmup_events: 0,
            min_sigma: 2.0,
            max_sigma: 1e9,
            fair_clamp_ticks: 1e9,
            toxicity_long_weight: 0.0,
        },
        learner: LearnerConfig {
            eta: 0.1,
            forget: 0.99,
            scale_halflife: 500.0,
            use_tape: true,
            portfolio: vec![Policy::Defensive(DefensiveParams {
                half_spread_sigmas: 1.5,
                size: 2,
            })],
        },
        risk: RiskConfig {
            max_position: 20,
            max_order_qty: 5,
            max_open_orders: 4,
            price_band_sigmas: 8.0,
            min_band_ticks: 25,
            max_msgs_per_sec: 1000,
            stale_after_ns: 1_000_000,
            max_drawdown: 5000,
            max_band_ticks: i64::MAX / 4,
        },
    }
}

/// A book frame at 999 / 1001 with equal size 5.
pub fn book_json(seq: u64, ts_ns: u64) -> String {
    format!(
        r#"{{"type":"book","seq":{seq},"ts_ns":{ts_ns},"bid_px":999,"bid_qty":5,"ask_px":1001,"ask_qty":5}}"#
    )
}
