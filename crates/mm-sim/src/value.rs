//! Hidden true-value path.

use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::dist::{bernoulli, standard_normal};

/// Parameters of the true value process.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueParams {
    pub start: i64,
    pub sigma: f64,
    pub jump_prob: f64,
    pub jump_size: i64,
    pub steps: u32,
}

/// A pre-generated true value path, one value per step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValuePath {
    pub values: Vec<f64>,
}

impl ValuePath {
    /// Generate a Gaussian random walk with occasional jumps.
    pub fn generate(p: &ValueParams, rng: &mut ChaCha8Rng) -> Self {
        let mut values = Vec::with_capacity(p.steps as usize + 1);
        let mut value = p.start as f64;
        values.push(value);
        for _ in 0..p.steps {
            value += p.sigma * standard_normal(rng);
            if bernoulli(rng, p.jump_prob) {
                let sign = if bernoulli(rng, 0.5) { 1 } else { -1 };
                value += sign as f64 * p.jump_size as f64;
            }
            values.push(value);
        }
        ValuePath { values }
    }

    /// True value at `step`, clamped to the last generated value.
    pub fn at(&self, step: u32) -> f64 {
        let last = self.values.len().saturating_sub(1);
        let idx = (step as usize).min(last);
        self.values.get(idx).copied().unwrap_or(0.0)
    }
}

/// A read-only oracle over a value path. Only adversaries receive one.
#[derive(Debug, Clone, Copy)]
pub struct Oracle<'a>(pub(crate) &'a ValuePath);

impl<'a> Oracle<'a> {
    /// Build an oracle. Restricted to the simulator so makers never get one.
    #[allow(dead_code)] // The adversary implementations are the first callers.
    pub(crate) fn new(path: &'a ValuePath) -> Self {
        Oracle(path)
    }

    /// True value at `step`.
    pub fn value(&self, step: u32) -> f64 {
        self.0.at(step)
    }

    /// True value `horizon` steps ahead.
    pub fn ahead(&self, step: u32, horizon: u32) -> f64 {
        self.0.at(step.saturating_add(horizon))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    fn params() -> ValueParams {
        ValueParams {
            start: 10_000,
            sigma: 0.5,
            jump_prob: 0.01,
            jump_size: 4,
            steps: 500,
        }
    }

    fn bits(path: &ValuePath) -> Vec<u64> {
        path.values.iter().map(|v| v.to_bits()).collect()
    }

    #[test]
    fn deterministic_for_same_seed() {
        let mut a = ChaCha8Rng::seed_from_u64(11);
        let mut b = ChaCha8Rng::seed_from_u64(11);
        let pa = ValuePath::generate(&params(), &mut a);
        let pb = ValuePath::generate(&params(), &mut b);
        assert_eq!(bits(&pa), bits(&pb));

        let mut c = ChaCha8Rng::seed_from_u64(12);
        let pc = ValuePath::generate(&params(), &mut c);
        assert_ne!(bits(&pa), bits(&pc));
    }

    #[test]
    fn length_is_steps_plus_one() {
        let mut rng = ChaCha8Rng::seed_from_u64(13);
        let p = params();
        let path = ValuePath::generate(&p, &mut rng);
        assert_eq!(path.values.len(), p.steps as usize + 1);
        assert!(close(path.values[0], p.start as f64));
    }

    #[test]
    fn at_clamps_to_the_last_value() {
        let mut rng = ChaCha8Rng::seed_from_u64(14);
        let p = params();
        let path = ValuePath::generate(&p, &mut rng);
        let last = *path.values.last().expect("path has values");
        assert!(close(path.at(p.steps), last));
        assert!(close(path.at(p.steps + 1_000), last));
        assert!(close(path.at(0), path.values[0]));
    }

    #[test]
    fn jumps_appear_at_roughly_jump_prob() {
        let p = ValueParams {
            start: 0,
            sigma: 0.0,
            jump_prob: 0.3,
            jump_size: 1,
            steps: 20_000,
        };
        let mut rng = ChaCha8Rng::seed_from_u64(15);
        let path = ValuePath::generate(&p, &mut rng);
        let moves = path
            .values
            .windows(2)
            .filter(|w| (w[1] - w[0]).abs() > 0.5)
            .count();
        let observed = moves as f64 / f64::from(p.steps);
        assert!(
            (observed - p.jump_prob).abs() < 0.02,
            "observed jump rate {observed}"
        );
    }

    #[test]
    fn zero_sigma_and_jump_is_constant() {
        let p = ValueParams {
            start: 42,
            sigma: 0.0,
            jump_prob: 0.0,
            jump_size: 4,
            steps: 1_000,
        };
        let mut rng = ChaCha8Rng::seed_from_u64(16);
        let path = ValuePath::generate(&p, &mut rng);
        for value in &path.values {
            assert!(close(*value, 42.0));
        }
    }

    #[test]
    fn oracle_reads_the_path() {
        let mut rng = ChaCha8Rng::seed_from_u64(17);
        let p = params();
        let path = ValuePath::generate(&p, &mut rng);
        let oracle = Oracle::new(&path);
        assert!(close(oracle.value(3), path.values[3]));
        assert!(close(oracle.ahead(3, 5), path.values[8]));
        let last = *path.values.last().expect("path has values");
        assert!(close(oracle.ahead(p.steps, 100), last));
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }
}
