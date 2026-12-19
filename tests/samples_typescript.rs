//! Sample projects in TypeScript with every mutant and its outcome worked out by hand, in
//! `tests/projects/typescript/*/expected.toml`. A run that gives another outcome, a mutant that
//! is not listed or no mutant that is listed fails and prints the difference. Each runs on real
//! vitest 4 and 5, with two workers.
//!
//! `CHAOS_VITEST=5` runs them on one version only.

mod common;

use chaos::config::UserSettings;
use chaos::find::FindOptions;
use chaos::limits::Machine;
use chaos::project::{locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::instrument;
use chaos::typescript::runner::find_runner;
use chaos::typescript::schedule::{Context, test_mutants};
use common::expected::{Rows, rows_of};
use common::sample::{Audited, Copy, copy_folder};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";

/// The machine is shared with the person who works on it, and each audit has up to two workers.
static AUDITS: Semaphore = Semaphore::const_new(1);

fn versions() -> Vec<u32> {
    match std::env::var("CHAOS_VITEST") {
        Ok(major) => vec![major.parse().unwrap()],
        Err(_) => vec![4, 5],
    }
}

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/typescript")
        .join(name)
}

/// Puts the packages of this version of vitest in the project, as links.
fn install(copy: &Copy, major: u32) {
    common::link_vitest(major, &copy.repo.join("node_modules"));
}

/// What has to come out of an audit.
struct Expected {
    rows: Rows,
    /// What the report tells besides, all of it. Most samples have nothing to tell.
    notes: Vec<String>,
}

impl Expected {
    /// From the `expected.toml` of the sample, which can have a list `notes` at the top.
    fn of(name: &str) -> Expected {
        let file = sample(name).join("expected.toml");
        let text = fs::read_to_string(&file).unwrap();
        let mut table: toml::Table = toml::from_str(&text).unwrap();
        let notes = table.remove("notes").map(|notes| notes.try_into().unwrap());
        let rows = table.try_into();
        Expected {
            rows: rows.unwrap_or_else(|error| panic!("{}: {error}", file.display())),
            notes: notes.unwrap_or_default(),
        }
    }
}

fn copy_of(name: &str, major: u32) -> Copy {
    let copy = Copy::empty_named("repo");
    copy_folder(&sample(name), &copy.repo);
    install(&copy, major);
    copy
}

/// Makes the project a git repository, without its packages.
fn commit_all(copy: &Copy) {
    copy.write(".gitignore", "node_modules\n");
    common::git(&copy.repo, &["init", "-q"]);
    common::git(&copy.repo, &["add", "-A"]);
    common::git(&copy.repo, &["commit", "-q", "-m", "start"]);
}

/// Audits `file` with the settings of the project, by the steps of `chaos::audit::audit`, which
/// does not list the outcomes itself.
async fn audit(copy: &Copy, file: &str) -> (Audited, Vec<String>) {
    let _turn = AUDITS.acquire().await.unwrap();
    let user = UserSettings {
        allowed_folders: vec![copy.repo.clone()],
        allow_project_commands: false,
    };
    let mut settings = chaos::config::load_settings(&copy.repo).unwrap();
    settings.workers = Some(2);
    // Far more than any of them needs, also on a busy machine.
    settings.time_limit = Duration::from_secs(1800);
    let location = locate(&copy.repo.join(file), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    let runner = find_runner(&project, &settings).unwrap();
    let source = fs::read_to_string(&project.file).unwrap();
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        ..FindOptions::default()
    };
    let found = find_mutants(&source, &project.file, &options).unwrap();
    let instrumented = instrument(&source, &project.file, &found, TOKEN).unwrap();
    let sandbox = Sandbox::create_in(&project, &settings.exclude, &copy.cache()).unwrap();
    let context = Context {
        project: &project,
        runner: &runner,
        sandbox: &sandbox,
        source: &source,
        instrumented: &instrumented,
        token: TOKEN,
        mutants: &found.mutants,
        settings: &settings,
        deadline: Instant::now() + settings.time_limit,
        machine: &Machine::now,
    };
    let mut notes = Vec::new();
    let results = test_mutants(&context, CancellationToken::new(), |_| {}, &mut notes)
        .await
        .unwrap_or_else(|failure| panic!("the audit of {file} failed: {failure}, {notes:?}"));
    let rows = rows_of(file, &found.mutants, &results.outcomes, &found.skipped);
    drop(sandbox);
    (Audited { rows, results }, notes)
}

/// Audits `file` and compares with `expected`. Afterwards the project has to be as it was, with
/// no sandbox left.
async fn audit_as(copy: &Copy, major: u32, file: &str, expected: &Expected) {
    let before = copy.snapshot();
    let (audited, notes) = audit(copy, file).await;
    if let Err(difference) = expected.rows.compare(&audited.rows) {
        panic!("{file} on vitest {major}: {difference}");
    }
    assert_eq!(notes, expected.notes, "{file} on vitest {major}: the notes");
    assert!(copy.snapshot() == before, "{file}: the project changed");
    assert_eq!(copy.sandboxes(), 0, "{file}: a sandbox is left");
}

/// Audits `file` of the sample on each version and compares with its `expected.toml`.
async fn check(name: &str, file: &str) {
    for major in versions() {
        let began = Instant::now();
        let copy = copy_of(name, major);
        let mut expected = Expected::of(name);
        expected.rows = expected.rows.of_file(file);
        audit_as(&copy, major, file, &expected).await;
        println!("{name}/{file} on vitest {major}: {:?}", began.elapsed());
    }
}

#[tokio::test]
async fn plain_functions() {
    check("outcomes", "src/price.ts").await;
}

/// Nothing is known about a file that no test loads, so nothing in it survived.
#[tokio::test]
async fn a_file_that_no_test_loads_is_not_reached() {
    check("outcomes", "src/spare.ts").await;
}

/// With an enum, an interface, overloads, parameters that are fields and a private field.
#[tokio::test]
async fn classes_with_types() {
    check("classes", "src/cart.ts").await;
}

/// The tests use each limit exactly and never go past it, which only some changes show.
#[tokio::test]
async fn limits_that_no_test_goes_past_survive() {
    check("limits", "src/limits.ts").await;
}

#[tokio::test]
async fn loops_switches_chains_signs_and_bits() {
    check("kinds", "src/orders.ts").await;
}

#[tokio::test]
async fn methods_become_their_counterpart_or_go_away() {
    check("partners", "src/scan.ts").await;
}

#[tokio::test]
async fn regular_expressions_are_changed_by_default() {
    check("patterns", "src/codes.ts").await;
}

#[tokio::test]
async fn texts_are_changed_when_the_project_asks_for_it() {
    check("texts", "src/page.ts").await;
}

/// Tests that run at the same time, and an async generator.
#[tokio::test]
async fn async_code_with_concurrent_tests() {
    check("async_code", "src/stream.ts").await;
}

#[tokio::test]
async fn timers_and_dates_with_a_fake_clock() {
    check("timers", "src/wait.ts").await;
}

#[tokio::test]
async fn a_component_in_jsdom() {
    check("component", "src/counter.ts").await;
}

#[tokio::test]
async fn a_file_that_imports_what_the_tests_mock() {
    check("mocked", "src/checkout.ts").await;
}

/// The mock takes the place of the whole module, so its own code is never loaded. The entry
/// `mock:<path>` that vitest keeps for it is no other copy of the file.
#[tokio::test]
async fn a_file_that_every_test_mocks_is_not_reached() {
    check("mocked", "src/gateway.ts").await;
}

/// Snapshots in a file and in the test, `describe.each`, and characters that take two places.
#[tokio::test]
async fn snapshots_and_tables_of_tests() {
    check("snapshots", "src/receipt.ts").await;
}

const WORKSPACE_FILE: &str = "packages/core/src/price.ts";

/// The workspace as a repository, since only that tells where the packages belong together.
async fn check_workspace(files: &[(&str, &str)], notes: &[&str]) {
    for major in versions() {
        let copy = copy_of("workspace", major);
        for (name, text) in files {
            copy.write(name, text);
        }
        commit_all(&copy);
        let mut expected = Expected::of("workspace");
        expected
            .notes
            .extend(notes.iter().map(|note| note.to_string()));
        audit_as(&copy, major, WORKSPACE_FILE, &expected).await;
    }
}

/// The tests of the other package find what those of the package itself miss.
#[tokio::test]
async fn a_workspace_with_a_vitest_project_per_package() {
    check_workspace(&[], &[]).await;
}

/// The same when the package has a config of its own, which is also how vitest describes it. The
/// one at the top lists the package, so that is the one to use, as with `npm test`.
#[tokio::test]
async fn a_workspace_where_each_package_has_a_config() {
    let config = "export default { test: { name: \"core\" } };\n";
    let note = "The tests ran with the vitest config vitest.config.ts, because packages/core is in \
                one of the projects that it lists. The tests of its other projects count too. Set \
                `runner_config` to use another config.";
    check_workspace(&[("packages/core/vitest.config.ts", config)], &[note]).await;
}

/// With `isolate: false` a worker keeps its modules from one test file to the next.
#[tokio::test]
async fn test_files_that_share_their_modules() {
    check("shared_modules", "src/store.ts").await;
}

#[tokio::test]
async fn loops_that_never_end_time_out() {
    check("endless_loop", "src/countdown.ts").await;
}

#[tokio::test]
async fn a_test_that_needs_the_one_before_it() {
    check("order_dependent", "src/names.ts").await;
}

/// What a file works out while it loads, in files that other files import or a test loads late.
#[tokio::test]
async fn constants_and_code_that_runs_while_the_file_loads() {
    check("constant", "src/rates.ts").await;
}

#[tokio::test]
async fn a_mutant_that_leaves_the_program() {
    check("exits", "src/program.ts").await;
}

/// What a build tool reads before the code runs has no outcome, and the reason says why.
#[tokio::test]
async fn what_cannot_be_switched_is_not_measured() {
    check("compile_time", "src/pages.ts").await;
}

// --- The code of `outcomes` in other places and other forms -------------------------------

/// What `outcomes/expected.toml` says, for the same code under another path.
fn outcomes_for(file: &str) -> Expected {
    let Expected { rows, notes } = Expected::of("outcomes");
    Expected {
        rows: rows.of_file("src/price.ts").renamed(file),
        notes,
    }
}

/// A project with the code and the tests of `outcomes` in these folders.
fn outcomes_in(copy: &Copy, code: &str, tests: &str, up: &str, major: u32) {
    let read = |rel: &str| fs::read_to_string(sample("outcomes").join(rel)).unwrap();
    copy.write("package.json", &read("package.json"));
    copy.write(&format!("{code}/price.ts"), &read("src/price.ts"));
    let import = format!("{up}{code}/price").replace('\\', "\\\\");
    let text = read("tests/price.test.ts").replace("../src/price", &import);
    copy.write(&format!("{tests}/price.test.ts"), &text);
    install(copy, major);
}

#[tokio::test]
async fn paths_with_awkward_characters_work() {
    for major in versions() {
        let copy = Copy::empty_named("my shop, v2 it's (1) $HOME ünï;x");
        outcomes_in(
            &copy,
            "src code, 1",
            "tests dir ; 2/[unit]",
            "../../",
            major,
        );
        let file = "src code, 1/price.ts";
        audit_as(&copy, major, file, &outcomes_for(file)).await;
    }
}

/// With a byte order mark, Windows line ends and a character that takes two places.
#[tokio::test]
async fn a_file_from_windows_gives_the_same_outcomes() {
    for major in versions() {
        let copy = copy_of("outcomes", major);
        let source = fs::read_to_string(sample("outcomes").join("src/price.ts")).unwrap();
        let source = source.replace("boolean {", "boolean { /* 💶 */");
        copy.write(
            "src/price.ts",
            &format!("\u{feff}{source}").replace('\n', "\r\n"),
        );
        audit_as(&copy, major, "src/price.ts", &outcomes_for("src/price.ts")).await;
    }
}

/// The project is one folder of a repository, and the copy is the whole repository.
#[tokio::test]
async fn a_project_below_the_root_of_the_repository() {
    for major in versions() {
        let copy = Copy::empty_named("repo");
        copy.write("docs/notes.md", "not code\n");
        outcomes_in(&copy, "service/src", "service/tests", "../../", major);
        fs::rename(
            copy.repo.join("package.json"),
            copy.repo.join("service/package.json"),
        )
        .unwrap();
        fs::rename(
            copy.repo.join("node_modules"),
            copy.repo.join("service/node_modules"),
        )
        .unwrap();
        commit_all(&copy);
        let file = "service/src/price.ts";
        audit_as(&copy, major, file, &outcomes_for(file)).await;
    }
}

/// Vitest reads folders side by side, so it gives the test files in another order each time.
/// The workers must still share them out so that none is lost. Each folder here has the only
/// test of one function.
#[tokio::test]
async fn every_test_file_runs_when_two_workers_share_them() {
    let mut source = String::new();
    for n in 0..16 {
        source += &format!("export const yes{n} = () => true;\n");
    }
    for major in versions() {
        let copy = copy_of("outcomes", major);
        fs::remove_dir_all(copy.repo.join("tests")).unwrap();
        for n in 0..16 {
            let test = format!(
                "import {{ expect, test }} from \"vitest\";\n\
                 import {{ yes{n} }} from \"../../../src/price\";\n\
                 test(\"yes\", () => expect(yes{n}()).toBe(true));\n"
            );
            copy.write(&format!("tests/{n}/unit/yes.test.ts"), &test);
        }
        copy.write("src/price.ts", &source);
        for _ in 0..3 {
            let (audited, notes) = audit(&copy, "src/price.ts").await;
            assert_eq!(audited.results.tests_used, 16, "vitest {major}");
            assert_eq!(notes, [] as [&str; 0], "vitest {major}");
            assert_eq!(audited.rows.mutant.len(), 32);
            for row in audited.rows.mutant {
                assert_eq!(row.outcome, "killed", "vitest {major}: {}", row.toml());
            }
        }
    }
}
