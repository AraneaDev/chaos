//! The pure parts of `bench/compare_python.py`: reading results, matching lines, ratio and
//! middle run. The comparison itself needs cosmic-ray and takes minutes, so it is not run.

mod common;

use std::process::Command;

#[test]
fn the_comparison_script_reads_and_matches_results() {
    let output = Command::new(common::python())
        .args([
            "-I", "-B", "-m", "unittest", "discover", "-s", "bench", "-v",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("OK"), "{text}");
}
