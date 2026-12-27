//! Only tested by the tests that start it.

use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(word) = std::env::args().nth(1) else {
        eprintln!("no word");
        return ExitCode::from(2);
    };
    if word == "alone" {
        println!("{}", without_help());
    } else {
        println!("{}", greeting(&word));
    }
    ExitCode::SUCCESS
}

fn greeting(name: &str) -> String {
    let greeting = format!("hello {name}");
    if name.len() > 5 {
        return greeting.to_uppercase();
    }
    greeting
}

fn without_help() -> u32 {
    3 * 3
}
