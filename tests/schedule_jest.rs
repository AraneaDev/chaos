//! An audit of a TypeScript file whose tests run with jest, against real jest 30. What has nothing
//! to do with the runner is tested in `schedule_typescript.rs`.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::find::FindOptions;
use chaos::limits::Machine;
use chaos::mutant::Outcome;
use chaos::project::{locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::schedule::{ONE_AT_A_TIME, Progress, Results};
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::instrument;
use chaos::typescript::runner::find_runner;
use chaos::typescript::schedule::{Context, test_mutants};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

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
const TESTS: &str = r#"
import { discount, total } from "../src/price";
test("total", () => { expect(total(1, 2)).toBe(3); });
test("discount", () => { expect(discount(200)).toBe(190); expect(discount(50)).toBe(50); });
"#;

/// Only one audit at a time, since the machine is shared with the person who works on it.
static AUDITS: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct World {
    repo: PathBuf,
    base: PathBuf,
    _tmp: TempDir,
    _permit: std::sync::MutexGuard<'static, ()>,
}

impl World {
    /// A project with babel. `OUTSIDE` in a file stands for a folder that no audit puts back.
    fn new(files: &[(&str, &str)]) -> World {
        let permit = AUDITS.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let usual = [
            (
                "package.json",
                r#"{"name": "p", "scripts": {"test": "jest"}}"#,
            ),
            (
                "babel.config.js",
                "module.exports = { presets: ['@babel/preset-typescript'], plugins: [() => ({ pre() { this.file.set('@babel/plugin-proposal-dynamic-import', '8.0.0'); } }), '@babel/plugin-transform-modules-commonjs'] };",
            ),
            ("chaos.toml", "workers = 2\n"),
            ("src/price.ts", PRICE),
        ];
        for (name, text) in usual.iter().chain(files) {
            let path = repo.join(name);
            let text = text.replace("OUTSIDE", base.to_str().unwrap());
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        common::link_jest(30, &repo.join("node_modules"));
        let config = base.join("cfg/chaos");
        fs::create_dir_all(&config).unwrap();
        let allowed = format!("allowed_folders = [{:?}]\n", base.display().to_string());
        fs::write(config.join("config.toml"), allowed).unwrap();
        World {
            repo,
            base,
            _tmp: tmp,
            _permit: permit,
        }
    }

    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_chaos"));
        command
            // Every test here is about what happens while the tests run.
            .args(["audit", "src/price.ts", "--json", "--fresh"])
            .current_dir(&self.repo)
            .env("XDG_CONFIG_HOME", self.base.join("cfg"))
            .env("XDG_CACHE_HOME", self.base.join(".cache"));
        command
    }

    /// An audit that may have this many workers, however many cores this machine has.
    async fn audit_by(&self, workers: usize) -> Results {
        let user = UserSettings {
            allowed_folders: vec![self.base.clone()],
            allow_project_commands: false,
            languages_off: vec![],
            host: chaos::host::HostCheck::default(),
        };
        let settings = Settings {
            workers: Some(workers),
            ..Settings::default()
        };
        let location = locate(&self.repo.join("src/price.ts"), &user).unwrap();
        let project = open_project(location, &settings, &user).unwrap();
        let runner = find_runner(&project, &settings).unwrap();
        let sandbox = Sandbox::create_in(&project, &[], &self.base.join(".cache")).unwrap();
        let source = fs::read_to_string(&project.file).unwrap();
        let found = find_mutants(&source, &project.file, &FindOptions::default()).unwrap();
        let context = Context {
            project: &project,
            runner: &runner,
            sandbox: &sandbox,
            source: &source,
            instrumented: &instrument(&source, &project.file, &found, "tok").unwrap(),
            token: "tok",
            mutants: &found.mutants,
            settings: &settings,
            deadline: Instant::now() + settings.time_limit,
            machine: &|| Machine {
                cores: 4,
                available: 8 << 30,
                ..Machine::now()
            },
        };
        let stop = CancellationToken::new();
        let results = test_mutants(&context, stop, |_: Progress| {}, &mut Vec::new()).await;
        assert_eq!(processes_in(&self.base), Vec::<String>::new());
        results.unwrap()
    }

    /// What it says when there can be no report.
    fn refused(&self) -> String {
        let output = self.command().output().unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        assert!(!output.status.success() && out.is_empty(), "{out}");
        assert_eq!(processes_in(&self.base), Vec::<String>::new());
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// Runs the program as a person would. Nothing may be left of it.
    fn audit(&self) -> Value {
        let output = self.command().output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        let json = serde_json::from_slice(&output.stdout);
        let json = json.unwrap_or_else(|_| panic!("{error}"));
        assert_eq!(
            processes_in(&self.base),
            Vec::<String>::new(),
            "{json} {error}"
        );
        json
    }
}

/// Processes that have this folder in their command.
fn processes_in(base: &Path) -> Vec<String> {
    let output = std::process::Command::new("ps")
        .args(["-eo", "pid=,args="])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let of_base = |line: &&str| line.contains(base.to_str().unwrap()) && !line.contains(" ps ");
    text.lines().filter(of_base).map(str::to_string).collect()
}

fn survivors(json: &Value) -> Vec<String> {
    (json["survivors"].as_array().unwrap().iter())
        .flat_map(|s| s["replacements"].as_array().unwrap())
        .map(|text| text.as_str().unwrap().to_string())
        .collect()
}

/// The user can allow more workers, and there is still one, with the same outcomes.
#[tokio::test]
async fn changes_are_tested_one_at_a_time_however_many_workers_are_allowed() {
    let world = World::new(&[("tests/price.test.ts", TESTS)]);
    let one = world.audit_by(1).await;
    let four = world.audit_by(4).await;
    assert_eq!(one.fewer_workers_reason, None);
    assert_eq!((four.workers, four.one_worker_reason), (1, None));
    assert_eq!(four.fewer_workers_reason, Some(ONE_AT_A_TIME));
    assert_eq!(one.outcomes, four.outcomes);
    let is_killed = |outcome: &Outcome| matches!(outcome, Outcome::Killed { .. });
    assert!(four.outcomes.values().any(is_killed), "{four:#?}");
}

#[test]
fn an_audit_gives_a_full_report() {
    let world = World::new(&[
        ("tests/price.test.ts", TESTS),
        ("tests/other.test.ts", "test('other', () => {});"),
    ]);
    let json = world.audit();
    let number = |key: &str| json[key].as_u64().unwrap();
    assert_eq!(number("not_reached"), 5, "{json}");
    assert_eq!(json["not_scored"]["total"], 0, "{json}");
    assert_eq!(json["test_files_used"], 1);
    let survivors = survivors(&json);
    assert!(survivors.iter().any(|s| s == "amount >= 100"), "{json}");
    assert!(!survivors.iter().any(|s| s == "a - b"), "{json}");
    let found = number("killed") + number("survived") + number("not_reached");
    assert_eq!(found, number("mutants"), "{json}");
    assert!(!json["notes"].to_string().contains("vitest"), "{json}");
    for name in ["node_modules/.cache", "tests/__snapshots__"] {
        assert!(!world.repo.join(name).exists());
    }
}

/// It runs on the file as it was too, where no mutant can be on. After that there is one new session
/// for all mutants. Each of them had two of its own once.
#[test]
fn with_a_test_that_fails_anyway_the_mutants_share_a_session() {
    let config = "require('node:fs').appendFileSync('OUTSIDE/sessions', '.');\n\
        module.exports = {};\n";
    let red = format!("{TESTS}test('red', () => {{ expect(total(1, 1)).toBe(5); }});\n");
    let audit = |one: &str, two: &str| {
        let world = World::new(&[
            ("jest.config.js", config),
            ("tests/a.test.ts", one),
            ("tests/b.test.ts", two),
        ]);
        let json = world.audit();
        let count = fs::read_to_string(world.base.join("sessions")).unwrap();
        // It takes 3 at most, and some more when a busy machine makes a job run out of time.
        assert!(count.len() < 10, "{} sessions", count.len());
        (json["killed"].clone(), survivors(&json))
    };
    let wanted = audit(TESTS, TESTS);
    for (one, two) in [(&*red, TESTS), (TESTS, &*red)] {
        assert_eq!(audit(one, two), wanted);
    }
}

/// The rule of `Lane::run` for a session that ends while it starts, here in the global setup.
#[test]
fn a_mutant_is_caught_by_the_end_of_its_session_only_when_it_ends_again() {
    for (most, survives) in [(1, true), (99, false)] {
        let setup = format!(
            "import fs from 'node:fs';\nimport {{ discount }} from './src/price';\n\
             export default () => {{\n\
               if (discount(100) === 100 || discount(99) !== 99) return;\n\
               fs.appendFileSync('OUTSIDE/starts', '.');\n\
               if (fs.statSync('OUTSIDE/starts').size <= {most}) process.reallyExit(3);\n\
             }};\n"
        );
        let world = World::new(&[
            (
                "jest.config.js",
                "module.exports = { globalSetup: './setup.ts' };\n",
            ),
            ("setup.ts", &setup),
            ("tests/price.test.ts", TESTS),
        ]);
        let json = world.audit();
        let found = survivors(&json);
        let has = found.iter().any(|text| text.contains("amount >= 100"));
        assert_eq!(has, survives, "{most}: {found:?}");
        let starts = fs::read_to_string(world.base.join("starts")).unwrap();
        assert_eq!(starts.len(), 2, "{most}");
    }
}

/// Also in a session that had no first run: the one after a test that fails anyway, and the one
/// after a mutant that hangs. So does one that a transformer starts for the first file.
#[test]
fn a_server_of_the_config_stays_in_every_session() {
    let start = format!(
        "const fs = require('node:fs');\nconst {{ execSync }} = require('node:child_process');\n\
         const start = () => {{{}}};\n",
        common::STARTS_SERVER
    );
    let at_once = format!(
        "{start}{}start();\nmodule.exports = {{}};\n",
        common::NAMES_SERVER
    );
    let late = format!(
        "{}module.exports = {{ transform: {{ '\\\\.ts$': './late.cjs' }} }};\n",
        common::NAMES_SERVER
    );
    let transformer = format!(
        "{start}const babel = require('babel-jest').default.createTransformer();\n\
         module.exports = {{ ...babel, process(...all) {{\n\
           start(); return babel.process(...all);\n}} }};\n"
    );
    let red = "test('red', () => { expect(total(1, 1)).toBe(5); });\n";
    let cases = [("false", ""), ("true", ""), ("false", red)];
    for (config, (hangs, red)) in [&at_once, &late]
        .into_iter()
        .flat_map(|config| cases.map(|case| (config, case)))
    {
        let asks = common::ASKS_SERVER.replace("HANGS", hangs);
        let world = World::new(&[
            ("jest.config.js", config),
            ("late.cjs", &transformer),
            ("server.cjs", common::SERVER),
            ("tests/a.test.ts", &format!("{asks}{TESTS}{red}")),
        ]);
        let json = world.audit();
        let none: [&str; 0] = [];
        assert_eq!(
            survivors(&json),
            none,
            "late: {}, hangs: {hangs}, {red}",
            *config == late
        );
        assert_eq!(json["timed_out"], u32::from(hangs == "true"), "{json}");
    }
}

#[test]
fn an_endless_loop_times_out_and_the_next_mutants_are_right() {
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
import { count, twice } from "../src/price";
test("count", () => { expect(count(3)).toBe(6); });
test("twice", () => { expect(typeof twice(2)).toBe("number"); });
"#;
    let files = [
        ("src/price.ts", source),
        ("tests/price.test.ts", tests),
        ("chaos.toml", "workers = 1\n"),
    ];
    let json = World::new(&files).audit();
    assert!(json["timed_out"].as_u64().unwrap() >= 1, "{json}");
    let survivors = survivors(&json);
    assert!(survivors.iter().any(|s| s == "a / 2"), "{json}");
    assert!(!survivors.iter().any(|s| s == "i <= n"), "{json}");
    assert_eq!(json["not_scored"]["total"], 0, "{json}");
}

/// Each function has one test file that notices its changes, in one of two projects with the same
/// files. One lost file leaves a survivor. A signal from outside must not lose one either.
#[test]
fn every_file_of_every_project_runs() {
    const FOLDERS: usize = 8;
    let mut source = String::new();
    let mut files = vec![(
        "jest.config.js".to_string(),
        "module.exports = { projects: ['a', 'b'].map((WHERE) => ({ rootDir: __dirname, id: WHERE, globals: { WHERE } })) };"
            .to_string(),
    )];
    for n in 0..FOLDERS {
        source += &format!("export const yes{n} = () => true;\n");
        let test = format!(
            r#"
import fs from "node:fs";
import {{ yes{n} }} from "../../../src/price";
declare const WHERE: string;
test("yes", () => {{
  if ({n} === 5 && WHERE === "b" && !fs.existsSync("OUTSIDE/killed")) {{
    fs.writeFileSync("OUTSIDE/killed", "");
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
    let world = World::new(&files);
    for what in ["with a signal", "without"] {
        let is_first = !world.base.join("killed").exists();
        assert_eq!(is_first, what == "with a signal");
        let json = world.audit();
        assert_eq!(json["test_files_used"], 2 * FOLDERS, "{what}: {json}");
        assert_eq!(json["killed"], json["mutants"], "{what}: {json}");
        assert_eq!(json["mutants"], 2 * FOLDERS, "{what}: {json}");
    }
}

#[test]
fn a_jest_timeout_and_a_kill_name_the_test() {
    let tests = r#"
import { discount, total } from "../src/price";
jest.setTimeout(3000);
test("waits", async () => { if (total(1, 2) !== 3) await new Promise(() => {}); });
test("discount", () => { expect(discount(200)).toBe(190); });
"#;
    // On a busy machine Chaos can say that it could not measure a change. That is right, and no
    // answer to what is asked here.
    let audit = || World::new(&[("tests/price.test.ts", tests)]).audit();
    let is_measured = |json: &Value| json["not_scored"]["not_measured"] == 0;
    let json = (0..2).map(|_| audit()).find(is_measured);
    let json = json.unwrap_or_else(audit);
    let survivors = survivors(&json);
    assert!(!survivors.iter().any(|s| s == "a - b"), "{json}");
    assert!(survivors.iter().any(|s| s == "amount >= 100"), "{json}");
    assert_eq!(json["not_scored"]["total"], 0, "{json}");
}

#[test]
fn with_a_global_setup_each_mutant_is_judged_alone() {
    // The server counts, so a second run in the same session would fail.
    let files = [
        (
            "jest.config.js",
            "module.exports = { globalSetup: './up.js', globalTeardown: './down.js' };",
        ),
        (
            "up.js",
            "const http = require('node:http');
             module.exports = async () => {
               let seen = 0;
               global.server = http.createServer((q, r) => r.end(String(seen++)));
               await new Promise((ok) => global.server.listen(0, '127.0.0.1', ok));
               process.env.PORT_OF = String(global.server.address().port);
             };",
        ),
        (
            "down.js",
            "module.exports = () => { global.server.closeAllConnections(); global.server.close(); };",
        ),
        (
            "tests/price.test.ts",
            "import { discount, total } from '../src/price';
             test('first', async () => {
               expect(total(1, 2)).toBe(3); discount(1);
               const answer = await fetch(`http://127.0.0.1:${process.env.PORT_OF}`);
               expect(await answer.text()).toBe('0');
             });",
        ),
    ];
    let json = World::new(&files).audit();
    let survivors = survivors(&json);
    assert!(survivors.iter().any(|s| s == "amount >= 100"), "{json}");
    assert!(!survivors.iter().any(|s| s == "a - b"), "{json}");
    assert!(
        json["notes"].to_string().contains("new session of jest"),
        "{json}"
    );
}

#[test]
fn a_worker_that_is_stopped_from_outside_is_no_kill() {
    // Without a mutant this takes a moment, in which the process is stopped once.
    let tests = r#"
import fs from "node:fs";
import { discount, total } from "../src/price";
test("total", async () => {
  if (total(1, 2) !== 3 && !fs.existsSync("OUTSIDE/stopped")) {
    fs.writeFileSync("OUTSIDE/stop", String(process.pid));
    await new Promise((done) => setTimeout(done, 20000));
  }
});
test("discount", () => { discount(1); });
"#;
    let world = World::new(&[
        ("tests/price.test.ts", tests),
        (
            "src/price.ts",
            "export function total(a: number, b: number) {\n  return a + b;\n}\n\
             export function discount(a: number) {\n  return a;\n}\n",
        ),
    ]);
    let (stop, stopped) = (world.base.join("stop"), world.base.join("stopped"));
    let killer = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(90);
        while Instant::now() < until {
            let pid = fs::read_to_string(&stop).unwrap_or_default();
            if let Ok(pid) = pid.parse() {
                fs::write(&stopped, "").unwrap();
                unsafe { libc::kill(pid, libc::SIGKILL) };
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no test has asked for it");
    });
    let json = world.audit();
    killer.join().unwrap();
    assert!(survivors(&json).iter().any(|s| s == "a - b"), "{json}");
}

#[test]
fn a_file_that_every_test_mocks_is_not_reached() {
    let tests = "jest.mock('../src/price', () => ({ total: () => 7 }));
                 import { total } from '../src/price';
                 test('made', () => { expect(total(1, 2)).toBe(7); });";
    let json = World::new(&[("tests/price.test.ts", tests)]).audit();
    assert!(json["mutants"].as_u64().unwrap() > 0, "{json}");
    assert_eq!(json["not_reached"], json["mutants"], "{json}");
}

/// Processes of the tests that are stopped as soon as they are there, before they run anything.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_is_killed_while_it_starts_decides_nothing() {
    let world = World::new(&[("tests/price.test.ts", TESTS)]);
    let expected = world.audit();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (base, over) = (world.base.clone(), done.clone());
    let killer = std::thread::spawn(move || {
        let mut seen = std::collections::HashSet::new();
        let mut killed = 0;
        while !over.load(std::sync::atomic::Ordering::Relaxed) {
            for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
                let command = fs::read(entry.path().join("cmdline")).unwrap_or_default();
                let command = String::from_utf8_lossy(&command);
                let is_ours = command.contains(base.to_str().unwrap());
                if !is_ours || !command.contains("jest_worker.cjs") {
                    continue;
                }
                let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                    continue;
                };
                if seen.insert(pid) && seen.len() % 9 == 0 {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                    killed += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        killed
    });
    let found = world.audit();
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let killed = killer.join().unwrap();
    assert!(killed > 0);
    for key in ["killed", "timed_out", "survived", "not_reached"] {
        assert_eq!(found[key], expected[key], "{key}, {killed} killed: {found}");
    }
    assert_eq!(found["not_scored"]["total"], 0, "{found}");
}

/// The same error in the config is there for every test, so no test has noticed it.
#[test]
fn a_mutant_that_breaks_the_config_never_survives() {
    let config = "const { total } = require('./src/price.ts');
                  if (total(1, 2) !== 3) throw new Error('no sum');
                  module.exports = {};";
    let files = [("jest.config.js", config), ("tests/price.test.ts", TESTS)];
    let json = World::new(&files).audit();
    assert!(!survivors(&json).iter().any(|s| s == "a - b"), "{json}");
    assert_eq!(json["timed_out"], 0, "{json}");
}

const ADDS: &str = r#"
import { total } from "../src/price";
test("adds", () => { expect(total(1, 2)).toBe(3); });
"#;

#[test]
fn without_the_test_files_of_the_project_there_is_no_report() {
    let config =
        "module.exports = { testMatch: ['**/*.spec.ts'], testPathIgnorePatterns: ['/old/'] };";
    let none = World::new(&[("tests/a.test.ts", ADDS), ("jest.config.js", config)]);
    let error = none.refused();
    for part in [
        "jest finds no test file",
        "testMatch **/*.spec.ts",
        "testPathIgnorePatterns /old/",
    ] {
        assert!(error.contains(part), "{error}");
    }
    drop(none);

    let script = r#"{"name": "p", "scripts": {"test": "jest nothing"}}"#;
    let none = World::new(&[("tests/a.test.ts", ADDS), ("package.json", script)]);
    let error = none.refused();
    assert!(error.contains("the arguments nothing"), "{error}");
    drop(none);

    // `target` is a build folder here, and those are not copied.
    let files = [
        ("tests/a.test.ts", ADDS),
        ("target/CACHEDIR.TAG", ""),
        (
            "target/tests/b.test.ts",
            &ADDS.replace("../src", "../../src"),
        ),
        ("target/tests/notes.txt", ""),
    ];
    let world = World::new(&files);
    let error = world.refused();
    assert!(
        error.contains("not copy: target/tests/b.test.ts. "),
        "{error}"
    );
    let settings = "workers = 2\nexclude = [\"target\"]\n";
    fs::write(world.repo.join("chaos.toml"), settings).unwrap();
    assert_eq!(world.audit()["test_files_used"], 1);
}

#[test]
fn files_after_find_related_tests_are_no_patterns() {
    let script = r#"{"name": "p", "scripts": {"test": "jest --findRelatedTests src/price.ts"}}"#;
    let world = World::new(&[("tests/a.test.ts", ADDS), ("package.json", script)]);
    assert_eq!(world.audit()["test_files_used"], 1);
}

#[test]
fn a_function_in_the_config_is_named() {
    let config = r#"module.exports = {
  transform: { '\\.ts$': ['babel-jest', { presets: ['@babel/preset-typescript'], plugins: ['@babel/plugin-transform-modules-commonjs', () => ({})] }] },
};"#;
    let world = World::new(&[("tests/a.test.ts", ADDS), ("jest.config.js", config)]);
    let error = world.refused();
    let place = r#"transform["\\.ts$"][1].plugins[1] in the jest config is a function"#;
    assert!(error.contains(place), "{error}");
    assert!(!error.contains("jest_driver"), "{error}");
}

#[test]
fn a_regexp_for_a_transformer_stays_one() {
    let files = [
        ("tests/a.test.ts", &*ADDS.replace("2)", "TWO)")),
        (
            "jest.config.js",
            "module.exports = { transform: { '\\\\.ts$': ['<rootDir>/own.js', { only: /test/ }] } };",
        ),
        (
            "own.js",
            "exports.process = (text, file, { transformerConfig: { only } }) => {
               const made = require('typescript').transpileModule(text, { compilerOptions: { module: 1, target: 9 } });
               return { code: only.test(file) ? made.outputText.replace('TWO', '2') : made.outputText };
             };",
        ),
    ];
    let json = World::new(&files).audit();
    assert_eq!(json["test_files_used"], 1, "{json}");
    assert!(json["killed"].as_u64() > Some(0), "{json}");
}

#[test]
fn the_own_order_and_filter_of_a_project_are_named() {
    let files = [
        ("tests/a.test.ts", ADDS),
        (
            "jest.config.js",
            "module.exports = { testSequencer: './order.js' };",
        ),
        (
            "order.js",
            "const { default: Sequencer } = require('@jest/test-sequencer');
             module.exports = class extends Sequencer {};",
        ),
        (
            "only.js",
            "module.exports = async (files) => ({ filtered: files });",
        ),
        (
            "package.json",
            r#"{"name": "p", "scripts": {"test": "jest --filter=./only.js"}}"#,
        ),
    ];
    let json = World::new(&files).audit();
    let notes = json["notes"].to_string();
    assert!(notes.contains("testSequencer order.js"), "{notes}");
    assert!(notes.contains("filter only.js"), "{notes}");
    let json = World::new(&files[..1]).audit();
    assert_eq!(json["notes"], serde_json::json!([]));
}

#[test]
fn a_mock_of_a_package_and_an_environment_lead_to_the_file() {
    let mut files = vec![
        ("tests/a.test.ts".to_string(), ADDS.to_string()),
        (
            "__mocks__/some-package.ts".to_string(),
            "import { total } from '../src/price'; export const sum = total;".to_string(),
        ),
        (
            "tests/b.test.ts".to_string(),
            "import { sum } from 'some-package'; test('b', () => { expect(sum(1, 2)).toBe(3); });"
                .to_string(),
        ),
        (
            "own-environment.js".to_string(),
            "require('./src/price.ts');
             const { TestEnvironment } = require('jest-environment-node');
             module.exports = TestEnvironment;"
                .to_string(),
        ),
        (
            "tests/c.test.ts".to_string(),
            "/** @jest-environment ./own-environment.js */\ntest('c', () => {});".to_string(),
        ),
    ];
    for n in 0..101 {
        files.push((
            format!("other/{n}.test.ts"),
            "test('x', () => {});".to_string(),
        ));
    }
    let files: Vec<_> = (files.iter())
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    let json = World::new(&files).audit();
    assert!(
        json["notes"]
            .to_string()
            .contains("101 of 104 test files did not run"),
        "{json}"
    );
}

/// The only test file that uses the audited one cannot load in the copy.
#[test]
fn a_test_file_that_fails_before_it_loads_the_file_leaves_the_mutants_open() {
    let mut files = vec![
        ("tests/a.test.ts", ADDS),
        ("tests/b.test.ts", "test('b', () => {});"),
        (
            "jest.config.js",
            "module.exports = { resolver: '<rootDir>/own.js' };",
        ),
        (
            "own.js",
            "module.exports = (name, options) => {
               if (/\\/\\.cache\\/.*\\/tests$/.test(options.basedir) && name === '../src/price') {
                 throw new Error('outside');
               }
               return options.defaultResolver(name, options);
             };",
        ),
    ];
    let json = World::new(&files).audit();
    // jest says it in its own words.
    let why = "Cannot find module '../src/price' from 'tests/a.test.ts'";
    common::nothing_is_known(&json, "tests/a.test.ts", why);

    // Also when jest runs all files in one process.
    let script = r#"{"scripts": {"test": "jest --runInBand"}}"#;
    let mut in_band = files.clone();
    in_band.push(("package.json", script));
    let json = World::new(&in_band).audit();
    common::nothing_is_known(&json, "tests/a.test.ts", why);

    // With another file that does load it, everything is as it was.
    files.push((
        "tests/more/c.test.ts",
        "import { total } from '../../src/price'; test('c', () => { expect(total(1, 2)).toBe(3); });",
    ));
    let json = World::new(&files).audit();
    assert_eq!(json["not_scored"]["total"], 0, "{json}");
    assert!(json["killed"].as_u64() > Some(0), "{json}");
    assert!(json["not_reached"].as_u64() > Some(0), "{json}");
}

/// TypeScript writes a key between square brackets as an assignment for an old target, and that
/// gives a function no name.
#[test]
fn a_build_for_es5_keeps_the_names_of_functions() {
    let json = World::new(&[
        (
            "package.json",
            r#"{"scripts": {"test": "jest"}, "jest": {"transform": {"\\.ts$": ["ts-jest", {"diagnostics": false}]}}}"#,
        ),
        (
            "tsconfig.json",
            r#"{"compilerOptions": {"target": "es5", "module": "commonjs", "ignoreDeprecations": "6.0", "lib": ["es2020"]}}"#,
        ),
        (
            "src/price.ts",
            "export const total = (a: number, b: number) => a + b;\n\
             export const prices = { net: (a: number) => a - 1 };\n",
        ),
        (
            "tests/a.test.ts",
            "import { prices, total } from '../src/price';\n\
             test('adds', () => { expect(total(1, 2)).toBe(3); expect(prices.net(1)).toBe(0); });\n\
             test('names', () => { expect([total.name, prices.net.name]).toEqual(['total', 'net']); });\n",
        ),
    ])
    .audit();
    assert_eq!(json["not_scored"]["total"], 0, "{json}");
    assert!(json["killed"].as_u64() > Some(0), "{json}");
}

#[test]
fn a_pattern_in_the_tests_setting_is_refused_with_the_reason() {
    let settings = "workers = 1\ntests = [\"tests/*.test.ts\"]\n";
    let error = World::new(&[("tests/a.test.ts", ADDS), ("chaos.toml", settings)]).refused();
    assert!(
        error.contains("jest has no test file tests/*.test.ts."),
        "{error}"
    );
    assert!(error.contains("not patterns"), "{error}");
    assert!(!error.contains("sandboxes"), "{error}");
}

/// It fails in some runs before it gets to the code. What the good tests notice stays caught.
#[test]
fn a_test_that_fails_before_a_change_does_not_keep_the_others_from_answering() {
    let good = ("tests/b.test.ts", TESTS);
    let without = World::new(&[good]).audit();
    for every in [2, 3] {
        let early = format!(
            "import {{ appendFileSync, statSync }} from 'node:fs';\n\
             import {{ discount, total }} from '../src/price';\n\
             test('early', () => {{\n\
               appendFileSync('OUTSIDE/runs', '.');\n\
               expect(statSync('OUTSIDE/runs').size % {every}).not.toBe(0);\n\
               total(1, 2); discount(200);\n}});\n"
        );
        let json = World::new(&[("tests/a.test.ts", &early), good]).audit();
        assert!(without["killed"].as_u64().unwrap() > 0, "{without}");
        assert_eq!(json["killed"], without["killed"], "{every}: {json}");
    }
}
