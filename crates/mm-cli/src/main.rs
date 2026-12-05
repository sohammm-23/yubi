//! The `mm` command line.
//!
//! M0 skeleton: the CLI parses, loads configuration, and prints which command
//! it would run. The command bodies are `todo!()` until the corresponding
//! workers land.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use mm_lab::config::{Config, load};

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
    Demo,
    /// Run one scenario.
    Sim {
        #[arg(long)]
        scenario: String,
        #[arg(long, default_value_t = 1)]
        seed: u64,
    },
    /// Held-out evaluation, writes reports/bench.md.
    Bench {
        #[arg(long, default_value_t = 100)]
        seeds: u32,
    },
    /// Search for the worst market and write a finding.
    Redteam,
    /// Replay every found scenario and check the floor.
    Replay,
    /// on_event latency percentiles over a recorded event stream.
    BenchAgent,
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
        Command::Demo => demo(&cfg),
        Command::Sim { scenario, seed } => sim(&cfg, &scenario, seed),
        Command::Bench { seeds } => bench(&cfg, seeds),
        Command::Redteam => redteam(&cfg),
        Command::Replay => replay(&cfg),
        Command::BenchAgent => bench_agent(&cfg),
        #[cfg(feature = "live")]
        Command::Live { url } => live(&cfg, &url),
    }
}

fn print_loaded(cfg: &Config, command: &str) {
    println!(
        "mm {command}: loaded config ({} portfolio policies, {} market steps)",
        cfg.agent.learner.portfolio.len(),
        cfg.market.steps
    );
}

fn demo(cfg: &Config) -> Result<()> {
    print_loaded(cfg, "demo");
    todo!("demo pipeline")
}

fn sim(cfg: &Config, scenario: &str, seed: u64) -> Result<()> {
    print_loaded(cfg, "sim");
    println!("scenario={scenario} seed={seed}");
    todo!("single scenario run")
}

fn bench(cfg: &Config, seeds: u32) -> Result<()> {
    print_loaded(cfg, "bench");
    println!("seeds={seeds}");
    todo!("bench pipeline")
}

fn redteam(cfg: &Config) -> Result<()> {
    print_loaded(cfg, "redteam");
    todo!("red-team search")
}

fn replay(cfg: &Config) -> Result<()> {
    print_loaded(cfg, "replay");
    todo!("replay found scenarios")
}

fn bench_agent(cfg: &Config) -> Result<()> {
    print_loaded(cfg, "bench-agent");
    todo!("agent latency benchmark")
}

#[cfg(feature = "live")]
fn live(cfg: &Config, url: &str) -> Result<()> {
    print_loaded(cfg, "live");
    println!("url={url}");
    todo!("live venue loop")
}
