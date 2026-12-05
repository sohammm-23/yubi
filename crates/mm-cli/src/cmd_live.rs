//! `mm live`: connect to the tournament over the reference JSON protocol.
//!
//! Only compiled with `--features live`, so the default build does not pull in
//! tokio.

use anyhow::{Context, Result};
use mm_core::Agent;
use mm_venue::{JsonCodec, run_blocking};

/// Build the agent from config, run one live session, and print the summary.
pub fn run(cfg: &mm_lab::config::Config, url: &str) -> Result<()> {
    if !cfg.agent.learner.use_tape {
        println!("mm live: scoring experts on our own fills (agent.learner.use_tape=false)");
    }
    let agent = Agent::new(cfg.agent.clone());
    let summary =
        run_blocking(url, JsonCodec::new(), agent).with_context(|| format!("live venue {url}"))?;
    println!("mm live: session finished");
    println!("  frames in:  {}", summary.frames_in);
    println!("  frames out: {}", summary.frames_out);
    println!("  fills:      {}", summary.fills);
    println!("  position:   {}", summary.position.0);
    Ok(())
}
