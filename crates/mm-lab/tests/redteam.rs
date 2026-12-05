//! Red-team search, replay, and the M5 acceptance test (spec section 13).
//!
//! Run in release: `cargo test -p mm-lab --release --locked --test redteam`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use mm_lab::harness::pnl_all;
use mm_lab::redteam::{broken_agent_config, load_finding, replay, search, validate, write_finding};
use mm_lab::{Config, Scenario, load_named};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("yubi-redteam-test-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn config() -> Config {
    mm_lab::load(&root().join("config/default.toml"), &[]).expect("default config loads")
}

fn mean(pnl: &[i64]) -> f64 {
    pnl.iter().map(|&x| x as f64).sum::<f64>() / pnl.len() as f64
}

fn small_config(budget: u32, search_seeds: Vec<u64>, heldout_seeds: Vec<u64>) -> Config {
    let mut cfg = config();
    cfg.redteam.budget = budget;
    cfg.redteam.search_seeds = search_seeds;
    cfg.redteam.heldout_seeds = heldout_seeds;
    cfg
}

#[test]
fn search_is_deterministic_and_write_is_stable() {
    let cfg = small_config(8, vec![1, 2], vec![101, 102]);

    let first = search(&cfg, "probe");
    let second = search(&cfg, "probe");
    assert_eq!(first, second, "search must be byte-identical");
    assert_eq!(first.evaluations, 8);
    assert_eq!(first.heldout_seeds, cfg.redteam.heldout_seeds);
    assert_eq!(first.heldout_pnl.len(), cfg.redteam.heldout_seeds.len());

    let dir = TempDir::new();
    let first_path = write_finding(dir.path(), &first).expect("write finding");
    let first_bytes = std::fs::read(&first_path).expect("read finding");
    let second_path = write_finding(dir.path(), &second).expect("write finding again");

    assert_eq!(first_path, second_path, "same finding, same file name");
    let name = first_path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("finding file name");
    assert!(
        name.starts_with("probe-"),
        "name starts with the agent: {name}"
    );
    let hash = name
        .strip_prefix("probe-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .expect("name is <agent>-<hash>.json");
    assert_eq!(hash.len(), 8, "short hash is eight hex characters");
    assert!(
        hash.chars().all(|c| c.is_ascii_hexdigit()),
        "short hash is hex: {hash}"
    );
    let second_bytes = std::fs::read(&second_path).expect("read finding again");
    assert_eq!(first_bytes, second_bytes, "same finding, same bytes");
    assert!(first_bytes.ends_with(b"\n"), "file ends with a newline");
    assert!(
        String::from_utf8_lossy(&first_bytes).contains("\n  \"agent\""),
        "file is pretty-printed JSON"
    );

    let loaded = load_finding(&first_path).expect("reload finding");
    assert_eq!(loaded, first);
}

#[test]
fn validate_rejects_overlapping_seed_sets() {
    let mut cfg = config();
    cfg.redteam.search_seeds = vec![1, 2, 3];
    cfg.redteam.heldout_seeds = vec![3, 4];
    assert!(validate(&cfg).is_err(), "overlap must be rejected");

    cfg.redteam.heldout_seeds = vec![4, 5];
    assert!(validate(&cfg).is_ok(), "disjoint seeds are valid");

    cfg.redteam.search_seeds = Vec::new();
    assert!(validate(&cfg).is_err(), "empty search seeds are invalid");
    cfg.redteam.search_seeds = vec![1];
    cfg.redteam.heldout_seeds = Vec::new();
    assert!(validate(&cfg).is_err(), "empty held-out seeds are invalid");
    cfg.redteam.budget = 0;
    cfg.redteam.heldout_seeds = vec![9];
    assert!(validate(&cfg).is_err(), "zero budget is invalid");
}

#[test]
#[should_panic(expected = "invalid red-team config")]
fn search_panics_early_on_overlapping_seeds() {
    let cfg = small_config(4, vec![1, 2], vec![2, 3]);
    let _ = search(&cfg, "probe");
}

#[test]
fn search_uses_only_search_seeds() {
    // Changing the held-out seeds must not change the theta found or the
    // search mean: those phases only ever see `search_seeds`.
    let mut cfg = small_config(4, vec![1, 2], vec![201, 202]);
    let first = search(&cfg, "probe");
    cfg.redteam.heldout_seeds = vec![301, 302];
    let second = search(&cfg, "probe");

    assert_eq!(first.theta, second.theta);
    assert_eq!(
        first.search_mean.to_bits(),
        second.search_mean.to_bits(),
        "search mean must not depend on held-out seeds"
    );
    assert_eq!(first.evaluations, second.evaluations);
}

#[test]
fn replay_passes_below_the_floor_and_fails_above() {
    let mut cfg = small_config(4, vec![1, 2], vec![101, 102]);
    let finding = search(&cfg, "replaytest");
    let dir = TempDir::new();
    write_finding(dir.path(), &finding).expect("write finding");

    cfg.redteam.floor_ticks = i64::MIN;
    let below = replay(&cfg, dir.path());
    assert_eq!(below.len(), 1);
    assert!(below[0].2, "a floor below the mean must pass");
    assert!(
        (below[0].1 - finding.heldout_mean).abs() < 1e-9,
        "replay must reproduce the held-out mean"
    );

    cfg.redteam.floor_ticks = i64::MAX;
    let above = replay(&cfg, dir.path());
    assert_eq!(above.len(), 1);
    assert!(!above[0].2, "a floor above the mean must fail");

    let missing = replay(&cfg, &dir.path().join("does-not-exist"));
    assert!(missing.is_empty(), "a missing directory replays nothing");
}

/// M5 acceptance (spec section 13): a deliberately broken agent, run through
/// the red team, must be at least five times worse than the same broken agent
/// on the hand-written `toxic` scenario.
///
/// Let `t` be the toxic mean. The finding must satisfy
/// `finding_mean <= min(5*t, t - 5*|t|)` and `finding_mean < 0`.
#[test]
fn m5_broken_agent_finds_a_five_times_worse_market() {
    let base = config();
    let broken = broken_agent_config(&base);
    let mut cfg = broken.clone();
    cfg.redteam.budget = 24;
    cfg.redteam.search_seeds = vec![1, 2, 3];
    cfg.redteam.heldout_seeds = (101..=115).collect();

    let toxic = load_named(&root().join("scenarios"), "toxic").expect("load toxic scenario");
    let toxic_jobs: Vec<(Scenario, u64)> = cfg
        .redteam
        .heldout_seeds
        .iter()
        .map(|&seed| (toxic.clone(), seed))
        .collect();
    let toxic_mean = mean(&pnl_all(&cfg, &toxic_jobs));

    let started = Instant::now();
    let finding = search(&cfg, "broken");
    let elapsed = started.elapsed();
    let found = finding.heldout_mean;

    println!(
        "M5 broken agent: toxic mean = {toxic_mean:.2}, finding held-out mean = {found:.2} \
         (search mean {:.2}, {} evaluations, {:.2}s)",
        finding.search_mean,
        finding.evaluations,
        elapsed.as_secs_f64()
    );

    let threshold = (5.0 * toxic_mean).min(toxic_mean - 5.0 * toxic_mean.abs());
    assert!(
        found <= threshold,
        "finding mean {found:.2} must be <= {threshold:.2} (toxic mean {toxic_mean:.2})"
    );
    assert!(found < 0.0, "finding mean {found:.2} must be negative");
}

/// Manual measurement: the default agent at budget 40. Ignored so the normal
/// suite stays small; run with
/// `cargo test -p mm-lab --release --test redteam -- --ignored --nocapture`.
#[test]
#[ignore = "manual measurement of the default agent at budget 40"]
fn default_agent_budget_40_measurement() {
    let cfg = config();
    let started = Instant::now();
    let finding = search(&cfg, "default");
    let elapsed = started.elapsed();
    println!(
        "DEFAULT agent budget={} evaluations={} search_mean={:.2} heldout_mean={:.2} wall={:.2}s",
        cfg.redteam.budget,
        finding.evaluations,
        finding.search_mean,
        finding.heldout_mean,
        elapsed.as_secs_f64()
    );
    println!("theta = {:#?}", finding.theta.0);
}
