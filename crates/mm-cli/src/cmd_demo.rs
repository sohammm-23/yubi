//! `mm demo`: the one-command showcase. Invariants, held-out tournament,
//! a small red-team pass, and replay, with an overall verdict.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use mm_core::checker::CheckConfig;
use mm_lab::config::Config;
use mm_lab::redteam::{broken_agent_config, replay, search, write_finding};
use mm_sim::market::{run as run_market, run_with_audit};

use crate::common::{
    FOUND_DIR, HELDOUT_START, evaluate, load_scenario, load_scenarios, sort_by_mean, theta_json,
};

/// Held-out seeds per scenario in the demo tournament.
const DEMO_HELDOUT_SEEDS: u64 = 50;
/// Depth for the demo's interleaving checker (the same depth as the full test).
const DEMO_CHECK_DEPTH: usize = 8;
/// Where the demo writes its small red-team result (not the regression library).
const DEMO_FINDING_DIR: &str = "reports/demo-finding";
/// Demo red-team caps: budget, search seeds, held-out seeds.
const DEMO_REDTEAM_BUDGET: u32 = 40;
const DEMO_SEARCH_SEEDS: usize = 5;
const DEMO_REDTEAM_HELDOUT: u64 = 10;

/// Run the whole showcase. Exits non-zero when any invariant or replay fails.
pub fn run(cfg: &Config) -> Result<()> {
    let started = Instant::now();
    let mut section = Instant::now();

    println!("============================================================");
    println!(" Yubi: adversarially certified market maker");
    println!("============================================================");
    println!(
        "config: {} portfolio policies | {} steps/run | max_position {} | floor {}",
        cfg.agent.learner.portfolio.len(),
        cfg.market.steps,
        cfg.agent.risk.max_position,
        cfg.redteam.floor_ticks,
    );
    println!("seeds: train 0..=999, held-out start at {HELDOUT_START}");
    println!();

    let mut all_pass = true;

    // ---- b. Invariants ---------------------------------------------------
    println!("-- Invariants ----------------------------------------------");

    let check_config = CheckConfig {
        max_depth: DEMO_CHECK_DEPTH,
        ..CheckConfig::default()
    };
    let checker = mm_core::checker::explore(&check_config);
    let checker_pass = checker.violations.is_empty();
    all_pass &= checker_pass;
    println!(
        "[{}] interleaving checker: {} states, {} transitions, max depth {} -> {} violations",
        verdict(checker_pass),
        checker.states,
        checker.transitions,
        checker.max_depth,
        checker.violations.len(),
    );

    let mixed = load_scenario("mixed")?;
    let mixed_spec = mixed.to_market(1, cfg);
    let determinism_pass = run_market(&mixed_spec) == run_market(&mixed_spec);
    all_pass &= determinism_pass;
    println!(
        "[{}] determinism: mixed seed 1 run twice, identical run logs",
        verdict(determinism_pass),
    );

    let seeds: Vec<u64> = (0..DEMO_HELDOUT_SEEDS)
        .map(|offset| HELDOUT_START.saturating_add(offset))
        .collect();
    let scenarios = load_scenarios()?;
    let mut default_stats = evaluate(cfg, &scenarios, &seeds)?;
    let broken_cfg = broken_agent_config(cfg);
    let mut broken_stats = evaluate(&broken_cfg, &scenarios, &seeds)?;

    let total_runs = default_stats.iter().map(|s| s.runs).sum::<usize>()
        + broken_stats.iter().map(|s| s.runs).sum::<usize>();
    let total_violations = default_stats
        .iter()
        .chain(broken_stats.iter())
        .map(|s| s.violations)
        .sum::<u32>();
    let worst_position = default_stats
        .iter()
        .chain(broken_stats.iter())
        .map(|s| s.max_abs_position)
        .max()
        .unwrap_or(0);
    let limits_pass = total_violations == 0 && worst_position <= cfg.agent.risk.max_position;
    all_pass &= limits_pass;
    println!(
        "[{}] OMS & risk limits: {total_runs} tournament runs, {total_violations} violations, \
         max |position| {worst_position} (limit {})",
        verdict(limits_pass),
        cfg.agent.risk.max_position,
    );

    let (_, audit) = run_with_audit(&mixed_spec);
    let conservation_pass = audit.cash_total() == 0 && audit.position_total() == 0;
    all_pass &= conservation_pass;
    println!(
        "[{}] cash/position conservation: cash_total {}, position_total {}",
        verdict(conservation_pass),
        audit.cash_total(),
        audit.position_total(),
    );

    println!(
        "[PASS] Approved cannot be forged: enforced at compile time (E0603/E0423), \
         see domain.rs doctest"
    );

    println!(
        "  (invariants and tournament runs: {:.1} s)",
        section.elapsed().as_secs_f64()
    );
    // ---- c. Held-out tournament -----------------------------------------
    println!();
    println!(
        "-- Held-out tournament (seeds {HELDOUT_START}..{}) ------",
        HELDOUT_START + DEMO_HELDOUT_SEEDS - 1
    );
    sort_by_mean(&mut default_stats);
    sort_by_mean(&mut broken_stats);

    let broken_by_name: Vec<&crate::common::ScenarioStats> = {
        let mut ordered = Vec::with_capacity(broken_stats.len());
        for default in &default_stats {
            if let Some(broken) = broken_stats.iter().find(|b| b.name == default.name) {
                ordered.push(broken);
            }
        }
        ordered
    };

    let headers = tournament_headers();
    let mut rows = Vec::with_capacity(default_stats.len());
    for (default, broken) in default_stats.iter().zip(&broken_by_name) {
        rows.push(vec![
            default.name.clone(),
            mm_lab::report::fmt_ci(&default.summary),
            format!("{:.2}", default.summary.sharpe),
            format!("{} (seed {})", default.worst_pnl, default.worst_seed),
            mm_lab::report::fmt_ci(&broken.summary),
            format!("{:.2}", broken.summary.sharpe),
            format!("{} (seed {})", broken.worst_pnl, broken.worst_seed),
        ]);
    }
    let table = mm_lab::report::markdown_table(&headers, &rows);
    print!("{table}");
    println!();
    println!("Inventory residual is a residual, not an attribution component.");
    println!(
        "default mean across scenarios: {:.1} | broken fixed-quote mean: {:.1}",
        mean_of_means(&default_stats),
        mean_of_means(&broken_stats),
    );

    section = Instant::now();
    // ---- d. Red team -----------------------------------------------------
    println!();
    println!("-- Red team (small search) --------------------------------");
    let mut redteam_cfg = cfg.clone();
    redteam_cfg.redteam.budget = redteam_cfg.redteam.budget.min(DEMO_REDTEAM_BUDGET);
    redteam_cfg.redteam.search_seeds = demo_search_seeds(&redteam_cfg);
    redteam_cfg.redteam.heldout_seeds =
        (HELDOUT_START..HELDOUT_START + DEMO_REDTEAM_HELDOUT).collect();

    let finding = search(&redteam_cfg, "default");
    // The demo's search is deliberately small, so its result is not added to
    // the permanent regression library in scenarios/found/ (that is
    // `mm redteam`'s job); it is written next to the other reports instead.
    let finding_path = write_finding(Path::new(DEMO_FINDING_DIR), &finding)
        .with_context(|| format!("writing demo finding to {DEMO_FINDING_DIR}/"))?;
    println!("worst theta: {}", theta_json(&finding.theta)?);
    println!(
        "search mean {:.2} | held-out mean {:.2} over {} seeds | floor {}",
        finding.search_mean,
        finding.heldout_mean,
        finding.heldout_seeds.len(),
        cfg.redteam.floor_ticks,
    );
    println!("wrote {}", finding_path.display());

    println!("  (red team: {:.1} s)", section.elapsed().as_secs_f64());
    section = Instant::now();
    // ---- e. Replay -------------------------------------------------------
    println!();
    println!("-- Replay --------------------------------------------------");
    let replay_results = replay(cfg, Path::new(FOUND_DIR));
    let mut replay_pass = true;
    if replay_results.is_empty() {
        println!("no findings in {FOUND_DIR}/");
    } else {
        for (path, heldout_mean, passes) in &replay_results {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("<invalid path>");
            println!(
                "{name}: held-out mean {heldout_mean:.2}, floor {}, {}",
                cfg.redteam.floor_ticks,
                verdict(*passes),
            );
            replay_pass &= *passes;
        }
    }
    all_pass &= replay_pass;

    println!("  (replay: {:.1} s)", section.elapsed().as_secs_f64());
    // ---- f. Summary ------------------------------------------------------
    let wall = started.elapsed().as_secs_f64();
    println!();
    println!("-- Summary ------------------------------------------------");
    println!("overall: {}", if all_pass { "PASS" } else { "FAIL" });
    println!("wall time: {wall:.2} s");
    if !all_pass {
        std::process::exit(1);
    }
    Ok(())
}

fn verdict(pass: bool) -> &'static str {
    if pass { "PASS" } else { "FAIL" }
}

fn tournament_headers() -> Vec<&'static str> {
    vec![
        "Scenario",
        "Default mean PnL (95% CI)",
        "Default Sharpe",
        "Default worst",
        "Broken mean PnL (95% CI)",
        "Broken Sharpe",
        "Broken worst",
    ]
}

fn mean_of_means(stats: &[crate::common::ScenarioStats]) -> f64 {
    if stats.is_empty() {
        return 0.0;
    }
    stats.iter().map(|s| s.summary.mean).sum::<f64>() / stats.len() as f64
}

fn demo_search_seeds(cfg: &Config) -> Vec<u64> {
    let mut seeds: Vec<u64> = cfg
        .redteam
        .search_seeds
        .iter()
        .copied()
        .take(DEMO_SEARCH_SEEDS)
        .collect();
    let mut next = 1;
    while seeds.len() < DEMO_SEARCH_SEEDS {
        if !seeds.contains(&next) {
            seeds.push(next);
        }
        next += 1;
    }
    seeds
}
