//! Text that comes from a project's tests cannot steer the terminal it is shown in, for each
//! runner, with the real `chaos` binary.

mod common;

use common::php;
use common::project::Project;

/// Both outputs of `chaos` with `args`, after a look at every character in them.
fn shown(project: &Project, args: &[&str]) -> String {
    let output = project.chaos(args).output().unwrap();
    let all = [output.stdout, output.stderr].concat();
    let text = String::from_utf8(all).unwrap();
    let raw = |c: char| (c.is_control() && c != '\n' && c != '\t') || c == '\u{202e}';
    assert!(!text.contains(raw), "{text:?}");
    text
}

const PY: &str = "def net(a):\n    return a - 1\n";

#[test]
fn what_pytest_says_when_it_cannot_load_the_tests() {
    let project = Project::new();
    project.write("price.py", PY);
    project.write(
        "tests/test_price.py",
        "import price\nraise RuntimeError('\\x1b[31mred\\x07\\u202e\\n\\tnext')\n",
    );
    let text = shown(&project, &["audit", "price.py"]);
    assert!(text.contains("·[31mred··\n"), "{text}");
    assert!(text.contains("\tnext"), "{text}");
}

#[test]
fn the_name_of_a_vitest_test_that_fails() {
    let project = Project::new();
    project.write("package.json", r#"{"type": "module"}"#);
    project.write(
        "price.ts",
        "export function net(a: number): number {\n  return a - 1;\n}\n",
    );
    common::link_vitest(4, &project.repo.join("node_modules"));
    project.write(
        "price.test.ts",
        "import { expect, test } from 'vitest';\nimport { net } from './price';\n\
         test('one \\u001b[31m red', () => { expect(net(3)).toBe(5); });\n",
    );
    let text = shown(&project, &["audit", "price.ts"]);
    assert!(text.contains("price.test.ts > one ·[31m red"), "{text}");
}

#[test]
fn the_message_of_a_phpunit_test_that_fails() {
    let project = Project::new();
    let test = "<?php\nnamespace Tests;\nuse App\\Price;\nuse PHPUnit\\Framework\\TestCase;\n\
                final class PriceTest extends TestCase\n{\n\
                public static function prices(): array { return [\"\\e[31mred\" => [3]]; }\n\
                #[\\PHPUnit\\Framework\\Attributes\\DataProvider('prices')]\n\
                public function testNet(int $a): void\n\
                { self::assertSame(5, Price::net($a), \"\\e[32mgreen\\x07\"); }\n}\n";
    php::write(
        &project.repo,
        &[
            ("phpunit.xml", &php::config("", "")),
            ("bootstrap.php", php::BOOTSTRAP),
            (
                "src/Price.php",
                "<?php\nnamespace App;\nfinal class Price\n{\n\
                 public static function net(int $a): int { return $a - 1; }\n}\n",
            ),
            ("tests/PriceTest.php", test),
        ],
    );
    let text = shown(&project, &["audit", "src/Price.php"]);
    assert!(text.contains("·[31mred"), "{text}");
}

#[test]
fn what_a_failing_rust_test_prints() {
    let project = Project::new();
    let manifest = "[package]\nname = \"price\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    project.write("Cargo.toml", manifest);
    project.write(
        "src/lib.rs",
        "pub fn net(a: i32) -> i32 { a - 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    \
         fn less() { assert_eq!(super::net(3), 5, \"\\u{1b}[31mred\\u{7}\"); }\n}\n",
    );
    let text = shown(&project, &["audit", "src/lib.rs"]);
    assert!(text.contains("·[31mred·"), "{text}");
}
