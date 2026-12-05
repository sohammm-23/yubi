//! Scenarios, harness, red team, reports, and configuration.

pub mod config;
pub mod harness;
pub mod redteam;
pub mod report;
pub mod scenario;
pub mod theta;

pub use config::{Config, ConfigError, MarketConfig, RedTeamConfig, load};
pub use harness::{RunResult, run_all, run_one};
pub use redteam::{
    Finding, FindingError, broken_agent_config, load_finding, replay, search, validate,
    write_finding,
};
pub use report::{
    Attribution, LatencyStats, Summary, attribute, bootstrap_ci, fmt_ci, latency_stats,
    markdown_table, max_drawdown, sharpe, summarize,
};
pub use scenario::{ScenarioError, load_all, load_named};
pub use theta::{Scenario, Theta, ThetaKey};
