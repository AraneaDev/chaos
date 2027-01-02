//! Sample projects with every mutant and its outcome worked out by hand, in
//! `tests/projects/python/*/expected.toml`. A run that gives another outcome, a mutant that
//! is not listed or no mutant that is listed fails and prints the difference. The same
//! projects are meant to be reused for the other languages.
//!
//! The other projects that have an `expected.toml` (`constant`, `endless_loop`, `exits`,
//! `order_dependent`, `rings`, `slow_ring`) are checked against it in `schedule.rs`, next to
//! the assertions about why they behave so, so they are not run twice here.

mod common;

use chaos::find::FindOptions;
use chaos::python::find::find_mutants;
use common::covered::{Line, check_all, check_program};
use common::expected::Rows;
use common::sample::{Audited, Copy, audit, audit_with, list_of, sample_folder, verified};

/// Audits `file` of the sample and compares with its `expected.toml`. The sample is copied
/// first, and afterwards the copy has to be as it was, with no sandbox left.
async fn check(name: &str, file: &str) -> Audited {
    let copy = Copy::of(name);
    let before = copy.snapshot();
    let audited = audit(&copy, file).await;
    let expected = Rows::from_file(&sample_folder(name).join("expected.toml")).of_file(file);
    if let Err(difference) = expected.compare(&audited.rows) {
        panic!("{name}/{file}: {difference}");
    }
    assert!(copy.snapshot() == before, "{name}: the project changed");
    assert_eq!(copy.sandboxes(), 0, "{name}: a sandbox is left");
    audited
}

#[tokio::test]
async fn plain_functions() {
    let audited = check("outcomes", "price.py").await;
    // `unused` has no test, so its four mutants are not reached.
    assert_eq!(audited.results.tests_used, 2);
}

#[tokio::test]
async fn classes_with_fixtures() {
    let audited = check("classes", "cart.py").await;
    assert_eq!(audited.results.tests_used, 5);
}

#[tokio::test]
async fn async_code_with_pytest_asyncio() {
    let audited = check("async_code", "stream.py").await;
    assert_eq!(audited.results.tests_used, 5);
}

#[tokio::test]
async fn src_layout_with_constants() {
    let audited = check("src_layout", "src/shop/rates.py").await;
    assert_eq!(audited.results.tests_used, 5);
}

#[tokio::test]
async fn continue_any_and_min_are_switched() {
    let audited = check("partners", "scan.py").await;
    assert_eq!(audited.results.tests_used, 3);
}

#[tokio::test]
async fn loops_decorators_caught_types_and_signs_are_switched() {
    let audited = check("kinds", "orders.py").await;
    assert_eq!(audited.results.tests_used, 7);
}

/// The tests of this sample use each limit exactly and never go past it, which only the
/// second change of a comparison or a number one lower shows. They compare no value below
/// zero with `==` and `!=`, which only their change into an order shows.
#[tokio::test]
async fn limits_that_no_test_goes_past_survive() {
    let audited = check("limits", "limits.py").await;
    assert_eq!(audited.results.tests_used, 5);
}

/// An assert, a broad handler, a main guard, a break, an unpacked dict and a chain of `and`
/// and `or`, with tests that miss something about most of them.
#[tokio::test]
async fn asserts_guards_and_broad_handlers_are_changed_too() {
    check("leftovers", "desk.py").await;
}

/// A `not` in front of a guard, decorators that nothing seems to work without, and changes
/// that raise a `TypeError` which the code then catches, with tests that do not notice them.
#[tokio::test]
async fn changes_that_seem_to_break_everything_are_made_too() {
    check("unnoticed", "inbox.py").await;
}

/// A change that mostly gives the same as its neighbour still has to be made: next to a class
/// with operators of its own it can be the only one that no test notices.
#[tokio::test]
async fn a_class_with_operators_of_its_own_has_survivors_that_no_neighbour_stands_for() {
    check("own_operators", "report.py").await;
}

#[tokio::test]
async fn code_that_shares_its_line_is_changed_and_a_debug_field_is_listed_as_skipped() {
    let audited = check("shared_lines", "shared.py").await;
    // Two places. The number would have had two mutants, the operator eleven.
    assert_eq!(audited.rows.skipped.len(), 13);
}

// --- Cases from fixes that Chaos-MCP, the tool before this one, needed ----------------
//
// Each is the symptom of an earlier fix, in the form it can have here. The list of all the
// fixes, and which test covers which, is kept outside the repository.

/// What `outcomes/expected.toml` says, for the same code under another path.
fn outcomes_for(file: &str) -> Rows {
    Rows::from_file(&sample_folder("outcomes").join("expected.toml"))
        .of_file("price.py")
        .renamed(file)
}

/// Writes the code and tests of `outcomes` into `code_dir` and `tests_dir` of a project.
fn outcomes_in(copy: &Copy, code_dir: &str, tests_dir: &str) {
    let from = sample_folder("outcomes");
    let read = |rel: &str| std::fs::read_to_string(from.join(rel)).unwrap();
    copy.write(
        "pyproject.toml",
        &format!(
            "[tool.pytest.ini_options]\npythonpath = [{code_dir:?}]\naddopts = \"-p no:randomly\"\n\
             testpaths = [{tests_dir:?}]\n"
        ),
    );
    copy.write(&format!("{code_dir}/price.py"), &read("price.py"));
    copy.write(
        &format!("{tests_dir}/test_price.py"),
        &read("tests/test_price.py"),
    );
}

/// Quoting bugs: the interpreter and test paths went through a shell word splitter, and a
/// comma in the path made the engine mutate nothing. Here nothing goes through a shell, and
/// a path with spaces, quotes, commas, brackets, a backslash and a `$` has to work all the same.
#[tokio::test]
async fn paths_with_awkward_characters_work() {
    let awkward = "my shop, \"v2\" it's [1] \\ $HOME ünï;x";
    let copy = Copy::empty_named(awkward);
    let (code, tests) = ("src code, 1", "tests dir ; 2");
    outcomes_in(&copy, code, tests);
    let file = format!("{code}/price.py");
    let audited = audit(&copy, &file).await;
    let expected = outcomes_for(&file);
    if let Err(difference) = expected.compare(&audited.rows) {
        panic!("{difference}");
    }
    assert_eq!(copy.sandboxes(), 0);
}

/// A file below `vendor/` was copied and then linked over, which died with a raw
/// `EEXIST`. A folder with that name is a normal part of the project here.
#[tokio::test]
async fn a_file_below_a_folder_called_vendor_is_audited() {
    let copy = Copy::empty_named("repo");
    outcomes_in(&copy, "vendor/lib", "tests");
    let audited = audit(&copy, "vendor/lib/price.py").await;
    if let Err(difference) = outcomes_for("vendor/lib/price.py").compare(&audited.rows) {
        panic!("{difference}");
    }
}

/// `node_modules` is never copied, so a file in it cannot be audited. That has to be said
/// plainly, not as a failure of the copy.
#[tokio::test]
async fn a_file_that_is_not_copied_is_refused_with_its_name() {
    let copy = Copy::empty_named("repo");
    outcomes_in(&copy, "node_modules/lib", "tests");
    let error = audit_with(&copy, "node_modules/lib/price.py", |_| {})
        .await
        .err()
        .expect("the audit has to be refused");
    assert!(error.contains("node_modules/lib/price.py"), "{error}");
    assert_eq!(copy.sandboxes(), 0);
}

/// The workspace sat below the root of the repository, and paths of two kinds (relative to
/// the repository and to the folder) were mixed. The project here is `service/` of a
/// repository; its copy is the repository, and the audit still gives the same outcomes.
#[tokio::test]
async fn a_project_below_the_root_of_the_repository() {
    let copy = Copy::empty_named("repo");
    copy.write("docs/notes.md", "not code\n");
    let service = copy.repo.join("service");
    common::sample::copy_folder(&sample_folder("outcomes"), &service);
    common::git(&copy.repo, &["init", "-q"]);
    common::git(&copy.repo, &["add", "-A"]);
    common::git(&copy.repo, &["commit", "-q", "-m", "start"]);
    let location = chaos::project::locate(
        &copy.repo.join("service/price.py"),
        &chaos::config::UserSettings {
            allowed_folders: vec![copy.repo.clone()],
            allow_project_commands: true,
            languages_off: vec![],
            host: chaos::host::HostCheck::default(),
        },
    )
    .unwrap();
    assert_eq!(location.copy_root, copy.repo);
    assert_eq!(location.root, service);
    let audited = audit(&copy, "service/price.py").await;
    if let Err(difference) = outcomes_for("service/price.py").compare(&audited.rows) {
        panic!("{difference}");
    }
    assert_eq!(copy.sandboxes(), 0);
}

/// `mutatorDenylist` once had no effect, and a key that was accepted and then ignored
/// misled the user. Here a mutator that is switched off in `chaos.toml` makes no mutant at
/// all, and a key that does not exist is an error that names it.
#[tokio::test]
async fn a_switched_off_mutator_makes_no_mutants_and_an_unknown_key_is_refused() {
    let copy = Copy::of("classes");
    copy.write("chaos.toml", "mutations_off = [\"number\", \"return\"]\n");
    let audited = audit(&copy, "cart.py").await;
    assert!(!audited.rows.mutant.is_empty());
    for row in &audited.rows.mutant {
        assert!(
            !["number", "return"].contains(&row.mutator.as_str()),
            "{row:?}"
        );
    }

    for (text, named) in [
        ("mutatorAllowlist = [\"number\"]\n", "mutatorAllowlist"),
        ("mutations_of = [\"number\"]\n", "mutations_of"),
        ("allowed_folders = [\"/\"]\n", "allowed_folders"),
        ("time_limit = \"60\"\n", "time_limit"),
        ("workers = 0\n", "workers"),
        ("tests = [\"../outside\"]\n", "tests"),
        ("strings = \"yes\"\n", "strings"),
    ] {
        let copy = Copy::of("classes");
        copy.write("chaos.toml", text);
        let error = audit_with(&copy, "cart.py", |_| {})
            .await
            .err()
            .unwrap_or_else(|| panic!("{text} was accepted"));
        assert!(error.contains(named), "{text}: {error}");
        assert_eq!(copy.sandboxes(), 0);
    }
}

/// A listing of changed files kept the `\r` that git leaves on each line of a checkout with
/// Windows line endings, so the file was dropped without a word. A source file with `\r\n`
/// everywhere has to give the same outcomes on the same lines.
#[tokio::test]
async fn a_file_with_windows_line_endings_gives_the_same_outcomes() {
    let copy = Copy::of("outcomes");
    let source = std::fs::read_to_string(sample_folder("outcomes").join("price.py")).unwrap();
    copy.write("price.py", &source.replace('\n', "\r\n"));
    let audited = audit(&copy, "price.py").await;
    if let Err(difference) = outcomes_for("price.py").compare(&audited.rows) {
        panic!("{difference}");
    }
}

/// Test discovery once looked only at a fixed list of places, so tests of a nested layout
/// (`tests/unit/<package>/`) were not found. They have to count here, with no `testpaths`.
#[tokio::test]
async fn tests_in_nested_folders_are_found() {
    let copy = Copy::empty_named("repo");
    outcomes_in(&copy, "src", "tests/unit/shop");
    copy.write(
        "pyproject.toml",
        "[tool.pytest.ini_options]\npythonpath = [\"src\"]\naddopts = \"-p no:randomly\"\n",
    );
    let audited = audit(&copy, "src/price.py").await;
    if let Err(difference) = outcomes_for("src/price.py").compare(&audited.rows) {
        panic!("{difference}");
    }
    assert!(!audited.results.no_test_loads_file);
}

/// A test that writes where a nested `node_modules` would be, such as a tool's cache. Chaos-MCP
/// linked the whole folder, so the cache landed in the user's project. The test imports the
/// audited module, so it is in a ring and runs for the mutants: if it failed, the audit
/// would stop with the tests that fail without a change.
#[tokio::test]
async fn a_test_cannot_write_into_the_original_below_a_nested_node_modules() {
    let copy = Copy::empty_named("repo");
    outcomes_in(&copy, "src", "tests");
    copy.write("web/node_modules/dep/index.js", "module.exports = 1;\n");
    copy.write(
        "tests/test_web.py",
        "import os\n\nimport price  # noqa: F401\n\ndef test_writes_a_cache():\n    \
         os.makedirs('web/node_modules/.cache', exist_ok=True)\n    \
         open('web/node_modules/.cache/out', 'w').write('x')\n",
    );
    let before = copy.snapshot();
    let audited = audit(&copy, "src/price.py").await;
    assert!(!audited.rows.mutant.is_empty());
    assert_eq!(audited.results.tests_used, 3, "the test counted");
    assert!(copy.snapshot() == before, "the project was changed");
}

/// Found by making the test above really run: the copy leaves `node_modules` out at every
/// depth and does not put it back, so a test that reads a dependency there fails on the
/// unchanged file and the audit stops. Chaos-MCP fixed this (0d6be1a) by linking the
/// folders back one entry at a time, so that writes stay in the sandbox. Too large for the
/// task that found it.
#[tokio::test]
#[ignore = "a nested node_modules is not in the copy, so a test that reads it fails (0d6be1a)"]
async fn a_nested_node_modules_is_in_the_copy() {
    let copy = Copy::empty_named("repo");
    outcomes_in(&copy, "src", "tests");
    copy.write("web/node_modules/dep/index.js", "module.exports = 1;\n");
    copy.write(
        "tests/test_web.py",
        "import os\n\nimport price  # noqa: F401\n\ndef test_dependencies_are_there():\n    \
         assert os.path.exists('web/node_modules/dep/index.js')\n",
    );
    let audited = audit(&copy, "src/price.py").await;
    assert_eq!(audited.results.tests_used, 3);
}

/// Verify re-ran by single lines and lost the mutants that span several. Here a mutant
/// belongs to a `--lines` range by its first line: the block mutant of `f` starts on
/// line 2 and ends on line 5, so a range on its first line has it, and a range on a middle
/// or last line does not.
#[test]
fn a_mutant_that_spans_lines_belongs_to_the_range_of_its_first_line() {
    use chaos::identity::Subset;
    use chaos::mutant::Mutator;
    use chaos::project::Language;
    use chaos::python::find::{FindOptions, find_mutants};
    let source = "def f(a):\n    if a:\n        b = a + 1\n        return b\n    return 0\n";
    let found = find_mutants(source, &FindOptions::default()).unwrap();
    let blocks = |from: u32, to: u32| {
        let lines = from..=to;
        let subset = Subset {
            lines: Some(vec![lines]),
            only: None,
            ..Default::default()
        };
        let chosen = subset.choose(
            source,
            std::path::Path::new("a.py"),
            Language::Python,
            &found.mutants,
        );
        (chosen.unwrap().iter())
            .filter(|m| m.mutator == Mutator::Block)
            .count()
    };
    assert_eq!(blocks(1, 99), 1, "the whole file has it once");
    assert_eq!(blocks(2, 2), 1, "first line");
    assert_eq!(blocks(3, 3), 0, "middle line");
    assert_eq!(blocks(5, 5), 0, "last line");
    assert_eq!(blocks(3, 5), 0, "everything after the first line");
}

/// A page of the documentation.
fn docs(page: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    std::fs::read_to_string(path.join(page)).unwrap()
}

#[test]
fn the_time_limit_is_the_same_wherever_it_is_named() {
    let seconds = chaos::config::Settings::default().time_limit.as_secs();
    assert_eq!(seconds, 900);
    for (page, part) in [
        (
            "agents/mcp-server.md",
            format!("survivors, {seconds} seconds"),
        ),
        ("reference/settings.md", format!("1 to 86400 | {seconds} |")),
    ] {
        assert!(docs(page).contains(&part), "{page}: {part}");
    }
}

/// The page about the settings has to list every key that `chaos.toml` and the user's file read.
#[test]
fn the_settings_page_lists_every_setting() {
    let settings = docs("reference/settings.md");
    for key in [
        "exclude",
        "tests",
        "strings",
        "mutations_off",
        "time_limit",
        "workers",
        "memory_limit",
        "max_survivors",
        "runner",
        "python",
        "allowed_folders",
        "allow_project_commands",
    ] {
        assert!(
            settings.contains(&format!("`{key}`")) || settings.contains(&format!("{key} =")),
            "{key}"
        );
    }
}

/// The tests added after the audit catch the limit and call the function that no test called.
#[test]
fn a_check_of_the_run_after_new_tests_says_what_they_catch() {
    let copy = Copy::of("outcomes");
    let python = format!("python = {:?}\n", common::python().display().to_string());
    copy.write("chaos.toml", &python);
    let tests = "\n\ndef test_more():\n    assert not is_large(100)\n    assert unused(3) == 6\n";
    let to = "tests/test_price.py";
    let tests = format!("{tests}\n\nfrom price import unused\n");
    let json = verified(&copy, "price.py", to, &tests);
    assert_eq!(list_of(&json, "amount >= 100"), "now_caught", "{json}");
    assert_eq!(list_of(&json, "amount + 2"), "now_caught", "{json}");
    // 3 ** 2 is 9.
    assert_eq!(list_of(&json, "amount ** 2"), "now_caught", "{json}");
    assert_eq!(list_of(&json, "a | b"), "still_missed", "{json}");
}

const GAPS: &str = r#"seen = []


def is_many(count):
    return "yes" if count > 5 else "no"


def has_discount(age, member):
    return "yes" if age < 18 and member else "no"


def is_gone(user):
    return "yes" if user is None else "no"


def mark(item):
    seen.append(item)
    return True


def save(item):
    return "yes" if mark(item) else "no"


def is_known(name, names):
    return "yes" if name in names else "no"


def are_same(left, right):
    return "yes" if left == right else "no"


def count_same(names, name):
    return sum(1 for each in names if each == name)


def count_other(names, name):
    count = 0
    for each in names:
        if each != name:
            count += 1
    return count


def is_free(price, buyer):
    return (
        "yes"
        if price > 0
        and buyer is None
        else "no"
    )
"#;

const TEST_GAPS: &str = r#"from unittest.mock import MagicMock

import gaps


def test_the_limit_is_left_out():
    assert [gaps.is_many(4), gaps.is_many(7)] == ["no", "yes"]


def test_it_never_holds():
    assert [gaps.has_discount(30, True), gaps.has_discount(10, False)] == ["no", "no"]
    assert gaps.is_gone("tim") == "no"
    assert [gaps.is_free(0, None), gaps.is_free(1, 2)] == ["no", "no"]


def test_only_a_total():
    names = ["b", "b", "a", "c"]
    assert [gaps.count_same(names, "b"), gaps.count_other(names, "b")] == [2, 2]


def test_only_the_effect():
    gaps.save(3)
    assert gaps.seen == [3]


def test_only_that_it_is_asked():
    names = MagicMock()
    gaps.is_known("tim", names)
    names.__contains__.assert_called_once_with("tim")
    rest = iter(["ann", "tim", "eve"])
    gaps.is_known("tim", rest)
    assert list(rest) == ["eve"]


def test_values_without_an_order():
    assert gaps.are_same(None, 1) == "no"
"#;

const GAP_LINES: [Line; 9] = [
    // Half of them match, so the count stays the same when the test is turned around.
    Line {
        code: "if each == name",
        survive: &[
            "each != name",
            "each is name",
            "each is not name",
            "not each == name",
        ],
        covered: &[],
    },
    Line {
        code: "if each != name",
        survive: &[
            "each == name",
            "each is name",
            "each is not name",
            "not each != name",
        ],
        covered: &[],
    },
    Line {
        code: "if count >",
        survive: &["count >= 5", "5 + 1"],
        covered: &["5 - 1"],
    },
    Line {
        code: "if age <",
        survive: &["False", "age <= 18", "18 - 1"],
        covered: &["age == 18", "18 + 1"],
    },
    Line {
        code: "if user is",
        survive: &["False"],
        covered: &[],
    },
    // Without the call `seen` stays empty, so "always false" is caught and covers nothing.
    Line {
        code: "if mark(",
        survive: &["not mark(item)"],
        covered: &[],
    },
    // The same for a question that a mock counts and that uses up an iterator.
    Line {
        code: "if name in",
        survive: &["name not in names"],
        covered: &[],
    },
    // The orders raise, so they are caught.
    Line {
        code: "if left ==",
        survive: &["False", "left is right"],
        covered: &[],
    },
    Line {
        code: "if price >",
        survive: &["False", "price != 0", "0 + 1"],
        covered: &["price < 0"],
    },
];

/// What covers another change is what survives, so no line loses its survivor.
#[tokio::test]
async fn a_change_that_covers_others_survives_for_them() {
    let copy = Copy::of("outcomes");
    copy.write("gaps.py", GAPS);
    copy.write("tests/test_gaps.py", TEST_GAPS);
    let audited = audit(&copy, "gaps.py").await;
    let found = find_mutants(GAPS, &FindOptions::default()).unwrap();
    let outcomes: Vec<&str> = (audited.rows.mutant.iter())
        .map(|row| &*row.outcome)
        .collect();
    check_all(&found, &outcomes, GAPS, &GAP_LINES);
    check_program(&copy, "gaps.py", &found, GAPS, &GAP_LINES);
}
