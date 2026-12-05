//! `mm bench-agent`: replay a recorded event stream into a fresh agent and
//! report `on_event` latency percentiles against the 50 µs budget.

use std::time::Instant;

use anyhow::Result;
use mm_core::agent::Agent;
use mm_lab::config::Config;
use mm_lab::report::latency_stats;
use mm_sim::market::run_recording;

use crate::common::load_scenario;

/// Latency budget for `Agent::on_event` p99 with the 9-expert portfolio.
const BUDGET_P99_NS: u64 = 50_000;
/// Repetitions; the budget is a distribution, one sample is not enough.
const REPETITIONS: usize = 3;

/// Record the mixed scenario and time three fresh replays of the same stream.
pub fn run(cfg: &Config) -> Result<()> {
    let scenario = load_scenario("mixed")?;
    let spec = scenario.to_market(1, cfg);
    let (log, events) = run_recording(&spec);
    let fills = log.outcomes.first().map_or(0, |outcome| outcome.fills);

    println!(
        "recorded: mixed seed 1, {} events, {fills} maker-0 fills",
        events.len()
    );
    println!(
        "budget: p99 <= {BUDGET_P99_NS} ns ({:.1} µs) with {} experts",
        BUDGET_P99_NS as f64 / 1_000.0,
        cfg.agent.learner.portfolio.len()
    );
    println!();

    let mut commands = Vec::new();
    let mut all_pass = true;
    for repetition in 1..=REPETITIONS {
        // The agent is deterministic, so replaying the identical stream on a
        // fresh agent reproduces the same commands every time.
        let mut agent = Agent::new(cfg.agent.clone());
        let mut samples = Vec::with_capacity(events.len());
        commands.clear();
        for event in &events {
            commands.clear();
            let started = Instant::now();
            agent.on_event(event, &mut commands);
            samples.push(started.elapsed().as_nanos() as u64);
        }
        let stats = latency_stats(&samples);
        let passes = stats.p99_ns <= BUDGET_P99_NS;
        all_pass &= passes;
        println!(
            "run {repetition}: count {} p50 {} ns ({:.2} µs) p99 {} ns ({:.2} µs) p99.9 {} ns ({:.2} µs) -> {}",
            stats.count,
            stats.p50_ns,
            stats.p50_ns as f64 / 1_000.0,
            stats.p99_ns,
            stats.p99_ns as f64 / 1_000.0,
            stats.p999_ns,
            stats.p999_ns as f64 / 1_000.0,
            if passes { "PASS" } else { "FAIL" },
        );
    }

    println!();
    println!(
        "result: {} (p99 budget {:.1} µs across {REPETITIONS} runs)",
        if all_pass { "PASS" } else { "FAIL" },
        BUDGET_P99_NS as f64 / 1_000.0
    );
    if !all_pass {
        std::process::exit(1);
    }
    Ok(())
}
