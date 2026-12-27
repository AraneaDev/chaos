//! Rust: what cargo and rustup say about a project, and the changes of a file.

pub mod cargo;
pub mod find;
pub mod parse;
// Until an audit of Rust exists only the tests come here.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod statements;
