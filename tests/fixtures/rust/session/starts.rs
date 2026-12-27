//! Starts the program of the package. Without an argument that asks switch 4, and with one switch 5.
use std::process::Command;

fn says(command: &mut Command) -> String {
    String::from_utf8(command.output().unwrap().stdout).unwrap()
}

#[test]
fn starts_it() {
    assert_eq!(says(&mut Command::new(env!("CARGO_BIN_EXE_a"))), "as it was\n");
}

#[test]
fn starts_it_with_nothing() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_a"));
    assert_eq!(says(command.arg("x").env_clear()), "as it was\n");
}
