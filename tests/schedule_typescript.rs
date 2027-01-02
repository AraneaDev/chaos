//! An audit of a TypeScript file, against real vitest 4 and 5.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::find::FindOptions;
use chaos::left_out::Reach;
use chaos::limits::Machine;
use chaos::mutant::{Mutant, Outcome};
use chaos::project::{Project, locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::schedule::{Failure, ONE_AT_A_TIME, Results};
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::instrument;
use chaos::typescript::runner::find_runner;
use chaos::typescript::schedule::{Context, test_mutants};
use common::told::Told;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
const VERSIONS: [u32; 2] = [4, 5];
/// The machine is shared with the person who works on it.
static AUDITS: Semaphore = Semaphore::const_new(1);

const PRICE: &str = "\
export function total(a: number, b: number) {
  return a + b;
}
export function discount(amount: number) {
  return amount > 100 ? amount - 10 : amount;
}
export function unused(a: number) {
  return -a;
}
";
/// The file that the projects of `cases.txt` are about.
const OTHER_PRICE: &str = "\
export const rate = 10 + 2;
export function total(a: number, b: number) {
  return a + b;
}
export function net(a: number) {
  return a - 1;
}
";
const TESTS: &str = r#"
import { expect, test } from "vitest";
import { discount, total } from "../src/price";
test("total", () => { expect(total(1, 2)).toBe(3); });
test("discount", () => { expect(discount(200)).toBe(190); expect(discount(50)).toBe(50); });
"#;

/// A project in a temporary folder, with room beside it for what tests keep outside of it.
struct World {
    tmp: TempDir,
    repo: PathBuf,
    /// Only these changes of `src/price.ts` are tested, as original and replacement.
    only: Vec<(String, String)>,
    /// The machine has at least this much memory left.
    memory: u64,
    /// Of those that are in the file, only the ones on this line are tested.
    line: Option<u32>,
    settings: Settings,
    notes: Vec<String>,
    mutants: Vec<Mutant>,
    _permit: SemaphorePermit<'static>,
}

impl World {
    async fn new(major: u32, files: &[(&str, &str)]) -> World {
        let permit = AUDITS.acquire().await.unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let usual = [
            ("package.json", r#"{"type": "module"}"#),
            ("src/price.ts", PRICE),
        ];
        for (name, text) in usual.iter().chain(files) {
            let path = repo.join(name);
            let text = text.replace("OUTSIDE", base.to_str().unwrap());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let packages = repo.join("node_modules");
        common::link_vitest(major, &packages);
        World {
            tmp,
            repo,
            only: Vec::new(),
            memory: 0,
            line: None,
            settings: Settings::default(),
            notes: Vec::new(),
            mutants: Vec::new(),
            _permit: permit,
        }
    }

    fn base(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    fn only(mut self, changes: &[(&str, &str)]) -> World {
        let owned = |(from, to): &(&str, &str)| (from.to_string(), to.to_string());
        self.only = changes.iter().map(owned).collect();
        self
    }

    fn open(&self) -> Project {
        let user = UserSettings {
            allowed_folders: vec![self.base()],
            allow_project_commands: false,
            languages_off: vec![],
            host: chaos::host::HostCheck::default(),
        };
        let location = locate(&self.repo.join("src/price.ts"), &user).unwrap();
        open_project(location, &self.settings, &user).unwrap()
    }

    async fn audit(&mut self) -> Result<Results, Failure> {
        self.audit_until(&CancellationToken::new()).await
    }

    async fn audit_until(&mut self, stop: &CancellationToken) -> Result<Results, Failure> {
        let project = self.open();
        let runner = find_runner(&project, &self.settings).unwrap();
        let sandbox = Sandbox::create_in(&project, &[], &self.base().join(".cache")).unwrap();
        let source = fs::read_to_string(&project.file).unwrap();
        let mut found = find_mutants(&source, &project.file, &FindOptions::default()).unwrap();
        if !self.only.is_empty() {
            let change = |m: &Mutant| (m.original.clone(), m.replacement.clone());
            found.mutants.retain(|m| self.only.contains(&change(m)));
            let has =
                |wanted: &(String, String)| found.mutants.iter().any(|m| change(m) == *wanted);
            assert!(self.only.iter().all(has), "{found:#?}");
        }
        self.mutants = found.mutants.clone();
        (self.mutants).retain(|m| self.line.is_none_or(|line| m.line == line));
        let instrumented = instrument(&source, &project.file, &found, TOKEN).unwrap();
        // One lane less than cores is used.
        let machine = || {
            let now = Machine::now();
            Machine {
                cores: 4,
                available: now.available.max(self.memory),
                ..now
            }
        };
        let context = Context {
            project: &project,
            runner: &runner,
            sandbox: &sandbox,
            source: &source,
            instrumented: &instrumented,
            token: TOKEN,
            mutants: &self.mutants,
            settings: &self.settings,
            deadline: Instant::now() + self.settings.time_limit,
            machine: &machine,
        };
        let told = Told::new(|_| {});
        let results = test_mutants(&context, stop.clone(), &told, &mut self.notes).await;
        told.check(&results);
        if let Ok(results) = &results {
            self.notes.extend(results.notes_of_file.iter().cloned());
        }
        drop(sandbox);
        let left = fs::read_dir(self.base().join(".cache/chaos/sandboxes")).unwrap();
        let left: Vec<_> = left.map(|entry| entry.unwrap().path()).collect();
        assert!(!left.iter().any(|path| path.is_dir()), "{left:?}");
        let running = processes_in(&self.base());
        assert!(running.is_empty(), "{running:?}");
        results
    }

    fn outcome<'a>(&self, results: &'a Results, original: &str, replacement: &str) -> &'a Outcome {
        let found =
            (self.mutants.iter()).find(|m| m.original == original && m.replacement == replacement);
        let found =
            found.unwrap_or_else(|| panic!("{original} -> {replacement}: {:#?}", self.mutants));
        &results.outcomes[&found.id]
    }
}

/// The outcome as one letter, to compare many at once.
fn letter(outcome: &Outcome) -> char {
    match outcome {
        Outcome::Killed { .. } => 'K',
        Outcome::TimedOut => 'T',
        Outcome::Survived { .. } => 'S',
        Outcome::NotReached => 'N',
        Outcome::NotMeasured { .. } => '?',
        Outcome::Possible { .. } => 'P',
        Outcome::NotRun { .. } => '-',
    }
}

fn reason(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::NotMeasured { reason } | Outcome::NotRun { reason } => reason,
        other => panic!("{other:?}"),
    }
}

/// Processes that run in this folder or have it in their command.
fn processes_in(base: &Path) -> Vec<String> {
    let output = std::process::Command::new("ps")
        .args(["-ewwo", "pid=,args="])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let of_base = |line: &&str| line.contains(base.to_str().unwrap()) && !line.contains(" ps ");
    text.lines().filter(of_base).map(str::to_string).collect()
}

/// Runs the program as a person would. An audit tests everything again, since these tests are
/// about what happens while the tests run: those about reuse use `chaos_reusing`.
fn chaos(world: &World, args: &[&str]) -> (i32, String, String) {
    chaos_with(world, args, |_| {})
}

fn chaos_with(
    world: &World,
    args: &[&str],
    change: impl FnOnce(&mut std::process::Command),
) -> (i32, String, String) {
    match args {
        ["audit", rest @ ..] if !rest.contains(&"--list") => {
            chaos_reusing(world, &[&["audit", "--fresh"], rest].concat(), change)
        }
        _ => chaos_reusing(world, args, change),
    }
}

fn chaos_reusing(
    world: &World,
    args: &[&str],
    change: impl FnOnce(&mut std::process::Command),
) -> (i32, String, String) {
    let base = world.base();
    let config = base.join("cfg/chaos");
    fs::create_dir_all(&config).unwrap();
    let allowed = format!("allowed_folders = [{:?}]\n", base.display().to_string());
    fs::write(config.join("config.toml"), allowed).unwrap();
    let settings = world.repo.join("chaos.toml");
    if !settings.exists() {
        fs::write(settings, "workers = 2\n").unwrap();
    }
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_chaos"));
    command
        .args(args)
        .current_dir(&world.repo)
        .env("XDG_CONFIG_HOME", base.join("cfg"))
        .env("XDG_CACHE_HOME", base.join(".cache"));
    change(&mut command);
    let output = command.output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let code = output.status.code().unwrap();
    (code, text(&output.stdout), text(&output.stderr))
}

#[tokio::test]
async fn an_audit_gives_a_full_report() {
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", TESTS)]).await;
        let (code, out, err) = chaos(&world, &["audit", "src/price.ts", "--json"]);
        assert_eq!(code, 0, "{err}");
        let json: Value = serde_json::from_str(&out).unwrap();
        let number = |key: &str| json[key].as_u64().unwrap();
        assert_eq!(number("not_reached"), 5, "{json}");
        assert_eq!(json["not_scored"]["total"], 0, "{json}");
        assert_eq!(json["test_files_used"], 1);
        let survivors: Vec<_> = (json["survivors"].as_array().unwrap().iter())
            .flat_map(|s| s["replacements"].as_array().unwrap())
            .map(|text| text.as_str().unwrap())
            .collect();
        assert!(survivors.contains(&"amount >= 100"), "{survivors:?}");
        assert!(!survivors.contains(&"a - b"), "{survivors:?}");
        let found = number("killed") + number("survived") + number("not_reached");
        assert_eq!(found, number("mutants"), "{json}");
    }
}

#[tokio::test]
async fn a_part_of_the_mutants_comes_out_as_in_a_full_audit() {
    // `late` reaches only line 8, so for line 2 nothing seems to happen in it. The switch of
    // line 8 is also reached by the config, which needs a session for each mutant of its own.
    let files = [
        ("tests/price.test.ts", TESTS),
        (
            "tests/late.test.ts",
            "import { expect, test } from \"vitest\";\nimport { unused } from \"../src/price\";\n\
             test(\"unused\", () => { expect(unused(1)).toBe(-1); });\n",
        ),
        (
            "vitest.config.ts",
            "import { unused } from \"./src/price\";\nunused(1);\nexport default {};\n",
        ),
    ];
    let mut world = World::new(4, &files).await;
    let all = world.audit().await.unwrap();
    for line in [2, 5, 8] {
        world.line = Some(line);
        world.notes.clear();
        let part = world.audit().await.unwrap();
        let ids: Vec<u32> = world.mutants.iter().map(|m| m.id).collect();
        assert!(part.outcomes.keys().eq(&ids), "{:?}", part.outcomes);
        for (id, outcome) in &part.outcomes {
            assert_eq!(
                letter(outcome),
                letter(&all.outcomes[id]),
                "{id}: {outcome:?}"
            );
        }
        assert_eq!(world.notes, Vec::<String>::new());
        assert!(!part.partial);
    }
}

#[tokio::test]
async fn lines_do_not_turn_two_comparisons_into_a_generic_call() {
    // With a switch on the second line alone this read as `i<n, i>(...)`.
    let source = "export function sides(i: number, n: number) {\n  return [i < n, i >\n-1];\n}\n";
    let tests = "import { expect, test } from \"vitest\";\nimport { sides } from \"../src/price\";\n\
                 test(\"sides\", () => { expect(sides(0, 1)).toEqual([true, true]); });\n";
    let files = [("src/price.ts", source), ("tests/price.test.ts", tests)];
    let world = World::new(4, &files).await;
    let args = ["audit", "src/price.ts", "--lines", "3", "--json"];
    let (code, out, err) = chaos(&world, &args);
    assert_eq!(code, 0, "{err}");
    let json: Value = serde_json::from_str(&out).unwrap();
    assert!(json["mutants"].as_u64().unwrap() > 0, "{json}");
    assert_eq!(json["not_scored"]["total"], 0, "{json}");
}

#[tokio::test]
async fn the_outcomes_do_not_depend_on_what_an_earlier_mutant_left() {
    // `a - b` leaves a file in the project, which would make `clean` fail from then on.
    let tests = r#"
import { existsSync, writeFileSync } from "node:fs";
import { expect, test } from "vitest";
import { discount, total } from "../src/price";
test("clean", () => { expect(existsSync("left.txt")).toBe(false); });
test("total", () => { if (total(1, 2) !== 3) writeFileSync("left.txt", ""); });
test("discount", () => { expect(discount(200)).toBe(190); });
"#;
    let world = World::new(5, &[("tests/price.test.ts", tests)]).await;
    let mut world = world.only(&[
        ("a + b", "a - b"),
        ("amount > 100", "amount >= 100"),
        ("amount - 10", "amount + 10"),
    ]);
    let results = world.audit().await.unwrap();
    let of = |from, to| letter(world.outcome(&results, from, to));
    assert_eq!(of("a + b", "a - b"), 'S');
    assert_eq!(of("amount > 100", "amount >= 100"), 'S');
    assert_eq!(of("amount - 10", "amount + 10"), 'K');
    assert!(!world.repo.join("left.txt").exists());
}

#[tokio::test]
async fn an_endless_loop_times_out_and_the_next_mutants_are_right() {
    let source = "\
export function count(n: number) {
  let sum = 0;
  for (let i = 0; i < n; i++) sum += 2;
  return sum;
}
export function twice(a: number) {
  return a * 2;
}
";
    let tests = r#"
import { expect, test } from "vitest";
import { count, twice } from "../src/price";
test("count", () => { expect(count(3)).toBe(6); });
test("twice", () => { expect(twice(2)).toBeTypeOf("number"); });
"#;
    for major in VERSIONS {
        let files = [("src/price.ts", source), ("tests/price.test.ts", tests)];
        let mut world = World::new(major, &files).await.only(&[
            ("i++", "i--"),
            ("i < n", "i <= n"),
            ("a * 2", "a / 2"),
        ]);
        let results = world.audit().await.unwrap();
        let of = |from, to| letter(world.outcome(&results, from, to));
        assert_eq!(of("i++", "i--"), 'T', "vitest {major}");
        assert_eq!(of("i < n", "i <= n"), 'K', "vitest {major}");
        assert_eq!(of("a * 2", "a / 2"), 'S', "vitest {major}");
        assert!(!results.partial);
    }
}

/// This is a possible weak spot, with the test of this name to repair first.
#[track_caller]
fn possible(outcome: &Outcome, by: Reach, test: &str) {
    match outcome {
        Outcome::Possible { reach, tests } => {
            assert_eq!(*reach, by);
            assert!(tests.names.len() == 1 && tests.names[0].ends_with(&format!(" > {test}")));
        }
        other => panic!("{other:?}"),
    }
}

/// Two in a row need the one that is left out.
#[tokio::test]
async fn a_test_that_needs_one_that_fails_is_left_out_too() {
    let tests = format!(
        "{TESTS}import {{ unused }} from '../src/price';\nconst seen: number[] = [];\n\
         test('red', () => {{ seen.push(1); expect(1).toBe(2); }});\n\
         test('needs red', () => {{ expect(seen).toEqual([1]); seen.push(2); }});\n\
         test('needs both', () => {{\n\
           expect(seen).toEqual([1, 2]); expect(unused(1)).toBe(-1);\n}});\n"
    );
    for major in VERSIONS {
        let mut world = World::new(major, &[("tests/price.test.ts", &tests)]).await;
        let results = world.audit().await.unwrap();
        let of = |from, to| world.outcome(&results, from, to);
        possible(of("-a", "+a"), Reach::Only, "needs both");
        assert_eq!(letter(of("a + b", "a - b")), 'K');
        assert_eq!(letter(of("amount > 100", "amount >= 100")), 'S');
        let unreliable = &results.unreliable_tests;
        assert_eq!(unreliable.len(), 2, "{unreliable:?}");
        assert_eq!(results.failing_tests.len(), 1);
    }
}

#[tokio::test]
async fn a_test_that_fails_anyway_kills_nothing_and_is_named() {
    let tests = format!(
        "{TESTS}test('red', () => {{ expect(discount(1) + total(1, 1)).toBe(5); }});\n\
         test('only red', async () => {{\n\
           const {{ unused }} = await import('../src/price'); expect(unused(1)).toBe(5);\n}});\n"
    );
    let mut world = World::new(5, &[("tests/price.test.ts", &tests)]).await;
    let results = world.audit().await.unwrap();
    let of = |from, to| world.outcome(&results, from, to);
    assert_eq!(letter(of("a + b", "a - b")), 'K');
    // Only a test that cannot be used comes by here, so this is not "no test reaches it".
    possible(of("-a", "+a"), Reach::Only, "only red");
    // One that works runs this too, without noticing it.
    possible(of("amount > 100", "amount >= 100"), Reach::Also, "red");
    let failing = &results.failing_tests;
    assert!(
        failing.len() == 2 && failing[0].ends_with(" > red"),
        "{failing:?}"
    );
    assert!(results.unreliable_tests.is_empty());
    let notes = world.notes.join("\n");
    assert!(notes.contains("red"), "{notes}");
    assert!(notes.contains("fail without any change"), "{notes}");
    assert_eq!(results.tests_used, 2);
}

/// Its tests work and judge, so only what the hook itself would notice is open.
#[tokio::test]
async fn a_hook_that_fails_after_the_tests_leaves_these_in_use() {
    let hook = r#"
import { afterAll, expect, test } from "vitest";
import { total, unused } from "../src/price";
afterAll(() => { unused(1); throw new Error("closed"); });
test("adds", () => { expect(total(1, 2)).toBe(3); });
"#;
    for major in VERSIONS {
        let mut world = World::new(major, &[("tests/bad.test.ts", hook)]).await;
        let results = world.audit().await.unwrap();
        let of = |from, to| world.outcome(&results, from, to);
        assert_eq!(letter(of("a + b", "a - b")), 'K');
        // What runs around the tests counts as reached by all of them.
        let Outcome::Possible { reach, tests } = of("-a", "+a") else {
            panic!("{:?}", of("-a", "+a"));
        };
        assert_eq!(*reach, Reach::Also);
        assert_eq!(tests.names, ["tests/bad.test.ts (a hook)"]);
        assert_eq!(results.failing_tests, ["tests/bad.test.ts (a hook)"]);
    }
}

/// That test is run on the file as it was, to see who is at fault. No mutant can be on there, so
/// the mutants need another session after that, and only one. Each of them had two of its own once.
#[tokio::test]
async fn with_a_test_that_fails_anyway_the_mutants_share_a_session() {
    let config = "import fs from 'node:fs';\n\
        fs.appendFileSync('OUTSIDE/sessions', '.');\nexport default {};\n";
    let red = format!("{TESTS}test('red', () => {{ expect(total(1, 1)).toBe(5); }});\n");
    for major in VERSIONS {
        let mut known = None;
        for (one, two) in [(TESTS, TESTS), (&*red, TESTS), (TESTS, &*red)] {
            let what = format!("vitest {major}: {one}{two}");
            let files = [
                ("vitest.config.ts", config),
                ("tests/a.test.ts", one),
                ("tests/b.test.ts", two),
            ];
            let mut world = World::new(major, &files).await;
            let results = world.audit().await.unwrap();
            let count = fs::read_to_string(world.base().join("sessions")).unwrap();
            // It takes 1 or 3, and some more when a busy machine makes a job run out of time.
            assert!(count.len() < 10, "{} sessions, {what}", count.len());
            // Nobody knows what a test that failed would have reached.
            let letters = letters(&results).replace('P', "N");
            assert_eq!(*known.get_or_insert(letters.clone()), letters, "{what}");
        }
    }
}

/// A server that the config starts stays for every mutant, also in a session that had no first
/// run: the one after a test that fails anyway, and the one after a mutant that hangs. So does one
/// that a plugin starts for the first file.
#[tokio::test]
async fn a_server_of_the_config_stays_in_every_session() {
    let begin = format!(
        "import fs from 'node:fs';\nimport {{ execSync }} from 'node:child_process';\n{}\
         const start = () => {{{}}};\n",
        common::NAMES_SERVER,
        common::STARTS_SERVER
    );
    let at_once = format!("{begin}start();\nexport default {{}};\n");
    let late = format!(
        "{begin}export default {{ plugins: [{{ name: 'late', transform() {{ start(); }} }}] }};\n"
    );
    let red = "test('red', () => { expect(total(1, 1)).toBe(5); });\n";
    let cases = [("false", ""), ("true", ""), ("false", red)];
    for major in VERSIONS {
        for (config, (hangs, red)) in [&at_once, &late]
            .into_iter()
            .flat_map(|config| cases.map(|case| (config, case)))
        {
            let asks = common::ASKS_SERVER.replace("HANGS", hangs);
            let files = [
                ("vitest.config.ts", &**config),
                ("server.cjs", common::SERVER),
                ("tests/a.test.ts", &format!("{asks}{TESTS}{red}")),
            ];
            let mut world = World::new(major, &files).await;
            let results = world.audit().await.unwrap();
            let what = format!(
                "vitest {major}, late: {}, hangs: {hangs}, {red}",
                *config == late
            );
            let of = |from, to| letter(world.outcome(&results, from, to));
            let wanted = if hangs == "true" { 'T' } else { 'K' };
            assert_eq!(of("a + b", "a - b"), wanted, "{what}");
            assert!(
                !letters(&results).contains('S'),
                "{} {what}",
                letters(&results)
            );
        }
    }
}

#[tokio::test]
async fn when_no_test_passes_there_is_an_error() {
    let tests = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("red", () => { expect(total(1, 1)).toBe(5); });
"#;
    let mut world = World::new(5, &[("tests/price.test.ts", tests)]).await;
    let Err(Failure::TestsFail { names, .. }) = world.audit().await else {
        panic!("the tests fail");
    };
    assert!(names.iter().any(|name| name.contains("red")), "{names:?}");
}

#[tokio::test]
async fn a_test_that_only_fails_with_the_switches_is_the_fault_of_chaos() {
    let tests = format!(
        "{TESTS}import {{ readFileSync }} from 'node:fs';\n\
         test('source', () => {{\n\
           expect(readFileSync('src/price.ts', 'utf8')).toContain('return a + b;');\n}});\n"
    );
    let mut world = World::new(5, &[("tests/price.test.ts", &tests)]).await;
    let Err(Failure::BrokenBySwitches { names }) = world.audit().await else {
        panic!("the switches change the text of the file");
    };
    assert!(names.len() == 1 && names[0].contains("source"), "{names:?}");
}

#[tokio::test]
async fn a_test_that_fails_once_is_left_out() {
    let tests = format!(
        "{TESTS}import {{ existsSync, writeFileSync }} from 'node:fs';\n\
         test('flaky', () => {{\n\
           const ran = existsSync('OUTSIDE/ran'); writeFileSync('OUTSIDE/ran', '');\n\
           expect(ran).toBe(true);\n}});\n"
    );
    let mut world = World::new(5, &[("tests/price.test.ts", &tests)]).await;
    let results = world.audit().await.unwrap();
    let unreliable = &results.unreliable_tests;
    assert!(
        unreliable.len() == 1 && unreliable[0].contains("flaky"),
        "{unreliable:?}"
    );
    assert_eq!(letter(world.outcome(&results, "a + b", "a - b")), 'K');
    assert_eq!(
        letter(world.outcome(&results, "amount > 100", "amount >= 100")),
        'S'
    );
}

/// It fails in every second run, whatever is on. What it got to is a possible weak spot, and what
/// only good tests got to is a sure one.
#[tokio::test]
async fn a_test_that_fails_now_and_then_hides_no_weak_spot_and_catches_nothing() {
    let now = r#"
import { existsSync, rmSync, writeFileSync } from "node:fs";
import { expect, test } from "vitest";
import { discount, unused } from "../src/price";
test("now", () => {
  discount(200);
  unused(1);
  const failed = existsSync("OUTSIDE/toggle");
  if (failed) rmSync("OUTSIDE/toggle");
  else writeFileSync("OUTSIDE/toggle", "");
  expect(failed).toBe(false);
});
"#;
    let good = r#"
import { expect, test } from "vitest";
import { discount, total } from "../src/price";
test("calls", () => {
  expect(typeof discount(200)).toBe("number");
  expect(typeof total(1, 2)).toBe("number");
});
"#;
    let changes = [
        ("amount > 100", "amount >= 100"),
        ("-a", "+a"),
        ("a + b", "a - b"),
        ("amount - 10", "amount + 10"),
    ];
    // An odd and an even number of changes, so that the runs come out at another moment.
    for count in [4, 3, 2] {
        let files = [("tests/a.test.ts", now), ("tests/b.test.ts", good)];
        let world = World::new(5, &files).await;
        let mut world = world.only(&changes[..count]);
        let results = world.audit().await.unwrap();
        for &(from, to) in &changes[..count] {
            let outcome = world.outcome(&results, from, to);
            match from {
                "a + b" => assert_eq!(letter(outcome), 'S', "{count}"),
                "-a" => possible(outcome, Reach::Only, "now"),
                _ => possible(outcome, Reach::Also, "now"),
            }
        }
    }
}

/// It fails in some runs before it gets to the code. The good test notices each change, and is asked.
#[tokio::test]
async fn a_test_that_fails_before_a_change_does_not_keep_the_others_from_answering() {
    for major in VERSIONS {
        for every in [2, 3] {
            let early = format!(
                "import {{ appendFileSync, statSync }} from 'node:fs';\n\
                 import {{ expect, test }} from 'vitest';\n\
                 import {{ discount, total }} from '../src/price';\n\
                 test('early', () => {{\n\
                   appendFileSync('OUTSIDE/runs', '.');\n\
                   expect(statSync('OUTSIDE/runs').size % {every}).not.toBe(0);\n\
                   total(1, 2); discount(200);\n}});\n"
            );
            let files = [("tests/a.test.ts", &*early), ("tests/b.test.ts", TESTS)];
            let changes = [
                ("a + b", "a - b"),
                ("amount > 100", "amount <= 100"),
                ("amount - 10", "amount + 10"),
            ];
            let mut world = World::new(major, &files).await.only(&changes);
            let results = world.audit().await.unwrap();
            for (from, to) in changes {
                let outcome = world.outcome(&results, from, to);
                assert_eq!(letter(outcome), 'K', "vitest {major}, {every}: {outcome:?}");
            }
        }
    }
}

#[tokio::test]
async fn what_a_mutant_breaks_outside_of_the_project_kills_no_other() {
    // Once `a - b` has run, `shared` fails for good.
    let tests = r#"
import { existsSync, writeFileSync } from "node:fs";
import { expect, test } from "vitest";
import { discount, total } from "../src/price";
test("shared", () => {
  if (total(1, 2) !== 3) writeFileSync("OUTSIDE/broken", "");
  discount(200);
  expect(existsSync("OUTSIDE/broken")).toBe(false);
});
"#;
    let world = World::new(5, &[("tests/price.test.ts", tests)]).await;
    let mut world = world.only(&[
        ("a + b", "a - b"),
        ("amount > 100", "amount >= 100"),
        ("amount - 10", "amount + 10"),
    ]);
    let results = world.audit().await.unwrap();
    for (from, to) in [
        ("amount > 100", "amount >= 100"),
        ("amount - 10", "amount + 10"),
    ] {
        let outcome = world.outcome(&results, from, to);
        possible(outcome, Reach::Only, "shared");
    }
}

#[tokio::test]
async fn what_there_was_no_time_for_is_not_run() {
    let slow = format!(
        "{TESTS}import {{ beforeEach }} from 'vitest';\n\
         beforeEach(async () => {{ await new Promise((ok) => setTimeout(ok, 1200)); }});\n"
    );
    let mut world = World::new(5, &[("tests/price.test.ts", &slow)]).await;
    world.settings.time_limit = Duration::from_secs(14);
    let began = Instant::now();
    let results = world.audit().await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(25));
    assert!(results.partial);
    let letters: String = results.outcomes.values().map(letter).collect();
    assert_eq!(letters.len(), world.mutants.len());
    assert!(letters.contains('-') && letters.contains('K'), "{letters}");
    for outcome in results.outcomes.values() {
        if letter(outcome) == '-' {
            assert!(reason(outcome).contains("time limit"), "{outcome:?}");
        }
    }
}

#[tokio::test]
async fn a_cancelled_audit_leaves_nothing() {
    let slow = format!(
        "{TESTS}test('slow', async () => {{\n\
           discount(200); await new Promise((ok) => setTimeout(ok, 30000));\n}}, 60000);\n"
    );
    let mut world = World::new(5, &[("tests/price.test.ts", &slow)]).await;
    let stop = CancellationToken::new();
    let later = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        later.cancel();
    });
    let began = Instant::now();
    let results = world.audit_until(&stop).await;
    assert!(matches!(results, Err(Failure::Cancelled)), "{results:?}");
    assert!(began.elapsed() < Duration::from_secs(15));
}

#[tokio::test]
async fn a_file_that_no_test_loads_is_not_reached() {
    let tests =
        "import { expect, test } from 'vitest';\ntest('a', () => { expect(1).toBe(1); });\n";
    let mut world = World::new(5, &[("tests/a.test.ts", tests)]).await;
    let results = world.audit().await.unwrap();
    assert!(results.no_test_loads_file);
    assert!(results.outcomes.values().all(|o| letter(o) == 'N'));
}

#[tokio::test]
async fn tests_of_a_build_of_the_file_are_an_error() {
    let tests = r#"
import { expect, test } from "vitest";
import { total } from "../lib/price.js";
test("total", () => { expect(total(1, 2)).toBe(3); });
"#;
    let built = "export function total(a, b) {\n  return a + b;\n}\n";
    let files = [("tests/a.test.ts", tests), ("lib/price.js", built)];
    let mut world = World::new(5, &files).await;
    let Err(Failure::OtherCopyLoaded { path }) = world.audit().await else {
        panic!("the tests load the build");
    };
    assert!(path.ends_with("lib/price.js"), "{path:?}");
}

/// What plain vitest says about the mutants of `cases.txt`, with each typed into the file: `K` when
/// it fails and `S` when it passes. A name that is not in there is passed over.
const CASES: &str = "\
spy_write KK
json_spy K
dynamic_other K
dynamic_self KK
file_fixture K
memo K
before_all_depends S
names KKK
global_setup_state S
child_process K
worker_thread K
only_child K
exit_forks KK
close_fds_forks KK
left_forks KKK
exit_threads KK
gen_fresh KS
gen_content KS
gen_plugin KS
gen_two_projects KS
gen_resolve SK
gen_resolve_gs SK
gen_temporary KS
cond_pkg_imports_gs SSSS
cond_pkg_imports SS
pkg_main SK
cond_pkg_main SK
cond_link_gs SK
cond_plugin_silent SK
cond_plugin_watch SK
plugin_fresh SK
glob_empty SK
glob_empty_gs SK
cond_tsconfig SS
remove SK
remove_gs SK
link_fresh SK
aborts KK
close_fds_threads KK
left_threads KKK
snap KK
projects K
shared SS
in_source K
late K
after_all K
fake_timers KK
write_file_mock K
order_flip KS
order_flip2 KS
stack KK
stack2 KK
mock_fs_shared KK
mock_fs K
spy_read_shared KK
spy_restored K
spy_beforeall K
ways K
after_off K
flip KS
flip_survive KKKK
global_flag K
only_require K
only_actual K
require_and_plain K
fork KK
spawn KK
only_worker KK
worker_in_threads K
server_in_global_setup KS
shuffle KS
own_sequencer KS
env_compare_top SK
env_frozen SK
env_child_prints_top S
env_child_only_when_on K
env_restore_after_each SS
env_shared_base KK
tinyexec_cli K
shell_script K
virtual_module K
only_appears K
mocks_folder K
mocks_package K
serializer_file K
lazy_server K
context_with_process K
config_plugin_server K
cli_runner_pkg K
global_setup_pkg K
two_projects K
worker_pkg K
loader_nomention K
createrequire_pkg K
config_plugin_lazy_env K
env_setup K
global_setup_inject K
preload_snap K
lingering_child S
";

#[tokio::test]
async fn hard_cases_come_out_as_with_plain_vitest() {
    let text = include_str!("projects/typescript/cases.txt");
    let expected: HashMap<&str, &str> = (CASES.lines())
        .filter_map(|line| line.split_once(' '))
        .collect();
    let only = std::env::var("CHAOS_CASES").ok();
    let major = std::env::var("CHAOS_VITEST").map_or(5, |major| major.parse().unwrap());
    let mut wrong = Vec::new();
    for case in text.split("\n=== ").skip(1) {
        let (name, rest) = case.split_once('\n').unwrap();
        let chosen = |only: &String| only.split(',').any(|o| o == name);
        if !only.as_ref().is_none_or(chosen) {
            continue;
        }
        let Some(letters) = expected.get(name) else {
            continue;
        };
        let (head, files) = rest.split_once("--- ").unwrap();
        let long = format!("\n// {}\n", "x".repeat(3000));
        let files = files.replace("\nLONG\n", &long).replace("PORT", "45683");
        let mut all = vec![("src/price.ts", OTHER_PRICE)];
        all.extend(files.split("\n--- ").map(|f| f.split_once('\n').unwrap()));
        let changes: Vec<(&str, &str)> = (head.lines())
            .filter_map(|line| line.strip_prefix("mutant: ")?.split_once(" => "))
            .collect();
        let mut world = World::new(major, &all).await.only(&changes);
        let what = match world.audit().await {
            Ok(results) => (changes.iter())
                .map(|(from, to)| match world.outcome(&results, from, to) {
                    Outcome::TimedOut => 'K',
                    Outcome::NotReached => 'S',
                    other => letter(other),
                })
                .collect(),
            Err(failure) => format!("{failure:?}"),
        };
        if what != **letters {
            wrong.push(format!("{name}: {what}, plain vitest says {letters}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn the_flags_of_the_command_work() {
    let world = World::new(5, &[("tests/price.test.ts", TESTS)]).await;
    let (code, out, err) = chaos(&world, &["audit", "src/price.ts", "--lines", "5-5"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("amount >= 100"), "{out}");
    assert!(!out.contains("a - b") && !out.contains("pytest"), "{out}");
    let few = [
        "audit",
        "src/price.ts",
        "--lines",
        "5",
        "--max-survivors",
        "1",
    ];
    let (code, out, err) = chaos(&world, &[&few[..], &["--json"]].concat());
    assert_eq!(code, 0, "{err}");
    let json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["survivors"].as_array().unwrap().len(), 1, "{json}");
    assert!(json["survivors_hidden"].as_u64().unwrap() > 0, "{json}");
    let (code, _, err) = chaos(&world, &["audit", "src/price.ts", "--time-limit", "0"]);
    assert_ne!(code, 0, "{err}");
}

#[tokio::test]
async fn strings_are_changed_only_when_asked() {
    let source = "export function name() {\n  return \"abc\";\n}\n";
    let tests = "import { expect, test } from 'vitest';\nimport { name } from '../src/price';\n\
                 test('name', () => { expect(name()).toBe('abc'); });\n";
    let files = [("src/price.ts", source), ("tests/a.test.ts", tests)];
    let world = World::new(5, &files).await;
    let mut counts = Vec::new();
    for more in [&[][..], &["--strings"]] {
        let args = [&["audit", "src/price.ts", "--json"], more].concat();
        let (code, out, err) = chaos(&world, &args);
        assert_eq!(code, 0, "{err}");
        let json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["survived"], 0, "{json}");
        counts.push(json["killed"].as_u64().unwrap());
    }
    assert!(counts[1] > counts[0], "{counts:?}");
}

#[tokio::test]
async fn one_package_of_a_workspace_says_that_the_others_did_not_run() {
    let files = [
        (
            "package.json",
            r#"{"type": "module", "workspaces": ["packages/*"]}"#,
        ),
        (
            "packages/a/package.json",
            r#"{"name": "a", "type": "module", "devDependencies": {"vitest": "5"}}"#,
        ),
        ("packages/a/src/price.ts", PRICE),
        ("packages/a/tests/price.test.ts", TESTS),
        (
            "packages/b/package.json",
            r#"{"name": "b", "type": "module"}"#,
        ),
    ];
    let world = World::new(5, &files).await;
    let args = ["audit", "packages/a/src/price.ts", "--lines", "2", "--json"];
    let (code, out, err) = chaos(&world, &args);
    assert_eq!(code, 0, "{err}");
    let json: Value = serde_json::from_str(&out).unwrap();
    let notes = json["notes"].to_string();
    assert!(
        notes.contains("packages/a") && notes.contains("other packages"),
        "{notes}"
    );
    assert!(json["killed"].as_u64().unwrap() > 0, "{json}");
}

#[tokio::test]
async fn another_version_of_jest_is_refused() {
    let world = World::new(5, &[("jest.config.js", "export default {};\n")]).await;
    let packages = world.repo.join("node_modules");
    fs::remove_dir_all(&packages).unwrap();
    for (file, text) in [
        (
            "jest/package.json",
            r#"{"name": "jest", "version": "29.7.0"}"#,
        ),
        ("jest/bin/jest.js", ""),
    ] {
        let path = packages.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let (code, out, err) = chaos(&world, &["audit", "src/price.ts"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("29.7.0"), "{err}");
    assert!(err.contains("vitest 4 and 5, and jest 30"), "{err}");
}

#[tokio::test]
async fn every_test_file_is_used() {
    let of = |name: &str, call: &str| {
        format!(
            "import {{ expect, test }} from 'vitest';\nimport {{ {name} }} from '../src/price';\n\
             test('{name}', () => {{ expect({name}({call})); }});\n\
             test('{name} is right', () => {{ expect({name}({call})).toBe(3); }});\n"
        )
    };
    let (total, discount, unused) = (of("total", "1, 2"), of("discount", "3"), of("unused", "-3"));
    let files = [
        ("tests/total.test.ts", &*total),
        ("tests/discount.test.ts", &discount),
        ("tests/unused.test.ts", &unused),
    ];
    for major in VERSIONS {
        let mut world = World::new(major, &files).await;
        let results = world.audit().await.unwrap();
        assert_eq!(results.files_used, 3);
        assert_eq!(results.tests_used, 6);
        for (from, to, letter_of) in [
            ("a + b", "a - b", 'K'),
            ("-a", "a", 'K'),
            ("amount > 100", "amount >= 100", 'S'),
        ] {
            let outcome = world.outcome(&results, from, to);
            assert_eq!(letter(outcome), letter_of, "{from} -> {to}: {outcome:?}");
        }
    }
}

/// The user can allow more workers, and there is still one, with the same outcomes.
#[tokio::test]
async fn changes_are_tested_one_at_a_time_however_many_workers_are_allowed() {
    for major in VERSIONS {
        let mut world = World::new(major, &[("tests/price.test.ts", TESTS)]).await;
        world.settings.workers = Some(1);
        let one = world.audit().await.unwrap();
        world.settings.workers = Some(4);
        let four = world.audit().await.unwrap();
        assert_eq!(one.fewer_workers_reason, None);
        assert_eq!((four.workers, four.one_worker_reason), (1, None));
        assert_eq!(four.fewer_workers_reason, Some(ONE_AT_A_TIME));
        assert_eq!(one.outcomes, four.outcomes, "vitest {major}");
        let letters: BTreeSet<char> = four.outcomes.values().map(letter).collect();
        assert_eq!(letters, BTreeSet::from(['K', 'N', 'S']));
    }
}

/// Two functions, each with a test that asks a server on a fixed port for the sum. As test helpers
/// often do, a test starts the server when nobody has, and else uses the one that is there. So with
/// another change beside it, a test could get its answer from the server of that one, and then its
/// own change survived.
#[tokio::test]
async fn a_server_of_another_change_never_hides_a_survivor() {
    let source = "\
export function total(a: number, b: number) { return a + b; }
export function net(a: number, b: number) { return a - b; }
";
    let helper = r#"import { once } from "node:events";
import net from "node:net";
import * as price from "../src/price";
export const ask = async (name: string) => {
  const server = net.createServer((client) => {
    client.on("data", (data) => client.end(String(price[`${data}`](5, 3))));
  });
  const isMine = await new Promise((done) => {
    server.once("error", () => done(false));
    server.listen(PORT, "127.0.0.1", () => done(true));
  });
  const client = net.connect(PORT, "127.0.0.1");
  client.write(name);
  const [answer] = await once(client, "data");
  await new Promise((done) => setTimeout(done, 1000));
  if (isMine) server.close();
  return String(answer);
};
"#;
    let helper = helper.replace("PORT", &common::free_port().to_string());
    let test = |name: &str, answer: u32| {
        format!(
            "import {{ expect, test }} from 'vitest';\n\
             import {{ {name} }} from '../src/price';\nimport {{ ask }} from './ask';\n\
             test('{name}', async () => {{\n  {name}(1, 1);\n  \
             expect(await ask('{name}')).toBe('{answer}');\n}});\n"
        )
    };
    let files = [
        ("src/price.ts", source),
        ("tests/ask.ts", &helper),
        ("tests/total.test.ts", &test("total", 8)),
        ("tests/net.test.ts", &test("net", 2)),
    ];
    let changes = [("a + b", "a - b"), ("a - b", "a + b")];
    let mut world = World::new(5, &files).await.only(&changes);
    world.settings.workers = Some(4);
    world.memory = 8 << 30;
    let mut letters = Vec::new();
    for _ in 0..10 {
        let results = world.audit().await.unwrap();
        letters.push(results.outcomes.values().map(letter).collect::<String>());
    }
    assert_eq!(letters, ["KK"; 10]);
}

/// With a global setup and with several selections, of which none can decide.
#[tokio::test]
async fn what_stays_broken_after_a_mutant_never_decides() {
    // `a - b` breaks what every later run looks at. The first test file is the likely one, the
    // others make that there is more than one selection.
    let first = r#"
import { existsSync, writeFileSync } from "node:fs";
import { expect, test } from "vitest";
import { discount, total } from "../src/price";
test("shared", () => {
  if (total(1, 2) !== 3) writeFileSync("OUTSIDE/broken", "");
  discount(200);
  expect(existsSync("OUTSIDE/broken")).toBe(false);
});
"#;
    let setup = "export default function () {}\n";
    let config = "export default { test: { globalSetup: ['./setup.mjs'] } };\n";
    let files = [
        ("tests/a.test.ts", first),
        ("tests/b.test.ts", first),
        ("tests/c.test.ts", first),
        ("setup.mjs", setup),
        ("vitest.config.mjs", config),
    ];
    let world = World::new(5, &files).await;
    let mut world = world.only(&[
        ("a + b", "a - b"),
        ("amount > 100", "amount >= 100"),
        ("amount - 10", "amount + 10"),
    ]);
    let results = world.audit().await.unwrap();
    for (from, to) in [
        ("amount > 100", "amount >= 100"),
        ("amount - 10", "amount + 10"),
    ] {
        let outcome = world.outcome(&results, from, to);
        assert_eq!(letter(outcome), 'P', "{outcome:?}");
    }
}

/// The server of the setup stays spoilt for as long as its session is there.
#[tokio::test]
async fn with_a_global_setup_a_kill_is_the_work_of_the_mutant_itself() {
    let setup = r#"
import http from "node:http";
export default function (project) {
  let spoilt = false;
  const server = http.createServer((request, answer) => {
    if (request.url === "/spoil") spoilt = true;
    answer.end(String(spoilt));
  });
  return new Promise((ok) => server.listen(0, "127.0.0.1", () => {
    project.provide("port", server.address().port);
    ok(() => server.close());
  }));
}
"#;
    let tests = r#"
import { expect, inject, test } from "vitest";
import { discount, total } from "../src/price";
const ask = async (what: string) =>
  (await fetch(`http://127.0.0.1:${inject("port")}/${what}`)).text();
test("server", async () => { discount(200); expect(await ask("")).toBe("false"); });
test("total", async () => { if (total(1, 2) !== 3) await ask("spoil"); });
test("discount", () => { expect(discount(200)).toBe(190); });
"#;
    let config = "export default { test: { globalSetup: ['./setup.mjs'] } };\n";
    let files = [
        ("tests/a.test.ts", tests),
        ("setup.mjs", setup),
        ("vitest.config.mjs", config),
    ];
    for major in VERSIONS {
        let mut world = World::new(major, &files).await.only(&[
            ("a + b", "a - b"),
            ("amount > 100", "amount >= 100"),
            ("amount - 10", "amount + 10"),
        ]);
        let results = world.audit().await.unwrap();
        let of = |from, to| letter(world.outcome(&results, from, to));
        assert_eq!(of("a + b", "a - b"), 'S');
        assert_eq!(of("amount > 100", "amount >= 100"), 'S');
        assert_eq!(of("amount - 10", "amount + 10"), 'K');
        assert!(world.notes.iter().any(|note| note.contains("global setup")));
    }
}

#[tokio::test]
async fn every_note_and_the_message_of_vitest_reach_the_user() {
    let broken = "import { test } from 'vitest';\nimport { total } from '../src/price';\n\
                  total(1, 2);\ntest('a', () => {});\nthrow new Error('while collecting');\n";
    let files = [
        ("tests/price.test.ts", TESTS),
        ("tests/broken.test.ts", broken),
        (
            "chaos.toml",
            "workers = 1\ntests = [\"tests\", \"gone.test.ts\"]\n",
        ),
    ];
    let world = World::new(5, &files).await;
    let (code, text, err) = chaos(&world, &["audit", "src/price.ts", "--lines", "5"]);
    assert_eq!(code, 0, "{err}");
    let args = ["audit", "src/price.ts", "--lines", "5", "--json"];
    let (code, out, err) = chaos(&world, &args);
    assert_eq!(code, 0, "{err}");
    let json: Value = serde_json::from_str(&out).unwrap();
    for notes in [text, json["notes"].to_string()] {
        assert!(notes.contains("while collecting"), "{notes}");
        assert!(notes.contains("gone.test.ts"), "{notes}");
    }
    // An audit that reuses what was caught runs the tests again, and warns itself and once.
    for _ in 0..2 {
        let (code, out, err) = chaos_reusing(&world, &args, |_| {});
        assert_eq!(code, 0, "{err}");
        let again: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(again["reused"], json["killed"], "{again}");
        assert_eq!(again["notes"], json["notes"], "{again}");
    }
}

/// Only Python projects can have patterns there. The path is the one in the project, since the
/// copy is gone when somebody reads it.
#[tokio::test]
async fn a_pattern_in_the_tests_setting_is_refused_with_the_reason() {
    for (tests, is_pattern) in [("tests/*.test.ts", true), ("tests/gone.test.ts", false)] {
        let settings = format!("tests = [\"{tests}\"]\n");
        let files = [
            ("tests/price.test.ts", TESTS),
            ("chaos.toml", settings.as_str()),
        ];
        let world = World::new(5, &files).await;
        let (code, _, error) = chaos(&world, &["audit", "src/price.ts"]);
        assert_eq!(code, 1, "{error}");
        let named = format!("vitest has no test file {tests}.");
        assert!(error.contains(&named), "{error}");
        assert_eq!(error.contains("not patterns"), is_pattern, "{error}");
        assert!(!error.contains("sandboxes"), "{error}");
    }
}

/// As a setup does that builds the project with a compiler that checks types.
#[tokio::test]
async fn a_build_that_checks_types_accepts_the_switches() {
    let setup = r#"
import { readFileSync } from "node:fs";
export default function () {
  const source = readFileSync("src/price.ts", "utf8");
  const isChecked = !/^(\/\/.*\n)*\/\/ @ts-nocheck/.test(source);
  if (source.includes("__chaos") && isChecked) throw new Error("the build fails");
}
"#;
    let config = "export default { test: { globalSetup: ['./setup.mjs'] } };\n";
    let files = [
        ("tests/a.test.ts", TESTS),
        ("setup.mjs", setup),
        ("vitest.config.mjs", config),
    ];
    let world = World::new(5, &files).await;
    let mut world = world.only(&[("a + b", "a - b"), ("amount > 100", "amount >= 100")]);
    let results = world.audit().await.unwrap();
    let of = |from, to| letter(world.outcome(&results, from, to));
    assert_eq!(of("a + b", "a - b"), 'K');
    assert_eq!(of("amount > 100", "amount >= 100"), 'S');
}

/// A test that waits for what never comes fails after the time that the project gives it, which
/// can be long. Its usual time is the limit, also when each mutant has a new session, and not
/// the time of the whole first run.
#[tokio::test]
async fn the_limit_of_a_mutant_has_nothing_to_do_with_other_tests() {
    let tests = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("waits", async () => {
  const sum = total(1, 2);
  if (sum !== 3) await new Promise(() => {});
  expect(sum).toBe(3);
}, 10000);
"#;
    let slow = r#"
import { expect, test } from "vitest";
import { discount } from "../src/price";
test("slow", async () => {
  await new Promise((ok) => setTimeout(ok, 12000));
  expect(discount(200)).toBe(190);
}, 60000);
"#;
    let files = [
        ("tests/a.test.ts", tests),
        ("tests/b.test.ts", slow),
        ("setup.mjs", "export default function () {}\n"),
        (
            "vitest.config.mjs",
            "export default { test: { globalSetup: ['./setup.mjs'] } };\n",
        ),
    ];
    let mut world = World::new(5, &files).await.only(&[("a + b", "a - b")]);
    let results = world.audit().await.unwrap();
    let outcome = world.outcome(&results, "a + b", "a - b");
    assert_eq!(letter(outcome), 'T', "{outcome:?}");
}

/// What the first run leaves stays in the files that a global setup may have made. A test that
/// fails on it passes in files that nothing has run on, so that is where its mutants run.
#[tokio::test]
async fn a_test_that_passes_only_once_decides_in_files_that_are_new() {
    let tests = r#"
import { existsSync, writeFileSync } from "node:fs";
import { expect, test } from "vitest";
import { discount } from "../src/price";
test("once", () => {
  expect(existsSync("ran.txt")).toBe(false);
  writeFileSync("ran.txt", "");
  expect(discount(200)).toBe(190);
});
"#;
    let files = [
        ("tests/a.test.ts", tests),
        ("setup.mjs", "export default function () {}\n"),
        (
            "vitest.config.mjs",
            "export default { test: { globalSetup: ['./setup.mjs'] } };\n",
        ),
    ];
    let mut world = World::new(5, &files).await.only(&[
        ("amount > 100", "amount >= 100"),
        ("amount - 10", "amount + 10"),
    ]);
    let results = world.audit().await.unwrap();
    let of = |from, to| letter(world.outcome(&results, from, to));
    assert_eq!(of("amount > 100", "amount >= 100"), 'S');
    assert_eq!(of("amount - 10", "amount + 10"), 'K');
}

/// A file that may use the audited one and hangs costs a part of the time, not the audit. What
/// it would have reached is not known then.
#[tokio::test]
async fn a_file_that_hangs_before_it_shows_what_it_uses_is_left_out() {
    let hangs = r#"
import { test } from "vitest";
test("hangs", async () => {
  await new Promise(() => {});
  const name = "../src/price";
  await import(/* @vite-ignore */ name);
}, 600000);
"#;
    let files = [
        ("tests/price.test.ts", TESTS),
        ("tests/hangs.test.ts", hangs),
    ];
    let mut world = World::new(5, &files).await;
    world.settings.time_limit = Duration::from_secs(80);
    let results = world.audit().await.unwrap();
    let of = |from, to| letter(world.outcome(&results, from, to));
    assert_eq!(of("a + b", "a - b"), 'K');
    assert_eq!(of("amount > 100", "amount >= 100"), 'S');
    assert_eq!(of("-a", "+a"), 'P');
    let notes = world.notes.join("\n");
    assert!(
        notes.contains("did not finish: tests/hangs.test.ts"),
        "{notes}"
    );
}

/// Not the fault of the project, so it may not say so. No test runs at all then.
#[tokio::test]
async fn a_build_that_refuses_the_switches_is_named() {
    let setup = r#"
import { readFileSync } from "node:fs";
export default function () {
  const source = readFileSync("src/price.ts", "utf8");
  if (source.includes("__chaos")) throw new Error("the build fails");
}
"#;
    let config = "export default { test: { globalSetup: ['./setup.mjs'] } };\n";
    let files = [
        ("tests/a.test.ts", TESTS),
        ("setup.mjs", setup),
        ("vitest.config.mjs", config),
    ];
    let mut world = World::new(5, &files).await;
    let Err(Failure::BrokenBySwitches { names }) = world.audit().await else {
        panic!("only the switches stop the build");
    };
    assert!(names[0].contains("the build fails"), "{names:?}");
}

/// Sends this signal to each process of which the number appears in `OUTSIDE/pid`, as a program
/// that guards the memory would.
fn stop_what_waits(world: &World, signal: i32) -> tokio::task::JoinHandle<()> {
    let file = world.base().join("pid");
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            if let Ok(pid) = text.trim().parse::<i32>() {
                fs::remove_file(&file).unwrap();
                unsafe { libc::kill(pid, signal) };
            }
        }
    })
}

/// A test that waits to be stopped when `when` holds. With `once` only the first time. `pid` is
/// `pid` for the worker of vitest and `ppid` for the process that keeps vitest loaded.
fn waits(when: &str, once: bool, pid: &str) -> String {
    format!(
        "import {{ existsSync, writeFileSync }} from 'node:fs';\n\
         import {{ expect, test }} from 'vitest';\n\
         import {{ discount, total }} from '../src/price';\n\
         test('waits', async () => {{\n\
           const sum = total(1, 2);\n\
           if ({when} && !({once} && existsSync('OUTSIDE/was'))) {{\n\
             writeFileSync('OUTSIDE/was', '');\n\
             writeFileSync('OUTSIDE/pid', `${{process.{pid}}}\\n`);\n\
             await new Promise((ok) => setTimeout(ok, 60000));\n\
           }}\n\
         }}, 90000);\n\
         test('discount', () => {{ expect(discount(200)).toBe(190); }});\n"
    )
}

#[tokio::test]
async fn a_signal_from_outside_is_no_kill_unless_it_comes_again() {
    for (major, signal, pid, once) in [
        (4, libc::SIGKILL, "pid", true),
        (5, libc::SIGTERM, "pid", true),
        (4, libc::SIGTERM, "ppid", true),
        (5, libc::SIGKILL, "ppid", true),
        (5, libc::SIGKILL, "pid", false),
        (5, libc::SIGTERM, "ppid", false),
    ] {
        let tests = waits("sum !== 3", once, pid);
        let world = World::new(major, &[("tests/a.test.ts", &tests)]).await;
        let mut world = world.only(&[("a + b", "a - b"), ("amount - 10", "amount + 10")]);
        let guard = stop_what_waits(&world, signal);
        let results = world.audit().await.unwrap();
        guard.abort();
        let of = |from, to| world.outcome(&results, from, to);
        let what = format!("vitest {major}, {signal} to {pid}, once: {once}");
        let expected = if once { 'S' } else { 'K' };
        let outcome = of("a + b", "a - b");
        assert_eq!(letter(outcome), expected, "{what}: {outcome:?}");
        assert_eq!(letter(of("amount - 10", "amount + 10")), 'K', "{what}");
    }
}

#[tokio::test]
async fn a_signal_from_outside_in_the_first_run_is_told() {
    for (signal, name, pid) in [
        (libc::SIGKILL, "9 (SIGKILL)", "pid"),
        (libc::SIGTERM, "15 (SIGTERM)", "ppid"),
    ] {
        let tests = waits("true", true, pid);
        let world = World::new(5, &[("tests/a.test.ts", &tests)]).await;
        let mut world = world.only(&[("a + b", "a - b"), ("amount - 10", "amount + 10")]);
        let guard = stop_what_waits(&world, signal);
        let results = world.audit().await.unwrap();
        guard.abort();
        let of = |from, to| letter(world.outcome(&results, from, to));
        assert_eq!(of("a + b", "a - b"), 'S');
        assert_eq!(of("amount - 10", "amount + 10"), 'K');
        let notes = world.notes.join("\n");
        assert!(
            notes.contains(&format!("stopped by signal {name}")),
            "{notes}"
        );
        assert!(notes.contains("short of memory"), "{notes}");
        assert!(results.unreliable_tests.is_empty());
    }
}

#[tokio::test]
async fn a_first_run_that_is_stopped_every_time_names_the_signal() {
    let tests = format!(
        "{TESTS}import {{ readFileSync }} from 'node:fs';\n\
         test('big', () => {{\n\
           const isSwitched = readFileSync('src/price.ts', 'utf8').includes('__chaos');\n\
           if (isSwitched) process.kill(process.pid, 'SIGKILL');\n}});\n"
    );
    let mut world = World::new(5, &[("tests/a.test.ts", &tests)]).await;
    let Err(failure) = world.audit().await else {
        panic!("every first run is stopped");
    };
    let text = failure.to_string();
    assert!(text.contains("signal 9 (SIGKILL)"), "{text}");
    assert!(text.contains("short of memory"), "{text}");
}

#[tokio::test]
async fn an_extra_file_that_is_stopped_from_outside_runs_again() {
    // Nothing shows that this file loads the audited one, so it only runs to find out.
    let hidden = "import { existsSync, writeFileSync } from 'node:fs';\n\
         import { expect, test } from 'vitest';\n\
         import { load } from 'loads-all';\n\
         test('hidden', async () => {\n\
           if (!existsSync('OUTSIDE/was')) {\n\
             writeFileSync('OUTSIDE/was', '');\n\
             writeFileSync('OUTSIDE/pid', `${process.pid}\\n`);\n\
             await new Promise((ok) => setTimeout(ok, 60000));\n\
           }\n\
           expect((await load()).total(1, 2)).toBe(3);\n\
         }, 90000);\n";
    let user = "import { test } from 'vitest'; import { total } from '../src/price';\n\
                test('user', () => { total(1, 2); });\n";
    let files = [
        (
            "node_modules/loads-all/package.json",
            r#"{"type": "module", "exports": "./i.js"}"#,
        ),
        (
            "node_modules/loads-all/i.js",
            "export const load = () => import(process.cwd() + '/src/' + 'price.ts');",
        ),
        ("tests/hidden.test.ts", hidden),
        ("tests/user.test.ts", user),
    ];
    let world = World::new(5, &files).await;
    let mut world = world.only(&[("a + b", "a - b")]);
    let guard = stop_what_waits(&world, libc::SIGKILL);
    let results = world.audit().await.unwrap();
    guard.abort();
    let outcome = world.outcome(&results, "a + b", "a - b");
    assert_eq!(letter(outcome), 'K', "{outcome:?}");
    let notes = world.notes.join("\n");
    assert!(notes.contains("stopped by signal 9 (SIGKILL)"), "{notes}");
}

/// The text in the command of a worker of vitest, and in that of a session: the file that Chaos
/// starts it with, which then loads that of vitest.
const WORKER: &str = "/worker-";
const SESSION: &str = "vitest_driver.mjs";

/// Sends this signal to the workers of vitest as soon as they start, when `hit` says so for their
/// number, from 1.
fn stop_workers_that_start(
    world: &World,
    signal: i32,
    hit: impl Fn(usize) -> bool + Send + 'static,
) -> tokio::task::JoinHandle<usize> {
    stop_what_starts(world, WORKER, move |number| hit(number).then_some(signal))
}

/// What the system tells of processes. Empty when it is gone.
#[cfg(not(target_os = "macos"))]
mod system {
    use std::fs;

    pub fn ids() -> Vec<i32> {
        let all = fs::read_dir("/proc").unwrap().flatten();
        all.filter_map(|entry| entry.file_name().to_string_lossy().parse().ok())
            .collect()
    }

    fn read(pid: i32, file: &str) -> String {
        let bytes = fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn command(pid: i32) -> String {
        read(pid, "cmdline")
    }

    pub fn environment(pid: i32) -> String {
        read(pid, "environ")
    }

    pub fn parent(pid: i32) -> Option<i32> {
        let status = read(pid, "status");
        let id = status.lines().find_map(|line| line.strip_prefix("PPid:"))?;
        Some(id.trim().parse().unwrap())
    }
}

/// As above.
#[cfg(target_os = "macos")]
mod system {
    use std::mem::size_of;
    use std::ptr::{from_mut, null_mut};

    pub fn ids() -> Vec<i32> {
        let mut ids = vec![0i32; 16 * 1024];
        let size = (ids.len() * size_of::<i32>()) as i32;
        let count = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), size) };
        assert!(count > 0, "{}", std::io::Error::last_os_error());
        ids.truncate(count as usize);
        ids
    }

    /// The arguments, and then the environment.
    fn strings(pid: i32) -> Option<(String, String)> {
        let mut all = vec![0u8; 1024 * 1024];
        let mut size = all.len();
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let (ids, to) = (name.as_mut_ptr(), all.as_mut_ptr().cast());
        let status = unsafe { libc::sysctl(ids, 3, to, &mut size, null_mut(), 0) };
        if status != 0 {
            return None;
        }
        // The number of arguments, the path of the program, zeros, and then each with a zero.
        let (count, rest) = all.get(..size)?.split_first_chunk()?;
        let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
        let rest = &rest[rest.iter().position(|byte| *byte == 0)?..];
        let rest = &rest[rest.iter().position(|byte| *byte != 0)?..];
        let rest = String::from_utf8_lossy(rest);
        let mut each = rest.split('\0');
        let arguments: Vec<&str> = each.by_ref().take(count).collect();
        let environment: Vec<&str> = each.collect();
        Some((arguments.join(" "), environment.join("\n")))
    }

    pub fn command(pid: i32) -> String {
        strings(pid).unwrap_or_default().0
    }

    pub fn environment(pid: i32) -> String {
        strings(pid).unwrap_or_default().1
    }

    pub fn parent(pid: i32) -> Option<i32> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        let to = from_mut(&mut info).cast();
        let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, to, size) };
        (got == size).then_some(info.pbi_ppid as i32)
    }
}

/// The same for what has this text in its command, as the system tells it. Gives how many there were.
fn stop_what_starts(
    world: &World,
    what: &'static str,
    signal: impl Fn(usize) -> Option<i32> + Send + 'static,
) -> tokio::task::JoinHandle<usize> {
    let base = world.base().display().to_string();
    tokio::task::spawn_blocking(move || {
        let is_what = |pid: i32| system::command(pid).contains(what);
        let mut seen = std::collections::HashSet::new();
        while Path::new(&base).exists() && !Path::new(&base).join("over").exists() {
            for pid in system::ids() {
                let is_ours = || system::environment(pid).contains(&base);
                if seen.contains(&pid) || !is_what(pid) || !is_ours() {
                    continue;
                }
                // Until it starts its own program, a new process looks like the one that made it.
                if system::parent(pid).is_none_or(is_what) {
                    continue;
                }
                seen.insert(pid);
                if let Some(signal) = signal(seen.len()) {
                    unsafe { libc::kill(pid, signal) };
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        seen.len()
    })
}

const TWO: [(&str, &str); 2] = [
    ("amount > 100", "amount >= 100"),
    ("amount - 10", "amount + 10"),
];

#[tokio::test]
async fn a_worker_that_is_killed_while_it_starts_is_no_timeout() {
    for (major, signal) in [
        (4, libc::SIGKILL),
        (5, libc::SIGKILL),
        (4, libc::SIGTERM),
        (5, libc::SIGTERM),
    ] {
        let world = World::new(major, &[("tests/price.test.ts", TESTS)]).await;
        let mut world = world.only(&TWO);
        // The first one has the first run, which must not wait either.
        let guard = stop_workers_that_start(&world, signal, |number| number % 2 == 1);
        let began = Instant::now();
        let results = world.audit().await.unwrap();
        fs::write(world.base().join("over"), "").unwrap();
        guard.await.unwrap();
        let what = format!("vitest {major}, {signal}");
        let of = |(from, to)| letter(world.outcome(&results, from, to));
        assert_eq!(TWO.map(of), ['S', 'K'], "{what}");
        assert!(began.elapsed() < Duration::from_secs(40), "{what}");
        let name = if signal == libc::SIGKILL {
            "9 (SIGKILL)"
        } else {
            "15 (SIGTERM)"
        };
        let begin = format!(
            "While the mutants were tested, the process of the tests was stopped by signal {name} ("
        );
        let count = world
            .notes
            .iter()
            .filter(|note| note.starts_with(&begin))
            .count();
        assert_eq!(count, 1, "{:?}", world.notes);
    }
}

#[tokio::test]
async fn what_is_stopped_from_outside_every_time_is_not_measured() {
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", TESTS)]).await;
        let mut world = world.only(&TWO);
        let guard = stop_workers_that_start(&world, libc::SIGKILL, |number| number > 1);
        let results = world.audit().await.unwrap();
        fs::write(world.base().join("over"), "").unwrap();
        guard.await.unwrap();
        for (from, to) in TWO {
            let outcome = world.outcome(&results, from, to);
            assert_eq!(letter(outcome), '?', "vitest {major}: {outcome:?}");
            assert!(
                reason(outcome).contains("signal 9 (SIGKILL)"),
                "{outcome:?}"
            );
        }
    }
}

/// Each time by another signal, so it never looks like the work of the mutant.
#[tokio::test]
async fn a_mutant_runs_again_at_most_three_times() {
    let world = World::new(5, &[("tests/price.test.ts", TESTS)]).await;
    let mut world = world.only(&TWO);
    let guard = stop_what_starts(&world, WORKER, |number| match number {
        // The first run, and the two checks without a mutant of the first one.
        1 => None,
        number if number.is_multiple_of(2) => Some(libc::SIGKILL),
        _ => Some(libc::SIGTERM),
    });
    let results = world.audit().await.unwrap();
    fs::write(world.base().join("over"), "").unwrap();
    let count = guard.await.unwrap();
    for (from, to) in TWO {
        assert_eq!(letter(world.outcome(&results, from, to)), '?');
    }
    // For each: a check, and at the end one more and the mutant itself, with twice, twice and
    // four runs.
    assert!(count <= 1 + 2 * 8, "{count}");
}

#[tokio::test]
async fn a_mutant_that_stops_its_process_is_noticed_also_after_a_signal_from_outside() {
    let source = r#"
export function price(n: number) { return n > 100 ? n - 10 : n; }
export function guard(n: number) {
  if (n > 5) process.kill(process.pid, "SIGKILL");
  return n;
}
"#;
    let test = r#"
import { expect, test } from "vitest";
import { guard, price } from "../src/price";
test("price", () => { expect(price(200)).toBe(190); });
test("guard", async () => {
  expect(guard(1)).toBe(1);
  await new Promise((ok) => setTimeout(ok, 50));
});
"#;
    for major in VERSIONS {
        let files = [("src/price.ts", source), ("tests/price.test.ts", test)];
        let world = World::new(major, &files).await;
        let mut world = world.only(&[("n - 10", "n + 10"), ("n > 5", "n < 5")]);
        // Those of the check without a mutant, so that the signal is sure to be from outside.
        let guard =
            stop_workers_that_start(&world, libc::SIGKILL, |number| (2..=3).contains(&number));
        let results = world.audit().await.unwrap();
        fs::write(world.base().join("over"), "").unwrap();
        guard.await.unwrap();
        for (from, to) in [("n - 10", "n + 10"), ("n > 5", "n < 5")] {
            let outcome = world.outcome(&results, from, to);
            assert_eq!(letter(outcome), 'K', "vitest {major}, {to}: {outcome:?}");
        }
    }
}

/// A project in which a session stops itself with a signal at this moment of its start, as a
/// program that guards the memory would. `when` tells in JavaScript which ones do, by their
/// `number` from 1. They count themselves, in files `OUTSIDE/start-<number>`: from outside a
/// worker that has just been made looks like one. With a global setup each mutant has sessions of
/// its own.
async fn stops_at(moment: &str, signal: &str, when: &str) -> World {
    let stop = format!(
        "import {{ closeSync, openSync }} from 'node:fs';\n\
         const isSession = process.argv[1]?.endsWith('{SESSION}');\n\
         const count = () => {{\n\
           for (let number = 1; ; number += 1) {{\n\
             try {{\n\
               closeSync(openSync(`OUTSIDE/start-${{number}}`, 'wx'));\n\
               return number;\n\
             }} catch (error) {{ if (error.code !== 'EEXIST') throw error; }}\n\
           }}\n\
         }};\n\
         const number = isSession ? count() : 0;\n\
         globalThis.stopAt = async (moment) => {{\n\
           if (!isSession || moment !== '{moment}' || !({when})) return;\n\
           process.kill(process.pid, '{signal}');\n\
           await new Promise((ok) => setTimeout(ok, 60000));\n\
         }};\n\
         await globalThis.stopAt('node');\n"
    );
    let files = [
        ("tests/price.test.ts", TESTS),
        (
            "package.json",
            r#"{"type": "module", "scripts": {"test": "node --import ./stop.mjs node_modules/vitest/vitest.mjs run"}}"#,
        ),
        ("stop.mjs", &stop),
        (
            "setup.mjs",
            "export default () => globalThis.stopAt('setup');\n",
        ),
        (
            "vitest.config.mjs",
            "await globalThis.stopAt('config');\n\
             export default { test: { globalSetup: ['./setup.mjs'] } };\n",
        ),
    ];
    World::new(5, &files).await.only(&TWO)
}

/// A project whose config loads the source, and ends Node or keeps it with `end` in the sessions of
/// the one mutant whose `number` from 1 `when` is about. With `too` also in the first session without
/// it after that.
async fn lost_in_the_config(major: u32, end: &str, when: &str, too: bool) -> World {
    let config = format!(
        "import {{ existsSync, writeFileSync }} from 'node:fs';\n\
         import {{ discount }} from './src/price';\n\
         if (discount(100) !== 100) {{\n\
           let number = 1;\n\
           while (existsSync(`OUTSIDE/start-${{number}}`)) number += 1;\n\
           writeFileSync(`OUTSIDE/start-${{number}}`, '');\n\
           if ({when}) {end};\n\
         }} else if (existsSync('OUTSIDE/start-1') && !existsSync('OUTSIDE/without')) {{\n\
           writeFileSync('OUTSIDE/without', '');\n\
           if ({too}) process.reallyExit(3);\n\
         }}\n\
         export default {{}};\n"
    );
    let files = [
        ("tests/price.test.ts", TESTS),
        ("vitest.config.ts", config.as_str()),
    ];
    World::new(major, &files).await.only(&TWO[..1])
}

#[tokio::test]
async fn a_mutant_is_caught_by_the_end_of_its_session_only_when_it_ends_again() {
    let (from, to) = TWO[0];
    for major in VERSIONS {
        for (end, caught) in [
            ("process.reallyExit(3)", 'K'),
            ("process.kill(process.pid, 'SIGSEGV')", 'K'),
            ("for (;;);", 'T'),
        ] {
            if caught == 'T' && major != 5 {
                // Each of these takes until its limit.
                continue;
            }
            for (when, expected, count) in [("number === 1", 'S', 2), ("true", caught, 2)] {
                let what = format!("vitest {major}: {end} when {when}");
                let mut world = lost_in_the_config(major, end, when, false).await;
                let results = world.audit().await.unwrap();
                let outcome = world.outcome(&results, from, to);
                assert_eq!(letter(outcome), expected, "{what}: {outcome:?}");
                assert_eq!(starts(&world), count, "{what}");
            }
        }
    }
}

#[tokio::test]
async fn a_session_that_ends_without_the_mutant_too_is_not_a_kill() {
    let (from, to) = TWO[0];
    for end in [
        "process.reallyExit(3)",
        "process.kill(process.pid, 'SIGKILL')",
    ] {
        let mut world = lost_in_the_config(5, end, "number === 1", true).await;
        let results = world.audit().await.unwrap();
        let outcome = world.outcome(&results, from, to);
        assert!(!"KT".contains(letter(outcome)), "{end}: {outcome:?}");
    }
}

/// How many sessions of `stops_at` or `lost_in_the_config` have started.
fn starts(world: &World) -> usize {
    (1..)
        .take_while(|number| world.base().join(format!("start-{number}")).exists())
        .count()
}

/// Before Node has loaded anything, while the config loads, and in the global setup.
const MOMENTS: [&str; 3] = ["node", "config", "setup"];
const SIGNALS: [(&str, &str); 2] = [("SIGKILL", "9 (SIGKILL)"), ("SIGTERM", "15 (SIGTERM)")];

#[tokio::test]
async fn a_session_that_is_killed_while_it_starts_starts_again() {
    for moment in MOMENTS {
        for (signal, name) in SIGNALS {
            for when in ["number === 1", "number % 2 === 0"] {
                let what = format!("{signal} at {moment}, {when}");
                let mut world = stops_at(moment, signal, when).await;
                let results = world.audit().await.unwrap();
                for ((from, to), expected) in TWO.into_iter().zip(['S', 'K']) {
                    let outcome = world.outcome(&results, from, to);
                    assert_eq!(letter(outcome), expected, "{what}: {outcome:?}");
                }
                let notes = world.notes.join("\n");
                assert!(
                    notes.contains(&format!("stopped by signal {name}")),
                    "{what}: {notes}"
                );
                assert!(starts(&world) > 2, "{what}");
            }
        }
    }
}

#[tokio::test]
async fn a_session_that_is_stopped_at_every_start_is_given_up() {
    for moment in MOMENTS {
        for (signal, name) in SIGNALS {
            let what = format!("{signal} at {moment}");
            let mut world = stops_at(moment, signal, "true").await;
            let Err(failure) = world.audit().await else {
                panic!("{what}: no session starts");
            };
            let text = failure.to_string();
            assert!(text.contains(&format!("signal: {name}")), "{what}: {text}");
            assert!(text.contains("short of memory"), "{what}: {text}");
            // Two tries with the switches, and two without them.
            assert_eq!(starts(&world), 4, "{what}");

            // A project at a time, and the next one waits for this.
            drop(world);

            // The same when only the first run gets its session.
            let mut world = stops_at(moment, signal, "number > 1").await;
            let results = world.audit().await.unwrap();
            for (from, to) in TWO {
                let outcome = world.outcome(&results, from, to);
                assert_eq!(letter(outcome), '?', "{what}: {outcome:?}");
                assert!(reason(outcome).contains(name), "{what}: {outcome:?}");
            }
            assert!(starts(&world) <= 1 + 2 * 8, "{what}: {}", starts(&world));
        }
    }
}

#[tokio::test]
async fn a_check_that_is_stopped_from_outside_is_done_again() {
    let world = World::new(5, &[("tests/price.test.ts", TESTS)]).await;
    let mut world = world.only(&TWO);
    // Those of the first run without a mutant, and of its second try.
    let guard = stop_workers_that_start(&world, libc::SIGKILL, |number| (2..=3).contains(&number));
    let results = world.audit().await.unwrap();
    fs::write(world.base().join("over"), "").unwrap();
    guard.await.unwrap();
    let of = |(from, to)| letter(world.outcome(&results, from, to));
    assert_eq!(TWO.map(of), ['S', 'K']);
}

/// Runs the program with or without `CI`, and gives its report.
fn report(world: &World, ci: bool) -> Value {
    let base = world.base();
    let (code, out, err) = chaos_with(world, &["audit", "src/price.ts", "--json"], |command| {
        for name in ["CI", "GITHUB_ACTIONS", "GITLAB_CI", "UPDATE_SNAPSHOT"] {
            command.env_remove(name);
        }
        if ci {
            command.env("CI", "true");
        }
    });
    assert_eq!(code, 0, "{err} in {}", base.display());
    serde_json::from_str(&out).unwrap()
}

#[tokio::test]
async fn a_snapshot_that_is_not_stored_is_written_as_vitest_does() {
    let source = "export function view(n: number) { return n + 1; }\n";
    let named = "export function label(n: number) { return n > 2 ? \"many\" : \"few\"; }\n";
    let from = "import { expect, test } from 'vitest';\n";
    let strong = format!(
        "{from}import {{ view }} from '../src/price';\n\
         test('strong', () => {{ const v = view(3); expect(v).toBe(4);\n\
           expect({{ v }}).toMatchSnapshot(); }});\n\
         test('weak', () => {{ view(3); }});\n"
    );
    // Whatever one mutant stores is new again for the next one.
    let only = format!(
        "{from}import {{ view }} from '../src/price';\n\
         test('a', () => {{ expect(view(3)).toMatchSnapshot(); }});\n\
         test('b', () => {{ expect(view(4)).toMatchInlineSnapshot(); }});\n"
    );
    let name = format!(
        "{from}import {{ label }} from '../src/price';\n\
         test(`l ${{label(3)}}`, () => {{ expect(1).toMatchSnapshot(); }});\n"
    );
    let config = "export default { test: { globalSetup: './setup.mjs' } };\n";
    let plain = "export default {};\n";
    for major in VERSIONS {
        for (source, tests, config, killed) in [
            (source, &strong, plain, true),
            (source, &only, plain, false),
            (source, &only, config, false),
            (named, &name, plain, false),
        ] {
            let files = [
                ("src/price.ts", source),
                ("tests/price.test.ts", tests.as_str()),
                ("vitest.config.mjs", config),
                ("setup.mjs", "export default () => {};\n"),
            ];
            let world = World::new(major, &files).await;
            let json = report(&world, false);
            let count = |key: &str| json[key].as_u64().unwrap();
            let expected = if killed {
                count("killed")
            } else {
                count("survived")
            };
            assert!(expected > 1, "vitest {major}: {json}");
            assert_eq!(expected, count("mutants"), "vitest {major}: {json}");
            assert!(!world.repo.join("tests/__snapshots__").exists());
        }
        // There it fails without a mutant too.
        let files = [("src/price.ts", source), ("tests/price.test.ts", &*strong)];
        let world = World::new(major, &files).await;
        let json = report(&world, true);
        assert_eq!(json["killed"], 0, "vitest {major}: {json}");
        assert!(json["notes"].to_string().contains("strong"), "{json}");
    }
}

#[tokio::test]
async fn the_temporary_folder_is_empty_for_each_mutant() {
    let source = "\
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
const file = () => path.join(os.tmpdir(), 'cache.json');
export function cached(a: number, b: number) {
  if (fs.existsSync(file())) return Number(fs.readFileSync(file(), 'utf8'));
  fs.writeFileSync(file(), String(a * b));
  return a * b;
}
export const none = (a: number) => a > 1;
";
    let tests = "import { expect, test } from 'vitest'; import { cached, none } from '../src/price';\n\
                 test('a', () => { expect(cached(3, 4)).toBe(12); none(3); });\n\
                 test('b', () => { expect(cached(3, 4)).toBe(12); });\n";
    for major in VERSIONS {
        let files = [("src/price.ts", source), ("tests/price.test.ts", tests)];
        let world = World::new(major, &files).await;
        let mut world = world.only(&[("a > 1", "a >= 1"), ("fs.existsSync(file())", "true")]);
        let results = world.audit().await.unwrap();
        let of = |from, to| letter(world.outcome(&results, from, to));
        assert_eq!(of("a > 1", "a >= 1"), 'S', "vitest {major}");
        assert_eq!(of("fs.existsSync(file())", "true"), 'K', "vitest {major}");
    }
}

#[tokio::test]
async fn what_a_global_setup_has_in_the_temporary_folder_stays() {
    let setup = "import fs from 'node:fs'; import os from 'node:os';\n\
                 export default () => { fs.mkdirSync(os.tmpdir() + '/db', { recursive: true });\n\
                   fs.writeFileSync(os.tmpdir() + '/db/row', '3'); };\n";
    let test = |name: &str| {
        format!(
            "import fs from 'node:fs'; import os from 'node:os';\n\
             import {{ expect, test }} from 'vitest'; import {{ total }} from '../src/price';\n\
             test('{name}', () => {{\n\
               expect(String(total(1, 2))).toBe(fs.readFileSync(os.tmpdir() + '/db/row', 'utf8'));\n\
             }});\n"
        )
    };
    let files = [
        (
            "vitest.config.mjs",
            "export default { test: { globalSetup: './setup.mjs' } };\n",
        ),
        ("setup.mjs", setup),
        ("tests/a.test.ts", &test("a")),
        ("tests/b.test.ts", &test("b")),
        ("tests/c.test.ts", &test("c")),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let mut world = world.only(&[("a + b", "a - b")]);
        let results = world.audit().await.unwrap();
        assert_eq!(letter(world.outcome(&results, "a + b", "a - b")), 'K');
        assert!(results.unreliable_tests.is_empty(), "{:?}", world.notes);
    }
}

fn letters(results: &Results) -> String {
    results.outcomes.values().map(letter).collect()
}

/// What code of the project can see of the processes in which it runs, noted from everywhere that
/// it can run: the config, a global setup, an environment, a setup file, a test, and a program
/// that a test starts. The name of the function is in two parts, or Chaos would leave the cache off.
fn onlookers() -> Vec<(&'static str, String)> {
    let look = "import fs from 'node:fs';\n\
                export const look = (from) => fs.appendFileSync('OUTSIDE/seen', JSON.stringify({ from,\n\
                  variables: Object.keys(process.env).filter((name) => /COMPILE/.test(name)),\n\
                  flags: process.execArgv.join(' '), options: process.env.NODE_OPTIONS ?? '',\n\
                  main: (process.argv[1] ?? '').split('/').slice(from === 'program' ? -1 : -2).join('/') }) + '\\n');\n";
    let environment = "import { look } from './look.mjs';\n\
                       export default { name: 'own', viteEnvironment: 'ssr', transformMode: 'ssr',\n\
                         setup() { look('environment'); return { teardown() {} }; } };\n";
    let test = "import { execFileSync } from 'node:child_process'; import fs from 'node:fs';\n\
                import module from 'node:module'; import { expect, test } from 'vitest';\n\
                import { discount, total } from '../src/price'; import { look } from '../look.mjs';\n\
                const kept = module['getCompile' + 'CacheDir']?.();\n\
                const count = kept ? fs.readdirSync(kept).length : 0;\n\
                fs.appendFileSync('OUTSIDE/kept', `${kept} ${count}\\n`);\n\
                look('test');\n\
                test('all', () => {\n\
                  expect(total(1, 2)).toBe(3); expect(discount(200)).toBe(190);\n\
                  execFileSync(process.execPath, ['program.mjs']);\n\
                });\n";
    vec![
        ("look.mjs", look.to_string()),
        (
            "vitest.config.mjs",
            "import { look } from './look.mjs'; look('config');\n\
             export default { test: { globalSetup: './global.mjs', setupFiles: './setup.mjs',\n\
               environment: './environment.mjs' } };\n"
                .to_string(),
        ),
        (
            "global.mjs",
            "import { look } from './look.mjs'; look('global setup'); export default () => {};\n"
                .to_string(),
        ),
        ("environment.mjs", environment.to_string()),
        (
            "setup.mjs",
            "import { look } from './look.mjs'; look('setup');\n".to_string(),
        ),
        (
            "program.mjs",
            "import { look } from './look.mjs'; look('program');\n".to_string(),
        ),
        ("tests/price.test.ts", test.to_string()),
    ]
}

/// What `onlookers` have seen, each thing once.
fn seen(world: &World) -> BTreeSet<String> {
    let text = fs::read_to_string(world.base().join("seen")).unwrap();
    text.lines().map(str::to_string).collect()
}

/// Runs the tests of the project as a person does.
fn plain_vitest(world: &World) {
    let done = std::process::Command::new("node")
        .args(["node_modules/vitest/vitest.mjs", "run"])
        .current_dir(&world.repo)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

#[tokio::test]
async fn no_code_of_the_project_sees_that_node_keeps_what_it_compiles() {
    for major in VERSIONS {
        let files = onlookers();
        let files: Vec<(&str, &str)> = files.iter().map(|(name, text)| (*name, &**text)).collect();
        let world = World::new(major, &files).await;
        plain_vitest(&world);
        let plain = seen(&world);
        assert_eq!(plain.len(), 6, "{plain:#?}");
        fs::remove_file(world.base().join("seen")).unwrap();
        fs::remove_file(world.base().join("kept")).unwrap();
        let mut world = world.only(&[("a + b", "a - b"), ("amount - 10", "amount + 10")]);
        let results = world.audit().await.unwrap();
        assert_eq!(letters(&results), "KK", "vitest {major}: {results:?}");
        assert_eq!(seen(&world), plain, "vitest {major}");
        let kept = fs::read_to_string(world.base().join("kept")).unwrap();
        let in_cache = format!("{}/.cache/chaos/sandboxes/", world.base().display());
        for line in kept.lines() {
            assert!(line.starts_with(&in_cache), "vitest {major}: {line}");
            assert!(!line.contains("/repo/"), "vitest {major}: {line}");
        }
        assert!(
            !kept.lines().last().unwrap().ends_with(" 0"),
            "vitest {major}: {kept}"
        );
    }
}

/// Someone who has set this up already keeps what they have.
#[tokio::test]
async fn a_folder_of_the_user_for_what_node_compiles_stays_in_use() {
    let test = "import fs from 'node:fs'; import module from 'node:module';\n\
                import { expect, test } from 'vitest'; import { total } from '../src/price';\n\
                const kept = module['getCompile' + 'CacheDir']?.();\n\
                const files = () => fs.readdirSync(kept, { recursive: true }).length;\n\
                const before = kept ? files() : 0;\n\
                fs.appendFileSync('OUTSIDE/kept', kept + '\\n');\n\
                test('t', () => { expect(total(1, 2)).toBe(3);\n\
                  if (kept) fs.appendFileSync('OUTSIDE/written', files() - before + '\\n'); });\n";
    let world = World::new(5, &[("tests/price.test.ts", test)]).await;
    for (name, value) in [
        ("NODE_COMPILE_CACHE", world.base().join("own")),
        ("NODE_DISABLE_COMPILE_CACHE", "1".into()),
    ] {
        let args = ["audit", "src/price.ts", "--lines", "2"];
        let (code, _, err) = chaos_with(&world, &args, |command| {
            command.env(name, &value);
        });
        assert_eq!(code, 0, "{err}");
        let kept = fs::read_to_string(world.base().join("kept")).unwrap();
        assert!(!kept.contains("sandboxes"), "{name}: {kept}");
        // Node writes there when a process ends, and Chaos does not make it do so earlier.
        let written = fs::read_to_string(world.base().join("written")).unwrap_or_default();
        assert!(written.lines().all(|line| line == "0"), "{name}: {written}");
        fs::remove_file(world.base().join("kept")).unwrap();
    }
}

/// Code that turns this on itself finds it off, as it does without Chaos.
#[tokio::test]
async fn code_that_turns_the_cache_of_node_on_itself_finds_it_off() {
    let fast = "import module from 'node:module';\n\
                export const fast = (at) => module.getCompileCacheDir()\n\
                  ? 'was on' : String(module.enableCompileCache(at).status);\n";
    let manifest = r#"{"name": "fast", "type": "module", "main": "index.js"}"#;
    for (at, from) in [
        ("src/fast.js", "../src/fast.js"),
        ("packages/fast/index.js", "fast"),
    ] {
        for major in VERSIONS {
            let test = format!(
                "import {{ expect, test }} from 'vitest'; import {{ fast }} from '{from}';\n\
                 import {{ discount, total }} from '../src/price';\n\
                 test('all', () => {{ expect(fast('OUTSIDE/own')).toBe('1');\n\
                   expect(total(1, 2)).toBe(3); expect(discount(200)).toBe(190); }});\n"
            );
            let files = [
                ("tests/price.test.ts", &*test),
                (at, fast),
                ("packages/fast/package.json", manifest),
            ];
            let world = World::new(major, &files).await;
            let link = world.repo.join("node_modules/fast");
            std::os::unix::fs::symlink(world.repo.join("packages/fast"), link).unwrap();
            let mut world = world.only(&[("a + b", "a - b"), ("amount - 10", "amount + 10")]);
            let results = world.audit().await.unwrap();
            assert_eq!(letters(&results), "KK", "vitest {major}, {at}: {results:?}");
        }
    }
}

#[tokio::test]
async fn a_kill_counts_when_all_tests_fail_at_the_same_moment() {
    let source = "\
import fs from 'node:fs';
export function save(n: number) { if (n > 2) fs.writeFileSync('state.json', String(n)); return n; }
export function load() { return fs.existsSync('state.json') ? 8 : 0; }
";
    let tests = "import { expect, test } from 'vitest'; import { load, save } from '../src/price';\n\
                 test('one', () => { expect(load()).toBe(0); });\n\
                 test('two', () => { save(2); expect(load()).toBeLessThan(5); });\n\
                 test('three', () => { save(1); expect(load()).toBe(0); });\n";
    for major in VERSIONS {
        let files = [
            (
                "vitest.config.mjs",
                "export default { test: { sequence: { concurrent: true } } };\n",
            ),
            ("src/price.ts", source),
            ("tests/price.test.ts", tests),
        ];
        let mut world = World::new(major, &files).await;
        world.only = vec![("fs.existsSync('state.json')".into(), "true".into())];
        let results = world.audit().await.unwrap();
        let outcome = results.outcomes.values().next().unwrap();
        assert_eq!(letter(outcome), 'K', "vitest {major}: {outcome:?}");
    }
}

#[tokio::test]
async fn a_test_may_take_a_few_seconds_longer_with_a_mutant() {
    let source = "export const pause = (n: number) =>\n  \
                  new Promise((ok) => setTimeout(ok, n > 5 ? 10 : 3500));\n";
    let tests = "import { expect, test } from 'vitest'; import { pause } from '../src/price';\n\
                 test('p', async () => { expect(await pause(6)).toBe(undefined); });\n";
    let files = [("src/price.ts", source), ("tests/price.test.ts", tests)];
    let mut world = World::new(5, &files).await.only(&[("n > 5", "n <= 5")]);
    let results = world.audit().await.unwrap();
    assert_eq!(letter(world.outcome(&results, "n > 5", "n <= 5")), 'S');
}

#[tokio::test]
async fn a_teardown_that_fails_counts_as_vitest_counts_it() {
    let source = "export function down(n: number) { return n - 1; }\n\
                  export function up(n: number) { return n + 1; }\n";
    let setup = |always: &str| {
        format!(
            "import {{ down }} from './src/price';\n\
             export default () => () => {{\n\
               if (down(2) !== 1 || {always}) throw new Error('teardown ' + Date.now()); }};\n"
        )
    };
    let tests = "import { expect, test } from 'vitest'; import { up } from '../src/price';\n\
                 test('u', () => { expect(up(1)).toBeGreaterThan(1); });\n";
    let config = "export default { test: { globalSetup: './setup.ts' } };\n";
    let changes = [("n - 1", "n + 1"), ("n + 1", "n - 1")];
    for (major, always, expected) in [
        (4, "false", ['S', 'K']),
        (5, "false", ['K', 'K']),
        // It fails without any change, so it says nothing.
        (5, "true", ['S', 'K']),
    ] {
        let files = [
            ("src/price.ts", source),
            ("vitest.config.mjs", config),
            ("setup.ts", &setup(always)),
            ("tests/price.test.ts", tests),
        ];
        let mut world = World::new(major, &files).await.only(&changes);
        let results = world.audit().await.unwrap();
        for ((from, to), letter_) in changes.into_iter().zip(expected) {
            let outcome = world.outcome(&results, from, to);
            let found = letter(outcome);
            let found = if found == 'N' { 'S' } else { found };
            assert_eq!(
                found, letter_,
                "vitest {major}, {always}, {from}: {outcome:?}"
            );
        }
    }
}

/// vitest can hang for a reason that has nothing to do with the mutant.
#[tokio::test]
async fn a_hang_before_the_mutant_was_reached_is_tried_again() {
    let source = "export function net(a: number) { return a - 1; }\n";
    let test = r#"
import { expect, test } from "vitest";
import fs from "node:fs";
import { net } from "../src/price";
test("first", async () => {
  const active = fs.readFileSync(process.env.CHAOS_MUTANT!, "utf8").split("\n")[0];
  if (active === "0" || fs.existsSync("BASE/hung")) return;
  fs.writeFileSync("BASE/hung", "");
  await new Promise(() => {});
}, 60000);
test("second", () => { expect(typeof net(1)).toBe("number"); });
"#;
    for major in VERSIONS {
        let outside = tempfile::tempdir().unwrap();
        let test = test.replace("BASE", outside.path().to_str().unwrap());
        let files = [("src/price.ts", source), ("tests/price.test.ts", &*test)];
        let world = World::new(major, &files).await;
        let mut world = world.only(&[("a - 1", "a + 1")]);
        let results = world.audit().await.unwrap();
        assert!(outside.path().join("hung").exists());
        let outcome = world.outcome(&results, "a - 1", "a + 1");
        assert_eq!(letter(outcome), 'S', "vitest {major}: {outcome:?}");
    }
}

/// Two vitest projects have the same files, and the first run has to start again after a signal. The first project has no name and notices nothing.
#[tokio::test]
async fn every_file_of_every_project_runs_once() {
    const FOLDERS: usize = 12;
    let config = r#"
const one = (name, where) =>
  ({ test: { name, env: { WHERE: where }, include: ["tests/**/*.test.ts"] } });
export default { test: { projects: [one(undefined, "a"), one("b", "b")] } };
"#;
    for major in VERSIONS {
        let outside = tempfile::tempdir().unwrap();
        let base = outside.path().to_str().unwrap();
        let mut source = String::new();
        let mut files = vec![("vitest.config.ts".to_string(), config.to_string())];
        for n in 0..FOLDERS {
            source += &format!("export const yes{n} = () => true;\n");
            let test = format!(
                r#"
import {{ expect, test }} from "vitest";
import fs from "node:fs";
import {{ yes{n} }} from "../../../src/price";
test("yes", () => {{
  const {{ WHERE }} = process.env;
  if ({n} === 7 && WHERE === "b" && !fs.existsSync("{base}/killed")) {{
    fs.writeFileSync("{base}/killed", "");
    process.kill(process.pid, "SIGKILL");
  }}
  expect(WHERE === "a" || yes{n}()).toBe(true);
}});
"#
            );
            files.push((format!("tests/{n}/unit/yes.test.ts"), test));
        }
        files.push(("src/price.ts".to_string(), source));
        let files: Vec<_> = (files.iter())
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let mut world = World::new(major, &files).await;
        for what in ["with a signal", "without"] {
            let is_first = !outside.path().join("killed").exists();
            assert_eq!(is_first, what == "with a signal");
            let results = world.audit().await.unwrap();
            let what = format!("vitest {major}, {what}");
            assert_eq!(results.tests_used, 2 * FOLDERS, "{what}");
            for outcome in results.outcomes.values() {
                assert_eq!(letter(outcome), 'K', "{what}: {outcome:?}");
            }
        }
    }
}

/// A package whose own tests notice nothing, and another one whose tests do. Which run depends on
/// the config above them: what it is and what the settings say.
#[tokio::test]
async fn a_config_above_that_lists_the_package_brings_the_tests_of_its_other_projects() {
    let config = |projects: &str| format!("export default {{ test: {{ {projects} }} }};\n");
    let inline = r#"projects: [
  { test: { name: "core", include: ["packages/core/**/*.test.ts"] } },
  { test: { name: "app", include: ["packages/app/**/*.test.ts"] } }]"#;
    let top = "vitest.config.ts";
    let own = "Only the tests of the package packages/core ran, with the config \
               packages/core/vitest.config.ts";
    let above = "ran with the vitest config vitest.config.ts, because packages/core";
    let settings = "runner_config = \"vitest.config.ts\"\n";
    let folders = config("projects: [\"packages/*\"]");
    let cases = [
        ("folders", vec![(top, folders.clone())], true, above),
        (
            "config files",
            vec![(top, config("projects: [\"packages/*/vitest.config.ts\"]"))],
            true,
            above,
        ),
        ("in the config", vec![(top, config(inline))], true, above),
        (
            "itself",
            vec![(top, config("projects: [\".\", \"packages/app\"]"))],
            true,
            above,
        ),
        (
            "others only",
            vec![(top, config("projects: [\"packages/app\"]"))],
            false,
            own,
        ),
        (
            "others only, in the config",
            vec![(
                top,
                config(
                    &inline
                        .replace("core/**", "none/**")
                        .replace("] } },\n", "], passWithNoTests: true } },\n"),
                ),
            )],
            false,
            own,
        ),
        ("no projects", vec![(top, config(""))], false, own),
        (
            "a file that vitest reads no more",
            vec![(
                "vitest.workspace.ts",
                "export default [\"packages/*\"];\n".into(),
            )],
            false,
            own,
        ),
        (
            "broken",
            vec![(top, "throw new Error(\"no such setting\");\n".into())],
            false,
            "vitest.config.ts is not used",
        ),
        (
            "settings",
            vec![
                (top, folders),
                ("packages/core/chaos.toml", settings.into()),
            ],
            false,
            own,
        ),
    ];
    let weak = "import { test } from 'vitest'; import { net } from '../src/price'; \
                test('weak', () => { net(1); });";
    let strong = "import { expect, test } from 'vitest'; import { net } from '../../core/src/price'; \
                  test('strong', () => { expect(net(5)).toBe(4); });";
    let source = "export const net = (a: number) => a - 1;\n";
    for major in VERSIONS {
        for (name, extra, finds, note) in &cases {
            let mut files = vec![
                (
                    "package.json",
                    r#"{"type": "module", "workspaces": ["packages/*"]}"#,
                ),
                (
                    "packages/core/package.json",
                    r#"{"name": "core", "type": "module"}"#,
                ),
                ("packages/core/vitest.config.ts", "export default {};\n"),
                ("packages/core/src/price.ts", source),
                ("packages/core/tests/price.test.ts", weak),
                (
                    "packages/app/package.json",
                    r#"{"name": "app", "type": "module"}"#,
                ),
                ("packages/app/vitest.config.ts", "export default {};\n"),
                ("packages/app/tests/app.test.ts", strong),
            ];
            files.extend(extra.iter().map(|(file, text)| (*file, text.as_str())));
            let world = World::new(major, &files).await;
            let (code, out, err) =
                chaos(&world, &["audit", "packages/core/src/price.ts", "--json"]);
            let what = format!("vitest {major}, {name}: {err} {out}");
            assert_eq!(code, 0, "{what}");
            let json: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(json["killed"].as_u64().unwrap() > 0, *finds, "{what}");
            assert_eq!(json["not_reached"], 0, "{what}");
            let notes = json["notes"].to_string();
            assert!(notes.contains(note), "{what}");
            assert_eq!(notes.contains("Only the tests"), !finds, "{what}");
        }
    }
}

#[tokio::test]
async fn a_test_that_uses_the_file_in_a_program_loads_it_for_every_line() {
    let source = "export const total = (a, b) => a + b;\nexport const unused = (a) => a - 1;\n\
                  if (process.argv[2] === 'run') console.log(total(1, 2));\n";
    let tests = "import { expect, test } from 'vitest';\nimport { execFileSync } from 'node:child_process';\n\
                 test('program', () => {\n  \
                 const out = execFileSync(process.execPath, ['src/price.mjs', 'run'], { encoding: 'utf8' });\n  \
                 expect(out).toBe('3\\n');\n});\n";
    let files = [("src/price.mjs", source), ("tests/price.test.ts", tests)];
    let world = World::new(4, &files).await;
    for lines in [&[][..], &["--lines", "1"], &["--lines", "2"]] {
        let args = [&["audit", "src/price.mjs", "--json"], lines].concat();
        let (code, out, err) = chaos(&world, &args);
        assert_eq!(code, 0, "{err}");
        let json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["no_test_loads_file"], false, "{lines:?}: {json}");
        assert!(json["mutants"].as_u64().unwrap() > 0);
    }
}

/// Under its own config the package also reaches line 2, which has nothing to do with line 1.
#[tokio::test]
async fn a_config_above_is_not_turned_down_for_a_mutant_that_is_not_tested() {
    let weak = "import { test } from 'vitest'; import { net, other } from '../src/price'; \
                test('weak', () => { net(1); if (process.env.FULL) other(1); });";
    let strong = "import { expect, test } from 'vitest'; import { net } from '../../core/src/price'; \
                  test('strong', () => { expect(net(5)).toBe(4); });";
    let files = [
        (
            "package.json",
            r#"{"type": "module", "workspaces": ["packages/*"]}"#,
        ),
        (
            "vitest.config.ts",
            "export default { test: { projects: [{ test: { name: 'all', \
             include: ['packages/*/tests/*.test.ts'] } }] } };\n",
        ),
        (
            "packages/core/package.json",
            r#"{"name": "core", "type": "module"}"#,
        ),
        (
            "packages/core/vitest.config.ts",
            "export default { test: { env: { FULL: '1' } } };\n",
        ),
        (
            "packages/core/src/price.ts",
            "export const net = (a: number) => a - 1;\nexport const other = (a: number) => a - 1;\n",
        ),
        ("packages/core/tests/price.test.ts", weak),
        (
            "packages/app/package.json",
            r#"{"name": "app", "type": "module"}"#,
        ),
        ("packages/app/tests/app.test.ts", strong),
    ];
    let world = World::new(4, &files).await;
    let file = "packages/core/src/price.ts";
    let why = "not reach all of the same code there";
    // The second may not reuse what the first missed: that ran without the tests of the config
    // above, which the second runs.
    for (args, is_turned_down) in [
        (vec!["audit", file, "--json"], true),
        (vec!["audit", file, "--lines", "1", "--json"], false),
    ] {
        let (code, out, err) = chaos_reusing(&world, &args, |_| {});
        assert_eq!(code, 0, "{err}");
        let json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            json["notes"].to_string().contains(why),
            is_turned_down,
            "{json}"
        );
        assert_eq!(json["killed"] == 0, is_turned_down, "{json}");
    }
}

/// The config above runs other tests of the package, or runs them another way, so what its own
/// config finds there would be lost. Where the package counts, only its own test notices the
/// change. Each case has the files, the config that has to be used, and what the report tells.
#[tokio::test]
async fn a_config_above_is_left_alone_when_tests_of_the_package_would_be_lost() {
    let config = |text: &str| format!("export default {{ {text} }};\n");
    let test = |head: &str, body: &str| {
        format!(
            "import {{ expect, test }} from 'vitest'; import fs from 'node:fs'; \
             import {{ net }} from '../src/price';\n{head}\n{body}\n"
        )
    };
    let usual = test("", "test('strong', () => { expect(net(5)).toBe(4); });");
    let glob = |where_: &str| {
        config(&format!(
            "test: {{ projects: [{{ test: {{ name: 'all', include: ['{where_}'] }} }}] }}"
        ))
    };
    let (top, middle, own) = (
        "vitest.config.ts",
        "packages/vitest.config.ts",
        "packages/core/vitest.config.ts",
    );
    let file = "packages/core/tests/price.test.ts";
    let full = || (own, config("test: { env: { FULL: '1' } }"));
    let folders = || (top, config("test: { projects: ['packages/*'] }"));
    let every = || (top, glob("packages/*/{tests,e2e}/*.test.ts"));
    let no_run = "price.test.ts does not run there";
    let fails = "price.test.ts > strong";
    let e2e = "packages/*/e2e/*.test.ts";
    let cases = [
        ("other tests", vec![(top, glob(e2e))], own, no_run),
        (
            "the current folder",
            vec![
                folders(),
                ("packages/core/data.txt", "4".into()),
                (
                    file,
                    test("", "test('strong', () => { expect(net(5)).toBe(+fs.readFileSync('data.txt', 'utf8')); });"),
                ),
            ],
            own,
            fails,
        ),
        (
            "a setup file",
            vec![
                every(),
                (own, config("test: { setupFiles: ['./setup.ts'] }")),
                ("packages/core/setup.ts", "globalThis.READY = 4;\n".into()),
                (
                    file,
                    test("", "test('strong', () => { expect(net(5)).toBe((globalThis as any).READY); });"),
                ),
            ],
            own,
            fails,
        ),
        (
            "a test that is skipped",
            vec![
                every(),
                full(),
                (
                    file,
                    test("", "test.runIf(process.env.FULL)('strong', () => { expect(net(5)).toBe(4); });\ntest('weak', () => { net(1); });"),
                ),
            ],
            own,
            fails,
        ),
        (
            "a test that is not there",
            vec![
                every(),
                full(),
                (
                    file,
                    test("", "if (process.env.FULL) test('strong', () => { expect(net(5)).toBe(4); });\ntest('weak', () => { net(1); });"),
                ),
            ],
            own,
            fails,
        ),
        (
            "other code",
            vec![
                every(),
                full(),
                (
                    "packages/core/src/old.ts",
                    "export const net = (a: number) => a - 1;\n".into(),
                ),
                (
                    file,
                    "import { expect, test } from 'vitest';\n\
                     test('strong', async () => {\n\
                       const { net } = process.env.FULL ? await import('../src/price') : await import('../src/old');\n\
                       expect(net(5)).toBe(4);\n\
                     });\n"
                        .into(),
                ),
            ],
            own,
            "price.test.ts does not reach all of the same code there",
        ),
        (
            "a file that hangs",
            vec![
                folders(),
                ("packages/core/data.txt", "4".into()),
                ("packages/core/chaos.toml", "workers = 2\ntime_limit = 60\n".into()),
                (
                    file,
                    test("while (!fs.existsSync('data.txt'));", "test('strong', () => { expect(net(5)).toBe(4); });"),
                ),
            ],
            own,
            "take too long there",
        ),
        (
            "two lists, and the nearest has other tests",
            vec![(middle, glob("*/e2e/*.test.ts")), folders()],
            top,
            no_run,
        ),
        (
            "two lists that both have other tests",
            vec![(middle, glob("*/e2e/*.test.ts")), (top, glob(e2e))],
            own,
            no_run,
        ),
        (
            "two lists that both have all",
            vec![(middle, glob("*/{tests,e2e}/*.test.ts")), folders()],
            middle,
            "because packages/core is in one of the projects",
        ),
        (
            "a package that does not load by itself",
            vec![
                every(),
                (own, "throw new Error('only from the top');\n".into()),
            ],
            top,
            "because packages/core is in one of the projects",
        ),
        (
            "settings",
            vec![
                (top, glob(e2e)),
                ("packages/core/chaos.toml", "runner_config = \"vitest.config.ts\"\n".into()),
            ],
            own,
            "Only the tests",
        ),
    ];
    let other = test("", "test('other', () => { net(1); });").replace("../src", "../../core/src");
    let package = |name: &str| format!(r#"{{"name": "{name}", "type": "module"}}"#);
    for major in VERSIONS {
        for (name, extra, used, note) in &cases {
            let mut files = vec![
                (
                    "package.json",
                    r#"{"type": "module", "workspaces": ["packages/*"]}"#.to_string(),
                ),
                ("packages/core/package.json", package("core")),
                (own, config("")),
                (
                    "packages/core/src/price.ts",
                    "export const net = (a: number) => a - 1;\n".into(),
                ),
                (file, usual.clone()),
                (
                    "packages/core/e2e/whole.test.ts",
                    "import { test } from 'vitest'; import '../src/price';\ntest('e2e', () => {});\n"
                        .into(),
                ),
                ("packages/app/package.json", package("app")),
                ("packages/app/vitest.config.ts", config("")),
                ("packages/app/tests/app.test.ts", other.clone()),
            ];
            files.extend(extra.iter().cloned());
            let files: Vec<_> = (files.iter())
                .map(|(f, text)| (*f, text.as_str()))
                .collect();
            let world = World::new(major, &files).await;
            let (code, out, err) =
                chaos(&world, &["audit", "packages/core/src/price.ts", "--json"]);
            let what = format!("vitest {major}, {name}: {err} {out}");
            assert_eq!(code, 0, "{what}");
            let json: Value = serde_json::from_str(&out).unwrap();
            let notes = json["notes"].to_string();
            assert!(notes.contains(note), "{what}");
            let by_settings = *name == "settings";
            if by_settings {
                // That is what was asked for, so nothing looks at the other tests.
                assert!(!notes.contains("is not used"), "{what}");
                continue;
            }
            assert!(json["killed"].as_u64().unwrap() > 0, "{what}");
            assert_eq!(json["survived"], 0, "{what}");
            assert_eq!(json["not_reached"], 0, "{what}");
            let says = if *used == own {
                format!(
                    "Only the tests of the package packages/core ran, with the config {own}. Those of other packages in the workspace did not"
                )
            } else {
                format!("The tests ran with the vitest config {used}, because")
            };
            assert!(notes.contains(&says), "{what}");
        }
    }
}

/// What fails with the package's own config too is used under neither, so the config above loses
/// nothing by it. What passes there still has to pass above. The other package notices the change.
#[tokio::test]
async fn a_test_that_fails_under_both_configs_does_not_keep_the_config_above_away() {
    let own = "packages/core/vitest.config.ts";
    let test = |body: &str| {
        format!(
            "import {{ expect, test }} from 'vitest'; import {{ net }} from '../src/price';\n{body}\n"
        )
    };
    let weak = "test('weak', () => { net(1); });";
    let red = "test('red', () => { expect(net(1)).toBe(7); });";
    let needs_own = "test('strong', () => { expect(process.env.FULL).toBe('1'); net(1); });";
    let load = "net(1); throw new Error('no good');";
    let file = "packages/core/tests/price.test.ts";
    let other = "packages/core/tests/whole.test.ts";
    let cases = [
        (
            "one test",
            vec![(file, format!("{weak}\n{red}"))],
            true,
            "price.test.ts > red",
        ),
        (
            "a whole file",
            vec![(file, weak.to_string()), (other, load.to_string())],
            true,
            "whole.test.ts",
        ),
        (
            "one test, and another that only passes with the own config",
            vec![(file, format!("{red}\n{needs_own}"))],
            false,
            "this fails there: [core] packages/core/tests/price.test.ts > strong. Set",
        ),
    ];
    let config = "export default { test: { projects: [\n\
        { test: { name: 'core', include: ['packages/core/**/*.test.ts'] } },\n\
        { test: { name: 'app', include: ['packages/app/**/*.test.ts'] } }] } };\n";
    let strong = "import { expect, test } from 'vitest'; import { net } from '../../core/src/price'; \
                  test('app', () => { expect(net(5)).toBe(4); });";
    for major in VERSIONS {
        for (name, tests, is_above, note) in &cases {
            let tests: Vec<_> = tests.iter().map(|(f, body)| (*f, test(body))).collect();
            let mut files = vec![
                (
                    "package.json",
                    r#"{"type": "module", "workspaces": ["packages/*"]}"#,
                ),
                ("vitest.config.ts", config),
                (
                    "packages/core/package.json",
                    r#"{"name": "core", "type": "module"}"#,
                ),
                (own, "export default { test: { env: { FULL: '1' } } };\n"),
                (
                    "packages/core/src/price.ts",
                    "export const net = (a: number) => a - 1;\n",
                ),
                (
                    "packages/app/package.json",
                    r#"{"name": "app", "type": "module"}"#,
                ),
                ("packages/app/tests/app.test.ts", strong),
            ];
            files.extend(tests.iter().map(|(f, text)| (*f, text.as_str())));
            let world = World::new(major, &files).await;
            let (code, out, err) =
                chaos(&world, &["audit", "packages/core/src/price.ts", "--json"]);
            let what = format!("vitest {major}, {name}: {err} {out}");
            assert_eq!(code, 0, "{what}");
            let json: Value = serde_json::from_str(&out).unwrap();
            let notes = json["notes"].to_string();
            let says = "The tests ran with the vitest config vitest.config.ts, because";
            assert_eq!(notes.contains(says), *is_above, "{what}");
            assert!(notes.contains(note), "{what}");
            assert!(json["failing_tests"].is_array(), "{what}");
            assert_eq!(json["killed"].as_u64().unwrap() > 0, *is_above, "{what}");
        }
    }
}

#[tokio::test]
async fn without_the_test_files_of_the_project_there_is_no_report() {
    let tests = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("adds", () => { expect(total(1, 2)).toBe(3); });
"#;
    for major in VERSIONS {
        let config = "export default { test: { include: ['**/*.spec.ts'], exclude: ['old/**'] } };";
        let files = [("tests/a.test.ts", tests), ("vitest.config.mjs", config)];
        let world = World::new(major, &files).await;
        let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
        assert!(code != 0 && out.is_empty(), "{out}");
        for part in [
            "vitest finds no test file",
            "include **/*.spec.ts",
            "exclude old/**",
        ] {
            assert!(error.contains(part), "{error}");
        }
        drop(world);

        let built = tests.replace("../src", "../../src");
        let files = [
            ("tests/a.test.ts", tests),
            ("target/CACHEDIR.TAG", ""),
            ("target/tests/b.test.ts", &built),
            ("target/tests/notes.txt", ""),
        ];
        let world = World::new(major, &files).await;
        let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
        assert!(code != 0 && out.is_empty(), "{out}");
        assert!(
            error.contains("not copy: target/tests/b.test.ts. "),
            "{error}"
        );
    }
}

#[tokio::test]
async fn patterns_for_vitest_see_the_paths_of_the_project() {
    let tests = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("adds", () => { expect(total(1, 2)).toBe(3); });
"#;
    let config = r#"export default {
  plugins: [{ name: "own", transform: { filter: { id: /\/p\// }, handler() { throw new Error("not for this file"); } } }],
  test: { server: { deps: { external: [/\/\.cache\//, /\/sandboxes\//] } } },
};"#;
    for major in VERSIONS {
        let files = [("tests/a.test.ts", tests), ("vitest.config.mjs", config)];
        let world = World::new(major, &files).await;
        let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
        assert_eq!(code, 0, "{error}");
        let json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["test_files_used"], 1, "{json}");
    }
}

#[tokio::test]
async fn vitest_gets_the_variables_and_flags_of_the_script() {
    let tests = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("adds", () => { expect(total(1, 2)).toBe(Number(process.env.LIMIT)); });
test("more", () => { expect(process.env.MORE).toBe("yes"); });
"#;
    let script = r#"{"name": "p", "type": "module",
"scripts": {"test": "export MORE=yes && LIMIT=3 vitest run --coverage"}}"#;
    for major in VERSIONS {
        let files = [("tests/a.test.ts", tests), ("package.json", script)];
        let world = World::new(major, &files).await;
        let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
        assert_eq!(code, 0, "{error}");
        let json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["notes"], serde_json::json!([]));
    }
}

/// With a config above that lists both packages. A package can have no test of its own, and the
/// scripts can set what the tests need. Each case has the files and what comes of the audit.
#[tokio::test]
async fn a_config_above_gets_what_its_own_script_gives_and_needs_no_test_of_the_package() {
    enum Ends {
        Above,
        Own,
        Refused,
    }
    let test = |body: &str| {
        format!(
            "import {{ expect, test }} from 'vitest'; import {{ net }} from '../src/price';\n{body}\n"
        )
    };
    let app = |body: &str| test(body).replace("../src", "../../core/src");
    let scripts = |name: &str, script: &str| {
        let more = match name {
            "top" => r#", "workspaces": ["packages/*"]"#,
            _ => "",
        };
        format!(
            r#"{{"name": "{name}", "type": "module", "scripts": {{"test": "{script}"}}{more}}}"#
        )
    };
    let (top, core) = ("package.json", "packages/core/package.json");
    let own = "packages/core/tests/price.test.ts";
    let others = "packages/app/tests/app.test.ts";
    let strong = "test('strong', () => { expect(net(5)).toBe(4); });";
    let limit = "test('limit', () => { expect(net(5)).toBe(Number(process.env.LIMIT)); });";
    let weak = "test('weak', () => { net(1); });";
    let flags = "dotenv -- node --no-warnings ../../node_modules/vitest/vitest.mjs run";
    let patterns = r#"export default {
  plugins: [{ name: "own", transform: { filter: { id: /\/\.cache\// }, handler() { throw new Error("not for this file"); } } }],
  test: { server: { deps: { external: [/\/\.cache\//] } }, projects: [{ extends: true, test: { root: "packages/core" } }] },
};"#;
    let used = "The tests ran with the vitest config vitest.config.ts, because packages/core";
    let cases = [
        (
            "no test in the package",
            vec![(others, app(strong))],
            Ends::Above,
            used,
        ),
        (
            "no test at all",
            vec![],
            Ends::Refused,
            "vitest finds no test file that can run",
        ),
        (
            "a test that is not copied",
            vec![
                (own, test(weak)),
                (others, app(strong)),
                ("packages/core/target/CACHEDIR.TAG", String::new()),
                ("packages/core/target/tests/b.test.ts", test(strong)),
            ],
            Ends::Refused,
            "not copy: packages/core/target/tests/b.test.ts. ",
        ),
        (
            "tests that the config above does not find",
            vec![
                (
                    "vitest.config.ts",
                    "export default { test: { projects: ['packages/app', { test: { name: 'core', root: 'packages/core', include: ['**/*.spec.ts'] } }] } };\n".into(),
                ),
                (own, test(strong)),
                (others, app(weak)),
            ],
            Ends::Own,
            "packages/core/tests/price.test.ts",
        ),
        (
            "the same variable in both scripts",
            vec![
                (core, scripts("core", "LIMIT=4 vitest run")),
                (top, scripts("top", "cross-env LIMIT=4 vitest run")),
                (own, test(limit)),
            ],
            Ends::Above,
            used,
        ),
        (
            "a variable that only the package sets",
            vec![
                (core, scripts("core", "LIMIT=4 vitest run")),
                (top, scripts("top", "vitest run")),
                (own, test(limit)),
            ],
            Ends::Own,
            "price.test.ts > limit",
        ),
        (
            "what the tests of the package do not need",
            vec![
                (core, scripts("core", flags)),
                (top, scripts("top", "turbo run test")),
                (own, test(strong)),
            ],
            Ends::Above,
            used,
        ),
        (
            "a variable that only the top sets",
            vec![
                (top, scripts("top", "export LIMIT=4 && vitest run")),
                (own, test(weak)),
                (others, app(limit)),
            ],
            Ends::Above,
            used,
        ),
        (
            "a program at the top that sets more",
            vec![
                (top, scripts("top", "dotenv -- vitest run")),
                (own, test(strong)),
            ],
            Ends::Above,
            "uses `dotenv`, which Chaos does not follow",
        ),
        (
            "patterns that fit the place of the copy",
            vec![("vitest.config.ts", patterns.into()), (own, test(strong))],
            Ends::Above,
            used,
        ),
    ];
    for major in VERSIONS {
        for (name, extra, ends, note) in &cases {
            let mut files = vec![
                (top, scripts("top", "vitest run")),
                (core, scripts("core", "vitest run")),
                ("packages/app/package.json", scripts("app", "vitest run")),
                (
                    "vitest.config.ts",
                    "export default { test: { projects: ['packages/*'] } };\n".into(),
                ),
                (
                    "packages/core/vitest.config.ts",
                    "export default {};\n".into(),
                ),
                (
                    "packages/app/vitest.config.ts",
                    "export default {};\n".into(),
                ),
                (
                    "packages/core/src/price.ts",
                    "export const net = (a: number) => a - 1;\n".into(),
                ),
            ];
            files.extend(extra.iter().cloned());
            let files: Vec<_> = (files.iter())
                .map(|(f, text)| (*f, text.as_str()))
                .collect();
            let world = World::new(major, &files).await;
            let (code, out, err) =
                chaos(&world, &["audit", "packages/core/src/price.ts", "--json"]);
            let what = format!("vitest {major}, {name}: {err} {out}");
            if matches!(ends, Ends::Refused) {
                assert!(code != 0 && out.is_empty(), "{what}");
                assert!(err.contains(note), "{what}");
                continue;
            }
            assert_eq!(code, 0, "{what}");
            let json: Value = serde_json::from_str(&out).unwrap();
            let notes = json["notes"].to_string();
            assert!(notes.contains(note), "{what}");
            assert_eq!(notes.contains(used), matches!(ends, Ends::Above), "{what}");
            // Then nothing is started as the package does it.
            let about_core = notes.contains("packages/core/package.json");
            assert!(!about_core || matches!(ends, Ends::Own), "{what}");
            assert!(!notes.contains("fail without any change"), "{what}");
            assert!(json["killed"].as_u64().unwrap() > 0, "{what}");
        }
    }
}

/// The only test file that uses the audited one cannot load in the copy.
#[tokio::test]
async fn a_test_file_that_fails_before_it_loads_the_file_leaves_the_mutants_open() {
    let uses = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("adds", () => { expect(total(1, 2)).toBe(3); });
"#;
    // Nobody can tell from its source that this one uses the file.
    let hidden = r#"
import { expect, test } from "vitest";
const name = ["..", "src", "price.ts"].join("/");
const { total } = await import(name);
test("adds", () => { expect(total(1, 2)).toBe(3); });
"#;
    // This one loads, and its test fails before it gets to the file.
    let inside = r#"
import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
test("adds", async () => {
  if (/\/\.cache\//.test(import.meta.url)) readFileSync("/outside");
  const name = ["..", "src", "price.ts"].join("/");
  expect((await import(name)).total(1, 2)).toBe(3);
});
"#;
    let other = "import { test } from 'vitest'; test('b', () => {});";
    let config = r#"export default {
  plugins: [{ name: "own", enforce: "pre", load(id) { if (/\/\.cache\/.*tests\/a/.test(id)) throw new Error("outside"); } }],
};"#;
    // Here all test files share a process and run together.
    let shared = config.replace("plugins", "test: { isolate: false },\n  plugins");
    let plain = "export default { test: { isolate: false } };";
    for major in VERSIONS {
        for (test, config) in [
            (uses, config),
            (hidden, config),
            (uses, &shared),
            (hidden, &shared),
            (inside, plain),
        ] {
            let what = format!("vitest {major}, {config}, {test}");
            let mut files = vec![
                ("tests/a.test.ts", test),
                ("tests/b.test.ts", other),
                ("vitest.config.mjs", config),
            ];
            let world = World::new(major, &files).await;
            let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
            assert_eq!(code, 0, "{what}: {error}");
            let json: Value = serde_json::from_str(&out).unwrap();
            println!("{what}");
            common::nothing_is_known(&json, "tests/a.test.ts", "outside");
            drop(world);

            files.push(("tests/c.test.ts", uses));
            let world = World::new(major, &files).await;
            let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
            assert_eq!(code, 0, "{what}: {error}");
            let json: Value = serde_json::from_str(&out).unwrap();
            assert!(json["killed"].as_u64() > Some(0), "{what}: {json}");
        }
    }
}

/// A test file can also fail by an error that no test gets to see.
#[tokio::test]
async fn an_error_that_nothing_catches_leaves_the_mutants_open_when_no_test_loads_the_file() {
    let test = r#"
import { test } from "vitest";
const name = ["..", "src", "none.ts"].join("/");
import(name);
test("a", () => new Promise((ok) => setTimeout(ok, 200)));
"#;
    let other = "import { test } from 'vitest'; test('b', () => {});";
    for major in VERSIONS {
        for isolate in [true, false] {
            let config = format!("export default {{ test: {{ isolate: {isolate} }} }};");
            let files = [
                ("tests/a.test.ts", test),
                ("tests/b.test.ts", other),
                ("vitest.config.mjs", config.as_str()),
            ];
            let world = World::new(major, &files).await;
            let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
            let what = format!("vitest {major}, {config}");
            assert_eq!(code, 0, "{what}: {error}");
            let json: Value = serde_json::from_str(&out).unwrap();
            println!("{what}");
            common::nothing_is_known(&json, "tests/a.test.ts", "none.ts");
        }
    }
}

/// The file runs in two projects and loads the audited one in one of them. Its error is there with
/// and without a change, so it must not count as one that a change has made.
#[tokio::test]
async fn an_error_that_is_always_there_catches_nothing_when_the_file_is_in_two_projects() {
    let test = r#"
import { test } from "vitest";
const name = ["..", "src", "price.ts"].join("/");
const { total } = process.env.LOADS ? await import(name) : { total: () => 0 };
Promise.reject(new Error("always"));
test("a", async () => { total(1, 2); await new Promise((ok) => setTimeout(ok, 50)); });
"#;
    let config = "export default { test: { projects: [\n\
                  { test: { name: 'one', isolate: false, env: { LOADS: '1' } } },\n\
                  { test: { name: 'two', isolate: false } },\n] } };";
    for major in VERSIONS {
        let files = [("tests/a.test.ts", test), ("vitest.config.mjs", config)];
        let world = World::new(major, &files).await;
        let (code, out, error) = chaos(&world, &["audit", "src/price.ts", "--json"]);
        assert_eq!(code, 0, "vitest {major}: {error}");
        let json: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["killed"], 0, "vitest {major}: {json}");
        assert!(json["survived"].as_u64() > Some(0), "{json}");
    }
}

/// A workspace with `packages/core`, whose `src/price.ts` is audited, and `packages/app`. The
/// file at the top of it lists both, and `files` comes on top of these or in the place of one.
fn workspace(files: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    let package = |name: &str| format!(r#"{{"name": "{name}", "type": "module"}}"#);
    let top = r#"{"name": "top", "type": "module", "workspaces": ["packages/*"], "scripts": {"test": "vitest run"}}"#;
    let price = "export const net = (a: number) => a - 1;\n";
    let app = "import { expect, test } from 'vitest'; import { net } from '../../core/src/price';\ntest('app', () => { expect(net(5)).toBe(4); });\n";
    let mut all = vec![
        ("package.json", top.to_string()),
        ("packages/core/package.json", package("core")),
        ("packages/app/package.json", package("app")),
        ("packages/core/src/price.ts", price.to_string()),
        ("packages/app/tests/app.test.ts", app.to_string()),
    ];
    all.extend(
        files
            .iter()
            .map(|(file, text)| (*file, (*text).to_string())),
    );
    all
}

async fn audit_core(major: u32, files: &[(&'static str, &str)], more: &[&str]) -> (Value, String) {
    let files = workspace(files);
    let files: Vec<_> = files.iter().map(|(f, text)| (*f, text.as_str())).collect();
    let world = World::new(major, &files).await;
    let arguments = [&["audit", "packages/core/src/price.ts", "--json"], more].concat();
    let (code, out, err) = chaos(&world, &arguments);
    assert_eq!(code, 0, "vitest {major}: {err}");
    let json: Value = serde_json::from_str(&out).unwrap();
    let notes = json["notes"].to_string();
    (json, notes)
}

const ABOVE: &str = "The tests ran with the vitest config vitest.config.ts, because";

/// The same tests can pass with a config above and check less there.
#[tokio::test]
async fn a_config_above_with_which_the_tests_check_less_is_not_used() {
    let test = "import { expect, test } from 'vitest'; import { net } from '../src/price';\ntest('core', async () => { expect(net(5)).toBe(4); await new Promise((ok) => setTimeout(ok, 20)); });\n";
    let glob = "export default { test: { projects: [{ test: { include: ['packages/*/tests/*.test.ts'] } }] } };\n";
    let with = |setup: &str| {
        glob.replace(
            "test: { include",
            &format!("test: {{ setupFiles: [{setup}], include"),
        )
    };
    let (above, extra) = (with("'./all.ts'"), with("'./more.ts', './all.ts'"));
    let ignores = glob.replace(
        "projects",
        "dangerouslyIgnoreUnhandledErrors: true, projects",
    );
    let setup = "import { afterEach, beforeEach, expect, vi } from 'vitest';\nlet spy: any; beforeEach(() => { spy = vi.spyOn(console, 'error'); }); afterEach(() => { expect(spy).not.toHaveBeenCalled(); });\n";
    let own = "export default { test: { setupFiles: ['./setup.ts'] } };\n";
    let ignores_too = "export default { test: { dangerouslyIgnoreUnhandledErrors: true } };\n";
    let plain = "export default {};\n";
    let config = "packages/core/vitest.config.ts";
    let own_setup = ("packages/core/setup.ts", setup);
    // With each what the note says about it when the config above is not used.
    let cases = [
        (
            "a setup file that is not used above",
            vec![("vitest.config.ts", glob), (config, own), own_setup],
            Some("packages/core/setup.ts"),
        ),
        (
            "another setup file above",
            vec![
                ("vitest.config.ts", &above),
                ("all.ts", "export {};\n"),
                (config, own),
                own_setup,
            ],
            Some("packages/core/setup.ts"),
        ),
        (
            "the same setup file at another path, and one more",
            vec![
                ("vitest.config.ts", &extra),
                ("all.ts", setup),
                ("more.ts", "export {};\n"),
                (config, own),
                own_setup,
            ],
            None,
        ),
        (
            "a setup file only above",
            vec![
                ("vitest.config.ts", &above),
                ("all.ts", setup),
                (config, plain),
            ],
            None,
        ),
        (
            "errors that nothing catches",
            vec![("vitest.config.ts", &ignores), (config, plain)],
            Some("dangerouslyIgnoreUnhandledErrors"),
        ),
        (
            "the same for the package",
            vec![("vitest.config.ts", &ignores), (config, ignores_too)],
            None,
        ),
    ];
    for major in VERSIONS {
        for (name, files, why) in &cases {
            let mut files = files.clone();
            files.push(("packages/core/tests/a.test.ts", test));
            let (_, notes) = audit_core(major, &files, &[]).await;
            let what = format!("vitest {major}, {name}: {notes}");
            assert_eq!(notes.contains(ABOVE), why.is_none(), "{what}");
            assert!(notes.contains(why.unwrap_or_default()), "{what}");
        }
    }
}

/// When the package does not work on its own there is nothing to lose, and the note says so. The
/// setup that never ends gets a part of the time, so that the config above still has enough.
#[tokio::test]
async fn a_package_that_does_not_work_on_its_own_gets_the_config_above() {
    let list = "export default { test: { projects: [{ test: { name: 'core', root: './packages/core' } }, 'packages/app'] } };\n";
    let test = "import { expect, test } from 'vitest'; import { net } from '../src/price';\ntest('core', () => { expect(net(1)).toBe(0); });\n";
    let red = "import { expect, test } from 'vitest'; import { net } from '../src/price';\ntest('core', () => { expect(net(1)).toBe(document.title); });\n";
    let with_setup = "export default { test: { globalSetup: './gs.ts' } };\n";
    let (test_file, setup) = ("packages/core/tests/a.test.ts", "packages/core/gs.ts");
    let hangs = "export default () => new Promise(() => { setInterval(() => {}, 1000); });\n";
    let throws = "export default () => { throw new Error('no database'); };\n";
    let cases = [
        ("hangs", with_setup, test, hangs, "was not ready after"),
        ("throws", with_setup, test, throws, "no database"),
        (
            "does not load",
            "throw new Error('only there');\n",
            test,
            "",
            "only there",
        ),
        (
            "has no tests",
            "export default { test: { include: ['none'] } };\n",
            test,
            "",
            "has no test file that can run",
        ),
        (
            "fails",
            "export default {};\n",
            red,
            "",
            "no test of the package that uses this file passes",
        ),
    ];
    for major in VERSIONS {
        for (name, config, test, text, note) in cases {
            // With this one its test works.
            let list = list.replace("name: 'core'", "name: 'core', environment: './title.ts'");
            let files = [
                ("vitest.config.ts", list.as_str()),
                (
                    "packages/core/title.ts",
                    "export default { name: 'title', viteEnvironment: 'ssr', transformMode: 'ssr', setup(global) { global.document = { title: 0 }; return { teardown() {} }; } };\n",
                ),
                ("packages/core/vitest.config.ts", config),
                ("packages/core/chaos.toml", "time_limit = 100\n"),
                (test_file, test),
                (setup, text),
            ];
            let (json, notes) = audit_core(major, &files, &[]).await;
            let what = format!("vitest {major}, {name}: {json}");
            assert!(notes.contains(ABOVE), "{what}");
            assert!(notes.contains("On its own "), "{what}");
            assert!(notes.contains(note), "{what}");
            assert_eq!(json["test_files_used"], 2, "{what}");
            assert!(json["killed"].as_u64().unwrap() > 0, "{what}");
        }
    }
}

/// The comparison of the two configs sees a test file that fails before it loads the file too
/// when the files share a process.
#[tokio::test]
async fn with_a_config_above_a_test_file_that_fails_first_leaves_the_mutants_open() {
    let list = "export default { test: { isolate: false, projects: ['packages/*'] } };\n";
    let own = "export default { test: { isolate: false } };\n";
    let works = "import { test } from 'vitest';\ntest('b', () => {});\n";
    let fails = r#"
import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
readFileSync("/outside");
const name = ["..", "src", "price.ts"].join("/");
const { net } = await import(name);
test("a", () => { expect(net(5)).toBe(4); });
"#;
    let app = "import { test } from 'vitest';\ntest('app', () => {});\n";
    for major in VERSIONS {
        let files = [
            ("vitest.config.ts", list),
            ("packages/core/vitest.config.ts", own),
            ("packages/core/tests/a.test.ts", fails),
            ("packages/core/tests/b.test.ts", works),
            ("packages/app/tests/app.test.ts", app),
        ];
        let (json, notes) = audit_core(major, &files, &[]).await;
        println!("vitest {major}");
        common::nothing_is_known(&json, "packages/core/tests/a.test.ts", "/outside");
        assert!(notes.contains(ABOVE), "vitest {major}: {notes}");
    }
}
