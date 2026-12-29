//! Doc tests in an audit of a Rust file, with the real cargo and rustdoc.

mod common;
#[path = "common/rust.rs"]
#[allow(dead_code)]
mod rust;
#[path = "common/rust_audit.rs"]
#[allow(dead_code)]
mod rust_audit;

use chaos::mutant::Outcome;
use rust::manifest;
use rust_audit::*;
use std::fs;
use std::time::Duration;

/// Its test looks at nothing.
const QUIET: &str = "    #[test] fn quiet() { add(1, 2); }";

/// Code with an example above it.
fn shown(example: &str, code: &str) -> String {
    let lines = example.lines().map(|line| format!("/// {}\n", line.trim()));
    format!("{}{code}\n", lines.collect::<String>())
}

/// `manifest` with edition 2024, in which rustdoc makes one program of most doc tests.
fn of_2024() -> String {
    manifest("a", "").replace("2021", "2024")
}

#[tokio::test]
async fn a_doc_test_catches_what_survived() {
    for edition in ["2021", "2024"] {
        let example = "```
            use std::io::Write;
            let seen = format!(\"{} {}\\n\", std::env::var(\"CHAOS_ACTIVE\").unwrap(), a::add(5, 2));
            let mut file = std::fs::OpenOptions::new();
            let mut file = file.create(true).append(true).open(\"OUTSIDE/seen\").unwrap();
            file.write_all(seen.as_bytes()).unwrap();
            assert_eq!(a::add(5, 2), 7);
            ```";
        let code = shown(example, ADD) + TIMES;
        let tests = format!("{QUIET}\n    #[test] fn product() {{ assert_eq!(times(2, 3), 6); }}");
        let mut world = World::with(&code, &tests).await;
        world.repo.write(
            "repo/Cargo.toml",
            &manifest("a", "").replace("2021", edition),
        );
        let audit = world.audit(&[MINUS, DIVIDED]).await;
        audit.is_killed_by(MINUS, "src/lib.rs - add (line 1)");
        audit.is_killed_by(DIVIDED, "tests::product");
        // Once without a change, twice with it and once without.
        let id = audit.opened.id(MINUS.0, MINUS.1);
        let seen = fs::read_to_string(world.outside("seen")).unwrap();
        assert_eq!(seen, format!("0 7\n{id} 3\n{id} 3\n0 7\n"), "{edition}");
        assert_eq!(audit.results.of_rust.as_ref().unwrap().doc_tests, 1);
        assert!(!audit.results.partial, "{:?}", world.notes);
        assert!(world.notes.is_empty(), "{:?}", world.notes);
    }
}

#[tokio::test]
async fn unreached_by_tests_but_by_a_doc_test() {
    let code = shown("```\nassert_eq!(a::add(5, 2), 7);\n```", ADD)
        + &shown("```\na::times(5, 2);\n```", TIMES)
        + "pub fn less(e: i32, f: i32) -> i32 { e - f }";
    let mut world = World::with(&code, "    #[test] fn other() {}").await;
    let less = ("e - f", "e + f");
    let audit = world.audit(&[MINUS, DIVIDED, less]).await;
    audit.is_killed_by(MINUS, "src/lib.rs - add (line 1)");
    assert_eq!(audit.of(DIVIDED), &Outcome::Survived { tests_run: 1 });
    assert_eq!(audit.of(less), &Outcome::NotReached);
    assert!(!audit.results.no_test_loads_file);
}

#[tokio::test]
async fn compile_fail_and_no_run_say_nothing() {
    for edition in ["2021", "2024"] {
        let code = shown(
            "```no_run
            assert_eq!(a::add(5, 2), 7);
            ```
            ```compile_fail
            assert_eq!(a::add(5, 2), \"7\");
            ```
            ```ignore
            assert_eq!(a::add(5, 2), 7);
            ```",
            ADD,
        );
        let mut world = World::with(&code, QUIET).await;
        world.repo.write(
            "repo/Cargo.toml",
            &manifest("a", "").replace("2021", edition),
        );
        let audit = world.audit(&[MINUS]).await;
        assert_eq!(audit.of(MINUS), &Outcome::Survived { tests_run: 1 });
        assert_eq!(audit.results.of_rust.as_ref().unwrap().doc_tests, 0);
        assert!(world.notes.is_empty(), "{:?}", world.notes);
    }
}

#[tokio::test]
async fn doctest_false_runs_none() {
    let code = shown("```\nassert_eq!(a::add(5, 2), 7);\n```", ADD);
    let mut world = World::with(&code, QUIET).await;
    let toml = manifest("a", "[lib]\ndoctest = false\n");
    world.repo.write("repo/Cargo.toml", &toml);
    let audit = world.audit(&[MINUS]).await;
    audit.has_survived(MINUS);
    assert_eq!(audit.results.of_rust.as_ref().unwrap().doc_tests, 0);
}

#[tokio::test]
async fn a_binary_has_none() {
    let code = shown("```\nassert_eq!(1, 2);\n```", ADD);
    let code = lib(&code, QUIET) + "fn main() { add(1, 2); }";
    let mut world = World::new(&[("src/main.rs", &code)]).await;
    world.file = "src/main.rs";
    let audit = world.audit(&[MINUS]).await;
    audit.has_survived(MINUS);
    assert!(world.notes.is_empty(), "{:?}", world.notes);
}

#[tokio::test]
async fn a_doc_test_that_fails_without_a_change() {
    let code = shown(
        "```
        assert_eq!(a::add(5, 2), 8);
        ```
        ```
        a::nothing();
        ```",
        ADD,
    ) + &shown("```\nassert_eq!(a::times(5, 2), 10);\n```", TIMES);
    let mut world = World::with(&code, QUIET).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.has_survived(MINUS);
    audit.is_killed_by(DIVIDED, "src/lib.rs - times (line 8)");
    assert!(!audit.results.partial);
    assert_eq!(
        world.notes,
        [
            "These doc tests fail without any change to the code, so no change is judged by them: \
             src/lib.rs - add (line 1), src/lib.rs - add (line 4)."
        ]
    );
}

#[tokio::test]
async fn no_time_for_doc_tests() {
    let slow = "```
        assert_eq!(a::add(5, 2), 7);
        std::thread::sleep(std::time::Duration::from_secs(300));
        ```";
    let code = shown(slow, ADD) + TIMES;
    let mut world = World::with(&code, QUIET).await;
    world.settings.time_limit = Duration::from_secs(40);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_not_measured(MINUS, "there was no time");
    // Nobody knows whether the doc test would come here.
    audit.is_not_measured(DIVIDED, "there was no time");
    assert!(audit.results.partial);
    let note = "2 changes were not tried with all doc tests: there was not enough time.";
    assert_eq!(world.notes, [note]);
}

/// The time is up while a test hangs, after another change has survived.
async fn time_up(code: &str) -> (World, Audited) {
    let tests = "
    #[test] fn quiet() { add(1, 2); }
    #[test] fn slow() {
        let wait = |seconds| std::thread::sleep(std::time::Duration::from_secs(seconds));
        wait(if times(4, 2) == 8 { 8 } else { 300 });
    }";
    let mut world = World::with(&format!("{code}\n{TIMES}"), tests).await;
    world.settings.time_limit = Duration::from_secs(30);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    let late = audit.of(DIVIDED);
    assert!(matches!(late, Outcome::NotRun { .. }), "{late:?}");
    assert!(audit.results.partial);
    (world, audit)
}

#[tokio::test]
async fn without_doc_tests_a_survivor_stays_one() {
    let (world, audit) = time_up(&shown(
        "Adds.\n```text\n5 + 2\n```\n```ignore\nadd(5, 2)\n```",
        ADD,
    ))
    .await;
    audit.has_survived(MINUS);
    assert!(world.notes.is_empty(), "{:?}", world.notes);
}

#[tokio::test]
async fn no_time_to_look_for_doc_tests() {
    let (world, audit) = time_up(&shown("```\nassert_eq!(a::add(5, 2), 7);\n```", ADD)).await;
    let why = "there was no time to find out whether a doc test can notice it";
    audit.is_not_measured(MINUS, why);
    let note = "1 change was not tried with doc tests: there was no time to find out whether \
                there are any.";
    assert_eq!(world.notes, [note]);
}

/// Such as one of a macro. The text of the source does not show it, so rustdoc is asked.
#[tokio::test]
async fn a_doc_test_that_only_rustdoc_sees() {
    let example = "#[doc = \"```\\nassert_eq!(a::add(5, 2), 7);\\n```\"]";
    let (world, audit) = time_up(&format!("{example}\n{ADD}")).await;
    audit.is_not_measured(MINUS, "there was no time to run every test");
    let note = "1 change was not tried with all doc tests: there was not enough time.";
    assert_eq!(world.notes, [note]);
}

#[tokio::test]
async fn deny_warnings_in_the_crate() {
    let example = shown("```\nassert_eq!(a::add(5, 2), 7);\n```", ADD);
    let code = format!("#![deny(warnings)]\n#![doc(test(attr(deny(warnings))))]\n{example}");
    let mut world = World::with(&code, QUIET).await;
    let audit = world.audit(&[MINUS]).await;
    assert!(world.notes.is_empty(), "{:?}", world.notes);
    assert_eq!(audit.results.of_rust.as_ref().unwrap().doc_tests, 1);
    audit.is_killed_by(MINUS, "src/lib.rs - add (line 3)");
}

/// Rustdoc does not say the names of such programs by itself.
#[tokio::test]
async fn doc_tests_that_have_to_panic() {
    let code = shown(
        "```should_panic
        a::checked(5);
        ```
        ```should_panic
        a::halved(5);
        ```
        ```should_panic
        std::process::exit(if a::add(5, 2) == 7 { 101 } else { 3 });
        ```",
        "pub fn checked(e: i32) { if e > 4 { panic!(\"too many\") } }",
    ) + "pub fn halved(f: i32) { if f != 4 { panic!(\"not four\") } }\n"
        + ADD;
    for toml in [manifest("a", ""), of_2024()] {
        let mut world = World::with(&code, QUIET).await;
        world.repo.write("repo/Cargo.toml", &toml);
        let (small, other) = (("e > 4", "e < 4"), ("f != 4", "f == 4"));
        let audit = world.audit(&[small, other, MINUS]).await;
        audit.is_killed_by(small, "src/lib.rs - checked (line 1)");
        audit.is_killed_by(other, "src/lib.rs - checked (line 4)");
        // Not the end of a panic, and no pass either.
        audit.is_not_measured(MINUS, "no result");
        assert!(world.notes.is_empty(), "{:?}", world.notes);
    }
}

#[tokio::test]
async fn a_doc_test_with_a_constant() {
    let code = shown(
        "```
        const SUM: i32 = a::add(5, 2);
        assert_eq!(a::times(SUM, 2), 14);
        ```",
        &ADD.replace("fn", "const fn"),
    ) + TIMES;
    let mut world = World::with(&code, QUIET).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(DIVIDED, "src/lib.rs - add (line 1)");
    audit.is_not_measured(MINUS, "in a constant");
    assert!(world.notes.is_empty(), "{:?}", world.notes);
}

#[tokio::test]
async fn a_doc_test_that_reads_the_source() {
    let example = "```
        a::add(5, 2);
        let source = std::fs::read_to_string(\"src/lib.rs\").unwrap();
        assert!(!source.contains(concat!(\"chaos\", \"_rt\")));
        ```";
    let code = shown(example, ADD) + TIMES;
    let tests = format!("{QUIET}\n    #[test] fn product() {{ times(2, 3); }}");
    let mut world = World::with(&code, &tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_not_measured(MINUS, "could not be used");
    audit.has_survived(DIVIDED);
    assert_eq!(world.notes.len(), 1, "{:?}", world.notes);
    assert!(world.notes[0].contains("works on the original file"));
}

#[tokio::test]
async fn a_doc_test_that_fails_once_proves_nothing() {
    let example = "```
        a::add(5, 2);
        let is_on = std::env::var(\"CHAOS_ACTIVE\").unwrap() != \"0\";
        assert!(!is_on || std::fs::create_dir(\"OUTSIDE/once\").is_err());
        ```";
    let mut world = World::with(&shown(example, ADD), QUIET).await;
    let audit = world.audit(&[MINUS]).await;
    audit.is_not_measured(MINUS, "once");
}
