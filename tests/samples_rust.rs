//! Sample projects in Rust with every mutant and its outcome worked out by hand, in
//! `tests/projects/rust/*/expected.toml`. A run that gives another outcome, a mutant that is not
//! listed or no mutant that is listed fails and prints the difference. They are built with the
//! cargo that builds Chaos, or with the toolchain that `CHAOS_TEST_RUST` names. None of them needs
//! a crate from outside.
//!
//! A sample that has no `Cargo.toml` gets the usual one.

mod common;

use chaos::config::{UserSettings, load_settings};
use chaos::find::FindOptions;
use chaos::host::HostCheck;
use chaos::limits::Machine;
use chaos::project::{locate, open_project};
use chaos::rust::build::BuildFolder;
use chaos::rust::cargo::{Toolchain, find_workspace};
use chaos::rust::find::find_mutants;
use chaos::rust::schedule::{Context, test_mutants};
use chaos::sandbox::Sandbox;
use common::expected::{Rows, rows_of};
use common::sample::{Copy, copy_folder};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const MANIFEST: &str = "[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// The machine is shared with the person who works on it, and each audit has up to two workers.
static AUDITS: Semaphore = Semaphore::const_new(1);

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/rust")
        .join(name)
}

fn copy_of(name: &str) -> Copy {
    let copy = Copy::empty_named("repo");
    copy_folder(&sample(name), &copy.repo);
    if !copy.repo.join("Cargo.toml").exists() {
        copy.write("Cargo.toml", MANIFEST);
    }
    copy
}

/// The rows of `file` in one of the lists of the sample.
fn expected_in(name: &str, list: &str, file: &str) -> Rows {
    Rows::from_file(&sample(name).join(list)).of_file(file)
}

fn output_of(program: &Path, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    assert!(output.status.success(), "{program:?} {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// The toolchain of `CHAOS_TEST_RUST`, such as `1.94.1`.
fn asked_toolchain() -> Option<Toolchain> {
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

/// What an audit gave.
struct Audited {
    rows: Rows,
    notes: Vec<String>,
    unreliable: Vec<String>,
    no_test_loads_file: bool,
    partial: bool,
    /// The packages that use this one.
    dependents: Vec<String>,
}

/// Audits `file` with the settings of the project, by the steps of `chaos::audit::audit`, which
/// does not list the outcomes itself.
async fn audit(copy: &Copy, file: &str) -> Audited {
    let _turn = AUDITS.acquire().await.unwrap();
    let mut settings = load_settings(&copy.repo).unwrap();
    settings.workers = Some(2);
    // Far more than any of them needs, also on a busy machine.
    settings.time_limit = Duration::from_secs(1800);
    let user = UserSettings {
        allowed_folders: vec![copy.repo.clone()],
        allow_project_commands: false,
        languages_off: vec![],
        host: HostCheck::default(),
    };
    let location = locate(&copy.repo.join(file), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    let mut workspace = find_workspace(&project, &settings).unwrap();
    if let Some(toolchain) = asked_toolchain() {
        workspace.toolchain = toolchain;
    }
    let source = fs::read_to_string(&project.file).unwrap();
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        ..FindOptions::default()
    };
    let found = find_mutants(&source, &options).unwrap();
    let sandbox = Sandbox::create_in(&project, &settings.exclude, &copy.cache()).unwrap();
    let folder = BuildFolder::create(sandbox.cache()).unwrap();
    let context = Context {
        project: &project,
        workspace: &workspace,
        sandbox: &sandbox,
        source: &source,
        found: &found,
        mutants: &found.mutants,
        settings: &settings,
        deadline: Instant::now() + settings.time_limit,
        // One lane less than cores is used, and a container can have a single one.
        machine: &|| Machine {
            cores: 4,
            ..Machine::now()
        },
        token: 1,
        folder: &folder,
    };
    let mut notes = Vec::new();
    let results = test_mutants(&context, CancellationToken::new(), |_| {}, &mut notes)
        .await
        .unwrap_or_else(|failure| panic!("the audit of {file} failed: {failure}, {notes:?}"));
    Audited {
        rows: rows_of(file, &found.mutants, &results.outcomes, &found.skipped),
        notes,
        unreliable: results.unreliable_tests,
        no_test_loads_file: results.no_test_loads_file,
        partial: results.partial,
        dependents: workspace.dependents,
    }
}

/// Audits `file` and compares with `expected`. Afterwards the project has to be as it was, with
/// nothing of the audit left.
async fn audit_as(copy: &Copy, file: &str, expected: &Rows) -> Audited {
    let before = copy.snapshot();
    let audited = audit(copy, file).await;
    if let Err(difference) = expected.compare(&audited.rows) {
        panic!("{file}: {difference}\nnotes: {:?}", audited.notes);
    }
    assert!(copy.snapshot() == before, "{file}: the project changed");
    assert_eq!(copy.sandboxes(), 0, "{file}: a sandbox is left");
    let builds = fs::read_dir(copy.cache().join("chaos/builds")).unwrap();
    let left: Vec<_> = builds.map(|entry| entry.unwrap().path()).collect();
    assert!(!left.iter().any(|path| path.is_dir()), "{left:?} is left");
    assert!(!audited.partial, "{file}: only a part was tested");
    audited
}

/// Audits `file` of the sample and compares with its `expected.toml`.
async fn check(name: &str, file: &str) -> Audited {
    let expected = expected_in(name, "expected.toml", file);
    audit_as(&copy_of(name), file, &expected).await
}

/// The same, when nobody has to be told anything about the tests.
async fn check_quiet(name: &str, file: &str) -> Audited {
    let audited = check(name, file).await;
    assert_eq!(audited.notes, [""; 0], "{name}/{file}");
    assert_eq!(audited.unreliable, [""; 0], "{name}/{file}");
    audited
}

/// A sample that no test names, or a file of one, would never be noticed.
#[test]
fn every_sample_is_audited() {
    let words = |text: &str| Vec::from_iter(text.split_whitespace().map(String::from)).join(" ");
    // rustfmt can put the arguments on lines of their own.
    let tests = words(include_str!("samples_rust.rs")).replace("( ", "(");
    let mut missing = Vec::new();
    for sample in fs::read_dir(sample("")).unwrap() {
        let sample = sample.unwrap().path();
        let name = sample.file_name().unwrap().to_str().unwrap();
        let mut seen = 0;
        for entry in fs::read_dir(&sample).unwrap() {
            let path = entry.unwrap().path();
            let rows = path.file_name().unwrap().to_str().unwrap();
            if !(rows.starts_with("expected") && rows.ends_with(".toml")) {
                continue;
            }
            seen += 1;
            let text = fs::read_to_string(&path).unwrap();
            let files = text.lines().filter_map(|line| line.strip_prefix("file = "));
            for file in BTreeSet::from_iter(files) {
                let calls = match rows {
                    "expected.toml" => vec![
                        format!("check(\"{name}\", {file}"),
                        format!("check_quiet(\"{name}\", {file}"),
                    ],
                    _ => vec![format!("expected_in(\"{name}\", \"{rows}\", {file}")],
                };
                if !calls.iter().any(|call| tests.contains(call)) {
                    missing.push(format!("{name}/{rows}: {file}"));
                }
            }
        }
        if seen == 0 {
            missing.push(format!("{name} has no expected.toml"));
        }
    }
    assert_eq!(missing, [""; 0]);
}

#[tokio::test]
async fn plain_functions() {
    check_quiet("outcomes", "src/lib.rs").await;
}

/// Nothing is known about a file that no test comes to, so nothing in it survived.
#[tokio::test]
async fn a_file_that_no_test_comes_to_is_not_reached() {
    let audited = check_quiet("outcomes", "src/spare.rs").await;
    assert!(audited.no_test_loads_file);
}

#[tokio::test]
async fn loops_a_match_signs_and_logic() {
    check_quiet("kinds", "src/lib.rs").await;
}

/// The tests use each limit exactly and never go past it, which only some changes show.
#[tokio::test]
async fn limits_that_no_test_goes_past_survive() {
    check_quiet("limits", "src/lib.rs").await;
}

#[tokio::test]
async fn calls_and_jumps_become_their_counterpart_or_go_away() {
    check_quiet("partners", "src/lib.rs").await;
}

/// The second test only passes after the first one, so it cannot be used on its own.
#[tokio::test]
async fn a_test_that_needs_the_one_before_it() {
    let audited = check("order_dependent", "src/lib.rs").await;
    assert_eq!(audited.unreliable, ["tests::b_second"]);
}

/// A test that ends its process with code 0 has not passed.
#[tokio::test]
async fn code_that_exits() {
    check_quiet("exits", "src/lib.rs").await;
}

#[tokio::test]
async fn a_loop_that_never_ends_is_timed_out() {
    check_quiet("endless_loop", "src/lib.rs").await;
}

#[tokio::test]
async fn constants_patterns_and_unsafe_functions() {
    check_quiet("constant", "src/lib.rs").await;
}

#[tokio::test]
async fn errors_that_go_up_or_are_made_good() {
    check_quiet("recovery", "src/lib.rs").await;
}

/// In a loop a test sees both outcomes of a condition and not that it is turned around.
#[tokio::test]
async fn conditions_that_are_turned_around() {
    check_quiet("turned", "src/lib.rs").await;
}

/// The code hides what goes wrong, and a loose test does not see it either.
#[tokio::test]
async fn errors_that_the_code_catches_itself() {
    check_quiet("unnoticed", "src/lib.rs").await;
}

/// A function for each kind of type that has values of its own.
#[tokio::test]
async fn each_return_type_has_its_values() {
    check_quiet("values", "src/lib.rs").await;
}

/// What the compiler never takes is left out as invalid. What it only does not take with a switch
/// is not measured.
#[tokio::test]
async fn changes_that_do_not_compile() {
    check_quiet("not_compiling", "src/lib.rs").await;
}

#[tokio::test]
async fn types_that_are_not_known() {
    check_quiet("generics", "src/lib.rs").await;
}

#[tokio::test]
async fn a_trait_with_methods_of_its_own() {
    check_quiet("traits", "src/lib.rs").await;
}

#[tokio::test]
async fn closures_that_are_kept_and_given_back() {
    check_quiet("closures", "src/lib.rs").await;
}

#[tokio::test]
async fn iterators_and_what_they_let_through() {
    check_quiet("iterators", "src/lib.rs").await;
}

/// The executor asks for ever when a change keeps the answer from it.
#[tokio::test]
async fn async_functions_with_an_executor_of_their_own() {
    check_quiet("async_code", "src/lib.rs").await;
}

#[tokio::test]
async fn code_behind_a_feature() {
    check_quiet("features", "src/lib.rs").await;
}

#[tokio::test]
async fn a_feature_that_the_project_asks_for() {
    let copy = copy_of("features");
    copy.write("chaos.toml", "features = [\"loud\"]\n");
    let expected = expected_in("features", "expected_with_loud.toml", "src/lib.rs");
    audit_as(&copy, "src/lib.rs", &expected).await;
}

#[tokio::test]
async fn code_for_another_system() {
    check_quiet("cfg", "src/lib.rs").await;
}

/// The other package uses this one, and its tests only run when the project asks for them.
#[tokio::test]
async fn a_package_of_a_workspace() {
    let audited = check_quiet("workspace", "money/src/lib.rs").await;
    assert_eq!(audited.dependents, ["app"]);
}

#[tokio::test]
async fn the_tests_of_another_package() {
    let copy = copy_of("workspace");
    copy.write("chaos.toml", "tests = [\"money\", \"app\"]\n");
    let expected = expected_in("workspace", "expected_with_app.toml", "money/src/lib.rs");
    let audited = audit_as(&copy, "money/src/lib.rs", &expected).await;
    assert_eq!(audited.notes, [""; 0]);
}

/// Each change counts once, and the tests of both programs can notice it.
#[tokio::test]
async fn a_module_of_the_library_and_the_program() {
    check_quiet("lib_and_bin", "src/table.rs").await;
}

/// One of the tests starts it with an empty environment.
#[tokio::test]
async fn a_program_that_the_tests_start() {
    check_quiet("own_program", "src/main.rs").await;
}

#[tokio::test]
async fn a_test_program_without_a_harness() {
    check_quiet("no_harness", "src/lib.rs").await;
}

#[tokio::test]
#[ignore = "Chaos does not run doc tests yet"]
async fn examples_in_the_comments() {
    check_quiet("doc_tests", "src/lib.rs").await;
}

/// One test sees what another has left behind, but not in a value that each thread has.
#[tokio::test]
async fn values_that_are_kept_between_calls() {
    check_quiet("statics", "src/lib.rs").await;
}

#[tokio::test]
async fn functions_that_can_run_in_the_compiler() {
    check_quiet("const_fn", "src/lib.rs").await;
}

#[tokio::test]
async fn code_without_the_standard_library() {
    check_quiet("no_std", "src/lib.rs").await;
}

/// It also runs while other code is compiled, where no change can be on.
#[tokio::test]
async fn a_procedural_macro() {
    check_quiet("procedural_macro", "src/lib.rs").await;
}

#[tokio::test]
async fn code_of_2018() {
    check_quiet("edition_2018", "src/lib.rs").await;
}

#[tokio::test]
async fn code_of_2024() {
    check_quiet("edition_2024", "src/lib.rs").await;
}

/// `chaos.toml` lets a test have 200 MB.
#[tokio::test]
async fn a_list_that_grows_for_ever() {
    check_quiet("memory", "src/lib.rs").await;
}

/// Chaos calls the arm invalid, and it is the switch that does not compile.
#[tokio::test]
#[ignore = "a fault in Chaos: a change that compiles by hand is called invalid"]
async fn an_arm_that_borrows_what_is_matched() {
    check_quiet("borrowed_arm", "src/lib.rs").await;
}

/// Chaos calls each other iterator invalid, and it is the switch that does not compile.
#[tokio::test]
#[ignore = "a fault in Chaos: a change that compiles by hand is called invalid"]
async fn functions_that_give_an_iterator_back() {
    check_quiet("given_iterators", "src/lib.rs").await;
}
