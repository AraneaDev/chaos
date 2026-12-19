//! A vitest session, against real vitest 4 and 5.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::find::FindOptions;
use chaos::mutant::Mutant;
use chaos::project::{Project, locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::{Instrumented, instrument};
use chaos::typescript::runner::{Runner, find_runner};
use chaos::typescript::session::{
    FirstRun, JobEnd, JobResult, Options, Session, SessionError, State, TestId,
};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
const LIMIT: Duration = Duration::from_secs(60);
const VERSIONS: [u32; 2] = [4, 5];
/// The machine is shared with the person who works on it.
static SESSIONS: Semaphore = Semaphore::const_new(2);

const PRICE: &str = "\
export const rate = 10 + 2;
export function total(a: number, b: number) {
  return a + b;
}
export function net(a: number) {
  return a - 1;
}
";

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
    async fn new(major: u32, files: &[(&str, &str)]) -> World {
        let permit = SESSIONS.acquire().await.unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let write = |name: &str, text: &str| {
            let path = repo.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("package.json", r#"{"type": "module"}"#);
        write("src/price.ts", PRICE);
        for (name, text) in files {
            write(name, text);
        }
        link_packages(&common::vitest_modules(major), &repo.join("node_modules"));

        let file = repo.join("src/price.ts");
        let settings = Settings::default();
        let user = UserSettings {
            allowed_folders: vec![base.clone()],
            allow_project_commands: false,
        };
        let location = locate(&file, &user).unwrap();
        let project = open_project(location, &settings, &user).unwrap();
        let runner = find_runner(&project, &settings).unwrap();
        assert_eq!(runner.version.major, major);
        let sandbox = Sandbox::create_in(&project, &[], &base.join("cache")).unwrap();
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

    async fn start(&self) -> (Session, FirstRun) {
        let mut session = self.open(Options::default()).await.unwrap();
        let stop = CancellationToken::new();
        let first = session.first_run(None, &stop).await.unwrap();
        (session, first)
    }

    /// The outcome in a session that has done nothing else.
    async fn fresh(&self, first: &FirstRun, id: Option<u32>, loading: bool) -> Vec<String> {
        let mut session = self.open(Options::default()).await.unwrap();
        session.know(first);
        let end = run(&mut session, id, &all(first), loading).await;
        session.close().await.unwrap();
        outcome(&end)
    }

    fn copy(&self, name: &str) -> PathBuf {
        self.sandbox.path_of(&self.project.copy_root).join(name)
    }
}

/// As npm would leave them, with each package a link.
fn link_packages(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        symlink(entry.path(), to.join(entry.file_name())).unwrap();
    }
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

async fn run(s: &mut Session, id: Option<u32>, tests: &[TestId], loading: bool) -> JobEnd {
    let stop = CancellationToken::new();
    s.run(id, tests, loading, LIMIT, &stop).await
}

async fn done(s: &mut Session, id: Option<u32>, tests: &[TestId], loading: bool) -> JobResult {
    match run(s, id, tests, loading).await {
        JobEnd::Done(result) => result,
        other => panic!("{other:#?}"),
    }
}

fn names(result: &JobResult) -> Vec<String> {
    let tests = result.tests.iter();
    tests.map(|t| format!("{:?} {}", t.state, t.id)).collect()
}

/// What has to be the same in a session that ran other mutants.
fn outcome(end: &JobEnd) -> Vec<String> {
    match end {
        JobEnd::Done(result) => {
            let failures = result.errors.iter().chain(&result.unhandled);
            let mut lines = names(result);
            lines.extend(result.tests.iter().map(|t| t.message.clone()));
            lines.extend(failures.map(|f| format!("{}: {}", f.name, f.message)));
            lines
        }
        other => vec![format!("{other:?}")],
    }
}

fn reached<'a>(first: &'a FirstRun, name: &str) -> &'a [u32] {
    let found = first.tests.iter().find(|t| t.id.names.join("/") == name);
    &found
        .unwrap_or_else(|| panic!("{name}: {first:#?}"))
        .reached
}

#[tokio::test]
async fn first_run_tells_what_each_test_reaches() {
    for major in VERSIONS {
        let world = World::new(
            major,
            &[
                (
                    "tests/price.test.ts",
                    r#"
import { beforeAll, beforeEach, describe, expect, test } from "vitest";
import { net, rate, total } from "../src/price";
test("totals", () => expect(total(1, 2)).toBe(3));
test("nothing", () => {});
test("twice", { repeats: 1 }, () => expect(total(1, 2)).toBe(3));
test.skip("skipped", () => {});
test.todo("later");
test("skips itself", (context) => context.skip());
describe("with a hook", () => {
  beforeEach(() => { net(3); });
  test("hooked", () => expect(rate).toBe(12));
});
"#,
                ),
                (
                    "tests/other.test.ts",
                    "import { test } from 'vitest'; test('other', () => {});",
                ),
            ],
        )
        .await;
        let (session, first) = world.start().await;
        let (rate, total) = (
            world.mutant("10 + 2", "10 - 2"),
            world.mutant("a + b", "a - b"),
        );
        let net = world.mutant("a - 1", "a + 1");
        assert_eq!(first.files.len(), 1, "{first:#?}");
        assert_eq!(first.files[0].file, Path::new("tests/price.test.ts"));
        assert_eq!(first.files[0].tokens, [TOKEN]);
        assert!(first.files[0].loading.contains(&rate));
        assert!(!first.files[0].loading.contains(&total));
        assert!(reached(&first, "totals").contains(&total));
        assert!(reached(&first, "twice").contains(&total));
        assert!(!reached(&first, "totals").contains(&rate));
        assert!(reached(&first, "nothing").is_empty());
        assert!(reached(&first, "with a hook/hooked").contains(&net));
        let states: Vec<_> = first.tests.iter().map(|t| t.state).collect();
        use State::{Passed, Skipped};
        assert_eq!(
            states,
            [Passed, Passed, Passed, Skipped, Skipped, Skipped, Passed]
        );
        assert_eq!((first.errors.len(), first.unhandled.len()), (0, 0));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn only_the_chosen_tests_run() {
    let source = r#"
import { describe, expect, test } from "vitest";
import { total } from "../src/price";
test("adds", () => expect(total(1, 1)).toBe(2));
test("adds two", () => expect(total(1, 1)).toBe(2));
test("same", () => { total(1, 1); });
test("same", () => expect(total(1, 1)).toBe(2));
describe("outer", () => {
  describe("adds", () => { test("adds", () => expect(total(1, 1)).toBe(2)); });
});
describe.each([1, 2])("each %i", (n) => {
  test.each([1, 2])("plus %i", (m) => expect(total(n, m)).toBe(n + m));
});
test("$^.*+?()[]{}|\\ > 'q' \"d\" ` \n next line é 😀", () => expect(total(1, 1)).toBe(2));
test(`at ${process.hrtime.bigint()}`, () => expect(total(1, 1)).toBe(2));
test.concurrent("one", async () => expect(total(1, 1)).toBe(2));
test.concurrent("two", async () => expect(total(1, 1)).toBe(2));
"#;
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", source)]).await;
        let (mut session, first) = world.start().await;
        let id = world.mutant("a + b", "a - b");
        assert_eq!(first.tests.len(), 13);
        for test in &first.tests {
            assert_eq!(test.state, State::Passed, "{}", test.id);
            assert!(test.reached.contains(&id), "{}", test.id);
            // By its id, and by its names for a mutant that is on while the file loads. The
            // name with the time in it is another one each time.
            for loading in [false, true] {
                let timed = test.id.names[0].starts_with("at ");
                if loading && timed {
                    continue;
                }
                let only = std::slice::from_ref(&test.id);
                let result = done(&mut session, None, only, loading).await;
                let mut ran: Vec<_> = result.tests.iter().map(|t| t.id.task.clone()).collect();
                if loading {
                    ran.retain(|task| *task != first.tests[10].id.task);
                }
                assert_eq!(ran, std::slice::from_ref(&test.id.task));
            }
        }
        let second = first.tests[3].id.clone();
        assert_eq!((second.names.join(""), second.nth), ("same".into(), 1));
        let result = done(&mut session, Some(id), &[second], false).await;
        assert_eq!(names(&result), ["Failed tests/price.test.ts > same (2)"]);
        let first_same = first.tests[2].id.clone();
        let result = done(&mut session, Some(id), &[first_same], false).await;
        assert_eq!(result.failure(), None);
        assert!(result.reached(id));
        session.close().await.unwrap();
    }
}

/// Leaves everything behind that a test can leave behind.
const MESSY: &str = r#"
import fs from "node:fs";
import { expect, test, vi } from "vitest";
import * as price from "../src/price";
globalThis.count = (globalThis.count ?? 0) + 1;
process.env.SEEN = `${process.env.SEEN ?? ""}x`;
const before = Math.max;
test("finds nothing of an earlier run", () => {
  expect(globalThis.count).toBe(1);
  expect(process.env.SEEN).toBe("x");
  expect(vi.isFakeTimers()).toBe(false);
  expect(vi.isMockFunction(fs.readFileSync)).toBe(false);
  expect(Math.max(1, 2)).toBe(2);
});
test("loads", () => { expect(price.rate).toBe(12); });
test("totals", () => {
  vi.useFakeTimers();
  vi.spyOn(fs, "readFileSync");
  vi.spyOn(fs, "appendFileSync").mockImplementation(() => {});
  Math.max = () => 0;
  expect(price.total(1, 2)).toBe(3);
});
"#;

#[tokio::test]
async fn a_run_is_as_the_first_one_in_every_pool() {
    for major in VERSIONS {
        for pool in ["forks", "threads", "vmThreads", "vmForks"] {
            for isolate in [true, false] {
                let config =
                    format!("export default {{ test: {{ pool: '{pool}', isolate: {isolate} }} }};");
                let files = [
                    ("vitest.config.mjs", config.as_str()),
                    ("tests/price.test.ts", MESSY),
                ];
                let world = World::new(major, &files).await;
                let what = format!("vitest {major}, {pool}, isolate {isolate}");
                let (mut session, first) = world.start().await;
                assert_eq!(all(&first).len(), 3, "{what}: {first:#?}");
                let total = world.mutant("a + b", "a - b");
                let rate = world.mutant("10 + 2", "10 - 2");
                assert!(reached(&first, "totals").contains(&total), "{what}");
                assert!(first.files[0].loading.contains(&rate), "{what}");
                let mut seen = Vec::new();
                for (id, loading) in [
                    (Some(total), false),
                    (Some(rate), true),
                    (Some(total), true),
                    (None, false),
                    (Some(rate), true),
                    (Some(total), false),
                ] {
                    let end = run(&mut session, id, &all(&first), loading).await;
                    seen.push(((id, loading), outcome(&end)));
                }
                let passes = |at: usize| seen[at].1.iter().all(|line| !line.starts_with("Fail"));
                let passed: Vec<bool> = (0..seen.len()).map(passes).collect();
                assert_eq!(
                    passed,
                    [false, false, false, true, false, false],
                    "{what}: {seen:#?}"
                );
                for ((id, loading), outcome) in &seen[..4] {
                    let fresh = world.fresh(&first, *id, *loading).await;
                    assert_eq!(*outcome, fresh, "{what}");
                }
                session.close().await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn a_hang_ends_the_job_and_the_next_one_runs() {
    let source = r#"
import { expect, test } from "vitest";
import { net, total } from "../src/price";
test("first", () => expect(total(1, 2)).toBe(3));
test("loops", () => { while (net(1) !== 0) {} });
test("sleeps", () => net(1) === 0 || new Promise(() => {}), 1e9);
"#;
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", source)]).await;
        let (mut session, first) = world.start().await;
        let net = world.mutant("a - 1", "a + 1");
        let stop = CancellationToken::new();
        let node = session.node().unwrap();
        for name in ["loops", "sleeps"] {
            let limit = Duration::from_secs(3);
            let tests = named(&first, &["first", name]);
            let end = session.run(Some(net), &tests, false, limit, &stop).await;
            assert!(matches!(end, JobEnd::TimedOut { .. }), "{end:?}");
            assert_eq!(session.node(), None);
            let next = done(&mut session, None, &all(&first), false).await;
            assert_eq!(names(&next).len(), 3);
        }
        assert_ne!(session.node(), Some(node));

        let soon = CancellationToken::new();
        let loops = named(&first, &["loops"]);
        let began = Instant::now();
        let cancel = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            soon.cancel();
        };
        let (end, ()) = tokio::join!(session.run(Some(net), &loops, false, LIMIT, &soon), cancel);
        assert!(matches!(end, JobEnd::Stopped { .. }), "{end:?}");
        assert!(began.elapsed() < Duration::from_secs(10));

        // A future that is dropped leaves nothing running either.
        let job = session.run(Some(net), &loops, false, LIMIT, &stop);
        let dropped = tokio::time::timeout(Duration::from_secs(3), job).await;
        assert!(dropped.is_err());
        let next = done(&mut session, None, &all(&first), false).await;
        assert_eq!(next.failure(), None);
        session.close().await.unwrap();
        let cache = world.repo.parent().unwrap().join("cache");
        assert_eq!(running_with(&cache), Vec::<String>::new());
    }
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
async fn snapshots_are_compared_and_never_written() {
    let source = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("stored", () => expect(total(1, 2)).toMatchSnapshot());
test("inline", () => expect(total(1, 2)).toMatchInlineSnapshot(`3`));
test("missing", () => expect(total(1, 2)).toMatchSnapshot());
test("missing inline", () => expect(total(1, 2)).toMatchInlineSnapshot());
test("missing file", () => expect("x").toMatchFileSnapshot("./new.txt"));
"#;
    let stored = "// Vitest Snapshot v1, https://vitest.dev/guide/snapshot.html\n\n\
                  exports[`stored 1`] = `3`;\n\nexports[`unused 1`] = `3`;\n";
    for major in VERSIONS {
        for update in ["", "update: true"] {
            let config = format!("export default {{ test: {{ {update} }} }};");
            let files = [
                ("vitest.config.mjs", config.as_str()),
                ("tests/price.test.ts", source),
                ("tests/__snapshots__/price.test.ts.snap", stored),
            ];
            let world = World::new(major, &files).await;
            let (mut session, first) = world.start().await;
            let states: Vec<_> = first.tests.iter().map(|t| t.state).collect();
            use State::{Failed, Passed};
            assert_eq!(states, [Passed, Passed, Failed, Failed, Failed]);
            let id = Some(world.mutant("a + b", "a - b"));
            for name in ["stored", "inline"] {
                let result = done(&mut session, id, &named(&first, &[name]), false).await;
                assert_eq!(result.tests[0].state, Failed, "{name}");
            }
            session.close().await.unwrap();
            for (name, text) in &files[1..] {
                for path in [world.copy(name), world.repo.join(name)] {
                    assert_eq!(fs::read_to_string(path).unwrap(), *text);
                }
            }
            assert!(!world.copy("tests/new.txt").exists());
        }
    }
}

#[tokio::test]
async fn the_settings_of_the_project_stay() {
    let files = [
        (
            "vitest.config.mjs",
            "export default { test: {
               globals: true, environment: 'happy-dom', retry: 2,
               setupFiles: ['./setup.ts'], globalSetup: ['./global.ts'],
               runner: './runner.ts', sequence: { hooks: 'list' }, env: { FROM: 'config' },
             } };",
        ),
        (
            "setup.ts",
            "beforeEach(() => { globalThis.ready = true; });",
        ),
        (
            "global.ts",
            "import fs from 'node:fs';
             export default function setup(project) {
               fs.appendFileSync('global.txt', 'up ');
               project.provide('port', 42);
               return () => fs.appendFileSync('global.txt', 'down');
             }",
        ),
        (
            "runner.ts",
            "import { TestRunner } from 'vitest';
             export default class extends TestRunner {
               onBeforeRunTask(test) { globalThis.own = 1; return super.onBeforeRunTask(test); }
             }",
        ),
        (
            "tests/price.test.ts",
            r#"
import { inject } from "vitest";
import { net, total } from "../src/price";
let tries = 0;
test("has it all", () => {
  expect([globalThis.ready, globalThis.own, inject("port")]).toEqual([true, 1, 42]);
  expect([process.env.FROM, process.env.VITEST_POOL_ID]).toEqual(["config", "3"]);
  expect(document.createElement("p").tagName).toBe("P");
});
test.fails("is expected to fail", () => expect(total(1, 2)).toBe(-1));
test("passes the third time", () => { tries++; net(1); expect(tries).toBe(3); });
test("repeats", { repeats: 2 }, () => expect(total(1, 2)).toBe(3));
let after = 0;
afterEach(() => { after = net(2); });
afterAll(() => { total(2, 2); });
"#,
        ),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let options = Options {
            worker: 2,
            ..Options::default()
        };
        let mut session = world.open(options).await.unwrap();
        let stop = CancellationToken::new();
        let first = session.first_run(None, &stop).await.unwrap();
        assert_eq!(all(&first).len(), 4, "{first:#?}");
        // Hooks in the order of a list would let `afterEach` come after ours.
        let net = world.mutant("a - 1", "a + 1");
        let total = world.mutant("a + b", "a - b");
        assert!(reached(&first, "has it all").contains(&net));
        assert!(first.files[0].loading.contains(&total));
        for (name, state) in [
            ("is expected to fail", State::Failed),
            ("repeats", State::Failed),
            ("passes the third time", State::Passed),
        ] {
            let result = done(&mut session, Some(total), &named(&first, &[name]), false).await;
            assert_eq!(result.tests[0].state, state, "{name}: {result:#?}");
        }
        session.close().await.unwrap();
        // Once, however many runs there were.
        let log = fs::read_to_string(world.copy("global.txt")).unwrap();
        assert_eq!(log, "up down");
        assert!(!world.repo.join("global.txt").exists());
    }
}

#[tokio::test]
async fn an_error_that_nothing_catches_fails_the_run_when_it_is_new() {
    let source = r#"
import { afterAll, describe, expect, test } from "vitest";
import { net, total } from "../src/price";
test("usual", () => { Promise.reject(new Error(`usual ${Date.now()}`)); });
test("rejects", () => { if (total(1, 2) !== 3) Promise.reject(new Error("new")); });
test("throws later", async () => {
  if (total(1, 2) !== 3) setTimeout(() => { throw new Error("later"); }, 1);
  await new Promise((done) => setTimeout(done, 30));
});
describe("group", () => {
  afterAll(() => { if (net(2) !== 1) throw new Error("hook"); });
  test("grouped", () => {});
});
"#;
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", source)]).await;
        let (mut session, first) = world.start().await;
        assert_eq!(first.unhandled.len(), 1, "{first:#?}");
        let total = world.mutant("a + b", "a - b");
        let net = world.mutant("a - 1", "a + 1");
        let usual = named(&first, &["usual"]);
        assert_eq!(
            done(&mut session, Some(total), &usual, false)
                .await
                .failure(),
            None
        );
        for (name, text) in [("rejects", "new"), ("throws later", "later")] {
            let result = done(&mut session, Some(total), &named(&first, &[name]), false).await;
            assert_eq!(result.failure(), Some(format!("Error: {text}")));
        }
        assert!(first.files[0].loading.contains(&net));
        let group = named(&first, &["group/grouped"]);
        let result = done(&mut session, Some(net), &group, true).await;
        assert_eq!(result.failure().unwrap(), "tests/price.test.ts: hook");
        assert_eq!(
            done(&mut session, None, &usual, false).await.failure(),
            None
        );
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn several_projects_run_and_what_is_left_out_is_said() {
    let files = [
        (
            "vitest.config.mjs",
            "export default { test: { projects: [
               { test: { name: 'one', include: ['tests/*.test.ts'], env: { P: 'one' } } },
               { test: { name: 'two', include: ['tests/*.test.ts'], env: { P: 'two' },
                         pool: 'threads' } },
               { test: { name: 'types', include: [],
                         typecheck: { enabled: true, include: ['tests/*.test-d.ts'] } } },
             ] } };",
        ),
        (
            "tests/price.test.ts",
            r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("adds", () => expect(total(1, process.env.P === "one" ? 0 : 1)).toBe(
  process.env.P === "one" ? 1 : 2));
"#,
        ),
        (
            "tests/price.test-d.ts",
            "import { test } from 'vitest'; import '../src/price'; test('type', () => {});",
        ),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (mut session, first) = world.start().await;
        let ids: Vec<_> = all(&first).iter().map(ToString::to_string).collect();
        assert_eq!(
            ids,
            [
                "[one] tests/price.test.ts > adds",
                "[two] tests/price.test.ts > adds"
            ]
        );
        assert_eq!(
            first.notes,
            ["1 test file of the vitest project \"types\" left out: they only check types."]
        );
        let total = Some(world.mutant("a + b", "a - b"));
        let one = done(&mut session, total, &all(&first)[..1], false).await;
        assert_eq!(one.failure(), None);
        let two = done(&mut session, total, &all(&first)[1..], false).await;
        assert_eq!(names(&two), ["Failed [two] tests/price.test.ts > adds"]);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn files_that_load_the_audited_one_in_another_way_are_found() {
    let plain = "import { test } from 'vitest'; test('plain', () => {});";
    for major in VERSIONS {
        // A setup file, which vitest itself does not look at.
        let files = [
            (
                "vitest.config.mjs",
                "export default { test: { setupFiles: ['./setup.ts'] } };",
            ),
            ("setup.ts", "import './deeper';"),
            (
                "deeper.ts",
                "import { total } from './src/price'; total(1, 2);",
            ),
            ("tests/plain.test.ts", plain),
        ];
        let world = World::new(major, &files).await;
        let (session, first) = world.start().await;
        assert_eq!(all(&first).len(), 1);
        let total = world.mutant("a + b", "a - b");
        assert!(first.files[0].loading.contains(&total));
        session.close().await.unwrap();
        drop(world);

        // A global setup, which runs in the process of the driver.
        let files = [
            (
                "vitest.config.mjs",
                "export default { test: { globalSetup: ['./global.ts'] } };",
            ),
            (
                "global.ts",
                "import { rate } from './src/price';
                 export default (project) => project.provide('rate', rate);",
            ),
            (
                "tests/plain.test.ts",
                "import { expect, inject, test } from 'vitest';
                 test('plain', () => expect(inject('rate')).toBe(12));",
            ),
        ];
        let world = World::new(major, &files).await;
        let (session, first) = world.start().await;
        let rate = world.mutant("10 + 2", "10 - 2");
        assert_eq!(first.outside.tokens, [TOKEN]);
        assert!(first.outside.ids.contains(&rate));
        assert!(first.files[0].tokens.is_empty());
        session.close().await.unwrap();
        let options = Options {
            active_from_start: rate,
            ..Options::default()
        };
        let mut session = world.open(options).await.unwrap();
        session.know(&first);
        let result = done(&mut session, Some(rate), &all(&first), true).await;
        assert_eq!(result.tests[0].state, State::Failed);
        session.close().await.unwrap();
        drop(world);

        // Nothing loads it, but another file with its name is loaded.
        let files = [
            ("dist/price.js", "export const total = (a, b) => a + b;"),
            (
                "tests/plain.test.ts",
                "import { test } from 'vitest'; import '../dist/price.js'; test('a', () => {});",
            ),
        ];
        let world = World::new(major, &files).await;
        let (mut session, first) = world.start().await;
        assert_eq!((first.tests.len(), first.files.len()), (0, 0));
        let stop = CancellationToken::new();
        let chosen = [
            PathBuf::from("tests/plain.test.ts"),
            world.repo.join("tests/none.test.ts"),
        ];
        let first = session.first_run(Some(&chosen), &stop).await.unwrap();
        assert_eq!(all(&first).len(), 1);
        assert!(first.files[0].tokens.is_empty());
        assert_eq!(first.files[0].others, [Path::new("dist/price.js")]);
        assert_eq!(first.notes, ["vitest has no test file tests/none.test.ts."]);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_load_that_changes_the_tests_is_judged_as_a_whole_run_is() {
    let files = [
        (
            "src/price.ts",
            "export const list = () => 1 + 2 === 3 ? ['a', 'b'] : ['a', 'c'];
             export const size = 4 + 1;
             if (size < 5) throw new Error('size');",
        ),
        (
            "tests/price.test.ts",
            r#"
import { expect, test } from "vitest";
import { list } from "../src/price";
test("fails anyway", () => { throw new Error("always"); });
test.each(list())("case %s", (name) => expect(name).not.toBe("c"));
"#,
        ),
        (
            "tests/caught.test.ts",
            r#"
import { expect, test } from "vitest";
test("before", () => {});
test("loads", async () => { await import("../src/price").catch(() => {}); });
"#,
        ),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (mut session, first) = world.start().await;
        let list = world.mutant("1 + 2 === 3", "1 + 2 !== 3");
        let size = world.mutant("4 + 1", "4 - 1");
        let of = |file: &str| -> Vec<TestId> {
            let ids = all(&first).into_iter();
            ids.filter(|id| id.file.ends_with(file)).collect()
        };
        let listed = of("price.test.ts");
        assert_eq!(listed.len(), 2, "{first:#?}");
        let result = done(&mut session, Some(list), &listed, true).await;
        assert_eq!(
            names(&result),
            [
                "Passed tests/price.test.ts > case a",
                "Failed tests/price.test.ts > case c"
            ]
        );
        // With the file that cannot be loaded there are no tests at all.
        let result = done(&mut session, Some(size), &listed, true).await;
        assert_eq!(result.failure().unwrap(), "tests/price.test.ts: size");
        // A test that catches it passes, as it would anywhere.
        let result = done(&mut session, Some(size), &of("caught.test.ts"), true).await;
        assert_eq!(result.failure(), None);
        assert!(result.reached(size));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn what_ends_or_outlives_its_process_is_noticed() {
    let source = r#"
import { spawn } from "node:child_process";
import { expect, test } from "vitest";
import { net, total } from "../src/price";
test("first", () => {});
test("is killed", () => { if (total(1, 2) !== 3) process.kill(process.pid, "SIGKILL"); });
test("leaves one", () => {
  net(1);
  spawn("sleep", ["600"], { detached: true, stdio: "ignore" }).unref();
});
"#;
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", source)]).await;
        let (mut session, first) = world.start().await;
        let total = world.mutant("a + b", "a - b");
        let killed = named(&first, &["first", "is killed"]);
        let result = done(&mut session, Some(total), &killed, false).await;
        assert!(result.failure().unwrap().contains("orker"), "{result:#?}");
        let cache = world.repo.parent().unwrap().join("cache");
        let sleeping = || {
            let all = running_with(&cache).into_iter();
            all.filter(|command| command.starts_with("sleep")).count()
        };
        let before = sleeping();
        let leaves = named(&first, &["leaves one"]);
        let net = world.mutant("a - 1", "a + 1");
        assert_eq!(
            done(&mut session, Some(net), &leaves, false)
                .await
                .failure(),
            None
        );
        assert_eq!(sleeping(), before);
        session.close().await.unwrap();
        assert_eq!(sleeping(), 0);
    }
}

#[tokio::test]
async fn a_project_that_does_not_load_is_told() {
    for major in VERSIONS {
        for (config, text) in [
            ("throw new Error('no config');", "no config"),
            ("process.exit(3);", "exit status: 3"),
        ] {
            let files = [
                ("vitest.config.mjs", config),
                ("tests/a.test.ts", "import '../src/price';"),
            ];
            let world = World::new(major, &files).await;
            let error = world.open(Options::default()).await.err().unwrap();
            assert!(error.to_string().contains(text), "{error}");
        }
        let files = [
            (
                "vitest.config.mjs",
                "export default { test: { globalSetup: ['./global.ts'] } };",
            ),
            (
                "global.ts",
                "export default () => { throw new Error('no setup'); };",
            ),
            (
                "tests/a.test.ts",
                "import { test } from 'vitest'; import '../src/price'; test('a', () => {});",
            ),
        ];
        let world = World::new(major, &files).await;
        let mut session = world.open(Options::default()).await.unwrap();
        let stop = CancellationToken::new();
        let first = session.first_run(None, &stop).await;
        let text = match first {
            Ok(first) => format!("{first:?}"),
            Err(error) => error.to_string(),
        };
        assert!(text.contains("no setup"), "{text}");
    }
}

#[tokio::test]
async fn files_that_share_a_process_share_what_it_has_loaded() {
    let test = |name: &str| {
        format!(
            "import {{ expect, test }} from 'vitest'; import {{ rate }} from '../src/price';
             test('{name}', () => expect(rate).toBe(12));"
        )
    };
    let (a, b) = (test("a"), test("b"));
    let files = [
        (
            "vitest.config.mjs",
            "export default { test: { isolate: false } };",
        ),
        ("tests/a.test.ts", a.as_str()),
        ("tests/b.test.ts", b.as_str()),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (mut session, first) = world.start().await;
        let rate = world.mutant("10 + 2", "10 - 2");
        assert_eq!(first.files.len(), 2);
        for file in &first.files {
            assert!(file.loading.contains(&rate), "{file:?}");
        }
        for id in all(&first) {
            let result = done(&mut session, Some(rate), &[id], true).await;
            assert_eq!(result.tests[0].state, State::Failed);
        }
        session.close().await.unwrap();
    }
}
