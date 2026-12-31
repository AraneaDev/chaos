//! What a report says about tests that were skipped in the run without a change, for each runner,
//! with the real `chaos` binary.

mod common;

use common::php;
use common::project::Project;
use serde_json::Value;

fn run(project: &Project, args: &[&str]) -> String {
    let output = project.chaos(args).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    String::from_utf8(output.stdout).unwrap()
}

/// The one note about skipped tests, which the text and the data both have.
fn note_of(project: &Project, file: &str) -> String {
    let text = run(project, &["audit", "--fresh", file]);
    let json = run(project, &["audit", "--fresh", "--json", file]);
    let json: Value = serde_json::from_str(&json).unwrap();
    let notes = json["notes"].as_array().unwrap().iter();
    let notes = notes.map(|note| note.as_str().unwrap());
    let about: Vec<&str> = notes.filter(|note| note.contains("skipped")).collect();
    assert_eq!(about.len(), 1, "{json}");
    assert!(text.lines().any(|line| line == about[0]), "{text}");
    about[0].to_string()
}

const NOT_REACHED: &str = "were skipped in the run without a change, and changes that only they \
                           would reach count as not reached, so the score can be too low: ";

const PY: &str = "def total(a, b):\n    return a + b\n\n\ndef net(a):\n    return a - 1\n";
const PY_TESTS: &str = "\
import pytest
from price import net, total

def test_total():
    assert total(1, 2) == 3

@pytest.mark.skipif(True, reason='needs the firewall package')
def test_net():
    assert net(3) == 2

def test_inside():
    pytest.skip('no network here')

@pytest.mark.skip(reason='too slow')
def test_never():
    assert net(3) == 2

@pytest.mark.xfail(reason='a known fault')
def test_known():
    assert total(1, 2) == 4
";

fn python() -> Project {
    let project = Project::new();
    project.write("price.py", PY);
    project.write("tests/test_price.py", PY_TESTS);
    project
}

#[test]
fn pytest_tells_the_reason() {
    assert_eq!(
        note_of(&python(), "price.py"),
        format!(
            "3 of 5 tests {NOT_REACHED}tests/test_price.py::test_inside (no network here), \
             tests/test_price.py::test_net (needs the firewall package), \
             tests/test_price.py::test_never (too slow)."
        )
    );
}

#[test]
fn a_python_file_that_skips_as_a_whole_counts_as_one() {
    let project = python();
    let tests = "import pytest\npytest.importorskip('not_there_at_all')\n\
                 from price import net\ndef test_more():\n    assert net(3) == 2\n";
    project.write("tests/test_more.py", tests);
    let note = note_of(&project, "price.py");
    assert!(
        note.starts_with("3 of 5 tests and 1 whole test file were skipped"),
        "{note}"
    );
    assert!(
        note.contains(": tests/test_more.py (could not import 'not_there_at_all'"),
        "{note}"
    );
}

#[test]
fn triage_reuse_and_verify_tell_it_too() {
    let project = python();
    let note = note_of(&project, "price.py");
    let triage = run(&project, &["triage", "--fresh", "price.py"]);
    assert!(triage.contains(&format!("price.py: {note}")), "{triage}");
    let again = run(&project, &["audit", "price.py"]);
    assert!(again.contains(&format!(": {note}")), "{again}");
    let run_id = again.lines().next().unwrap().rsplit(' ').next().unwrap();
    let verify = run(&project, &["verify", run_id]);
    // There is no score in it.
    let short = note.replace(", so the score can be too low", "");
    assert!(verify.contains(&short), "{verify}");
}

#[test]
fn triage_tells_it_once_for_all_files() {
    let project = python();
    // Another file with a skipped test of its own, and one that both files have.
    project.write("tax.py", "def tax(a):\n    return a * 2\n");
    project.write(
        "tests/test_tax.py",
        "import pytest\nimport price\nfrom tax import tax\n\n\
         @pytest.mark.skipif(True, reason='needs a rate')\ndef test_tax():\n    assert tax(3) == 6\n",
    );
    project.write("full.py", "def full(a):\n    return a - 1\n");
    project.write(
        "tests/test_full.py",
        "from full import full\n\ndef test_full():\n    assert full(4) == 3\n    assert full(3) == 2\n",
    );
    let files = ["price.py", "tax.py", "full.py"];
    let expected = "4 tests were skipped in the audits of 2 files, and changes that only they \
                    would reach count as not reached, so the score can be too low: \
                    tests/test_price.py::test_inside (no network here), \
                    tests/test_price.py::test_net (needs the firewall package), \
                    tests/test_tax.py::test_tax (needs a rate) and 1 more.";
    // Also when all results are used again.
    for fresh in [&["triage", "--fresh"][..], &["triage"]] {
        let text = run(&project, &[fresh, &files].concat());
        let about: Vec<&str> = text.lines().filter(|l| l.contains("skipped")).collect();
        assert_eq!(about, [expected], "{text}");
        let json = run(&project, &[fresh, &["--json"], &files].concat());
        let json: Value = serde_json::from_str(&json).unwrap();
        let notes = json["notes"].as_array().unwrap().iter();
        let about: Vec<&Value> = notes
            .filter(|note| note.as_str().unwrap().contains("skipped"))
            .collect();
        assert_eq!(about, [expected], "{json}");
        // The data still tells which files it is about.
        for row in json["files"].as_array().unwrap() {
            let count = match row["file"].as_str().unwrap() {
                "price.py" => serde_json::json!(4),
                // With two of the other file, that may start a program that uses this one.
                "tax.py" => serde_json::json!(3),
                _ => Value::Null,
            };
            assert_eq!(row["skipped_tests"], count, "{row}");
        }
    }
}

#[test]
fn without_a_missed_change_nothing_is_said() {
    let project = python();
    project.write(
        "tests/test_rest.py",
        "from price import net, total\ndef test_rest():\n    assert net(4) == 3\n    \
         assert net(3) == 2\n    assert total(3, 3) == 6\n",
    );
    let text = run(&project, &["audit", "--fresh", "price.py"]);
    assert!(text.contains("score 100"), "{text}");
    assert!(!text.contains("skipped"), "{text}");
}

/// `price.py` with a test of `total` alone, and `net` for the tests of `more`.
fn python_with(file: &str, more: &str) -> Project {
    let project = Project::new();
    project.write("price.py", PY);
    let tests = "from price import total\ndef test_total():\n    assert total(1, 2) == 3\n    \
                 assert total(3, 3) == 6\n";
    project.write("tests/test_total.py", tests);
    project.write(file, more);
    project
}

const STARTS_IT: &str = "\
import subprocess
import pytest

@pytest.mark.skipif(True, reason='needs not-a-tool')
def test_net():
    subprocess.run(['./tool'], check=True)
";

const OTHERS: &str = "1 test that does not seem to load this file was skipped. If it would reach it \
                      in another way, such as by starting a program, those changes count as not \
                      reached, so the score can be too low: ";

#[test]
fn a_test_that_only_starts_the_file_is_told_with_words_of_its_own() {
    let project = python_with("tests/test_cli.py", STARTS_IT);
    project.write(
        "tool",
        "#!/usr/bin/env python3\nimport price\nassert price.net(3) == 2\n",
    );
    assert_eq!(
        note_of(&project, "price.py"),
        format!("{OTHERS}tests/test_cli.py::test_net (needs not-a-tool).")
    );
    // Another test of that file runs, as one that asks for the version does.
    let ran = "\ndef test_other():\n    pass\n";
    project.write("tests/test_cli.py", &format!("{STARTS_IT}{ran}"));
    assert!(note_of(&project, "price.py").starts_with(OTHERS));
}

#[test]
fn a_skipped_test_that_does_not_seem_to_load_the_file_is_mostly_silent() {
    // Everything is reached: `total` by its test, and there is no `net`.
    let project = python_with("tests/test_cli.py", STARTS_IT);
    project.write("price.py", "def total(a, b):\n    return a + b\n");
    let text = run(&project, &["audit", "--fresh", "price.py"]);
    assert!(text.contains(" 0 not reached"), "{text}");
    assert!(!text.contains("skipped"), "{text}");

    // It is off on every machine.
    let off = STARTS_IT.replace("skipif(True, ", "skip(");
    let project = python_with("tests/test_cli.py", &off);
    let text = run(&project, &["audit", "--fresh", "price.py"]);
    assert!(text.contains(" 14 not reached"), "{text}");
    assert!(!text.contains("skipped"), "{text}");
}

#[test]
fn a_reused_result_only_brings_the_note_that_belongs_to_it() {
    let of_net = "import pytest\nfrom price import net\n\
                  @pytest.mark.skipif(True, reason='no db')\ndef test_net():\n    \
                  assert net(3) == 2\n";
    let project = python_with("tests/test_net.py", of_net);
    let whole = run(&project, &["audit", "price.py"]);
    assert!(whole.contains("1 of 2 tests was skipped"), "{whole}");
    let part = run(&project, &["audit", "--lines", "1-2", "price.py"]);
    assert!(
        part.contains("score 100") && part.contains("earlier audit"),
        "{part}"
    );
    assert!(!part.contains("skipped"), "{part}");

    let project = python_with("tests/test_net.py", of_net);
    project.write(
        "price.py",
        &PY.replace("a - 1", "a - 1 if a else total(a, 0)"),
    );
    run(&project, &["audit", "--lines", "1-2", "price.py"]);
    run(&project, &["audit", "--lines", "5-6", "price.py"]);
    let whole = run(&project, &["audit", "price.py"]);
    assert_eq!(whole.matches("skipped").count(), 1, "{whole}");
    assert!(
        whole.contains("From run ") && whole.contains("count as not reached"),
        "{whole}"
    );
    // And once more, from the run that only used the others.
    let again = run(&project, &["audit", "price.py"]);
    assert_eq!(again.matches("skipped").count(), 1, "{again}");
}

/// A test that reaches everything and asks nothing, and one that would notice.
const WEAK: &str = "\
import pytest
import price

def test_weak():
    price.total(1, 2)
    price.net(3)

{}def test_good():
    assert price.net(3) == 2
";

#[test]
fn a_mark_that_a_hook_adds_can_depend_on_the_machine() {
    let project = python_with("tests/test_weak.py", &WEAK.replace("{}", ""));
    project.write("tests/test_total.py", "");
    let hook = "import pytest\ndef pytest_collection_modifyitems(items):\n    for item in items:\n        \
                if item.name == 'test_good':\n            \
                item.add_marker(pytest.mark.skip(reason='no tool'))\n";
    project.write("tests/conftest.py", hook);
    let note = note_of(&project, "price.py");
    assert_eq!(
        note,
        "1 of 2 tests was skipped here, which can be why a change survived: \
         tests/test_weak.py::test_good (no tool)."
    );

    // In the file itself it is off everywhere, in each of the ways to write it.
    project.write("tests/conftest.py", "");
    let off = "pytest.mark.skip(reason='slow')";
    for tests in [
        WEAK.replace("{}", &format!("@{off}\n")),
        WEAK.replace(
            "def test_good():",
            "class TestGood:\n  def test_good(self):",
        )
        .replace("{}", &format!("@{off}\n")),
        WEAK.replace("test_good():", "test_good(one):").replace(
            "{}",
            &format!("@pytest.mark.parametrize('one', [pytest.param(1, marks={off})])\n"),
        ),
    ] {
        project.write("tests/test_weak.py", &tests);
        let text = run(&project, &["audit", "--fresh", "price.py"]);
        assert!(text.contains(" 0 not reached"), "{text}");
        assert!(!text.contains("skipped"), "{text}");
    }
}

#[test]
fn a_test_that_ran_and_skips_while_it_is_cleaned_up_is_not_skipped() {
    let tests = "import pytest\nfrom price import net\n@pytest.fixture\ndef late():\n    yield\n    \
                 pytest.skip('late')\ndef test_net(late):\n    net(3)\n";
    let project = python_with("tests/test_net.py", tests);
    let text = run(&project, &["audit", "--fresh", "price.py"]);
    assert!(
        text.contains(" survived") && !text.contains("skipped"),
        "{text}"
    );
}

#[test]
fn a_reason_and_a_name_cannot_write_to_the_terminal() {
    let tests = "import pytest\nfrom price import net\n\
                 def test_a():\n    pytest.skip('\\x1b[2J\\x07 no\\rover')\n\
                 def test_b():\n    pytest.skip()\n";
    let project = python_with("tests/test_net.py", tests);
    let note = note_of(&project, "price.py");
    assert!(
        note.ends_with("::test_a (·[2J· no·over), tests/test_net.py::test_b."),
        "{note:?}"
    );
}

const TS: &str = "export function total(a: number, b: number) {\n  return a + b;\n}\n\
                  export function net(a: number) {\n  return a - 1;\n}\n";
const TS_TESTS: &str = "\
test('total', () => { expect(total(1, 2)).toBe(3); });
test.skip('net', () => { expect(net(3)).toBe(2); });
test.todo('more');
";

#[test]
fn vitest_tells_a_reason_when_the_test_gives_one() {
    let project = Project::new();
    project.write("package.json", r#"{"type": "module"}"#);
    project.write("price.ts", TS);
    let head = "import { expect, test } from 'vitest';\nimport { net, total } from './price';\n";
    let inside = "test('inside', (t) => { t.skip('no network here'); });\n";
    project.write("price.test.ts", &format!("{head}{TS_TESTS}{inside}"));
    for major in [4, 5] {
        let _ = std::fs::remove_dir_all(project.repo.join("node_modules"));
        common::link_vitest(major, &project.repo.join("node_modules"));
        assert_eq!(
            note_of(&project, "price.ts"),
            format!(
                "2 of 3 tests {NOT_REACHED}price.test.ts > inside (no network here), \
                 price.test.ts > net."
            )
        );
    }
}

#[test]
fn jest_gives_no_reason() {
    let project = Project::new();
    project.write(
        "package.json",
        r#"{"name": "p", "scripts": {"test": "jest"}}"#,
    );
    project.write(
        "babel.config.js",
        "module.exports = { presets: ['@babel/preset-typescript'], \
         plugins: ['@babel/plugin-transform-modules-commonjs'] };",
    );
    project.write("price.ts", TS);
    let head = "import { net, total } from './price';\n";
    let more = "test.skip('other', () => {});\n";
    project.write("price.test.ts", &format!("{head}{TS_TESTS}{more}"));
    common::link_jest(30, &project.repo.join("node_modules"));
    assert_eq!(
        note_of(&project, "price.ts"),
        format!("2 of 3 tests {NOT_REACHED}price.test.ts > net, price.test.ts > other.")
    );
}

const PRICE_PHP: &str = "<?php\nnamespace App;\nfinal class Price\n{\n\
                          public static function total(int $a, int $b): int { return $a + $b; }\n\
                          public static function net(int $a): int { return $a - 1; }\n}\n";

#[test]
fn phpunit_tells_the_reason() {
    let project = Project::new();
    let tests = |name: &str, body: &str| {
        format!(
            "<?php\nnamespace Tests;\nuse App\\Price;\nuse PHPUnit\\Framework\\Attributes\\RequiresPhpExtension;\n\
             use PHPUnit\\Framework\\TestCase;\nfinal class {name} extends TestCase\n{{\n{body}\n}}\n"
        )
    };
    let a = tests(
        "ATest",
        "public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }\n\
         #[RequiresPhpExtension('not_there')]\n\
         public function testNet(): void { self::assertSame(2, Price::net(3)); }\n\
         public function testInside(): void { self::markTestSkipped('No network here.'); }\n\
         public function testLater(): void { self::markTestIncomplete('not written yet'); }",
    );
    let b = tests(
        "BTest",
        "public static function setUpBeforeClass(): void { self::markTestSkipped('no server'); }\n\
         public function testOne(): void { self::assertSame(2, Price::net(3)); }\n\
         public function testTwo(): void { self::assertSame(2, Price::net(3)); }",
    );
    php::write(
        &project.repo,
        &[
            ("phpunit.xml", &php::config("", "")),
            ("bootstrap.php", php::BOOTSTRAP),
            ("src/Price.php", PRICE_PHP),
            ("tests/ATest.php", &a),
            ("tests/BTest.php", &b),
        ],
    );
    // PHPUnit 13 says more about it than PHPUnit 12.
    let note = note_of(&project, "src/Price.php").replace(", but it is not loaded", "");
    assert_eq!(
        note,
        format!(
            "5 of 6 tests {NOT_REACHED}all 2 tests of Tests\\BTest (no server), \
             Tests\\ATest::testInside (No network here), \
             Tests\\ATest::testNet (PHP extension not_there is required) and 1 more."
        )
    );
}

#[test]
fn a_phpunit_test_of_which_nothing_shows_the_file_is_told() {
    let project = Project::new();
    let class = |name: &str, body: &str| {
        format!(
            "<?php\nnamespace Tests;\nuse PHPUnit\\Framework\\TestCase;\n\
             final class {name} extends TestCase\n{{\n{body}\n}}\n"
        )
    };
    let a = class(
        "ATest",
        "public function testTotal(): void { self::assertSame(3, \\App\\Price::total(1, 2)); }",
    );
    let b = class(
        "BTest",
        "public function testNet(): void { self::markTestSkipped('needs a tool'); }",
    );
    php::write(
        &project.repo,
        &[
            ("phpunit.xml", &php::config("", "")),
            ("bootstrap.php", php::BOOTSTRAP),
            ("src/Price.php", PRICE_PHP),
            ("tests/ATest.php", &a),
            ("tests/BTest.php", &b),
        ],
    );
    let note = format!("{OTHERS}Tests\\BTest::testNet (needs a tool).");
    assert_eq!(note_of(&project, "src/Price.php"), note);
    // Another test of that class runs.
    let ran =
        "public function testOther(): void { self::assertTrue(true); }\npublic function testNet";
    let b = b.replace("public function testNet", ran);
    project.write("tests/BTest.php", &b);
    assert_eq!(note_of(&project, "src/Price.php"), note);
}

#[test]
fn cargo_tells_the_reason_of_an_ignored_test() {
    let project = Project::new();
    let manifest = "[package]\nname = \"price\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    project.write("Cargo.toml", manifest);
    let code =
        "pub fn total(a: i32, b: i32) -> i32 { a + b }\npub fn net(a: i32) -> i32 { a - 1 }\n";
    let tests = "#[cfg(test)]\nmod tests {\n    use super::*;\n\
                 #[test] fn sum() { assert_eq!(total(1, 2), 3); assert_eq!(total(0, 0), 0); }\n\
                 #[test] #[ignore = \"needs a server\"] fn less() { assert_eq!(net(3), 2); }\n\
                 #[test] #[ignore] fn more() {}\n}\n";
    project.write("src/lib.rs", &format!("{code}{tests}"));
    assert_eq!(
        note_of(&project, "src/lib.rs"),
        format!("2 of 3 tests {NOT_REACHED}tests::less (needs a server), tests::more.")
    );
}
