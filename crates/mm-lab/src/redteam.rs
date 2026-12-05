//! Worst-case search and replay (spec section 8.4).
//!
//! The search is deterministic: a single [`ChaCha8Rng`] seeded from
//! `redteam.rng_seed` drives every draw, all simulations go through
//! [`pnl_all`] (parallel, input order), and every reduction is sequential.
//! The same config therefore yields a byte-identical [`Finding`].

use std::io;
use std::path::{Path, PathBuf};

use mm_core::policy::{GlftParams, Policy};
use mm_sim::dist::{standard_normal, uniform_range};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::harness::pnl_all;
use crate::theta::{Scenario, Theta, ThetaKey};

/// One red-team result, written to `scenarios/found/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub agent: String,
    pub theta: Theta,
    pub search_mean: f64,
    pub heldout_seeds: Vec<u64>,
    pub heldout_pnl: Vec<i64>,
    pub heldout_mean: f64,
    pub evaluations: u32,
}

/// Error loading a [`Finding`] from disk.
#[derive(Debug, thiserror::Error)]
pub enum FindingError {
    #[error("failed to read finding {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to parse finding {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Check the red-team settings a search relies on.
///
/// The search must never score a held-out seed, otherwise the reported
/// held-out mean would be an in-sample number. Overlapping seed sets are
/// rejected outright.
pub fn validate(cfg: &Config) -> Result<(), String> {
    let redteam = &cfg.redteam;
    if redteam.budget == 0 {
        return Err("redteam.budget must be at least 1".to_string());
    }
    if redteam.search_seeds.is_empty() {
        return Err("redteam.search_seeds must not be empty".to_string());
    }
    if redteam.heldout_seeds.is_empty() {
        return Err("redteam.heldout_seeds must not be empty".to_string());
    }
    for seed in &redteam.search_seeds {
        if redteam.heldout_seeds.contains(seed) {
            return Err(format!(
                "seed {seed} appears in both search_seeds and heldout_seeds"
            ));
        }
    }
    Ok(())
}

/// A scenario named `redteam` carrying `theta` and no regime schedule.
fn redteam_scenario(theta: &Theta) -> Scenario {
    Scenario {
        name: "redteam".to_string(),
        theta: theta.clone(),
        regime: None,
    }
}

/// Arithmetic mean of per-run PnL, reduced sequentially in input order.
fn mean(pnl: &[i64]) -> f64 {
    if pnl.is_empty() {
        return 0.0;
    }
    pnl.iter().map(|&x| x as f64).sum::<f64>() / pnl.len() as f64
}

/// Mean PnL over the search seeds for one theta.
fn search_score(cfg: &Config, theta: &Theta) -> f64 {
    let jobs: Vec<(Scenario, u64)> = cfg
        .redteam
        .search_seeds
        .iter()
        .map(|&seed| (redteam_scenario(theta), seed))
        .collect();
    mean(&pnl_all(cfg, &jobs))
}

/// Draw a theta uniformly within every key's bounds.
fn draw_theta(rng: &mut ChaCha8Rng) -> Theta {
    let mut theta = Theta::default();
    for key in ThetaKey::ALL {
        let (lo, hi) = key.bounds();
        theta.0.insert(key, uniform_range(rng, lo, hi));
    }
    theta
}

/// Perturb every coordinate of `theta` with Gaussian noise and clamp.
///
/// The noise standard deviation is `0.15 * (hi - lo)` per coordinate, so a
/// step is wide enough to move a coordinate meaningfully but rarely jumps
/// from one bound to the other.
fn perturb(rng: &mut ChaCha8Rng, theta: &Theta) -> Theta {
    let mut candidate = theta.clone();
    for key in ThetaKey::ALL {
        let (lo, hi) = key.bounds();
        let current = candidate.0.get(&key).copied().unwrap_or(lo);
        let noise = standard_normal(rng) * 0.15 * (hi - lo);
        candidate.0.insert(key, current + noise);
    }
    candidate.clamp();
    candidate
}

/// Normalise each theta coordinate to the fixed point of a JSON round-trip.
///
/// The pinned `serde_json` (1.0.154) is not correctly rounded on the parse
/// side for every `f64`: a literal can come back one ulp below its value. That
/// would make a written [`Finding`] fail to reload bit-identically and would
/// make replay depend on the on-disk representation. Iterating
/// `parse(serialize(value))` until it stops changing yields a value that
/// survives the trip, so the finding in memory equals the finding on disk.
fn canonicalize(theta: &mut Theta) {
    for value in theta.0.values_mut() {
        for _ in 0..4 {
            let Ok(text) = serde_json::to_string(&*value) else {
                break;
            };
            let Ok(parsed) = serde_json::from_str::<f64>(&text) else {
                break;
            };
            if parsed.to_bits() == value.to_bits() {
                break;
            }
            *value = parsed;
        }
    }
}

/// Search for the worst theta for `agent_name`.
///
/// Phase 1 draws `budget / 2` thetas uniformly and scores them in one batched
/// [`pnl_all`] call. Phase 2 hill-climbs from the lowest-scoring theta for the
/// remaining steps, keeping a candidate only when its search score is
/// strictly lower. The winner is then scored on `heldout_seeds`, which never
/// appear during the search.
///
/// # Panics
///
/// Panics if [`validate`] rejects the config (for example, overlapping search
/// and held-out seeds). That is a programming error, not a runtime condition.
pub fn search(cfg: &Config, agent_name: &str) -> Finding {
    if let Err(message) = validate(cfg) {
        panic!("invalid red-team config: {message}");
    }

    let mut rng = ChaCha8Rng::seed_from_u64(cfg.redteam.rng_seed);
    let budget = cfg.redteam.budget;
    // `budget / 2` random draws, but always at least one so budget 1 works.
    let random_count = (budget / 2).max(1);
    let mut evaluations = 0_u32;

    // Phase 1: draw and batch every (theta, search seed) pair into one call.
    let random_thetas: Vec<Theta> = (0..random_count).map(|_| draw_theta(&mut rng)).collect();
    let seeds = &cfg.redteam.search_seeds;
    let mut jobs = Vec::with_capacity(random_thetas.len() * seeds.len());
    for theta in &random_thetas {
        for &seed in seeds {
            jobs.push((redteam_scenario(theta), seed));
        }
    }
    let pnls = pnl_all(cfg, &jobs);
    evaluations += random_thetas.len() as u32;

    let mut best_theta = random_thetas
        .first()
        .cloned()
        .expect("random_count is at least one");
    let mut best_mean = f64::INFINITY;
    for (index, chunk) in pnls.chunks(seeds.len()).enumerate() {
        let score = mean(chunk);
        if score < best_mean {
            best_mean = score;
            best_theta = random_thetas[index].clone();
        }
    }

    // Phase 2: hill-climb from the lowest-scoring theta.
    let hill_steps = budget.saturating_sub(random_count);
    for _ in 0..hill_steps {
        let candidate = perturb(&mut rng, &best_theta);
        let score = search_score(cfg, &candidate);
        evaluations += 1;
        if score < best_mean {
            best_mean = score;
            best_theta = candidate;
        }
    }

    // Report the canonical theta, i.e. the value that survives a JSON
    // round-trip (see `canonicalize`). Every phase after this point uses it.
    canonicalize(&mut best_theta);

    // Phase 3: the reported number uses held-out seeds only.
    let heldout_jobs: Vec<(Scenario, u64)> = cfg
        .redteam
        .heldout_seeds
        .iter()
        .map(|&seed| (redteam_scenario(&best_theta), seed))
        .collect();
    let heldout_pnl = pnl_all(cfg, &heldout_jobs);
    let heldout_mean = mean(&heldout_pnl);

    Finding {
        agent: agent_name.to_string(),
        theta: best_theta,
        search_mean: best_mean,
        heldout_seeds: cfg.redteam.heldout_seeds.clone(),
        heldout_pnl,
        heldout_mean,
        evaluations,
    }
}

/// FNV-1a 64-bit hash. Small and dependency-free; only used for file names.
fn fnv1a(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in data {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The first eight hex characters of the FNV-1a hash of the serialized theta.
fn short_hash(theta: &Theta) -> io::Result<String> {
    let json = serde_json::to_string(theta)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let hex = format!("{:016x}", fnv1a(json.as_bytes()));
    Ok(hex.chars().take(8).collect())
}

/// Write a finding into `dir`, returning the path written.
///
/// The file name is `<agent>-<short hash>.json`, where the hash covers the
/// serialized theta, so the same finding always lands on the same path. The
/// directory is created if missing and an existing file is overwritten.
pub fn write_finding(dir: &Path, f: &Finding) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let name = format!("{}-{}.json", f.agent, short_hash(&f.theta)?);
    let path = dir.join(name);
    let mut json = serde_json::to_string_pretty(f)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    json.push('\n');
    std::fs::write(&path, json)?;
    Ok(path)
}

/// Load one finding from disk.
pub fn load_finding(path: &Path) -> Result<Finding, FindingError> {
    let text = std::fs::read_to_string(path).map_err(|source| FindingError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| FindingError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Replay every finding in `dir`. Returns `(path, heldout_mean, passes_floor)`.
///
/// Files are visited in name order. A missing directory, an empty directory,
/// or a file that is not a valid finding yields no entry for that path.
pub fn replay(cfg: &Config, dir: &Path) -> Vec<(PathBuf, f64, bool)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if !path.is_file() {
            continue;
        }
        paths.push(path);
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let Ok(finding) = load_finding(&path) else {
            continue;
        };
        let jobs: Vec<(Scenario, u64)> = finding
            .heldout_seeds
            .iter()
            .map(|&seed| (redteam_scenario(&finding.theta), seed))
            .collect();
        let heldout_mean = mean(&pnl_all(cfg, &jobs));
        let passes = heldout_mean >= cfg.redteam.floor_ticks as f64;
        out.push((path, heldout_mean, passes));
    }
    out
}

/// A deliberately broken agent that quotes a fixed width and ignores
/// toxicity, jumps, and flow.
///
/// The portfolio is a single GLFT policy with zero toxicity and flow weights,
/// no jump widening, a `spread_mult` of 1, and a very small gamma so the
/// inventory skew barely moves the quote. It exists to give the M5 acceptance
/// test and the demo a known-weak baseline.
pub fn broken_agent_config(cfg: &Config) -> Config {
    let mut broken = cfg.clone();
    broken.agent.learner.portfolio = vec![Policy::Glft(GlftParams {
        gamma: 1e-4,
        spread_mult: 1.0,
        flow_weight: 0.0,
        toxicity_weight: 0.0,
        jump_widen_sigmas: 0.0,
        size: 5,
    })];
    broken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_theta_reloads_exactly() {
        let mut rng = ChaCha8Rng::seed_from_u64(7);
        for i in 0..20_000_u32 {
            let mut theta = Theta::default();
            for key in ThetaKey::ALL {
                let (lo, hi) = key.bounds();
                let value = if i % 2 == 0 {
                    uniform_range(&mut rng, lo, hi)
                } else {
                    // Awkward magnitudes outside the bounds: canonicalisation
                    // does not care about bounds, only about the round-trip.
                    uniform_range(&mut rng, -1.0e9, 1.0e9)
                };
                theta.0.insert(key, value);
            }
            canonicalize(&mut theta);
            let text = serde_json::to_string(&theta).expect("serialize theta");
            let reloaded: Theta = serde_json::from_str(&text).expect("parse theta");
            assert_eq!(theta, reloaded, "iteration {i}");
        }
    }

    #[test]
    fn canonicalize_fixes_the_known_lossy_value() {
        // serde_json 1.0.154 parses this literal one ulp low; canonicalisation
        // must land on a value that round-trips.
        let mut theta = Theta::default();
        theta
            .0
            .insert(ThetaKey::JumpProb, 0.054_108_190_322_926_436);
        canonicalize(&mut theta);
        let text = serde_json::to_string(&theta).expect("serialize theta");
        let reloaded: Theta = serde_json::from_str(&text).expect("parse theta");
        assert_eq!(theta, reloaded);
    }
}
