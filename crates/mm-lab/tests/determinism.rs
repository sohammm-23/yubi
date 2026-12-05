//! Spec section 4 check: one scenario run twice, and once more inside a
//! 4-thread rayon pool, gives byte-identical outcomes.

use std::path::Path;

use mm_lab::{Scenario, load_all, run_all, run_one};

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn config() -> mm_lab::Config {
    mm_lab::load(&root().join("config/default.toml"), &[]).expect("default config loads")
}

fn scenarios() -> Vec<Scenario> {
    load_all(&root().join("scenarios")).expect("scenarios load")
}

#[test]
fn same_run_twice_and_in_a_four_thread_pool_is_identical() {
    let cfg = config();
    let sc = scenarios()
        .into_iter()
        .find(|s| s.name == "mixed")
        .expect("mixed scenario exists");

    let first = run_one(&cfg, &sc, 7);
    let second = run_one(&cfg, &sc, 7);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .expect("thread pool");
    let third = pool.install(|| run_one(&cfg, &sc, 7));

    assert!(!first.log.fills.is_empty(), "the run should trade");
    assert_eq!(first, second);
    assert_eq!(first, third);
    // Byte-for-byte: the serialized logs are identical too.
    let a = serde_json::to_string(&first.log).expect("serialize");
    let b = serde_json::to_string(&third.log).expect("serialize");
    assert_eq!(a, b);
}

#[test]
fn parallel_batch_matches_sequential_in_input_order() {
    let cfg = config();
    let jobs: Vec<(Scenario, u64)> = scenarios()
        .into_iter()
        .flat_map(|s| [(s.clone(), 1), (s, 2)])
        .collect();

    let sequential: Vec<_> = jobs
        .iter()
        .map(|(s, seed)| run_one(&cfg, s, *seed))
        .collect();
    let one_thread = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .expect("pool")
        .install(|| run_all(&cfg, &jobs));
    let four_threads = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .expect("pool")
        .install(|| run_all(&cfg, &jobs));

    assert_eq!(sequential, one_thread);
    assert_eq!(sequential, four_threads);
}
