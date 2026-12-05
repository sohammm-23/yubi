//! Small distribution helpers on top of `rand` and `rand_chacha`.
//!
//! `rand_distr` is not a dependency, so the few distributions the simulator
//! needs live here. Every sampler is a pure function of the RNG stream: the
//! same seed always produces the same sequence, with no hidden caching state.

use rand::RngExt;
use rand_chacha::ChaCha8Rng;

/// A uniform draw in `[0, 1)`.
pub fn uniform01(rng: &mut ChaCha8Rng) -> f64 {
    rng.random::<f64>()
}

/// A standard normal draw via the Box–Muller transform.
///
/// The `ln` guard skips the measure-zero `u1 = 0` case, which would otherwise
/// produce an infinity. No state is cached, so every call consumes exactly the
/// same number of RNG draws.
pub fn standard_normal(rng: &mut ChaCha8Rng) -> f64 {
    let mut u1 = uniform01(rng);
    while u1 <= 0.0 {
        u1 = uniform01(rng);
    }
    let u2 = uniform01(rng);
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

/// An exponential draw with the given mean (inverse of the rate).
pub fn exponential(rng: &mut ChaCha8Rng, mean: f64) -> f64 {
    let u = uniform01(rng);
    -mean * (1.0 - u).ln()
}

/// A Bernoulli draw: `true` with probability `p`.
pub fn bernoulli(rng: &mut ChaCha8Rng, p: f64) -> bool {
    uniform01(rng) < p
}

/// A Poisson draw by Knuth's method. Intended for the small `lambda <= 5`
/// rates the noise process uses.
pub fn poisson(rng: &mut ChaCha8Rng, lambda: f64) -> u32 {
    if lambda <= 0.0 {
        return 0;
    }
    let limit = (-lambda).exp();
    let mut k = 0_u32;
    let mut product = 1.0_f64;
    loop {
        product *= uniform01(rng);
        if product <= limit {
            return k;
        }
        k = k.saturating_add(1);
    }
}

/// A uniform draw in `[lo, hi)`.
pub fn uniform_range(rng: &mut ChaCha8Rng, lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * uniform01(rng)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    const N: usize = 20_000;

    fn mean(xs: &[f64]) -> f64 {
        xs.iter().sum::<f64>() / xs.len() as f64
    }

    fn variance(xs: &[f64]) -> f64 {
        let m = mean(xs);
        xs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (xs.len() as f64 - 1.0)
    }

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() < tol
    }

    fn bits(xs: &[f64]) -> Vec<u64> {
        xs.iter().map(|x| x.to_bits()).collect()
    }

    #[test]
    fn uniform01_stats_and_bounds() {
        let mut rng = ChaCha8Rng::seed_from_u64(1);
        let xs: Vec<f64> = (0..N).map(|_| uniform01(&mut rng)).collect();
        for x in &xs {
            assert!(*x >= 0.0);
            assert!(*x < 1.0);
        }
        assert!(close(mean(&xs), 0.5, 0.01));
        assert!(close(variance(&xs), 1.0 / 12.0, 0.01));
    }

    #[test]
    fn standard_normal_stats() {
        let mut rng = ChaCha8Rng::seed_from_u64(2);
        let xs: Vec<f64> = (0..N).map(|_| standard_normal(&mut rng)).collect();
        assert!(close(mean(&xs), 0.0, 0.05));
        assert!(close(variance(&xs), 1.0, 0.05));
    }

    #[test]
    fn exponential_stats() {
        let mut rng = ChaCha8Rng::seed_from_u64(3);
        let mean_param = 2.0;
        let xs: Vec<f64> = (0..N).map(|_| exponential(&mut rng, mean_param)).collect();
        for x in &xs {
            assert!(*x >= 0.0);
        }
        assert!(close(mean(&xs), mean_param, 0.1));
        assert!(close(variance(&xs), mean_param * mean_param, 0.3));
    }

    #[test]
    fn bernoulli_stats() {
        let mut rng = ChaCha8Rng::seed_from_u64(4);
        let p = 0.3;
        let hits = (0..N).filter(|_| bernoulli(&mut rng, p)).count();
        let observed = hits as f64 / N as f64;
        assert!(close(observed, p, 0.02), "observed {observed}");
        // The extremes are exact, not just statistically close.
        let mut rng = ChaCha8Rng::seed_from_u64(5);
        assert!(!bernoulli(&mut rng, 0.0));
        assert!(bernoulli(&mut rng, 1.0));
    }

    #[test]
    fn poisson_stats() {
        let mut rng = ChaCha8Rng::seed_from_u64(6);
        let lambda = 3.0;
        let xs: Vec<f64> = (0..N)
            .map(|_| f64::from(poisson(&mut rng, lambda)))
            .collect();
        assert!(close(mean(&xs), lambda, 0.1));
        assert!(close(variance(&xs), lambda, 0.4));
        let mut rng = ChaCha8Rng::seed_from_u64(7);
        assert_eq!(poisson(&mut rng, 0.0), 0);
    }

    #[test]
    fn uniform_range_stats_and_bounds() {
        let mut rng = ChaCha8Rng::seed_from_u64(8);
        let (lo, hi) = (-3.0, 7.0);
        let xs: Vec<f64> = (0..N).map(|_| uniform_range(&mut rng, lo, hi)).collect();
        for x in &xs {
            assert!(*x >= lo);
            assert!(*x < hi);
        }
        assert!(close(mean(&xs), (lo + hi) / 2.0, 0.1));
        assert!(close(variance(&xs), (hi - lo) * (hi - lo) / 12.0, 0.3));
    }

    #[test]
    fn same_seed_same_sequence() {
        fn seq(seed: u64) -> Vec<f64> {
            let mut rng = ChaCha8Rng::seed_from_u64(seed);
            (0..64)
                .map(|_| standard_normal(&mut rng) + exponential(&mut rng, 1.0))
                .collect()
        }
        assert_eq!(bits(&seq(7)), bits(&seq(7)));
        assert_ne!(bits(&seq(7)), bits(&seq(8)));
    }
}
