//! Sample projects in PHP with every mutant and its outcome worked out by hand, in
//! `tests/projects/php/*/expected.toml`. A run that gives another outcome, a mutant that is not
//! listed or no mutant that is listed fails and prints the difference. They run on the real
//! PHPUnit: 12, or what `CHAOS_TEST_PHPUNIT` says.
//!
//! A sample that has no `phpunit.xml`, `bootstrap.php` or `composer.json` gets the usual one.

mod common;

use chaos::config::load_settings;
use chaos::find::FindOptions;
use chaos::limits::Machine;
use chaos::php::find::find_mutants;
use chaos::php::instrument::instrument;
use chaos::php::runner::find_runner;
use chaos::php::schedule::{Context, test_mutants};
use chaos::php::select::select_tests;
use chaos::php::session::runtime_path;
use chaos::sandbox::Sandbox;
use common::expected::{Rows, rows_of};
use common::php;
use common::sample::{Audited, Copy, copy_folder};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";

/// The machine is shared with the person who works on it, and each audit has up to two workers.
static AUDITS: Semaphore = Semaphore::const_new(1);

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/php")
        .join(name)
}

/// Puts the sample in `folder`, with PHPUnit and the files that it leaves out.
fn install(name: &str, folder: &Path) {
    copy_folder(&sample(name), folder);
    let usual = [
        ("composer.json", "{}".to_string()),
        ("phpunit.xml", php::config("", "")),
        ("bootstrap.php", php::BOOTSTRAP.to_string()),
    ];
    let files = usual.map(|(file, text)| {
        let own = fs::read_to_string(folder.join(file));
        (file, own.unwrap_or(text))
    });
    php::write(
        folder,
        &files.each_ref().map(|(file, text)| (*file, &**text)),
    );
}

fn copy_of(name: &str) -> Copy {
    let copy = Copy::empty_named("repo");
    install(name, &copy.repo);
    copy
}

fn expected(name: &str, file: &str) -> Rows {
    Rows::from_file(&sample(name).join("expected.toml")).of_file(file)
}

/// Audits `file` with the settings of the project, by the steps of `chaos::audit::audit`, which
/// does not list the outcomes itself.
async fn audit(copy: &Copy, file: &str) -> (Audited, Vec<String>) {
    let _turn = AUDITS.acquire().await.unwrap();
    let mut settings = load_settings(&copy.repo).unwrap();
    settings.workers = Some(2);
    settings.workers_at_any_cost = true;
    // Far more than any of them needs, also on a busy machine.
    settings.time_limit = Duration::from_secs(1800);
    let project = php::open(&copy.repo.join(file), &copy.repo, &settings);
    let runner = find_runner(&project, &settings).unwrap();
    let selection = select_tests(&project, &settings, &runner).unwrap();
    let source = fs::read_to_string(&project.file).unwrap();
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        ..FindOptions::default()
    };
    let found = find_mutants(&source, &project.file, &options).unwrap();
    let sandbox = Sandbox::create_in(&project, &settings.exclude, &copy.cache()).unwrap();
    let runtime = runtime_path(&sandbox).unwrap();
    let instrumented = instrument(&source, &found, TOKEN, &runtime);
    let context = Context {
        project: &project,
        runner: &runner,
        sandbox: &sandbox,
        source: &source,
        found: &found,
        instrumented: &instrumented,
        token: TOKEN,
        mutants: &found.mutants,
        selection: &selection,
        settings: &settings,
        deadline: Instant::now() + settings.time_limit,
        // One lane less than cores is used, and a container can have a single one.
        machine: &|| Machine {
            cores: 4,
            ..Machine::now()
        },
    };
    let mut notes = Vec::new();
    let results = test_mutants(&context, CancellationToken::new(), |_| {}, &mut notes)
        .await
        .unwrap_or_else(|failure| panic!("the audit of {file} failed: {failure}, {notes:?}"));
    notes.extend(results.notes_of_file.iter().cloned());
    let rows = rows_of(file, &found.mutants, &results.outcomes, &found.skipped);
    drop(sandbox);
    (Audited { rows, results }, notes)
}

/// Audits `file` and compares with `expected`. Afterwards the project has to be as it was, with
/// no sandbox left. Gives the notes as well.
async fn audit_as(copy: &Copy, file: &str, expected: &Rows) -> (Audited, Vec<String>) {
    let before = copy.snapshot();
    let (audited, notes) = audit(copy, file).await;
    if let Err(difference) = expected.compare(&audited.rows) {
        panic!("{file}: {difference}\nnotes: {notes:?}");
    }
    assert!(copy.snapshot() == before, "{file}: the project changed");
    assert_eq!(copy.sandboxes(), 0, "{file}: a sandbox is left");
    (audited, notes)
}

/// Audits `file` of the sample and compares with its `expected.toml`.
async fn check(name: &str, file: &str) -> Audited {
    let (audited, notes) = audit_as(&copy_of(name), file, &expected(name, file)).await;
    assert_eq!(notes, [""; 0], "{name}/{file}");
    audited
}

#[tokio::test]
async fn plain_methods() {
    check("outcomes", "src/Fare.php").await;
}

/// Nothing is known about a file that no test loads, so nothing in it survived.
#[tokio::test]
async fn a_file_that_no_test_loads_is_not_reached() {
    let audited = check("outcomes", "src/Spare.php").await;
    assert!(audited.results.no_test_loads_file);
}

#[tokio::test]
async fn a_class_with_a_set_up() {
    check("classes", "src/Basket.php").await;
}

/// The tests use each limit exactly and never go past it, which only some changes show.
#[tokio::test]
async fn limits_that_no_test_goes_past_survive() {
    check("limits", "src/Lift.php").await;
}

#[tokio::test]
async fn loops_a_switch_signs_and_logic() {
    check("kinds", "src/Harvest.php").await;
}

#[tokio::test]
async fn calls_and_jumps_become_their_counterpart_or_go_away() {
    check("partners", "src/Register.php").await;
}

/// A test that only passes after another one of its class, which leaves a static value behind.
#[tokio::test]
async fn a_test_that_needs_the_one_before_it() {
    check("order_dependent", "src/Counter.php").await;
}

#[tokio::test]
async fn a_loop_that_never_ends_is_timed_out() {
    check("endless_loop", "src/Countdown.php").await;
}

/// A change that makes the code call `exit` ends PHPUnit itself.
#[tokio::test]
async fn code_that_exits() {
    check("exits", "src/Gate.php").await;
}

/// What only the test of another class reaches, through the class that uses this one.
#[tokio::test]
async fn tests_further_away_find_the_rest() {
    check("rings", "src/Tide.php").await;
}

#[tokio::test]
async fn constants_and_default_values() {
    check("constant", "src/Oven.php").await;
}

/// A broad `catch` hides what goes wrong, and a loose test does not see it either.
#[tokio::test]
async fn errors_that_the_code_catches_itself() {
    check("unnoticed", "src/Inbox.php").await;
}

#[tokio::test]
async fn catch_with_two_types_and_finally() {
    check("recovery", "src/Archive.php").await;
}

/// In a loop a test sees both outcomes of a condition and not that it is turned around. The call in
/// a condition runs whatever takes its place.
#[tokio::test]
async fn conditions_that_are_turned_around() {
    check("turned", "src/Tally.php").await;
}

#[tokio::test]
async fn a_whole_class_on_one_line() {
    check("shared_lines", "src/Knot.php").await;
}

#[tokio::test]
async fn regular_expressions_are_changed_by_default() {
    check("patterns", "src/Plate.php").await;
}

#[tokio::test]
async fn texts_are_changed_when_the_project_asks_for_it() {
    check("texts", "src/Label.php").await;
}

#[tokio::test]
async fn an_enum_with_a_match() {
    check("enums", "src/Signal.php").await;
}

/// The second test starts a generator and never ends it.
#[tokio::test]
async fn generators() {
    check("generators", "src/Ladder.php").await;
}

#[tokio::test]
async fn references_stay_references() {
    check("references", "src/Shelf.php").await;
}

/// Each class that uses the trait has a copy of its code, and a limit of its own.
#[tokio::test]
async fn a_trait_in_two_classes() {
    check("traits", "src/Ages.php").await;
}

/// The constant of the interface and the abstract class, also used by a class in the test.
#[tokio::test]
async fn an_interface_and_an_abstract_class() {
    check("contracts", "src/Shape.php").await;
}

#[tokio::test]
async fn a_readonly_class() {
    check("readonly", "src/Point.php").await;
}

#[tokio::test]
async fn a_class_that_gets_a_mock() {
    check("mocked", "src/Alarm.php").await;
}

/// PHPUnit loads the class to make the mock, and no code of it runs.
#[tokio::test]
async fn a_class_that_every_test_mocks_is_not_reached() {
    let audited = check("mocked", "src/Siren.php").await;
    assert!(!audited.results.no_test_loads_file);
}

#[tokio::test]
async fn a_test_with_a_data_provider() {
    check("providers", "src/Leap.php").await;
}

#[tokio::test]
async fn tests_that_phpunit_runs_in_a_process_of_their_own() {
    check("separate_process", "src/Mode.php").await;
}

/// A data provider, `setUpBeforeClass` and a destructor.
#[tokio::test]
async fn code_that_runs_outside_of_the_test_methods() {
    check("early", "src/Raft.php").await;
}

/// The first test loads the rates, and only the second one looks at some of them.
#[tokio::test]
async fn a_value_that_an_earlier_test_has_worked_out() {
    check("cached", "src/Rates.php").await;
}

#[tokio::test]
async fn closures_and_methods_as_values() {
    check("closures", "src/Menu.php").await;
}

/// One of the tests starts PHP with an empty environment.
#[tokio::test]
async fn tests_that_start_php_themselves() {
    check("own_process", "src/Greeter.php").await;
}

#[tokio::test]
async fn a_file_of_functions_without_a_class() {
    check("functions", "src/dice.php").await;
}

/// As Composer leaves a path repository: `vendor` has a link to the folder of the package. The
/// package has a `composer.json` and neither PHPUnit nor tests, so those of the root are used.
#[tokio::test]
async fn a_path_repository_is_tested_by_the_project_around_it() {
    let copy = copy_of("path_repository");
    fs::create_dir_all(copy.repo.join("vendor/harbour")).unwrap();
    let link = copy.repo.join("vendor/harbour/money");
    std::os::unix::fs::symlink("../../packages/money", link).unwrap();
    let file = "packages/money/src/Coins.php";
    audit_as(&copy, file, &expected("path_repository", file)).await;
}

/// Nothing goes through a shell, so a path with any character in it works.
#[tokio::test]
async fn paths_with_awkward_characters_work() {
    let copy = Copy::empty_named("my fares, \"v2\" it's [1] $HOME ünï;x");
    install("outcomes", &copy.repo);
    let file = "src/Fare.php";
    audit_as(&copy, file, &expected("outcomes", file)).await;
}

/// The copy is that of the whole repository, and the outcomes stay the same.
#[tokio::test]
async fn a_project_below_the_root_of_the_repository() {
    let copy = Copy::empty_named("repo");
    copy.write("docs/notes.md", "not code\n");
    install("outcomes", &copy.repo.join("service"));
    copy.write(".gitignore", "vendor\n");
    common::git(&copy.repo, &["init", "-q"]);
    common::git(&copy.repo, &["add", "-A"]);
    common::git(&copy.repo, &["commit", "-q", "-m", "start"]);
    let file = "service/src/Fare.php";
    let expected = expected("outcomes", "src/Fare.php").renamed(file);
    audit_as(&copy, file, &expected).await;
}
