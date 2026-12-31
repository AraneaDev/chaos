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

#[test]
fn phpunit_tells_the_reason() {
    let project = Project::new();
    let source = "<?php\nnamespace App;\nfinal class Price\n{\n\
                  public static function total(int $a, int $b): int { return $a + $b; }\n\
                  public static function net(int $a): int { return $a - 1; }\n}\n";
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
            ("src/Price.php", source),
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
