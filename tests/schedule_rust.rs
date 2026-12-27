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
async fn a_change_is_noticed_or_not() {
    let code = format!("{ADD}\n{TIMES}\npub fn less(e: i32, f: i32) -> i32 {{ e - f }}");
    let tests = "
    #[test] fn sum() { assert_eq!(add(1, 2), 3); }
    #[test] fn product() { times(4, 2); }
    #[test] #[ignore] fn left() { assert_eq!(less(3, 1), 2); }";
    let mut world = World::with(&code, tests).await.workers(4);
    let less = ("e - f", "e + f");
    let audit = world.audit(&[MINUS, DIVIDED, less]).await;
    audit.is_killed_by(MINUS, "tests::sum");
    assert_eq!(audit.of(DIVIDED), &Outcome::Survived { tests_run: 1 });
    assert_eq!(audit.of(less), &Outcome::NotReached);
    let results = &audit.results;
    assert_eq!(results.tests_used, 2);
    assert!(!results.partial && !results.no_test_loads_file);
    assert_eq!(results.unreliable_tests, Vec::<String>::new());
    let rust = results.of_rust.as_ref().unwrap();
    assert_eq!(
        (rust.tests_run, &*rust.programs),
        (2, &["a".to_string()][..])
    );
    assert!(rust.left_out.is_empty() && rust.building > Duration::ZERO);
    assert!(world.notes.is_empty(), "{:?}", world.notes);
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

#[tokio::test]
async fn a_change_that_aborts_is_noticed() {
    let tests = "    #[test] fn a() { if add(1, 2) != 3 { std::process::abort(); } }
    #[test] fn b() { if times(4, 2) != 8 { std::process::exit(0); } }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::a");
    audit.is_killed_by(DIVIDED, "tests::b");
}

#[tokio::test]
async fn a_test_that_needs_its_neighbours_is_named() {
    let tests = "
    static SEEN: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    #[test] fn a() { SEEN.lock().unwrap().push(1); assert_eq!(add(1, 2), 3); }
    #[test] fn b() { assert!(!SEEN.lock().unwrap().is_empty()); times(4, 2); }
    #[test] fn c() { times(4, 2); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    assert_eq!(audit.results.unreliable_tests, ["tests::b"]);
    audit.is_killed_by(MINUS, "tests::a");
    audit.has_survived(DIVIDED);
}

#[tokio::test]
async fn only_a_test_that_needs_its_neighbours_reaches_it() {
    let tests = "
    static SEEN: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    #[test] fn a() { SEEN.lock().unwrap().push(1); assert_eq!(add(1, 2), 3); }
    #[test] fn b() { assert!(!SEEN.lock().unwrap().is_empty()); assert_eq!(times(4, 2), 8); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::a");
    audit.is_not_measured(DIVIDED, "only reached by tests that could not be used");
}

#[tokio::test]
async fn a_neighbour_that_sees_a_kept_value_catches() {
    let once = "static KEPT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
pub fn fill(a: i32, b: i32) { KEPT.get_or_init(|| a + b); }
pub fn kept() -> Option<i32> { KEPT.get().copied() }";
    let local = "thread_local! { static KEPT: std::cell::Cell<i32> = std::cell::Cell::new(0); }
pub fn fill(a: i32, b: i32) { KEPT.set(a + b); }
pub fn kept() -> Option<i32> { Some(KEPT.get()).filter(|kept| *kept != 0) }";
    let tests = "
    #[test] fn a() { fill(1, 2); }
    #[test] fn b() { if let Some(kept) = kept() { assert_eq!(kept, 3); } }";
    // The runner gives each test a thread of its own, also with one at a time. So no `cargo test`
    // ever notices the second one.
    for (code, is_seen) in [(once, true), (local, false)] {
        let mut world = World::with(code, tests).await.workers(2);
        let audit = world.audit(&[MINUS]).await;
        if is_seen {
            audit.is_killed_by(MINUS, "tests::b");
        } else {
            audit.has_survived(MINUS);
        }
        assert!(!audit.results.partial, "{:?}", world.notes);
    }
}

#[tokio::test]
async fn without_statics_no_whole_program_runs() {
    // Each process adds the tests that it runs to a file of its own.
    let tests = "
    fn note() {
        use std::io::Write;
        let file = format!(\"OUTSIDE/pids/{}\", std::process::id());
        let mut file = std::fs::File::options().append(true).create(true).open(file).unwrap();
        file.write_all(b\"x\").unwrap();
    }
    #[test] fn a() { note(); add(1, 2); }
    #[test] fn b() { note(); }";
    let with = format!("{ADD}\npub static LAST: std::sync::Mutex<i32> = std::sync::Mutex::new(0);");
    for (code, most) in [(ADD, 1), (&*with, 2)] {
        let mut world = World::with(code, tests).await;
        fs::create_dir(world.outside("pids")).unwrap();
        let audit = world.audit(&[MINUS]).await;
        audit.has_survived(MINUS);
        let files = fs::read_dir(world.outside("pids")).unwrap();
        let counts = files.map(|file| file.unwrap().metadata().unwrap().len());
        assert_eq!(counts.max(), Some(most));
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
async fn a_test_that_reads_the_source() {
    let code = lib(
        &format!("{ADD}\n{TIMES}"),
        "    #[test] fn sum() { assert_eq!(add(1, 2), 3); }",
    );
    let mut world = World::new(&[("src/lib.rs", &code), ("tests/reads.rs", READS)]).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::sum");
    audit.is_not_measured(DIVIDED, "");
    let note = world.notes.join("\n");
    assert!(
        note.contains("it_reads") && note.contains("original file"),
        "{note}"
    );
}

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
async fn a_test_that_changes_its_mind_measures_nothing() {
    let tests = format!("{COUNT}\n    #[test] fn a() {{ if count() % 2 == 0 {{ add(1, 2); }} }}");
    let mut world = World::with(ADD, &tests).await;
    let audit = world.audit(&[MINUS]).await;
    audit.is_not_measured(MINUS, "does not do the same in every run");
}

#[tokio::test]
async fn the_first_run_is_no_proof() {
    let tests = format!(
        "{COUNT}\n    #[test] fn a() {{ add(1, 2); times(3, 2); assert!(count() % 3 != 2); }}"
    );
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), &tests).await;
    let audit = world.audit(&[MINUS, ("a + b", "a * b"), DIVIDED]).await;
    for (id, outcome) in &audit.results.outcomes {
        assert!(
            matches!(outcome, Outcome::NotMeasured { .. }),
            "{id}: {outcome:?}"
        );
    }
    assert_eq!(audit.results.unreliable_tests, ["tests::a"]);
}

/// It passes in the first run and with the change, and fails when it runs once more at the end.
#[tokio::test]
async fn the_tests_of_a_survivor_run_once_more() {
    let tests = format!("{COUNT}\n    #[test] fn a() {{ add(1, 2); assert!(count() != 2); }}");
    let mut world = World::with(ADD, &tests).await;
    let audit = world.audit(&[MINUS]).await;
    audit.is_not_measured(MINUS, "does not do the same in every run");
    assert_eq!(audit.results.unreliable_tests, ["tests::a"]);
}

/// Three tests fail once with the change and never again. The fourth is the slowest, and would
/// notice it.
#[tokio::test]
async fn after_three_doubtful_tests_a_change_is_not_measured() {
    let doubtful = |name: &str| {
        let count = COUNT.replace("count()", &format!("count_{name}()"));
        let count = count.replace("/count\"", &format!("/count_{name}\""));
        format!("{count}\n    #[test] fn {name}() {{ add(1, 2); assert!(count_{name}() != 1); }}\n")
    };
    // Only the first run decides about the order, and nothing in it comes near these seconds.
    let slow = COUNT.replace("count", "count_d")
        + "\n    #[test] fn d() {
        if count_d() == 0 { std::thread::sleep(std::time::Duration::from_secs(4)); }
        assert_eq!(add(1, 2), 3);
    }";
    let two = doubtful("a") + &doubtful("b");
    let mut world = World::with(ADD, &format!("{two}{slow}")).await;
    let audit = world.audit(&[MINUS]).await;
    audit.is_killed_by(MINUS, "tests::d");
    drop(world);
    let three = two + &doubtful("c");
    let mut world = World::with(ADD, &format!("{three}{slow}")).await;
    let audit = world.audit(&[MINUS]).await;
    audit.is_not_measured(MINUS, "failed once with it and passed the next time");
}

/// `slow` waits for `holds` when both have their change on.
#[tokio::test]
async fn a_hang_beside_others_is_tried_alone() {
    let tests = "
    const LOCK: &str = \"OUTSIDE/lock\";
    fn age() -> Option<u128> {
        let made = std::fs::metadata(LOCK).ok()?.modified().ok()?;
        Some(made.elapsed().unwrap_or_default().as_millis())
    }
    fn wait() { std::thread::sleep(std::time::Duration::from_millis(10)); }
    #[test] fn holds() {
        if times(4, 2) != 8 && age().is_none() {
            std::fs::write(LOCK, \"\").unwrap();
            loop { wait() }
        }
    }
    #[test] fn slow() {
        if add(1, 2) == 3 { return; }
        for _ in 0..100 { if age().is_none() { wait() } }
        while age().is_some_and(|age| age < 3500) { wait() }
    }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests)
        .await
        .workers(2);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.has_survived(MINUS);
    audit.has_survived(DIVIDED);
}

#[tokio::test]
async fn tests_that_write_in_the_project() {
    let tests = "
    fn write() {
        use std::io::Write;
        let file = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/data.txt\");
        let mut open = std::fs::File::options().append(true).open(file).unwrap();
        open.write_all(b\"more\\n\").unwrap();
        assert!(std::fs::read_to_string(file).unwrap().lines().count() <= 2);
    }
    #[test] fn a() { write(); assert_eq!(add(1, 2), 3); }
    #[test] fn b() { write(); times(4, 2); }
    #[test] fn c() { write(); }";
    let code = lib(&format!("{ADD}\n{TIMES}"), tests);
    let mut world = World::new(&[("src/lib.rs", &code), ("data.txt", "one\n")])
        .await
        .workers(3);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::a");
    audit.has_survived(DIVIDED);
    assert_eq!(audit.results.workers, 1);
    let why = audit.results.one_worker_reason.unwrap();
    assert!(why.contains("change files in the project"), "{why}");
    assert_eq!(audit.results.unreliable_tests, Vec::<String>::new());
}

/// The first run says nothing about this.
#[tokio::test]
async fn a_change_that_makes_the_tests_write_in_the_project() {
    let tests = "
    const FILE: &str = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/made\");
    #[test] fn a() { if add(1, 2) != 3 { std::fs::write(FILE, \"\").unwrap(); } }
    #[test] fn b() { if times(4, 2) != 8 { assert!(!std::fs::exists(FILE).unwrap()); } }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests)
        .await
        .workers(2);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.has_survived(MINUS);
    audit.has_survived(DIVIDED);
}

#[tokio::test]
async fn a_test_that_runs_cargo() {
    let test = "
#[test]
fn it_runs() {
    let mut cargo = std::process::Command::new(env!(\"CARGO\"));
    let folder = env!(\"CARGO_MANIFEST_DIR\");
    let output = cargo.args([\"run\", \"-q\"]).current_dir(folder).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), \"3\\n\", \"{output:?}\");
}";
    let mut world = World::new(&[
        ("src/lib.rs", ADD),
        (
            "src/main.rs",
            "fn main() { println!(\"{}\", a::add(1, 2)); }",
        ),
        ("tests/runs.rs", test),
    ])
    .await;
    let audit = world.audit(&[MINUS]).await;
    let outcome = audit.of(MINUS);
    assert!(
        matches!(
            outcome,
            Outcome::Killed { .. } | Outcome::NotMeasured { .. }
        ),
        "{outcome:?}"
    );
    if !matches!(outcome, Outcome::Killed { .. }) {
        let named = audit.results.unreliable_tests.join(" ") + &world.notes.join(" ");
        assert!(named.contains("it_runs"), "{named}");
    }
}

#[tokio::test]
async fn lost_is_not_measured() {
    let code = lib(
        &format!("{ADD}\n{TIMES}"),
        "    #[test] fn product() { assert_eq!(times(4, 2), 8); }",
    );
    let test = "
#[test]
fn it_starts() {
    let program = env!(\"CARGO_BIN_EXE_a\");
    assert!(std::process::Command::new(program).env_clear().status().unwrap().success());
}";
    let main = "fn main() { println!(\"{}\", a::add(1, 2) + a::times(4, 2)); }";
    let files = [
        ("src/lib.rs", &*code),
        ("src/main.rs", main),
        ("tests/it.rs", test),
    ];
    let mut world = World::new(&files).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_not_measured(MINUS, "Chaos cannot switch mutants on");
    audit.is_killed_by(DIVIDED, "tests::product");
}

#[tokio::test]
async fn one_thread_or_many() {
    let code = "
pub fn add(a: i32, b: i32) -> i32 { a + b }
pub fn times(c: i32, d: i32) -> i32 { c * d }
pub fn most(e: i32, f: i32) -> i32 { if e > f { e } else { f } }
pub fn is_small(g: i32) -> bool { g < 10 && g != 4 }
pub fn never(h: i32) -> i32 { h - 1 }";
    let tests = "
    #[test] fn a() { assert_eq!(add(1, 2), 3); }
    #[test] fn b() { times(4, 2); }
    #[test] fn c() { assert_eq!(most(4, 2), 4); }
    #[test] fn d() { assert_eq!(most(4, 4), 4); assert!(is_small(3)); }
    #[test] fn e() { assert!(!is_small(30)); }";
    let mut all = Vec::new();
    for count in [1, 4] {
        let mut world = World::with(code, tests).await.workers(count);
        let audit = world.audit(&[]).await;
        assert_eq!(audit.results.workers, count);
        // Another test can be the quickest.
        let words = audit
            .results
            .outcomes
            .values()
            .map(|outcome| match outcome {
                Outcome::Killed { .. } => "killed".to_string(),
                other => format!("{other:?}"),
            });
        all.push(words.collect::<Vec<_>>());
    }
    assert_eq!(all[0], all[1]);
    assert!(all[0].len() > 10, "{:?}", all[0]);
    for word in ["killed", "Survived { tests_run: 1 }", "NotReached"] {
        assert!(all[0].iter().any(|it| it == word), "{word}: {:?}", all[0]);
    }
}

#[tokio::test]
async fn a_kill_by_memory_counts() {
    let code = "pub fn fill(count: i64) -> usize {
    let mut pages = Vec::new();
    let mut at = 0i64;
    while at != count { pages.push([1u8; 4096]); at = at + 1; }
    pages.len()
}";
    let tests = "    #[test] fn a() { assert_eq!(fill(3), 3); }";
    let mut world = World::with(code, tests).await;
    let change = ("at + 1", "at - 1");
    let audit = world.audit(&[change]).await;
    audit.is_killed_by(change, "tests::a");
}

#[tokio::test]
async fn a_change_that_never_ends_is_a_timeout() {
    let code = "pub fn wait(count: i64) -> i64 {
    let mut at = 0i64;
    while at < count { at = at + 1; }
    at
}";
    let tests = "    #[test] fn a() { assert_eq!(wait(3), 3); }";
    let mut world = World::with(code, tests).await.workers(2);
    let change = ("at + 1", "at * 1");
    let audit = world.audit(&[change]).await;
    assert_eq!(audit.of(change), &Outcome::TimedOut);
}

#[tokio::test]
async fn tests_with_one_name_are_told_apart() {
    let test = "#[test] fn sum() { a::add(1, 2); }";
    let other = "#[test] fn sum() { assert_eq!(a::add(1, 2), 3); }";
    let files = [
        ("src/lib.rs", ADD),
        ("tests/one.rs", test),
        ("tests/two.rs", other),
    ];
    let mut world = World::new(&files).await;
    let audit = world.audit(&[MINUS]).await;
    audit.is_killed_by(MINUS, "sum (two)");
}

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

#[tokio::test]
async fn a_test_without_a_turn_makes_the_audit_partial() {
    let tests = "
    #[test] fn a() { assert_eq!(add(1, 2), 3); }
    #[test] fn b() { times(4, 2); std::thread::sleep(std::time::Duration::from_secs(600)); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests).await;
    world.settings.time_limit = Duration::from_secs(45);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::a");
    audit.is_not_measured(DIVIDED, "no time for the others");
    assert!(audit.results.partial);
    assert_eq!(audit.results.still_running.as_deref(), Some("tests::b"));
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

/// With the change on, the test asks for the busy programs and needs 400 ms of their processor. That
/// takes 6 seconds beside them.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_time_limit_knows_a_busy_machine() {
    let tests = "
    unsafe extern \"C\" { fn sched_setaffinity(of: i32, size: usize, set: *const u64) -> i32; }
    #[repr(C)] #[derive(Default)] struct Time { seconds: i64, nanos: i64 }
    unsafe extern \"C\" { fn clock_gettime(clock: i32, time: *mut Time) -> i32; }
    fn used() -> i64 {
        let mut time = Time::default();
        unsafe { clock_gettime(2, &mut time) };
        time.seconds * 1000 + time.nanos / 1_000_000
    }
    #[test] fn a() {
        if add(1, 2) == 3 { return; }
        let mut set = [0u64; 16];
        set[CPU / 64] = 1 << (CPU % 64);
        assert_eq!(unsafe { sched_setaffinity(0, 128, set.as_ptr()) }, 0);
        std::fs::write(\"OUTSIDE/busy\", \"\").unwrap();
        while !std::fs::exists(\"OUTSIDE/on\").unwrap() { std::thread::yield_now(); }
        let began = used();
        while used() < began + 400 {}
    }";
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"));
    let first = allowed.unwrap().trim().split([',', '-']).next().unwrap();
    let cpu: usize = first.parse().unwrap();
    let mut world = World::with(ADD, &tests.replace("CPU", &cpu.to_string())).await;
    let (busy, on) = (world.outside("busy"), world.outside("on"));
    let begin = async {
        while !busy.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let others = Others::on(cpu);
        fs::write(on, "").unwrap();
        others
    };
    let (audit, _others) = tokio::join!(world.audit(&[MINUS]), begin);
    audit.has_survived(MINUS);
}

/// Eight sums, of which nothing is checked by `CALLS`.
const SUMS: &str = "pub fn sums(a: i32, b: i32) -> [i32; 8] {
    [a + b, a + b + 1, a + b + 2, a + b + 3, a + b + 4, a + b + 5, a + b + 6, a + b + 7]
}";

/// A test that has a file for itself, as long as it does not run beside itself.
fn uses_a_file(name: &str, file: &str, code: &str, millis: usize) -> String {
    format!(
        "#[test] fn {name}() {{
    {code}
    let file = {file};
    assert!(!std::fs::exists(file).unwrap());
    std::fs::write(file, \"\").unwrap();
    std::thread::sleep(std::time::Duration::from_millis({millis}));
    std::fs::remove_file(file).unwrap();
}}
"
    )
}

impl Audited {
    #[track_caller]
    fn all_have_survived(&self) {
        assert!(self.results.outcomes.len() >= 20);
        for (id, outcome) in &self.results.outcomes {
            let has_survived = matches!(outcome, Outcome::Survived { .. });
            assert!(has_survived, "{id}: {outcome:?}");
        }
        let unreliable = &self.results.unreliable_tests;
        assert!(unreliable.is_empty(), "{unreliable:?}");
    }
}

#[tokio::test]
async fn a_test_never_runs_beside_itself() {
    let test = uses_a_file("a", "\"OUTSIDE/out.txt\"", "sums(1, 2);", 25);
    for _ in 0..3 {
        let mut world = World::with(SUMS, &test).await.workers(4);
        let audit = world.audit(&[]).await;
        audit.all_have_survived();
        assert_eq!(audit.results.workers, 4);
        assert!(world.notes.is_empty(), "{:?}", world.notes);
    }
}

/// `cargo test` runs one program after the other too.
#[tokio::test]
async fn programs_do_not_run_beside_each_other() {
    let file = "\"OUTSIDE/out.txt\"";
    let one = uses_a_file("one", file, "a::sums(1, 2);", 400);
    let two = uses_a_file("two", file, "a::sums(1, 2);", 400);
    let files = [
        ("src/lib.rs", SUMS),
        ("tests/one.rs", &one),
        ("tests/two.rs", &two),
    ];
    let mut world = World::new(&files).await.workers(4);
    let audit = world.audit(&[("a + b", "a - b")]).await;
    audit.has_survived(("a + b", "a - b"));
    let results = &audit.results;
    assert_eq!((results.workers, results.one_worker_reason), (4, None));
    assert!(results.unreliable_tests.is_empty() && world.notes.is_empty());
}

/// Nothing notices a change, and none makes the code panic. `a` and `b` only disturb each other with
/// a change on, and not every time.
#[tokio::test]
async fn what_a_neighbour_does_with_its_change_is_no_proof() {
    let one = |name: &str, at: usize| {
        format!("pub fn {name}{at}(a: i32, b: i32) -> i32 {{ a + b + {at} }}\n")
    };
    let code: String = (1..7).map(|at| one("a", at) + &one("b", at)).collect();
    let test = |name: &str| {
        let calls: Vec<String> = (1..7).map(|at| format!("{name}{at}(1, 2)")).collect();
        format!(
            "    #[test] fn {name}() {{
        let is_right = [{}] == [4, 5, 6, 7, 8, 9];
        let file = \"OUTSIDE/shared\";
        let _ = std::fs::remove_file(file);
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
        for _ in 0..10 {{
            if !is_right && now % 2 == 0 {{ std::fs::write(file, \"{name}\").unwrap(); }}
            std::thread::sleep(std::time::Duration::from_millis(3));
            let other = std::fs::read_to_string(file).unwrap_or_default();
            assert!(other.is_empty() || other == \"{name}\");
        }}
    }}\n",
            calls.join(", ")
        )
    };
    let tests = test("a") + &test("b");
    for _ in 0..3 {
        let mut world = World::with(&code, &tests).await.workers(4);
        world.audit(&[]).await.all_have_survived();
    }
}

#[tokio::test]
async fn the_folder_of_cargo_for_tests_is_a_part_of_the_copy() {
    let file = "concat!(env!(\"CARGO_TARGET_TMPDIR\"), \"/out.txt\")";
    let test = uses_a_file("a", file, "a::sums(1, 2);", 25);
    for _ in 0..2 {
        let files = [("src/lib.rs", SUMS), ("tests/it.rs", &*test)];
        let mut world = World::new(&files).await.workers(4);
        let audit = world.audit(&[]).await;
        audit.all_have_survived();
        assert_eq!(audit.results.workers, 1);
        let why = audit.results.one_worker_reason.unwrap();
        assert!(why.contains("CARGO_TARGET_TMPDIR"), "{why}");
    }
    // It only passes when there is nothing yet, and leaves something behind.
    let leaves = "#[test] fn a() {
    let folder = std::path::Path::new(env!(\"CARGO_TARGET_TMPDIR\"));
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 0);
    std::fs::create_dir(folder.join(\"made\")).unwrap();
    std::fs::write(folder.join(\"made/out.txt\"), \"\").unwrap();
    a::sums(1, 2);
}";
    let files = [("src/lib.rs", SUMS), ("tests/it.rs", leaves)];
    let mut world = World::new(&files).await;
    world.audit(&[]).await.all_have_survived();
}

/// It fails twice with the change, and without it as well.
#[tokio::test]
async fn a_test_that_goes_on_failing_proves_nothing() {
    let tests =
        format!("{COUNT}\n    #[test] fn a() {{ add(1, 2); times(4, 2); assert!(count() == 0); }}");
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), &tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_not_measured(MINUS, "now also fails without it");
    audit.is_not_measured(DIVIDED, "could not be used");
    assert_eq!(audit.results.unreliable_tests, ["tests::a"]);
}

#[tokio::test]
async fn tests_that_only_clash_with_each_other_get_one_lane() {
    let file = "\"OUTSIDE/out.txt\"";
    let tests =
        uses_a_file("a", file, "add(1, 2);", 500) + &uses_a_file("b", file, "times(4, 2);", 500);
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), &tests)
        .await
        .workers(4);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.has_survived(MINUS);
    audit.has_survived(DIVIDED);
    let results = &audit.results;
    assert_eq!(results.workers, 1);
    let why = results.one_worker_reason.unwrap();
    assert!(why.contains("side by side"), "{why}");
    assert_eq!(results.unreliable_tests, Vec::<String>::new());
}

/// The count is of the runs in which `b` can see what `a` has kept, so of the whole program: one
/// without the change, two with it, and one without it.
#[tokio::test]
async fn a_whole_program_needs_the_same_proof() {
    let code = "static KEPT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
pub fn fill(a: i32, b: i32) { KEPT.get_or_init(|| a + b); }
pub fn is_filled() -> bool { KEPT.get().is_some() }";
    let cases = [
        ("assert!(count() != 1);", "", "passed the next time"),
        ("assert!(count() == 0);", "", "now also fails without it"),
        // First `b` fails and then `c`.
        (
            "assert!(count() != 1);",
            "assert!(count_c() != 2);",
            "not do the same in every run",
        ),
    ];
    for (b, c, why) in cases {
        let count_c = COUNT.replace("count", "count_c");
        let tests = format!(
            "{COUNT}{count_c}
    #[test] fn a() {{ fill(1, 2); }}
    #[test] fn b() {{ if is_filled() {{ {b} }} }}
    #[test] fn c() {{ if is_filled() {{ {c} }} }}"
        );
        let mut world = World::with(code, &tests).await;
        let audit = world.audit(&[MINUS]).await;
        audit.is_not_measured(MINUS, why);
    }
}

/// Alone each test is quick. Together they do not end.
#[tokio::test]
async fn whole_programs_without_time_are_named() {
    let code = "static KEPT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
pub fn fill(a: i32, b: i32) { KEPT.get_or_init(|| a + b); }
pub fn is_filled() -> bool { KEPT.get().is_some() }";
    let tests = "
    #[test] fn a() { fill(1, 2); }
    #[test] fn b() { while is_filled() { std::thread::yield_now(); } }";
    let mut world = World::with(code, tests).await;
    world.settings.time_limit = Duration::from_secs(30);
    let audit = world.audit(&[MINUS]).await;
    audit.has_survived(MINUS);
    assert!(audit.results.partial);
    let notes = world.notes.join("\n");
    assert!(
        notes.starts_with("1 change that survived was not tried with all tests in one process"),
        "{notes}"
    );
}

#[tokio::test]
async fn a_changed_environment_is_kept_too() {
    let code = "pub fn set_mode(a: i32, b: i32) {
    unsafe { std::env::set_var(\"A_MODE\", (a + b).to_string()) }
}";
    let tests = "
    #[test] fn a() { set_mode(1, 2); }
    #[test] fn b() { if let Ok(mode) = std::env::var(\"A_MODE\") { assert_eq!(mode, \"3\"); } }";
    let mut world = World::with(code, tests).await;
    world.audit(&[MINUS]).await.is_killed_by(MINUS, "tests::b");
}

#[tokio::test]
async fn what_another_file_can_keep_is_told() {
    let code = "pub mod cache;\npub fn fill(a: i32, b: i32) { cache::fill(a + b); }";
    let once = "static KEPT: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
pub fn fill(a: i32) { KEPT.get_or_init(|| a); }
pub fn kept() -> Option<i32> { KEPT.get().copied() }";
    let fixed = "static NAMES: &[&str] = &[\"a\"];
pub fn fill(a: i32) { std::hint::black_box((a, NAMES)); }
pub fn kept() -> Option<i32> { None }";
    let both = "
    #[test] fn a() { fill(1, 2); }
    #[test] fn b() { if let Some(kept) = cache::kept() { assert_eq!(kept, 3); } }";
    let noticed = "
    #[test] fn a() { fill(1, 2); assert!(cache::kept().is_none_or(|kept| kept == 3)); }
    #[test] fn b() {}";
    let alone = "    #[test] fn a() { fill(1, 2); }";
    let cases = [
        (once, both, true),
        (fixed, both, false),
        (once, noticed, false),
        (once, alone, false),
    ];
    for (cache, tests, is_told) in cases {
        let files = [("src/lib.rs", &*lib(code, tests)), ("src/cache.rs", cache)];
        let mut world = World::new(&files).await;
        let audit = world.audit(&[MINUS]).await;
        assert!(!audit.results.partial);
        let notes = world.notes.join("\n");
        if is_told {
            audit.has_survived(MINUS);
            assert_eq!(world.notes.len(), 1, "{notes}");
            assert!(notes.starts_with("1 change that survived"), "{notes}");
            assert!(notes.contains("src/cache.rs"), "{notes}");
        } else {
            assert_eq!(notes, "");
        }
    }
}
