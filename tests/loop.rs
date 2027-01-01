//! The daily loop, through the real `chaos mcp`, once for each of pytest, vitest, PHPUnit and cargo:
//! triage a project, audit its weakest file, add a test, verify, ignore what no test needs to notice,
//! audit again, change the statement of the ignored change, and audit the changed lines. After it what
//! is different for Rust: what a build costs, and tests in the file itself.

mod common;

use common::php;
use common::project::{PRICE_TESTS, PRICE_TS_TESTS, Project};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
    /// What two changes make of `amount > 100`, and of its 100.
    at_limit: &'static str,
    above: &'static str,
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
        at_limit: "amount >= 100",
        above: "100 + 1",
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
        at_limit: "amount >= 100",
        above: "100 + 1",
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
        at_limit: "$amount >= 100",
        above: "100 + 1",
        statement: (
            "if ($amount > 100) {",
            "if ($amount > 100 && $amount < 10000) {",
        ),
        line: 7,
    }
}

fn cargo() -> Sample {
    let project = Project::priced_rust();
    project.write("src/lib.rs", "pub mod price;\npub mod tax;\n");
    project.write(
        "src/price.rs",
        "pub fn discount(amount: i32) -> i32 {\n    if amount > 100 {\n        \
         return amount - 10;\n    }\n    amount\n}\n",
    );
    project.write(
        "src/tax.rs",
        "pub fn tax(amount: i32) -> i32 {\n    amount * 3\n}\n",
    );
    let tax = "#[test]\nfn tax() {\n    assert_eq!(price::tax::tax(2), 6);\n}\n";
    project.write("tests/tax.rs", tax);
    let tests = "use price::price::discount;\n\n#[test]\nfn a_discount() {\n    \
                 assert_eq!(discount(200), 190);\n    assert_eq!(discount(50), 50);\n}\n";
    project.write("tests/price.rs", tests);
    let limit = "\n#[test]\nfn the_limit() {\n    assert_eq!(discount(100), 100);\n}\n";
    Sample {
        project,
        file: "src/price.rs",
        other: "src/tax.rs",
        tests: "tests/price.rs",
        tests_with_limit: format!("{tests}{limit}"),
        amount: "amount",
        at_limit: "(amount) >= (100)",
        above: "101",
        statement: ("if amount > 100 {", "if amount > 100 && amount < 10000 {"),
        line: 2,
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
    assert!(
        survivor(report, &limit, sample.at_limit).is_some(),
        "{audit}"
    );
    let above = survivor(report, "100", sample.above).expect("101 is not tested");
    assert!(
        text(&audit).ends_with(&format!("\nAfter adding tests: verify {run}\n")),
        "{audit}"
    );
    let mutants = report["mutants"].as_u64().unwrap();

    // A test of exactly 100, and verify: the limit is caught now, 101 is still missed.
    project.write(sample.tests, &sample.tests_with_limit);
    let verify = call(&client, "verify", json!({"runId": run})).await;
    let checked = &verify["structuredContent"];
    assert!(
        has_change(&checked["now_caught"], sample.at_limit),
        "{verify}"
    );
    assert!(
        has_change(&checked["still_missed"], sample.above),
        "{verify}"
    );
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
    assert_eq!(survivor(report, "100", sample.above), None, "{again}");
    assert_eq!(survivor(report, &limit, sample.at_limit), None, "{again}");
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
    assert!(survivor(report, "100", sample.above).is_some(), "{changed}");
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
    assert!(survivor(report, "100", sample.above).is_some(), "{diff}");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daily_loop_with_cargo() {
    daily_loop(cargo()).await;
}

/// Runs `chaos` with `--json` and gives what it says.
fn chaos_json(project: &Project, args: &[&str]) -> Value {
    chaos_json_with(project, &[], args)
}

fn chaos_json_with(project: &Project, variables: &[(&str, &Path)], args: &[&str]) -> Value {
    let mut chaos = project.chaos(args);
    chaos.arg("--json").envs(variables.iter().copied());
    let output = chaos.output().unwrap();
    let (out, err) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(output.status.success(), "{args:?}: {err}");
    assert_eq!(folders_of_builds(project), 0, "{args:?}");
    assert_eq!(project.sandboxes(), 0, "{args:?}");
    serde_json::from_str(&out).unwrap()
}

fn folders_of_builds(project: &Project) -> usize {
    let folder = project.base().join(".cache/chaos/builds");
    std::fs::read_dir(folder).map_or(0, |entries| entries.count())
}

/// A build script that leaves a line in `file` each time that it runs.
fn counting(file: &Path) -> String {
    format!(
        "use std::io::Write;\nfn main() {{\n    let file = std::fs::OpenOptions::new()\
         .create(true).append(true).open({file:?});\n    writeln!(file.unwrap(), \"1\").unwrap();\n}}\n"
    )
}

fn lines_in(file: &Path) -> usize {
    std::fs::read_to_string(file).map_or(0, |text| text.lines().count())
}

/// Of the changes one does not compile, one is for another system, some are in a function that a
/// constant uses, some are caught, one survives and some are not reached.
const EVERY_KIND_RS: &str = "\
#[derive(Debug, PartialEq)]
pub struct N(i32);
impl std::ops::Add for N {
    type Output = N;
    fn add(self, o: N) -> N {
        N(self.0 + o.0)
    }
}
pub fn sum(a: N, b: N) -> N {
    a + b
}
#[cfg(windows)]
pub fn elsewhere(a: i32) -> i32 {
    a + 1
}
pub fn is_large(a: i32) -> bool {
    a > 100
}
pub fn unused(a: i32) -> i32 {
    a * 2
}
pub const fn twice(a: usize) -> usize {
    a * 2
}
pub const SIZES: [u8; twice(2)] = [0; 4];
#[test]
fn adds() {
    assert_eq!(sum(N(1), N(2)), N(3));
    assert!(is_large(200) && !is_large(3));
}
";

#[test]
fn a_second_audit_of_a_rust_file_builds_nothing() {
    let project = Project::priced_rust();
    let count = project.base().join("count");
    project.write("build.rs", &counting(&count));
    project.write("src/lib.rs", EVERY_KIND_RS);
    let before = project.fingerprint();

    let first = chaos_json(&project, &["audit", "src/lib.rs"]);
    let reasons: Vec<&str> = (first["not_compiled"].as_array().unwrap().iter())
        .map(|change| change["reason"].as_str().unwrap())
        .collect();
    for reason in [
        "it does not compile",
        "not compiled here",
        "a constant uses this function",
    ] {
        assert!(reasons.iter().any(|r| r.starts_with(reason)), "{first}");
    }
    assert!(first["survived"].as_u64() > Some(0), "{first}");
    assert!(first["not_reached"].as_u64() > Some(0), "{first}");
    assert!(first["phases_ms"]["building"].as_u64() > Some(0), "{first}");
    let built = lines_in(&count);
    assert!(built > 0);

    // What cargo leaves in the project changes nothing.
    project.write("target/CACHEDIR.TAG", "");
    project.write("target/debug/price", "1");
    let second = chaos_json(&project, &["audit", "src/lib.rs"]);
    assert_eq!(lines_in(&count), built, "it was built again: {second}");
    assert_eq!(second["phases_ms"]["building"], 0, "{second}");
    assert_eq!(second["reused_from"][0]["run"], first["run"], "{second}");
    for key in [
        "score",
        "killed",
        "survived",
        "not_reached",
        "not_scored",
        "survivors",
        "not_compiled",
        "partial",
    ] {
        assert_eq!(second[key], first[key], "{key}");
    }
    let output = project.chaos(&["audit", "src/lib.rs"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    // What only the build says of a change is no result.
    let reused = &second["reused"];
    let all = format!("{reused} of {reused} results come from an earlier audit");
    assert!(text.contains(&all), "{text}");
    assert!(
        !text.contains("Ran 0") && !text.contains("not reused"),
        "{text}"
    );
    std::fs::remove_dir_all(project.repo.join("target")).unwrap();
    assert_eq!(project.fingerprint(), before);

    // Another audit is needed after any change, also one in the build script.
    project.write("build.rs", &(counting(&count) + "// changed\n"));
    let third = chaos_json(&project, &["audit", "src/lib.rs"]);
    assert_eq!(third["reused"], 0, "{third}");
    assert!(lines_in(&count) > built);
}

#[test]
fn what_a_build_left_out_is_told_when_only_some_is_reused() {
    let project = Project::priced_rust();
    project.write("src/lib.rs", EVERY_KIND_RS);
    // The first lines, with the change that does not compile.
    let some = chaos_json(&project, &["audit", "src/lib.rs", "--lines", "1-11"]);
    let some = some["not_compiled"].as_array().unwrap().len();
    let all = chaos_json(&project, &["audit", "src/lib.rs"]);
    let fresh = chaos_json(&project, &["audit", "src/lib.rs", "--fresh"]);
    assert!(all["reused"].as_u64() > Some(0), "{all}");
    assert!(all["phases_ms"]["building"].as_u64() > Some(0), "{all}");
    let of_fresh = fresh["not_compiled"].as_array().unwrap().len();
    assert!(0 < some && some < of_fresh, "{some} of {fresh}");
    assert_eq!(all["not_compiled"], fresh["not_compiled"]);
}

#[test]
fn a_new_test_in_the_same_rust_file() {
    let project = Project::priced_rust();
    let source = std::fs::read_to_string(project.repo.join("src/lib.rs")).unwrap();
    let audit = chaos_json(&project, &["audit", "src/lib.rs"]);
    let run = audit["run"].as_str().unwrap();
    let above = survivor(&audit, "100", "101").unwrap();
    assert!(survivor(&audit, "price > 100", "(price) >= (100)").is_some());

    // Set aside before the tests change, and it stays so after that.
    let number = above.to_string();
    let args = ["ignore", run, &number, "--reason", "No price is 101."];
    project.chaos(&args).assert().success();
    let limit =
        "    #[test]\n    fn the_limit() {\n        assert_eq!(reduced(100), 100);\n    }\n}\n";
    let with_limit = source.trim_end().strip_suffix('}').unwrap().to_string() + limit;
    project.write("src/lib.rs", &with_limit);
    let verify = chaos_json(&project, &["verify", run]);
    assert!(
        has_change(&verify["now_caught"], "(price) >= (100)"),
        "{verify}"
    );
    assert!(has_change(&verify["still_missed"], "true"), "{verify}");
    assert_eq!(verify["gone"], json!([]), "{verify}");
    assert_eq!(verify["ignored"], 1, "{verify}");

    let again = chaos_json(&project, &["audit", "src/lib.rs"]);
    assert_eq!(again["not_scored"]["ignored"], 1, "{again}");
    assert_eq!(again["outdated_ignored"], json!([]), "{again}");

    // Only some lines, as a person names them.
    let lines = chaos_json(&project, &["audit", "src/lib.rs", "--lines", "13"]);
    assert_eq!(lines["lines"], json!([{"from": 13, "to": 13}]), "{lines}");
    assert_eq!(lines["not_scored"]["ignored"], 1, "{lines}");
    assert_eq!(lines["not_reached"], 0, "{lines}");
    assert!(lines["mutants"].as_u64() < again["mutants"].as_u64());
}

/// A dependency in the folder `vendor`, from the top of the project. Its build script counts.
fn with_dependency(project: &Project, vendor: &str, count: &Path) -> String {
    let checksum = "0".repeat(64);
    let manifest = |name: &str, more: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n{more}")
    };
    // A relative path out of the project leads nowhere from the copy.
    let folder = match vendor.strip_prefix("../") {
        Some(outside) => project.base().join(outside),
        None => vendor.into(),
    };
    let config = format!(
        "[source.crates-io]\nreplace-with = \"vendored\"\n\
         [source.vendored]\ndirectory = {folder:?}\n"
    );
    let dep = |file: &str| format!("{vendor}/dep/{file}");
    for (file, text) in [
        (
            "Cargo.toml",
            manifest("price", "[dependencies]\ndep = \"1\"\n"),
        ),
        (".cargo/config.toml", config),
        (&dep("Cargo.toml"), manifest("dep", "")),
        (&dep("build.rs"), counting(count)),
        (
            &dep("src/lib.rs"),
            "pub fn three() -> i32 { 3 }\n".to_string(),
        ),
        (
            &dep(".cargo-checksum.json"),
            format!("{{\"files\": {{}}, \"package\": \"{checksum}\"}}"),
        ),
    ] {
        project.write(file, &text);
    }
    format!(
        "version = 4\n\n[[package]]\nname = \"dep\"\nversion = \"1.0.0\"\n\
         source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
         checksum = \"{checksum}\"\n\n\
         [[package]]\nname = \"price\"\nversion = \"1.0.0\"\ndependencies = [\n \"dep\",\n]\n"
    )
}

#[test]
fn dependencies_are_built_once() {
    let project = Project::priced_rust();
    let count = project.base().join("count");
    let lock = with_dependency(&project, "../vendor", &count);
    project.write("Cargo.lock", &lock);
    project.write(
        "src/lib.rs",
        "pub mod a;\npub mod b;\n#[cfg(test)]\nmod testutil;\n",
    );
    project.write("src/testutil.rs", "pub fn two() -> i32 {\n    1 + 1\n}\n");
    for name in ["a", "b"] {
        let text = "pub fn f(a: i32) -> i32 {\n    a * dep::three()\n}\n\
                    #[test]\nfn is_six() {\n    assert_eq!(f(crate::testutil::two()), 6);\n}\n";
        project.write(&format!("src/{name}.rs"), text);
    }
    let triage = chaos_json(&project, &["triage", "."]);
    let rows = triage["files"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{triage}");
    assert!(rows.iter().all(|row| row["score"] == 100), "{triage}");
    assert_eq!(triage["failed"], json!([]), "{triage}");
    assert_eq!(lines_in(&count), 1, "{triage}");

    // Nothing says when the code there changes, so all is tested again.
    let audit = chaos_json(&project, &["audit", "src/a.rs"]);
    assert_eq!(audit["score"], 100, "{audit}");
    let text = "pub fn three() -> i32 { 4 }\n";
    project.write("../vendor/dep/src/lib.rs", text);
    let mut again = project.chaos(&["audit", "src/a.rs"]);
    let output = again.output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("is_six"), "the old result was used: {said}");
    let notes = audit["notes"].to_string();
    assert!(
        notes.contains("vendor, which lies outside the project"),
        "{notes}"
    );
}

#[test]
fn without_a_whole_lock_file_nothing_is_reused() {
    let project = Project::priced_rust();
    let count = project.base().join("count");
    let lock = with_dependency(&project, "vendor", &count);
    for (round, has_lock) in [(1, false), (2, false), (3, true), (4, true)] {
        if has_lock {
            project.write("Cargo.lock", &lock);
        }
        let audit = chaos_json(&project, &["audit", "src/lib.rs"]);
        let notes = audit["notes"].to_string();
        let expected =
            "This run is not saved for reuse: Cargo.lock does not say which version of dep";
        assert_eq!(notes.contains(expected), !has_lock, "{round}: {notes}");
        assert_eq!(audit["reused"] != 0, round == 4, "{round}: {audit}");
    }
    assert_eq!(lines_in(&count), 3);
}

#[test]
fn a_build_script_that_reads_outside_the_project_stops_reuse() {
    let project = Project::priced_rust();
    let outside = project.base().join("rate");
    std::fs::write(&outside, "2").unwrap();
    let build = |more: &str| {
        format!(
            "fn main() {{\n    let rate = std::fs::read_to_string({outside:?}).unwrap();\n    \
             println!(\"cargo::rustc-env=RATE={{rate}}\");\n{more}}}\n"
        )
    };
    let rerun = |file: &str| format!("    println!(\"cargo::rerun-if-changed={file}\");\n");
    project.write(
        "src/lib.rs",
        "pub fn f(a: i32) -> i32 {\n    a * 3\n}\n#[test]\nfn is_six() {\n    \
         assert_eq!(f(2), if env!(\"RATE\") == \"2\" { 6 } else { f(2) });\n}\n",
    );
    let audit = || chaos_json(&project, &["audit", "src/lib.rs"]);
    let note = "This run is not saved for reuse: the build script of price names";

    project.write("build.rs", &build(&rerun(outside.to_str().unwrap())));
    let first = audit();
    assert!(first["notes"].to_string().contains(note), "{first}");
    assert_eq!(first["survived"], 0, "{first}");
    std::fs::write(&outside, "3").unwrap();
    let second = audit();
    assert_eq!(second["reused"], 0, "{second}");
    assert_ne!(second["survived"], 0, "{second}");

    // One in the project is in the fingerprint.
    project.write("build.rs", &build(&rerun("build.rs")));
    let third = audit();
    assert!(!third["notes"].to_string().contains(note), "{third}");
    assert_ne!(audit()["reused"], 0);
}

/// Audits twice, changes something outside the project, and audits again.
fn nothing_is_reused_after(
    project: &Project,
    variables: &[(&str, &Path)],
    change: impl Fn(),
) -> Value {
    let audit = || chaos_json_with(project, variables, &["audit", "src/lib.rs"]);
    audit();
    let second = audit();
    assert_ne!(second["reused"], 0, "{second}");
    change();
    let third = audit();
    assert_eq!(third["reused"], 0, "{third}");
    third
}

#[test]
fn a_cargo_config_above_the_cache_counts_and_is_told() {
    let project = Project::priced_rust();
    let place = project.base().join("place");
    let cache = place.join(".cache");
    let set = |cfg: &str| {
        let text = format!("[build]\nrustflags = [\"--cfg={cfg}\"]\n");
        project.write("../place/.cargo/config.toml", &text);
    };
    set("one");
    let variables = [("XDG_CACHE_HOME", cache.as_path())];
    let audit = nothing_is_reused_after(&project, &variables, || set("two"));
    let notes: Vec<&str> = (audit["notes"].as_array().unwrap().iter())
        .filter_map(Value::as_str)
        .filter(|note| note.starts_with("Cargo also reads"))
        .collect();
    assert_eq!(notes.len(), 1, "{audit}");
    let file = place.join(".cargo/config.toml");
    assert!(notes[0].contains(file.to_str().unwrap()), "{notes:?}");
    // One above both counts for both.
    let audit = chaos_json(&project, &["audit", "src/lib.rs"]);
    assert!(!audit["notes"].to_string().contains("Cargo also reads"));
}

#[test]
fn a_runner_outside_the_project_counts() {
    use std::os::unix::fs::PermissionsExt;
    for by_variable in [false, true] {
        let project = Project::priced_rust();
        let tool = project.base().join("tools/run");
        let set = |more: &str| {
            project.write("../tools/run", &format!("#!/bin/sh\n{more}exec \"$@\"\n"));
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        set("");
        let name = runner_variable();
        let variables = [(name.as_str(), tool.as_path())];
        let variables = if by_variable { &variables[..] } else { &[] };
        if !by_variable {
            let config = format!("[target.'cfg(unix)']\nrunner = [{tool:?}]\n");
            project.write(".cargo/config.toml", &config);
        }
        nothing_is_reused_after(&project, variables, || set("export MORE=1\n"));
    }
}

/// Doc tests are in the comments of any file, and one of them can be all that catches a change.
#[test]
fn a_doc_test_counts_for_reuse() {
    let project = Project::priced_rust();
    let source = "mod other;\npub use other::g;\npub fn f(a: i32) -> i32 {\n    a * 3\n}\n\
                  pub fn large(a: i32) -> bool {\n    a > 100\n}\n\
                  #[test]\nfn is_large() {\n    large(200);\n}\n";
    project.write("src/lib.rs", source);
    let other = |text: &str| {
        let text = format!("/// ```\n/// {text}\n/// ```\npub fn g() {{}}\n");
        project.write("src/other.rs", &text);
    };
    let audit = || chaos_json(&project, &["audit", "src/lib.rs"]);
    let count = |audit: &Value| (audit["killed"].as_u64(), audit["survived"].as_u64());
    other("assert_eq!(price::f(2), 6);");
    let first = audit();
    let (killed, survived) = count(&first);
    assert!(killed > Some(0) && survived > Some(0), "{first}");
    assert_eq!(first["doc_tests"], 1, "{first}");
    let second = audit();
    let both = killed.unwrap() + survived.unwrap();
    assert_eq!(second["reused"].as_u64(), Some(both), "{second}");
    assert_eq!(count(&second), (killed, survived), "{second}");

    // Only a comment has changed, in another file.
    other("price::f(2);");
    let third = audit();
    assert_eq!(third["reused"], 0, "{third}");
    assert_eq!(count(&third).0, Some(0), "{third}");

    // One that fails by itself can work the next time, and catch what is left.
    other("assert!(std::env::args().count() > 9);");
    assert_eq!(audit()["reused"], 0);
    let again = audit();
    assert_eq!(again["reused"], 0, "{again}");
    assert_eq!(count(&again).0, Some(0), "{again}");
}

#[test]
fn doc_tests_that_cannot_be_built_can_be_there_the_next_time() {
    let project = Project::priced_rust();
    let source = "/// ```\n/// assert_eq!(price::f(2), 6);\n/// ```\n\
                  pub fn f(a: i32) -> i32 {\n    a * 3\n}\n";
    project.write("src/lib.rs", source);
    let variables = [("RUSTDOCFLAGS", Path::new("--no-such-option"))];
    for _ in 0..2 {
        let audit = chaos_json_with(&project, &variables, &["audit", "src/lib.rs"]);
        let notes = audit["notes"].to_string();
        assert!(notes.contains("cannot be built, also without"), "{audit}");
        assert_eq!(audit["partial"], false, "{audit}");
        assert_eq!(audit["reused"], 0, "{audit}");
    }

    // One program with all of them, which lists nothing when the changes are in the file.
    let manifest = "[package]\nname = \"price\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    project.write("Cargo.toml", manifest);
    let script = "[ -n \"$RUSTDOC_DOCTEST_BIN_PATH\" ] && grep -q chaos_rt src/lib.rs && exit 3\n\
                  exec \"$@\"\n";
    project.write("../run.sh", script);
    let runner = project.base().join("run.sh");
    let config = format!("[target.'cfg(all())']\nrunner = [\"sh\", {runner:?}]\n");
    project.write(".cargo/config.toml", &config);
    for _ in 0..2 {
        let audit = chaos_json(&project, &["audit", "src/lib.rs"]);
        let notes = audit["notes"].to_string();
        assert!(notes.contains("does not list them all"), "{audit}");
        assert_eq!(audit["partial"], true, "{audit}");
        assert_eq!(audit["survived"], 0, "{audit}");
        assert_eq!(audit["not_reached"], 0, "{audit}");
        assert_eq!(audit["reused"], 0, "{audit}");
    }
}

/// It can change without the compiler, and it says which doc tests pass.
#[test]
fn another_rustdoc_counts() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let project = Project::priced_rust();
    let output = Command::new("rustc").args(["--print", "sysroot"]).output();
    let real = String::from_utf8(output.unwrap().stdout).unwrap();
    let real = Path::new(real.trim());
    let own = project.base().join("own");
    let script = |file: &str, text: &str| {
        project.write(&format!("../{file}"), &format!("#!/bin/sh\n{text}\n"));
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(project.base().join(file), mode).unwrap();
    };
    for name in ["cargo", "rustc", "rustdoc"] {
        let real = real.join("bin").join(name);
        script(&format!("own/bin/{name}"), &format!("exec {real:?} \"$@\""));
        let text = format!("[ \"$2\" = sysroot ] && echo {own:?} && exit\nexec {real:?} \"$@\"");
        script(&format!("bin/{name}"), &text);
    }
    symlink(real.join("lib"), own.join("lib")).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::split_paths(&path);
    let path = std::iter::once(project.base().join("bin")).chain(path);
    let path = std::env::join_paths(path).unwrap();
    let count = project.base().join("count");
    let run = real.join("bin/rustdoc");
    script(
        "own/bin/rustdoc",
        &format!("echo >> {count:?}\nexec {run:?} \"$@\""),
    );
    let variables = [("PATH", Path::new(&path))];
    let audit = || chaos_json_with(&project, &variables, &["audit", "src/lib.rs"]);
    audit();
    let asked = lines_in(&count);
    assert!(asked > 0);
    let second = audit();
    assert_eq!(lines_in(&count), asked, "rustdoc has run again: {second}");
    nothing_is_reused_after(&project, &variables, || {
        let real = real.join("bin/rustdoc");
        script(
            "own/bin/rustdoc",
            &format!("# another\nexec {real:?} \"$@\""),
        );
    });
}

/// The variable of cargo with the runner for this machine.
fn runner_variable() -> String {
    let output = Command::new("rustc").arg("-vV").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let host = text.lines().find_map(|line| line.strip_prefix("host: "));
    let host = host.unwrap().to_uppercase().replace(['-', '.'], "_");
    format!("CARGO_TARGET_{host}_RUNNER")
}

/// The rustc of the path names another toolchain after the tests than before them, with all files the
/// same.
#[test]
fn a_toolchain_that_changes_during_the_tests_is_seen() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let project = Project::priced_rust();
    let output = Command::new("rustc").args(["--print", "sysroot"]).output();
    let sysroot = String::from_utf8(output.unwrap().stdout).unwrap();
    let sysroot = Path::new(sysroot.trim());
    let marker = project.base().join("ran");
    let other = project.base().join("other");
    symlink(sysroot, &other).unwrap();
    for name in ["cargo", "rustc"] {
        let real = sysroot.join("bin").join(name);
        let text = format!(
            "#!/bin/sh\n[ \"$2\" = sysroot ] && [ -e {marker:?} ] && echo {other:?} && exit\n\
             exec {real:?} \"$@\"\n"
        );
        project.write(&format!("../bin/{name}"), &text);
        let file = project.base().join("bin").join(name);
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let text = format!(
        "pub fn f(a: i32) -> i32 {{\n    a * 3\n}}\n#[test]\nfn is_six() {{\n    \
         std::fs::write({marker:?}, \"1\").unwrap();\n    assert_eq!(f(2), 6);\n}}\n"
    );
    project.write("src/lib.rs", &text);
    let path = std::env::var_os("PATH").unwrap();
    let mut path = std::env::split_paths(&path).collect::<Vec<_>>();
    path.insert(0, project.base().join("bin"));
    let path = std::env::join_paths(path).unwrap();
    let variables = [("PATH", Path::new(&path))];
    let audit = chaos_json_with(&project, &variables, &["audit", "src/lib.rs"]);
    assert_eq!(audit["score"], 100, "{audit}");
    let notes = audit["notes"].to_string();
    assert!(notes.contains("This run is not saved for reuse"), "{notes}");
}

/// In both orders: the file with the most changes is first.
#[test]
fn the_next_file_gets_its_own_program() {
    let tested = |more: &str| {
        format!(
            "pub fn f(a: i32) -> i32 {{\n    a * 3\n}}\n{more}\
             #[test]\nfn is_six() {{\n    assert_eq!(f(2), 6);\n}}\n"
        )
    };
    let missed = |more: &str| {
        format!(
            "pub fn g(a: i32) -> bool {{\n    a > 100\n}}\n{more}\
             #[test]\nfn is_large() {{\n    assert!(g(200) && !g(3));\n}}\n"
        )
    };
    let more = "pub fn more(a: i32, b: i32) -> i32 {\n    a + b * 7 - a / 2 + 5\n}\n";
    let mut firsts = vec![];
    for (a, b) in [(tested(more), missed("")), (tested(""), missed(more))] {
        let project = Project::priced_rust();
        project.write("src/lib.rs", "pub mod a;\npub mod b;\n");
        project.write("src/a.rs", &a);
        project.write("src/b.rs", &b);
        // In Rust these name packages, and the one of the file is in any case.
        project.write(
            "chaos.toml",
            "workers = 1\ntime_limit = 300\ntests = [\".\"]\n",
        );
        let triage = chaos_json(&project, &["triage", "src", "--fresh"]);
        let rows = triage["files"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{triage}");
        for row in rows {
            let file = row["file"].as_str().unwrap();
            // Each file has its own run, which the next audit uses.
            let next = chaos_json(&project, &["audit", file]);
            assert_eq!(next["reused_from"][0]["run"], row["run"], "{next}");
            let alone = chaos_json(&project, &["audit", file, "--fresh"]);
            for key in ["score", "mutants", "survived", "not_reached", "partial"] {
                assert_eq!(row[key], alone[key], "{key} of {file}");
            }
        }
        assert_ne!(rows[0]["score"], rows[1]["score"], "{triage}");
        let first = rows.iter().max_by_key(|row| row["mutants"].as_u64());
        firsts.push(first.unwrap()["file"].clone());
    }
    assert_eq!(firsts, ["src/a.rs", "src/b.rs"]);
}

#[test]
fn a_package_that_does_not_build_is_built_for_one_file_of_a_triage() {
    let project = Project::priced_rust();
    let count = project.base().join("count");
    project.write("build.rs", &counting(&count));
    project.write("src/lib.rs", "pub mod a;\npub mod b;\n");
    project.write("src/a.rs", "pub fn f(a: i32) -> i32 {\n    a * 3\n}\n");
    project.write("src/b.rs", "pub fn g(a: i32) -> i32 {\n    a * no\n}\n");
    let once = project.chaos(&["audit", "src/a.rs"]).output().unwrap();
    assert!(!once.status.success());
    let of_one = lines_in(&count);
    assert!(of_one > 0);
    let output = project.chaos(&["triage", "src", "--json"]).output();
    let triage: Value = serde_json::from_slice(&output.unwrap().stdout).unwrap();
    let failed = triage["failed"].as_array().unwrap();
    let files: Vec<&Value> = failed
        .iter()
        .flat_map(|it| it["files"].as_array().unwrap())
        .collect();
    assert_eq!(files.len(), 2, "{triage}");
    assert!(
        failed[0]["reason"].as_str().unwrap().contains("no"),
        "{triage}"
    );
    assert_eq!(lines_in(&count), 2 * of_one, "it was built for each file");
}

#[test]
fn a_list_refuses_what_an_audit_refuses() {
    let project = Project::priced_rust();
    project.write("src/lib.rs", "#[cfg(test)]\nmod testing;\n");
    project.write(
        "src/testing.rs",
        "pub fn f(a: i32) -> i32 {\n    a * 3\n}\n",
    );
    let said = |command: &[&str]| {
        let output = project.chaos(command).output().unwrap();
        assert!(!output.status.success(), "{command:?}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    let of_audit = said(&["audit", "src/testing.rs"]);
    assert!(of_audit.contains("src/testing.rs"), "{of_audit}");
    assert_eq!(said(&["audit", "src/testing.rs", "--list"]), of_audit);
    let old = "[package]\nname = \"price\"\nversion = \"0.1.0\"\nedition = \"2015\"\n";
    project.write("Cargo.toml", old);
    let of_audit = said(&["audit", "src/lib.rs"]);
    assert!(of_audit.contains("2015"), "{of_audit}");
    assert_eq!(said(&["audit", "src/lib.rs", "--list"]), of_audit);
}

#[test]
fn settings_at_the_top_of_a_workspace_are_told_to_be_unread() {
    let project = Project::new();
    project.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n",
    );
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    project.write("app/Cargo.toml", manifest);
    let code = "pub fn f(a: i32) -> i32 {\n    a * 3\n}\n#[test]\nfn is_six() {\n    \
                assert_eq!(f(2), 6);\n}\n";
    project.write("app/src/lib.rs", code);
    project.write("chaos.toml", "workers = 1\n");
    let told = || {
        let audit = chaos_json(&project, &["audit", "app/src/lib.rs"]);
        audit["notes"]
            .to_string()
            .contains("is not read for this package")
    };
    assert!(told());
    project.write("app/chaos.toml", "workers = 1\n");
    assert!(!told());
}

/// Two files in one package, with a test program that needs a feature.
fn two_files(test_of_b: &str) -> Project {
    let project = Project::priced_rust();
    let manifest = "[package]\nname = \"price\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                    [features]\nmore = []\n\
                    [[test]]\nname = \"more\"\nrequired-features = [\"more\"]\n";
    project.write("Cargo.toml", manifest);
    project.write("tests/more.rs", "#[test]\nfn more() {}\n");
    project.write("src/lib.rs", "pub mod a;\npub mod b;\n");
    for (name, more) in [("a", ""), ("b", test_of_b)] {
        let text = format!(
            "pub fn f(a: i32) -> i32 {{\n    a * 3\n}}\n\
             #[test]\nfn is_six() {{\n    assert_eq!(f(2), 6);\n}}\n{more}"
        );
        project.write(&format!("src/{name}.rs"), &text);
    }
    project
}

#[test]
fn a_triage_tells_once_what_is_about_the_project() {
    let project = two_files("");
    let told = || {
        let triage = chaos_json(&project, &["triage", "src"]);
        assert_eq!(triage["files"].as_array().unwrap().len(), 2, "{triage}");
        let notes = triage["notes"].as_array().unwrap().iter();
        let notes = notes.map(|note| note.as_str().unwrap().to_string());
        let of_more = notes.filter(|note| note.contains("The tests of more did not run"));
        of_more.collect::<Vec<String>>()
    };
    let first = told();
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].starts_with("The tests of more"), "{first:?}");
    // All results are those of the runs before, which said the same.
    let second = told();
    assert_eq!(second.len(), 1, "{second:?}");
    assert!(
        second[0].starts_with("src/a.rs, src/b.rs: From runs "),
        "{second:?}"
    );
}

#[test]
fn a_triage_tells_once_why_there_is_one_worker() {
    for (settings, count) in [("workers = 4\n", 1), ("workers = 1\n", 0), ("", 0)] {
        let project = python().project;
        project.write("chaos.toml", settings);
        let triage = chaos_json(&project, &["triage", "."]);
        assert_eq!(triage["files"].as_array().unwrap().len(), 2, "{triage}");
        let notes = triage["notes"].as_array().unwrap().iter();
        let about = notes.filter(|note| note.as_str().unwrap().contains("workers"));
        assert_eq!(about.count(), count, "{settings:?}: {triage}");
    }
}

/// The output of the test has a time and the number of a thread in it.
#[test]
fn a_triage_tells_once_that_a_test_fails_in_a_rust_project() {
    let project = two_files("#[test]\nfn is_seven() {\n    assert_eq!(f(2), 7);\n}\n");
    let triage = chaos_json(&project, &["triage", "src"]);
    assert_eq!(triage["failed"], json!([]), "{triage}");
    let files = triage["files"].as_array().unwrap();
    let names: Vec<&Value> = files.iter().map(|file| &file["file"]).collect();
    assert_eq!(names, ["src/a.rs", "src/b.rs"]);
    for file in files {
        // The test that works in each of them notices every change.
        assert_eq!(
            (&file["score"], &file["survived"]),
            (&json!(100), &json!(0))
        );
        assert!(file["mutants"].as_u64().unwrap() > 0, "{triage}");
    }
    let notes = triage["notes"].as_array().unwrap().iter();
    let warnings: Vec<&str> = (notes.filter_map(Value::as_str))
        .filter(|note| note.contains("b::is_seven"))
        .collect();
    assert_eq!(warnings.len(), 1, "{triage}");
    let says = "Warning: this test fails without any change to the code, so it was left out.";
    assert!(warnings[0].starts_with(says), "{}", warnings[0]);
}

#[test]
fn a_stopped_triage_of_rust_files_leaves_nothing() {
    let project = Project::priced_rust();
    let marker = project.base().join("runs");
    project.write("src/lib.rs", "pub mod a;\npub mod b;\n");
    for name in ["a", "b"] {
        let text = format!(
            "pub fn f(a: i32) -> i32 {{\n    a * 3\n}}\n#[test]\nfn is_six() {{\n    \
             std::fs::write({marker:?}, \"1\").unwrap();\n    \
             std::thread::sleep(std::time::Duration::from_secs(60));\n    assert_eq!(f(2), 6);\n}}\n"
        );
        project.write(&format!("src/{name}.rs"), &text);
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(["triage", "src"]);
    project.env(&mut command);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn().unwrap();
    let began = Instant::now();
    while !marker.exists() {
        assert!(began.elapsed() < Duration::from_secs(120), "no test ran");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(folders_of_builds(&project), 1);
    // SAFETY: the pid is that of a child that is still waited for.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGINT) };
    child.wait().unwrap();
    assert_eq!(folders_of_builds(&project), 0);
    assert_eq!(project.sandboxes(), 0);
}
