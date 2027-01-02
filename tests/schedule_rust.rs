//! An audit of a Rust file, with the real cargo.

mod common;
#[path = "common/rust.rs"]
#[allow(dead_code)]
mod rust;
#[path = "common/rust_audit.rs"]
#[allow(dead_code)]
mod rust_audit;

use chaos::left_out::Reach;
use chaos::mutant::Outcome;
use chaos::schedule::Failure;
use rust_audit::*;
use std::fs;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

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

/// It fails on the original file too, so it is left out. What it runs is a possible weak spot when no
/// other test notices it, and so is what no other test gets to.
#[tokio::test]
async fn a_test_that_always_fails_is_left_out() {
    let halves = "pub fn half(e: i32) -> i32 { e / 2 }\npub fn less(f: i32) -> i32 { f - 9 }";
    let tests = "
    #[test] fn good() { assert_eq!(add(1, 2), 3); half(4); }
    #[test] fn bad() { add(1, 2); half(4); times(4, 2); assert!(false); less(1); }";
    let code = format!("{ADD}\n{TIMES}\n{halves}");
    let mut world = World::with(&code, tests).await.workers(2);
    let (half, less) = (("e / 2", "e * 2"), ("f - 9", "f + 9"));
    let audit = world.audit(&[MINUS, DIVIDED, half, less]).await;
    audit.is_killed_by(MINUS, "tests::good");
    audit.is_possible(half, Reach::Also, &["tests::bad"]);
    audit.is_possible(DIVIDED, Reach::Only, &["tests::bad"]);
    audit.is_possible(less, Reach::Maybe, &["tests::bad"]);
    assert_eq!(audit.results.failing_tests, ["tests::bad"]);
    assert!(audit.results.unreliable_tests.is_empty());
    assert!(!audit.results.partial, "{:?}", world.notes);
}

#[tokio::test]
async fn the_audit_stops_when_every_test_fails() {
    let tests = "
    #[test] fn bad() { assert_eq!(add(1, 2), 4, \"it says so\"); }";
    let mut world = World::with(ADD, tests).await.workers(2);
    match world.fail().await {
        Failure::CargoTestsFail { names, output, .. } => {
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
        Failure::CargoTestsFail { names, .. } => assert_eq!(names, ["tests::bad"]),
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
async fn a_test_that_needs_its_neighbours_judges_beside_them() {
    let tests = "
    static SEEN: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    #[test] fn a() { SEEN.lock().unwrap().push(1); assert_eq!(add(1, 2), 3); }
    #[test] fn b() { assert!(!SEEN.lock().unwrap().is_empty()); assert_eq!(times(4, 2), 8); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::a");
    audit.is_killed_by(DIVIDED, "tests::b");
}

#[tokio::test]
async fn what_a_test_lets_through_beside_its_neighbours_is_a_sure_weak_spot() {
    let tests = "
    static SEEN: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    #[test] fn a() { SEEN.lock().unwrap().push(1); assert_eq!(add(1, 2), 3); }
    #[test] fn b() { assert!(!SEEN.lock().unwrap().is_empty()); times(4, 2); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests).await;
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::a");
    audit.has_survived(DIVIDED);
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
    #[test] fn c() { assert_eq!(times(2, 3), 6); }
    #[test] fn b() { if let Some(kept) = kept() { assert_eq!(kept, 3); } }";
    // The runner gives each test a thread of its own, also with one at a time. So no `cargo test`
    // ever notices the second one.
    for (code, is_seen) in [(once, true), (local, false)] {
        // By then another change was the last one to be tried.
        let code = format!("{code}\n{TIMES}");
        let mut world = World::with(&code, tests).await.workers(2);
        let audit = world.audit(&[MINUS, DIVIDED]).await;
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
    audit.is_possible(DIVIDED, Reach::Maybe, &["it_reads"]);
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
    audit.is_possible(MINUS, Reach::Only, &["tests::a"]);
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
            matches!(outcome, Outcome::Possible { .. }),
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
    audit.is_possible(MINUS, Reach::Only, &["tests::a"]);
    assert_eq!(audit.results.unreliable_tests, ["tests::a"]);
}

/// Three tests fail once with the change and never again. The fourth is the slowest, and would
/// notice it.
#[tokio::test]
async fn doubtful_tests_do_not_keep_the_others_from_answering() {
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
    // Nothing may say that `d` does not notice it without having asked.
    audit.is_killed_by(MINUS, "tests::d");
}

/// Such as a lock that is gone the next time. `cargo test` would have shown it.
#[tokio::test]
async fn a_hang_that_does_not_come_back_is_a_doubt() {
    let tests = "
    #[test] fn holds() {
        if times(4, 2) != 8 && std::fs::create_dir(\"OUTSIDE/lock\").is_ok() {
            loop { std::thread::sleep(std::time::Duration::from_millis(10)); }
        }
    }
    #[test] fn sum() { add(1, 2); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests)
        .await
        .workers(2);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.has_survived(MINUS);
    audit.is_possible(DIVIDED, Reach::Only, &["tests::holds"]);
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

/// The memory is gone again before the test ends, and nothing else tells of it.
#[tokio::test]
async fn a_short_peak_counts_only_when_it_comes_of_the_change() {
    let code = "pub fn take(a: usize, b: usize) -> bool { vec![1u8; (a - b) << 20][7] == 1 }";
    let tests = "    #[test] fn a() { assert!(take(310, 300)); }";
    let change = ("a - b", "a + b");
    let mut world = World::with(code, tests).await;
    world
        .audit(&[change])
        .await
        .is_killed_by(change, "tests::a");
    // Only so many of them can be there at once.
    drop(world);

    let tests = "    #[test] fn a() { assert_eq!(vec![1u8; 600 << 20][7], 1); add(1, 2); }";
    let mut world = World::with(ADD, tests).await;
    world.settings.memory_limit_mb = Some(200);
    // It fails without a change as well, so it is left out.
    let audit = world.audit(&[MINUS]).await;
    audit.is_possible(MINUS, Reach::Only, &["tests::a"]);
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

/// So that a program has a test for each of four workers.
const THREE_MORE: &str = "#[test] fn x() {}\n#[test] fn y() {}\n#[test] fn z() {}\n";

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
    let test = uses_a_file("a", "\"OUTSIDE/out.txt\"", "sums(1, 2);", 25) + THREE_MORE;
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
    let one = uses_a_file("one", file, "a::sums(1, 2);", 400) + THREE_MORE;
    let two = uses_a_file("two", file, "a::sums(1, 2);", 400) + THREE_MORE;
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

/// A port that nothing uses now.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Without its server `answers` fails, but the one of a neighbour with another change is as good.
async fn a_server_of_another_change(has_two_programs: bool) {
    let code = format!(
        "pub fn start(port: u16) -> Option<std::net::TcpListener> {{ \
         std::net::TcpListener::bind((\"127.0.0.1\", port)).ok() }}\n{SUMS}"
    );
    let port = free_port();
    let answers = format!(
        "#[test] fn answers() {{
            let _server = a::start({port});
            let connect = || std::net::TcpStream::connect((\"127.0.0.1\", {port})).is_ok();
            assert!((0..20).any(|_| {{
                std::thread::sleep(std::time::Duration::from_millis(3));
                connect()
            }}));
        }}\n"
    );
    let starts = format!(
        "#[test] fn starts() {{
            let _server = a::start({port});
            a::sums(1, 2);
            std::thread::sleep(std::time::Duration::from_millis(80));
        }}\n"
    );
    let files = match has_two_programs {
        true => vec![
            ("src/lib.rs", code.clone()),
            ("tests/answers.rs", answers + THREE_MORE),
            ("tests/starts.rs", starts + THREE_MORE),
        ],
        false => vec![
            ("src/lib.rs", code.clone()),
            ("tests/both.rs", answers + &starts + THREE_MORE),
        ],
    };
    let files: Vec<(&str, &str)> = files.iter().map(|(at, text)| (*at, &**text)).collect();
    for _ in 0..2 {
        let mut world = World::new(&files).await.workers(4);
        let audit = world.audit(&[]).await;
        let mut all = audit.opened.found.mutants.iter();
        let none = all.find(|m| m.replacement.contains("None")).unwrap();
        let outcome = &audit.results.outcomes[&none.id];
        let killed = |by: &str| matches!(outcome, Outcome::Killed { test } if test == by);
        assert!(killed("answers"), "{outcome:?}, {:?}", world.notes);
        assert_eq!(audit.results.workers, 4);
    }
}

#[tokio::test]
async fn a_pass_beside_a_program_with_another_change_is_no_proof() {
    a_server_of_another_change(true).await;
}

#[tokio::test]
async fn a_pass_beside_a_test_with_another_change_is_no_proof() {
    a_server_of_another_change(false).await;
}

const ONCE_WITH_EACH: &str = "std::fs::create_dir(format!(\"OUTSIDE/{id}\")).is_ok()";

/// A test that fails now and then with a change on. Also when it passes the next time, with nothing
/// beside it.
async fn a_test_that_fails(when: &str, others: &str) {
    let test = format!(
        "{others}    #[test] fn flaky() {{
        sums(1, 2);
        let id = std::env::var(\"CHAOS_ACTIVE\").unwrap();
        assert!(id == \"0\" || !{when});
    }}\n"
    );
    let mut world = World::with(SUMS, &test).await.workers(4);
    let audit = world.audit(&[]).await;
    for (id, outcome) in &audit.results.outcomes {
        let is_possible = matches!(outcome, Outcome::Possible { .. });
        assert!(is_possible, "{id}: {outcome:?}");
    }
}

#[tokio::test]
async fn a_failure_of_the_only_test_is_not_forgotten() {
    a_test_that_fails(ONCE_WITH_EACH, "").await;
}

#[tokio::test]
async fn a_failure_beside_others_is_not_forgotten() {
    a_test_that_fails(ONCE_WITH_EACH, "    #[test] fn quiet() { sums(1, 2); }\n").await;
}

/// The test that caught the change before runs first, and alone.
#[tokio::test]
async fn a_failure_of_the_likely_killer_is_not_forgotten() {
    let tests = "
    #[test] fn both() {
        assert_eq!(add(1, 2), 3);
        assert!(times(4, 2) == 8 || std::fs::create_dir(\"OUTSIDE/once\").is_err());
    }
    #[test] fn quiet() { times(4, 2); }";
    let mut world = World::with(&format!("{ADD}\n{TIMES}"), tests)
        .await
        .workers(4);
    let audit = world.audit(&[MINUS, DIVIDED]).await;
    audit.is_killed_by(MINUS, "tests::both");
    audit.is_possible(DIVIDED, Reach::Also, &["tests::both"]);
}

#[tokio::test]
async fn a_failure_every_other_time_is_not_forgotten() {
    let every_other_time = "{
            let count = std::fs::read(\"OUTSIDE/count\").unwrap_or_default().len();
            std::fs::write(\"OUTSIDE/count\", vec![0; count + 1]).unwrap();
            count % 2 == 0
        }";
    a_test_that_fails(every_other_time, "").await;
}

/// With the likely killer first a change can give the same test two doubts.
#[tokio::test]
async fn two_doubts_about_one_change_count_once() {
    let code = format!("{ADD}\n{TIMES}\npub fn less(e: i32, f: i32) -> i32 {{ e - f }}");
    let tests = "
    #[test] fn all() {
        assert_eq!(add(1, 2), 3);
        if times(4, 2) != 8 || less(5, 3) != 2 {
            let count = std::fs::read(\"OUTSIDE/count\").unwrap_or_default().len();
            std::fs::write(\"OUTSIDE/count\", vec![0; count + 1]).unwrap();
            assert!(count % 2 == 1);
        }
    }";
    let mut world = World::with(&code, tests).await.workers(4);
    let more = ("e - f", "e + f");
    let audit = world.audit(&[MINUS, DIVIDED, more]).await;
    audit.is_killed_by(MINUS, "tests::all");
    for change in [DIVIDED, more] {
        audit.is_possible(change, Reach::Only, &["tests::all"]);
    }
    assert!(audit.results.unreliable_tests.is_empty());
    let note = "This test does not always do the same with a change, so nothing tells whether it \
                notices 2 changes: tests::all. It did not fail without a change.";
    assert_eq!(world.notes, [note]);
}

/// Then the change starts again, and what was heard before still counts.
#[tokio::test]
async fn a_failure_before_a_lack_of_memory_is_not_forgotten() {
    // The failure is asked again when the memory runs out.
    let one = "
    #[test] fn sum() {
        if add(1, 2) == 3 { return; }
        let count = std::fs::read(\"OUTSIDE/count\").unwrap_or_default().len();
        std::fs::write(\"OUTSIDE/count\", vec![0; count + 1]).unwrap();
        assert!(count > 0);
        if count == 1 {
            std::fs::write(\"OUTSIDE/short\", \"\").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    }";
    // It is a doubt already.
    let two = "
    #[test] fn once() {
        assert!(add(1, 2) == 3 || std::fs::create_dir(\"OUTSIDE/once\").is_err());
    }
    #[test] fn slower() {
        std::thread::sleep(std::time::Duration::from_millis(200));
        if add(1, 2) != 3 && !std::path::Path::new(\"OUTSIDE/short\").exists() {
            std::fs::write(\"OUTSIDE/short\", \"\").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    }";
    let cases = [
        (one, Reach::Only, "tests::sum"),
        (two, Reach::Also, "tests::once"),
    ];
    for (tests, by, test) in cases {
        let mut world = World::with(ADD, tests).await;
        let audit = world.audit(&[MINUS]).await;
        assert!(world.outside("short").exists());
        audit.is_possible(MINUS, by, &[test]);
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
    audit.is_possible(MINUS, Reach::Only, &["tests::a"]);
    audit.is_possible(DIVIDED, Reach::Only, &["tests::a"]);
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
        ("assert!(count() != 1);", ""),
        ("assert!(count() == 0);", ""),
        // First `b` fails and then `c`.
        ("assert!(count() != 1);", "assert!(count_c() != 2);"),
    ];
    for (b, c) in cases {
        let count_c = COUNT.replace("count", "count_c");
        let tests = format!(
            "{COUNT}{count_c}
    #[test] fn a() {{ fill(1, 2); }}
    #[test] fn b() {{ if is_filled() {{ {b} }} }}
    #[test] fn c() {{ if is_filled() {{ {c} }} }}"
        );
        let mut world = World::with(code, &tests).await;
        let audit = world.audit(&[MINUS]).await;
        audit.is_possible(MINUS, Reach::Only, &["tests::a"]);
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
    // The time is the cause, and more of it helps.
    assert!(audit.results.partial && !audit.results.has_other_reason);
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

fn programs(audit: &Audited) -> Vec<&str> {
    let rust = audit.results.of_rust.as_ref().unwrap();
    rust.programs.iter().map(String::as_str).collect()
}

/// A library with an optional program and an optional test.
#[tokio::test]
async fn what_needs_a_feature_that_is_off_is_passed_over() {
    let needs = "[features]\ncli = []\n[[bin]]\nname = \"rb\"\npath = \"src/main.rs\"\nrequired-features = [\"cli\"]\n\
                 [[test]]\nname = \"needs\"\nrequired-features = [\"cli\"]\n";
    let own = lib(ADD, "    #[test] fn sum() { assert_eq!(add(1, 2), 3); }");
    let needing = "#[test] fn never() { panic!(); }\nfn main() {}\n";
    for tests in [
        None,
        Some(vec!["."]),
        Some(vec!["src/lib.rs", "tests/it.rs", "tests/needs.rs"]),
        Some(vec!["tests/it.rs", "tests/needs.rs"]),
    ] {
        let mut world = World::new(&[
            ("Cargo.toml", &rust::manifest("a", needs)),
            ("src/lib.rs", &own),
            ("src/main.rs", needing),
            ("tests/needs.rs", needing),
            (
                "tests/it.rs",
                "#[test] fn it() { assert_eq!(a::add(1, 2), 3); }",
            ),
        ])
        .await;
        world.settings.tests = tests.map(|all| all.into_iter().map(String::from).collect());
        let audit = world.audit(&[MINUS]).await;
        assert!(matches!(audit.of(MINUS), Outcome::Killed { .. }));
        assert_eq!(programs(&audit).last(), Some(&"it"));
        let notes = world.notes.join("\n");
        assert!(
            notes.contains("needs did not run, because a feature"),
            "{notes}"
        );
    }
}

/// Each with a change that no other program notices, in the order of `cargo test`.
#[tokio::test]
async fn examples_and_benches_with_tests_run_too() {
    let four = "pub fn less(e: i32, f: i32) -> i32 { e - f }\npub fn rest(g: i32, h: i32) -> i32 { g % h }";
    let code = format!("{ADD}\n{TIMES}\n{four}");
    let mut world = World::new(&[
        (
            "Cargo.toml",
            &rust::manifest(
                "a",
                "[[example]]\nname = \"tested\"\ntest = true\n[[example]]\nname = \"shown\"\n\
                 [[example]]\nname = \"own\"\ntest = true\nharness = false\n\
                 [[bench]]\nname = \"quick\"\ntest = true\nharness = false\n[[bench]]\nname = \"tests\"\ntest = true\n",
            ),
        ),
        ("src/lib.rs", &code),
        ("tests/it.rs", "#[test] fn it() { a::add(1, 2); a::times(4, 2); a::less(2, 1); a::rest(5, 3); }"),
        ("examples/tested.rs", "fn main() {}\n#[test] fn sum() { assert_eq!(a::add(1, 2), 3); }"),
        ("examples/own.rs", "fn main() { assert_eq!(a::times(4, 2), 8); }"),
        ("examples/shown.rs", "fn main() { panic!(\"no test\"); }"),
        ("benches/quick.rs", "fn main() { assert_eq!(a::less(2, 1), 1); }"),
        ("benches/tests.rs", "#[test] fn left() { assert_eq!(a::rest(5, 3), 2); }"),
    ])
    .await;
    let changes = [MINUS, DIVIDED, ("e - f", "e + f"), ("g % h", "g / h")];
    let audit = world.audit(&changes).await;
    assert_eq!(
        programs(&audit),
        ["a", "it", "quick", "tests", "own", "tested"]
    );
    audit.is_killed_by(MINUS, "sum");
    audit.is_killed_by(DIVIDED, "own");
    audit.is_killed_by(changes[2], "quick");
    audit.is_killed_by(changes[3], "left");
    assert!(world.notes.is_empty(), "{:?}", world.notes);
}

/// Cargo knows this name, and the compiler does not.
#[tokio::test]
async fn a_build_for_the_host_by_its_other_name() {
    let mut world = World::with(ADD, "    #[test] fn sum() { assert_eq!(add(1, 2), 3); }").await;
    let config = "[build]\ntarget = \"host-tuple\"\n";
    world.repo.write("repo/.cargo/config.toml", config);
    let audit = world.audit(&[MINUS]).await;
    audit.is_killed_by(MINUS, "tests::sum");
}

#[tokio::test]
async fn a_test_that_needs_git_is_told_with_its_output() {
    let tests = "    #[test] fn needs_git() {
        let ran = std::process::Command::new(\"git\").args([\"log\", \"-1\"]).output().unwrap();
        assert!(ran.status.success(), \"no history\");
    }";
    for in_git in [true, false] {
        let mut world = World::with(ADD, tests).await;
        if in_git {
            common::git(&world.outside("repo"), &["init", "-q"]);
        }
        let said = world.fail().await.to_string();
        assert!(
            said.contains("without any change to the code: tests::needs_git"),
            "{said}"
        );
        assert!(said.contains("no history"), "{said}");
        assert_eq!(said.contains("has no `.git`"), in_git, "{said}");
    }
}

#[tokio::test]
async fn one_name_in_two_packages_with_a_feature_off_in_one() {
    let top = "[workspace]\nmembers = [\"b\"]\n";
    let needs = "[features]\ncli = []\n[[test]]\nname = \"tool\"\nrequired-features = [\"cli\"]\n";
    let mut world = World::new(&[
        ("Cargo.toml", &rust::manifest("a", top)),
        ("src/lib.rs", ADD),
        (
            "tests/tool.rs",
            "#[test] fn sum() { assert_eq!(a::add(1, 2), 3); }",
        ),
        ("b/Cargo.toml", &rust::manifest("b", needs)),
        ("b/src/lib.rs", ""),
        ("b/tests/tool.rs", "#[test] fn never() { panic!(); }"),
    ])
    .await;
    let tests = ["tests/tool.rs", "b/tests/tool.rs"];
    world.settings.tests = Some(tests.map(String::from).to_vec());
    let audit = world.audit(&[MINUS]).await;
    audit.is_killed_by(MINUS, "sum");
    assert_eq!(programs(&audit), ["tool"]);
    let notes = world.notes.join("\n");
    assert!(
        notes.contains("The tests of tool (b) did not run"),
        "{notes}"
    );
}
