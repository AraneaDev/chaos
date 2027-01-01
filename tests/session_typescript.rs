//! A vitest session, against real vitest 4 and 5.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::find::FindOptions;
use chaos::mutant::Mutant;
use chaos::process::Signal;
use chaos::project::{Project, locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::{Instrumented, instrument};
use chaos::typescript::runner::{Runner, find_runner};
use chaos::typescript::session::{
    FirstRun, JobEnd, JobResult, Options, Session, SessionError, State, TestFile, TestId,
};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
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
        lay_out(&repo, major, files);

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
        assert_eq!(runner.version.major, major);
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

    async fn start(&self) -> (Session, FirstRun) {
        let mut session = self.open(Options::default()).await.unwrap();
        let stop = CancellationToken::new();
        let first = session.first_run(None, &stop).await.unwrap();
        (session, first)
    }

    /// The outcome in a session that has done nothing else.
    async fn fresh(&self, first: &FirstRun, id: Option<u32>) -> Vec<String> {
        let mut session = self.open(Options::default()).await.unwrap();
        session.know(first);
        let end = run(&mut session, id, &all(first)).await;
        session.close().await.unwrap();
        outcome(&end)
    }

    fn copy(&self, name: &str) -> PathBuf {
        self.sandbox.path_of(&self.project.copy_root).join(name)
    }
}

fn lay_out(repo: &Path, major: u32, files: &[(&str, &str)]) {
    let usual = [
        ("package.json", r#"{"type": "module"}"#),
        ("src/price.ts", PRICE),
    ];
    for (name, text) in usual.iter().chain(files) {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    common::link_vitest(major, &repo.join("node_modules"));
}

/// As npm would leave them, with each package a link.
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
    let stop = CancellationToken::new();
    let end = s.run(id, tests, LIMIT, &stop).await;
    if end != JobEnd::Cut {
        return end;
    }
    s.stop_at_first(false);
    let end = s.run(id, tests, LIMIT, &stop).await;
    s.stop_at_first(true);
    end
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

/// What has to be the same in a session that ran other mutants.
fn outcome(end: &JobEnd) -> Vec<String> {
    match end {
        JobEnd::Done(result) | JobEnd::Undecided(result) => {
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
            let rate = world.mutant("10 + 2", "10 - 2");
            for id in [None, Some(rate)] {
                let loading = id.is_some();
                let timed = test.id.names[0].starts_with("at ");
                if loading && timed {
                    continue;
                }
                let only = std::slice::from_ref(&test.id);
                let result = done(&mut session, id, only).await;
                let mut ran: Vec<_> = result.tests.iter().map(|t| t.id.task.clone()).collect();
                if loading {
                    ran.retain(|task| *task != first.tests[10].id.task);
                }
                assert_eq!(ran, std::slice::from_ref(&test.id.task));
            }
        }
        let second = first.tests[3].id.clone();
        assert_eq!((second.names.join(""), second.nth), ("same".into(), 1));
        let result = done(&mut session, Some(id), &[second]).await;
        assert_eq!(names(&result), ["Failed tests/price.test.ts > same (2)"]);
        let first_same = first.tests[2].id.clone();
        let result = done(&mut session, Some(id), &[first_same]).await;
        assert_eq!(result.failure(), None);
        assert!(result.reached);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn each_test_can_have_a_mutant_of_its_own() {
    let source = r#"
import { expect, test } from "vitest";
import { net, total } from "../src/price";
test("none", () => { expect(total(1, 2)).toBe(3); expect(net(3)).toBe(2); });
test("total", () => { expect(net(3)).toBe(2); expect(total(1, 2)).toBe(3); });
test("net", () => { expect(total(1, 2)).toBe(3); expect(net(3)).toBe(2); });
"#;
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", source)]).await;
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
        // Nothing of it is there for the next job.
        let result = done(&mut session, None, &all(&first)).await;
        assert_eq!(result.failure(), None);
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
                for id in [Some(total), Some(rate), None, Some(rate), Some(total)] {
                    let end = run(&mut session, id, &all(&first)).await;
                    seen.push((id, outcome(&end)));
                }
                let passes = |at: usize| seen[at].1.iter().all(|line| !line.starts_with("Fail"));
                let passed: Vec<bool> = (0..seen.len()).map(passes).collect();
                assert_eq!(
                    passed,
                    [false, false, true, false, false],
                    "{what}: {seen:#?}"
                );
                for (id, outcome) in &seen[..3] {
                    let fresh = world.fresh(&first, *id).await;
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
            let end = session.run(Some(net), &tests, limit, &stop).await;
            assert!(matches!(end, JobEnd::TimedOut { .. }), "{end:?}");
            assert_eq!(session.node(), None);
            let next = done(&mut session, None, &all(&first)).await;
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
        let (end, ()) = tokio::join!(session.run(Some(net), &loops, LIMIT, &soon), cancel);
        assert!(matches!(end, JobEnd::Stopped { .. }), "{end:?}");
        assert!(began.elapsed() < Duration::from_secs(10));

        // A future that is dropped leaves nothing running either.
        let job = session.run(Some(net), &loops, LIMIT, &stop);
        let dropped = tokio::time::timeout(Duration::from_secs(3), job).await;
        assert!(dropped.is_err());
        let next = done(&mut session, None, &all(&first)).await;
        assert_eq!(next.failure(), None);
        session.close().await.unwrap();
        let cache = world.repo.parent().unwrap().join(".cache");
        assert_eq!(running_with(&cache), Vec::<String>::new());
    }
}

/// In a session without a first run too, and when its process starts again. What a mutant starts
/// does not stay, whatever process it was in.
#[tokio::test]
async fn only_what_the_config_has_started_stays_after_a_job() {
    // The last one loses its parent after a while.
    let config = r#"import { execSync, spawn } from "node:child_process";
execSync("sleep 601 > /dev/null 2>&1 &");
spawn("sh", ["-c", "sleep 602 & sleep 1"], { stdio: "ignore" });
export default {};
"#;
    let tests = r#"import { execSync } from "node:child_process";
import { expect, test } from "vitest";
import { net, total } from "../src/price";
test("leaves", () => { if (total(1, 2) === -1) execSync("sleep 603 > /dev/null 2>&1 &"); });
test("hangs", () => {
  if (net(5) !== 6) return;
  execSync("sleep 604 > /dev/null 2>&1 &");
  for (;;);
});
"#;
    let files = [("vitest.config.mjs", config), ("tests/a.test.ts", tests)];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (session, first) = world.start().await;
        session.close().await.unwrap();
        let (total, net) = (
            world.mutant("a + b", "a - b"),
            world.mutant("a - 1", "a + 1"),
        );
        let left = || {
            let mut left = running_with(world.repo.parent().unwrap());
            left.retain(|command| command.starts_with("sleep 6"));
            left.sort();
            // On macOS its environment comes after it.
            let commands = left.iter().map(|all| {
                let words: Vec<&str> = all.split_whitespace().take(2).collect();
                words.join(" ")
            });
            commands.collect::<Vec<_>>()
        };
        let mut session = world.open(Options::default()).await.unwrap();
        session.know(&first);
        for id in [Some(total), None, Some(net), Some(total), None] {
            let (limit, stop) = (Duration::from_secs(8), CancellationToken::new());
            let end = session.run(id, &all(&first), limit, &stop).await;
            let hangs = matches!(end, JobEnd::TimedOut { .. });
            assert_eq!(hangs, id == Some(net), "vitest {major}, {end:?}");
            if let JobEnd::Done(result) = end {
                assert_eq!(result.reached, id.is_some(), "vitest {major}, {id:?}");
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let wanted: &[&str] = if id == Some(net) {
                &[]
            } else {
                &["sleep 601", "sleep 602"]
            };
            assert_eq!(left(), wanted, "vitest {major}, {id:?}");
        }
        session.close().await.unwrap();
        assert!(left().is_empty(), "vitest {major}");
    }
}

/// The processes that have this folder in their command or environment.
fn running_with(folder: &Path) -> Vec<String> {
    let wanted = folder.to_str().unwrap();
    let mut found = Vec::new();
    if !cfg!(target_os = "linux") {
        let listed = std::process::Command::new("ps")
            .args(["-axEww", "-o", "command="])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listed.stdout).into_owned();
        let lines = text.lines().filter(|line| line.contains(wanted));
        return lines.map(str::to_string).collect();
    }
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
async fn stored_snapshots_are_compared_and_stay_as_they_are() {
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
            // As vitest does it. The schedule puts the files back before the next mutant.
            let is_ci = ["CI", "GITHUB_ACTIONS"]
                .iter()
                .any(|n| std::env::var_os(n).is_some());
            let new = if is_ci { Failed } else { Passed };
            assert_eq!(states, [Passed, Passed, new, new, new]);
            let id = Some(world.mutant("a + b", "a - b"));
            for name in ["stored", "inline"] {
                let result = done(&mut session, id, &named(&first, &[name])).await;
                assert_eq!(result.tests[0].state, Failed, "{name}");
            }
            session.close().await.unwrap();
            for (name, text) in &files[1..] {
                assert_eq!(fs::read_to_string(world.repo.join(name)).unwrap(), *text);
            }
            let kept = fs::read_to_string(world.copy(files[2].0)).unwrap();
            assert!(kept.contains("exports[`stored 1`] = `3`;"), "{kept}");
            assert!(!world.repo.join("tests/new.txt").exists());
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
            let result = done(&mut session, Some(total), &named(&first, &[name])).await;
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
            done(&mut session, Some(total), &usual).await.failure(),
            None
        );
        for (name, text) in [("rejects", "new"), ("throws later", "later")] {
            let result = done(&mut session, Some(total), &named(&first, &[name])).await;
            assert_eq!(result.failure(), Some(format!("Error: {text}")));
        }
        assert!(first.files[0].loading.contains(&net));
        let group = named(&first, &["group/grouped"]);
        let result = done(&mut session, Some(net), &group).await;
        assert_eq!(result.failure().unwrap(), "tests/price.test.ts: hook");
        assert_eq!(done(&mut session, None, &usual).await.failure(), None);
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
               { test: { name: 'own', include: ['tests/*.test.ts'], pool: './pool.mjs' } },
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
        assert_eq!(first.notes.len(), 2, "{:?}", first.notes);
        for note in [
            "1 test file of the vitest project \"own\" left out: they run in the pool \"./pool.mjs\", \
             which Chaos does not know.",
            "1 test file of the vitest project \"types\" left out: they only check types.",
        ] {
            assert!(first.notes.iter().any(|n| n == note), "{:?}", first.notes);
        }
        let total = Some(world.mutant("a + b", "a - b"));
        let one = done(&mut session, total, &all(&first)[..1]).await;
        assert_eq!(one.failure(), None);
        let two = done(&mut session, total, &all(&first)[1..]).await;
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
        let result = done(&mut session, Some(rate), &all(&first)).await;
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
        assert_eq!(first.others, [Path::new("dist/price.js")]);
        let stop = CancellationToken::new();
        let chosen = [
            PathBuf::from("tests/plain.test.ts"),
            world.repo.join("tests/none.test.ts"),
        ];
        let first = session.first_run(Some(&chosen), &stop).await.unwrap();
        assert_eq!(all(&first).len(), 1);
        assert!(first.files[0].tokens.is_empty());
        assert_eq!(first.others, [Path::new("dist/price.js")]);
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
        let result = done(&mut session, Some(list), &listed).await;
        assert_eq!(
            names(&result),
            [
                "Passed tests/price.test.ts > case a",
                "Failed tests/price.test.ts > case c"
            ]
        );
        // With the file that cannot be loaded there are no tests at all.
        let result = done(&mut session, Some(size), &listed).await;
        assert_eq!(result.failure().unwrap(), "tests/price.test.ts: size");
        // A test that catches it passes, as it would anywhere.
        let result = done(&mut session, Some(size), &of("caught.test.ts")).await;
        assert_eq!(result.failure(), None);
        assert!(result.reached);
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
        let stop = CancellationToken::new();
        let end = session.run(Some(total), &killed, LIMIT, &stop).await;
        assert_eq!(
            end.signal(),
            Some(Signal::Number(libc::SIGKILL)),
            "{end:#?}"
        );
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
            let result = done(&mut session, Some(rate), &[id]).await;
            assert_eq!(result.tests[0].state, State::Failed);
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_request_that_nobody_reads_ends_at_its_limit() {
    // More than fits in the socket, as the names of the tests to leave out.
    let source = r#"
import { test } from "vitest";
import { rate } from "../src/price";
test("short", () => { rate; });
test("long ".repeat(200_000), () => {});
"#;
    for major in VERSIONS {
        let world = World::new(major, &[("tests/price.test.ts", source)]).await;
        let (mut session, first) = world.start().await;
        let rate = world.mutant("10 + 2", "10 - 2");
        let short = named(&first, &["short"]);
        let soon = CancellationToken::new();
        for limit in [Duration::from_secs(1), LIMIT] {
            // A new one after the first time.
            done(&mut session, None, &short).await;
            let node = session.node().unwrap();
            unsafe { libc::kill(node, libc::SIGSTOP) };
            let began = Instant::now();
            if limit == LIMIT {
                let soon = soon.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    soon.cancel();
                });
            }
            let end = session.run(Some(rate), &short, limit, &soon).await;
            let is_right = match end {
                JobEnd::TimedOut { .. } => limit != LIMIT,
                JobEnd::Stopped { .. } => limit == LIMIT,
                _ => false,
            };
            assert!(is_right, "{limit:?}: {end:?}");
            assert!(began.elapsed() < Duration::from_secs(20));
        }
        session.close().await.unwrap();
    }
}

/// One of `cases.txt`.
struct Case {
    name: String,
    limit: Duration,
    repeat: usize,
    /// What to replace and with what.
    mutants: Vec<(String, String)>,
    files: Vec<(String, String)>,
}

impl Case {
    fn all(major: u32) -> Vec<Case> {
        let long = format!("// {}", "x".repeat(3000));
        let port = (45670 + major).to_string();
        let text = std::env::var("CHAOS_CASES_FILE")
            .map_or_else(
                |_| include_str!("projects/typescript/cases.txt").to_string(),
                |path| fs::read_to_string(path).unwrap(),
            )
            .replace("\nLONG\n", &format!("\n{long}\n"))
            .replace("PORT", &port);
        let mut cases: Vec<Case> = Vec::new();
        for line in text.lines().skip_while(|line| !line.starts_with("=== ")) {
            if let Some(name) = line.strip_prefix("=== ") {
                cases.push(Case {
                    name: name.to_string(),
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
            } else if let Some(seconds) = line.strip_prefix("limit: ") {
                case.limit = Duration::from_secs(seconds.parse().unwrap());
            } else if let Some(times) = line.strip_prefix("repeat: ") {
                case.repeat = times.parse().unwrap();
            }
        }
        cases
    }
}

/// Whether `vitest run` fails on a copy of the project that was never tested, with the mutant
/// typed into the file.
async fn plain_fails(world: &World, case: &Case, files: &[(&str, &str)], id: Option<u32>) -> bool {
    let tmp = tempfile::Builder::new()
        .prefix("p")
        .tempdir_in("/tmp")
        .unwrap();
    let repo = tmp.path().canonicalize().unwrap().join("repo");
    lay_out(&repo, world.runner.version.major, files);
    if let Some(id) = id {
        let mutant = world.mutants.iter().find(|mutant| mutant.id == id).unwrap();
        let file = repo.join("src/price.ts");
        let mut source = fs::read_to_string(&file).unwrap();
        source.replace_range(mutant.span.start..mutant.span.end, mutant.code());
        fs::write(&file, source).unwrap();
    }
    let mut command = tokio::process::Command::new(&world.runner.node);
    command
        .args(["node_modules/vitest/vitest.mjs", "run"])
        // The order of files is only fixed when one worker runs them.
        .args(["--no-file-parallelism", "--maxWorkers=1"])
        .current_dir(&repo)
        .env("CI", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let mut plain = command.spawn().unwrap();
    let group = plain.id().unwrap() as libc::pid_t;
    let ended = tokio::time::timeout(case.limit * 2, plain.wait()).await;
    // What its tests have started stays in its group.
    unsafe { libc::kill(-group, libc::SIGKILL) };
    let _ = plain.wait().await;
    !ended.is_ok_and(|status| status.unwrap().success())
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
    if !plan.from_start {
        let mut is_killed = false;
        for tests in [&plan.reaching, &plan.whole] {
            world.put_back();
            let end = session.run(Some(id), tests, limit, &stop).await;
            match verdict(&end, false, what) {
                Verdict::Killed => {
                    // These tests may fail on their own.
                    world.put_back();
                    let off = session.run(None, tests, limit, &stop).await;
                    if verdict(&off, true, what) == Verdict::Survived {
                        is_killed = true;
                        break;
                    }
                }
                found @ (Verdict::Survived | Verdict::Error) => return found,
                Verdict::NotDecided => {}
            }
        }
        if !first.global_setup {
            return if is_killed {
                Verdict::Killed
            } else {
                Verdict::NotDecided
            };
        }
    }
    // What an earlier mutant has changed in the global setup is not there in a new session.
    world.put_back();
    let mut fresh = world.open(options).await.unwrap();
    fresh.know(first);
    let end = fresh.run(Some(id), &plan.whole, limit, &stop).await;
    fresh.close().await.unwrap();
    verdict(&end, false, what)
}

/// Runs all of `cases.txt` or of `CHAOS_CASES_FILE`, or those named in `CHAOS_CASES`, and
/// compares each outcome.
async fn compare_with_plain(major: u32) {
    let only = std::env::var("CHAOS_CASES").ok();
    let mut wrong = Vec::new();
    for case in Case::all(major) {
        if only
            .as_ref()
            .is_some_and(|only| !only.split(',').any(|name| name == case.name))
        {
            continue;
        }
        let files: Vec<_> = (case.files.iter())
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let world = World::new(major, &files).await;
        let what = format!("vitest {major}, {}", case.name);
        let red = plain_fails(&world, &case, &files, None).await;
        let mut session = world.open(Options::default()).await.unwrap();
        let stop = CancellationToken::new();
        session.set_up(&stop).await.unwrap();
        world.sandbox.states().note_loaded().unwrap();
        let first = match session.first_run(None, &stop).await {
            Ok(first) => first,
            Err(error) => {
                wrong.push(format!("{what}: {error}"));
                continue;
            }
        };
        let failed = first.tests.iter().any(|test| test.state == State::Failed);
        if red != (failed || !first.errors.is_empty() || !first.unhandled.is_empty()) {
            wrong.push(format!(
                "{what}: without a mutant plain vitest fails: {red}"
            ));
        }
        if red {
            continue;
        }
        let mut plain = std::collections::HashMap::new();
        for change in case
            .mutants
            .iter()
            .cycle()
            .take(case.mutants.len() * case.repeat)
        {
            let what = format!("{what}, {} => {}", change.0, change.1);
            let id = world.mutant(&change.0, &change.1);
            let found = decide(&world, &mut session, &first, (id, case.limit), &what).await;
            let fails = match plain.get(&id) {
                Some(fails) => *fails,
                None => plain_fails(&world, &case, &files, Some(id)).await,
            };
            plain.insert(id, fails);
            let expected = if fails {
                Verdict::Killed
            } else {
                Verdict::Survived
            };
            if found != expected {
                wrong.push(format!("{what}: {found:?}, plain vitest says {expected:?}"));
            }
        }
        session.close().await.unwrap();
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_run_is_as_plain_vitest_4_with_the_change_typed_in() {
    compare_with_plain(4).await;
}

#[tokio::test]
async fn a_run_is_as_plain_vitest_5_with_the_change_typed_in() {
    compare_with_plain(5).await;
}

#[tokio::test]
async fn a_test_that_breaks_vitest_itself_is_an_error_and_no_empty_record() {
    let source = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("breaks", () => {
  globalThis.Map = class {} as any;
  Array.prototype.map = () => [] as any;
  expect(total(1, 2)).toBe(3);
});
"#;
    for major in VERSIONS {
        for pool in ["forks", "threads"] {
            let config = format!("export default {{ test: {{ pool: '{pool}' }} }};");
            let files = [
                ("vitest.config.mjs", config.as_str()),
                ("tests/a.test.ts", source),
            ];
            let world = World::new(major, &files).await;
            let mut session = world.open(Options::default()).await.unwrap();
            let first = session.first_run(None, &CancellationToken::new()).await;
            match first {
                Err(SessionError::Run(_, text)) => assert!(text.contains("no record"), "{text}"),
                Ok(first) => assert!(
                    !first.errors.is_empty() || !first.unhandled.is_empty(),
                    "{first:#?}"
                ),
                Err(error) => panic!("{error}"),
            }
            session.close().await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_few_others_run_too_and_cannot_spoil_the_first_run() {
    let test = |body: &str| format!("import {{ test }} from 'vitest'; {body}");
    let user = test("import { total } from '../src/price'; test('user', () => { total(1, 2); });");
    let context = test("import vm from 'node:vm'; test('a', () => { vm; '../src/price.ts'; });");
    let starts = test("import { x } from 'tinyexec'; test('a', () => { x; '--permission'; });");
    // As a package would do it.
    let hidden =
        test("import { load } from 'loads-all'; test('hidden', async () => { await load(); });");
    let package = "export const load = () => import(process.cwd() + '/src/' + 'price.ts');";
    let files = [
        (
            "node_modules/loads-all/package.json",
            r#"{"type": "module", "exports": "./i.js"}"#,
        ),
        ("node_modules/loads-all/i.js", package),
        ("tests/broken.test.ts", "throw new Error('broken');"),
        ("tests/context.test.ts", &context),
        (
            "tests/ends.test.ts",
            &test("test('a', () => { process.kill(process.pid, 'SIGKILL'); });"),
        ),
        (
            "tests/fails.test.ts",
            &test("test('a', () => { throw new Error('a'); });"),
        ),
        (
            "tests/hangs.test.ts",
            &test("test('a', () => { for (;;) {} });"),
        ),
        ("tests/hidden.test.ts", &hidden),
        ("tests/plain.test.ts", &test("test('a', () => {});")),
        (
            "tests/rejects.test.ts",
            &test("test('a', () => { Promise.reject(new Error('b')); });"),
        ),
        ("tests/starts.test.ts", &starts),
        ("tests/user.test.ts", &user),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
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
        assert_eq!(first.notes.len(), 3, "{:#?}", first.notes);
        for text in [
            "tests/context.test.ts runs code in a context of its own",
            "tests/starts.test.ts starts Node with --permission",
        ] {
            assert!(
                first.notes.iter().any(|note| note.starts_with(text)),
                "{text}"
            );
        }
        assert!(
            first.notes[2].contains("ran only to see whether"),
            "{:#?}",
            first.notes
        );
        let id = world.mutant("a + b", "a - b");
        let result = done(&mut session, Some(id), &first.plan(id).whole).await;
        assert!(result.reached);

        let chosen = ["tests/plain.test.ts", "tests/user.test.ts"].map(PathBuf::from);
        let first = session.first_run(Some(&chosen), &stop).await.unwrap();
        let mut ran: Vec<_> = first.files.iter().map(|file| file.file.clone()).collect();
        ran.sort();
        assert_eq!(ran, chosen);
        assert_eq!(first.notes, Vec::<String>::new());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn many_others_do_not_run_and_a_note_names_some() {
    let plain = "import { test } from 'vitest'; test('plain', () => {});";
    let user = "import { test } from 'vitest'; import { total } from '../src/price';
                test('user', () => { total(1, 2); });";
    let names: Vec<String> = (100..201).map(|n| format!("tests/t{n}.test.ts")).collect();
    let mut files = vec![("tests/user.test.ts", user)];
    files.extend(names.iter().map(|name| (name.as_str(), plain)));
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (session, first) = world.start().await;
        assert_eq!(first.files.len(), 1);
        let [note] = first.notes.as_slice() else {
            panic!("{:#?}", first.notes);
        };
        assert!(
            note.starts_with("101 of 102 test files did not run"),
            "{note}"
        );
        assert_eq!(note.matches("tests/t").count(), 10, "{note}");
        assert!(note.contains(" and 91 more."), "{note}");
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_program_of_an_earlier_mutant_does_not_join_the_next_one() {
    // It waits until the next mutant is on, and then loads the file.
    let late = "import fs from 'node:fs';
                const wait = setInterval(async () => {
                  if (!fs.existsSync('go')) return;
                  clearInterval(wait);
                  const { total } = await import('./price.ts');
                  // In one step, so that nobody reads it while it is empty.
                  fs.writeFileSync('said.new', String(total(1, 2)));
                  fs.renameSync('said.new', 'said');
                }, 20);";
    let test = "import fs from 'node:fs'; import { spawn } from 'node:child_process';
                import { expect, test } from 'vitest'; import { net } from '../src/price';
                test('starts', () => { net(1); });
                test('goes', async () => {
                  if (!fs.existsSync('started')) return;
                  fs.writeFileSync('go', '');
                  while (!fs.existsSync('said')) await new Promise((r) => setTimeout(r, 20));
                  expect(fs.readFileSync('said', 'utf8')).toBe('3');
                });";
    let setup = "import { spawn } from 'node:child_process'; import fs from 'node:fs';
                 export default () => {
                   const child = spawn(process.execPath, ['src/late.mjs'], { stdio: 'ignore' });
                   fs.writeFileSync('started', '');
                   return () => child.kill();
                 };";
    let files = [
        (
            "vitest.config.mjs",
            "export default { test: { globalSetup: ['./setup.mjs'] } };",
        ),
        ("setup.mjs", setup),
        ("src/late.mjs", late),
        ("tests/a.test.ts", test),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (session, first) = world.start().await;
        let total = world.mutant("a + b", "a - b");
        assert!(
            first.tests.iter().all(|t| t.state == State::Passed),
            "{first:#?}"
        );
        // It belongs to the global setup, and not to the test that ran then.
        assert!(first.outside.ids.contains(&total));
        assert!(!first.files[0].loading.contains(&total));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_test_that_vitest_refuses_fails_the_first_run() {
    let files = [
        (
            "vitest.config.mjs",
            "export default { test: { allowOnly: false } };",
        ),
        (
            "tests/a.test.ts",
            "import { test } from 'vitest'; import { total } from '../src/price';
             test.only('a', () => { total(1, 2); });",
        ),
    ];
    for major in VERSIONS {
        let world = World::new(major, &files).await;
        let (session, first) = world.start().await;
        assert_eq!(first.tests[0].state, State::Failed);
        assert!(first.tests[0].message.contains(".only"), "{first:#?}");
        session.close().await.unwrap();
    }
}

/// What vitest has compiled, as one text for each file that it keeps. Their names are hashes.
fn kept_modules(world: &World) -> Vec<String> {
    let folder = world.sandbox.runtime_dir().join("modules");
    let files = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
    let files = files.filter(|entry| entry.file_name().len() == 40);
    files
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .collect()
}

/// The names of what vitest keeps, and when each was made.
fn kept_since(world: &World) -> Vec<(PathBuf, SystemTime)> {
    let files = fs::read_dir(world.sandbox.runtime_dir().join("modules")).unwrap();
    let files = files.map(|entry| entry.unwrap());
    let files = files.filter(|entry| entry.file_name().len() == 40);
    let made = |entry: fs::DirEntry| (entry.path(), entry.metadata().unwrap().modified().unwrap());
    let mut files: Vec<_> = files.map(made).collect();
    files.sort();
    files
}

#[tokio::test]
async fn compiled_modules_are_kept_unless_something_can_change_them() {
    let test = "import { expect, test } from 'vitest'; import { total } from '../src/price';\n\
                import { now } from '../src/now';\n\
                test('a', () => { expect(total(1, 2)).toBe(3); expect(now).toBe('NOW'); });\n";
    let plugin = "let n = 0; const now = { name: 'now', transform: (code, id) =>\n\
                  id.endsWith('now.ts') ? code.replace('LATER', String(n++)) : undefined };\n";
    for major in VERSIONS {
        for (config, is_kept) in [
            ("export default {};".to_string(), true),
            (
                format!("{plugin}export default {{ plugins: [now] }};"),
                false,
            ),
            (
                "export default { define: { LATER: String(Date.now()) } };".to_string(),
                true,
            ),
        ] {
            let files = [
                ("vitest.config.mjs", config.as_str()),
                ("src/now.ts", "export const now = 'NOW'; // LATER\n"),
                ("tests/price.test.ts", test),
            ];
            let world = World::new(major, &files).await;
            let (mut session, first) = world.start().await;
            let before = kept_modules(&world);
            assert_eq!(!before.is_empty(), is_kept, "vitest {major}: {config}");
            let switched = |texts: &[String]| {
                let is_price = |t: &&String| t.contains("__chaos") && t.contains("net(a");
                texts.iter().filter(is_price).count()
            };
            assert_eq!(switched(&before), usize::from(is_kept));
            let id = world.mutant("a + b", "a - b");
            let result = done(&mut session, Some(id), &first.plan(id).whole).await;
            assert!(result.failure().is_some());
            session.close().await.unwrap();
            let made = kept_since(&world);
            // With a mutant nothing is added, and the next session does not need to either.
            let options = Options::default();
            let mut session = world.open(options).await.unwrap();
            session.know(&first);
            let result = done(&mut session, Some(id), &first.plan(id).whole).await;
            assert!(result.failure().is_some());
            let off = done(&mut session, None, &first.plan(id).whole).await;
            assert_eq!(off.failure(), None);
            session.close().await.unwrap();
            if !config.contains("Date.now") {
                assert_eq!(kept_modules(&world).len(), before.len());
                assert_eq!(kept_since(&world), made, "nothing is compiled again");
            }
            assert!(!world.repo.join("node_modules/.vitest-cache").exists());
        }
    }
}

/// While nothing changes in the copy, a session compiles each file once. After a change it does so
/// again in that run, and goes back to what it had when the copy has been put back.
#[tokio::test]
async fn nothing_is_compiled_again_while_the_copy_stays_as_it_is() {
    let test = "import { expect, test } from 'vitest'; import fs from 'node:fs';\n\
                import { total } from '../src/price';\n\
                test('a', async () => { if (total(1, 2) !== 3) fs.writeFileSync('new.txt', '');\n\
                expect((await import('../src/late')).late).toBe(1); });\n";
    for major in VERSIONS {
        let outside = TempDir::new().unwrap();
        let log = outside.path().join("log");
        let config = format!(
            "import fs from 'node:fs';\n\
             const transform = (_, id) => fs.appendFileSync({log:?}, id.split('/').pop() + ' ');\n\
             export default {{ plugins: [{{ name: 'log', transform }}] }};\n"
        );
        let files = [
            ("vitest.config.mjs", config.as_str()),
            ("src/late.ts", "export const late = 1;\n"),
            ("tests/price.test.ts", test),
        ];
        let world = World::new(major, &files).await;
        let mut session = world.open(Options::default()).await.unwrap();
        world.sandbox.states().note_loaded().unwrap();
        let stop = CancellationToken::new();
        let first = session.first_run(None, &stop).await.unwrap();
        let (writes, reads) = (
            world.mutant("a + b", "a - b"),
            world.mutant("a - 1", "a + 1"),
        );
        let mut compiled = Vec::new();
        for id in [reads, writes, writes, reads] {
            world.put_back();
            fs::write(&log, "").unwrap();
            let result = done(&mut session, Some(id), &all(&first)).await;
            assert_eq!(result.failure(), None);
            compiled.push(fs::read_to_string(&log).unwrap());
        }
        let late = "late.ts ";
        assert_eq!(compiled, ["", late, late, late], "vitest {major}");
        world.put_back();
        fs::write(&log, "").unwrap();
        done(&mut session, Some(reads), &all(&first)).await;
        assert_eq!(fs::read_to_string(&log).unwrap(), "", "vitest {major}");
        session.close().await.unwrap();
    }
}

/// Both ways to see a change in the copy: by what Linux tells, and by looking at everything.
#[test]
fn every_change_in_the_copy_shows() {
    let module = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/typescript/js/chaos_copy.mjs");
    let script = r#"
import { Copy } from MODULE;
import fs from "node:fs"; import assert from "node:assert"; import { execSync } from "node:child_process";
const top = process.argv[2]; process.chdir(top);
const sh = (text) => () => execSync(text);
const room = process.platform === "linux" ? +fs.readFileSync("/proc/sys/fs/inotify/max_queued_events") : 0;
const many = `i=0; while [ $i -lt ${room} ]; do : > f$i; i=$((i+1)); done; find . -maxdepth 1 -name "f*" -delete`;
const again = "cp -r a/gone a/other && rm -r a/gone && cp -r a/other a/gone && rm -r a/other";
const steps = [
  ["nothing", () => {}, false],
  ["a file that is written over by another process", sh("echo 2 > a/b/old"), true],
  ["its time", () => fs.utimesSync("a/b/old", 1, 1), true],
  ["its permissions", () => fs.chmodSync("a/b/old", 0o600), true],
  ["a new file", () => fs.writeFileSync("a/b/new", ""), true],
  ["another name", () => fs.renameSync("a/b/new", "a/b/newer"), true],
  ["a link that leads elsewhere", sh("ln -sfn ../a a/link"), true],
  ["a new folder", () => fs.mkdirSync("a/c/d", { recursive: true }), true],
  ["a file in the new folder", () => fs.writeFileSync("a/c/d/e", ""), true],
  ["a folder in the place of another", sh("mv a/b a/gone && mv a/c a/b"), true],
  ["a file in the folder that moved", () => fs.writeFileSync("a/b/d/e", "2"), true],
  ["a file that is gone", () => fs.rmSync("a/b/d/e"), true],
  ["what Vite writes for itself", sh("mkdir -p node_modules/.vite-temp && echo > node_modules/.vite-temp/x"), false],
  ["reading", sh("cat a/gone/old; ls -R ."), false],
  ["another copy in its place", sh("cd .. && mv copy old && cp -R old copy"), true],
  ["a file in that", () => fs.writeFileSync(top + "/a/gone/old", "3"), true],
  // More than the queue of the system holds, so that it loses what comes after.
  ["many files and then a folder in the place of another", sh(`cd ${top}; ${many}; ${again}`), true],
  ["a file in that folder", sh(`echo 4 > ${top}/a/gone/old`), true],
  ["a folder that will go away", () => fs.mkdirSync(top + "/a/x"), true],
  // Nobody hears of these, because the folder that they are in went away first.
  ["many in a folder that went away", sh(`cd ${top}; mv a/x ../x; cd ../x; ${many}; cd ${top}; ${again}`), true],
  ["a file in the folder after that", sh(`echo 5 > ${top}/a/gone/old`), true],
];
const watches = process.argv[3] === "true";
const copy = new Copy(top, watches);
for (const [what, change, shows] of steps) {
  // The clock of the file system moves in steps. Chaos waits for the next one.
  await new Promise((ok) => setTimeout(ok, 30));
  copy.begin();
  change();
  await copy.settle();
  assert.equal(copy.isChanged, shows, what);
  assert.equal(copy.watches, watches);
}
process.exit(0);
"#;
    let script = script.replace("MODULE", &format!("{module:?}"));
    for watches in [cfg!(target_os = "linux"), false] {
        let tmp = TempDir::new().unwrap();
        let top = tmp.path().join("copy");
        fs::create_dir_all(top.join("a/b")).unwrap();
        fs::create_dir(top.join("node_modules")).unwrap();
        fs::write(top.join("a/b/old"), "1").unwrap();
        symlink("b", top.join("a/link")).unwrap();
        let file = tmp.path().join("script.mjs");
        fs::write(&file, &script).unwrap();
        let mut node = std::process::Command::new("node");
        let args = [file.as_os_str(), top.as_os_str()];
        let out = node.args(args).arg(watches.to_string()).output().unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "watches: {watches}, {error}");
    }
}

#[tokio::test]
async fn memory_of_files_that_do_not_run_again_does_not_count() {
    let test = |body: &str| format!("import {{ test }} from 'vitest'; {body}");
    let user = test("import { total } from '../src/price'; test('u', () => { total(1, 2); });");
    let hidden =
        test("import { load } from 'loads-all'; test('hidden', async () => { await load(); });");
    let files = [
        (
            "node_modules/loads-all/package.json",
            r#"{"type": "module", "exports": "./i.js"}"#,
        ),
        (
            "node_modules/loads-all/i.js",
            "export const load = () => import(process.cwd() + '/src/' + 'price.ts');",
        ),
        ("tests/a.test.ts", &user),
        ("tests/b.test.ts", &test("test('plain', () => {});")),
        ("tests/c.test.ts", &hidden),
    ];
    let world = World::new(5, &files).await;
    let mut session = world.open(Options::default()).await.unwrap();
    // After those that surely use the file, and then before and after each of the other two.
    let answers = std::sync::Mutex::new(vec![30, 0, 900, 0, 10]);
    let peak = || answers.lock().unwrap().pop().unwrap();
    let stop = CancellationToken::new();
    let all = session.list(None, &stop).await.unwrap();
    let first = session.first_run_of(&all, &stop, &peak).await;
    let first = first.unwrap();
    assert_eq!(first.files.len(), 2);
    assert_eq!(first.peak, 30);
    assert!(answers.lock().unwrap().is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn nothing_is_written_to_a_cache_folder_that_the_project_names() {
    let test = "import { expect, test } from 'vitest'; import { total } from '../src/price';\n\
                import { x } from 'dep';\n\
                test('a', () => { expect(total(x, 2)).toBe(3); });\n";
    for major in VERSIONS {
        let outside = tempfile::tempdir().unwrap();
        let named = outside.path().join("cache");
        // With this Vite compiles packages too, and keeps them in the same folder.
        let config = format!(
            "export default {{ cacheDir: {:?}, test: {{ deps: {{ optimizer: {{\n\
             ssr: {{ enabled: true, include: ['dep'] }} }} }} }} }};",
            named
        );
        let files = [
            ("vitest.config.mjs", config.as_str()),
            (
                "node_modules/dep/package.json",
                r#"{"name": "dep", "main": "i.cjs"}"#,
            ),
            ("node_modules/dep/i.cjs", "exports.x = 1;"),
            ("tests/price.test.ts", test),
        ];
        let world = World::new(major, &files).await;
        let (mut session, first) = world.start().await;
        let id = world.mutant("a + b", "a - b");
        let result = done(&mut session, Some(id), &first.plan(id).whole).await;
        assert!(result.failure().is_some(), "vitest {major}");
        session.close().await.unwrap();
        assert!(!named.exists(), "vitest {major}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_test_that_crashes_leaves_no_dump() {
    let test = "import { readFileSync } from 'node:fs';\n\
                import { execFileSync } from 'node:child_process';\n\
                import { expect, test } from 'vitest'; import { total } from '../src/price';\n\
                const soft = (text: string) => /Max core file size +(\\S+)/.exec(text)![1];\n\
                test('a', () => { expect(total(1, 2)).toBe(3);\n\
                  expect(soft(readFileSync('/proc/self/limits', 'utf8'))).toBe('1');\n\
                  const child = execFileSync('cat', ['/proc/self/limits'], { encoding: 'utf8' });\n\
                  expect(soft(child)).toBe('1'); });\n";
    let world = World::new(5, &[("tests/price.test.ts", test)]).await;
    let (session, first) = world.start().await;
    assert_eq!(first.tests[0].state, State::Passed, "{first:#?}");
    session.close().await.unwrap();
}

/// Everything below a folder: folders, files with their contents, and links with where they lead.
fn tree(folder: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let mut visit = vec![folder.to_path_buf()];
    while let Some(at) = visit.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let what = match path.symlink_metadata().unwrap().file_type() {
                kind if kind.is_symlink() => format!("-> {:?}", fs::read_link(&path).unwrap()),
                kind if kind.is_dir() => {
                    visit.push(path.clone());
                    "folder".to_string()
                }
                _ => format!("{:?}", fs::read(&path).unwrap()),
            };
            lines.push(format!("{} {what}", path.display()));
        }
    }
    lines.sort();
    lines
}

/// The temporary folder of the only session of this world.
fn temporary_folder(world: &World) -> PathBuf {
    let entries = fs::read_dir(world.sandbox.runtime_dir()).unwrap();
    let folders = entries.map(|entry| entry.unwrap().path().join("t"));
    let mut folders = folders.filter(|path| path.symlink_metadata().is_ok());
    folders.next().expect("the session has a folder")
}

#[tokio::test]
async fn links_in_the_temporary_folder_lead_to_nothing_that_is_deleted() {
    // `outside` is a folder of the user, in which something appears while the audit runs.
    let link = "import fs from 'node:fs'; import os from 'node:os'; import path from 'node:path';\n\
                const link = (to, name) => { const at = path.join(os.tmpdir(), name);\n\
                  fs.rmSync(at, { force: true }); fs.symlinkSync(to, at); };\n\
                const links = (name) => { const to = 'OUTSIDE';\n\
                  const near = path.relative(fs.realpathSync(os.tmpdir()), to);\n\
                  link(to, name + '-folder'); link(near, name + '-near');\n\
                  link(to + '/own.txt', name + '-file'); link(near + '/own.txt', name + '-near-file');\n\
                  link('nowhere', name + '-broken'); link('.', name + '-circle'); };\n";
    let test = "import { expect, test } from 'vitest'; import { total } from '../src/price';\n\
                test('a', () => { links('made'); const at = path.join(os.tmpdir(), 'kept');\n\
                  fs.writeFileSync(at + '/more.txt', 'x'); fs.mkdirSync(at + '/locked');\n\
                  fs.symlinkSync('..', at + '/locked/one'); fs.symlinkSync('OUTSIDE', at + '/locked/two');\n\
                  fs.chmodSync(at + '/locked', 0); expect(total(1, 2)).toBe(3); });\n";
    for major in VERSIONS {
        let base = tempfile::tempdir().unwrap();
        let outside = base.path().canonicalize().unwrap();
        fs::create_dir_all(outside.join("deep/er")).unwrap();
        fs::write(outside.join("own.txt"), "own").unwrap();
        fs::write(outside.join("deep/er/own.txt"), "own too").unwrap();
        let place = |text: &str| text.replace("OUTSIDE", outside.to_str().unwrap());
        let config = place(&format!(
            "{link} links('kept');\n\
             fs.mkdirSync(os.tmpdir() + '/kept', {{ recursive: true }}); export default {{}};"
        ));
        let test = place(&format!("// @ts-nocheck\n{link}{test}"));
        let files = [
            ("vitest.config.mjs", &*config),
            ("tests/price.test.ts", &*test),
        ];
        let world = World::new(major, &files).await;
        let (mut session, first) = world.start().await;
        assert_eq!(first.tests[0].state, State::Passed, "{first:#?}");
        fs::write(outside.join("mine.txt"), "of the user").unwrap();
        fs::write(outside.join("deep/er/mine.txt"), "of the user").unwrap();
        let before = tree(&outside);
        let tests = first.plan(world.mutant("a + b", "a - b")).whole;
        for id in [Some(world.mutant("a + b", "a - b")), None, None] {
            let began = Instant::now();
            let result = done(&mut session, id, &tests).await;
            assert_eq!(result.failure().is_some(), id.is_some(), "{result:#?}");
            assert!(began.elapsed() < Duration::from_secs(15));
            assert_eq!(tree(&outside), before, "vitest {major}");
        }
        let temporary = temporary_folder(&world);
        assert!(temporary.join("kept-folder").is_symlink(), "vitest {major}");
        session.close().await.unwrap();
        drop(world);
        assert_eq!(tree(&outside), before, "vitest {major}");
    }
}

#[tokio::test]
async fn a_temporary_folder_that_became_a_link_is_not_followed() {
    for major in VERSIONS {
        // The folder itself, and the one it is in.
        for place in ["os.tmpdir()", "path.dirname(os.tmpdir())"] {
            let outside = tempfile::tempdir().unwrap();
            let outside = outside.path().canonicalize().unwrap();
            fs::create_dir_all(outside.join("t/deep")).unwrap();
            fs::create_dir_all(outside.join("reached")).unwrap();
            for name in ["own.txt", "t/own.txt", "t/deep/own.txt", "reached/own.txt"] {
                fs::write(outside.join(name), "own").unwrap();
            }
            let test = format!(
                "import {{ test }} from 'vitest'; import {{ total }} from '../src/price';\n\
                 import fs from 'node:fs'; import os from 'node:os'; import path from 'node:path';\n\
                 test('a', () => {{ if (total(1, 2) === 3) return; const at = {place};\n\
                   fs.renameSync(at, at + '-away'); fs.symlinkSync({:?}, at); }});\n",
                outside
            );
            let world = World::new(major, &[("tests/price.test.ts", &*test)]).await;
            let (mut session, first) = world.start().await;
            let id = world.mutant("a + b", "a - b");
            let tests = first.plan(id).whole;
            for id in [Some(id), None, Some(id), None] {
                let end = run(&mut session, id, &tests).await;
                if id.is_none() {
                    let is_fine = matches!(&end, JobEnd::Done(r) if r.failure().is_none());
                    assert!(is_fine, "vitest {major}, {place}: {end:#?}");
                }
                for name in ["own.txt", "t/own.txt", "t/deep/own.txt", "reached/own.txt"] {
                    assert!(
                        outside.join(name).exists(),
                        "vitest {major}, {place}: {name}"
                    );
                }
            }
            session.close().await.unwrap();
            drop(world);
            assert!(outside.join("t/deep/own.txt").exists());
        }
    }
}

/// What stands in for a file is no copy of it, whether a test makes it or it is in a file.
#[tokio::test]
async fn a_mock_is_no_copy_of_the_file() {
    let made = r#"
import { expect, test, vi } from "vitest";
import { total } from "../src/price";
vi.mock("../src/price", () => ({ total: () => 7 }));
test("made", () => expect(total(1, 2)).toBe(7));
"#;
    let stored = r#"
import { expect, test, vi } from "vitest";
import { total } from "../src/price";
vi.mock("../src/price");
test("stored", () => expect(total(1, 2)).toBe(8));
"#;
    let built = made.replace("test(", "import \"../dist/price.js\";\ntest(");
    let real = r#"
import { expect, test } from "vitest";
import { total } from "../src/price";
test("real", () => expect(total(1, 2)).toBe(3));
"#;
    let loaded = |file: &TestFile| !file.tokens.is_empty();
    for major in VERSIONS {
        let mut files = vec![
            ("src/__mocks__/price.ts", "export const total = () => 8;"),
            ("tests/made.test.ts", made),
            ("tests/stored.test.ts", stored),
        ];
        let (session, first) = World::new(major, &files).await.start().await;
        assert_eq!(first.others, [] as [&Path; 0], "vitest {major}");
        assert!(!first.files.iter().any(loaded), "{:?}", first.files);
        session.close().await.unwrap();

        files.push(("tests/real.test.ts", real));
        let (session, first) = World::new(major, &files).await.start().await;
        assert_eq!(first.others, [] as [&Path; 0], "vitest {major}");
        assert!(first.files.iter().any(loaded), "{:?}", first.files);
        session.close().await.unwrap();

        files.push(("dist/price.js", "export const other = 1;"));
        files.push(("tests/built.test.ts", &built));
        let (session, first) = World::new(major, &files).await.start().await;
        assert_eq!(first.others, [Path::new("dist/price.js")]);
        session.close().await.unwrap();
    }
}
