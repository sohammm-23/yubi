//! Shared helpers: paths, scenario loading, formatting, environment info, and
//! the held-out tournament used by `bench` and `demo`.

use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Context, Result};
use mm_lab::config::Config;
use mm_lab::harness::run_all;
use mm_lab::report::{Attribution, Summary, attribute, markdown_table, max_drawdown, summarize};
use mm_lab::scenario::{load_all, load_named};
use mm_lab::theta::Scenario;

/// Directory holding the hand-written scenarios.
pub const SCENARIO_DIR: &str = "scenarios";
/// Directory where red-team findings are written and replayed from.
pub const FOUND_DIR: &str = "scenarios/found";
/// Directory for generated reports.
pub const REPORT_DIR: &str = "reports";

/// First held-out seed. Train seeds are `0..=999`; held-out seeds start here.
pub const HELDOUT_START: u64 = 10_000;

/// Load one hand-written scenario by name.
pub fn load_scenario(name: &str) -> Result<Scenario> {
    load_named(Path::new(SCENARIO_DIR), name)
        .with_context(|| format!("loading scenario {name:?} from {SCENARIO_DIR}/"))
}

/// Load every hand-written scenario, sorted by file name.
pub fn load_scenarios() -> Result<Vec<Scenario>> {
    load_all(Path::new(SCENARIO_DIR))
        .with_context(|| format!("loading scenarios from {SCENARIO_DIR}/"))
}

/// Theta as compact, deterministic JSON (`Theta` is a `BTreeMap`).
pub fn theta_json(theta: &mm_lab::theta::Theta) -> Result<String> {
    serde_json::to_string(theta).context("serialising theta")
}

/// `Bid`/`Ask` as `BUY`/`SELL`.
pub fn side_label(side: mm_core::domain::Side) -> &'static str {
    match side {
        mm_core::domain::Side::Bid => "BUY",
        mm_core::domain::Side::Ask => "SELL",
    }
}

/// Environment block for generated reports. Missing values print `unknown`.
pub fn environment_lines() -> Vec<String> {
    let cpus = thread::available_parallelism()
        .map(|n| n.get().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let rustc = option_env!("RUSTC_VERSION").unwrap_or("unknown");
    vec![
        format!("OS: {} {}", std::env::consts::OS, std::env::consts::ARCH),
        format!("ARCH: {}", std::env::consts::ARCH),
        format!("CPUs: {cpus}"),
        format!("rustc: {rustc}"),
    ]
}

/// Per-scenario statistics over a held-out tournament.
#[derive(Debug, Clone)]
pub struct ScenarioStats {
    pub name: String,
    pub summary: Summary,
    pub worst_pnl: i64,
    pub worst_seed: u64,
    pub mean_drawdown: f64,
    pub mean_fills: f64,
    pub spread: f64,
    pub adverse: f64,
    pub fees: f64,
    pub inventory_residual: f64,
    pub violations: u32,
    pub max_abs_position: i64,
    pub runs: usize,
}

/// Run every `(scenario, seed)` pair through the real harness and reduce the
/// results sequentially, in input order.
pub fn evaluate(cfg: &Config, scenarios: &[Scenario], seeds: &[u64]) -> Result<Vec<ScenarioStats>> {
    if seeds.is_empty() {
        anyhow::bail!("evaluation needs at least one seed");
    }
    let mut jobs = Vec::with_capacity(scenarios.len().saturating_mul(seeds.len()));
    for scenario in scenarios {
        for &seed in seeds {
            jobs.push((scenario.clone(), seed));
        }
    }
    let results = run_all(cfg, &jobs);

    let mut stats = Vec::with_capacity(scenarios.len());
    for (index, scenario) in scenarios.iter().enumerate() {
        let start = index.saturating_mul(seeds.len());
        let chunk = &results[start..start + seeds.len()];
        stats.push(reduce(scenario, chunk));
    }
    Ok(stats)
}

fn reduce(scenario: &Scenario, runs: &[mm_lab::harness::RunResult]) -> ScenarioStats {
    let pnls: Vec<i64> = runs.iter().map(|run| run.pnl).collect();
    let summary = summarize(&pnls, 1);

    let mut worst_pnl = i64::MAX;
    let mut worst_seed = 0;
    let mut drawdown_total = 0i64;
    let mut fill_total = 0u64;
    let mut spread = 0.0;
    let mut adverse = 0.0;
    let mut fees = 0.0;
    let mut residual = 0.0;
    let mut violations = 0u32;
    let mut max_abs_position = 0i64;

    for run in runs {
        if run.pnl < worst_pnl {
            worst_pnl = run.pnl;
            worst_seed = run.seed;
        }
        drawdown_total = drawdown_total.saturating_add(max_drawdown(&run.log.equity));
        if let Some(outcome) = run.log.outcomes.first() {
            fill_total = fill_total.saturating_add(u64::from(outcome.fills));
            violations = violations.saturating_add(outcome.violations);
            max_abs_position = max_abs_position.max(outcome.position.abs());
        }
        let attribution: Attribution = attribute(&run.log, 0);
        spread += attribution.spread;
        adverse += attribution.adverse;
        fees += attribution.fees as f64;
        residual += attribution.inventory_residual;
    }

    let n = runs.len().max(1) as f64;
    if worst_pnl == i64::MAX {
        worst_pnl = 0;
    }
    ScenarioStats {
        name: scenario.name.clone(),
        summary,
        worst_pnl,
        worst_seed,
        mean_drawdown: drawdown_total as f64 / n,
        mean_fills: fill_total as f64 / n,
        spread: spread / n,
        adverse: adverse / n,
        fees: fees / n,
        inventory_residual: residual / n,
        violations,
        max_abs_position,
        runs: runs.len(),
    }
}

/// Markdown table headers shared by `bench` and `demo`.
pub fn stats_headers() -> Vec<&'static str> {
    vec![
        "Scenario",
        "Mean PnL (95% CI)",
        "Sharpe",
        "Worst run",
        "Mean max DD",
        "Mean fills",
        "Spread",
        "Adverse",
        "Fees",
        "Inventory residual",
        "Runs",
    ]
}

/// One markdown table row for a [`ScenarioStats`].
pub fn stats_row(stats: &ScenarioStats) -> Vec<String> {
    vec![
        stats.name.clone(),
        mm_lab::report::fmt_ci(&stats.summary),
        format!("{:.2}", stats.summary.sharpe),
        format!("{} (seed {})", stats.worst_pnl, stats.worst_seed),
        format!("{:.1}", stats.mean_drawdown),
        format!("{:.1}", stats.mean_fills),
        format!("{:.2}", stats.spread),
        format!("{:.2}", stats.adverse),
        format!("{:.2}", stats.fees),
        format!("{:.2}", stats.inventory_residual),
        stats.runs.to_string(),
    ]
}

/// Render a full stats table.
pub fn stats_table(stats: &[ScenarioStats]) -> String {
    let rows: Vec<Vec<String>> = stats.iter().map(stats_row).collect();
    markdown_table(&stats_headers(), &rows)
}

/// Sort stats by mean PnL, best first. Uses total ordering so it never panics
/// on non-finite values.
pub fn sort_by_mean(stats: &mut [ScenarioStats]) {
    stats.sort_by(|a, b| b.summary.mean.total_cmp(&a.summary.mean));
}

/// `reports/<name>` path.
pub fn report_path(name: &str) -> PathBuf {
    Path::new(REPORT_DIR).join(name)
}
