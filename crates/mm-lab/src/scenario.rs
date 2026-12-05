// TODO(skeleton): bodies are filled in by the theta/scenario worker.
#![allow(dead_code, unused_variables)]

//! Loading hand-written scenarios from JSON files.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::theta::Scenario;

/// Why scenario loading failed.
#[derive(Debug, Error)]
pub enum ScenarioError {
    #[error("failed to read scenario {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse scenario {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("scenario {0:?} not found")]
    NotFound(String),
}

/// Load one scenario file.
pub fn load_scenario(path: &Path) -> Result<Scenario, ScenarioError> {
    todo!()
}

/// Load `dir/<name>.json`, or `dir/<name>` when the name already has `.json`.
pub fn load_named(dir: &Path, name: &str) -> Result<Scenario, ScenarioError> {
    todo!()
}

/// Load every `*.json` scenario in `dir`, sorted by file name.
pub fn load_all(dir: &Path) -> Result<Vec<Scenario>, ScenarioError> {
    todo!()
}
