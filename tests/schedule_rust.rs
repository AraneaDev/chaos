//! An audit of a Rust file, with the real cargo.

mod common;
#[path = "common/rust.rs"]
#[allow(dead_code)]
mod rust;

use chaos::config::Settings;
use chaos::limits::Machine;
use chaos::mutant::Outcome;
use chaos::rust::schedule::{Context, test_mutants};
use chaos::schedule::{Failure, Results};
use rust::{Opened, Repo};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

/// The machine is shared with the person who works on it.
static AUDITS: Semaphore = Semaphore::const_new(1);

/// A package `a` with room beside it for what tests keep outside of it. In its files `OUTSIDE` is
/// that folder.
struct World {
    repo: Repo,
    settings: Settings,
    notes: Vec<String>,
    _permit: SemaphorePermit<'static>,
}

struct Audited {
    opened: Opened,
    results: Results,
}

/// Code of the file, and tests in the usual module.
fn lib(code: &str, tests: &str) -> String {
    format!("{code}\n#[cfg(test)]\nmod tests {{\n    use super::*;\n{tests}\n}}\n")
}

const ADD: &str = "pub fn add(a: i32, b: i32) -> i32 { a + b }";
const MINUS: (&str, &str) = ("a + b", "a - b");
const TIMES: &str = "pub fn times(c: i32, d: i32) -> i32 { c * d }";
const DIVIDED: (&str, &str) = ("c * d", "c / d");

impl World {
    async fn new(files: &[(&str, &str)]) -> World {
        let permit = AUDITS.acquire().await.unwrap();
        let repo = Repo::package(&[]);
        for (name, text) in files {
            let text = text.replace("OUTSIDE", repo.base.to_str().unwrap());
            repo.write(&format!("repo/{name}"), &text);
        }
        World {
            repo,
            settings: Settings {
                workers: Some(1),
                ..Settings::default()
            },
            notes: Vec::new(),
            _permit: permit,
        }
    }

    async fn with(code: &str, tests: &str) -> World {
        World::new(&[("src/lib.rs", &lib(code, tests))]).await
    }

    fn workers(mut self, count: usize) -> World {
        self.settings.workers = Some(count);
        self
    }

    fn outside(&self, name: &str) -> PathBuf {
        self.repo.base.join(name)
    }

    /// Only with these changes, or with all of the file when there are none.
    async fn audit(&mut self, changes: &[(&str, &str)]) -> Audited {
        let (opened, results) = self.try_audit(changes, CancellationToken::new()).await;
        let results = results.unwrap_or_else(|failure| panic!("{failure}\n{failure:#?}"));
        Audited { opened, results }
    }

    async fn fail(&mut self) -> Failure {
        let (_, results) = self.try_audit(&[], CancellationToken::new()).await;
        results.unwrap_err()
    }

    async fn try_audit(
        &mut self,
        changes: &[(&str, &str)],
        stop: CancellationToken,
    ) -> (Opened, Result<Results, Failure>) {
        let base = &self.repo.base;
        let before = files_in(&base.join("repo"));
        let mut opened = self.repo.open("src/lib.rs", &self.settings);
        if !changes.is_empty() {
            opened = opened.only(changes);
        }
        let folder = self.repo.folder();
        let context = Context {
            project: &opened.project,
            workspace: &opened.workspace,
            sandbox: &opened.sandbox,
            source: &opened.source,
            found: &opened.found,
            mutants: &opened.found.mutants,
            settings: &self.settings,
            deadline: Instant::now() + self.settings.time_limit,
            machine: &|| Machine {
                cores: 5,
                ..Machine::now()
            },
            token: 7,
            folder: &folder,
        };
        let results = test_mutants(&context, stop, |_| (), &mut self.notes).await;
        let running = processes_in(base);
        assert!(running.is_empty(), "{running:?}");
        let after = files_in(&base.join("repo"));
        assert!(after == before, "the project has changed");
        if let Ok(results) = &results {
            let ids = opened.found.mutants.iter().map(|m| &m.id);
            assert!(results.outcomes.keys().eq(ids));
        }
        (opened, results)
    }
}

impl Audited {
    fn of(&self, (original, new): (&str, &str)) -> &Outcome {
        &self.results.outcomes[&self.opened.id(original, new)]
    }

    #[track_caller]
    fn is_killed_by(&self, change: (&str, &str), name: &str) {
        match self.of(change) {
            Outcome::Killed { test } => assert_eq!(test, name),
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    fn has_survived(&self, change: (&str, &str)) {
        let outcome = self.of(change);
        assert!(matches!(outcome, Outcome::Survived { .. }), "{outcome:?}");
    }

    #[track_caller]
    fn is_not_measured(&self, change: (&str, &str), why: &str) {
        match self.of(change) {
            Outcome::NotMeasured { reason } => assert!(reason.contains(why), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
}

/// All files and links below a folder, each with when it changed.
fn files_in(folder: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                folders.push(path.clone());
            }
            found.insert(path, meta.modified().unwrap());
        }
    }
    found
}

/// The commands of processes that have this folder in them.
fn processes_in(base: &Path) -> Vec<String> {
    let output = std::process::Command::new("ps")
        .args(["-axo", "args="])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let base = base.to_str().unwrap();
    let all = text.lines().filter(|command| command.contains(base));
    all.map(str::to_string).collect()
}

#[tokio::test]
async fn no_test_reaches_it() {
    let mut world = World::with(ADD, "    #[test] fn other() {}").await;
    let audit = world.audit(&[MINUS]).await;
    assert_eq!(audit.of(MINUS), &Outcome::NotReached);
    assert!(audit.results.no_test_loads_file);
    assert!(!audit.results.partial);
}

#[tokio::test]
async fn a_test_that_always_fails_stops_the_audit() {
    let tests = "
    #[test] fn good() { assert_eq!(add(1, 2), 3); }
    #[test] fn bad() { assert_eq!(add(1, 2), 4, \"it says so\"); }";
    let mut world = World::with(ADD, tests).await.workers(2);
    match world.fail().await {
        Failure::TestsFail { names, output } => {
            assert_eq!(names, ["tests::bad"]);
            assert!(output.contains("it says so"), "{output}");
        }
        other => panic!("{other:?}"),
    }
}

/// The first run and the one on the original file end by a signal, which no machine sends.
#[tokio::test]
async fn a_test_that_always_aborts_stops_the_audit() {
    let mut world = World::with(
        ADD,
        "    #[test] fn bad() { add(1, 2); std::process::abort(); }",
    )
    .await;
    match world.fail().await {
        Failure::TestsFail { names, .. } => assert_eq!(names, ["tests::bad"]),
        other => panic!("{other:?}"),
    }
}

const READS: &str = "
#[test]
fn it_reads() {
    let source = include_str!(\"../src/lib.rs\");
    assert!(source.contains(\"-> i32 { c * d }\"));
    assert_eq!(a::times(4, 2), 8);
}";

#[tokio::test]
async fn when_every_test_reads_the_source_the_audit_stops() {
    let mut world = World::new(&[("src/lib.rs", TIMES), ("tests/reads.rs", READS)]).await;
    match world.fail().await {
        Failure::BrokenBySwitches { names } => assert_eq!(names, ["it_reads"]),
        other => panic!("{other:?}"),
    }
}

/// Counts its runs in a file outside of the project, and gives how many there were before.
const COUNT: &str = "
    fn count() -> usize {
        let file = \"OUTSIDE/count\";
        let before = std::fs::read(file).unwrap_or_default().len();
        std::fs::write(file, vec![0; before + 1]).unwrap();
        before
    }";

#[tokio::test]
async fn an_audit_that_is_cancelled_leaves_nothing() {
    let tests = "    #[test] fn a() { add(1, 2); std::fs::write(\"OUTSIDE/on\", \"\").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(600)); }";
    let mut world = World::with(ADD, tests).await;
    let (stop, on) = (CancellationToken::new(), world.outside("on"));
    let cancel = async {
        while !on.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.cancel();
    };
    let audit = world.try_audit(&[MINUS], stop.clone());
    let ((_, results), ()) = tokio::join!(audit, cancel);
    assert_eq!(results.unwrap_err(), Failure::Cancelled);
}

/// Fifteen programs that keep one processor busy.
#[cfg(target_os = "linux")]
struct Others {
    programs: Vec<std::process::Child>,
}

#[cfg(target_os = "linux")]
impl Others {
    fn on(cpu: usize) -> Others {
        let one = || {
            let busy = format!("while [ -d /proc/{} ]; do :; done", std::process::id());
            let mut command = std::process::Command::new("taskset");
            command.args(["-c", &cpu.to_string(), "sh", "-c", &busy]);
            command.spawn().unwrap()
        };
        Others {
            programs: (0..15).map(|_| one()).collect(),
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Others {
    fn drop(&mut self) {
        for program in &mut self.programs {
            program.kill().unwrap();
            program.wait().unwrap();
        }
    }
}
