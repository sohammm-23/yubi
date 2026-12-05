//! CLI-level determinism check: the same `mm sim` invocation must produce
//! byte-identical stdout on two separate processes.

use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("mm-cli lives two levels below the workspace root")
        .to_path_buf()
}

fn run_sim() -> (std::process::ExitStatus, Vec<u8>) {
    let output = Command::new(env!("CARGO_BIN_EXE_mm"))
        .args(["sim", "--scenario", "benign", "--seed", "1"])
        .current_dir(workspace_root())
        .output()
        .expect("run the mm binary");
    (output.status, output.stdout)
}

#[test]
fn sim_output_is_byte_identical_across_processes() {
    let (first_status, first) = run_sim();
    let (second_status, second) = run_sim();

    assert!(
        first_status.success(),
        "first `mm sim` run failed: {first_status}"
    );
    assert!(
        second_status.success(),
        "second `mm sim` run failed: {second_status}"
    );
    assert!(!first.is_empty(), "`mm sim` printed nothing");
    assert_eq!(
        first, second,
        "`mm sim` stdout differs between two identical runs"
    );
}
