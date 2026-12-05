//! `mm replay`: re-run every red-team finding against the current agent and
//! check the floor.

use std::path::Path;

use anyhow::Result;
use mm_lab::config::Config;
use mm_lab::redteam::replay;

use crate::common::FOUND_DIR;

/// Replay `scenarios/found/`; exit non-zero if any finding fails.
pub fn run(cfg: &Config) -> Result<()> {
    let results = replay(cfg, Path::new(FOUND_DIR));
    if results.is_empty() {
        println!("no findings in {FOUND_DIR}/ (run `mm redteam` first)");
        return Ok(());
    }

    let mut all_pass = true;
    for (path, heldout_mean, passes) in &results {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_else(|| path.to_str().unwrap_or("<invalid path>"));
        let verdict = if *passes { "PASS" } else { "FAIL" };
        println!(
            "{name}: held-out mean {heldout_mean:.2}, floor {}, {verdict}",
            cfg.redteam.floor_ticks
        );
        all_pass &= *passes;
    }

    if all_pass {
        println!("result: PASS ({} findings)", results.len());
        Ok(())
    } else {
        println!("result: FAIL ({} findings)", results.len());
        std::process::exit(1);
    }
}
