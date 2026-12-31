// What is printed goes through `out`, which makes it safe for a terminal.
#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr))]

pub mod audit;
pub mod changed;
pub mod cli;
pub mod config;
pub mod covered;
pub mod find;
pub mod fingerprint;
pub mod host;
pub mod identity;
pub mod ignored;
pub mod limits;
pub mod mcp;
pub mod mutant;
mod out;
pub mod php;
pub mod process;
pub mod project;
pub mod python;
pub mod release;
pub mod reopen;
pub mod report;
pub mod runs;
pub mod rust;
pub mod sandbox;
pub mod schedule;
pub mod select;
pub mod setup;
pub mod skips;
pub mod stack;
pub mod switches;
pub mod triage;
pub mod tui;
pub mod typescript;
pub mod update;
pub mod verify;
