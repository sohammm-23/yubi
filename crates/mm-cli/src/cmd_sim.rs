//! `mm sim`: one deterministic run with a fill tape and an attribution.

use anyhow::{Context, Result};
use mm_lab::config::Config;
use mm_lab::report::attribute;
use mm_sim::market::run as run_market;

use crate::common::{load_scenario, side_label, theta_json};

/// Run one scenario and print the header, maker-0 fill tape, outcome, and
/// attribution. Output contains no timings and is byte-identical across runs.
pub fn run(cfg: &Config, scenario: &str, seed: u64) -> Result<()> {
    let scenario = load_scenario(scenario)?;
    let spec = scenario.to_market(seed, cfg);
    let log = run_market(&spec);

    println!("scenario: {}", scenario.name);
    println!("seed: {seed}");
    println!("theta: {}", theta_json(&scenario.theta)?);
    println!();

    println!("fill tape (maker 0):");
    println!(
        "{:>12}  {:>4}  {:>7}  {:>5}  {:>6}  {:>14}",
        "time_ns", "side", "px", "qty", "fee", "true_value"
    );
    for fill in log.fills.iter().filter(|fill| fill.maker == 0) {
        println!(
            "{:>12}  {:>4}  {:>7}  {:>5}  {:>6}  {:>14.4}",
            fill.at.0,
            side_label(fill.side),
            fill.px.0,
            fill.qty,
            fill.fee,
            fill.fair_at_fill,
        );
    }

    let outcome = log
        .outcomes
        .first()
        .context("the simulator returned no maker-0 outcome")?;
    println!();
    println!("outcome:");
    println!("  cash: {}", outcome.cash);
    println!("  position: {}", outcome.position);
    println!("  final mark: {}", outcome.final_mark);
    println!("  fees: {}", outcome.fees);
    println!("  fills: {}", outcome.fills);
    println!("  violations: {}", outcome.violations);
    println!("  pnl: {}", outcome.pnl);

    let attribution = attribute(&log, 0);
    println!();
    println!("attribution:");
    println!("  spread: {:.2}", attribution.spread);
    println!("  adverse: {:.2}", attribution.adverse);
    println!("  fees: {}", attribution.fees);
    println!(
        "  inventory residual: {:.2}",
        attribution.inventory_residual
    );
    println!("  total: {}", attribution.total);
    Ok(())
}
