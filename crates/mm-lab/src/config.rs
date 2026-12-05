//! Configuration loading with `--set a.b=c` overrides applied to the TOML tree
//! before typed parsing.

use std::path::{Path, PathBuf};

use mm_core::config::AgentConfig;
use mm_sim::adversary::{BackgroundParams, NoiseParams};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The complete lab configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub agent: AgentConfig,
    pub market: MarketConfig,
    pub redteam: RedTeamConfig,
}

/// Default market knobs. A scenario theta overrides a subset of these.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketConfig {
    pub steps: u32,
    pub step_ns: u64,
    pub start_value: i64,
    pub sigma: f64,
    pub jump_prob: f64,
    pub jump_size: i64,
    pub maker_fee_ticks: i64,
    pub taker_fee_ticks: i64,
    pub our_latency_ns: u64,
    pub rival_latency_ns: u64,
    pub background: BackgroundParams,
    pub noise: NoiseParams,
    pub informed_rate: f64,
    pub informed_horizon: u32,
    pub informed_size: u32,
    pub informed_min_edge_ticks: i64,
    pub spoof_rate: f64,
    pub spoof_size: u32,
    pub spoof_distance_ticks: i64,
    pub spoof_cancel_after_steps: u32,
    pub manipulator_rate: f64,
    pub manipulator_size: u32,
    pub manipulator_push_len: u32,
    pub manipulator_push_ticks: i64,
    pub rival_makers: u32,
    pub rival_spread_mult: f64,
    pub arb_latency_us: u32,
    pub arb_size: u32,
    pub sweeper_rate: f64,
    pub sweeper_size: u32,
    pub sweeper_levels: u32,
}

/// Red-team search settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedTeamConfig {
    pub rng_seed: u64,
    pub budget: u32,
    pub search_seeds: Vec<u64>,
    pub heldout_seeds: Vec<u64>,
    pub floor_ticks: i64,
}

/// Why configuration loading failed.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid override {0:?}: expected a.b.c=value")]
    InvalidOverride(String),
    #[error("override path {path:?} does not exist")]
    UnknownPath { path: String },
}

/// Load a config file, then apply each `a.b.c=value` override.
///
/// Overrides only replace keys that already exist, so a typo is an error
/// rather than a silently ignored setting.
pub fn load(path: &Path, overrides: &[String]) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut table: toml::Table = toml::from_str(&text)?;
    for spec in overrides {
        apply_override(&mut table, spec)?;
    }
    let cfg = Config::deserialize(toml::Value::Table(table))?;
    Ok(cfg)
}

fn apply_override(table: &mut toml::Table, spec: &str) -> Result<(), ConfigError> {
    let (path, raw) = spec
        .split_once('=')
        .ok_or_else(|| ConfigError::InvalidOverride(spec.to_string()))?;
    let path = path.trim();
    let raw = raw.trim();
    let value = raw
        .parse::<toml::Value>()
        .unwrap_or_else(|_| toml::Value::String(raw.to_string()));

    let segments: Vec<&str> = path.split('.').collect();
    let Some((last, parents)) = segments.split_last() else {
        return Err(ConfigError::InvalidOverride(spec.to_string()));
    };

    let mut current = table;
    for segment in parents {
        current = current
            .get_mut(*segment)
            .and_then(|v| v.as_table_mut())
            .ok_or_else(|| ConfigError::UnknownPath {
                path: path.to_string(),
            })?;
    }
    let slot = current
        .get_mut(*last)
        .ok_or_else(|| ConfigError::UnknownPath {
            path: path.to_string(),
        })?;
    *slot = value;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/default.toml")
    }

    #[test]
    fn default_toml_parses() -> Result<(), ConfigError> {
        let cfg = load(&default_path(), &[])?;
        assert_eq!(cfg.market.steps, 3000);
        assert_eq!(cfg.agent.learner.portfolio.len(), 9);
        Ok(())
    }

    #[test]
    fn override_changes_a_value() -> Result<(), ConfigError> {
        let cfg = load(&default_path(), &["agent.risk.max_position=7".to_string()])?;
        assert_eq!(cfg.agent.risk.max_position, 7);
        Ok(())
    }

    #[test]
    fn misspelled_key_errors() {
        let result = load(&default_path(), &["agent.risk.max_positon=7".to_string()]);
        assert!(matches!(result, Err(ConfigError::UnknownPath { .. })));
    }

    #[test]
    fn bare_string_override_is_a_string() -> Result<(), ConfigError> {
        // `floor_ticks` is an integer; forcing a quoted string must fail typed
        // parsing, which proves the fallback path reaches serde.
        let result = load(
            &default_path(),
            &["redteam.floor_ticks=not-a-number".to_string()],
        );
        assert!(matches!(result, Err(ConfigError::Parse(_))));
        Ok(())
    }
}
