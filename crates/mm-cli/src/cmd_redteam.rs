//! `mm redteam`: search for the worst market, write a finding, and fail below
//! the floor.

use std::path::Path;

use anyhow::{Context, Result};
use mm_lab::config::Config;
use mm_lab::redteam::{search, write_finding};

use crate::common::{FOUND_DIR, theta_json};

/// Run the search, persist the finding, and exit non-zero when the held-out
/// mean falls below `redteam.floor_ticks`.
pub fn run(cfg: &Config) -> Result<()> {
    let finding = search(cfg, "default");
    let path = write_finding(Path::new(FOUND_DIR), &finding)
        .with_context(|| format!("writing finding to {FOUND_DIR}/"))?;

    println!("finding: {}", path.display());
    println!("agent: {}", finding.agent);
    println!("theta: {}", theta_json(&finding.theta)?);
    println!("search mean: {:.2}", finding.search_mean);
    println!(
        "held-out mean: {:.2} over {} seeds",
        finding.heldout_mean,
        finding.heldout_seeds.len()
    );
    for (seed, pnl) in finding.heldout_seeds.iter().zip(&finding.heldout_pnl) {
        println!("  seed {seed}: {pnl}");
    }
    println!("floor: {}", cfg.redteam.floor_ticks);

    if finding.heldout_mean < cfg.redteam.floor_ticks as f64 {
        println!("result: FAIL (held-out mean below floor)");
        std::process::exit(1);
    }
    println!("result: PASS");
    Ok(())
}
