// TODO(skeleton): `Scenario::to_market` is filled in by the theta/scenario worker.
#![allow(dead_code, unused_variables)]

//! Scenario parameter vectors (theta).

use std::collections::BTreeMap;

use mm_sim::market::MarketSpec;
use serde::{Deserialize, Serialize};

use crate::config::Config;

/// The only list of tunable scenario parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThetaKey {
    InformedRate,
    InformedHorizon,
    JumpProb,
    JumpSize,
    NoiseRate,
    SpoofRate,
    ManipulatorRate,
    RivalMakers,
    ArbLatencyUs,
}

impl ThetaKey {
    pub const ALL: [ThetaKey; 9] = [
        ThetaKey::InformedRate,
        ThetaKey::InformedHorizon,
        ThetaKey::JumpProb,
        ThetaKey::JumpSize,
        ThetaKey::NoiseRate,
        ThetaKey::SpoofRate,
        ThetaKey::ManipulatorRate,
        ThetaKey::RivalMakers,
        ThetaKey::ArbLatencyUs,
    ];

    /// Inclusive bounds used by the red-team search.
    pub fn bounds(self) -> (f64, f64) {
        match self {
            ThetaKey::InformedRate => (0.0, 0.6),
            ThetaKey::InformedHorizon => (2.0, 30.0),
            ThetaKey::JumpProb => (0.0, 0.06),
            ThetaKey::JumpSize => (1.0, 8.0),
            ThetaKey::NoiseRate => (0.1, 1.0),
            ThetaKey::SpoofRate => (0.0, 0.2),
            ThetaKey::ManipulatorRate => (0.0, 0.1),
            ThetaKey::RivalMakers => (0.0, 4.0),
            ThetaKey::ArbLatencyUs => (1.0, 500.0),
        }
    }
}

/// A parameter vector. Missing keys fall back to the config's market defaults.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Theta(pub BTreeMap<ThetaKey, f64>);

/// A named scenario: theta plus an optional regime schedule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    pub theta: Theta,
    pub regime: Option<Vec<(u32, f64)>>,
}

impl Scenario {
    /// Build the simulator spec for this scenario.
    pub fn to_market(&self, seed: u64, cfg: &Config) -> MarketSpec {
        todo!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn bounds_match_the_spec() {
        let expected = [
            (ThetaKey::InformedRate, 0.0, 0.6),
            (ThetaKey::InformedHorizon, 2.0, 30.0),
            (ThetaKey::JumpProb, 0.0, 0.06),
            (ThetaKey::JumpSize, 1.0, 8.0),
            (ThetaKey::NoiseRate, 0.1, 1.0),
            (ThetaKey::SpoofRate, 0.0, 0.2),
            (ThetaKey::ManipulatorRate, 0.0, 0.1),
            (ThetaKey::RivalMakers, 0.0, 4.0),
            (ThetaKey::ArbLatencyUs, 1.0, 500.0),
        ];
        for (key, lo, hi) in expected {
            let (actual_lo, actual_hi) = key.bounds();
            assert!(close(actual_lo, lo), "{key:?} lower bound");
            assert!(close(actual_hi, hi), "{key:?} upper bound");
        }
    }

    #[test]
    fn all_contains_every_key() {
        assert_eq!(ThetaKey::ALL.len(), 9);
        for key in ThetaKey::ALL {
            let (lo, hi) = key.bounds();
            assert!(lo < hi, "{key:?} has an empty range");
        }
    }
}
