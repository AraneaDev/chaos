use super::*;
use crate::left_out::{Named, Reach};
use crate::mutant::Outcome;
use crate::project::git::test_git;
use crate::schedule::ONE_AT_A_TIME;
use std::fs;

struct Folder {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Folder {
    fn new() -> Folder {
        let tmp = tempfile::Builder::new()
            .prefix("t")
            .tempdir_in("/tmp")
            .unwrap();
        let root = tmp.path().canonicalize().unwrap().join("repo");
        fs::create_dir_all(&root).unwrap();
        Folder { _tmp: tmp, root }
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn user(&self) -> UserSettings {
        UserSettings {
            allowed_folders: vec![self.root.clone()],
            allow_project_commands: false,
            languages_off: vec![],
            host: crate::host::HostCheck::default(),
        }
    }

    /// The files a triage of the whole folder would audit, relative to it.
    fn sources(&self) -> Vec<String> {
        self.found().0
    }

    /// The same, with the notes of what was skipped.
    fn found(&self) -> (Vec<String>, Vec<String>) {
        let stop = CancellationToken::new();
        let paths = std::slice::from_ref(&self.root);
        let found = sources(paths, None, &self.user(), &stop).unwrap();
        let mut names: Vec<String> = (found.planned.iter())
            .map(|planned| shown_below(&planned.file, &self.root))
            .collect();
        names.sort();
        (names, found.notes)
    }
}

/// A repository of its own in `dir`, with everything in it committed.
fn repository(dir: &Path) {
    test_git(dir, &["init", "-q"]);
    test_git(dir, &["add", "-A"]);
    test_git(dir, &["commit", "-q", "-m", "start"]);
}

fn shown_below(file: &Path, root: &Path) -> String {
    file.strip_prefix(root).unwrap().display().to_string()
}

fn row(file: &str, score: Option<u8>, survived: usize, not_reached: usize) -> TriageRow {
    TriageRow {
        file: file.to_string(),
        run: None,
        possible: None,
        score_note: None,
        worst_possible: None,
        score,
        lowest_score: score,
        mutants: survived + not_reached + 4,
        survived,
        not_reached,
        not_measured: 0,
        ignored: 0,
        reused: 0,
        partial: false,
        skipped_tests: None,
        worst: None,
    }
}

#[test]
fn the_weakest_file_comes_first() {
    let mut rows = vec![
        row("a.py", Some(50), 2, 0),
        row("none.py", None, 0, 0),
        row("b.py", Some(50), 3, 1),
        row("untested.py", Some(0), 0, 6),
        row("c.py", Some(90), 1, 0),
        row("d.py", Some(20), 4, 0),
    ];
    weakest_first(&mut rows);
    let order: Vec<&str> = rows.iter().map(|r| r.file.as_str()).collect();
    assert_eq!(
        order,
        ["untested.py", "d.py", "b.py", "a.py", "c.py", "none.py"]
    );
}

#[test]
fn the_files_of_a_folder_are_told_without_an_audit() {
    let folder = Folder::new();
    folder.write("src/price.py", "a = 1\n");
    folder.write("src/tax.py", "a = (\n");
    folder.write("tests/test_price.py", "");
    let stop = CancellationToken::new();
    let below = files_in(&folder.root, &folder.user(), &stop).unwrap();
    // One that cannot be read as code is found too: only an audit reads it.
    let src = folder.root.join("src");
    let files = ["price.py", "tax.py"].map(|name| (src.join(name), src.clone()));
    assert_eq!(below.files, files);
    assert_eq!(below.failed, []);
    assert!(
        below.notes[0].contains("Skipped folders: tests"),
        "{:?}",
        below.notes
    );
}

#[test]
fn the_source_files_of_a_php_project_are_audited() {
    let folder = Folder::new();
    folder.write("composer.json", "{}");
    for rel in [
        "src/Shop.php",
        "src/Cart/Total.php",
        "src/Cart/Tests/Helper.php",
        "src/Cart/Fixtures/Rows.php",
        "src/ShopTest.php",
        "tests/Unit/CartTest.php",
        "tests/bootstrap.php",
        "database/migrations/2026_create_carts.php",
        "resources/views/cart.blade.php",
        "vendor/acme/pkg/src/A.php",
        "_ide_helper.php",
        "rector.php",
        ".php-cs-fixer.php",
    ] {
        folder.write(rel, "<?php\n$a = 1;\n");
    }
    folder.write("vendor/composer/installed.json", "{}");
    assert_eq!(folder.sources(), ["src/Cart/Total.php", "src/Shop.php"]);
    // Also when git has the packages.
    repository(&folder.root);
    assert_eq!(folder.sources(), ["src/Cart/Total.php", "src/Shop.php"]);
}

#[test]
fn tests_and_testutil_are_no_candidates() {
    let folder = Folder::new();
    let manifest = "[package]\nname = \"a\"\n";
    for (rel, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        ("a/Cargo.toml", manifest),
        (
            "a/src/lib.rs",
            "mod cart; mod build; #[cfg(test)] mod testutil; #[cfg(test)] mod tests;",
        ),
        ("a/src/cart.rs", "mod total; #[cfg(test)] mod rows;"),
        ("a/src/cart/total.rs", ""),
        ("a/src/build.rs", ""),
        ("a/src/bin/tool.rs", "fn main() {}"),
        // Only there for the tests, by their `mod` or by their place.
        ("a/src/testutil.rs", "mod deep;"),
        ("a/src/testutil/deep.rs", ""),
        ("a/src/tests.rs", ""),
        ("a/src/cart/rows.rs", ""),
        ("a/tests/it.rs", ""),
        ("a/tests/common/mod.rs", ""),
        ("a/benches/fast.rs", ""),
        ("a/examples/show.rs", ""),
        ("a/build.rs", "fn main() {}"),
        // Built, and from elsewhere.
        ("target/CACHEDIR.TAG", ""),
        ("target/debug/build/x/out/made.rs", ""),
        ("vendor/dep/Cargo.toml", manifest),
        ("vendor/dep/.cargo-checksum.json", "{}"),
        ("vendor/dep/src/lib.rs", ""),
    ] {
        folder.write(rel, text);
    }
    let expected = [
        "a/src/bin/tool.rs",
        "a/src/build.rs",
        "a/src/cart.rs",
        "a/src/cart/total.rs",
        "a/src/lib.rs",
    ];
    let (names, notes) = folder.found();
    assert_eq!(names, expected);
    let notes = notes.join("\n");
    assert!(notes.contains("9 files skipped as tests"), "{notes}");
    assert!(notes.contains("1 file the project leaves out"), "{notes}");
    repository(&folder.root);
    assert_eq!(folder.sources(), expected);
}

/// Python and Rust in one folder.
#[test]
fn rust_files_are_audited_beside_the_others() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("a.py", "a = 1\n");
    folder.write("Cargo.toml", "[package]\nname = \"a\"\n");
    folder.write("src/lib.rs", "pub fn f() {}\n");
    assert_eq!(folder.sources(), ["a.py", "src/lib.rs"]);
}

/// There `tests` names packages, whose folders hold the sources too.
#[test]
fn what_tests_names_is_audited_in_a_rust_project() {
    let folder = Folder::new();
    folder.write("Cargo.toml", "[package]\nname = \"a\"\n");
    folder.write("src/lib.rs", "pub fn f() {}\n");
    folder.write("crates/shop/Cargo.toml", "[package]\nname = \"shop\"\n");
    folder.write("crates/shop/src/lib.rs", "pub fn g() {}\n");
    for tests in ["[\".\", \"crates/shop\"]", "[\".\"]", "[\"crates/shop\"]"] {
        folder.write("chaos.toml", &format!("tests = {tests}\n"));
        folder.write("crates/shop/chaos.toml", "tests = [\".\"]\n");
        let expected = ["crates/shop/src/lib.rs", "src/lib.rs"];
        assert_eq!(folder.sources(), expected, "{tests}");
    }
}

/// They are among those not reached, and nothing else in the table tells which those are.
#[test]
fn the_unused_values_of_the_worst_pattern_are_named() {
    let mut worst = Survivor {
        line: 7,
        column: 9,
        function: "is_vowel".into(),
        mutator: crate::mutant::Mutator::Match,
        original: "'a' | 'e' | 'i'".into(),
        replacements: vec!["without 'a'".into()],
        numbers: vec![3],
        hints: vec![],
        unused_values: vec![],
        in_pattern: true,
    };
    let text = |worst: &Survivor| {
        let mut row = row("a.rs", Some(50), 1, 2);
        row.run = Some("abcdef".into());
        row.worst = Some(worst.clone());
        let mut out = String::new();
        TriageReport {
            files: vec![row],
            failed: vec![],
            not_run: vec![],
            left_out: vec![],
            max_files: 25,
            nothing_to_change: 0,
            seconds: 1,
            partial: false,
            diff_base: None,
            not_run_reason: None,
            error: None,
            notes: vec![],
        }
        .table(&mut out);
        out
    };
    assert_eq!(text(&worst).lines().count(), 2);
    worst.unused_values = [(4, "'e'"), (5, "'i'")]
        .map(|(number, value)| crate::report::UnusedValue {
            number,
            value: value.into(),
        })
        .to_vec();
    let text = text(&worst);
    assert!(
        text.ends_with("\n              No test uses 'e' (#4) or 'i' (#5) here.\n"),
        "{text}"
    );
}

/// What only the broken test noticed leaves the score, which goes up by that.
#[test]
fn a_file_does_not_move_down_when_one_of_its_tests_breaks() {
    let mut broken = row("broken.py", Some(62), 3, 0);
    (broken.possible, broken.lowest_score) = (Some(9), Some(28));
    let mut rows = vec![row("half.py", Some(50), 4, 0), broken];
    weakest_first(&mut rows);
    assert_eq!(rows[0].file, "broken.py");
}

#[test]
fn a_file_that_could_not_be_started_has_no_lowest_score() {
    let source = "def f(a, b):\n    return a > b\n";
    let reason = crate::schedule::reason::NO_JOB;
    let judge = |_: &crate::mutant::Mutant| Outcome::NotMeasured { reason };
    let mut report = crate::report::tests::all_judged(source, 20, judge, &["test_f"]);
    report.not_reached = 1;
    assert_eq!(row_of("f.py", &report).lowest_score, None);
    report.survived = 1;
    assert_eq!(row_of("f.py", &report).lowest_score, Some(0));
}

/// An agent that works until nothing is left looks at the first row.
#[test]
fn a_full_score_with_possible_weak_spots_is_not_the_end() {
    let source = "def f(a, b):\n    return a > b\n";
    let possible = |_: &crate::mutant::Mutant| Outcome::Possible {
        reach: Reach::Also,
        tests: Named::of(["test_f"]),
    };
    let report = crate::report::tests::all_judged(source, 20, possible, &["test_f"]);
    let count = report.possible;
    let mut open = row_of("open.py", &report);
    open.run = Some("7f3a2c".into());
    let mut unscored = open.clone();
    unscored.file = "unscored.py".into();
    (open.score, unscored.score) = (Some(100), None);
    open.lowest_score = Some(90);
    let mut rows = vec![
        row("none.py", None, 0, 0),
        row("done.py", Some(100), 0, 0),
        open,
        unscored,
    ];
    weakest_first(&mut rows);
    let order: Vec<&str> = rows.iter().map(|r| r.file.as_str()).collect();
    assert_eq!(order, ["unscored.py", "open.py", "done.py", "none.py"]);
    let json = serde_json::to_value(&rows).unwrap();
    assert_eq!(json[1]["possible"], count);
    assert!(json[1]["score_note"].is_string());
    assert_eq!(json[1]["worst_possible"]["left_out_tests"][0], "test_f");
    for key in ["possible", "score_note", "worst_possible"] {
        assert!(json[2].get(key).is_none(), "{key}");
    }
    let report = TriageReport {
        files: rows,
        failed: vec![],
        not_run: vec![],
        left_out: vec![],
        max_files: 25,
        nothing_to_change: 0,
        seconds: 1,
        partial: false,
        diff_base: None,
        not_run_reason: None,
        error: None,
        notes: vec![],
    };
    let text = report.text();
    for wanted in [
        format!("score 100, {count} possible weak spots open"),
        "worst possible: line 2".to_string(),
        "runs this code too: test_f.".to_string(),
        "After repairing the tests that were left out, or adding tests: verify 7f3a2c".to_string(),
    ] {
        assert!(text.contains(&wanted), "no {wanted:?} in {text}");
    }
}

#[test]
fn what_is_not_measured_stands_in_the_table() {
    let mut measured = row("a.py", Some(50), 2, 0);
    measured.not_measured = 26;
    let report = TriageReport {
        files: vec![measured, row("b.py", Some(60), 1, 0)],
        failed: vec![],
        not_run: vec![],
        left_out: vec![],
        max_files: 25,
        nothing_to_change: 0,
        seconds: 1,
        partial: false,
        diff_base: None,
        not_run_reason: None,
        error: None,
        notes: vec![],
    };
    let text = report.text();
    let lines: Vec<&str> = text.lines().filter(|line| line.contains(".py")).collect();
    assert!(lines[0].ends_with("   26 not measured"), "{text}");
    assert!(!lines[1].contains("not measured"), "{text}");
}

#[test]
fn what_earlier_runs_have_said_is_told_once() {
    let mut report = crate::report::tests::all_survived("x = 5 + 5\n", 20);
    let (mut notes, mut repeated) = (vec![], Repeated::new());
    for (file, run) in [("a.py", "1a"), ("b.py", "2b")] {
        report.notes = vec![format!("From run {run}: a test fails: x")];
        report.notes_of_file = report.notes.clone();
        take_notes(&mut notes, &mut repeated, &report, file);
    }
    report.notes = vec!["From run 3c: another".to_string()];
    take_notes(&mut notes, &mut repeated, &report, "c.py");
    assert!(notes.is_empty(), "{notes:?}");
    let told: Vec<String> = told_by_runs(repeated).collect();
    let expected = [
        "a.py, b.py: From runs 1a, 2b: a test fails: x",
        "c.py: From run 3c: another",
    ];
    assert_eq!(told, expected);
}

#[test]
fn the_same_tests_that_fail_are_one_reason_in_a_package() {
    let fails = |thread: u32| {
        AuditError::Failed(Failure::CargoTestsFail {
            names: vec!["tests::bad".to_string()],
            output: format!("thread 'tests::bad' ({thread}) panicked"),
            is_in_git: false,
        })
    };
    let failed = told_once(vec![
        Failed::new(&fails(1), "a.rs".to_string(), Some(Path::new("/p"))),
        Failed::new(&fails(2), "b.rs".to_string(), Some(Path::new("/p"))),
        Failed::new(&fails(3), "c.rs".to_string(), Some(Path::new("/q"))),
    ]);
    let files: Vec<&[String]> = failed.iter().map(|it| &it.files[..]).collect();
    assert_eq!(files, [&["a.rs", "b.rs"][..], &["c.rs"]]);
    assert!(failed[0].reason.contains("(1)"), "{failed:?}");
}

/// The same words about two files are two things to know, and about the project they are one.
#[test]
fn a_note_about_a_file_names_it() {
    let mut report = crate::report::tests::all_survived("x = 5 + 5\n", 20);
    report.notes = vec!["the copy is large".to_string(), "a test failed".to_string()];
    report.notes_of_file = vec!["a test failed".to_string()];
    let (mut notes, mut repeated) = (vec![], Repeated::new());
    take_notes(&mut notes, &mut repeated, &report, "a.py");
    take_notes(&mut notes, &mut repeated, &report, "b.py");
    let expected = [
        "the copy is large",
        "a.py: a test failed",
        "b.py: a test failed",
    ];
    assert_eq!(notes, expected);
}

#[test]
fn why_there_is_one_worker_is_told_once_for_all_languages() {
    let mut report = crate::report::tests::all_survived("x = 5 + 5\n", 20);
    let (mut notes, mut repeated) = (vec![], Repeated::new());
    report.fewer_workers_reason = Some(ONE_AT_A_TIME.to_string());
    for (file, allowed) in [("a.py", 4), ("b.ts", 4), ("c/d.php", 2)] {
        report.workers_allowed = Some(allowed);
        take_notes(&mut notes, &mut repeated, &report, file);
    }
    let expected = "`workers` is only used for Rust files. In the others, changes are tested one \
                    at a time, and more workers do not help with that.";
    assert_eq!(notes, [expected]);

    // The reason of a Rust file is about that file alone.
    notes.clear();
    report.fewer_workers_reason = Some("no test program has more tests".to_string());
    take_notes(&mut notes, &mut repeated, &report, "e.rs");
    report.fewer_workers_reason = None;
    take_notes(&mut notes, &mut repeated, &report, "f.py");
    assert!(notes.is_empty(), "{notes:?}");
}

/// A folder that Composer installs in is only one for PHP, outside git and in it.
#[test]
fn a_folder_of_composer_holds_no_packages_of_other_languages() {
    let folder = Folder::new();
    folder.write("composer.json", "{}");
    folder.write("package.json", "{}");
    folder.write("pyproject.toml", "");
    folder.write("lib/composer/installed.json", "{}");
    for rel in ["src/a.php", "lib/acme/b.php", "lib/acme/deep/c.php"] {
        folder.write(rel, "<?php\n$a = 1;\n");
    }
    folder.write("lib/a.py", "a = 1\n");
    folder.write("lib/acme/b.ts", "export const b = 1;\n");
    let expected = ["lib/a.py", "lib/acme/b.ts", "src/a.php"];
    let (names, notes) = folder.found();
    assert_eq!(names, expected);
    assert!(notes.iter().any(|note| note.contains("lib")), "{notes:?}");
    repository(&folder.root);
    assert_eq!(folder.sources(), expected);
}

#[test]
fn tests_and_packages_are_not_audited() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("package.json", "{}");
    folder.write("chaos.toml", "exclude = [\"migrations\"]\n");
    for rel in [
        "src/shop.py",
        "web/cart.ts",
        // The tests, by name and by folder.
        "tests/test_shop.py",
        "tests/helpers.py",
        "conftest.py",
        "test_root.py",
        "shop_test.py",
        "web/cart.test.ts",
        "web/cart.spec.js",
        "web/__tests__/more.ts",
        // Types only, packages, environments, hidden folders and what `exclude` names.
        "web/types.d.ts",
        "node_modules/left/index.js",
        "env/lib/inside.py",
        ".hidden/secret.py",
        ".eslintrc.js",
        "migrations/0001.py",
        // The configuration of a tool, and what is no source at all.
        "vitest.config.ts",
        "setup.py",
        "README.md",
        // Test doubles, fixtures, stories, setup of the tests and generated code.
        "web/__mocks__/api.ts",
        "web/__fixtures__/cart.ts",
        "fixtures/data.py",
        "shop/migrations/0002.py",
        "web/cart.stories.tsx",
        "web/cart.cy.ts",
        "web/vendor.min.js",
        "proto/shop_pb2.py",
        "vitest.setup.ts",
        "web/setupTests.ts",
        "noxfile.py",
        "docs/conf.py",
        "jest.setup.js",
    ] {
        folder.write(rel, "x = 1\n");
    }
    folder.write("env/pyvenv.cfg", "home = /usr\n");
    // A source file that is a link is not followed.
    std::os::unix::fs::symlink(
        folder.root.join("src/shop.py"),
        folder.root.join("linked.py"),
    )
    .unwrap();
    let (names, notes) = folder.found();
    assert_eq!(names, ["src/shop.py", "web/cart.ts"]);
    // Nothing is dropped without a word: what the filters skip is counted.
    let notes = notes.join("\n");
    assert!(
        notes.contains("24 files skipped as tests, fixtures, configuration or generated code"),
        "{notes}"
    );
    assert!(notes.contains("1 link"), "{notes}");
    assert!(notes.contains("not entered"), "{notes}");
    // The folders are named, and the way back is told.
    assert!(
        notes.contains(
            "Skipped folders: .hidden, env, fixtures, migrations, node_modules and 5 more."
        ),
        "{notes}"
    );
    assert!(
        notes.contains("To audit a skipped fixture, configuration, generated or hidden file anyway, name it or its folder. Tests, packages"),
        "{notes}"
    );
}

#[test]
fn naming_a_skipped_folder_or_file_audits_it() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    for rel in [
        "tests/helpers.py",
        "tests/test_shop.py",
        ".hidden/secret.py",
        "fixtures/data.py",
    ] {
        folder.write(rel, "x = 1\n");
    }
    let found = |rel: &str| {
        let stop = CancellationToken::new();
        let paths = [folder.root.join(rel)];
        let found = sources(&paths, None, &folder.user(), &stop).unwrap();
        let mut names: Vec<String> = (found.planned.iter())
            .map(|planned| shown_below(&planned.file, &folder.root))
            .collect();
        names.sort();
        let failed: Vec<String> = found.failed.iter().map(|(e, _)| e.to_string()).collect();
        (names, failed)
    };
    // Below a named folder only the parts below it count. A test stays a test by its name.
    assert_eq!(found("tests").0, ["tests/helpers.py"]);
    assert_eq!(found(".hidden").0, [".hidden/secret.py"]);
    // A named file is taken as it is.
    assert_eq!(found("fixtures/data.py").0, ["fixtures/data.py"]);
    // And then an audit judges it, as `chaos audit` would: a test file is refused, with a word.
    let (names, failed) = found("tests/test_shop.py");
    assert!(names.is_empty());
    assert!(failed[0].contains("is a test file"), "{failed:?}");
}

#[test]
fn the_values_of_triage_progress_strictly_increase() {
    let seen = Mutex::new(Vec::new());
    let on = |progress| seen.lock().unwrap().push(progress);
    let tracker = Tracker::new(&[2, 3], &on);
    tracker.start(0);
    tracker.audit(Progress { done: 1, total: 2 });
    tracker.audit(Progress { done: 2, total: 2 });
    // The next file starts where the first ended.
    tracker.start(1);
    tracker.audit(Progress { done: 3, total: 3 });
    tracker.finish();
    let seen = seen.into_inner().unwrap();
    let values: Vec<usize> = seen.iter().map(ProgressText::value).collect();
    for pair in values.windows(2) {
        assert!(pair[1] > pair[0], "{values:?}");
    }
    let last = seen.last().unwrap();
    assert_eq!(last.value(), last.limit(), "{seen:?}");
    assert_eq!(last.text(), "file 2 of 2, 5 of 5 mutants done");
}

#[test]
fn an_untracked_nested_repository_is_listed_from_its_own_top() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("src/a.py", "x = 1\n");
    repository(&folder.root);
    folder.write("inner/pyproject.toml", "");
    folder.write("inner/.gitignore", "dist/\n");
    folder.write("inner/pkg/b.py", "x = 1\n");
    folder.write("inner/dist/bundle.py", "x = 1\n");
    repository(&folder.root.join("inner"));
    assert_eq!(folder.sources(), ["inner/pkg/b.py", "src/a.py"]);
}

#[test]
fn a_gitlink_is_listed_from_its_own_top() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("src/a.py", "x = 1\n");
    folder.write("inner/pyproject.toml", "");
    folder.write("inner/.gitignore", "dist/\n");
    folder.write("inner/pkg/b.py", "x = 1\n");
    folder.write("inner/dist/bundle.py", "x = 1\n");
    let inner = folder.root.join("inner");
    repository(&inner);
    // As `git submodule add` records it, without fetching anything: a gitlink to the commit.
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&inner)
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    test_git(&folder.root, &["init", "-q"]);
    let cacheinfo = format!("160000,{},inner", head.trim());
    test_git(
        &folder.root,
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    );
    test_git(&folder.root, &["add", "pyproject.toml", "src"]);
    test_git(&folder.root, &["commit", "-q", "-m", "start"]);
    assert_eq!(folder.sources(), ["inner/pkg/b.py", "src/a.py"]);
}

#[test]
fn outside_git_a_nested_repository_keeps_its_ignored_files_out() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("src/a.py", "x = 1\n");
    folder.write("inner/pyproject.toml", "");
    folder.write("inner/.gitignore", "dist/\n");
    folder.write("inner/pkg/b.py", "x = 1\n");
    folder.write("inner/dist/bundle.py", "x = 1\n");
    repository(&folder.root.join("inner"));
    assert_eq!(folder.sources(), ["inner/pkg/b.py", "src/a.py"]);
}

#[test]
fn the_walk_stops_when_asked() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write("src/a.py", "x = 1\n");
    let stop = CancellationToken::new();
    stop.cancel();
    let paths = std::slice::from_ref(&folder.root);
    let found = sources(paths, None, &folder.user(), &stop).unwrap();
    assert!(found.stopped);
    assert!(found.planned.is_empty());
}

#[test]
fn a_folder_too_wide_for_one_file_is_a_failure_of_that_file() {
    let error = AuditError::Setup(SetupError::FolderTooWide {
        file: PathBuf::from("/tmp/a.py"),
        folder: PathBuf::from("/tmp"),
        why: "it is a system temporary folder",
    });
    assert!(!is_about_the_project(&error));
}

/// A file that is gone, or that lies outside the repository of the base, fails alone. A base
/// that git does not know fails for every file.
#[test]
fn a_changed_lines_error_stops_triage_only_when_it_is_about_the_project() {
    use crate::changed::ChangedError;
    let missing = ChangedError::Missing {
        path: PathBuf::from("/p/a.py"),
        source: std::io::Error::from(std::io::ErrorKind::NotFound),
    };
    let outside = ChangedError::Outside {
        file: PathBuf::from("/q/a.py"),
        top: PathBuf::from("/p"),
    };
    for error in [missing, outside] {
        assert!(!is_about_the_project(&AuditError::Changed(error)));
    }
    let unknown = ChangedError::Unknown {
        base: "nope".into(),
        top: PathBuf::from("/p"),
    };
    for error in [
        unknown,
        ChangedError::NoRepository(PathBuf::from("/p")),
        ChangedError::Git("broken".into()),
    ] {
        assert!(is_about_the_project(&AuditError::Changed(error)));
    }
}

#[test]
fn what_git_ignores_is_left_out() {
    let folder = Folder::new();
    folder.write("pyproject.toml", "");
    folder.write(".gitignore", "generated/\n*_gen.py\n");
    folder.write("shop.py", "x = 1\n");
    folder.write("gone.py", "x = 1\n");
    folder.write("generated/made.py", "x = 1\n");
    folder.write("shop_gen.py", "x = 1\n");
    test_git(&folder.root, &["init", "-q"]);
    test_git(&folder.root, &["add", "-A"]);
    test_git(&folder.root, &["commit", "-q", "-m", "start"]);
    // Not committed yet, and deleted without telling git.
    folder.write("new.py", "x = 1\n");
    fs::remove_file(folder.root.join("gone.py")).unwrap();
    assert_eq!(folder.sources(), ["new.py", "shop.py"]);
}

#[test]
fn more_files_than_the_limit_are_counted_and_not_hidden() {
    let counted = vec![
        ("a.py".to_string(), 3),
        ("b.py".to_string(), 9),
        ("c.py".to_string(), 1),
        ("d.py".to_string(), 9),
    ];
    let (chosen, left_out) = most_mutants_first(counted.clone(), 2);
    assert_eq!(chosen, ["b.py", "d.py"]);
    assert_eq!(left_out, ["a.py", "c.py"]);
    // Audited in that order too, so that a cut by the time keeps the same priority. What is left
    // out is told by name.
    let (chosen, left_out) = most_mutants_first(counted, 3);
    assert_eq!(chosen, ["b.py", "d.py", "a.py"]);
    assert_eq!(left_out, ["c.py"]);
}

#[test]
fn the_same_failure_is_told_once() {
    let failed = |reason: &str, file: &str| Failed {
        cause: reason.to_string(),
        reason: reason.to_string(),
        file: file.to_string(),
    };
    let failed = told_once(vec![
        failed("broken: line 1", "b.py"),
        failed("no pytest", "c.py"),
        failed("broken: line 1", "a.py"),
    ]);
    assert_eq!(
        failed,
        [
            FailedFile {
                reason: "broken: line 1".to_string(),
                files: vec!["a.py".to_string(), "b.py".to_string()],
            },
            FailedFile {
                reason: "no pytest".to_string(),
                files: vec!["c.py".to_string()],
            },
        ]
    );
}

#[test]
fn the_first_rust_file_of_each_workspace_gets_more_time() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["one", "two"] {
        fs::create_dir_all(tmp.path().join(name).join("src")).unwrap();
        let manifest = tmp.path().join(name).join("Cargo.toml");
        fs::write(manifest, "[package]\nname = \"a\"\n").unwrap();
    }
    let file = |name: &str| tmp.path().join(name);
    let builds = BuildFolders::default();
    let shares = |name: &str, left| super::shares(&file(name), left, &builds);
    assert_eq!(shares("one/src/a.py", 5), 5);
    assert_eq!(shares("one/src/a.rs", 5), 2);
    assert_eq!(shares("one/src/a.rs", 1), 1);
    let workspace = crate::rust::cargo::Workspace::for_tests(&file("one"));
    builds.of(&workspace, tmp.path()).unwrap();
    assert_eq!(shares("one/src/a.rs", 5), 5);
    assert_eq!(shares("two/src/a.rs", 5), 2);
}

#[test]
fn the_time_is_shared() {
    let s = Duration::from_secs;
    // An equal share of what is left.
    assert_eq!(share(s(60), 3, s(900)), Some(s(20)));
    // A file that used only 5 of its 20 seconds leaves 55 for the other two.
    assert_eq!(share(s(55), 2, s(900)), Some(Duration::from_millis(27_500)));
    // Never more than the project allows for one audit.
    assert_eq!(share(s(3600), 2, s(900)), Some(s(900)));
    // At least 10 seconds while that much is left, so a short limit still audits files.
    assert_eq!(share(s(35), 4, s(900)), Some(s(10)));
    assert_eq!(share(s(19), 2, s(900)), Some(s(10)));
    assert_eq!(share(s(10), 1, s(900)), Some(s(10)));
    // Never more than the project allows, also then.
    assert_eq!(share(s(35), 4, s(5)), Some(s(5)));
    // Less than 10 seconds left is no share: the rest is not run.
    assert_eq!(share(s(9), 1, s(900)), None);
}

#[test]
fn progress_never_goes_back() {
    let seen = Mutex::new(Vec::new());
    let on = |progress| seen.lock().unwrap().push(progress);
    let tracker = Tracker::new(&[10, 5], &on);
    tracker.start(0);
    tracker.audit(Progress { done: 4, total: 12 });
    // An audit can count fewer than the list did, as results it reused are not tested.
    tracker.audit(Progress {
        done: 12,
        total: 12,
    });
    tracker.start(1);
    tracker.audit(Progress { done: 1, total: 3 });
    tracker.audit(Progress { done: 3, total: 3 });
    tracker.finish();
    let seen = seen.into_inner().unwrap();
    for pair in seen.windows(2) {
        assert!(pair[1].done >= pair[0].done, "{seen:?}");
        assert!(pair[1].file >= pair[0].file, "{seen:?}");
    }
    assert!(
        seen.iter().all(|p| p.done <= p.total && p.files == 2),
        "{seen:?}"
    );
    let last = seen.last().unwrap();
    assert_eq!((last.done, last.total), (15, 15));
    assert_eq!(seen[1].text(), "file 1 of 2, 4 of 15 mutants done");
}
