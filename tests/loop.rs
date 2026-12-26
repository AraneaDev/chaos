//! The daily loop, through the real `chaos mcp`, once for each of pytest, vitest and PHPUnit: triage a
//! project, audit its weakest file, add a test, verify, ignore what no test needs to notice,
//! audit again, change the statement of the ignored change, and audit the changed lines.

mod common;

use common::php;
use common::project::{PRICE_TESTS, PRICE_TS_TESTS, Project};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use std::process::Command;

/// What differs between the languages. The code is the same in all: `discount` misses the
/// limit at 100, and its statement `amount > 100` is on `line`.
struct Sample {
    project: Project,
    file: &'static str,
    /// A second file whose tests catch everything, so it comes after `file` in the triage.
    other: &'static str,
    tests: &'static str,
    /// The tests with one that uses exactly 100.
    tests_with_limit: String,
    amount: &'static str,
    /// The statement of the limit, and the same statement changed.
    statement: (&'static str, &'static str),
    line: u64,
}

fn python() -> Sample {
    let project = Project::priced();
    project.write("tax.py", "def tax(amount):\n    return amount * 3\n");
    project.write(
        "tests/test_tax.py",
        "from tax import tax\n\n\ndef test_tax():\n    assert tax(2) == 6\n",
    );
    let limit = "\n\ndef test_limit():\n    assert discount(100) == 100\n";
    Sample {
        project,
        file: "price.py",
        other: "tax.py",
        tests: "tests/test_price.py",
        tests_with_limit: format!("{PRICE_TESTS}{limit}"),
        amount: "amount",
        statement: ("if amount > 100:", "if amount > 100 and amount < 10000:"),
        line: 6,
    }
}

fn vitest() -> Sample {
    let project = Project::priced_typescript();
    project.write(
        "tax.ts",
        "export function tax(amount: number) {\n  return amount * 3;\n}\n",
    );
    project.write(
        "tax.test.ts",
        "import { expect, test } from 'vitest';\nimport { tax } from './tax';\n\n\
         test('tax', () => {\n  expect(tax(2)).toBe(6);\n});\n",
    );
    let limit = "\ntest('limit', () => {\n  expect(discount(100)).toBe(100);\n});\n";
    Sample {
        project,
        file: "price.ts",
        other: "tax.ts",
        tests: "price.test.ts",
        tests_with_limit: format!("{PRICE_TS_TESTS}{limit}"),
        amount: "amount",
        statement: (
            "if (amount > 100) {",
            "if (amount > 100 && amount < 10000) {",
        ),
        line: 2,
    }
}

const PRICE_PHP: &str = "<?php
namespace App;
final class Price
{
    public static function discount(int $amount): int
    {
        if ($amount > 100) {
            return $amount - 10;
        }
        return $amount;
    }
}
";

fn phpunit() -> Sample {
    let project = Project::new();
    let test = |class: &str, body: &str| {
        format!(
            "<?php\nnamespace Tests;\nuse App\\{class};\nfinal class {class}Test extends \
             \\PHPUnit\\Framework\\TestCase\n{{\n    public function test{class}(): void\n    \
             {{\n{body}    }}\n}}\n"
        )
    };
    let discount = "        self::assertSame(190, Price::discount(200));\n        \
                    self::assertSame(50, Price::discount(50));\n";
    let limit = "        self::assertSame(100, Price::discount(100));\n";
    let tax = "<?php\nnamespace App;\nfinal class Tax\n{\n    public static function of(int $amount): \
               int\n    {\n        return $amount * 3;\n    }\n}\n";
    // Beside the tests, so that it is no source file.
    let config = php::config("", "").replace("bootstrap.php", "tests/bootstrap.php");
    let bootstrap = php::BOOTSTRAP.replace("__DIR__ . '/'", "__DIR__ . '/../'");
    let files = [
        (
            "composer.json",
            "{\"autoload\": {\"psr-4\": {\"App\\\\\": \"src/\"}}}",
        ),
        ("chaos.toml", "workers = 1\ntime_limit = 300\n"),
        ("phpunit.xml", &config),
        ("tests/bootstrap.php", &bootstrap),
        ("src/Price.php", PRICE_PHP),
        ("src/Tax.php", tax),
        ("tests/PriceTest.php", &test("Price", discount)),
        (
            "tests/TaxTest.php",
            &test("Tax", "        self::assertSame(6, Tax::of(2));\n"),
        ),
        (".gitignore", "/vendor/\n"),
    ];
    php::write(&project.repo, &files);
    Sample {
        project,
        file: "src/Price.php",
        other: "src/Tax.php",
        tests: "tests/PriceTest.php",
        tests_with_limit: test("Price", &format!("{discount}{limit}")),
        amount: "$amount",
        statement: (
            "if ($amount > 100) {",
            "if ($amount > 100 && $amount < 10000) {",
        ),
        line: 7,
    }
}

async fn start(project: &Project) -> RunningService<RoleClient, ()> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.arg("mcp");
    project.env(&mut command);
    let transport = TokioChildProcess::new(tokio::process::Command::from(command)).unwrap();
    ().serve(transport).await.unwrap()
}

/// Calls `tool` and returns the result as plain JSON, after checking that it is no error. Every
/// audit tests everything again, so the loop never depends on what an earlier test left.
async fn call(client: &RunningService<RoleClient, ()>, tool: &'static str, input: Value) -> Value {
    let mut input = input;
    if tool == "audit" || tool == "triage" {
        input["fresh"] = json!(true);
    }
    call_reusing(client, tool, input).await
}

/// The same, as a person calls it: an audit may use what earlier ones measured.
async fn call_reusing(
    client: &RunningService<RoleClient, ()>,
    tool: &'static str,
    input: Value,
) -> Value {
    let arguments = input.as_object().unwrap().clone();
    let request = CallToolRequestParams::new(tool).with_arguments(arguments);
    let result = serde_json::to_value(client.call_tool(request).await.unwrap()).unwrap();
    assert_eq!(result["isError"], json!(false), "{tool} {input}: {result}");
    result
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

/// The number of the survivor that turns `original` into `replacement`, if it survived.
fn survivor(report: &Value, original: &str, replacement: &str) -> Option<u64> {
    report["survivors"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|place| {
            let changes = place["replacements"].as_array().unwrap();
            let at = changes.iter().position(|change| change == replacement)?;
            (place["original"] == original).then(|| place["numbers"][at].as_u64().unwrap())
        })
}

fn has_change(list: &Value, replacement: &str) -> bool {
    (list.as_array().unwrap().iter()).any(|change| change["replacement"] == replacement)
}

async fn daily_loop(sample: Sample) {
    let Sample { project, file, .. } = &sample;
    let limit = format!("{} > 100", sample.amount);
    let limit_too = format!("{} >= 100", sample.amount);
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "start"],
    ] {
        common::git(&project.repo, args);
    }
    let client = start(project).await;

    // Triage: the file whose tests miss the limit comes first.
    let triage = call(&client, "triage", json!({"paths": ["."]})).await;
    let rows = triage["structuredContent"]["files"].as_array().unwrap();
    let files: Vec<&str> = rows
        .iter()
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    assert_eq!(files, [*file, sample.other], "{triage}");
    assert!(
        rows[0]["score"].as_u64() < rows[1]["score"].as_u64(),
        "{triage}"
    );
    assert!(
        text(&triage).contains(&format!("Everything about {file}")),
        "{triage}"
    );

    // The next step of the day, as a person takes it: the audit of the weakest file uses what
    // the triage measured, though the triage gave that file only its share of the time.
    let reused = call_reusing(&client, "audit", json!({"file": file})).await;
    let count = reused["structuredContent"]["reused"].as_u64().unwrap();
    assert!(count > 0, "{reused}");
    assert!(
        text(&reused).contains("come from an earlier audit"),
        "{reused}"
    );

    // Audit the weakest file: the limit survives, and the text says what to do next.
    let audit = call(&client, "audit", json!({"file": file})).await;
    let report = &audit["structuredContent"];
    let run = report["run"].as_str().unwrap();
    assert!(survivor(report, &limit, &limit_too).is_some(), "{audit}");
    let above = survivor(report, "100", "100 + 1").expect("101 is not tested");
    assert!(
        text(&audit).ends_with(&format!("\nAfter adding tests: verify {run}\n")),
        "{audit}"
    );
    let mutants = report["mutants"].as_u64().unwrap();

    // A test of exactly 100, and verify: the limit is caught now, 101 is still missed.
    project.write(sample.tests, &sample.tests_with_limit);
    let verify = call(&client, "verify", json!({"runId": run})).await;
    let checked = &verify["structuredContent"];
    assert!(has_change(&checked["now_caught"], &limit_too), "{verify}");
    assert!(has_change(&checked["still_missed"], "100 + 1"), "{verify}");
    assert_eq!(checked["gone"], json!([]), "{verify}");

    // No caller passes 101, so that change is set aside.
    let reason = "No caller passes 101.";
    let input = json!({"runId": run, "mutants": [above], "reason": reason});
    let ignored = call(&client, "ignore", input).await;
    assert!(text(&ignored).contains(reason), "{ignored}");
    assert!(project.repo.join(".chaos/ignored.json").is_file());

    // Audit again: the ignored change is not run, and it is counted.
    let again = call(&client, "audit", json!({"file": file})).await;
    let report = &again["structuredContent"];
    assert_eq!(report["mutants"].as_u64(), Some(mutants), "{again}");
    assert_eq!(report["not_scored"]["ignored"], 1, "{again}");
    assert_eq!(report["ignored_mutants"][0]["reason"], reason, "{again}");
    assert_eq!(survivor(report, "100", "100 + 1"), None, "{again}");
    assert_eq!(survivor(report, &limit, &limit_too), None, "{again}");
    assert_eq!(report["outdated_ignored"], json!([]), "{again}");

    // A changed statement is other code: its change of 101 is tested again, and the entry
    // that matches nothing any more is named.
    let path = project.repo.join(file);
    let code = std::fs::read_to_string(&path).unwrap();
    let (old, new) = sample.statement;
    assert_eq!(code.matches(old).count(), 1);
    std::fs::write(&path, code.replace(old, new)).unwrap();
    let changed = call(&client, "audit", json!({"file": file})).await;
    let report = &changed["structuredContent"];
    assert_eq!(report["not_scored"]["ignored"], 0, "{changed}");
    assert!(survivor(report, "100", "100 + 1").is_some(), "{changed}");
    assert_eq!(report["outdated_ignored"][0]["reason"], reason, "{changed}");
    assert!(
        text(&changed).contains("matches nothing in this file any more"),
        "{changed}"
    );
    let whole = report["mutants"].as_u64().unwrap();

    // Only the changed line, from git: the test file changed too, and is not audited.
    let input = json!({"file": file, "diffBase": "HEAD"});
    let diff = call(&client, "audit", input).await;
    let report = &diff["structuredContent"];
    let line = sample.line;
    assert_eq!(report["diff_base"], "HEAD", "{diff}");
    assert_eq!(
        report["changed_lines"],
        json!([{"from": line, "to": line}]),
        "{diff}"
    );
    let places = report["survivors"].as_array().unwrap();
    assert!(places.iter().all(|place| place["line"] == line), "{diff}");
    assert!(survivor(report, "100", "100 + 1").is_some(), "{diff}");
    let fewer = report["mutants"].as_u64().unwrap();
    assert!(0 < fewer && fewer < whole, "{diff}");
    assert_eq!(project.sandboxes(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daily_loop_with_pytest() {
    daily_loop(python()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daily_loop_with_vitest() {
    daily_loop(vitest()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daily_loop_with_phpunit() {
    daily_loop(phpunit()).await;

    // Only some lines, as a person names them.
    let sample = phpunit();
    let client = start(&sample.project).await;
    let input = json!({"file": sample.file, "lines": {"start": 7, "end": 7}});
    let audit = call(&client, "audit", input).await;
    let report = &audit["structuredContent"];
    assert_eq!(report["lines"], json!([{"from": 7, "to": 7}]), "{audit}");
    let places = report["survivors"].as_array().unwrap();
    assert!(!places.is_empty(), "{audit}");
    assert!(places.iter().all(|place| place["line"] == 7), "{audit}");
}
