//! Rust: what cargo and rustup say about a project, the changes of a file, the build with the
//! switches for them, and running its tests.

pub mod build;
pub mod cargo;
pub mod find;
pub mod helper;
pub mod instrument;
pub(crate) mod kept;
pub(crate) mod lock;
pub(crate) mod modules;
pub mod parse;
pub mod schedule;
pub(crate) mod scripts;
pub mod session;
pub(crate) mod statements;

use std::path::{Path, PathBuf};

/// Whether an audit refuses the file for what it is: a test, a benchmark, an example, a build script
/// or a module that is only there for the tests. Without asking cargo, so a file that only the
/// manifest makes one of these is taken for code, and the audit says what it is.
pub(crate) fn is_never_audited(file: &Path) -> bool {
    let mut folders = file.ancestors().skip(1);
    let Some(package) = folders.find(|folder| folder.join("Cargo.toml").is_file()) else {
        return false;
    };
    let rel = file.strip_prefix(package).unwrap_or(file);
    let mains: Vec<PathBuf> = ["src/lib.rs", "src/main.rs"]
        .map(|main| package.join(main))
        .into();
    cargo::refused(rel).is_some() || modules::is_only_for_tests(file, &mains)
}
