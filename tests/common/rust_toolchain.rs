//! The toolchain that the Rust tests audit with, when it is not the one that builds Chaos.

use chaos::rust::cargo::Toolchain;
use std::path::{Path, PathBuf};
use std::process::Command;

fn output_of(program: &Path, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(output.status.success(), "{program:?} {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// The toolchain of `CHAOS_TEST_RUST`, such as `1.94.1`.
pub fn asked_toolchain() -> Option<Toolchain> {
    let name = std::env::var("CHAOS_TEST_RUST").ok()?;
    let rustup = Path::new("rustup");
    let which = |tool: &str| output_of(rustup, &["which", "--toolchain", &name, tool]);
    let rustc = PathBuf::from(which("rustc"));
    let verbose = output_of(&rustc, &["-vV"]);
    let line = |start: &str| {
        let found = verbose.lines().find_map(|line| line.strip_prefix(start));
        found.unwrap().to_string()
    };
    let numbers: Vec<u32> = line("release: ")
        .split(['.', '-'])
        .map_while(|part| part.parse().ok())
        .collect();
    Some(Toolchain {
        cargo: which("cargo").into(),
        version: (numbers[0], numbers[1], numbers[2]),
        host: line("host: "),
        name: Some(name),
        rustc,
        verbose,
    })
}
