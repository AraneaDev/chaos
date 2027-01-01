//! A jest session, against real jest 30. What the driver does for every runner is tested in
//! `session_typescript.rs`.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::find::FindOptions;
use chaos::mutant::Mutant;
use chaos::process::Signal;
use chaos::project::{Project, locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::{Instrumented, instrument};
use chaos::typescript::runner::{Runner, RunnerKind, find_runner};
use chaos::typescript::session::{
    FirstRun, JobEnd, JobResult, Options, Session, SessionError, State, TestId,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
const LIMIT: Duration = Duration::from_secs(60);
/// The machine is shared with the person who works on it.
static SESSIONS: Semaphore = Semaphore::const_new(1);

const PRICE: &str = "\
export const rate = 10 + 2;
export function total(a: number, b: number) {
  return a + b;
}
export function net(a: number) {
  return a - 1;
}
";

/// The ways in which a project can have its TypeScript compiled for jest, each with its files.
/// With babel, the first plugin says that `import()` becomes a `require`, as `preset-env` does it.
const FORMS: [(&str, &[(&str, &str)]); 4] = [
    (
        "ts-jest",
        &[
            (
                "package.json",
                r#"{"name": "p", "scripts": {"test": "jest"}}"#,
            ),
            (
                "tsconfig.json",
                r#"{"compilerOptions": {"target": "es2022", "module": "commonjs", "esModuleInterop": true, "types": ["node", "jest"], "ignoreDeprecations": "6.0"}}"#,
            ),
            (
                "jest.config.js",
                "module.exports = { transform: { '^.+\\\\.tsx?$': ['ts-jest', { diagnostics: false }] } };",
            ),
        ],
    ),
    (
        "babel",
        &[
            (
                "package.json",
                r#"{"name": "p", "scripts": {"test": "jest"}}"#,
            ),
            (
                "babel.config.js",
                "module.exports = { presets: ['@babel/preset-typescript'], plugins: [() => ({ pre() { this.file.set('@babel/plugin-proposal-dynamic-import', '8.0.0'); } }), '@babel/plugin-transform-modules-commonjs'] };",
            ),
        ],
    ),
    (
        "esm",
        &[
            (
                "package.json",
                r#"{"name": "p", "type": "module", "scripts": {"test": "NODE_OPTIONS=--experimental-vm-modules jest"}}"#,
            ),
            (
                "jest.config.js",
                "export default { extensionsToTreatAsEsm: ['.ts'], transform: { '^.+\\\\.ts$': ['@swc/jest', { jsc: { target: 'es2022', parser: { syntax: 'typescript' } }, module: { type: 'es6' } }] } };",
            ),
        ],
    ),
    (
        "swc",
        &[
            (
                "package.json",
                r#"{"name": "p", "scripts": {"test": "jest"}}"#,
            ),
            (
                "jest.config.js",
                "module.exports = { transform: { '^.+\\\\.ts$': '@swc/jest' } };",
            ),
        ],
    ),
];

/// A project in a temporary folder, with its sandbox and the mutants of `src/price.ts`.
struct World {
    // Dropped in this order: the sandbox lies in the temporary folder.
    sandbox: Sandbox,
    project: Project,
    runner: Runner,
    mutants: Vec<Mutant>,
    instrumented: Instrumented,
    repo: PathBuf,
    _tmp: TempDir,
    _permit: SemaphorePermit<'static>,
}

impl World {
    async fn new(form: &str, files: &[(&str, &str)]) -> World {
        let permit = SESSIONS.acquire().await.unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        lay_out(&repo, form, files);

        let file = repo.join("src/price.ts");
        let settings = Settings::default();
        let user = UserSettings {
            allowed_folders: vec![base.clone()],
            allow_project_commands: false,
            languages_off: vec![],
            host: chaos::host::HostCheck::default(),
        };
        let location = locate(&file, &user).unwrap();
        let project = open_project(location, &settings, &user).unwrap();
        let runner = find_runner(&project, &settings).unwrap();
        assert_eq!((runner.kind, runner.version.major), (RunnerKind::Jest, 30));
        let sandbox = Sandbox::create_in(&project, &[], &base.join(".cache")).unwrap();
        let source = fs::read_to_string(&file).unwrap();
        let found = find_mutants(&source, &file, &FindOptions::default()).unwrap();
        let instrumented = instrument(&source, &file, &found, TOKEN).unwrap();
        World {
            sandbox,
            project,
            runner,
            mutants: found.mutants,
            instrumented,
            repo,
            _tmp: tmp,
            _permit: permit,
        }
    }

    /// The mutant that turns `original` into `replacement`.
    fn mutant(&self, original: &str, replacement: &str) -> u32 {
        let found =
            (self.mutants.iter()).find(|m| m.original == original && m.replacement == replacement);
        found
            .unwrap_or_else(|| panic!("{original} -> {replacement}: {:#?}", self.mutants))
            .id
    }

    async fn open(&self, options: Options) -> Result<Session, SessionError> {
        let stop = CancellationToken::new();
        let (p, r, s) = (&self.project, &self.runner, &self.sandbox);
        Session::start(p, r, s, &self.instrumented, options, &stop).await
    }

    /// As Chaos does before each job.
    fn put_back(&self) {
        self.sandbox.states().put_back_loaded().unwrap();
    }

    fn copy(&self, name: &str) -> PathBuf {
        self.sandbox.path_of(&self.project.copy_root).join(name)
    }

    async fn start(&self) -> (Session, FirstRun) {
        let mut session = self.open(Options::default()).await.unwrap();
        let stop = CancellationToken::new();
        let first = session.first_run(None, &stop).await.unwrap();
        (session, first)
    }
}

fn lay_out(repo: &Path, form: &str, files: &[(&str, &str)]) {
    let usual = [("src/price.ts", PRICE)];
    let of_form = FORMS.iter().find(|(name, _)| *name == form).unwrap().1;
    for (name, text) in usual.iter().chain(of_form).chain(files) {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    common::link_jest(30, &repo.join("node_modules"));
}

fn all(first: &FirstRun) -> Vec<TestId> {
    let passed = first.tests.iter().filter(|t| t.state == State::Passed);
    passed.map(|t| t.id.clone()).collect()
}

/// The tests with these names.
fn named(first: &FirstRun, names: &[&str]) -> Vec<TestId> {
    let wanted = |id: &&TestId| names.contains(&id.names.join("/").as_str());
    let ids = first.tests.iter().map(|t| &t.id);
    ids.filter(wanted).cloned().collect()
}

async fn run(s: &mut Session, id: Option<u32>, tests: &[TestId]) -> JobEnd {
    s.run(id, tests, LIMIT, &CancellationToken::new()).await
}

/// What ran, whether it decides about the mutant or not.
async fn done(s: &mut Session, id: Option<u32>, tests: &[TestId]) -> JobResult {
    match run(s, id, tests).await {
        JobEnd::Done(result) | JobEnd::Undecided(result) => result,
        other => panic!("{other:#?}"),
    }
}

fn names(result: &JobResult) -> Vec<String> {
    let tests = result.tests.iter();
    tests.map(|t| format!("{:?} {}", t.state, t.id)).collect()
}

fn reached<'a>(first: &'a FirstRun, name: &str) -> &'a [u32] {
    let found = first.tests.iter().find(|t| t.id.names.join("/") == name);
    &found
        .unwrap_or_else(|| panic!("{name}: {first:#?}"))
        .reached
}

#[tokio::test]
async fn first_run_tells_what_each_test_reaches() {
    let source = r#"
import { afterAll, beforeEach, describe, expect, test } from "@jest/globals";
import { net, rate, total } from "../src/price";
test("totals", () => { expect(total(1, 2)).toBe(3); });
test("nothing", () => {});
test.skip("skipped", () => {});
test.todo("later");
describe("with a hook", () => {
  beforeEach(() => { net(3); });
  test("hooked", () => { expect(rate).toBe(12); });
});
"#;
    for (form, _) in FORMS {
        let files = [
            ("tests/price.test.ts", source),
            (
                "tests/other.test.ts",
                "import { test } from '@jest/globals'; test('other', () => {});",
            ),
        ];
        let world = World::new(form, &files).await;
        let (session, first) = world.start().await;
        let (rate, total) = (
            world.mutant("10 + 2", "10 - 2"),
            world.mutant("a + b", "a - b"),
        );
        let net = world.mutant("a - 1", "a + 1");
        assert_eq!(first.files.len(), 1, "{form}: {first:#?}");
        assert_eq!(first.files[0].file, Path::new("tests/price.test.ts"));
        assert_eq!(first.files[0].tokens, [TOKEN]);
        assert!(first.files[0].loading.contains(&rate));
        assert!(!first.files[0].loading.contains(&total));
        assert!(reached(&first, "totals").contains(&total));
        assert!(!reached(&first, "totals").contains(&rate));
        assert!(reached(&first, "nothing").is_empty());
        assert!(reached(&first, "with a hook/hooked").contains(&net));
        let states: Vec<_> = first.tests.iter().map(|t| t.state).collect();
        use State::{Passed, Skipped};
        assert_eq!(states, [Passed, Passed, Skipped, Skipped, Passed]);
        assert_eq!((first.errors.len(), first.unhandled.len()), (0, 0));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn only_the_chosen_tests_run() {
    let source = r#"
import { total } from "../src/price";
test("adds", () => { expect(total(1, 1)).toBe(2); });
test("same", () => { total(1, 1); });
test("same", () => { expect(total(1, 1)).toBe(2); });
describe("outer", () => {
  describe("adds", () => { test("adds", () => { expect(total(1, 1)).toBe(2); }); });
});
describe.each([1, 2])("each %i", (n) => {
  test.each([1, 2])("plus %i", (m) => { expect(total(n, m)).toBe(n + m); });
});
test("$^.*+?()[]{}|\\ > 'q' \"d\" ` \n next line é 😀", () => { expect(total(1, 1)).toBe(2); });
test(`at ${process.hrtime.bigint()}`, () => { expect(total(1, 1)).toBe(2); });
test.concurrent("one", async () => { expect(total(1, 1)).toBe(2); });
test.concurrent("two", async () => { expect(total(1, 1)).toBe(2); });
"#;
    let world = World::new("babel", &[("tests/price.test.ts", source)]).await;
    let (mut session, first) = world.start().await;
    let total = world.mutant("a + b", "a - b");
    let rate = world.mutant("10 + 2", "10 - 2");
    assert_eq!(first.tests.len(), 12);
    for test in &first.tests {
        assert_eq!(test.state, State::Passed, "{}", test.id);
        assert!(test.reached.contains(&total), "{}", test.id);
        // By its place, and by its names for a mutant that is on while the file loads. The name
        // with the time in it is another one each time.
        for id in [None, Some(rate)] {
            let timed = test.id.names[0].starts_with("at ");
            if id.is_some() && timed {
                continue;
            }
            let result = done(&mut session, id, std::slice::from_ref(&test.id)).await;
            let mut ran: Vec<_> = result.tests.iter().map(|t| t.id.task.clone()).collect();
            if id.is_some() {
                ran.retain(|task| *task != first.tests[9].id.task);
            }
            assert_eq!(ran, std::slice::from_ref(&test.id.task));
        }
    }
    let second = first.tests[2].id.clone();
    assert_eq!((second.names.join(""), second.nth), ("same".into(), 1));
    let result = done(&mut session, Some(total), &[second]).await;
    assert_eq!(names(&result), ["Failed tests/price.test.ts > same (2)"]);
    let first_same = first.tests[1].id.clone();
    let result = done(&mut session, Some(total), &[first_same]).await;
    assert_eq!(result.failure(), None);
    assert!(result.reached);
    session.close().await.unwrap();
}

#[tokio::test]
async fn each_test_can_have_a_mutant_of_its_own() {
    let source = r#"
import { net, total } from "../src/price";
test("none", () => { expect(total(1, 2)).toBe(3); expect(net(3)).toBe(2); });
test("total", () => { expect(net(3)).toBe(2); expect(total(1, 2)).toBe(3); });
test("net", () => { expect(total(1, 2)).toBe(3); expect(net(3)).toBe(2); });
"#;
    let world = World::new("babel", &[("tests/price.test.ts", source)]).await;
    let (mut session, first) = world.start().await;
    let total = world.mutant("a + b", "a - b");
    let net = world.mutant("a - 1", "a + 1");
    session.stop_at_first(false);
    let stop = CancellationToken::new();
    let each = [0, total, net];
    let end = session.run_each(&all(&first), &each, LIMIT, &stop).await;
    let (JobEnd::Done(result) | JobEnd::Undecided(result)) = end else {
        panic!("{end:#?}");
    };
    let states: Vec<_> = result.tests.iter().map(|t| t.state).collect();
    assert_eq!(states, [State::Passed, State::Failed, State::Failed]);
    assert!(result.tests[1].message.contains("-1"), "{result:#?}");
    assert!(result.tests[2].message.contains('4'), "{result:#?}");
    let result = done(&mut session, None, &all(&first)).await;
    assert_eq!(result.failure(), None);
    session.close().await.unwrap();
}

#[tokio::test]
async fn nothing_of_one_mutant_is_there_for_the_next() {
    let source = r#"
import fs from "node:fs";
import os from "node:os";
import { net, rate, total } from "../src/price";
const left = globalThis as any;
left.count = (left.count ?? 0) + 1;
process.env.SEEN = `${process.env.SEEN ?? ""}x`;
const temporary = `${os.tmpdir()}/left.txt`;
const wasThere = fs.existsSync(temporary);
test("finds nothing of an earlier run", () => {
  expect([left.count, process.env.SEEN, wasThere]).toEqual([1, "x", false]);
  expect((fs as any).left).toBeUndefined();
  expect((process as any).left).toBeUndefined();
  expect(jest.isMockFunction(fs.readFileSync)).toBe(false);
  expect(Date.now()).toBeGreaterThan(1e12);
});
test("totals", () => {
  jest.useFakeTimers({ now: 0 });
  jest.spyOn(fs, "readFileSync");
  (fs as any).left = (process as any).left = 1;
  fs.writeFileSync(temporary, "");
  setInterval(() => {}, 10);
  expect(total(1, 2)).toBe(3);
  expect(rate).toBe(12);
  expect(net(1)).toBe(0);
});
"#;
    for form in ["ts-jest", "esm"] {
        let globals = "import { expect, jest, test } from '@jest/globals';\n";
        let files = [("tests/price.test.ts", &*format!("{globals}{source}"))];
        let world = World::new(form, &files).await;
        let (mut session, first) = world.start().await;
        assert_eq!(all(&first).len(), 2, "{form}: {first:#?}");
        let total = world.mutant("a + b", "a - b");
        let rate = world.mutant("10 + 2", "10 - 2");
        let mut seen = Vec::new();
        for id in [Some(total), Some(rate), None, Some(rate), Some(total), None] {
            let result = done(&mut session, id, &all(&first)).await;
            seen.push(names(&result));
        }
        for (at, seen) in seen.iter().enumerate() {
            let last = if at % 3 == 2 { "Passed" } else { "Failed" };
            assert!(seen[0].starts_with("Passed"), "{form}, {at}: {seen:?}");
            assert!(seen[1].starts_with(last), "{form}, {at}: {seen:?}");
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_hang_ends_the_job_and_the_next_one_runs() {
    let source = r#"
import { net, total } from "../src/price";
test("first", () => { expect(total(1, 2)).toBe(3); });
test("loops", () => { while (net(1) !== 0) {} });
test("sleeps", () => net(1) === 0 ? undefined : new Promise(() => {}), 1e9);
"#;
    let world = World::new("babel", &[("tests/price.test.ts", source)]).await;
    let (mut session, first) = world.start().await;
    let net = world.mutant("a - 1", "a + 1");
    let stop = CancellationToken::new();
    for name in ["loops", "sleeps"] {
        let limit = Duration::from_secs(4);
        let tests = named(&first, &["first", name]);
        let end = session.run(Some(net), &tests, limit, &stop).await;
        let JobEnd::TimedOut { finished, met } = end else {
            panic!("{end:?}");
        };
        assert_eq!((finished.len(), met), (1, true));
        assert_eq!(session.node(), None);
        let next = done(&mut session, None, &all(&first)).await;
        assert_eq!((names(&next).len(), next.failure()), (3, None));
    }
    session.close().await.unwrap();
    let cache = world.repo.parent().unwrap().join(".cache");
    assert_eq!(running_with(&cache), Vec::<String>::new());
}

/// The processes that have this folder in their command or environment.
fn running_with(folder: &Path) -> Vec<String> {
    let wanted = folder.to_str().unwrap();
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let read = |name: &str| fs::read(entry.path().join(name)).unwrap_or_default();
        let command = String::from_utf8_lossy(&read("cmdline")).replace('\0', " ");
        if command.contains(wanted) || String::from_utf8_lossy(&read("environ")).contains(wanted) {
            found.push(command);
        }
    }
    found
}

#[tokio::test]
async fn what_ends_or_outlives_its_process_is_noticed() {
    let source = r#"
import { spawn } from "node:child_process";
import { net, rate, total } from "../src/price";
test("first", () => {});
test("is killed", () => { if (total(1, 2) !== 3) process.kill(process.pid, "SIGKILL"); });
test("leaves", () => { if (rate !== 12) process.exit(0); });
test("leaves one", () => {
  net(1);
  spawn("sleep", ["600"], { detached: true, stdio: "ignore" }).unref();
});
"#;
    let world = World::new("babel", &[("tests/price.test.ts", source)]).await;
    let (mut session, first) = world.start().await;
    let killed = named(&first, &["first", "is killed"]);
    let end = run(&mut session, Some(world.mutant("a + b", "a - b")), &killed).await;
    assert_eq!(
        end.signal(),
        Some(Signal::Number(libc::SIGKILL)),
        "{end:#?}"
    );
    // No test has passed here, so this is no survivor, also when that is the only test file and
    // plain jest ends with 0 by it.
    let rate = world.mutant("10 + 2", "10 - 2");
    let result = done(&mut session, Some(rate), &all(&first)).await;
    let failure = result.failure().unwrap();
    assert!(failure.contains("ended before its tests did"), "{failure}");
    assert!(result.reached);

    let cache = world.repo.parent().unwrap().join(".cache");
    let sleeping = || {
        let all = running_with(&cache).into_iter();
        all.filter(|command| command.starts_with("sleep")).count()
    };
    let before = sleeping();
    let leaves = named(&first, &["leaves one"]);
    let net = world.mutant("a - 1", "a + 1");
    assert_eq!(done(&mut session, Some(net), &leaves).await.failure(), None);
    assert_eq!(sleeping(), before);
    session.close().await.unwrap();
    assert_eq!(sleeping(), 0);
}

#[tokio::test]
async fn the_settings_of_the_project_stay() {
    let files = [
        (
            "tsconfig.json",
            r#"{"compilerOptions": {"target": "es2022", "module": "commonjs", "esModuleInterop": true, "paths": {"@/*": ["./src/*"]}, "ignoreDeprecations": "6.0"}}"#,
        ),
        (
            "jest.config.js",
            "const project = {
               preset: 'ts-jest', setupFiles: ['./first.ts'], setupFilesAfterEnv: ['./setup.ts'],
               moduleNameMapper: { '^@/(.*)$': '<rootDir>/src/$1' }, globals: { FROM: 'config' },
             };
             module.exports = {
               globalSetup: './up.ts', globalTeardown: './down.ts', testTimeout: 3000,
               projects: [
                 { ...project, displayName: 'dom', testEnvironment: 'jsdom' },
                 { ...project, displayName: 'own', testEnvironment: './env.js' },
               ],
             };",
        ),
        ("first.ts", "(globalThis as any).first = 1;"),
        ("setup.ts", "beforeEach(() => { (globalThis as any).ready = true; });"),
        (
            "up.ts",
            "import fs from 'node:fs';
             export default () => { fs.appendFileSync('global.txt', 'up '); process.env.UP = '42'; };",
        ),
        (
            "down.ts",
            "import fs from 'node:fs'; export default () => { fs.appendFileSync('global.txt', 'down'); };",
        ),
        (
            "env.js",
            "const { TestEnvironment } = require('jest-environment-node');
             module.exports = class extends TestEnvironment {
               async setup() { await super.setup(); this.global.document = 'own'; }
             };",
        ),
        (
            "tests/price.test.ts",
            r#"
import { net, total } from "@/price";
declare const FROM: string;
let tries = 0;
jest.retryTimes(2);
test("has it all", () => {
  const all = globalThis as any;
  const wrong: string = 5 as any;
  expect([all.first, all.ready, FROM, process.env.UP, wrong]).toEqual([1, true, "config", "42", 5]);
  expect(process.env.JEST_WORKER_ID).toBe("3");
  expect(typeof document).toBe(total(1, 2) === 3 ? (all.window ? "object" : "string") : "");
});
test.failing("is expected to fail", () => { expect(total(1, 2)).toBe(-1); });
test("passes the third time", () => { tries++; net(1); expect(tries).toBe(3); });
afterEach(() => { net(2); });
afterAll(() => { total(2, 2); });
"#,
        ),
    ];
    let world = World::new("ts-jest", &files).await;
    let options = Options {
        worker: 2,
        ..Options::default()
    };
    let mut session = world.open(options).await.unwrap();
    let stop = CancellationToken::new();
    let first = session.first_run(None, &stop).await.unwrap();
    assert_eq!(all(&first).len(), 6, "{first:#?}");
    assert!(first.global_setup);
    let net = world.mutant("a - 1", "a + 1");
    let total = world.mutant("a + b", "a - b");
    assert!(reached(&first, "has it all").contains(&net));
    assert!(first.files[0].loading.contains(&total));
    for (name, state) in [
        ("has it all", State::Failed),
        ("is expected to fail", State::Failed),
        ("passes the third time", State::Passed),
    ] {
        let result = done(&mut session, Some(total), &named(&first, &[name])[..1]).await;
        assert_eq!(result.tests[0].state, state, "{name}: {result:#?}");
    }
    session.close().await.unwrap();
    // Once, however many runs there were.
    let log = fs::read_to_string(world.copy("global.txt")).unwrap();
    assert_eq!(log, "up down");
    for name in ["global.txt", "tests/__snapshots__"] {
        assert!(!world.repo.join(name).exists());
    }
}

#[tokio::test]
async fn an_error_that_nothing_catches_fails_the_run() {
    let source = r#"
import { net, total } from "../src/price";
test("rejects", async () => {
  if (total(1, 2) !== 3) Promise.reject(new Error("new"));
  await new Promise((done) => setTimeout(done, 10));
});
test("throws later", async () => {
  if (total(1, 2) !== 3) setTimeout(() => { throw new Error("later"); }, 1);
  await new Promise((done) => setTimeout(done, 30));
});
describe("group", () => {
  afterAll(() => { if (net(2) !== 1) throw new Error("hook"); });
  test("grouped", () => {});
});
"#;
    let world = World::new("babel", &[("tests/price.test.ts", source)]).await;
    let (mut session, first) = world.start().await;
    assert_eq!((first.errors.len(), first.unhandled.len()), (0, 0));
    let total = world.mutant("a + b", "a - b");
    let net = world.mutant("a - 1", "a + 1");
    for (name, text) in [("rejects", "new"), ("throws later", "later")] {
        let result = done(&mut session, Some(total), &named(&first, &[name])).await;
        let failure = result.failure().unwrap_or_default();
        assert!(failure.contains(text), "{name}: {result:#?}");
    }
    assert!(first.files[0].loading.contains(&net));
    let group = named(&first, &["group/grouped"]);
    let result = done(&mut session, Some(net), &group).await;
    assert!(result.failure().unwrap().contains("hook"), "{result:#?}");
    session.close().await.unwrap();
}

#[tokio::test]
async fn what_chaos_does_not_know_is_left_out_and_said() {
    let files = [
        (
            "jest.config.js",
            "module.exports = { projects: [
               { displayName: 'one', testMatch: ['**/tests/*.test.ts'] },
               { displayName: 'two', testMatch: ['**/tests/*.test.ts'], runner: './own-runner.js' },
               { displayName: 'three', testMatch: ['**/tests/*.test.ts'], runner: './lint.js' },
               { displayName: 'four', testMatch: ['**/tests/*.test.ts'], testRunner: './old.js' },
             ] };",
        ),
        (
            "own-runner.js",
            "const { default: Runner } = require('jest-runner');
             module.exports = class extends Runner { isSerial = true; };",
        ),
        ("lint.js", "module.exports = class { runTests() {} };"),
        ("old.js", "module.exports = () => {};"),
        (
            "tests/price.test.ts",
            "import { total } from '../src/price'; test('adds', () => { expect(total(1, 2)).toBe(3); });",
        ),
    ];
    let world = World::new("babel", &files).await;
    let (session, first) = world.start().await;
    let ids: Vec<_> = all(&first).iter().map(ToString::to_string).collect();
    let file = "tests/price.test.ts > adds";
    assert_eq!(ids, [format!("[one] {file}"), format!("[two] {file}")]);
    assert_eq!(first.notes.len(), 2, "{:?}", first.notes);
    for note in [
        "1 test file of the jest project \"three\" left out: they use the runner lint.js, which \
         Chaos does not know.",
        "1 test file of the jest project \"four\" left out: they use the test runner old.js, which \
         Chaos does not know.",
    ] {
        assert!(first.notes.iter().any(|n| n == note), "{:?}", first.notes);
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_project_that_does_not_load_is_told() {
    let test = (
        "tests/a.test.ts",
        "import '../src/price'; test('a', () => {});",
    );
    for (config, text) in [
        ("throw new Error('no config');", "no config"),
        ("process.exit(3);", "exit status: 3"),
        (
            "module.exports = { preset: 'not-there' };",
            "jest could not load the project",
        ),
    ] {
        let world = World::new("babel", &[("jest.config.js", config), test]).await;
        let error = world.open(Options::default()).await.err().unwrap();
        assert!(error.to_string().contains(text), "{error}");
    }
    let files = [
        (
            "jest.config.js",
            "module.exports = { globalSetup: './global.js' };",
        ),
        (
            "global.js",
            "module.exports = () => { throw new Error('no setup'); };",
        ),
        test,
    ];
    let world = World::new("babel", &files).await;
    let mut session = world.open(Options::default()).await.unwrap();
    let stop = CancellationToken::new();
    let first = session.first_run(None, &stop).await.unwrap();
    let text = format!("{:?}", first.unhandled);
    assert!(text.contains("no setup"), "{first:#?}");
}

#[tokio::test]
async fn a_few_others_run_too_and_cannot_spoil_the_first_run() {
    let hidden = "const { load } = require('loads-all'); test('hidden', () => { load(); });";
    let files = [
        ("node_modules/loads-all/package.json", r#"{"main": "i.js"}"#),
        (
            "node_modules/loads-all/i.js",
            "exports.load = () => require(process.cwd() + '/src/' + 'price.ts');",
        ),
        ("tests/broken.test.ts", "throw new Error('broken');"),
        (
            "tests/context.test.ts",
            "const vm = require('node:vm'); test('a', () => { vm; '../src/price.ts'; });",
        ),
        (
            "tests/ends.test.ts",
            "test('a', () => { process.kill(process.pid, 'SIGKILL'); });",
        ),
        (
            "tests/fails.test.ts",
            "test('a', () => { throw new Error('a'); });",
        ),
        ("tests/hangs.test.ts", "test('a', () => { for (;;) {} });"),
        ("tests/hidden.test.ts", hidden),
        ("tests/plain.test.ts", "test('a', () => {});"),
        (
            "tests/user.test.ts",
            "import { total } from '../src/price'; test('user', () => { total(1, 2); });",
        ),
    ];
    let world = World::new("babel", &files).await;
    let mut session = world.open(Options::default()).await.unwrap();
    session.limit_extra_files(Duration::from_secs(24));
    let stop = CancellationToken::new();
    let first = session.first_run(None, &stop).await.unwrap();
    let ran: Vec<_> = first.files.iter().map(|file| file.file.clone()).collect();
    assert_eq!(
        ran,
        ["tests/user.test.ts", "tests/hidden.test.ts"].map(PathBuf::from)
    );
    assert_eq!((first.errors.len(), first.unhandled.len()), (0, 0));
    assert!(first.tests.iter().all(|test| test.state == State::Passed));
    let is_said = |text: &str| first.notes.iter().any(|note| note.contains(text));
    assert!(is_said("runs code in a context of its own"), "{first:#?}");
    assert!(is_said("ran only to see whether"), "{first:#?}");
    let chosen = [
        PathBuf::from("tests/plain.test.ts"),
        "tests/none.test.ts".into(),
    ];
    let first = session.first_run(Some(&chosen), &stop).await.unwrap();
    assert_eq!(first.files.len(), 1);
    assert_eq!(first.notes, ["jest has no test file tests/none.test.ts."]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_mock_is_no_copy_of_the_file() {
    let made = "jest.mock('../src/price', () => ({ total: () => 7 }));
                import { total } from '../src/price';
                test('made', () => { expect(total(1, 2)).toBe(7); });";
    let stored = "jest.mock('../src/price'); import { total } from '../src/price';
                  test('stored', () => { expect(total(1, 2)).toBe(8); });";
    let built = format!("{made} test('b', () => {{ require('../dist/price.js'); }});");
    let mut files = vec![
        ("src/__mocks__/price.ts", "export const total = () => 8;"),
        ("tests/made.test.ts", made),
        ("tests/stored.test.ts", stored),
    ];
    let (session, first) = World::new("babel", &files).await.start().await;
    assert_eq!(first.others, [] as [&Path; 0]);
    assert!(first.files.iter().all(|file| file.tokens.is_empty()));
    assert!(first.tests.iter().all(|test| test.state == State::Passed));
    session.close().await.unwrap();

    files.push(("dist/price.js", "exports.other = 1;"));
    files.push(("tests/built.test.ts", &built));
    let (session, first) = World::new("babel", &files).await.start().await;
    assert_eq!(first.others, [Path::new("dist/price.js")]);
    session.close().await.unwrap();
}

/// While nothing changes in the copy, a file is compiled once for the whole session. After a
/// change it is compiled again in that run, and what was there before counts again after that.
#[tokio::test]
async fn nothing_is_compiled_again_while_the_copy_stays_as_it_is() {
    let outside = TempDir::new().unwrap();
    let log = outside.path().join("log");
    let transformer = format!(
        "const babel = require('babel-jest').default.createTransformer();
         const fs = require('node:fs');
         exports.process = (text, file, options) => {{
           fs.appendFileSync({log:?}, file.split('/').pop() + ' ');
           return babel.process(text, file, options);
         }};"
    );
    let files = [
        (
            "jest.config.js",
            "module.exports = { transform: { '\\\\.ts$': './own.js' } };",
        ),
        ("own.js", &*transformer),
        ("src/late.ts", "export const late = 1;"),
        (
            "tests/price.test.ts",
            "import fs from 'node:fs'; import { total } from '../src/price';
             test('a', () => { if (total(1, 2) !== 3) fs.writeFileSync('new.txt', '');
               expect(require('../src/late').late).toBe(1); });",
        ),
    ];
    let world = World::new("babel", &files).await;
    let mut session = world.open(Options::default()).await.unwrap();
    world.sandbox.states().note_loaded().unwrap();
    let stop = CancellationToken::new();
    let first = session.first_run(None, &stop).await.unwrap();
    let compiled = fs::read_to_string(&log).unwrap();
    assert_eq!(compiled, "price.test.ts price.ts late.ts ");
    let writes = world.mutant("a + b", "a - b");
    let reads = world.mutant("a - 1", "a + 1");
    let mut compiled = Vec::new();
    for id in [reads, writes, writes, reads] {
        world.put_back();
        fs::write(&log, "").unwrap();
        let result = done(&mut session, Some(id), &all(&first)).await;
        assert_eq!(result.failure(), None);
        compiled.push(fs::read_to_string(&log).unwrap());
    }
    assert_eq!(compiled, ["", "late.ts ", "late.ts ", ""]);
    session.close().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_test_that_crashes_leaves_no_dump() {
    let test = "import { readFileSync } from 'node:fs';
                import { execFileSync } from 'node:child_process';
                import { total } from '../src/price';
                const soft = (text: string) => /Max core file size +(\\S+)/.exec(text)![1];
                test('a', () => { expect(total(1, 2)).toBe(3);
                  expect(soft(readFileSync('/proc/self/limits', 'utf8'))).toBe('1');
                  const child = execFileSync('cat', ['/proc/self/limits'], { encoding: 'utf8' });
                  expect(soft(child)).toBe('1'); });";
    let world = World::new("babel", &[("tests/price.test.ts", test)]).await;
    let (session, first) = world.start().await;
    assert_eq!(first.tests[0].state, State::Passed, "{first:#?}");
    session.close().await.unwrap();
}

#[tokio::test]
async fn links_in_the_temporary_folder_lead_to_nothing_that_is_deleted() {
    let outside = TempDir::new().unwrap();
    let own = outside.path().join("own.txt");
    fs::write(&own, "own").unwrap();
    let test = format!(
        "import fs from 'node:fs'; import os from 'node:os'; import {{ total }} from '../src/price';
         test('a', () => {{ const at = os.tmpdir() + '/link'; expect(fs.existsSync(at)).toBe(false);
           fs.symlinkSync({:?}, at); expect(total(1, 2)).toBe(3); }});",
        outside.path()
    );
    let world = World::new("babel", &[("tests/price.test.ts", &*test)]).await;
    let (mut session, first) = world.start().await;
    let id = world.mutant("a + b", "a - b");
    for id in [Some(id), None, None] {
        let result = done(&mut session, id, &all(&first)).await;
        assert_eq!(result.failure().is_some(), id.is_some(), "{result:#?}");
        assert_eq!(fs::read_to_string(&own).unwrap(), "own");
    }
    session.close().await.unwrap();
    drop(world);
    assert!(own.exists());
}

/// The config makes a link to a folder of the user, and something new appears there later.
#[tokio::test]
async fn what_appears_behind_a_link_of_the_config_stays() {
    let outside = TempDir::new().unwrap();
    let config = format!(
        "const at = require('node:os').tmpdir() + '/link';
         const fs = require('node:fs');
         if (!fs.existsSync(at)) fs.symlinkSync({:?}, at);
         module.exports = {{}};",
        outside.path()
    );
    let test = "import { total } from '../src/price';
                test('a', () => { expect(total(1, 2)).toBe(3); });";
    let files = [("jest.config.js", &*config), ("tests/price.test.ts", test)];
    let world = World::new("babel", &files).await;
    let (mut session, first) = world.start().await;
    let own = outside.path().join("sub/mine.txt");
    fs::create_dir(own.parent().unwrap()).unwrap();
    fs::write(&own, "mine").unwrap();
    let id = world.mutant("a + b", "a - b");
    for id in [Some(id), None] {
        let result = done(&mut session, id, &all(&first)).await;
        assert_eq!(result.failure().is_some(), id.is_some(), "{result:#?}");
        assert!(own.exists());
    }
    session.close().await.unwrap();
    drop(world);
    assert!(own.exists());
}

#[tokio::test]
async fn a_file_that_loads_the_audited_one_for_every_test_is_found() {
    // A custom environment runs around the scope of the tests, and a setup file inside of it.
    let files = [
        (
            "jest.config.js",
            "module.exports = { testEnvironment: './env.ts' };",
        ),
        (
            "env.ts",
            "import { TestEnvironment } from 'jest-environment-node'; import { rate } from './src/price';
             export default class extends TestEnvironment {
               async setup() { await super.setup(); this.global.rate = rate; }
             }",
        ),
        (
            "tests/a.test.ts",
            "test('a', () => { expect((globalThis as any).rate).toBe(12); });",
        ),
    ];
    let world = World::new("babel", &files).await;
    let (mut session, first) = world.start().await;
    let rate = world.mutant("10 + 2", "10 - 2");
    assert_eq!(first.files[0].tokens, [TOKEN]);
    assert!(first.files[0].loading.contains(&rate), "{first:#?}");
    let result = done(&mut session, Some(rate), &all(&first)).await;
    assert_eq!(result.tests[0].state, State::Failed);
    assert!(result.reached);
    session.close().await.unwrap();
}

/// One of `jest_cases.txt`.
#[derive(Clone)]
struct Case {
    name: String,
    forms: Vec<String>,
    limit: Duration,
    repeat: usize,
    /// What to replace and with what.
    mutants: Vec<(String, String)>,
    files: Vec<(String, String)>,
}

impl Case {
    fn all() -> Vec<Case> {
        let text = include_str!("projects/typescript/jest_cases.txt").replace("PORT,", "45690,");
        let mut cases: Vec<Case> = Vec::new();
        for line in text.lines().skip_while(|line| !line.starts_with("=== ")) {
            if let Some(name) = line.strip_prefix("=== ") {
                cases.push(Case {
                    name: name.to_string(),
                    forms: vec!["babel".to_string()],
                    limit: LIMIT,
                    repeat: 1,
                    mutants: Vec::new(),
                    files: Vec::new(),
                });
                continue;
            }
            let case = cases.last_mut().unwrap();
            if let Some(path) = line.strip_prefix("--- ") {
                case.files.push((path.to_string(), String::new()));
            } else if let Some((_, text)) = case.files.last_mut() {
                text.push_str(line);
                text.push('\n');
            } else if let Some(change) = line.strip_prefix("mutant: ") {
                let (from, to) = change.split_once(" => ").unwrap();
                case.mutants.push((from.to_string(), to.to_string()));
            } else if let Some(forms) = line.strip_prefix("forms: ") {
                case.forms = forms.split(' ').map(str::to_string).collect();
            } else if let Some(seconds) = line.strip_prefix("limit: ") {
                case.limit = Duration::from_secs(seconds.parse().unwrap());
            } else if let Some(times) = line.strip_prefix("repeat: ") {
                case.repeat = times.parse().unwrap();
            }
        }
        cases
    }
}

/// Whether the `test` script fails on a copy of the project that was never tested, with the
/// mutant typed into the file. It also fails when it ends with 0 and says nothing about any test:
/// jest does that when a test ends its process, or breaks what jest reports a failure with.
async fn plain_fails(world: &World, form: &str, case: &Case, id: Option<u32>) -> bool {
    let tmp = tempfile::Builder::new()
        .prefix("p")
        .tempdir_in("/tmp")
        .unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let repo = base.join("repo");
    let files: Vec<_> = (case.files.iter())
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    lay_out(&repo, form, &files);
    if let Some(id) = id {
        let mutant = world.mutants.iter().find(|mutant| mutant.id == id).unwrap();
        let file = repo.join("src/price.ts");
        let mut source = fs::read_to_string(&file).unwrap();
        source.replace_range(mutant.span.start..mutant.span.end, mutant.code());
        fs::write(&file, source).unwrap();
    }
    let json = fs::read_to_string(repo.join("package.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let script = json["scripts"]["test"].as_str().unwrap();
    let cache = base.join(".cache");
    let script = format!(
        "{script} --maxWorkers=2 --no-watchman --cacheDirectory={}",
        cache.display()
    );
    let path = std::env::var("PATH").unwrap();
    let path = format!("{}:{path}", repo.join("node_modules/.bin").display());
    fs::create_dir(base.join("t")).unwrap();
    let mut command = tokio::process::Command::new("sh");
    command
        .args(["-c", &script])
        .current_dir(&repo)
        .env("PATH", path)
        .env("TMPDIR", base.join("t"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(fs::File::create(base.join("said")).unwrap())
        .process_group(0);
    let mut plain = command.spawn().unwrap();
    let group = plain.id().unwrap() as libc::pid_t;
    let ended = tokio::time::timeout(case.limit * 2, plain.wait()).await;
    // What its tests have started stays in its group.
    unsafe { libc::kill(-group, libc::SIGKILL) };
    let _ = plain.wait().await;
    let passes = ended.is_ok_and(|status| status.unwrap().success());
    let said = fs::read(base.join("said")).unwrap();
    let has_result = String::from_utf8_lossy(&said).contains("Tests: ");
    if passes && !has_result {
        eprintln!(
            "{form}, {}: plain jest ends with 0 and no result",
            case.name
        );
    }
    !(passes && has_result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Killed,
    Survived,
    NotDecided,
    /// The session could not run it.
    Error,
}

/// `off` says that no mutant was on.
fn verdict(end: &JobEnd, off: bool, what: &str) -> Verdict {
    match end {
        JobEnd::Done(result) | JobEnd::Undecided(result) if result.failure().is_some() => {
            if result.reached || off {
                Verdict::Killed
            } else {
                Verdict::NotDecided
            }
        }
        JobEnd::Died { .. } | JobEnd::TimedOut { .. } => Verdict::Killed,
        JobEnd::Done(_) => Verdict::Survived,
        JobEnd::Undecided(_) => Verdict::NotDecided,
        JobEnd::Cut | JobEnd::Stopped { .. } | JobEnd::Failed { .. } => {
            eprintln!("{what}: {end:?}");
            Verdict::Error
        }
    }
}

/// Decides about a mutant as an audit has to.
async fn decide(
    world: &World,
    session: &mut Session,
    first: &FirstRun,
    (id, limit): (u32, Duration),
    what: &str,
) -> Verdict {
    let stop = CancellationToken::new();
    let plan = first.plan(id);
    if plan.whole.is_empty() {
        return Verdict::Survived;
    }
    let options = Options {
        active_from_start: if plan.from_start { id } else { 0 },
        state: u32::from(first.global_setup),
        ..Options::default()
    };
    if !plan.from_start && !first.global_setup {
        for tests in [&plan.reaching, &plan.whole] {
            world.put_back();
            let end = session.run(Some(id), tests, limit, &stop).await;
            match verdict(&end, false, what) {
                Verdict::Killed => {
                    // These tests may fail on their own.
                    world.put_back();
                    let off = session.run(None, tests, limit, &stop).await;
                    if verdict(&off, true, what) == Verdict::Survived {
                        return Verdict::Killed;
                    }
                }
                found @ (Verdict::Survived | Verdict::Error) => return found,
                Verdict::NotDecided => {}
            }
        }
        return Verdict::NotDecided;
    }
    world.put_back();
    let mut fresh = world.open(options).await.unwrap();
    fresh.know(first);
    fresh.only_one();
    let end = fresh.run(Some(id), &plan.whole, limit, &stop).await;
    fresh.close().await.unwrap();
    verdict(&end, false, what)
}

/// Runs all of `jest_cases.txt`, or those named in `CHAOS_CASES`, and compares each outcome.
#[tokio::test]
async fn a_run_is_as_plain_jest_with_the_change_typed_in() {
    let only = std::env::var("CHAOS_CASES").ok();
    let mut wrong = Vec::new();
    let mut differs = |text: String| {
        eprintln!("DIFFERS {text}");
        wrong.push(text);
    };
    let mut compared = 0;
    for case in Case::all() {
        if (only.as_ref()).is_some_and(|only| !only.split(',').any(|name| name == case.name)) {
            continue;
        }
        for form in &case.forms {
            let files: Vec<_> = (case.files.iter())
                .map(|(name, text)| (name.as_str(), text.as_str()))
                .collect();
            let world = World::new(form, &files).await;
            let what = format!("{form}, {}", case.name);
            eprintln!("{what}");
            let red = plain_fails(&world, form, &case, None).await;
            let mut session = match world.open(Options::default()).await {
                Ok(session) => session,
                Err(error) => {
                    differs(format!("{what}: {error}"));
                    continue;
                }
            };
            let stop = CancellationToken::new();
            session.set_up(&stop).await.unwrap();
            world.sandbox.states().note_loaded().unwrap();
            let first = match session.first_run(None, &stop).await {
                Ok(first) => first,
                Err(error) => {
                    differs(format!("{what}: {error}"));
                    continue;
                }
            };
            let failed = first.tests.iter().any(|test| test.state == State::Failed);
            let is_red = failed || !first.errors.is_empty() || !first.unhandled.is_empty();
            if red != is_red {
                differs(format!(
                    "{what}: without a mutant plain jest fails: {red}, {first:#?}"
                ));
            }
            if is_red {
                // Nothing can be compared then, so the case is no good.
                differs(format!("{what}: fails without a mutant, {first:#?}"));
                continue;
            }
            let mut plain = std::collections::HashMap::new();
            let changes = case.mutants.iter().cycle();
            for change in changes.take(case.mutants.len() * case.repeat) {
                let what = format!("{what}, {} => {}", change.0, change.1);
                let id = world.mutant(&change.0, &change.1);
                let found = decide(&world, &mut session, &first, (id, case.limit), &what).await;
                let fails = match plain.get(&id) {
                    Some(fails) => *fails,
                    None => {
                        compared += 1;
                        plain_fails(&world, form, &case, Some(id)).await
                    }
                };
                plain.insert(id, fails);
                let expected = if fails {
                    Verdict::Killed
                } else {
                    Verdict::Survived
                };
                if found != expected {
                    differs(format!("{what}: {found:?}, plain jest says {expected:?}"));
                }
            }
            session.close().await.unwrap();
        }
    }
    eprintln!("{compared} mutants compared");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
