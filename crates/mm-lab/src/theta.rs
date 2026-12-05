//! Scenario parameter vectors (theta).

use std::collections::BTreeMap;

use mm_core::policy::{GlftParams, Policy};
use mm_sim::market::MarketSpec;
use mm_sim::value::ValueParams;
use mm_sim::{
    Adversary, FlowManipulatorParams, InformedParams, LatencyArbParams, SpooferParams,
    SweeperParams,
};
use serde::{Deserialize, Serialize};

use crate::config::{Config, MarketConfig};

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

impl Theta {
    /// The theta value for `key`, or the matching `MarketConfig` default.
    pub fn get(&self, key: ThetaKey, cfg: &MarketConfig) -> f64 {
        self.0
            .get(&key)
            .copied()
            .unwrap_or_else(|| default_for(key, cfg))
    }

    /// Clamp every present key into its inclusive bounds.
    pub fn clamp(&mut self) {
        for (key, value) in &mut self.0 {
            let (lo, hi) = key.bounds();
            *value = value.max(lo).min(hi);
        }
    }

    /// A theta with every key set to its config default.
    pub fn full(cfg: &MarketConfig) -> Theta {
        let mut map = BTreeMap::new();
        for key in ThetaKey::ALL {
            map.insert(key, default_for(key, cfg));
        }
        Theta(map)
    }
}

/// The `MarketConfig` value that a key falls back to.
fn default_for(key: ThetaKey, cfg: &MarketConfig) -> f64 {
    let market = cfg;
    match key {
        ThetaKey::InformedRate => market.informed_rate,
        ThetaKey::InformedHorizon => f64::from(market.informed_horizon),
        ThetaKey::JumpProb => market.jump_prob,
        ThetaKey::JumpSize => market.jump_size as f64,
        ThetaKey::NoiseRate => market.noise.rate,
        ThetaKey::SpoofRate => market.spoof_rate,
        ThetaKey::ManipulatorRate => market.manipulator_rate,
        ThetaKey::RivalMakers => f64::from(market.rival_makers),
        ThetaKey::ArbLatencyUs => f64::from(market.arb_latency_us),
    }
}

fn rounded_u32(x: f64) -> u32 {
    x.round().max(0.0) as u32
}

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
        let market = &cfg.market;
        let jump_size = (self.theta.get(ThetaKey::JumpSize, market).round() as i64).max(1);

        let mut adversaries = Vec::new();
        adversaries.push(Adversary::Background(market.background));

        let mut noise = market.noise;
        noise.rate = self.theta.get(ThetaKey::NoiseRate, market);
        adversaries.push(Adversary::Noise(noise));

        adversaries.push(Adversary::Informed(InformedParams {
            rate: self.theta.get(ThetaKey::InformedRate, market),
            horizon: rounded_u32(self.theta.get(ThetaKey::InformedHorizon, market)),
            size: market.informed_size,
            min_edge_ticks: market.informed_min_edge_ticks,
        }));

        adversaries.push(Adversary::LatencyArb(LatencyArbParams {
            latency_us: rounded_u32(self.theta.get(ThetaKey::ArbLatencyUs, market)),
            size: market.arb_size,
        }));

        adversaries.push(Adversary::Sweeper(SweeperParams {
            rate: market.sweeper_rate,
            size: market.sweeper_size,
            levels: market.sweeper_levels,
        }));

        let spoof_rate = self.theta.get(ThetaKey::SpoofRate, market);
        if spoof_rate > 0.0 {
            adversaries.push(Adversary::Spoofer(SpooferParams {
                rate: spoof_rate,
                size: market.spoof_size,
                distance_ticks: market.spoof_distance_ticks,
                cancel_after_steps: market.spoof_cancel_after_steps,
            }));
        }

        let manipulator_rate = self.theta.get(ThetaKey::ManipulatorRate, market);
        if manipulator_rate > 0.0 {
            adversaries.push(Adversary::FlowManipulator(FlowManipulatorParams {
                rate: manipulator_rate,
                size: market.manipulator_size,
                push_len: market.manipulator_push_len,
                push_ticks: market.manipulator_push_ticks,
            }));
        }

        let rivals = rounded_u32(self.theta.get(ThetaKey::RivalMakers, market));
        let base_glft = cfg
            .agent
            .learner
            .portfolio
            .iter()
            .find_map(|policy| match policy {
                Policy::Glft(params) => Some(*params),
                Policy::Defensive(_) => None,
            })
            .expect("agent portfolio must contain a GLFT policy");
        let mut rival = cfg.agent.clone();
        rival.learner.portfolio = vec![Policy::Glft(GlftParams {
            spread_mult: market.rival_spread_mult,
            ..base_glft
        })];
        let mut makers = Vec::with_capacity(1 + rivals as usize);
        makers.push(cfg.agent.clone());
        for _ in 0..rivals {
            makers.push(rival.clone());
        }

        MarketSpec {
            seed,
            steps: market.steps,
            step_ns: market.step_ns,
            value: ValueParams {
                start: market.start_value,
                sigma: market.sigma,
                jump_prob: self.theta.get(ThetaKey::JumpProb, market),
                jump_size,
                steps: market.steps,
            },
            informed_schedule: self.regime.clone().unwrap_or_default(),
            maker_fee_ticks: market.maker_fee_ticks,
            taker_fee_ticks: market.taker_fee_ticks,
            our_latency_ns: market.our_latency_ns,
            rival_latency_ns: market.rival_latency_ns,
            adversaries,
            makers,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load;
    use mm_sim::market::MarketSpec;
    use std::path::Path;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    fn default_config() -> Config {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/default.toml");
        load(&path, &[]).expect("default config loads")
    }

    fn scenario(theta: Theta) -> Scenario {
        Scenario {
            name: "test".to_string(),
            theta,
            regime: None,
        }
    }

    fn theta_with(pairs: &[(ThetaKey, f64)]) -> Theta {
        Theta(pairs.iter().copied().collect())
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

    #[test]
    fn every_key_has_a_default_mapping() {
        let cfg = default_config();
        let full = Theta::full(&cfg.market);
        assert_eq!(full.0.len(), ThetaKey::ALL.len());
        for key in ThetaKey::ALL {
            let expected = default_for(key, &cfg.market);
            assert!(
                close(full.get(key, &cfg.market), expected),
                "{key:?} full value"
            );
            assert_eq!(full.0.get(&key).copied(), Some(expected));
            // An empty theta always falls back to the same default.
            let empty = Theta::default();
            assert!(
                close(empty.get(key, &cfg.market), expected),
                "{key:?} default"
            );
        }
    }

    #[test]
    fn to_market_is_deterministic() {
        let cfg = default_config();
        let sc = scenario(theta_with(&[
            (ThetaKey::InformedRate, 0.2),
            (ThetaKey::RivalMakers, 2.0),
        ]));
        let a: MarketSpec = sc.to_market(99, &cfg);
        let b: MarketSpec = sc.to_market(99, &cfg);
        assert_eq!(a, b);
    }

    #[test]
    fn empty_theta_uses_market_defaults() {
        let cfg = default_config();
        let spec = scenario(Theta::default()).to_market(7, &cfg);
        assert_eq!(spec.seed, 7);
        assert_eq!(spec.steps, cfg.market.steps);
        assert_eq!(spec.step_ns, cfg.market.step_ns);
        assert_eq!(spec.value.start, cfg.market.start_value);
        assert!(close(spec.value.sigma, cfg.market.sigma));
        assert!(close(spec.value.jump_prob, cfg.market.jump_prob));
        assert_eq!(spec.value.jump_size, cfg.market.jump_size);
        assert!(close(spec.value.jump_prob, cfg.market.jump_prob));
        let noise = spec
            .adversaries
            .iter()
            .find_map(|a| match a {
                Adversary::Noise(params) => Some(*params),
                _ => None,
            })
            .expect("noise adversary is always present");
        assert!(close(noise.rate, cfg.market.noise.rate));
        let informed = spec
            .adversaries
            .iter()
            .find_map(|a| match a {
                Adversary::Informed(params) => Some(*params),
                _ => None,
            })
            .expect("informed adversary is always present");
        assert!(close(informed.rate, cfg.market.informed_rate));
        assert_eq!(informed.horizon, cfg.market.informed_horizon);
        assert_eq!(informed.size, cfg.market.informed_size);
        assert_eq!(informed.min_edge_ticks, cfg.market.informed_min_edge_ticks);
    }

    #[test]
    fn rival_makers_adds_that_many_makers() {
        let cfg = default_config();
        let spec = scenario(theta_with(&[(ThetaKey::RivalMakers, 2.0)])).to_market(1, &cfg);
        assert_eq!(spec.makers.len(), 3);
        assert_eq!(spec.makers[0], cfg.agent);
        let rival = &spec.makers[1];
        assert_eq!(rival.learner.portfolio.len(), 1);
        match rival.learner.portfolio[0] {
            Policy::Glft(params) => {
                assert!(close(params.spread_mult, cfg.market.rival_spread_mult));
            }
            Policy::Defensive(_) => panic!("rival should use a GLFT policy"),
        }
        assert_eq!(spec.makers[1], spec.makers[2]);
    }

    #[test]
    fn zero_spoof_rate_has_no_spoofer() {
        let cfg = default_config();
        let spec = scenario(Theta::default()).to_market(1, &cfg);
        assert!(
            !spec
                .adversaries
                .iter()
                .any(|a| matches!(a, Adversary::Spoofer(_)))
        );
        assert!(
            !spec
                .adversaries
                .iter()
                .any(|a| matches!(a, Adversary::FlowManipulator(_)))
        );

        let with_spoof = scenario(theta_with(&[(ThetaKey::SpoofRate, 0.15)])).to_market(1, &cfg);
        assert!(
            with_spoof
                .adversaries
                .iter()
                .any(|a| matches!(a, Adversary::Spoofer(_)))
        );
    }

    #[test]
    fn clamp_pulls_values_into_bounds() {
        let cfg = default_config();
        let mut theta = theta_with(&[
            (ThetaKey::InformedRate, 2.0),
            (ThetaKey::InformedHorizon, -5.0),
            (ThetaKey::JumpProb, 9.0),
            (ThetaKey::JumpSize, 0.0),
            (ThetaKey::NoiseRate, 100.0),
            (ThetaKey::SpoofRate, -1.0),
            (ThetaKey::ManipulatorRate, 5.0),
            (ThetaKey::RivalMakers, 17.0),
            (ThetaKey::ArbLatencyUs, 0.0),
        ]);
        theta.clamp();
        for (key, value) in &theta.0 {
            let (lo, hi) = key.bounds();
            assert!(*value >= lo, "{key:?} below lower bound");
            assert!(*value <= hi, "{key:?} above upper bound");
        }
        assert!(close(theta.get(ThetaKey::InformedRate, &cfg.market), 0.6));
        assert!(close(
            theta.get(ThetaKey::InformedHorizon, &cfg.market),
            2.0
        ));
        assert!(close(theta.get(ThetaKey::ArbLatencyUs, &cfg.market), 1.0));
    }
}
