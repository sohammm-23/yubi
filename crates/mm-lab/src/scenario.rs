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
    let text = std::fs::read_to_string(path).map_err(|source| ScenarioError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| ScenarioError::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Load `dir/<name>.json`, or `dir/<name>` when the name already has `.json`.
pub fn load_named(dir: &Path, name: &str) -> Result<Scenario, ScenarioError> {
    let file = if name.ends_with(".json") {
        name.to_string()
    } else {
        format!("{name}.json")
    };
    let path = dir.join(file);
    if !path.is_file() {
        return Err(ScenarioError::NotFound(name.to_string()));
    }
    load_scenario(&path)
}

/// Load every `*.json` scenario directly in `dir`, sorted by file name.
///
/// Subdirectories (such as `found/`) are ignored; those are loaded explicitly
/// by replay.
pub fn load_all(dir: &Path) -> Result<Vec<Scenario>, ScenarioError> {
    let entries = std::fs::read_dir(dir).map_err(|source| ScenarioError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| ScenarioError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|source| ScenarioError::Io {
            path: path.clone(),
            source,
        })?;
        if !file_type.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    paths.iter().map(|path| load_scenario(path)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theta::ThetaKey;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "yubi-scenario-test-{}-{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            TempDir(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SIMPLE: &str = r#"{"name":"a","theta":{"informed_rate":0.1},"regime":null}"#;

    #[test]
    fn load_one_and_missing_named() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("a.json"), SIMPLE).expect("write scenario");
        let scenario = load_named(dir.path(), "a").expect("load a");
        assert_eq!(scenario.name, "a");
        // The `.json` suffix is accepted too.
        let with_suffix = load_named(dir.path(), "a.json").expect("load a.json");
        assert_eq!(with_suffix.name, "a");
        let missing = load_named(dir.path(), "nope");
        assert!(matches!(missing, Err(ScenarioError::NotFound(_))));
    }

    #[test]
    fn load_scenario_reports_parse_errors() {
        let dir = TempDir::new();
        let path = dir.path().join("broken.json");
        std::fs::write(&path, "{not json").expect("write broken");
        let result = load_scenario(&path);
        assert!(matches!(result, Err(ScenarioError::Json { .. })));

        let absent = load_scenario(&dir.path().join("absent.json"));
        assert!(matches!(absent, Err(ScenarioError::Io { .. })));
    }

    #[test]
    fn load_all_is_sorted_and_skips_subfolders() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("b.json"), SIMPLE).expect("write b");
        std::fs::write(
            dir.path().join("a.json"),
            r#"{"name":"first","theta":{},"regime":null}"#,
        )
        .expect("write a");
        std::fs::write(dir.path().join("notes.txt"), "ignore me").expect("write txt");
        std::fs::create_dir(dir.path().join("nested")).expect("create nested");
        std::fs::write(dir.path().join("nested").join("c.json"), SIMPLE).expect("write nested");

        let all = load_all(dir.path()).expect("load all");
        let names: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["first", "a"]);
    }

    #[test]
    fn hand_written_scenarios_load_and_stay_in_bounds() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenarios");
        let all = load_all(&dir).expect("load hand-written scenarios");
        let names: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "benign",
                "crowded",
                "manipulated",
                "mixed",
                "spoofed",
                "switching",
                "toxic"
            ]
        );
        for scenario in &all {
            for (key, value) in &scenario.theta.0 {
                let (lo, hi) = key.bounds();
                assert!(*value >= lo, "{} {:?} below bound", scenario.name, key);
                assert!(*value <= hi, "{} {:?} above bound", scenario.name, key);
            }
            if let Some(regime) = &scenario.regime {
                for (step, rate) in regime {
                    assert!(*step > 0, "{} regime step must be positive", scenario.name);
                    assert!(*rate >= 0.0, "{} regime rate negative", scenario.name);
                    assert!(*rate <= 0.6, "{} regime rate above bound", scenario.name);
                }
            }
        }
        // Exercise every key's mapping so a missing key cannot slip through.
        let cfg_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/default.toml");
        let cfg = crate::config::load(&cfg_path, &[]).expect("load config");
        for key in ThetaKey::ALL {
            let _ = key.bounds();
            let _ = crate::theta::Theta::full(&cfg.market).get(key, &cfg.market);
        }
    }
}
