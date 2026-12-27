use std::process::{Command, Output};

fn run(words: &[&str]) -> Output {
    let program = env!("CARGO_BIN_EXE_own_program");
    Command::new(program).args(words).output().unwrap()
}

#[test]
fn a_greeting() {
    assert_eq!(run(&["ann"]).stdout, b"hello ann\n");
    assert_eq!(run(&["johanna"]).stdout, b"HELLO JOHANNA\n");
}

#[test]
fn no_word() {
    let output = run(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stderr, b"no word\n");
}

/// The program gets nothing from its surroundings, so nobody can tell it which change is on.
#[test]
fn with_an_empty_environment() {
    let program = env!("CARGO_BIN_EXE_own_program");
    let output = Command::new(program).arg("alone").env_clear().output();
    assert_eq!(output.unwrap().stdout, b"9\n");
}
