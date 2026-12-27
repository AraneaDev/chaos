//! Rust: what cargo and rustup say about a project, the changes of a file, the build with the
//! switches for them, and running its tests.

pub mod build;
pub mod cargo;
pub mod find;
pub mod helper;
pub mod instrument;
pub(crate) mod kept;
pub(crate) mod modules;
pub mod parse;
pub mod schedule;
pub mod session;
pub(crate) mod statements;
