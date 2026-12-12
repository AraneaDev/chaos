//! Tests mutants of small projects with real pytest.

mod common;

use chaos::config::Settings;
use chaos::mutant::{Mutant, Outcome, Place};
use chaos::project::Project;
use chaos::python::find::{FindOptions, find_mutants};
use chaos::python::instrument::{LeftOut, decode_source, instrument};
use chaos::python::select::{Selection, select_tests};
use chaos::sandbox::Sandbox;
use chaos::schedule::{Context, Failure, Progress, Results, test_mutants};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
/// Some tests measure time, so not too many projects run at once.
static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

/// Only the outcome, for `expected.toml`.
fn word(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Killed { .. } => "killed",
        Outcome::TimedOut => "timed out",
        Outcome::Survived { .. } => "survived",
        Outcome::NotReached => "not reached",
        Outcome::NotMeasured { .. } => "not measured",
        Outcome::NotRun { .. } => "not run",
    }
}

/// `2:12 a + b -> a - b`
fn label(m: &Mutant) -> String {
    format!(
        "{}:{} {} -> {}",
        m.line, m.column, m.original, m.replacement
    )
}

/// A project in a temporary folder.
struct Sample {
    // Short on purpose: a socket path is limited to about 100 bytes on macOS.
    tmp: TempDir,
    repo: PathBuf,
}

/// What an audit gave, with what was needed to read it.
struct Audit {
    result: Result<Results, Failure>,
    mutants: Vec<Mutant>,
    progress: Vec<Progress>,
    sandbox: Sandbox,
    took: Duration,
}

impl Sample {
    fn empty() -> Sample {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&repo).unwrap();
        Sample { tmp, repo }
    }

    /// One of `tests/projects/python`.
    fn copy_of(name: &str) -> Sample {
        let sample = Sample::empty();
        copy_folder(&folder_of(name), &sample.repo);
        sample
    }

    /// `price.py` with these tests.
    fn with(source: &str, tests: &str) -> Sample {
        let sample = Sample::empty();
        sample.write(
            "pyproject.toml",
            "[tool.pytest.ini_options]\npythonpath = [\".\"]\naddopts = \"-p no:randomly\"\n",
        );
        sample.write("price.py", source);
        sample.write("tests/test_price.py", tests);
        sample
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
    }

    fn project(&self, file: &str) -> Project {
        Project {
            copy_root: self.repo.clone(),
            root: self.repo.clone(),
            file: self.repo.join(file),
            python: common::python(),
            python_version: (3, 14),
            pytest_version: (9, 2),
            plugins: Vec::new(),
        }
    }

    async fn audit(&self, file: &str) -> Audit {
        self.audit_within(file, 60).await
    }

    async fn audit_within(&self, file: &str, seconds: u64) -> Audit {
        self.audit_with(
            file,
            seconds,
            CancellationToken::new(),
            |_| {},
            |_| {},
            |_| {},
        )
        .await
    }

    /// `change` may change what is selected, `prepare` the mutants that were left out.
    async fn audit_with(
        &self,
        file: &str,
        seconds: u64,
        stop: CancellationToken,
        change: impl FnOnce(&mut Selection),
        prepare: impl FnOnce(&mut Vec<LeftOut>),
        on_progress: impl Fn(Progress),
    ) -> Audit {
        let project = self.project(file);
        let settings = Settings {
            time_limit: Duration::from_secs(seconds),
            ..Settings::default()
        };
        let source = decode_source(&fs::read(&project.file).unwrap()).unwrap();
        let mutants = find_mutants(&source, &FindOptions::default())
            .unwrap()
            .mutants;
        let sandbox = Sandbox::create_in(&project, &[], &self.repo.with_file_name("k")).unwrap();
        let mut instrumented = instrument(&source, &mutants, TOKEN, sandbox.runtime_dir()).unwrap();
        prepare(&mut instrumented.left_out);
        let mut selection = select_tests(&project, &settings).unwrap();
        change(&mut selection);

        let _turn = AT_ONCE.acquire().await.unwrap();
        let seen = RefCell::new(Vec::new());
        let began = Instant::now();
        let context = Context {
            project: &project,
            sandbox: &sandbox,
            source: &source,
            instrumented: &instrumented,
            token: TOKEN,
            mutants: &mutants,
            selection: &selection,
            settings: &settings,
            deadline: began + settings.time_limit,
        };
        let result = test_mutants(&context, stop, |progress| {
            seen.borrow_mut().push(progress);
            on_progress(progress);
        })
        .await;
        let took = began.elapsed();
        assert_eq!(self.left_running(), [0; 0], "after {result:?}");

        let progress = seen.into_inner();
        assert!(progress.iter().all(|p| p.total == mutants.len()));
        assert!(progress.is_sorted_by_key(|p| p.done), "{progress:?}");
        if let Ok(results) = &result {
            let ids: Vec<u32> = mutants.iter().map(|m| m.id).collect();
            assert!(results.outcomes.keys().eq(&ids), "one for every mutant");
            assert_eq!(progress.last().map(|p| p.done), Some(ids.len()));
        }
        Audit {
            result,
            mutants,
            progress,
            sandbox,
            took,
        }
    }

    /// Processes that work in the sandbox or were started from there. Only on Linux.
    fn left_running(&self) -> Vec<u32> {
        let folder = self.tmp.path().canonicalize().unwrap();
        let name = folder.to_str().unwrap().as_bytes();
        let uses = |pid: u32| {
            let cwd = fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default();
            let environment = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
            cwd.starts_with(&folder) || environment.windows(name.len()).any(|w| w == name)
        };
        let Ok(processes) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        processes
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .filter(|&pid| uses(pid))
            .collect()
    }
}

fn folder_of(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/python")
        .join(name)
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Audit {
    fn results(&self) -> &Results {
        match &self.result {
            Ok(results) => results,
            Err(failure) => panic!("{failure}"),
        }
    }

    fn failure(&self) -> &Failure {
        self.result.as_ref().expect_err("an error is expected")
    }

    /// The outcome of every mutant, by its label.
    fn words(&self) -> BTreeMap<String, String> {
        let outcomes = &self.results().outcomes;
        self.mutants
            .iter()
            .map(|m| (label(m), word(&outcomes[&m.id]).to_string()))
            .collect()
    }

    /// The outcome of the one mutant that turns `original` into `replacement`.
    fn of(&self, original: &str, replacement: &str) -> &Outcome {
        let found: Vec<&Mutant> = self
            .mutants
            .iter()
            .filter(|m| m.original == original && m.replacement == replacement)
            .collect();
        assert_eq!(found.len(), 1, "{:#?}", self.mutants);
        &self.results().outcomes[&found[0].id]
    }

    /// Compares with `expected.toml` of the project.
    fn assert_expected(&self, name: &str, file: &str) {
        let text = fs::read_to_string(folder_of(name).join("expected.toml")).unwrap();
        let mut files: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(&text).unwrap();
        assert_eq!(self.words(), files.remove(file).unwrap());
    }

    fn all_are(&self, expected: &str) -> bool {
        self.words().values().all(|word| word == expected)
    }
}

fn killed(test: &str) -> Outcome {
    Outcome::Killed {
        test: test.to_string(),
    }
}

// --- The outcomes ---------------------------------------------------------------------

#[tokio::test]
async fn killed_survived_and_not_reached() {
    let audit = Sample::copy_of("outcomes").audit("price.py").await;
    audit.assert_expected("outcomes", "price.py");
    assert_eq!(
        audit.of("a + b", "a - b"),
        &killed("tests/test_price.py::test_total")
    );
    assert_eq!(
        audit.of("amount > 100", "amount >= 100"),
        &Outcome::Survived { tests_run: 1 }
    );
    let results = audit.results();
    assert_eq!((results.tests_used, results.files_used), (2, 1));
    assert_eq!(
        (results.files_left_out, results.other_files_not_tried),
        (0, 0)
    );
    assert!(!results.partial && !results.no_test_loads_file);
    assert_eq!(results.unreliable_tests, [""; 0]);
    assert_eq!(audit.progress[0].done, 0);
}

#[tokio::test]
async fn endless_loop_times_out() {
    let audit = Sample::copy_of("endless_loop").audit("countdown.py").await;
    audit.assert_expected("endless_loop", "countdown.py");
}

#[tokio::test]
async fn constant_is_tested_in_its_own_session() {
    let audit = Sample::copy_of("constant").audit("rates.py").await;
    audit.assert_expected("constant", "rates.py");
    // Every test runs, since no test is known to use the constant.
    assert_eq!(
        audit.of("3 + 4", "3 - 4"),
        &Outcome::Survived { tests_run: 2 }
    );
}

#[tokio::test]
async fn mutant_that_breaks_loading_is_killed() {
    let source = "SIZES = [1, 2][1 - 1]\nif SIZES > 1:\n    raise ValueError('size')\n\
                  def half(a):\n    return a / 2\n";
    let sample = Sample::with(
        source,
        "from price import half\n\ndef test_half():\n    assert half(4) == 2\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(audit.of("1 - 1", "1 + 1"), &killed("tests/test_price.py"));
    assert_eq!(
        audit.of("SIZES > 1", "SIZES >= 1"),
        &killed("tests/test_price.py")
    );
}

#[tokio::test]
async fn mutant_that_ends_the_process_while_loading_is_killed() {
    let sample = Sample::with(
        "import os\nif 1 > 2:\n    os._exit(0)\nwhile 2 + 2 == 5:\n    pass\n",
        "import price\n\ndef test_it():\n    pass\n",
    );
    let audit = sample.audit("price.py").await;
    assert!(matches!(audit.of("1 > 2", "True"), Outcome::Killed { .. }));
    assert_eq!(audit.of("2 + 2 == 5", "2 + 2 != 5"), &Outcome::TimedOut);
    assert_eq!(
        audit.of("2 + 2", "2 - 2"),
        &Outcome::Survived { tests_run: 1 }
    );
}

/// A project of which only one session can run, and that cleans up when it can.
const LOCKS: &str = r#"
import os

def pytest_configure(config):
    os.mkdir("lock")
    config.add_cleanup(lambda: os.rmdir("lock"))
"#;

#[tokio::test]
async fn what_a_broken_start_leaves_behind_does_not_matter() {
    let sample = Sample::with(
        "import os\nif 1 > 2:\n    os._exit(0)\nA = 5 + 6\n",
        "import price\n\ndef test_it():\n    pass\n",
    );
    sample.write("conftest.py", LOCKS);
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("1 > 2", "True")), "killed");
    assert_eq!(
        audit.of("5 + 6", "5 - 6"),
        &Outcome::Survived { tests_run: 1 }
    );
}

/// Where a test can keep something that Chaos does not put back.
const OUTSIDE: &str = "import os, sqlite3\nfrom pathlib import Path\n\
                       OUTSIDE = Path(__file__).resolve().parents[2]\n";
const TWO_CHECKED: &str =
    "def total(a, b):\n    return a + b\n\ndef large(a):\n    return a > 100\n";

#[tokio::test]
async fn test_that_fails_ever_after_by_something_outside_the_project_kills_nothing() {
    let sample = Sample::with(
        TWO_CHECKED,
        &format!(
            "{OUTSIDE}from price import large, total\n\n\
             def test_db():\n    assert total(1, 2) == 3\n    large(500)\n    \
             db = sqlite3.connect(OUTSIDE / 'shop.db')\n    db.execute('create table orders (n)')\n"
        ),
    );
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("not measured"), "{:#?}", audit.words());
}

#[tokio::test]
async fn files_that_fail_to_load_ever_after_kill_nothing() {
    // The first mutant ends pytest, which leaves a lock outside the project.
    let sample = Sample::with(
        "import os\nif 1 > 2:\n    os._exit(0)\nA = 5 + 6\n",
        "import price\n\ndef test_it():\n    pass\n",
    );
    sample.write(
        "conftest.py",
        &LOCKS.replace(
            "\"lock\"",
            "os.path.dirname(os.path.dirname(__file__)) + \"/outside\"",
        ),
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("1 > 2", "True")), "not measured");
    assert_eq!(word(audit.of("5 + 6", "5 - 6")), "not measured");
}

#[tokio::test]
async fn every_job_finds_what_was_made_while_loading() {
    let sample = Sample::with(
        TWO_CHECKED,
        "import os\nfrom price import large, total\n\n\
         def test_total():\n    assert total(1, 2) == 3\n    assert large(101)\n    \
         assert open('made').read() == 'while loading'\n    os.remove('made')\n    \
         open('pyproject.toml', 'w').close()\n",
    );
    sample.write(
        "conftest.py",
        "with open('made', 'w') as file:\n    file.write('while loading')\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
    assert_eq!(
        audit.of("a > 100", "a >= 100"),
        &Outcome::Survived { tests_run: 1 }
    );
}

#[tokio::test]
async fn project_that_changes_during_the_audit_is_an_error_when_it_matters() {
    for (used, text) in [(true, "new"), (false, "old")] {
        let sample = Sample::with(
            TWO_CHECKED,
            &format!(
                "from price import total\n\ndef test_total():\n    \
                 if {}:\n        open('data.txt', 'w').close()\n    \
                 assert total(1, 2) == 3\n",
                if used { "True" } else { "False" }
            ),
        );
        let data = sample.repo.join("data.txt");
        fs::write(&data, "old").unwrap();
        let (stop, change) = (CancellationToken::new(), |p: Progress| {
            if p.done == 1 {
                fs::write(&data, "new").unwrap();
            }
        });
        let audit = sample
            .audit_with("price.py", 60, stop, |_| {}, |_| {}, change)
            .await;
        if used {
            let path = data.clone();
            assert_eq!(audit.failure(), &Failure::ProjectChanged { path });
        } else {
            assert_eq!(word(audit.of("a + b", "a - b")), "killed", "{text}");
        }
    }
}

#[tokio::test]
async fn mutants_with_their_own_session_share_the_other_starts() {
    let sample = Sample::with(
        "A = 1 + 2\nB = 3 + 4\nC = 5 + 6\n",
        "import price\n\ndef test_first():\n    pass\n\ndef test_a():\n    \
         assert price.A == 3\n\ndef test_b():\n    assert price.B == 7\n",
    );
    sample.write(
        "conftest.py",
        "import os\n\ndef pytest_configure():\n    \
         folder = os.path.dirname(os.path.dirname(__file__))\n    \
         with open(folder + '/starts', 'a') as file:\n        file.write('x')\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.of("1 + 2", "1 - 2"),
        &killed("tests/test_price.py::test_a")
    );
    assert_eq!(
        audit.of("3 + 4", "3 - 4"),
        &killed("tests/test_price.py::test_b")
    );
    assert_eq!(
        audit.of("5 + 6", "5 - 6"),
        &Outcome::Survived { tests_run: 3 }
    );
    // The first run, one for each mutant, one to see whether the tests pass in this order
    // and one for the final check.
    let starts = fs::read_to_string(audit.sandbox.root().with_file_name("starts")).unwrap();
    assert_eq!(starts.len(), 3 + audit.mutants.len());
}

#[tokio::test]
async fn mutant_that_its_own_jobs_do_not_reach_again_is_not_measured() {
    let sample = Sample::with(
        TWO_CHECKED,
        &format!(
            "{OUTSIDE}from price import total\n\n\
             def test_cached():\n    cache = OUTSIDE / 'cache.txt'\n    \
             if not cache.exists():\n        cache.write_text(str(total(1, 2)))\n    \
             assert cache.read_text() == '3'\n"
        ),
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a + b", "a - b")), "not measured");
    assert_eq!(word(audit.of("a > 100", "a >= 100")), "not reached");
}

#[tokio::test]
async fn test_that_only_calls_the_code_does_not_vouch_for_one_that_no_longer_does() {
    let sample = Sample::with(
        TWO_CHECKED,
        &format!(
            "{OUTSIDE}from price import total\n\n\
             def test_cached():\n    cache = OUTSIDE / 'cache.txt'\n    \
             if not cache.exists():\n        cache.write_text(str(total(1, 2)))\n    \
             assert cache.read_text() == '3'\n\n\
             def test_smoke():\n    total(5, 6)\n"
        ),
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a + b", "a - b")), "not measured");
    assert_eq!(word(audit.of("a + b", "None")), "not measured");
}

#[tokio::test]
async fn process_that_cannot_be_ended_costs_the_session_and_not_the_outcome() {
    // Each session ignores the first kill of a group, as if the process were stuck.
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import subprocess\nfrom price import total\n\n\
         def test_total():\n    subprocess.Popen(['sleep', '600'])\n    \
         assert total(1, 2) == 3\n",
    );
    sample.write(
        "conftest.py",
        "import os\nstarts = os.path.dirname(os.path.dirname(__file__)) + '/starts'\n\
         with open(starts, 'a') as file:\n    file.write('x')\n\
         if os.path.getsize(starts) == 1:\n    os.killpg = lambda group, signal: None\n",
    );
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    let starts = fs::read_to_string(audit.sandbox.root().with_file_name("starts")).unwrap();
    assert_eq!(starts, "xx");
}

#[tokio::test]
async fn job_that_is_slow_to_end_is_still_timed_out() {
    // As when the kernel needs a while to end a process.
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import time\nfrom price import total\n\n\
         def test_total():\n    if total(1, 2) != 3:\n        time.sleep(600)\n",
    );
    sample.write(
        "conftest.py",
        "import chaos_plugin, time\nend_group = chaos_plugin._end_group\n\n\
         def slowly(group):\n    gone = end_group(group)\n    time.sleep(1.8)\n    \
         return gone\n\nchaos_plugin._end_group = slowly\n",
    );
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("timed out"), "{:#?}", audit.words());
}

#[tokio::test]
async fn test_that_never_reached_the_mutant_only_has_to_pass() {
    // The tests disturb each other, so in the end each runs alone, and then the first one
    // never loads the file.
    let sample = Sample::with(
        "RATE = 2 + 3\nUNUSED = 7 * 8\n\ndef total(a, b):\n    return a + b\n",
        "import time\n\nseen = []\n\n\
         def test_clean():\n    time.sleep(0.2)\n    assert seen == []\n\n\
         def test_lazy():\n    import price\n    seen.append(1)\n    \
         assert price.RATE == 5\n    assert price.total(1, 2) == 3\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.of("7 * 8", "7 / 8"),
        &Outcome::Survived { tests_run: 2 }
    );
    assert_eq!(
        audit.of("2 + 3", "2 - 3"),
        &killed("tests/test_price.py::test_lazy")
    );
}

#[tokio::test]
async fn test_that_skips_itself_counts_as_pytest_counts_it() {
    let sample = Sample::with(
        TWO_CHECKED,
        "import pytest\nfrom price import large, total\n\n\
         def test_skips_with_the_mutant():\n    if total(1, 2) != 3:\n        pytest.skip()\n\n\
         def test_skips_without_it():\n    if not large(100):\n        pytest.skip()\n    \
         assert False\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.of("a + b", "a - b"),
        &Outcome::Survived { tests_run: 1 }
    );
    assert_eq!(
        audit.of("a > 100", "a >= 100"),
        &killed("tests/test_price.py::test_skips_without_it")
    );
}

#[tokio::test]
async fn mutant_that_changes_which_tests_there_are_is_not_guessed() {
    let sample = Sample::with(
        "SIZE = 1 + 1\n",
        "import price, pytest\n\n@pytest.mark.parametrize('n', range(price.SIZE))\n\
         def test_n(n):\n    assert n < 2\n",
    );
    let audit = sample.audit("price.py").await;
    assert!(matches!(
        audit.of("1 + 1", "1 - 1"),
        Outcome::NotMeasured { .. }
    ));
}

#[tokio::test]
async fn os_exit_in_code_is_a_kill() {
    let audit = Sample::copy_of("exits").audit("program.py").await;
    audit.assert_expected("exits", "program.py");
    let ids: Vec<&Outcome> = audit
        .mutants
        .iter()
        .filter(|m| m.function == "leave" && m.replacement == "code >= 0")
        .map(|m| &audit.results().outcomes[&m.id])
        .collect();
    assert_eq!(ids, [&killed("tests/test_program.py::test_leave")]);
}

#[tokio::test]
async fn sys_exit_in_code_is_a_kill() {
    let audit = Sample::copy_of("exits").audit("program.py").await;
    let ids: Vec<&Outcome> = audit
        .mutants
        .iter()
        .filter(|m| m.function == "stop" && m.replacement == "code >= 0")
        .map(|m| &audit.results().outcomes[&m.id])
        .collect();
    assert_eq!(ids, [&killed("tests/test_program.py::test_stop")]);
}

#[tokio::test]
async fn background_process_is_gone_afterwards() {
    let sample = Sample::copy_of("background");
    let audit = sample.audit("server.py").await;
    assert_eq!(
        audit.of("port + 1", "port - 1"),
        &killed("tests/test_server.py::test_start")
    );
    let pids = fs::read_to_string(audit.sandbox.root().with_file_name("pids")).unwrap();
    assert!(pids.lines().count() >= 2, "{pids}");
    for pid in pids.lines() {
        // SAFETY: signal 0 only asks whether the process exists.
        let exists = unsafe { libc::kill(pid.parse().unwrap(), 0) } == 0;
        assert!(!exists, "{pid} still runs");
    }
}

#[tokio::test]
async fn cache_that_one_test_fills_does_not_hide_a_mutant_from_the_next() {
    // In one process the second test would only see what the first one has cached, and
    // would not reach the function at all.
    let sample = Sample::with(
        "from functools import lru_cache\n\n@lru_cache\ndef double(a):\n    return a * 2\n",
        "from price import double\n\ndef test_fills():\n    double(3)\n\n\
         def test_checks():\n    assert double(3) == 6\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.of("a * 2", "a / 2"),
        &killed("tests/test_price.py::test_checks")
    );
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
}

#[tokio::test]
async fn mutant_that_makes_one_test_break_the_next_is_killed() {
    // With the mutant, `test_a` leaves something behind that makes `test_b` fail. Alone
    // `test_b` passes, but plain pytest runs them together and fails.
    let sample = Sample::with(
        "seen = []\n\ndef note(a):\n    if a > 5:\n        seen.append(a)\n    return True\n",
        "import price\n\ndef test_a():\n    price.note(5)\n\n\
         def test_b():\n    assert price.seen == []\n    price.note(1)\n\n\
         def test_c():\n    price.note(1)\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.of("a > 5", "a >= 5"),
        &killed("tests/test_price.py::test_b")
    );
}

#[tokio::test]
async fn tests_that_disturb_each_other_without_the_mutant_do_not_kill_it() {
    // The slow test runs last here and first in the file, and breaks when it comes last.
    let sample = Sample::with(
        "def note(a):\n    return a > 5\n",
        "import time, price\nstate = []\n\n\
         def test_slow():\n    time.sleep(0.15)\n    price.note(1)\n    assert state == []\n\n\
         def test_quick():\n    price.note(1)\n    state.append(1)\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.of("a > 5", "a >= 5"),
        &Outcome::Survived { tests_run: 2 }
    );
}

#[tokio::test]
async fn test_that_only_starts_the_program_counts() {
    let sample = Sample::with(
        "RATE = 1 + 1\n\ndef total(a, b):\n    return a + b\n\n\
         if __name__ == '__main__':\n    print(total(1, 2) * RATE)\n",
        "import subprocess, sys\n\ndef test_program():\n    \
         out = subprocess.run([sys.executable, 'price.py'], stdout=subprocess.PIPE, text=True)\n    \
         assert out.stdout == '6\\n'\n",
    );
    let audit = sample.audit("price.py").await;
    let expected = killed("tests/test_price.py::test_program");
    assert_eq!(audit.of("a + b", "a - b"), &expected);
    assert_eq!(audit.of("1 + 1", "1 - 1"), &expected);
    assert!(!audit.results().no_test_loads_file);
}

#[tokio::test]
async fn mutant_that_was_left_out_never_runs() {
    let sample = Sample::copy_of("outcomes");
    let audit = sample
        .audit_with(
            "price.py",
            60,
            CancellationToken::new(),
            |_| {},
            |left_out| {
                left_out.push(LeftOut {
                    id: 1,
                    reason: "for this test",
                });
            },
            |_| {},
        )
        .await;
    assert_eq!(
        audit.results().outcomes[&1],
        Outcome::NotMeasured {
            reason: "for this test"
        }
    );
}

#[tokio::test]
async fn lost_process_makes_survivors_unmeasured_and_keeps_kills() {
    // The second Python has no variables of Chaos, and neither its group nor its parent is
    // the job, so it cannot know which mutant is active.
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n\ndef large(a):\n    return a > 9\n\n\
         def other(a):\n    return a * 2\n",
        "import os, subprocess, sys\nfrom price import large, total\n\n\
         def test_total():\n    assert total(1, 2) == 3\n\n\
         def test_large():\n    assert large(50)\n\n\
         def test_lost():\n    \
         command = f'{sys.executable} -c \"import sys; sys.path.insert(0, str()); import price\"; true'\n    \
         subprocess.run(['sh', '-c', command], start_new_session=True, check=True,\n        \
         env={'PYTHONPATH': os.environ['PYTHONPATH']})\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
    assert_eq!(word(audit.of("a > 9", "a >= 9")), "not measured");
    assert_eq!(word(audit.of("a * 2", "a / 2")), "not measured");
}

#[tokio::test]
async fn mutant_that_kills_or_stops_pytest_spoils_only_itself() {
    for signal in ["SIGKILL", "SIGSTOP"] {
        spoils_only_itself(signal).await;
    }
}

async fn spoils_only_itself(signal: &str) {
    let source = format!(
        "import os, signal\n\ndef maybe(a):\n    if a > 5:\n        \
         os.kill(os.getppid(), signal.{signal})\n    return a\n\n\
         def total(a, b):\n    return a + b\n"
    );
    let sample = Sample::with(
        &source,
        "from price import maybe, total\n\ndef test_maybe():\n    assert maybe(5) == 5\n\n\
         def test_total():\n    assert total(1, 2) == 3\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a > 5", "a >= 5")), "not measured");
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
}

// --- The first run --------------------------------------------------------------------

fn names(tests: &[&str]) -> Vec<String> {
    tests
        .iter()
        .map(|test| format!("tests/test_price.py::{test}"))
        .collect()
}

#[tokio::test]
async fn failing_suite_names_the_tests() {
    let audit = Sample::copy_of("failing_suite").audit("price.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::TestsFail {
            names: names(&["test_wrong", "test_also_wrong"])
        }
    );
}

#[tokio::test]
async fn test_that_dies_in_the_first_run_fails() {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import os\nfrom price import total\n\ndef test_total():\n    assert total(1, 2) == 3\n\n\
         def test_dies():\n    os._exit(0)\n\ndef test_kills():\n    os.kill(os.getppid(), 9)\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::TestsFail {
            names: names(&["test_dies", "test_kills"])
        }
    );
}

#[tokio::test]
async fn test_that_hangs_in_the_first_run_is_named() {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import threading\nfrom price import total\n\n\
         def test_total():\n    assert total(1, 2) == 3\n\n\
         def test_hangs():\n    threading.Event().wait()\n\ndef test_after():\n    pass\n",
    );
    let audit = sample.audit_within("price.py", 4).await;
    assert_eq!(
        audit.failure(),
        &Failure::TooSlow {
            running: names(&["test_hangs"]).pop(),
            finished: 1,
            total: 3,
        }
    );
    assert!(audit.took < Duration::from_secs(4), "{:?}", audit.took);
}

#[tokio::test]
async fn test_that_only_fails_on_the_prepared_file_is_blamed_on_chaos() {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import price\n\ndef test_names():\n    \
         assert [n for n in vars(price) if not n.startswith('__')] == ['total']\n",
    );
    let audit = sample.audit("price.py").await;
    let failure = audit.failure();
    assert_eq!(
        failure,
        &Failure::BrokenByChaos {
            names: names(&["test_names"])
        }
    );
    let text = failure.to_string();
    assert!(
        text.contains("_chaos_sys") && text.contains("_chaos_rt"),
        "{text}"
    );
}

#[tokio::test]
async fn tests_that_cannot_be_loaded_are_an_error() {
    let sample = Sample::with("A = 1 + 1\n", "import price, does_not_exist\n");
    let audit = sample.audit("price.py").await;
    let Failure::CannotCollect { text } = audit.failure() else {
        panic!("{:?}", audit.result);
    };
    assert!(text.contains("does_not_exist"), "{text}");
}

#[tokio::test]
async fn tests_that_never_finish_loading_are_an_error() {
    let sample = Sample::with(
        "A = 1 + 1\n",
        "import price, threading\nthreading.Event().wait()\n",
    );
    let audit = sample.audit_within("price.py", 4).await;
    assert_eq!(
        audit.failure(),
        &Failure::TooSlow {
            running: None,
            finished: 0,
            total: 0,
        }
    );
    assert!(audit.took < Duration::from_secs(4), "{:?}", audit.took);
}

#[tokio::test]
async fn untested_file_reports_not_reached() {
    let audit = Sample::copy_of("untested").audit("price.py").await;
    assert!(audit.results().no_test_loads_file);
    assert!(audit.all_are("not reached"), "{:#?}", audit.words());
}

#[tokio::test]
async fn project_without_tests_reports_not_reached() {
    let sample = Sample::with("A = 1 + 1\n", "");
    fs::remove_dir_all(sample.repo.join("tests")).unwrap();
    let audit = sample.audit("price.py").await;
    assert!(audit.results().no_test_loads_file);
    assert!(audit.all_are("not reached"));
}

#[tokio::test]
async fn after_a_fallback_files_that_cannot_be_loaded_are_skipped() {
    let sample = Sample::copy_of("untested");
    sample.write("tests/test_broken.py", "import does_not_exist\n");
    let audit = sample.audit("price.py").await;
    let results = audit.results();
    assert!(results.no_test_loads_file);
    assert_eq!((results.files_used, results.other_files_not_tried), (1, 1));
    assert!(audit.all_are("not reached"));
}

#[tokio::test]
async fn after_a_fallback_a_file_that_chaos_breaks_is_not_skipped_in_silence() {
    let sample = Sample::copy_of("untested");
    sample.write("tests/test_broken.py", "import does_not_exist\n");
    sample.write(
        "tests/test_names.py",
        "price = getattr(__import__('importlib'), 'import_module')('pri' + 'ce')\n\
         assert not [n for n in vars(price) if n.startswith('_chaos')]\n\n\
         def test_it():\n    pass\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::BrokenByChaos {
            names: vec!["tests/test_names.py".to_string()]
        }
    );
}

#[tokio::test]
async fn other_copy_is_an_error() {
    let audit = Sample::copy_of("other_copy").audit("shop/cart.py").await;
    let Failure::OtherCopyLoaded { path } = audit.failure() else {
        panic!("{:?}", audit.result);
    };
    assert!(path.ends_with("vendor/shop/cart.py"), "{path:?}");
}

#[tokio::test]
async fn order_dependent_test_is_left_out() {
    let audit = Sample::copy_of("order_dependent").audit("store.py").await;
    audit.assert_expected("order_dependent", "store.py");
    let results = audit.results();
    assert_eq!(
        results.unreliable_tests,
        ["tests/test_store.py::test_second"]
    );
    assert_eq!(results.tests_used, 2);
}

#[tokio::test]
async fn nothing_is_called_not_reached_when_every_test_is_unreliable() {
    // Passes only when an earlier process has run it before, as the second run does.
    let sample = Sample::with(
        TWO,
        &format!(
            "{OUTSIDE}from price import total\n\ndef test_total():\n    \
             assert total(1, 2) == 3\n    mark = OUTSIDE / 'mark'\n    \
             before = mark.exists()\n    mark.touch()\n    assert before\n"
        ),
    );
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("not measured"), "{:#?}", audit.words());
    let results = audit.results();
    assert_eq!(results.unreliable_tests, names(&["test_total"]));
    assert!(!results.no_test_loads_file);
}

#[tokio::test]
async fn test_files_that_only_load_with_the_unchanged_file_are_blamed_on_chaos() {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import price\nassert not [n for n in vars(price) if n.startswith('_chaos')]\n\n\
         def test_total():\n    assert price.total(1, 2) == 3\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::BrokenByChaos {
            names: vec!["tests/test_price.py".to_string()]
        }
    );
}

#[tokio::test]
async fn unchanged_file_is_tried_with_the_same_tests() {
    // It needs the test before it, and it looks at the names in the module.
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import price\nstate = []\n\ndef test_a():\n    state.append(1)\n\n\
         def test_b():\n    assert state\n    \
         assert not [n for n in vars(price) if n.startswith('_chaos')]\n",
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::BrokenByChaos {
            names: names(&["test_b"])
        }
    );
}

// --- Rings and other files ------------------------------------------------------------

#[tokio::test]
async fn next_ring_is_used_only_when_needed() {
    let sample = Sample::copy_of("rings");
    let audit = sample.audit("core.py").await;
    audit.assert_expected("rings", "core.py");
    let results = audit.results();
    assert_eq!((results.files_used, results.files_left_out), (1, 1));
    assert_eq!(results.tests_used, 1);

    let audit = sample.audit("extra.py").await;
    audit.assert_expected("rings", "extra.py");
    let results = audit.results();
    assert_eq!((results.files_used, results.files_left_out), (2, 0));
    assert_eq!(results.tests_used, 2);
}

#[tokio::test]
async fn left_out_rings_give_not_measured() {
    // The second ring takes longer than the first run may, so it is not used.
    let audit = Sample::copy_of("slow_ring")
        .audit_within("core.py", 6)
        .await;
    audit.assert_expected("slow_ring", "core.py");
    let results = audit.results();
    assert_eq!((results.files_used, results.files_left_out), (1, 1));
    assert_eq!(
        results.still_running.as_deref(),
        Some("tests/test_service.py::test_run")
    );
    assert!(audit.took < Duration::from_secs(6), "{:?}", audit.took);
}

#[tokio::test]
async fn later_ring_that_fails_is_an_error_too() {
    let sample = Sample::copy_of("rings");
    sample.write(
        "tests/test_service.py",
        "import service\n\ndef test_run():\n    assert service.run(3) == 0\n",
    );
    let audit = sample.audit("extra.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::TestsFail {
            names: vec!["tests/test_service.py::test_run".to_string()]
        }
    );
    sample.write("tests/test_service.py", "import service, does_not_exist\n");
    let audit = sample.audit("extra.py").await;
    assert!(matches!(audit.failure(), Failure::CannotCollect { .. }));
}

const TWO: &str = "def total(a, b):\n    return a + b\n\ndef half(a):\n    return a / 2\n";
const TOTAL: &str = "from price import total\n\ndef test_total():\n    assert total(1, 2) == 3\n";
/// Loads `price` in a way that is not followed, and reaches `half` only.
const HIDDEN: &str = "def test_half():\n    load = getattr(__import__('importlib'), 'import_module')\n    price = load('pri' + 'ce')\n    \
                      assert price.half(4) == 2\n";

/// Audits `TWO`, where every file but `test_price.py` must be one that was not chosen.
async fn audit_rest(sample: &Sample, seconds: u64) -> Audit {
    sample
        .audit_with(
            "price.py",
            seconds,
            CancellationToken::new(),
            |selection| {
                assert_eq!(selection.rings.len(), 1);
                assert!(!selection.rest.is_empty() && !selection.fallback);
            },
            |_| {},
            |_| {},
        )
        .await
}

#[tokio::test]
async fn other_test_file_can_reach_the_rest() {
    let sample = Sample::with(TWO, TOTAL);
    sample.write("tests/test_hidden.py", HIDDEN);
    let audit = audit_rest(&sample, 60).await;
    assert_eq!(
        audit.of("a / 2", "a * 2"),
        &killed("tests/test_hidden.py::test_half")
    );
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    let results = audit.results();
    assert_eq!((results.files_used, results.other_files_not_tried), (1, 0));
}

#[tokio::test]
async fn other_test_file_that_reaches_a_constant_gets_its_own_session() {
    let source = format!("{TWO}\ndef late():\n    import rates\n    return rates.RATE\n");
    let sample = Sample::with(&source, TOTAL);
    sample.write("rates.py", "RATE = 2 + 3\nSPARE = 4 + 5\n");
    sample.write("tests/test_plain.py", "def test_p():\n    pass\n");
    sample.write("conftest.py", LOCKS);
    sample.write(
        "tests/test_hidden.py",
        "def test_rate():\n    load = getattr(__import__('importlib'), 'import_module')\n    assert load('ra' + 'tes').RATE == 5\n",
    );
    let audit = sample
        .audit_with(
            "rates.py",
            60,
            CancellationToken::new(),
            |selection| {
                // As if only the file that loads nothing had been chosen.
                let all: Vec<PathBuf> = selection.rings.concat();
                let (rest, ring) = all
                    .into_iter()
                    .chain(std::mem::take(&mut selection.rest))
                    .partition(|file| file.ends_with("test_hidden.py"));
                selection.rings = vec![ring];
                selection.rest = rest;
                selection.fallback = false;
            },
            |_| {},
            |_| {},
        )
        .await;
    assert_eq!(word(audit.of("2 + 3", "2 - 3")), "killed");
    assert_eq!(
        audit.of("4 + 5", "4 - 5"),
        &Outcome::Survived { tests_run: 1 }
    );
    assert!(!audit.results().no_test_loads_file);
}

#[tokio::test]
async fn broken_other_test_files_change_nothing() {
    let sample = Sample::with(TWO, TOTAL);
    sample.write("tests/a/conftest.py", "raise RuntimeError('broken')\n");
    sample.write("tests/a/test_conftest.py", "def test_c():\n    pass\n");
    sample.write(
        "tests/test_dies.py",
        "import os\n\ndef test_d():\n    os._exit(0)\n",
    );
    sample.write("tests/test_fails.py", "def test_f():\n    assert False\n");
    sample.write("tests/test_hidden.py", HIDDEN);
    sample.write("tests/test_imports.py", "import does_not_exist\n");
    sample.write(
        "tests/test_kills.py",
        "import os\n\ndef test_k():\n    os.kill(os.getppid(), 9)\n",
    );
    let audit = audit_rest(&sample, 60).await;
    // Files before and after the one that helps are broken. It stops once nothing is left to
    // reach, so the last one has not been tried either.
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().other_files_not_tried, 5);
    fs::remove_file(sample.repo.join("tests/test_hidden.py")).unwrap();
    let audit = audit_rest(&sample, 60).await;
    assert_eq!(audit.of("a / 2", "a * 2"), &Outcome::NotReached);
    assert_eq!(audit.results().other_files_not_tried, 5);
    assert!(!audit.results().partial);
}

#[tokio::test]
async fn mutant_that_only_a_broken_other_file_reaches_is_not_measured() {
    let sample = Sample::with(TWO, TOTAL);
    sample.write(
        "tests/test_hidden.py",
        &HIDDEN.replace("half(4) == 2", "half(4) == 3"),
    );
    let audit = audit_rest(&sample, 60).await;
    assert_eq!(word(audit.of("a / 2", "a * 2")), "not measured");
    assert_eq!(audit.results().other_files_not_tried, 1);
}

#[tokio::test]
async fn other_test_file_that_hangs_leaves_time_for_the_next() {
    let sample = Sample::with(TWO, TOTAL);
    sample.write(
        "tests/test_a.py",
        "import threading\n\ndef test_a():\n    threading.Event().wait()\n",
    );
    sample.write("tests/test_hidden.py", HIDDEN);
    let audit = audit_rest(&sample, 6).await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().other_files_not_tried, 1);
}

// --- Time -----------------------------------------------------------------------------

#[tokio::test]
async fn deadline_gives_partial_results() {
    let audit = Sample::copy_of("slow_tests")
        .audit_within("numbers_.py", 4)
        .await;
    let results = audit.results();
    let count = |wanted: &str| audit.words().values().filter(|w| *w == wanted).count();
    assert!(results.partial);
    assert!(
        count("not run") > 0 && count("survived") > 0,
        "{results:#?}"
    );
    assert_eq!(count("not run") + count("survived"), audit.mutants.len());
    assert!(audit.took < Duration::from_millis(5500), "{:?}", audit.took);
}

#[tokio::test]
async fn deadline_during_a_job_is_not_a_timeout() {
    let sample = Sample::with(
        "def wait(a):\n    while a > 1:\n        pass\n    return a\n",
        "import time\nfrom price import wait\n\n\
         def test_wait():\n    time.sleep(1)\n    wait(1)\n",
    );
    // The endless mutant gets at least 5 seconds, and there are not that many.
    let audit = sample.audit_within("price.py", 5).await;
    assert_eq!(word(audit.of("a > 1", "a >= 1")), "not run");
    assert!(audit.results().partial);
}

#[tokio::test]
async fn time_is_kept_to_confirm_what_was_killed() {
    // After the first mutants only endless ones are left.
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n\n\
         def wait(a):\n    while a > 1:\n        pass\n    return a\n",
        "import time\nfrom price import total, wait\n\n\
         def test_total():\n    assert total(1, 2) == 3\n\n\
         def test_wait():\n    time.sleep(1.5)\n    wait(1)\n",
    );
    let audit = sample.audit_within("price.py", 7).await;
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
    assert_eq!(word(audit.of("a > 1", "a >= 1")), "not run");
    assert!(audit.results().partial);
    assert!(audit.took < Duration::from_secs(7), "{:?}", audit.took);
}

#[tokio::test]
async fn no_time_at_all_runs_nothing() {
    let audit = Sample::copy_of("outcomes")
        .audit_within("price.py", 0)
        .await;
    assert!(audit.all_are("not run"));
    assert!(audit.results().partial && !audit.results().no_test_loads_file);
}

#[test]
fn the_work_can_move_between_threads() {
    // Compiled only. The MCP server runs an audit in a task of its own.
    fn is_send(_: impl Send) {}
    fn _check(context: &'static Context<'static>) {
        is_send(test_mutants(context, CancellationToken::new(), |_| {}));
    }
    let _ = _check;
}

async fn cancelled_when(name: &str, file: &str, done: usize) {
    let sample = Sample::copy_of(name);
    let stop = CancellationToken::new();
    let cancelled_at = RefCell::new(None);
    let audit = sample
        .audit_with(
            file,
            60,
            stop.clone(),
            |_| {},
            |_| {},
            |progress| {
                if progress.done == done && cancelled_at.borrow().is_none() {
                    // A moment later, when something is running.
                    let stop = stop.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        stop.cancel();
                    });
                    *cancelled_at.borrow_mut() = Some(Instant::now());
                }
            },
        )
        .await;
    assert_eq!(audit.failure(), &Failure::Cancelled);
    let waited = cancelled_at.borrow().unwrap().elapsed() - Duration::from_millis(600);
    assert!(waited < Duration::from_secs(2), "{waited:?}");
}

#[tokio::test]
async fn cancel_stops_within_two_seconds() {
    // While a mutant is tested, and in the first run.
    cancelled_when("slow_tests", "numbers_.py", 2).await;
    cancelled_when("slow_ring", "core.py", 0).await;
}

#[tokio::test]
async fn two_audits_give_the_same_results() {
    let sample = Sample::copy_of("ledger");
    let first = sample.audit("ledger.py").await;
    let second = sample.audit("ledger.py").await;
    assert_eq!(first.results(), second.results());
}

// --- Compared with plain pytest -------------------------------------------------------

/// The source with one mutant written straight into it, without switches.
fn mutated(source: &str, m: &Mutant) -> String {
    let replace = |start: usize, end: usize, text: &str| {
        format!("{}{text}{}", &source[..start], &source[end..])
    };
    let line_start = |at: usize| source[..at].rfind('\n').map_or(0, |i| i + 1);
    match m.place {
        Place::Expression => replace(m.span.start, m.span.end, &format!("({})", m.replacement)),
        Place::AugAssign { statement } => replace(statement.start, statement.end, &m.replacement),
        Place::FunctionBody { insert_at } => {
            let indent = &source[line_start(insert_at)..insert_at];
            replace(insert_at, insert_at, &format!("return\n{indent}"))
        }
        Place::MatchCase {
            guard: Some(guard), ..
        } => replace(guard.start, guard.end, "False"),
        Place::MatchCase { guard: None, colon } => replace(colon, colon, " if False"),
    }
}

/// Whether plain pytest fails on a copy of the project with this mutant.
fn plain_pytest_fails(name: &str, file: &str, source: &str) -> bool {
    let sample = Sample::copy_of(name);
    sample.write(file, source);
    let mut pytest = Command::new(common::python())
        .args(["-m", "pytest", "-q", "-x", "-p", "no:cacheprovider"])
        .current_dir(&sample.repo)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = pytest.try_wait().unwrap() {
            return !status.success();
        }
        if Instant::now() > deadline {
            pytest.kill().unwrap();
            pytest.wait().unwrap();
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `unknown` are the labels of the mutants that cannot be measured in an honest way.
async fn compare_with_plain_pytest(name: &str, file: &str, unknown: &[&str]) {
    let audit = Sample::copy_of(name).audit(file).await;
    let source = fs::read_to_string(folder_of(name).join(file)).unwrap();
    assert!(!plain_pytest_fails(name, file, &source), "the tests pass");
    // Four at a time, to keep the machine usable.
    let queue = std::sync::Mutex::new(audit.mutants.iter());
    let fails = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let Some(m) = queue.lock().unwrap().next() else {
                        return;
                    };
                    let result = plain_pytest_fails(name, file, &mutated(&source, m));
                    fails.lock().unwrap().insert(m.id, result);
                }
            });
        }
    });
    let fails = fails.into_inner().unwrap();
    let mut different = Vec::new();
    for m in &audit.mutants {
        let outcome = &audit.results().outcomes[&m.id];
        let plain = if fails[&m.id] { "fails" } else { "passes" };
        println!("| {} | {} | {plain} |", label(m), word(outcome));
        let same = match outcome {
            Outcome::Killed { .. } | Outcome::TimedOut => fails[&m.id],
            Outcome::Survived { .. } | Outcome::NotReached => !fails[&m.id],
            Outcome::NotMeasured { .. } => unknown.contains(&label(m).as_str()),
            Outcome::NotRun { .. } => false,
        };
        if !same {
            different.push(format!("{}: {outcome:?}, plain pytest {plain}", label(m)));
        }
    }
    assert_eq!(different, [""; 0]);
}

#[tokio::test]
async fn basic_project_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("basic", "shop/cart.py", &[]).await;
}

#[tokio::test]
async fn made_up_project_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("ledger", "ledger.py", &[]).await;
}

#[tokio::test]
async fn folder_that_a_killed_test_leaves_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("leftover_folder", "price.py", &[]).await;
}

#[tokio::test]
async fn result_kept_in_a_file_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("file_cache", "price.py", &[]).await;
}

#[tokio::test]
async fn fixture_that_tests_share_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("shared_fixture", "price.py", &[]).await;
}

#[tokio::test]
async fn test_that_dies_halfway_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("dies_halfway", "price.py", &[]).await;
}

#[tokio::test]
async fn second_ring_that_starts_slowly_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("slow_second_ring", "price.py", &[]).await;
}

#[tokio::test]
async fn database_in_the_project_gives_what_plain_pytest_gives() {
    compare_with_plain_pytest("database", "price.py", &[]).await;
}
