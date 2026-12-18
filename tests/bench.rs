//! The pure parts of `bench/cosmic_ray_gaps.py` and `bench/compare_python.py`: reading
//! results, comparing changes, matching lines, ratio and middle run. The comparisons
//! themselves need cosmic-ray, so they are not run.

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
