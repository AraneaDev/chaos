//! Runs real test programs, one process at a time, and looks how they ended.
//!
//! The programs are built once for all tests, with the arguments that the wrapper of the build
//! gives to rustc. Their source is in `tests/fixtures/rust/session`.

#[path = "common/rust_toolchain.rs"]
mod asked;

use chaos::process::Signal;
use chaos::rust::cargo::{Program, TargetKind, Toolchain};
use chaos::rust::helper;
use chaos::rust::session::{End, Job, JobEnd, Session, Tests, make_lost_file, memory_for};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const SOURCES: [(&str, &str); 4] = [
    ("lib", include_str!("fixtures/rust/session/lib.rs")),
    ("main", include_str!("fixtures/rust/session/main.rs")),
    ("starts", include_str!("fixtures/rust/session/starts.rs")),
    ("plain", include_str!("fixtures/rust/session/plain.rs")),
];
const TOKEN: u32 = 7;
/// The highest number of a change in the sources.
const LAST: u32 = 6;
const MB: u64 = 1024 * 1024;
const LONG: Duration = Duration::from_secs(60);

fn toolchain() -> Toolchain {
    if let Some(toolchain) = asked::asked_toolchain() {
        return toolchain;
    }
    let output = Command::new("rustc").args(["--print", "sysroot"]).output();
    let sysroot = String::from_utf8(output.unwrap().stdout).unwrap();
    let programs = Path::new(sysroot.trim()).join("bin");
    Toolchain {
        cargo: programs.join("cargo"),
        rustc: programs.join("rustc"),
        version: (0, 0, 0),
        verbose: String::new(),
        host: String::new(),
        name: None,
    }
}

/// The programs, and the runtime folder that is compiled into them.
struct Built {
    folder: TempDir,
}

impl Built {
    fn new() -> Built {
        let folder = TempDir::new().unwrap();
        let path = folder.path();
        let runtime = path.join("runtime");
        fs::create_dir(&runtime).unwrap();
        let lost = make_lost_file(&runtime, LAST).unwrap();
        let toolchain = toolchain();
        let compiling = helper::compile(&toolchain, None, path, &lost);
        let library = tokio::runtime::Runtime::new().unwrap().block_on(compiling);
        let library = library.unwrap_or_else(|error| panic!("{error}"));

        let rustc = |name: &str, token: u32, output: &str, arguments: &[&str]| {
            let source = path.join(format!("{output}.rs"));
            let (_, text) = SOURCES.iter().find(|(known, _)| *known == name).unwrap();
            let text = text.replace("TOKEN <<", &format!("{token} <<"));
            fs::write(&source, text).unwrap();
            let output = Command::new(&toolchain.rustc)
                .args(["--edition", "2024", "--cap-lints", "warn", "-A", "warnings"])
                .args(["--force-warn", "deprecated", "-C", "debuginfo=0", "-o"])
                .arg(path.join(output))
                .arg("--extern")
                .arg(format!("chaos_rt={}", library.display()))
                .arg("-L")
                .arg(format!("dependency={}", path.display()))
                .args(arguments)
                .arg(&source)
                .env("CARGO_BIN_EXE_a", path.join("a"))
                .output()
                .unwrap();
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{errors}");
        };
        rustc("lib", TOKEN, "lib", &["--test", "--crate-name", "a"]);
        rustc("lib", TOKEN + 1, "other", &["--test", "--crate-name", "a"]);
        rustc("main", TOKEN, "a", &["--crate-name", "a"]);
        rustc("starts", TOKEN, "starts", &["--test"]);
        rustc("plain", TOKEN, "plain", &[]);
        fs::write(path.join("next_to_the_manifest"), "").unwrap();
        Built { folder }
    }

    fn get() -> &'static Built {
        static BUILT: OnceLock<Built> = OnceLock::new();
        extern "C" fn remove() {
            if let Some(built) = BUILT.get() {
                let _ = fs::remove_dir_all(built.folder.path());
            }
        }
        BUILT.get_or_init(|| {
            // Nothing drops a static.
            // SAFETY: the function takes nothing and can run at any time.
            unsafe { libc::atexit(remove) };
            // A thread of its own, since a test already is in a tokio runtime.
            std::thread::spawn(Built::new).join().unwrap()
        })
    }

    fn path(&self) -> &Path {
        self.folder.path()
    }

    fn program(&self, name: &str) -> Program {
        Program {
            target: name.to_string(),
            kind: TargetKind::Test,
            file: self.path().join(name),
            // Cargo gives it without a link in it.
            folder: self.path().canonicalize().unwrap(),
            env: Vec::new(),
            runner: Vec::new(),
            harness: name != "plain",
            must_panic: false,
        }
    }

    fn session(&self) -> Session {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let worker = NEXT.fetch_add(1, Ordering::Relaxed);
        Session::new(&self.path().join("runtime"), TOKEN, worker)
    }
}

/// One test of a program, with a change on or not.
async fn run(program: &Program, test: &str, mutant: Option<u32>) -> JobEnd {
    let job = Job {
        program,
        tests: Tests::One(test),
        mutant,
        memory: Some(memory_for(0, 0, None)),
    };
    run_job(&job, LONG).await
}

async fn run_job(job: &Job<'_>, limit: Duration) -> JobEnd {
    let mut session = Built::get().session();
    session.run(job, limit, CancellationToken::new()).await
}

fn passed(tests: usize) -> End {
    End::Passed { tests }
}

fn ended(code: Option<i32>) -> End {
    End::Ended { code }
}

fn failed(name: &str) -> End {
    End::Failed {
        names: vec![name.to_string()],
    }
}

fn runs(pid: &str) -> bool {
    let state = Command::new("ps").args(["-o", "stat=", "-p", pid]).output();
    let state = String::from_utf8(state.unwrap().stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

/// For what takes much memory.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn how_it_ends() {
    let lib = Built::get().program("lib");
    let rows = [
        ("a::t", None, passed(1)),
        ("a::t", Some(1), failed("a::t")),
        ("ends::asserts", None, failed("ends::asserts")),
        ("ends::exits_with_0", None, ended(Some(0))),
        ("ends::exits_with_1", None, ended(Some(1))),
        ("ends::aborts", None, ended(None)),
        ("ends::goes_ever_deeper", None, ended(None)),
        (
            "ends::should_panic_and_does_not",
            None,
            failed("ends::should_panic_and_does_not"),
        ),
        ("ends::should_panic_and_does", None, passed(1)),
        // As with cargo.
        (
            "ends::a_thread_that_nobody_waits_for_panics",
            None,
            passed(1),
        ),
        ("ends::says_a_lot", None, passed(1)),
        ("ends::is_ignored", None, End::Ignored),
        ("ends::is_ignored_and_should_panic", None, End::Ignored),
        ("a::nothing", None, End::NoSuchTest),
        ("a", None, End::NoSuchTest),
    ];
    for (test, mutant, end) in rows {
        let found = run(&lib, test, mutant).await;
        assert_eq!(found.end, end, "{test} {mutant:?}\n{}", found.output);
        assert!(!found.other_build);
    }
}

#[tokio::test]
async fn an_endless_loop_ends_at_its_limit() {
    let program = Built::get().program("lib");
    let job = Job {
        program: &program,
        tests: Tests::One("ends::never_ends"),
        mutant: None,
        memory: None,
    };
    let end = run_job(&job, Duration::from_millis(300)).await;
    assert_eq!(end.end, End::TimedOut);
    // Other programs can have kept it waiting.
    assert!(end.took >= Duration::from_millis(300), "{:?}", end.took);
    assert!(
        end.took < end.starved + Duration::from_secs(5),
        "{:?}",
        end.took
    );
}

#[tokio::test]
async fn a_name_that_does_not_exist_is_no_pass() {
    let program = Built::get().program("lib");
    let names = ["a::t", "a::gone"].map(String::from);
    let mut job = Job {
        program: &program,
        tests: Tests::Several(&names),
        mutant: None,
        memory: None,
    };
    assert_eq!(run_job(&job, LONG).await.end, End::NoSuchTest);
    // The harness would run all tests.
    job.tests = Tests::Several(&[]);
    let end = run_job(&job, LONG).await.end;
    assert!(matches!(end, End::NotDone { .. }), "{end:?}");
}

#[tokio::test]
async fn an_ignored_test_is_no_pass() {
    let program = Built::get().program("lib");
    let names = ["a::t", "ends::is_ignored"].map(String::from);
    let job = Job {
        program: &program,
        tests: Tests::Several(&names),
        mutant: None,
        memory: None,
    };
    assert_eq!(run_job(&job, LONG).await.end, End::Ignored);
}

#[tokio::test]
async fn names_are_exact() {
    let lib = Built::get().program("lib");
    let end = run(&lib, "a::t", Some(2)).await;
    assert_eq!((end.end, end.reached), (passed(1), BTreeSet::from([1])));
    let names = ["a::t", "a::t2"].map(String::from);
    let job = |mutant| Job {
        program: &lib,
        tests: Tests::Several(&names),
        mutant,
        memory: None,
    };
    let end = run_job(&job(None), LONG).await;
    assert_eq!((end.end, end.reached), (passed(2), BTreeSet::from([1, 2])));
    assert_eq!(run_job(&job(Some(2)), LONG).await.end, failed("a::t2"));
}

#[tokio::test]
async fn output_that_looks_like_a_result_is_not_one() {
    let mut lib = Built::get().program("lib");
    for test in ["ends::says_it_passed", "ends::says_all_of_it"] {
        let end = run(&lib, test, None).await;
        assert_eq!(end.end, ended(Some(0)), "{}", end.output);
    }
    // A real result of another program, which a test has started.
    for inner in [
        "--exact a::t",
        "--exact a::gone",
        "--exact ends::is_ignored",
    ] {
        lib.env = vec![("INNER".into(), inner.into())];
        let end = run(&lib, "ends::runs_another_test_program", None).await;
        assert_eq!(end.end, passed(1), "{}", end.output);
        let end = run(&lib, "ends::runs_another_test_program", Some(1)).await;
        // With `a::t` the inner one has the change on as well, and fails.
        let code = if inner.ends_with("a::t") { 101 } else { 0 };
        let expected = match code {
            0 => ended(Some(0)),
            _ => failed("ends::runs_another_test_program"),
        };
        assert_eq!(end.end, expected, "{inner}\n{}", end.output);
    }
    // The user can have set this.
    lib.env = vec![("RUST_TEST_NOCAPTURE".into(), "1".into())];
    assert_eq!(run(&lib, "a::t", None).await.end, passed(1));
}

/// Runs one test many times and counts how often its end was not clear.
async fn unclear_ends(test: &str, times: usize) -> usize {
    let lib = Built::get().program("lib");
    let job = Job {
        program: &lib,
        tests: Tests::One(test),
        mutant: None,
        memory: None,
    };
    let mut session = Built::get().session();
    let mut unclear = 0;
    for _ in 0..times {
        let end = session.run(&job, LONG, CancellationToken::new()).await.end;
        match end {
            End::Unclear => unclear += 1,
            end => assert_eq!(end, passed(1)),
        }
    }
    unclear
}

#[tokio::test]
async fn a_log_does_not_hide_a_pass() {
    assert_eq!(unclear_ends("ends::logs_all_the_time", 400).await, 0);
}

#[tokio::test]
async fn other_output_is_never_an_early_exit() {
    // How often it is unclear says how the machine divides its processors, and nothing about Chaos.
    unclear_ends("ends::leaves_a_child_that_prints_all_the_time", 200).await;
}

/// What a harness writes to stdout when it runs this test, one text for each time it writes.
fn writes(test: &str) -> Vec<String> {
    let (read, write) = UnixDatagram::pair().unwrap();
    let mut harness = Command::new(Built::get().program("lib").file)
        .args(["--exact", test, "--test-threads", "1", "--show-output"])
        .stdout(OwnedFd::from(write.try_clone().unwrap()))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let reader = std::thread::spawn(move || {
        let (mut texts, mut buffer) = (Vec::new(), [0; 4096]);
        while let count @ 1.. = read.recv(&mut buffer).unwrap() {
            texts.push(String::from_utf8(buffer[..count].to_vec()).unwrap());
        }
        texts
    });
    assert!(harness.wait().unwrap().success());
    // An empty one, which no harness writes, ends the list.
    write.send(&[]).unwrap();
    reader.join().unwrap()
}

/// The same without luck: the text of another at each place where it can come between.
#[tokio::test]
async fn other_output_can_come_between_all_that_a_harness_writes() {
    // It prints nothing to stdout itself.
    let test = "ends::logs_all_the_time";
    let writes = writes(test);
    let last = |text: &str| writes.iter().rposition(|write| write.contains(text));
    let (names, numbers) = (last("successes:\n").unwrap(), last("; finished").unwrap());
    let folder = TempDir::new().unwrap();
    let printed = folder.path().join("printed");
    let program = script(folder.path(), &format!("cat '{}'", printed.display()));
    for other in ["", "a line\n", "a part"] {
        for at in 0..=writes.len() {
            let (before, after) = (writes[..at].concat(), writes[at..].concat());
            fs::write(&printed, format!("{before}{other}{after}")).unwrap();
            let is_damaged = !other.is_empty() && at > names && at <= numbers;
            let expected = if is_damaged { End::Unclear } else { passed(1) };
            let end = run(&program, test, None).await.end;
            assert_eq!(end, expected, "{before:?} {other:?} {after:?}");
        }
    }
}

#[tokio::test]
async fn it_starts_as_cargo_starts_it() {
    let mut lib = Built::get().program("lib");
    lib.env = vec![("GIVEN".into(), "by cargo".into())];
    lib.runner = ["env", "BY_THE_RUNNER=yes"].map(OsString::from).to_vec();
    let end = run(&lib, "uses::what_cargo_gives", None).await;
    assert_eq!(end.end, passed(1), "{}", end.output);
    lib.runner.clear();
    lib.file = PathBuf::from("/nothing/here");
    let end = run(&lib, "a::t", None).await.end;
    assert!(
        matches!(&end, End::NotDone { why } if why.contains("/nothing/here")),
        "{end:?}"
    );
}

#[tokio::test]
async fn the_projects_program_is_part_of_it() {
    let starts = Built::get().program("starts");
    let end = run(&starts, "starts_it", None).await;
    assert_eq!(end.end, passed(1), "{}", end.output);
    assert_eq!(end.reached, BTreeSet::from([4]));
    assert!(!end.lost.contains(&5));
    assert_eq!(
        run(&starts, "starts_it", Some(4)).await.end,
        failed("starts_it")
    );

    // It does not know which change is on, so this says nothing about the change.
    let end = run(&starts, "starts_it_with_nothing", Some(5)).await;
    assert_eq!(end.end, passed(1), "{}", end.output);
    assert_eq!(end.reached, BTreeSet::new());
    assert!(end.lost.contains(&5));
}

#[tokio::test]
async fn a_loop_that_takes_memory_ends_alone() {
    let _alone = ALONE.lock().await;
    let lib = Built::get().program("lib");
    let began = Instant::now();
    let (greedy, beside) = tokio::join!(run(&lib, "uses::memory", Some(3)), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        run(&lib, "a::t", None).await
    });
    assert_eq!(beside.end, passed(1));
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
    // macOS does not keep the limit, and there it goes on until the next look at it.
    let most = if cfg!(target_os = "macos") { 2000 } else { 700 };
    assert!(greedy.peak < most * MB, "{}", greedy.peak);
    assert_eq!(greedy.end, ended(None), "{}", greedy.output);
}

#[tokio::test]
async fn what_it_used_is_told() {
    let _alone = ALONE.lock().await;
    let lib = Built::get().program("lib");
    let end = run(&lib, "uses::a_hundred_megabytes", None).await;
    assert_eq!(end.end, passed(1));
    assert!(end.peak > 90 * MB && end.peak < 200 * MB, "{}", end.peak);
}

/// The limit counts what a program can write to, so it has to know.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn large_stacks_that_nobody_uses_are_allowed() {
    let lib = Built::get().program("lib");
    let mut job = Job {
        program: &lib,
        tests: Tests::One("uses::large_stacks"),
        mutant: None,
        memory: None,
    };
    let first = run_job(&job, LONG).await;
    assert_eq!(first.end, passed(1));
    assert!(first.writable > 1000 * MB, "{}", first.writable);
    assert!(first.peak < 100 * MB, "{}", first.peak);
    job.memory = Some(memory_for(first.peak, first.writable, None));
    assert_eq!(run_job(&job, LONG).await.end, passed(1));
}

/// Starts a test that waits for a child for ever, and gives how it ended after `pids` is written.
async fn hang(limit: Duration, stop: CancellationToken) -> (JobEnd, Vec<String>) {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join("pids");
    let mut lib = Built::get().program("lib");
    lib.env = vec![("PIDS".into(), file.clone().into())];
    let job = Job {
        program: &lib,
        tests: Tests::One("uses::a_child_that_waits"),
        mutant: None,
        memory: None,
    };
    let mut session = Built::get().session();
    let end = session.run(&job, limit, stop).await;
    let pids = fs::read_to_string(file).unwrap();
    (end, pids.split_whitespace().map(String::from).collect())
}

#[tokio::test]
async fn a_hang_ends_with_all_its_children() {
    let (end, pids) = hang(Duration::from_secs(1), CancellationToken::new()).await;
    assert_eq!(end.end, End::TimedOut);
    assert_eq!(pids.len(), 2);
    assert!(!pids.iter().any(|pid| runs(pid)));
}

#[tokio::test]
async fn it_ends_when_it_is_cancelled() {
    let stop = CancellationToken::new();
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        stop.cancel();
    };
    let ((end, pids), ()) = tokio::join!(hang(LONG, stop.clone()), cancel);
    assert_eq!(end.end, End::Stopped(Signal::Number(libc::SIGKILL)));
    assert!(end.took < Duration::from_secs(20), "{:?}", end.took);
    assert_eq!(pids.len(), 2);
    assert!(!pids.iter().any(|pid| runs(pid)));
}

/// Linux only: macOS does not show the environment of its own programs such as `sleep`, and that is
/// all that leads to it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_child_in_its_own_session_is_not_left() {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join("pids");
    let mut lib = Built::get().program("lib");
    lib.env = vec![("PIDS".into(), file.clone().into())];
    let end = run(&lib, "uses::a_child_in_a_session_of_its_own", None).await;
    assert_eq!(end.end, passed(1), "{}", end.output);
    let pid = fs::read_to_string(file).unwrap();
    assert!(!runs(pid.trim()));
}

#[tokio::test]
async fn a_run_that_is_dropped_leaves_nothing() {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join("pids");
    let mut lib = Built::get().program("lib");
    lib.env = vec![("PIDS".into(), file.clone().into())];
    let running = run(&lib, "uses::a_child_that_waits", None);
    let is_written = async {
        while !fs::read_to_string(&file).is_ok_and(|text| text.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        end = running => panic!("{end:?}"),
        () = is_written => {}
    }
    let pids = fs::read_to_string(&file).unwrap();
    assert_eq!(pids.split_whitespace().count(), 2);
    assert!(!pids.split_whitespace().any(runs));
}

#[tokio::test]
async fn a_program_without_harness() {
    let folder = TempDir::new().unwrap();
    let file = folder.path().join("runs");
    let mut plain = Built::get().program("plain");
    plain.env = vec![("RUNS".into(), file.clone().into())];
    assert_eq!(
        Built::get().session().list(&plain).await.unwrap(),
        ["plain"]
    );
    assert!(!file.exists());

    let end = run(&plain, "plain", None).await;
    assert_eq!((end.end, end.reached), (passed(1), BTreeSet::from([6])));
    assert_eq!(fs::read_to_string(&file).unwrap(), "[]\n");
    assert_eq!(run(&plain, "plain", Some(6)).await.end, failed("plain"));
    assert_eq!(run(&plain, "another", None).await.end, End::NoSuchTest);
}

#[tokio::test]
async fn another_build_is_an_error() {
    let other = Built::get().program("other");
    let end = run(&other, "a::t", Some(1)).await;
    assert!(end.other_build);
    assert_eq!(end.reached, BTreeSet::new());
    assert!(matches!(end.end, End::NotDone { .. }), "{:?}", end.end);
}

/// A program that prints this. No harness writes it, but it looks the same from outside.
fn script(folder: &Path, text: &str) -> Program {
    let file = folder.join("script");
    fs::write(&file, format!("#!/bin/sh\n{text}\n")).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    Program {
        file,
        ..Built::get().program("lib")
    }
}

#[tokio::test]
async fn a_list_has_every_name() {
    let session = Built::get().session();
    let names = session.list(&Built::get().program("starts")).await.unwrap();
    assert_eq!(names, ["starts_it", "starts_it_with_nothing"]);
    let names = session.list(&Built::get().program("lib")).await.unwrap();
    assert!(names.contains(&"ends::is_ignored".to_string()));

    let folder = TempDir::new().unwrap();
    let text = "i=0; while [ $i -lt 5000 ]; do echo \"a::name_that_is_rather_long_$i: test\"; i=$((i+1)); done; echo; echo 5000 tests, 0 benchmarks";
    let names = session.list(&script(folder.path(), text)).await.unwrap();
    assert_eq!(names.len(), 5000);
    assert_eq!(names[0], "a::name_that_is_rather_long_0");

    // What it says beside the list is no part of it, unless it is in the list.
    let list = "echo 'a::t: test'; echo; echo '1 test, 0 benchmarks'";
    let text = format!("echo a log >&2; {list}");
    let names = session.list(&script(folder.path(), &text)).await.unwrap();
    assert_eq!(names, ["a::t"]);
    let text = format!("echo a log; {list}");
    let error = session
        .list(&script(folder.path(), &text))
        .await
        .unwrap_err();
    assert!(error.to_string().ends_with("a log"), "{error}");
}

#[tokio::test]
async fn a_list_that_fails_is_told() {
    let folder = TempDir::new().unwrap();
    let broken = script(
        folder.path(),
        "echo 'a::t: test'; echo; echo 1 test, 0 benchmarks; echo no library >&2; exit 3",
    );
    let error = Built::get().session().list(&broken).await.unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("cannot name its tests") && text.contains("no library"),
        "{text}"
    );
}

#[tokio::test]
async fn an_unclear_end_is_tried_once_more() {
    let folder = TempDir::new().unwrap();
    let runs = folder.path().join("runs");
    let ends = |second: &str| {
        let count = format!("echo x >> {0}; [ $(wc -l < {0}) = 1 ]", runs.display());
        let unclear = "printf '\\nsuccesses:\\n'";
        script(
            folder.path(),
            &format!("{count} && {{ {unclear}; exit; }}; {second}"),
        )
    };
    let count = || {
        let text = fs::read_to_string(&runs).unwrap();
        fs::remove_file(&runs).unwrap();
        text.lines().count()
    };
    assert_eq!(run(&ends("exit 3"), "a::t", None).await.end, ended(Some(3)));
    assert_eq!(count(), 2);
    let program = ends("printf '\\nsuccesses:\\n'");
    assert_eq!(run(&program, "a::t", None).await.end, End::Unclear);
    assert_eq!(count(), 2);
    // The second one only gets the time that is left, so that it was too slow says nothing.
    let program = ends("sleep 600");
    let job = Job {
        program: &program,
        tests: Tests::One("a::t"),
        mutant: None,
        memory: None,
    };
    let limit = Duration::from_secs(1);
    let both = run_job(&job, limit).await;
    assert_eq!(both.end, End::Unclear);
    assert!(both.took >= limit, "the time of both: {:?}", both.took);
    assert_eq!(count(), 2);
}

/// It cannot be found, so it is not ended, and it keeps the pipe of the test open.
#[tokio::test]
async fn what_is_left_behind_with_the_output_open_makes_the_end_unclear() {
    let folder = TempDir::new().unwrap();
    let ready = folder.path().join("ready");
    // Before `env` has started it, it still has the mark by which it is found. The script runs
    // twice, since the first end is unclear.
    let text = format!(
        "rm -f \"{0}\"
env -i perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sh -c 'echo > \"{0}\"; exec sleep 4' &
until [ -s \"{0}\" ]; do sleep 0.01; done; echo; echo running 1 test",
        ready.display()
    );
    let ran = run(&script(folder.path(), &text), "a::t", None).await;
    assert_eq!(ran.end, End::Unclear);
}
