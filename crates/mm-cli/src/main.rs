//! The `mm` command line.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use mm_lab::config::load;

mod cmd_bench;
mod cmd_bench_agent;
mod cmd_demo;
mod cmd_frontier;
#[cfg(feature = "live")]
mod cmd_live;
mod cmd_redteam;
mod cmd_replay;
mod cmd_report;
mod cmd_sim;
mod common;
mod term;

#[derive(Debug, Parser)]
#[command(name = "mm", version, about = "Adversarially certified market maker")]
struct Cli {
    /// Path to the configuration file.
    #[arg(long, global = true, default_value = "config/default.toml")]
    config: PathBuf,

    /// Override a config key, e.g. `--set agent.risk.max_position=10`.
    #[arg(long = "set", global = true, value_name = "KEY=VALUE")]
    set: Vec<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Invariant suite, held-out tournament, small red-team pass, replay.
    Demo {
        /// Control ANSI colour: auto (TTY only), always, or never.
        #[arg(long, value_enum, default_value_t = term::ColorChoice::Auto)]
        color: term::ColorChoice,
    },
    /// Run one scenario.
    Sim {
        #[arg(long)]
        scenario: String,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Held-out evaluation, writes reports/bench.md.
    Bench {
        #[arg(long, default_value_t = 50)]
        seeds: u32,
    },
    /// Search for the worst market and write a finding.
    Redteam,
    /// Replay every found scenario and check the floor.
    Replay,
    /// Average-vs-worst-case frontier over config/candidates/*.toml.
    Frontier {
        /// Run the red-team search for every candidate before reporting.
        #[arg(long)]
        search: bool,
        /// TRAIN seeds per scenario for the average (seeds 0..N).
        #[arg(long, default_value_t = 10)]
        train_seeds: u64,
        /// Worst-case held-out mean a candidate must reach to be selectable.
        #[arg(long, default_value_t = -1000.0)]
        floor: f64,
    },
    /// on_event latency percentiles over a recorded event stream.
    BenchAgent,
    /// Write one self-contained HTML page explaining the project.
    Report {
        /// Output path (default docs/index.html, served by GitHub Pages).
        #[arg(long, default_value = "docs/index.html")]
        out: PathBuf,
    },
    /// Connect to the live tournament. Only with --features live.
    #[cfg(feature = "live")]
    Live {
        #[arg(long)]
        url: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg = load(&cli.config, &cli.set)?;
    match cli.command {
        Command::Demo { color } => cmd_demo::run(&cfg, color),
        Command::Sim { scenario, seed } => cmd_sim::run(&cfg, &scenario, seed),
        Command::Bench { seeds } => cmd_bench::run(&cfg, seeds),
        Command::Redteam => cmd_redteam::run(&cfg),
        Command::Replay => cmd_replay::run(&cfg),
        Command::Frontier {
            search,
            train_seeds,
            floor,
        } => cmd_frontier::run(&cli.config, &cli.set, search, train_seeds, floor),
        Command::BenchAgent => cmd_bench_agent::run(&cfg),
        Command::Report { out } => cmd_report::run(&cfg, &cli.config, &cli.set, &out),
        #[cfg(feature = "live")]
        Command::Live { url } => cmd_live::run(&cfg, &url),
    }
}
