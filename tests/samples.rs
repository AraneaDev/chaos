//! Sample projects with every mutant and its outcome worked out by hand, in
//! `tests/projects/python/*/expected.toml`. A run that gives another outcome, a mutant that
//! is not listed or no mutant that is listed fails and prints the difference. The same
//! projects are meant to be reused for the other languages.
//!
//! The other projects that have an `expected.toml` (`constant`, `endless_loop`, `exits`,
//! `order_dependent`, `rings`, `slow_ring`) are checked against it in `schedule.rs`, next to
//! the assertions about why they behave so, so they are not run twice here.

mod common;

use common::expected::Rows;
use common::sample::{Audited, Copy, audit, audit_with, sample_folder};

/// Audits `file` of the sample and compares with its `expected.toml`. The sample is copied
/// first, and afterwards the copy has to be as it was, with no sandbox left.
async fn check(name: &str, file: &str) -> Audited {
    let copy = Copy::of(name);
    let before = copy.snapshot();
    let audited = audit(&copy, file).await;
    let expected = Rows::from_file(&sample_folder(name).join("expected.toml")).of_file(file);
    assert!(
        !expected.mutant.is_empty(),
        "expected.toml of {name} has nothing for {file}"
    );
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
    // `unused` has no test, so its three mutants are not reached.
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
async fn code_that_shares_its_line_is_listed_as_skipped() {
    let audited = check("shared_lines", "shared.py").await;
    assert_eq!(audited.rows.skipped.len(), 6);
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
    copy.write(".git/HEAD", "ref: refs/heads/main\n");
    copy.write("docs/notes.md", "not code\n");
    let service = copy.repo.join("service");
    common::sample::copy_folder(&sample_folder("outcomes"), &service);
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

/// A test that starts a Node tool from a nested folder of the project needs the `node_modules`
/// there, and a tool like that writes a cache into it. Chaos-MCP linked the whole folder, so
/// the cache landed in the user's project, and fixed it by linking entry by entry. Here the
/// dependencies have to be there, and what a test writes into them must not reach the original.
#[tokio::test]
async fn a_nested_node_modules_is_there_and_a_test_cannot_write_into_the_original() {
    let copy = Copy::empty_named("repo");
    outcomes_in(&copy, "src", "tests");
    copy.write("web/node_modules/dep/index.js", "module.exports = 1;\n");
    copy.write(
        "tests/test_web.py",
        "import os\n\ndef test_dependencies_are_there_and_writable():\n    \
         assert os.path.exists('web/node_modules/dep/index.js')\n    \
         os.makedirs('web/node_modules/.cache', exist_ok=True)\n    \
         open('web/node_modules/.cache/out', 'w').write('x')\n    \
         open('web/node_modules/dep/new.js', 'w').write('x')\n",
    );
    let before = copy.snapshot();
    let audited = audit(&copy, "src/price.py").await;
    assert!(!audited.rows.mutant.is_empty());
    assert!(copy.snapshot() == before, "the project was changed");
}
