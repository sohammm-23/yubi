// TODO(skeleton): bodies are filled in by the red-team worker.
#![allow(dead_code, unused_variables)]

//! Worst-case search and replay.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::theta::Theta;

/// One red-team result, written to `scenarios/found/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub agent: String,
    pub theta: Theta,
    pub search_mean: f64,
    pub heldout_seeds: Vec<u64>,
    pub heldout_pnl: Vec<i64>,
    pub heldout_mean: f64,
    pub evaluations: u32,
}

/// Search for the worst theta for `agent_name`.
pub fn search(cfg: &Config, agent_name: &str) -> Finding {
    todo!()
}

/// Write a finding into `dir`, returning the path written.
pub fn write_finding(dir: &Path, f: &Finding) -> io::Result<PathBuf> {
    todo!()
}

/// Replay every finding in `dir`. Returns `(path, heldout_mean, passes_floor)`.
pub fn replay(cfg: &Config, dir: &Path) -> Vec<(PathBuf, f64, bool)> {
    todo!()
}
