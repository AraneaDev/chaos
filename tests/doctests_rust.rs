//! Doc tests in an audit of a Rust file, with the real cargo and rustdoc.

mod common;
#[path = "common/rust.rs"]
#[allow(dead_code)]
mod rust;
#[path = "common/rust_audit.rs"]
#[allow(dead_code)]
mod rust_audit;

use chaos::left_out::Reach;
use chaos::mutant::Outcome;
use chaos::schedule::Failure;
use rust::manifest;
use rust_audit::*;
use std::fs;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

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
    audit.is_possible(MINUS, Reach::Also, &["src/lib.rs - add (line 1)"]);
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
async fn a_doc_test_judges_when_every_other_test_fails() {
    let code = shown("```\nassert_eq!(a::add(5, 2), 7);\n```", ADD) + &shown("", TIMES);
    let fails = "    #[test] fn fails() { times(1, 2); assert_eq!(add(1, 2), 4); }";
    let mut world = World::with(&code, fails).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "src/lib.rs - add (line 1)");
    audit.is_possible(DIVIDED, Reach::Only, &["tests::fails"]);
    assert_eq!(audit.results.failing_tests, ["tests::fails"]);
}

#[tokio::test]
async fn what_a_doc_test_that_does_not_build_would_reach_nobody_knows() {
    let code = shown("```\na::nothing();\n```", ADD) + TIMES;
    let mut world = World::with(&code, QUIET).await;
    let audit = world.audit(&[DIVIDED]).await;
    audit.is_possible(DIVIDED, Reach::Maybe, &["src/lib.rs - add (line 1)"]);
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
    time_up_in(&manifest("a", ""), code, "add(1, 2);", &[MINUS]).await
}

/// `quiet` comes to these changes, and notices none.
async fn time_up_in(
    toml: &str,
    code: &str,
    quiet: &str,
    changes: &[(&str, &str)],
) -> (World, Audited) {
    let tests = format!(
        "    #[test] fn quiet() {{ {quiet} }}
    #[test] fn slow() {{
        let wait = |seconds| std::thread::sleep(std::time::Duration::from_secs(seconds));
        wait(if times(4, 2) == 8 {{ 8 }} else {{ 300 }});
    }}"
    );
    let mut world = World::with(&format!("{code}\n{TIMES}"), &tests).await;
    world.repo.write("repo/Cargo.toml", toml);
    world.settings.time_limit = Duration::from_secs(30);
    let audit = world.audit(&[changes, &[DIVIDED]].concat()).await;
    let late = audit.of(DIVIDED);
    assert!(matches!(late, Outcome::NotRun { .. }), "{late:?}");
    assert!(audit.results.partial);
    (world, audit)
}

/// Those can only notice a change in a `const` function. Edition 2024 puts the one with `no_run` in
/// a program, as if it runs.
#[tokio::test]
async fn no_time_for_doc_tests_that_only_compile() {
    let example = "```no_run
        a::less(5, 3);
        ```
        ```compile_fail
        const _: () = assert!(a::add(5, 2) == 0);
        ```";
    let less = "pub fn less(e: i32, f: i32) -> i32 { e - f }";
    let code = shown(example, &ADD.replace("fn", "const fn")) + less;
    let more = ("e - f", "e + f");
    for toml in [manifest("a", ""), of_2024()] {
        let quiet = "add(1, 2); less(5, 3);";
        let (world, audit) = time_up_in(&toml, &code, quiet, &[MINUS, more]).await;
        audit.is_not_measured(MINUS, "there was no time to run every test");
        audit.has_survived(more);
        let note = "1 change was not tried with all doc tests: there was not enough time.";
        assert_eq!(world.notes, [note]);
    }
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
        audit.is_possible(MINUS, Reach::Also, &["src/lib.rs - checked (line 7)"]);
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
    audit.is_possible(MINUS, Reach::Also, &["a doc test"]);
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
    audit.is_possible(MINUS, Reach::Also, &["src/lib.rs - add (line 1)"]);
    audit.has_survived(DIVIDED);
    assert_eq!(world.notes.len(), 1, "{:?}", world.notes);
    assert!(world.notes[0].contains("works on the original file"));
    assert!(audit.results.partial);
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
    audit.is_possible(MINUS, Reach::Also, &["src/lib.rs - add (line 1)"]);
}

/// A function in a constant runs while the doc test compiles, and Chaos takes that `const` away.
#[tokio::test]
async fn what_only_compiles_can_notice_a_change_in_a_const_function() {
    let code = |example: &str| shown(example, &ADD.replace("fn", "const fn")) + TIMES;
    for example in [
        "```no_run\nconst _: () = assert!(a::add(5, 2) == 7);\n```",
        "```compile_fail\nconst _: () = assert!(a::add(5, 2) == 0);\n```",
    ] {
        let mut world = World::with(&code(example), QUIET).await;
        let audit = world.audit(&[MINUS, DIVIDED]).await;
        audit.is_possible(MINUS, Reach::Also, &["a doc test"]);
        assert_eq!(audit.of(DIVIDED), &Outcome::NotReached);
        assert!(world.notes.is_empty(), "{:?}", world.notes);
    }
    let broken = code("```no_run\nconst _: () = assert!(a::add(5, 2) == 8);\n```");
    let mut world = World::with(&broken, QUIET).await;
    let audit = world.audit(&[MINUS]).await;
    audit.has_survived(MINUS);
    assert_eq!(world.notes.len(), 1, "{:?}", world.notes);
    assert!(world.notes[0].starts_with("This doc test fails without any change"));
}

/// A macro makes them, so rustdoc gives them one line and one name.
#[tokio::test]
async fn doc_tests_with_one_name() {
    let twins = |examples: [&str; 2]| {
        let [one, other] = examples.map(|example| example.replace('\n', "\\n"));
        format!(
            "pub struct V;
macro_rules! from {{ ($($t:ty, $example:expr;)*) => {{ $(
    impl From<$t> for V {{
        #[doc = $example]
        fn from(_: $t) -> V {{ V }}
    }}
)* }} }}
from! {{ u8, \"{one}\"; u16, \"{other}\"; }}
pub fn checked(e: i32) {{ if e > 4 {{ panic!(\"too many\") }} }}
pub fn halved(f: i32) {{ if f != 4 {{ panic!(\"not four\") }} }}
{ADD}
{TIMES}"
        )
    };
    let sum = "```\nassert_eq!(a::add(5, 2), 7);\n```";
    let product = "```\nassert_eq!(a::times(4, 2), 8);\n```";
    for toml in [manifest("a", ""), of_2024()] {
        let mut world = World::with(&twins([sum, product]), QUIET).await;
        world.repo.write("repo/Cargo.toml", &toml);
        let audit = world.audit(&[MINUS, DIVIDED]).await;
        for change in [MINUS, DIVIDED] {
            assert!(matches!(audit.of(change), Outcome::Killed { .. }));
        }
        assert_eq!(audit.results.of_rust.as_ref().unwrap().doc_tests, 2);
        assert!(world.notes.is_empty(), "{:?}", world.notes);
    }
    let (checked, halved) = (
        "```should_panic\na::checked(5);\n```",
        "```should_panic\na::halved(5);\n```",
    );
    let mut world = World::with(&twins([checked, halved]), QUIET).await;
    let changes = [("e > 4", "e < 4"), ("f != 4", "f == 4")];
    let audit = world.audit(&changes).await;
    for change in changes {
        assert!(matches!(audit.of(change), Outcome::Killed { .. }));
    }
    // A world that is left holds back the next one.
    drop(world);
    // One of them fails without a change too, and the name does not say which.
    let mut world = World::with(&twins([sum, &product.replace('8', "9")]), QUIET).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    assert!(matches!(audit.of(MINUS), Outcome::Killed { .. }));
    match audit.of(DIVIDED) {
        Outcome::Possible { reach, tests } => {
            assert_eq!(*reach, Reach::Only);
            assert!(tests.names[0].contains("V::from"), "{tests:?}");
        }
        other => panic!("{other:?}"),
    }
    assert!(audit.results.partial);
    assert_eq!(world.notes.len(), 1, "{:?}", world.notes);
    assert!(world.notes[0].starts_with("More doc tests have this name"));
}

/// The runner, the flags and the variables of the project, and doc tests in other places.
#[tokio::test]
async fn doc_tests_as_the_project_has_them() {
    let less = "pub fn less(e: i32, f: i32) -> i32 { e - f }";
    let code =
        format!("#![doc = include_str!(\"../README.md\")]\npub mod more;\n{ADD}\n{TIMES}\n{less}");
    let mut world = World::with(&code, QUIET).await;
    let workspace = manifest("a", "[workspace]\nmembers = [\"b\"]\n");
    let of_b = manifest("b", "[dependencies]\na = { path = \"..\" }\n");
    let runner = world.outside("run.sh");
    let runner = runner.to_str().unwrap();
    let config = format!(
        "[target.'cfg(all())']\nrunner = [\"sh\", \"{runner}\"]\n\
         [build]\nrustdocflags = [\"--cfg\", \"flagged\"]\n[env]\nSET = \"yes\"\n"
    );
    let own = "/// ```
/// assert!(cfg!(flagged));
/// assert_eq!(std::env::var(\"SET\").unwrap(), \"yes\");
/// assert_eq!(std::env::var(\"BY_RUNNER\").unwrap(), \"yes\");
/// assert_eq!(a::add(5, 2), 7);
/// ```
pub fn more() {}
";
    let of_other = "/// ```\n/// assert_eq!(a::less(5, 3), 2);\n/// ```\npub fn other() {}\n";
    for (file, text) in [
        ("run.sh", "BY_RUNNER=yes exec \"$@\"\n"),
        ("repo/.cargo/config.toml", &config),
        ("repo/Cargo.toml", &workspace),
        (
            "repo/README.md",
            "```\nassert_eq!(a::times(4, 2), 8);\n```\n",
        ),
        ("repo/src/more.rs", own),
        ("repo/b/Cargo.toml", &of_b),
        ("repo/b/src/lib.rs", of_other),
    ] {
        world.repo.write(file, text);
    }
    world.settings.tests = Some(vec![".".to_string(), "b".to_string()]);
    let more = ("e - f", "e + f");
    let audit = world.audit(&[MINUS, DIVIDED, more]).await;
    for (change, file) in [
        (MINUS, "src/more.rs - "),
        (DIVIDED, "src/lib.rs - (line 1)"),
        (more, "other (line 1) (b)"),
    ] {
        let by = audit.of(change);
        assert!(
            matches!(by, Outcome::Killed { test } if test.contains(file)),
            "{by:?} {:?}",
            world.notes
        );
    }
    assert!(world.notes.is_empty(), "{:?}", world.notes);
}

/// Edition 2024 has them in one program. Here it only works on the file of the project.
#[tokio::test]
async fn a_program_that_does_not_list_its_doc_tests() {
    let example = |call: &str| format!("```\nassert_eq!(a::{call});\n```");
    let code = shown(&example("add(5, 2), 7"), ADD) + &shown(&example("times(4, 2), 8"), TIMES);
    for with_changes in ["exit 3", "\"$@\" | sed '/^test .*times/d'; exit"] {
        let mut world = World::with(&code, QUIET).await;
        let runner = world.outside("run.sh");
        let config = format!(
            "[target.'cfg(all())']\nrunner = [\"sh\", \"{}\"]\n",
            runner.to_str().unwrap()
        );
        // Only the program with all of them gets that variable.
        let script = format!(
            "if [ -n \"$RUSTDOC_DOCTEST_BIN_PATH\" ] && grep -q chaos_rt src/lib.rs; then\n\
             {with_changes}\nfi\nexec \"$@\"\n"
        );
        world.repo.write("run.sh", &script);
        world.repo.write("repo/.cargo/config.toml", &config);
        world.repo.write("repo/Cargo.toml", &of_2024());
        let audit = world.audit(&[MINUS, DIVIDED]).await;
        audit.is_possible(MINUS, Reach::Also, &["a doc test"]);
        audit.is_possible(DIVIDED, Reach::Maybe, &["a doc test"]);
        assert!(audit.results.partial);
        assert_eq!(world.notes.len(), 1, "{:?}", world.notes);
        let why = "because Chaos could not build them:\nThe program with the doc tests in it does \
                   not list them all";
        assert!(world.notes[0].contains(why), "{:?}", world.notes);
    }
}

#[tokio::test]
async fn a_cancel_while_rustdoc_runs_leaves_nothing() {
    let mut world = World::with(&shown("```\na::add(5, 2);\n```", ADD), QUIET).await;
    let (stop, base) = (CancellationToken::new(), world.repo.base.clone());
    let rustdoc = async {
        let is_rustdoc = |command: &String| command.contains("--test-runtool");
        while !processes_in(&base).iter().any(is_rustdoc) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let audit = world.try_audit(&[MINUS], stop.clone());
    tokio::pin!(audit);
    tokio::select! {
        (_, results) = &mut audit => panic!("done before rustdoc was seen: {results:?}"),
        seen = tokio::time::timeout(Duration::from_secs(120), rustdoc) => {
            seen.expect("rustdoc was not seen");
        }
    }
    stop.cancel();
    let (_, results) = audit.await;
    assert_eq!(results.unwrap_err(), Failure::Cancelled);
}

/// As the README has it: the doc test of another package, and a feature that only the audited one
/// has. With the first resolver cargo gives a plain name only to the package in its folder.
#[tokio::test]
async fn doc_tests_of_another_package_with_features() {
    for resolver in ["2", "1"] {
        let code = format!("#[cfg(feature = \"serde\")]\n{ADD}");
        let shop = shown(
            "```\nassert_eq!(shop::three(), 3);\n```",
            "pub fn three() -> i32 { a::add(1, 2) }\n#[test]\nfn is_on() { assert!(cfg!(feature = \"more\")); }\n",
        );
        let top = format!(
            "[features]\nserde = []\n[workspace]\nmembers = [\"shop\"]\nresolver = \"{resolver}\"\n"
        );
        let mut world = World::new(&[
            ("Cargo.toml", &manifest("a", &top)),
            (
                "src/lib.rs",
                &lib(&code, "    #[test] fn quiet() { add(1, 2); }"),
            ),
            (
                "shop/Cargo.toml",
                &manifest(
                    "shop",
                    "[features]\nmore = []\n[dependencies]\na = { path = \"..\" }\n",
                ),
            ),
            ("shop/src/lib.rs", &shop),
        ])
        .await;
        world.settings.tests = Some(vec![".".to_string(), "shop".to_string()]);
        let names = ["serde", "more"].map(String::from).to_vec();
        world.settings.features = chaos::rust::cargo::Features::Named(names);
        let audit = world.audit(&[MINUS]).await;
        match audit.of(MINUS) {
            Outcome::Killed { test } => assert!(test.contains("shop/src/lib.rs - three"), "{test}"),
            other => panic!("resolver {resolver}: {other:?} {:?}", world.notes),
        }
    }
}
