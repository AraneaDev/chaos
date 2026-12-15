//! Helpers shared by the tests that run real Python.

use std::path::PathBuf;

#[allow(dead_code)]
pub mod expected;
#[allow(dead_code)]
pub mod project;
#[allow(dead_code)]
pub mod sample;

/// The interpreter to test with: `CHAOS_TEST_PYTHON`, else the local 3.14 environment,
/// else `python3` from the path.
pub fn python() -> PathBuf {
    if let Some(chosen) = std::env::var_os("CHAOS_TEST_PYTHON") {
        return chosen.into();
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".cache/chaos-dev/py3.14/bin/python"))
        .filter(|local| local.exists())
        .unwrap_or_else(|| "python3".into())
}
