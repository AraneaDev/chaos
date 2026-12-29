//! Tests mutants of small projects with real pytest.

mod common;

use chaos::config::{Settings, WarmStart};
use chaos::limits::Machine;
use chaos::mutant::{Mutant, Mutator, Outcome, Place, Skipped};
use chaos::process::Signal;
use chaos::project::Project;
use chaos::python::find::{FindOptions, find_mutants};
use chaos::python::instrument::{decode_source, instrument};
use chaos::python::select::select_tests;
use chaos::sandbox::Sandbox;
use chaos::schedule::{Context, Failure, Progress, Results, test_mutants};
use chaos::select::Selection;
use chaos::switches::LeftOut;
use common::expected::{Rows, rows_of};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
/// Some tests measure time, so not too many projects run at once.
static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

/// Seconds for an audit whose results are what a test is about. Far more than it needs, also
/// next to other programs. A test with something that hangs gives its own limit, as a first run
/// may take half of it.
const PLENTY: u64 = 1800;

/// For a test whose subject may break by never ending: it would then use all of `PLENTY`.
/// Five minutes is still far more than these need.
const FIVE_MINUTES: u64 = 300;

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
    /// A script that starts the usual Python with `site` on its path, once a module is
    /// installed there.
    python: Option<PathBuf>,
    /// Mutators that are switched off, so that a test can keep to the mutants it is about.
    off: Vec<Mutator>,
    /// False to keep one change or two of each operator and test, see `is_usual`.
    every_change: bool,
}

/// Whether this is one of the changes that a test about the schedule counts on. Its values
/// are chosen so that these give another result; with the other operators some of them give
/// the same one, such as `1 | 2` for `1 + 2`.
fn is_usual(m: &Mutant) -> bool {
    let usual: &[(&str, &str)] = match m.mutator {
        Mutator::Arithmetic => &[
            ("+", "-"),
            ("-", "+"),
            ("*", "/"),
            ("/", "*"),
            ("//", "*"),
            ("%", "*"),
            ("**", "*"),
            ("&", "|"),
            ("|", "&"),
            ("<<", ">>"),
            (">>", "<<"),
        ],
        Mutator::Boundary | Mutator::Equality => {
            return matches!(
                m.compared,
                Some(
                    ("<", "<=" | "!=")
                        | ("<=", "<" | "==")
                        | (">", ">=" | "!=")
                        | (">=", ">" | "==")
                        | ("==", "!=" | ">=" | "<=")
                        | ("!=", "==" | "<" | ">")
                )
            );
        }
        Mutator::Condition => return !m.replacement.starts_with("not "),
        _ => return true,
    };
    // Not looking at where it is: none of these tests has the same operator twice.
    usual.iter().any(|(from, to)| {
        m.replacement
            == m.original
                .replacen(&format!(" {from} "), &format!(" {to} "), 1)
    })
}

#[tokio::test]
async fn a_part_of_the_mutants_comes_out_as_in_a_full_audit() {
    let source = "\
RATE = 1 + 1
def total(a, b):
    return a + b
def net(a):
    return a - RATE
def deep(a):
    return [ROW]
"
    .replace("ROW", &format!("{}a", "a - ".repeat(150)));
    let tests = "\
import price
def test_total(): assert price.total(1, 2) == 3
def test_net(): price.net(1)
";
    let mut sample = Sample::with(&source, tests);
    sample.every_change = true;
    let all = sample.audit("price.py").await.without_sandbox();
    let all = &all.results().outcomes;
    // Line 7 has some that cannot be switched, and nothing may be said about those here.
    for (line, workers) in [(1, 1), (3, 3), (5, 1)] {
        let run = Run {
            workers: Some(workers),
            line: Some(line),
            ..Run::default()
        };
        // It also looks at whether there is an outcome and progress for just these.
        let part = sample.audit_as("price.py", run).await.without_sandbox();
        assert!(!part.mutants.is_empty());
        for (id, outcome) in &part.results().outcomes {
            assert_eq!(outcome, &all[id], "line {line}, {id}");
        }
        assert!(!part.results().partial);
    }
}

#[tokio::test]
async fn a_mutant_that_is_not_tested_changes_nothing_about_the_others() {
    // Line 6 is reached once and never again, which would say that a forked session does not do
    // what the first run did.
    let source = "\
import os
RATE = 1 + 1
def once(path):
    if not os.path.exists(path):
        open(path, 'w').close()
        return 1 + 2
    return 3
";
    let sample = Sample::empty();
    let marker = sample.repo.with_file_name("marker");
    let tests = format!("import price\ndef test_once(): assert price.once({marker:?}) == 3\n");
    let sample = Sample::with(source, &tests);
    let run = Run {
        line: Some(2),
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    let results = audit.results();
    assert_eq!(results.warm_off, None);
    assert!(results.warm_sessions > 0, "{results:?}");
}

#[tokio::test]
async fn a_test_that_uses_the_file_in_a_program_loads_it_for_every_line() {
    let source = "\
def total(a, b):
    return a + b
def unused(a):
    return a - 1
if __name__ == '__main__':
    print(total(1, 2))
";
    let tests = "import subprocess, sys\n\ndef test_program():\n    \
                 out = subprocess.run([sys.executable, 'price.py'], stdout=subprocess.PIPE, text=True)\n    \
                 assert out.stdout == '3\\n'\n";
    // That another copy is loaded too does not matter then.
    let with_copy = format!(
        "{tests}\ndef test_copy():\n    import importlib.util\n    \
         spec = importlib.util.spec_from_file_location('price', 'other/price.py')\n    \
         module = importlib.util.module_from_spec(spec)\n    sys.modules['price'] = module\n    \
         spec.loader.exec_module(module)\n    assert module.total(1, 2) == 3\n"
    );
    for tests in [tests, &with_copy] {
        let sample = Sample::with(source, tests);
        sample.write("other/price.py", source);
        for line in [None, Some(2), Some(4)] {
            let run = Run {
                line,
                ..Run::default()
            };
            let audit = sample.audit_as("price.py", run).await;
            assert!(!audit.results().no_test_loads_file, "{line:?}");
        }
    }
}

#[test]
fn the_usual_changes_have_one_for_every_operator_that_had_one() {
    for (from, to) in [
        ("+", "-"),
        ("-", "+"),
        ("*", "/"),
        ("/", "*"),
        ("//", "*"),
        ("%", "*"),
        ("**", "*"),
        ("&", "|"),
        ("|", "&"),
        ("<<", ">>"),
        (">>", "<<"),
    ] {
        let source = format!("x = a {from} b\n");
        let found = find_mutants(&source, &FindOptions::default()).unwrap();
        let usual = found.mutants.iter().filter(|m| is_usual(m));
        let usual: Vec<&str> = usual.map(|m| m.replacement.as_str()).collect();
        assert_eq!(usual, [format!("a {to} b")]);
    }
}

/// How to run an audit.
struct Run<'a> {
    seconds: u64,
    workers: Option<usize>,
    machine: &'a (dyn Fn() -> Machine + Sync),
    /// When sessions for mutants that work while loading are forked.
    warm: WarmStart,
    /// Of the mutants that are in the file, only the ones on this line are tested.
    line: Option<u32>,
    /// Whether fewer workers than asked for are used when more save no time.
    weighs: bool,
}

impl Default for Run<'_> {
    /// One worker, or the number would depend on the machine and on what else it does.
    fn default() -> Self {
        Run {
            seconds: PLENTY,
            workers: Some(1),
            machine: &roomy,
            // Then the tests do not depend on how fast this machine imports.
            warm: WarmStart::Always,
            line: None,
            // Most projects here are far too small for more than one.
            weighs: false,
        }
    }
}

/// This machine's memory, with at least 16 cores. `workers` is only an upper bound, so
/// without the cores a test that asks for four would get fewer on a small machine.
fn roomy() -> Machine {
    let real = Machine::now();
    Machine {
        cores: real.cores.max(16),
        ..real
    }
}

/// What an audit gave, with what was needed to read it.
struct Audit {
    result: Result<Results, Failure>,
    mutants: Vec<Mutant>,
    skipped: Vec<Skipped>,
    progress: Vec<Progress>,
    /// `None` when another audit of the same sample comes after it.
    sandbox: Option<Sandbox>,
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
        Sample {
            tmp,
            repo,
            python: None,
            off: Vec::new(),
            every_change: false,
        }
    }

    /// A module outside the project that its Python finds, as if installed.
    fn install(&mut self, name: &str, code: &str) {
        let root = self.repo.with_file_name("");
        let site = root.join("site");
        fs::create_dir_all(&site).unwrap();
        fs::write(site.join(format!("{name}.py")), code).unwrap();
        let script = root.join("py");
        let text = format!(
            "#!/bin/sh\nPYTHONPATH=\"${{PYTHONPATH:+$PYTHONPATH:}}{}\" exec {} \"$@\"\n",
            site.display(),
            common::python().display()
        );
        fs::write(&script, text).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        self.python = Some(script);
    }

    /// One of `tests/projects/python`.
    fn copy_of(name: &str) -> Sample {
        let mut sample = Sample::empty();
        sample.every_change = true;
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
            python: self.python.clone().unwrap_or_else(common::python),
            python_version: (3, 14),
            pytest_version: (9, 2),
            plugins: Vec::new(),
            notes: vec![],
        }
    }

    async fn audit(&self, file: &str) -> Audit {
        self.audit_within(file, PLENTY).await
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
        self.audit_on(
            file,
            Run {
                seconds,
                ..Run::default()
            },
            stop,
            change,
            prepare,
            on_progress,
        )
        .await
    }

    /// With this many workers, and the memory that the machine has.
    async fn audit_by(&self, file: &str, workers: usize) -> Audit {
        self.audit_by_within(file, workers, PLENTY).await
    }

    async fn audit_by_within(&self, file: &str, workers: usize, seconds: u64) -> Audit {
        let run = Run {
            workers: Some(workers),
            seconds,
            ..Run::default()
        };
        self.audit_as(file, run).await
    }

    async fn audit_as(&self, file: &str, run: Run<'_>) -> Audit {
        let stop = CancellationToken::new();
        self.audit_on(file, run, stop, |_| {}, |_| {}, |_| {}).await
    }

    async fn audit_on(
        &self,
        file: &str,
        run: Run<'_>,
        stop: CancellationToken,
        change: impl FnOnce(&mut Selection),
        prepare: impl FnOnce(&mut Vec<LeftOut>),
        on_progress: impl Fn(Progress),
    ) -> Audit {
        let project = self.project(file);
        let settings = Settings {
            time_limit: Duration::from_secs(run.seconds),
            workers: run.workers,
            warm_start: run.warm,
            workers_at_any_cost: !run.weighs,
            ..Settings::default()
        };
        let source = decode_source(&fs::read(&project.file).unwrap()).unwrap();
        let options = FindOptions {
            off: self.off.clone(),
            ..FindOptions::default()
        };
        let found = find_mutants(&source, &options).unwrap();
        let (mut mutants, skipped) = (found.mutants, found.skipped);
        mutants.retain(|m| self.every_change || is_usual(m));
        let sandbox = Sandbox::create_in(&project, &[], &self.repo.with_file_name("k")).unwrap();
        let mut instrumented = instrument(&source, &mutants, TOKEN, sandbox.runtime_dir()).unwrap();
        prepare(&mut instrumented.left_out);
        let switched = mutants.clone();
        mutants.retain(|m| run.line.is_none_or(|line| m.line == line));
        let mut selection = select_tests(&project, &settings).unwrap();
        change(&mut selection);

        // One with several workers runs alone.
        let turns = if run.workers == Some(1) { 1 } else { 3 };
        let _turn = AT_ONCE.acquire_many(turns).await.unwrap();
        let sandboxes = self.sandboxes();
        let seen = RefCell::new(Vec::new());
        let began = Instant::now();
        let context = Context {
            project: &project,
            sandbox: &sandbox,
            source: &source,
            instrumented: &instrumented,
            token: TOKEN,
            switched: &switched,
            mutants: &mutants,
            selection: &selection,
            settings: &settings,
            deadline: began + settings.time_limit,
            machine: run.machine,
        };
        let result = test_mutants(&context, stop, |progress| {
            seen.borrow_mut().push(progress);
            on_progress(progress);
        })
        .await;
        let took = began.elapsed();
        assert_eq!(self.left_running(), [0; 0], "after {result:?}");
        assert_eq!(self.sandboxes(), sandboxes, "after {result:?}");

        let progress = seen.into_inner();
        assert!(progress.iter().all(|p| p.total == mutants.len()));
        assert!(progress.is_sorted_by_key(|p| p.done), "{progress:?}");
        if let Ok(results) = &result {
            let ids: Vec<u32> = mutants.iter().map(|m| m.id).collect();
            assert!(
                results.outcomes.keys().eq(&ids),
                "one for every mutant: {:?} of {ids:?}",
                results.outcomes.keys()
            );
            assert_eq!(progress.last().map(|p| p.done), Some(ids.len()));
        }
        Audit {
            result,
            mutants,
            skipped,
            progress,
            sandbox: Some(sandbox),
            took,
        }
    }

    fn sandboxes(&self) -> usize {
        let folder = self.tmp.path().join("k/chaos/sandboxes");
        let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
        entries.filter(|entry| entry.path().is_dir()).count()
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
    fn without_sandbox(self) -> Audit {
        Audit {
            sandbox: None,
            ..self
        }
    }

    fn sandbox(&self) -> &Sandbox {
        self.sandbox.as_ref().unwrap()
    }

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
        let expected = Rows::from_file(&folder_of(name).join("expected.toml")).of_file(file);
        let actual = rows_of(file, &self.mutants, &self.results().outcomes, &self.skipped);
        if let Err(difference) = expected.compare(&actual) {
            panic!("{name}/{file}: {difference}");
        }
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
    let sample = Sample::copy_of("endless_loop");
    let audit = sample.audit_within("countdown.py", FIVE_MINUTES).await;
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
    // The first run, one for each mutant, one to see whether the tests pass in this order,
    // one for the final check, and one forked with nothing active to check the waiting
    // process that the sessions of the mutants are forked from.
    let starts = fs::read_to_string(audit.sandbox().root().with_file_name("starts")).unwrap();
    assert_eq!(starts.len(), 4 + audit.mutants.len());
    assert_eq!(audit.results().warm_sessions, audit.mutants.len());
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
    // The first session cannot kill anything, as if the process were stuck.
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
         if os.path.getsize(starts) == 1:\n    \
         import chaos_plugin\n    chaos_plugin._signal = lambda *_: None\n",
    );
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    let starts = fs::read_to_string(audit.sandbox().root().with_file_name("starts")).unwrap();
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
         def slowly(*job):\n    left = end_group(*job)\n    time.sleep(1.8)\n    \
         return left\n\nchaos_plugin._end_group = slowly\n",
    );
    let audit = sample.audit_within("price.py", FIVE_MINUTES).await;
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
    let pids = fs::read_to_string(audit.sandbox().root().with_file_name("pids")).unwrap();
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
    // Without the cache every value is the same, so no test can notice it is gone.
    assert!(matches!(
        audit.of("lru_cache", "lambda f: f"),
        Outcome::Survived { .. }
    ));
    let words = audit.words();
    let rest: Vec<_> = words
        .iter()
        .filter(|(m, _)| !m.contains("lru_cache"))
        .collect();
    assert!(rest.iter().all(|(_, w)| *w == "killed"), "{words:#?}");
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

/// A test that stops its own process with `signal` when the mutant is active, as long as
/// fewer than `times` marks are in `marks`. That is what the machine does with a process that
/// takes too much memory.
fn stopped_by_the_machine(signal: &str, marks: &Path, times: usize) -> Sample {
    let mut sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        &format!(
            "import os, signal\nfrom price import total\n\n\
             def test_total():\n    if total(1, 2) != 3:\n        \
             if len(os.listdir({marks:?})) < {times}:\n            \
             open(os.path.join({marks:?}, str(os.getpid())), 'w').close()\n            \
             os.kill(os.getpid(), signal.{signal})\n"
        ),
    );
    sample.off = vec![Mutator::Return];
    sample
}

#[tokio::test]
async fn signal_from_outside_during_a_mutant_is_not_a_kill() {
    let marks = tempfile::tempdir().unwrap();
    let sample = stopped_by_the_machine("SIGTERM", marks.path(), 1);
    let audit = sample.audit("price.py").await;
    assert_eq!(audit.words().len(), 1);
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
}

#[tokio::test]
async fn mutant_that_stops_its_own_process_every_time_is_a_kill() {
    for signal in ["SIGTERM", "SIGKILL", "SIGSEGV"] {
        let marks = tempfile::tempdir().unwrap();
        let sample = stopped_by_the_machine(signal, marks.path(), usize::MAX);
        let audit = sample.audit("price.py").await;
        assert!(audit.all_are("killed"), "{signal}: {:#?}", audit.words());
    }
}

/// What a machine that is short of memory does, at moments that a test chooses. In the project
/// as `machine.py`: `stops(name, numbers)` sends a signal to this process, or to another one,
/// in the calls with one of these numbers, counted from 1 over the whole audit for each name. Another
/// process than this one can need a moment to take it along, so this one waits a little.
struct TheMachine(TempDir);

impl TheMachine {
    fn of(sample: &Sample) -> TheMachine {
        let marks = tempfile::tempdir().unwrap();
        sample.write(
            "machine.py",
            &format!(
                "import itertools, os\n\n\
                 def stops(name, numbers, signal=15, pid=None, wait=5):\n    \
                 for number in itertools.count(1):\n        try:\n            \
                 open(os.path.join({:?}, f'{{name}}-{{number}}'), 'x').close()\n            break\n        \
                 except FileExistsError:\n            pass\n    \
                 if number in numbers:\n        os.kill(pid or os.getpid(), signal)\n        \
                 __import__('time').sleep(wait)\n",
                marks.path()
            ),
        );
        TheMachine(marks)
    }

    /// How often the name that was called most was called, of those that begin with `begin`.
    fn most_calls(&self, begin: &str) -> usize {
        let mut calls = std::collections::HashMap::new();
        for entry in fs::read_dir(self.0.path()).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            let (name, _) = file.rsplit_once('-').unwrap();
            if name.starts_with(begin) {
                *calls.entry(name.to_string()).or_insert(0) += 1;
            }
        }
        calls.into_values().max().unwrap_or(0)
    }

    /// How often `name` was called.
    fn calls(&self, name: &str) -> usize {
        let entries = fs::read_dir(self.0.path()).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name());
        names
            .filter(|file| file.to_string_lossy().starts_with(&format!("{name}-")))
            .count()
    }
}

/// `LIMIT` works while the file loads, and the only test does not notice it.
fn loading_sample(conftest: &str) -> (Sample, TheMachine) {
    let sample = Sample::with(
        "LIMIT = 2 + 3\n",
        "import price\n\ndef test_limit():\n    assert price.LIMIT\n",
    );
    let machine = TheMachine::of(&sample);
    sample.write("conftest.py", conftest);
    (sample, machine)
}

async fn audit_warm(sample: &Sample, warm: WarmStart) -> Audit {
    let run = Run {
        warm,
        ..Run::default()
    };
    sample.audit_as("price.py", run).await
}

#[tokio::test]
async fn signal_from_outside_while_a_session_starts_is_not_a_kill() {
    for warm in [WarmStart::Never, WarmStart::Always] {
        for signal in [15, 9] {
            let (sample, machine) = loading_sample(&format!(
                "import machine, price\nif price.LIMIT != 5:\n    machine.stops('start', [1], {signal})\n"
            ));
            let audit = audit_warm(&sample, warm).await;
            assert!(audit.all_are("survived"), "{signal}: {:#?}", audit.words());
            assert_eq!(machine.calls("start"), audit.mutants.len() + 1);
        }
    }
}

#[tokio::test]
async fn mutant_that_stops_every_start_of_its_session_is_a_kill() {
    for warm in [WarmStart::Never, WarmStart::Always] {
        let (sample, _machine) = loading_sample(
            "import machine, price\nif price.LIMIT != 5:\n    machine.stops('start', range(99))\n",
        );
        let audit = audit_warm(&sample, warm).await;
        assert!(audit.all_are("killed"), "{:#?}", audit.words());
    }
}

#[tokio::test]
async fn session_that_two_signals_stopped_is_not_measured() {
    let (sample, _machine) = loading_sample(
        "import machine, price\nif price.LIMIT != 5:\n    \
         machine.stops('start', [1], 15)\n    machine.stops('second', [1], 9)\n",
    );
    let audit = audit_warm(&sample, WarmStart::Never).await;
    let reasons: Vec<&str> = (audit.results().outcomes.values())
        .filter_map(|outcome| match outcome {
            Outcome::NotMeasured { reason } => Some(*reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons.len(), 1, "{:#?}", audit.words());
    assert!(reasons[0].contains("signal 9 (SIGKILL)"), "{reasons:?}");
    assert!(!audit.words().values().any(|word| word == "killed"));
}

/// The waiting process takes the session it forks along when it is stopped.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn signal_to_the_waiting_process_is_not_a_kill() {
    let (sample, machine) = loading_sample(
        "import machine, os, price\nparent = open(f'/proc/{os.getppid()}/cmdline').read()\n\
         if price.LIMIT != 5 and 'chaos_warm' in parent:\n    \
         machine.stops('warm', [1], 9, os.getppid(), 0)\n",
    );
    let audit = audit_warm(&sample, WarmStart::Always).await;
    assert_eq!(machine.calls("warm"), 1);
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
}

#[tokio::test]
async fn signal_during_the_check_of_the_waiting_process_does_not_switch_it_off() {
    let (sample, machine) = loading_sample("");
    // The first run is the first, the check the second.
    sample.write(
        "tests/test_price.py",
        "import machine, price\n\ndef test_limit():\n    assert price.LIMIT\n    \
         if price.LIMIT == 5:\n        machine.stops('plain', [2])\n",
    );
    let audit = audit_warm(&sample, WarmStart::Always).await;
    assert!(machine.calls("plain") > 2);
    let results = audit.results();
    assert_eq!(results.warm_off, None);
    assert!(results.warm_sessions > 0);
}

#[tokio::test]
async fn signal_while_the_first_session_starts_does_not_end_the_audit() {
    let (sample, _machine) = loading_sample("import machine\nmachine.stops('start', [1])\n");
    let audit = audit_warm(&sample, WarmStart::Never).await;
    assert!(audit.all_are("survived"), "{:#?}", audit.words());

    let (sample, _machine) = loading_sample("import machine\nmachine.stops('start', [1, 2])\n");
    let audit = audit_warm(&sample, WarmStart::Never).await;
    let failure = audit.failure();
    assert!(
        matches!(
            failure,
            Failure::Stopped {
                signal: Signal::Number(15),
                test: None
            }
        ),
        "{failure:?}"
    );
    let text = failure.to_string();
    for part in [
        "signal 15 (SIGTERM) while it loaded or ran",
        "short of memory",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

/// A test that notices the one change in `total`, after `extra`, which can use `machine` and
/// `normal`: whether nothing is active.
fn noticed_after(extra: &str) -> (Sample, TheMachine) {
    let mut sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        &format!(
            "import machine, os\nfrom price import total\n\ndef test_total():\n    \
             normal = total(1, 2) == 3\n    {extra}\n    assert normal\n"
        ),
    );
    sample.off = vec![Mutator::Return];
    let machine = TheMachine::of(&sample);
    (sample, machine)
}

/// The waiting process is held by SIGSTOP at the moment the session it forked is killed, so it
/// tells late how that ended, or never.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn waiting_process_that_tells_late_makes_no_kill() {
    let goes_on = "subprocess.Popen(['sh', '-c', f'sleep 0.8; kill -CONT {os.getppid()}'], \
                   start_new_session=True)";
    for after in [goes_on, "pass"] {
        let (sample, machine) = loading_sample(&format!(
            "import machine, os, price, subprocess\n\
             parent = open(f'/proc/{{os.getppid()}}/cmdline').read()\n\
             if price.LIMIT != 5:\n    \
             if 'chaos_warm' in parent:\n        \
             machine.stops('hold', [1], 19, os.getppid(), 0)\n        {after}\n    \
             machine.stops('start', [1], 9)\n"
        ));
        let audit = audit_warm(&sample, WarmStart::Always).await;
        assert!(machine.calls("hold") > 0, "no session was forked");
        assert!(audit.all_are("survived"), "{after}: {:#?}", audit.words());
        assert_eq!(machine.calls("start"), audit.mutants.len() + 1);
        assert!(audit.took < Duration::from_secs(60), "{:?}", audit.took);
    }
}

/// The same for pytest itself while it runs a job of a mutant.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn job_whose_pytest_ends_without_a_word_runs_again() {
    let (sample, machine) = loading_sample("");
    sample.write(
        "tests/test_price.py",
        "import machine, os, price\n\ndef test_limit():\n    \
         pytest = os.getppid()\n    \
         stat = open(f'/proc/{pytest}/stat').read()\n    \
         warm = int(stat.rsplit(')', 1)[1].split()[1])\n    \
         if price.LIMIT != 5 and 'chaos_warm' in open(f'/proc/{warm}/cmdline').read():\n        \
         machine.stops('hold', [1], 19, warm, 0)\n        \
         machine.stops('job', [1], 9, pytest, 30)\n    \
         assert price.LIMIT\n",
    );
    let audit = audit_warm(&sample, WarmStart::Always).await;
    assert!(machine.calls("job") > 0, "no session was forked");
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
    assert!(audit.took < Duration::from_secs(60), "{:?}", audit.took);
}

/// Never the same signal twice in a row, so nothing is ever measured. A worker that is not the
/// first gives the mutant to the first, and that one does not start to count again.
#[tokio::test]
async fn mutant_is_run_again_three_times_at_most_in_all_workers_together() {
    let (mut sample, machine) = noticed_after(
        "if not normal:\n        \
         name = f'run-{total(1, 2)}-{total(7, 2)}'\n        \
         machine.stops(name + 'a', range(1, 99, 2), 15)\n        \
         machine.stops(name + 'b', range(99), 9)",
    );
    sample.every_change = true;
    let audit = sample.audit_by("price.py", 2).await;
    assert_eq!(audit.results().workers, 2);
    let words = audit.words();
    // Those that give 3 as well are not stopped.
    let stopped = words.values().filter(|word| *word != "survived");
    assert!(stopped.clone().count() > 3, "{words:#?}");
    assert!(
        stopped.into_iter().all(|word| word == "not measured"),
        "{words:#?}"
    );
    // The first run and three more, and the one in the first worker.
    let most = machine.most_calls("run-");
    assert!((4..=5).contains(&most), "{most}");
}

#[tokio::test]
async fn signal_during_the_final_check_does_not_take_a_kill_away() {
    // The first run is the first, the check the second.
    let (sample, machine) = noticed_after("if normal: machine.stops('plain', [2])");
    let audit = sample.audit("price.py").await;
    assert_eq!(machine.calls("plain"), 3);
    assert!(audit.all_are("killed"), "{:#?}", audit.words());

    let (sample, _machine) = loading_sample(
        "import machine, price\nassert price.LIMIT == 5\nmachine.stops('plain', [2])\n",
    );
    let audit = audit_warm(&sample, WarmStart::Never).await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
}

#[tokio::test]
async fn signal_to_pytest_during_a_job_is_not_the_end_of_it() {
    // Without a mutant, and with one.
    for (when, numbers) in [("normal", "[1]"), ("not normal", "[1]")] {
        let (sample, machine) = noticed_after(&format!(
            "if {when}: machine.stops('job', {numbers}, 9, os.getppid())"
        ));
        let audit = sample.audit("price.py").await;
        assert!(machine.calls("job") > 1);
        assert!(audit.all_are("killed"), "{when}: {:#?}", audit.words());
        assert!(audit.results().unreliable_tests.is_empty());
    }
}

#[tokio::test]
async fn signal_while_the_tests_run_side_by_side_does_not_make_them_clash() {
    let (mut sample, _machine) = noticed_after("if normal: machine.stops('plain', [2])");
    sample.every_change = true;
    let audit = sample.audit_by("price.py", 2).await;
    let results = audit.results();
    assert_eq!((results.workers, results.one_worker_reason), (2, None));
}

#[tokio::test]
async fn signals_while_the_tests_run_side_by_side_are_the_reason_for_one_worker() {
    // Only the lane of the first run gets to a second call: its run there, and that run again.
    let (mut sample, _machine) = noticed_after(
        "if normal:\n        lane = os.getcwd().replace('/', '-')\n        \
         machine.stops('first' + lane, [2], 15)\n        \
         machine.stops('then' + lane, [2], 9)",
    );
    sample.every_change = true;
    let audit = sample.audit_by("price.py", 2).await;
    let results = audit.results();
    assert_eq!(results.workers, 1);
    let reason = results.one_worker_reason.unwrap();
    assert!(reason.contains("signal 9 (SIGKILL)"), "{reason}");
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
        failing_names(audit.failure()),
        names(&["test_wrong", "test_also_wrong"])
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
        failing_names(audit.failure()),
        names(&["test_dies", "test_kills"])
    );
}

#[tokio::test]
async fn test_that_the_machine_stops_in_the_first_run_is_not_blamed_on_chaos() {
    // It is stopped twice, alone and together with the others, and then it is left alone,
    // also on the file as it was.
    let marks = tempfile::tempdir().unwrap();
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        &format!(
            "import os, signal\nfrom price import total\n\n\
             def test_total():\n    assert total(1, 2) == 3\n\n\
             def test_stopped():\n    \
             if len(os.listdir({0:?})) < 2:\n        \
             open(os.path.join({0:?}, str(os.getpid())), 'w').close()\n        \
             os.kill(os.getpid(), signal.SIGTERM)\n",
            marks.path()
        ),
    );
    let audit = sample.audit("price.py").await;
    let failure = audit.failure();
    assert_eq!(
        failure,
        &Failure::Stopped {
            signal: Signal::Number(libc::SIGTERM),
            test: Some("tests/test_price.py::test_stopped".to_string())
        }
    );
    let text = failure.to_string();
    for part in ["stopped by signal 15 (SIGTERM)", "short of memory", "again"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("_chaos_sys"), "{text}");
}

#[tokio::test]
async fn machine_that_stops_the_run_of_all_tests_together_is_not_blamed_on_chaos() {
    // `test_dep` needs what `test_setup` leaves behind, so alone it fails. `test_stopped` is
    // only stopped when it runs after that, so only together with the others, and twice.
    let marks = tempfile::tempdir().unwrap();
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        &format!(
            "import os, signal\nfrom price import total\n\nSTATE = []\n\n\
             def test_setup():\n    assert total(1, 2) == 3\n    STATE.append(1)\n\n\
             def test_stopped():\n    \
             if STATE and len(os.listdir({0:?})) < 2:\n        \
             open(os.path.join({0:?}, str(os.getpid())), 'w').close()\n        \
             os.kill(os.getpid(), signal.SIGTERM)\n\n\
             def test_dep():\n    assert STATE\n",
            marks.path()
        ),
    );
    let audit = sample.audit("price.py").await;
    let failure = audit.failure();
    assert_eq!(
        failure,
        &Failure::Stopped {
            signal: Signal::Number(libc::SIGTERM),
            test: Some("tests/test_price.py::test_stopped".to_string())
        }
    );
}

#[tokio::test]
async fn machine_that_stops_the_run_on_the_original_file_is_run_again() {
    // It fails on the prepared file, and passes on the original, which is stopped twice in a
    // row before that. Those are not failures of the tests.
    let marks = tempfile::tempdir().unwrap();
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        &format!(
            "import os, signal, price\n\n\
             def test_names():\n    \
             names = [n for n in vars(price) if not n.startswith('__')]\n    \
             if names == ['total'] and len(os.listdir({0:?})) < 2:\n        \
             open(os.path.join({0:?}, str(os.getpid())), 'w').close()\n        \
             os.kill(os.getpid(), signal.SIGTERM)\n    \
             assert names == ['total']\n",
            marks.path()
        ),
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(
        audit.failure(),
        &Failure::BrokenByChaos {
            names: names(&["test_names"])
        }
    );
}

#[tokio::test]
async fn test_that_hangs_in_the_first_run_is_named() {
    test_that_hangs_in_the_first_run_is_named_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn test_that_hangs_in_the_first_run_is_named_in_time() {
    let took = test_that_hangs_in_the_first_run_is_named_case().await;
    assert!(took < Duration::from_secs(16), "{took:?}");
}

/// How long it took, for the timing check.
async fn test_that_hangs_in_the_first_run_is_named_case() -> Duration {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import threading\nfrom price import total\n\n\
         def test_total():\n    assert total(1, 2) == 3\n\n\
         def test_hangs():\n    threading.Event().wait()\n\ndef test_after():\n    pass\n",
    );
    let audit = sample.audit_within("price.py", 16).await;
    assert_eq!(
        audit.failure(),
        &Failure::TooSlow {
            running: names(&["test_hangs"]).pop(),
            finished: 1,
            total: 3,
        }
    );
    audit.took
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
    tests_that_never_finish_loading_are_an_error_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn tests_that_never_finish_loading_are_an_error_in_time() {
    let took = tests_that_never_finish_loading_are_an_error_case().await;
    assert!(took < Duration::from_secs(4), "{took:?}");
}

/// How long it took, for the timing check.
async fn tests_that_never_finish_loading_are_an_error_case() -> Duration {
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
    audit.took
}

#[tokio::test]
async fn untested_file_reports_not_reached() {
    let audit = Sample::copy_of("untested").audit("price.py").await;
    assert!(audit.results().no_test_loads_file);
    assert!(audit.all_are("not reached"), "{:#?}", audit.words());
}

#[tokio::test]
async fn a_project_with_an_empty_test_file_reports_not_reached() {
    let sample = Sample::with("A = 1 + 1\n", "");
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
    left_out_rings_give_not_measured_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn left_out_rings_give_not_measured_in_time() {
    let took = left_out_rings_give_not_measured_case().await;
    assert!(took < Duration::from_secs(6), "{took:?}");
}

/// How long it took, for the timing check.
async fn left_out_rings_give_not_measured_case() -> Duration {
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
    audit.took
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
        failing_names(audit.failure()),
        vec!["tests/test_service.py::test_run".to_string()]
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
    let audit = audit_rest(&sample, PLENTY).await;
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
    let audit = audit_rest(&sample, PLENTY).await;
    // Files before and after the one that helps are broken. It stops once nothing is left to
    // reach, so the last one has not been tried either.
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().other_files_not_tried, 5);
    fs::remove_file(sample.repo.join("tests/test_hidden.py")).unwrap();
    let audit = audit_rest(&sample, PLENTY).await;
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
    let audit = audit_rest(&sample, PLENTY).await;
    assert_eq!(word(audit.of("a / 2", "a * 2")), "not measured");
    assert_eq!(audit.results().other_files_not_tried, 1);
}

#[tokio::test]
async fn other_test_file_that_runs_out_of_time_claims_no_unreached() {
    let sample = Sample::with(TWO, TOTAL);
    // It would reach `half` later, if it had the time.
    sample.write(
        "tests/test_a.py",
        "import threading\n\ndef test_a():\n    threading.Event().wait()\n",
    );
    let audit = audit_rest(&sample, 6).await;
    assert_eq!(word(audit.of("a / 2", "a * 2")), "not measured");
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
    let results = audit.results();
    assert!(results.partial);
    assert!(!results.no_test_loads_file);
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

#[tokio::test]
async fn other_test_file_that_a_signal_stopped_is_run_again() {
    // In the run of the file, in that of the test alone, and while the file loads.
    for (place, number) in [("    ", 1), ("    ", 2), ("", 1)] {
        let sample = Sample::with(TWO, TOTAL);
        let _machine = TheMachine::of(&sample);
        let stops = format!("{place}__import__('machine').stops('rest', [{number}])\n");
        sample.write(
            "tests/test_hidden.py",
            &HIDDEN.replacen(":\n", &format!(":\n{stops}"), 1),
        );
        if place.is_empty() {
            sample.write("tests/test_hidden.py", &format!("{stops}{HIDDEN}"));
        }
        let audit = audit_rest(&sample, PLENTY).await;
        assert!(audit.all_are("killed"), "{number}: {:#?}", audit.words());
        assert_eq!(audit.results().other_files_not_tried, 0);
    }
}

#[tokio::test]
async fn other_test_file_that_two_signals_stopped_claims_no_unreached() {
    // As the test runs, and as the file loads.
    for (head, place) in [(HIDDEN.to_string(), "    "), (String::new(), "")] {
        let sample = Sample::with(TWO, TOTAL);
        let _machine = TheMachine::of(&sample);
        let stops = format!(
            "{place}import machine\n{place}machine.stops('first', [1], 15)\n\
             {place}machine.stops('second', [1], 9)\n"
        );
        let text = if place.is_empty() {
            format!("{stops}{HIDDEN}")
        } else {
            head.replacen(":\n", &format!(":\n{stops}"), 1)
        };
        sample.write("tests/test_hidden.py", &text);
        let audit = audit_rest(&sample, PLENTY).await;
        match audit.of("a / 2", "a * 2") {
            Outcome::NotMeasured { reason } => {
                assert!(reason.contains("signal 9 (SIGKILL)"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        let results = audit.results();
        assert_eq!(results.other_files_not_tried, 1);
        assert!(!results.no_test_loads_file && !results.partial);
    }
}

// --- Time -----------------------------------------------------------------------------

#[tokio::test]
async fn deadline_gives_partial_results() {
    deadline_gives_partial_results_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn deadline_gives_partial_results_in_time() {
    let took = deadline_gives_partial_results_case().await;
    assert!(took < Duration::from_millis(5500), "{took:?}");
}

/// How long it took, for the timing check.
async fn deadline_gives_partial_results_case() -> Duration {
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
    audit.took
}

#[tokio::test]
async fn deadline_during_a_job_is_not_a_timeout() {
    let sample = Sample::with(
        "def wait(a):\n    while a > 1:\n        pass\n    return a\n",
        "import time\nfrom price import wait\n\n\
         def test_wait():\n    time.sleep(8)\n    wait(1)\n",
    );
    // A job may take 3 * 8 + 2 = 26 seconds, more than is left after a first run of at least
    // 8, so the endless mutant meets the end of the audit first. The first run has 15
    // seconds, enough to load pytest on a busy machine.
    let audit = sample.audit_within("price.py", 30).await;
    assert_eq!(word(audit.of("a > 1", "a >= 1")), "not run");
    assert!(audit.results().partial);
}

#[tokio::test]
async fn time_is_kept_to_confirm_what_was_killed() {
    time_is_kept_to_confirm_what_was_killed_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn time_is_kept_to_confirm_what_was_killed_in_time() {
    let took = time_is_kept_to_confirm_what_was_killed_case().await;
    assert!(took < Duration::from_secs(7), "{took:?}");
}

/// How long it took, for the timing check.
async fn time_is_kept_to_confirm_what_was_killed_case() -> Duration {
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
    audit.took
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

async fn cancelled_when(name: &str, file: &str, done: usize, workers: usize) {
    let sample = Sample::copy_of(name);
    let stop = CancellationToken::new();
    let cancelled_at = RefCell::new(None);
    let audit = sample
        .audit_on(
            file,
            Run {
                workers: Some(workers),
                ..Run::default()
            },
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
    cancelled_when("slow_tests", "numbers_.py", 2, 1).await;
    cancelled_when("slow_ring", "core.py", 0, 1).await;
}

#[tokio::test]
async fn two_audits_give_the_same_results() {
    let sample = Sample::copy_of("ledger");
    let first = sample.audit("ledger.py").await.without_sandbox();
    let second = sample.audit("ledger.py").await;
    assert_eq!(first.results(), second.results());
}

// --- Several workers ------------------------------------------------------------------

/// Everything but how many workers there were.
/// The results without what may differ between worker counts: the count itself, which of
/// the tests that fail with a mutant is the one named (R50), and how many sessions were
/// forked, which depends on how many mutants that load come to each lane.
fn without_workers(audit: &Audit) -> Results {
    let mut results = Results {
        workers: 0,
        fewer_workers_reason: None,
        warm_sessions: 0,
        warm_lanes: 0,
        ..audit.results().clone()
    };
    // Only with several is a kill tested again, and then it can need the tests before it.
    results.disturbed.in_order = 0;
    results.disturbed.one_worker_after &= results.disturbed.changes > 0;
    for outcome in results.outcomes.values_mut() {
        if let Outcome::Killed { test } = outcome {
            test.clear();
        }
    }
    results
}

#[tokio::test]
async fn results_are_equal_with_one_and_four_workers() {
    for (name, file) in COMPARED {
        let mut sample = Sample::copy_of(name);
        // Each is tested twice, and one project takes seconds for every mutant.
        sample.every_change = false;
        let one = sample.audit_by(file, 1).await.without_sandbox();
        let four = sample.audit_by(file, 4).await.without_sandbox();
        assert_eq!(one.results().workers, 1);
        assert!(four.results().workers > 1, "{name}: {:?}", four.result);
        assert_eq!(without_workers(&one), without_workers(&four), "{name}");
    }
}

#[tokio::test]
async fn fixed_file_names_do_not_cause_kills() {
    let sample = Sample::with(
        "def total(a, b):\n    if a > 100:\n        return a\n    return a + b\n\n\
         def half(a):\n    return a / 2\n",
        "import time\nfrom price import total, half\n\n\
         def test_total():\n    open('out.txt', 'w').write(str(total(1, 2)))\n    \
         time.sleep(0.1)\n    assert open('out.txt').read() == '3'\n\n\
         def test_half():\n    open('out.txt', 'w').write(str(half(4)))\n    \
         time.sleep(0.1)\n    assert open('out.txt').read() == '2.0'\n",
    );
    let one = sample.audit_by("price.py", 1).await.without_sandbox();
    let four = sample.audit_by("price.py", 4).await.without_sandbox();
    assert_eq!(four.results().workers, 4);
    assert!(four.words().values().any(|word| word == "survived"));
    assert_eq!(without_workers(&one), without_workers(&four));
}

#[tokio::test]
async fn tests_that_clash_get_one_worker() {
    // A folder outside the project is the same one for every worker.
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n\ndef half(a):\n    return a / 2\n",
        "import os, time\nfrom price import total, half\n\n\
         def test_total():\n    \
         os.mkdir(os.environ['PLACE'])\n    time.sleep(0.2)\n    \
         os.rmdir(os.environ['PLACE'])\n    \
         assert total(1, 2) == 3\n    assert half(4) == 2\n",
    );
    let place = sample.tmp.path().join("taken");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['PLACE'] = {place:?}\n"),
    );
    let audit = sample.audit_by("price.py", 4).await;
    let results = audit.results();
    assert_eq!(results.workers, 1);
    assert!(results.one_worker_reason.unwrap().contains("side by side"));
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
}

#[tokio::test]
async fn tests_that_disturb_each_other_in_one_process_do_not_count_as_a_clash() {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n\ndef half(a):\n    return a / 2\n",
        "from price import total, half\n\nseen = []\n\n\
         def test_total():\n    assert seen == []\n    seen.append(1)\n    assert total(1, 2) == 3\n\n\
         def test_half():\n    assert seen == []\n    seen.append(1)\n    assert half(4) == 2\n",
    );
    let audit = sample.audit_by("price.py", 2).await;
    assert_eq!(audit.results().workers, 2);
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
}

/// Nine functions and a test that calls them all. When one of them is wrong it needs a folder that
/// only one test can have, and keeps it until another one wanted it too, or for half a second. So
/// beside another worker it always fails, and alone it passes. It asserts nothing about them, but
/// for what is in `asserts`.
fn disturbs_itself(asserts: &str) -> Sample {
    let functions: Vec<String> = (0..9)
        .map(|n| format!("def f{n}(a, b):\n    return a + b\n"))
        .collect();
    let sample = Sample::with(
        &functions.join("\n\n"),
        &format!(
            "import os, time\nimport price\n\nPLACE = os.environ['PLACE']\n\n\
             def test_shares():\n    \
             seen = [getattr(price, f'f{{n}}')(3, 2) for n in range(9)]\n    \
             if seen != [5] * 9:\n        \
             try:\n            os.mkdir(PLACE)\n        \
             except FileExistsError:\n            \
             open(PLACE + '.wanted', 'w').close()\n            raise\n        \
             for _ in range(50):\n            \
             if os.path.exists(PLACE + '.wanted'):\n                break\n            \
             time.sleep(0.01)\n        \
             time.sleep(0.1)\n        os.rmdir(PLACE)\n{asserts}"
        ),
    );
    let place = sample.tmp.path().join("taken");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['PLACE'] = {place:?}\n"),
    );
    sample
}

#[tokio::test]
async fn a_test_that_disturbs_itself_kills_nothing() {
    let audit = disturbs_itself("").audit_by("price.py", 4).await;
    let results = audit.results();
    assert_eq!((results.workers, results.one_worker_reason), (4, None));
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
    assert!(results.unreliable_tests.is_empty() && !results.partial);
    // Each says so once, and then one worker does the rest.
    let disturbed = &results.disturbed;
    assert_eq!(
        disturbed.tests,
        BTreeSet::from(["tests/test_price.py::test_shares".to_string()])
    );
    assert!(
        disturbed.changes >= 3 && disturbed.one_worker_after,
        "{disturbed:?}"
    );
}

/// From the first change on, the fixture of the test needs a folder that only one test can have. So
/// beside others it fails before the test has come to the change.
#[tokio::test]
async fn a_test_that_disturbs_itself_before_the_change_is_measured_alone() {
    let functions: Vec<String> = (0..9)
        .map(|n| format!("def f{n}(a, b):\n    return a + b\n"))
        .collect();
    let sample = Sample::with(
        &functions.join("\n\n"),
        "import os, time\nimport price\nimport pytest\n\n\
         PLACE = os.environ['PLACE']\n\n\n\
         @pytest.fixture\ndef folder():\n    \
         shared = os.path.exists(PLACE + '.on')\n    \
         if shared:\n        \
         try:\n            os.mkdir(PLACE)\n        \
         except FileExistsError:\n            \
         open(PLACE + '.wanted', 'w').close()\n            raise\n    \
         yield\n    \
         if shared:\n        \
         for _ in range(50):\n            \
         if os.path.exists(PLACE + '.wanted'):\n                break\n            \
         time.sleep(0.01)\n        \
         time.sleep(0.1)\n        os.rmdir(PLACE)\n\n\n\
         def test_shares(folder):\n    \
         seen = [getattr(price, f'f{n}')(3, 2) for n in range(9)]\n    \
         if seen != [5] * 9:\n        open(PLACE + '.on', 'w').close()\n    \
         assert seen[4:] == [5] * 5\n",
    );
    let place = sample.tmp.path().join("taken");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['PLACE'] = {place:?}\n"),
    );
    let audit = sample.audit_by("price.py", 4).await;
    let results = audit.results();
    assert_eq!(results.workers, 4, "{:?}", results.one_worker_reason);
    for mutant in &audit.mutants {
        let expected = if mutant.line <= 16 {
            "survived"
        } else {
            "killed"
        };
        let outcome = &results.outcomes[&mutant.id];
        assert_eq!(word(outcome), expected, "{mutant:?}: {:#?}", audit.words());
    }
    let disturbed = &results.disturbed;
    assert_eq!(
        disturbed.tests,
        BTreeSet::from(["tests/test_price.py::test_shares".to_string()])
    );
    assert!(
        disturbed.changes >= 3 && disturbed.one_worker_after,
        "{disturbed:?}"
    );
}

/// The second test fails only when the first one ran before it in the same process.
#[tokio::test]
async fn kills_that_need_the_tests_before_them_stay_and_leave_one_worker() {
    let functions: Vec<String> = (0..9)
        .map(|n| format!("def f{n}(a, b):\n    return a + b\n"))
        .collect();
    let sample = Sample::with(
        &functions.join("\n\n"),
        "import time\nimport price\n\nseen = []\n\n\
         def sums():\n    \
         return [getattr(price, f'f{n}')(3, 2) for n in range(9)]\n\n\
         def test_first():\n    seen.append(sums())\n\n\
         def test_second():\n    sums()\n    time.sleep(0.1)\n    \
         assert seen in ([], [[5] * 9])\n",
    );
    let one = sample.audit_by("price.py", 1).await;
    let four = sample.audit_by("price.py", 4).await;
    assert!(one.all_are("killed"), "{:#?}", one.words());
    assert!(four.all_are("killed"), "{:#?}", four.words());
    assert_eq!(four.results().workers, 4);
    let disturbed = &four.results().disturbed;
    assert_eq!(disturbed.changes, 0);
    assert!(
        disturbed.in_order >= 3 && disturbed.one_worker_after,
        "{disturbed:?}"
    );
}

/// The three are found at the end of the mutants that share a session. Those that work while the
/// file loads come after that.
#[tokio::test]
async fn one_worker_for_only_the_mutants_that_load_is_told_too() {
    let sample = Sample::with(
        "RATE = 2 + 3\n\n\ndef f0(a, b):\n    return a + b\n\n\n\
         def f1(a, b):\n    return a + b\n\n\ndef f2(a, b):\n    return a + b\n",
        "import os, time\nimport price\n\nPLACE = os.environ['PLACE']\n\n\
         def test_shares():\n    \
         if [price.f0(3, 2), price.f1(3, 2), price.f2(3, 2)] != [5] * 3:\n        \
         try:\n            os.mkdir(PLACE)\n        \
         except FileExistsError:\n            \
         open(PLACE + '.wanted', 'w').close()\n            raise\n        \
         for _ in range(50):\n            \
         if os.path.exists(PLACE + '.wanted'):\n                break\n            \
         time.sleep(0.01)\n        \
         time.sleep(0.1)\n        os.rmdir(PLACE)\n",
    );
    let place = sample.tmp.path().join("taken");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['PLACE'] = {place:?}\n"),
    );
    let audit = sample.audit_by("price.py", 4).await;
    let results = audit.results();
    assert_eq!(results.workers, 4);
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
    let disturbed = &results.disturbed;
    assert!(
        disturbed.changes >= 3 && disturbed.one_worker_after,
        "{disturbed:?}"
    );
}

#[tokio::test]
async fn as_many_workers_as_asked_are_used_only_when_they_save_time() {
    let weighed = || Run {
        workers: Some(4),
        weighs: true,
        ..Run::default()
    };
    // One quick test per change, which would run twice.
    let quick = three_functions("        assert False");
    let audit = quick.audit_as("price.py", weighed()).await;
    let results = audit.results();
    assert_eq!((results.workers, results.one_worker_reason), (1, None));
    assert_eq!(
        results.fewer_workers_reason,
        Some("more were not expected to save time")
    );
    assert!(audit.all_are("killed"), "{:#?}", audit.words());

    // Every change survives eight tests that take their time.
    let tests: String = (0..8)
        .map(|n| {
            format!(
                "def test_{n}():\n    total(1, 2), half(4), twice(3)\n    time.sleep(0.4)\n\n\n"
            )
        })
        .collect();
    let slow = three_functions("        pass");
    slow.write(
        "tests/test_price.py",
        &format!("import time\nfrom price import total, half, twice\n\n\n{tests}"),
    );
    let audit = slow.audit_as("price.py", weighed()).await;
    assert_eq!(audit.results().workers, 4, "{:?}", audit.results());
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
}

/// With one slow test for each change nothing is won when they are caught, since that test runs once
/// more alone. That they survive shows only after the first ones.
#[tokio::test]
async fn more_workers_are_used_after_all_when_changes_survive() {
    let functions = (0..30).map(|n| format!("def f{n}(a, b):\n    return a + b\n"));
    let functions: Vec<String> = functions.collect();
    let audited = async |check: &str| {
        let tests = format!(
            "import time\nimport price\n\n\ndef test_all():\n    \
             seen = [getattr(price, f'f{{n}}')(3, 2) for n in range(30)]\n    \
             time.sleep(0.5)\n    {check}\n"
        );
        let run = Run {
            workers: Some(4),
            weighs: true,
            ..Run::default()
        };
        Sample::with(&functions.join("\n\n"), &tests)
            .audit_as("price.py", run)
            .await
    };
    let audit = audited("assert seen").await;
    let results = audit.results();
    assert_eq!(results.workers, 4, "{results:?}");
    assert!(audit.all_are("survived"), "{:#?}", audit.words());

    let audit = audited("assert seen == [5] * 30").await;
    let results = audit.results();
    assert_eq!(results.workers, 1, "{results:?}");
    assert_eq!(
        results.fewer_workers_reason,
        Some("more were not expected to save time")
    );
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
}

/// What is caught beside others has no outcome yet, and tests that never end alone take the time
/// that the others need.
#[tokio::test]
async fn what_there_is_no_time_for_alone_is_not_caught() {
    let functions: Vec<String> = (0..15)
        .map(|n| format!("def f{n}(a, b):\n    return a + b\n"))
        .collect();
    let sample = Sample::with(
        &functions.join("\n\n"),
        "import os, time\nimport price\n\n\
         def test_all():\n    \
         seen = [getattr(price, f'f{n}')(3, 2) for n in range(15)]\n    \
         if seen != [5] * 15:\n        \
         try:\n            os.mkdir(os.environ['SEEN'] + repr(seen))\n        \
         except FileExistsError:\n            time.sleep(60)\n        \
         assert False\n",
    );
    let seen = sample.tmp.path().join("seen");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['SEEN'] = {seen:?}\n"),
    );
    let audit = sample.audit_by_within("price.py", 4, 20).await;
    let results = audit.results();
    assert_eq!(results.workers, 4, "{:?}", results.one_worker_reason);
    assert!(results.partial);
    let count = |is: fn(&Outcome) -> bool| results.outcomes.values().filter(|o| is(o)).count();
    assert_eq!(count(|o| matches!(o, Outcome::Killed { .. })), 0);
    assert!(count(|o| matches!(o, Outcome::NotRun { .. })) > 0);
    assert!(count(|o| matches!(o, Outcome::TimedOut)) > 0);
}

#[tokio::test]
async fn a_true_kill_by_a_test_that_disturbs_itself_stays() {
    let sample = disturbs_itself("    assert seen[4:] == [5] * 5\n");
    let audit = sample.audit_by("price.py", 4).await;
    assert_eq!(audit.results().workers, 4);
    for mutant in &audit.mutants {
        // Each function takes four lines.
        let expected = if mutant.line <= 16 {
            "survived"
        } else {
            "killed"
        };
        let outcome = &audit.results().outcomes[&mutant.id];
        assert_eq!(word(outcome), expected, "{mutant:?}: {:#?}", audit.words());
    }
}

/// Three functions and one test, that does `on_mistake` when one of them is wrong.
fn three_functions(on_mistake: &str) -> Sample {
    Sample::with(
        "def total(a, b):\n    return a + b\n\ndef half(a):\n    return a / 2\n\n\
         def twice(a):\n    return a * 2\n",
        &format!(
            "import os, time\nfrom price import total, half, twice\n\n\
             def test_all():\n    results = (total(1, 2), half(4), twice(3))\n    \
             if results != (3, 2, 6):\n{on_mistake}\n"
        ),
    )
}

#[tokio::test]
async fn failed_worker_start_continues_with_fewer() {
    let sample = three_functions("        assert False");
    let starts = sample.tmp.path().join("starts");
    // Only the first two sessions can load.
    sample.write(
        "conftest.py",
        &format!(
            "import os\nfile = os.open({starts:?}, os.O_RDWR | os.O_CREAT | os.O_APPEND)\n\
             os.write(file, b'x')\nassert os.lseek(file, 0, os.SEEK_CUR) <= 2\n"
        ),
    );
    let audit = sample.audit_by("price.py", 4).await;
    assert_eq!(audit.results().workers, 2);
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(fs::read_to_string(&starts).unwrap(), "xxxx");
}

#[tokio::test]
async fn timeout_under_load_is_checked_alone() {
    // Each mutant hangs the first time and fails at once the second time, as if the machine
    // was too busy before.
    let hangs_once = |folder: &str| {
        let mut sample = three_functions(
            "        try:\n            os.mkdir(os.path.join(os.environ['SEEN'], repr(results)\
             .replace('/', '')))\n            time.sleep(60)\n        \
             except FileExistsError:\n            assert False",
        );
        let seen = sample.tmp.path().join(folder);
        fs::create_dir(&seen).unwrap();
        sample.write(
            "conftest.py",
            &format!("import os\nos.environ['SEEN'] = {seen:?}\n"),
        );
        // Two mutants for each of the three workers. One more would hang after the others
        // are done, and then it has run alone already.
        sample.off = vec![Mutator::Number];
        sample
    };
    let sample = hangs_once("a");
    let alone = sample.audit_by_within("price.py", 1, FIVE_MINUTES).await;
    assert!(alone.all_are("timed out"), "{:#?}", alone.words());
    let sample = hangs_once("b");
    let audit = sample.audit_by_within("price.py", 3, FIVE_MINUTES).await;
    assert_eq!(audit.results().workers, 3);
    assert_eq!(audit.mutants.len(), 6);
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
}

/// Fifteen programs that keep one processor busy, not below the audit, until it is dropped.
#[cfg(target_os = "linux")]
struct Others {
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl Others {
    /// Starts them once the file `asked` names the processor, and then writes `asked`.on.
    fn when_asked(asked: PathBuf) -> Others {
        use std::sync::atomic::Ordering;
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_done = done.clone();
        let work = move || {
            let mut running = Vec::new();
            while !is_done.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
                let cpu = fs::read_to_string(&asked).unwrap_or_default();
                if cpu.is_empty() || !running.is_empty() {
                    continue;
                }
                // They also end with this process.
                let code = format!(
                    "import os\nos.sched_setaffinity(0, {{{cpu}}})\n\
                     while os.getppid() == {}:\n    pass\n",
                    std::process::id()
                );
                for _ in 0..15 {
                    let program = Command::new(common::python()).args(["-c", &code]).spawn();
                    running.push(program.unwrap());
                }
                fs::write(asked.with_extension("on"), "").unwrap();
            }
            for program in &mut running {
                program.kill().unwrap();
                program.wait().unwrap();
            }
        };
        Others {
            done,
            thread: Some(std::thread::spawn(work)),
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Others {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = self.thread.take().unwrap().join();
    }
}

/// Other programs can take the processors for longer than a mutant may take. That is not the
/// mutant hanging, and it would hide a weak spot when the mutant is one that survives.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn time_without_a_processor_is_not_the_mutant_hanging() {
    // With the mutant active the test asks for load and then needs 400 ms of one processor,
    // which takes about 6 seconds next to 15 others, and passes.
    let mut sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import os, time\nfrom price import total\n\n\
         def test_total():\n    if total(1, 2) != 3:\n        \
         cpu = min(os.sched_getaffinity(0))\n        \
         os.sched_setaffinity(0, {cpu})\n        \
         open(os.environ['BUSY'], 'w').write(str(cpu))\n        \
         while not os.path.exists(os.environ['BUSY'] + '.on'):\n            \
         time.sleep(0.01)\n        \
         began = time.process_time()\n        \
         while time.process_time() < began + 0.4:\n            pass\n",
    );
    sample.off = vec![Mutator::Return];
    let busy = sample.tmp.path().join("busy");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['BUSY'] = {busy:?}\n"),
    );
    let others = Others::when_asked(busy);
    let audit = sample.audit("price.py").await;
    drop(others);
    assert_eq!(audit.words().len(), 1);
    assert!(audit.took > Duration::from_secs(3), "{:?}", audit.took);
    assert!(audit.all_are("survived"), "{:#?}", audit.words());
}

/// A mutant that never ends in many processes waits for a processor all the time too, but it
/// is the mutant itself that has them.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn processes_that_wait_for_each_other_are_the_mutant_hanging() {
    // On one processor, so that the other tests and the machine keep the rest.
    let mut sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        "import os\nfrom price import total\n\n\
         def test_total():\n    if total(1, 2) != 3:\n        \
         os.sched_setaffinity(0, {max(os.sched_getaffinity(0))})\n        \
         for _ in range(40):\n            \
         if os.fork() == 0:\n                break\n        \
         while True:\n            pass\n",
    );
    sample.off = vec![Mutator::Return];
    let audit = sample.audit_within("price.py", FIVE_MINUTES).await;
    assert_eq!(audit.words().len(), 1);
    assert!(audit.all_are("timed out"), "{:#?}", audit.words());
    // Its limit is about 2 seconds, the audit had five minutes.
    assert!(audit.took < Duration::from_secs(30), "{:?}", audit.took);
}

/// A mistake that takes this much memory, never more than 300 MB, and then stays a while.
/// It tells `SmallMachine` about it.
fn fills(megabytes: usize, seconds: &str) -> String {
    assert!(megabytes <= 300);
    format!(
        "        blocks = []\n        for _ in range({megabytes} // 10):\n            \
         blocks.append(b'x' * 10_000_000)\n            \
         open(os.path.join(os.environ['TAKEN'], str(os.getpid())), 'w')\
         .write(str(len(blocks) * 10))\n            time.sleep(0.005)\n        \
         time.sleep({seconds})\n        assert False"
    )
}

/// A machine with 250 MB more than must stay free, less what `fills` has taken.
fn small_machine(sample: &Sample) -> impl Fn() -> Machine + Sync + use<> {
    let taken = sample.tmp.path().join("taken");
    fs::create_dir(&taken).unwrap();
    sample.write(
        "conftest.py",
        &format!(
            "import os\nos.environ['TAKEN'] = {taken:?}\nos.environ['RUNS'] = {:?}\n",
            sample.tmp.path().join("runs")
        ),
    );
    move || {
        let files = fs::read_dir(&taken).unwrap().map(|file| file.unwrap());
        let running = files.filter(|file| Path::new("/proc").join(file.file_name()).exists());
        let megabytes = running.map(|file| -> u64 {
            let text = fs::read_to_string(file.path()).unwrap_or_default();
            text.parse().unwrap_or(0)
        });
        Machine {
            cores: 8,
            total: 8 << 30,
            available: (512 + 250_u64).saturating_sub(megabytes.sum()) << 20,
        }
    }
}

#[tokio::test]
async fn job_that_fills_memory_is_stopped() {
    job_that_fills_memory_is_stopped_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn job_that_fills_memory_is_stopped_in_time() {
    for took in job_that_fills_memory_is_stopped_case().await {
        assert!(took < Duration::from_secs(20), "{took:?}");
    }
}

/// How long it took, for the timing check.
async fn job_that_fills_memory_is_stopped_case() -> Vec<Duration> {
    let mut took = Vec::new();
    let sample = three_functions(&fills(290, "30"));
    let small_machine = small_machine(&sample);
    for workers in [1, 2] {
        let run = Run {
            workers: Some(workers),
            machine: &small_machine,
            ..Run::default()
        };
        let audit = sample.audit_as("price.py", run).await.without_sandbox();
        for outcome in audit.results().outcomes.values() {
            let reason = "not enough memory";
            assert_eq!(outcome, &Outcome::NotRun { reason });
        }
        assert!(audit.results().partial);
        assert_eq!(audit.results().workers, workers);
        took.push(audit.took);
    }
    took
}

#[tokio::test]
async fn other_test_file_that_fills_memory_claims_no_unreached() {
    let sample = Sample::with(TWO, TOTAL);
    let small_machine = small_machine(&sample);
    sample.write(
        "tests/test_hidden.py",
        &format!(
            "import os, time\n\ndef test_a():\n    if True:\n{}\n",
            fills(290, "30")
        ),
    );
    let run = Run {
        machine: &small_machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    match audit.of("a / 2", "a * 2") {
        Outcome::NotMeasured { reason } => assert!(reason.contains("memory"), "{reason}"),
        other => panic!("{other:?}"),
    }
    assert!(!audit.results().partial);
}

/// `*` becomes `**` too, which can take all memory or never end. Nothing in the project
/// stops it: both happen inside one operation of Python.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn power_that_takes_too_much_memory_or_time_is_stopped() {
    let mut sample = Sample::with(
        // The last one is 10 to the power 10,000,000,000, while the file loads.
        "def table(a, b):\n    return [0] * (a * b)\n\n\
         def area(a, b):\n    return a * b\n\n\
         LIMIT = 10 * 10 ** 10\n",
        // 33 to the power 5 is a list of 313 MB, and then it waits to be seen.
        "import time\nfrom price import LIMIT, area, table\n\n\
         def test_table():\n    rows = table(33, 5)\n    \
         time.sleep(0 if len(rows) < 10_000_000 else 30)\n    assert len(rows) == 165\n\n\
         def test_area():\n    assert area(9, 100_000_000) == 900_000_000\n\n\
         def test_limit():\n    assert LIMIT == 100_000_000_000\n",
    );
    sample.every_change = true;
    sample.off = vec![Mutator::Number, Mutator::Return, Mutator::Collection];
    let folder = sample.tmp.path().canonicalize().unwrap();
    // 250 MB more than must stay free, less what the processes of the audit really use.
    let machine = move || {
        let used = fs::read_dir("/proc").unwrap().filter_map(|entry| {
            let process = entry.ok()?.path();
            let cwd = fs::read_link(process.join("cwd")).ok()?;
            let sizes = fs::read_to_string(process.join("statm")).ok()?;
            let (resident, shared) = (sizes.split(' ').nth(1)?, sizes.split(' ').nth(2)?);
            let own = resident.parse::<u64>().ok()? - shared.parse::<u64>().ok()?;
            cwd.starts_with(&folder).then_some(own * 4096)
        });
        Machine {
            cores: 8,
            total: 8 << 30,
            available: ((512 + 250_u64) << 20).saturating_sub(used.sum()),
        }
    };
    let run = Run {
        machine: &machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    let reason = "not enough memory";
    assert_eq!(
        audit.of("[0] * (a * b)", "[0] ** (a * b)"),
        &killed("tests/test_price.py::test_table")
    );
    let tables: Vec<&Outcome> = (audit.mutants.iter())
        .filter(|m| m.function == "table" && m.replacement == "a ** b")
        .map(|m| &audit.results().outcomes[&m.id])
        .collect();
    assert_eq!(tables, [&Outcome::NotRun { reason }]);
    let areas: Vec<&Outcome> = (audit.mutants.iter())
        .filter(|m| m.function == "area" && m.replacement == "a ** b")
        .map(|m| &audit.results().outcomes[&m.id])
        .collect();
    assert_eq!(areas, [&Outcome::TimedOut]);
    assert_eq!(
        audit.of("10 * 10 ** 10", "10 ** 10 ** 10"),
        &Outcome::TimedOut
    );
    // The rest of the audit goes on.
    assert!(!audit.words().values().any(|word| word == "survived"));
    assert_eq!(
        audit.of("10 * 10 ** 10", "10 - 10 ** 10"),
        &killed("tests/test_price.py::test_limit")
    );
}

#[tokio::test]
async fn job_that_takes_more_than_its_share_runs_again_alone() {
    let count = "        os.write(os.open(os.environ['RUNS'], \
                 os.O_WRONLY | os.O_CREAT | os.O_APPEND), b'x')\n";
    let sample = three_functions(&format!("{count}{}", fills(150, "0.4")));
    let runs = sample.tmp.path().join("runs");
    let small_machine = small_machine(&sample);
    let run = Run {
        workers: Some(3),
        machine: &small_machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    assert_eq!(audit.results().workers, 3);
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    let runs = fs::read(&runs).unwrap().len();
    assert!(runs > audit.mutants.len(), "{runs}");
}

#[tokio::test]
async fn first_run_that_fills_memory_is_an_error() {
    let sample = Sample::with(
        "def total(a, b):\n    return a + b\n",
        &format!(
            "import os, time\nfrom price import total\n\n\
             def test_total():\n    if total(1, 2):\n{}\n",
            fills(290, "30")
        ),
    );
    let small_machine = small_machine(&sample);
    let run = Run {
        machine: &small_machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    let running = Some("tests/test_price.py::test_total".to_string());
    assert_eq!(audit.failure(), &Failure::NotEnoughMemory { running });
}

#[tokio::test]
async fn project_that_fills_memory_while_loading_is_stopped() {
    project_that_fills_memory_while_loading_is_stopped_case().await;
}

#[tokio::test]
#[ignore = "timing"]
async fn project_that_fills_memory_while_loading_is_stopped_in_time() {
    let took = project_that_fills_memory_while_loading_is_stopped_case().await;
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// How long it took, for the timing check.
async fn project_that_fills_memory_while_loading_is_stopped_case() -> Duration {
    let sample = three_functions("        assert False");
    let small_machine = small_machine(&sample);
    let test = fs::read_to_string(sample.repo.join("tests/test_price.py")).unwrap();
    sample.write(
        "tests/test_price.py",
        &format!("{test}\nif True:\n{}\n", fills(290, "30")),
    );
    let run = Run {
        machine: &small_machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    let running = None;
    assert_eq!(audit.failure(), &Failure::NotEnoughMemory { running });
    audit.took
}

#[tokio::test]
async fn machine_in_danger_stops_a_job_that_is_tested_again() {
    let sample = three_functions(
        "        os.write(os.open(os.environ['RUNS'], os.O_WRONLY | os.O_CREAT | os.O_APPEND), \
         b'x')\n        time.sleep(1.2)\n        assert False",
    );
    let runs = sample.tmp.path().join("runs");
    sample.write(
        "conftest.py",
        &format!("import os\nos.environ['RUNS'] = {runs:?}\n"),
    );
    // Low for the first time that it is asked after three mutants are running.
    let danger = std::sync::atomic::AtomicBool::new(true);
    let machine = || {
        let running = fs::read(&runs).is_ok_and(|runs| runs.len() >= 3);
        let low = running && danger.swap(false, std::sync::atomic::Ordering::Relaxed);
        Machine {
            cores: 8,
            total: 8 << 30,
            available: if low { 400 << 20 } else { 4 << 30 },
        }
    };
    let run = Run {
        workers: Some(3),
        machine: &machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    let runs = fs::read(&runs).unwrap().len();
    // The stopped one ran again, and so did each that was caught while others ran.
    assert_eq!(runs, 2 * audit.mutants.len());
}

#[tokio::test]
async fn cancel_with_four_workers_leaves_nothing_running() {
    // `audit_on` looks for what is left.
    cancelled_when("slow_tests", "numbers_.py", 2, 4).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropped_audit_leaves_nothing() {
    let sample = three_functions("        time.sleep(60)");
    let audit = sample.audit_by("price.py", 3);
    let dropped = tokio::time::timeout(Duration::from_secs(3), audit).await;
    assert!(dropped.is_err());
    assert_eq!(sample.left_running(), [0; 0]);
    assert_eq!(sample.sandboxes(), 0);
}

/// About 30 mutants, for the time that workers save.
#[tokio::test]
#[ignore = "measures time"]
async fn time_with_one_and_four_workers() {
    let mut source = String::new();
    let mut tests = String::from("import time, price\n");
    for n in 0..10 {
        source += &format!("def f{n}(a, b):\n    return a * {n} + b\n\n");
        tests += &format!(
            "\ndef test_{n}():\n    time.sleep(0.3)\n    assert price.f{n}(2, 3) == {}\n",
            2 * n + 3
        );
    }
    let sample = Sample::with(&source, &tests);
    for workers in [1, 4] {
        let audit = sample.audit_by("price.py", workers).await.without_sandbox();
        println!(
            "{} mutants, {} workers: {:?}",
            audit.mutants.len(),
            audit.results().workers,
            audit.took
        );
    }
}

// --- Compared with plain pytest -------------------------------------------------------

/// What the tests below audit.
const COMPARED: [(&str, &str); 9] = [
    ("basic", "shop/cart.py"),
    ("ledger", "ledger.py"),
    ("leftover_folder", "price.py"),
    ("file_cache", "price.py"),
    ("shared_fixture", "price.py"),
    ("dies_halfway", "price.py"),
    ("slow_second_ring", "price.py"),
    ("database", "price.py"),
    ("mixed", "price.py"),
];

/// The source with one mutant written straight into it, without switches.
fn mutated(source: &str, m: &Mutant) -> String {
    let replace = |start: usize, end: usize, text: &str| {
        format!("{}{text}{}", &source[..start], &source[end..])
    };
    let line_start = |at: usize| source[..at].rfind('\n').map_or(0, |i| i + 1);
    match m.place {
        Place::Expression => replace(m.span.start, m.span.end, &format!("({})", m.replacement)),
        Place::Statement { statement } => replace(statement.start, statement.end, &m.replacement),
        Place::FunctionBody { insert_at } => {
            let indent = &source[line_start(insert_at)..insert_at];
            replace(insert_at, insert_at, &format!("return\n{indent}"))
        }
        Place::MatchCase {
            guard: Some(guard), ..
        } => replace(guard.start, guard.end, "False"),
        Place::MatchCase { guard: None, colon } => replace(colon, colon, " if False"),
        Place::CaseLabel { .. } | Place::CatchBody { .. } | Place::NullSafe { .. } => {
            unreachable!("only PHP has them")
        }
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

#[tokio::test]
async fn many_kinds_of_tests_give_what_plain_pytest_gives() {
    compare_with_plain_pytest("mixed", "price.py", &[]).await;
}

// --- The final check of the killing tests ----------------------------------------------

const TWO_FUNCTIONS: &str = "def fa(a, b):\n    return a + b\n\ndef fb(a, b):\n    return a * b\n";

/// Two tests that each kill the mutants of one function, and a third that runs first and
/// reaches none. `trap` runs in `test_b` after its own check, when exactly one test has run
/// before it in the process: the case of the one job that checks the killing tests together
/// (`test_a`, `test_b`). In the first run two have, and alone none. A mutant that is active
/// fails the check first, so the trap never springs while mutants are tested.
fn trapped(trap: &str) -> Sample {
    Sample::with(
        TWO_FUNCTIONS,
        &format!(
            "import os, time\nfrom price import fa, fb\n\nran = []\n\n\
             def test_0():\n    ran.append(0)\n\n\
             def test_a():\n    ran.append(1)\n    assert fa(1, 2) == 3\n\n\
             def test_b():\n    assert fb(2, 3) == 6\n    if len(ran) == 1:\n        {trap}\n"
        ),
    )
}

#[tokio::test]
async fn killing_tests_are_checked_in_one_job() {
    let sample = trapped("pass");
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    // Alone, each of the two would have had a job.
    assert_eq!(audit.results().confirm_jobs, 1);
}

#[tokio::test]
async fn one_killing_test_is_checked_in_one_job_too() {
    let sample = Sample::with(TWO, TOTAL);
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
    assert_eq!(audit.results().confirm_jobs, 1);
}

#[tokio::test]
async fn test_that_fails_only_after_another_still_confirms_every_kill() {
    let sample = trapped("assert False");
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    // The joint job fails, then each of the two alone passes.
    assert_eq!(audit.results().confirm_jobs, 3);
}

#[tokio::test]
async fn test_that_kills_the_process_after_another_still_confirms_every_kill() {
    let sample = trapped("os._exit(3)");
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().confirm_jobs, 3);
}

#[tokio::test]
async fn joint_job_that_takes_too_long_falls_back_to_each_alone() {
    // Longer than the limit of the two tests together, which have 2 seconds and then 3 times
    // what they usually take. Alone neither is slow.
    // Killed at the limit, so a long sleep costs nothing and keeps a margin on a busy machine.
    let sample = trapped("time.sleep(30)");
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().confirm_jobs, 3);
}

#[tokio::test]
async fn kill_stands_when_another_killing_test_repairs_outside_state() {
    // A mutant of `fb` leaves the table behind, so `test_y` fails alone from then on.
    // `test_x` sorts first and drops it, so the joint check passes and the kills stand
    // (R70). Checked alone, they would not be confirmed.
    let sample = Sample::with(
        TWO_FUNCTIONS,
        &format!(
            "{OUTSIDE}from price import fa, fb\n\n\
             def db():\n    return sqlite3.connect(OUTSIDE / 'r70.db', isolation_level=None)\n\n\
             def test_x():\n    assert fa(1, 2) == 3\n    db().execute('drop table if exists t')\n\n\
             def test_y():\n    product = fb(2, 3)\n    db().execute('create table t (n)')\n    \
             assert product == 6\n    db().execute('drop table t')\n"
        ),
    );
    let audit = sample.audit("price.py").await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().confirm_jobs, 1);
}

#[tokio::test]
async fn test_that_fails_alone_costs_only_its_own_kills() {
    // `test_db` fails once the first run has made the table, as in the test above.
    let sample = Sample::with(
        TWO_CHECKED,
        &format!(
            "{OUTSIDE}from price import large, total\n\n\
             def test_total():\n    assert total(1, 2) == 3\n\n\
             def test_db():\n    large(500)\n    \
             db = sqlite3.connect(OUTSIDE / 'shop.db')\n    db.execute('create table orders (n)')\n"
        ),
    );
    let audit = sample.audit("price.py").await;
    assert_eq!(word(audit.of("a + b", "a - b")), "killed");
    assert_eq!(word(audit.of("a > 100", "a >= 100")), "not measured");
    assert_eq!(audit.results().confirm_jobs, 3);
}

/// The names in a `TestsFail`, which also carries pytest's output for hints.
fn failing_names(failure: &Failure) -> Vec<String> {
    match failure {
        Failure::TestsFail { names, .. } => names.clone(),
        other => panic!("expected failing tests, got {other:?}"),
    }
}

// --- Sessions forked from a waiting process --------------------------------------------

/// Audits with and without a waiting process, and gives both.
async fn with_and_without_warm(sample: &Sample, file: &str) -> (Audit, Audit) {
    with_and_without_warm_on(sample, file, 1).await
}

async fn with_and_without_warm_on(sample: &Sample, file: &str, workers: usize) -> (Audit, Audit) {
    let without = Run {
        warm: WarmStart::Never,
        workers: Some(workers),
        ..Run::default()
    };
    let cold = sample.audit_as(file, without).await.without_sandbox();
    let with = Run {
        workers: Some(workers),
        ..Run::default()
    };
    let warm = sample.audit_as(file, with).await;
    assert_eq!(warm.words(), cold.words(), "{file}");
    assert_eq!(cold.results().warm_sessions, 0);
    (warm, cold)
}

#[tokio::test]
async fn outcomes_are_the_same_with_sessions_forked_from_a_waiting_process() {
    for (name, file, forked) in [
        ("constant", "rates.py", 30),
        ("src_layout", "src/shop/rates.py", 40),
    ] {
        let sample = Sample::copy_of(name);
        let (warm, cold) = with_and_without_warm(&sample, file).await;
        warm.assert_expected(name, file);
        cold.assert_expected(name, file);
        assert_eq!(warm.results().warm_off, None, "{name}");
        assert_eq!(warm.results().warm_sessions, forked, "{name}");
    }
}

/// Ten mutants at module level, two operators and two for each of their four numbers,
/// which only a session of their own can test.
const LOADING: &str = "A = 1 + 2\nB = 3 + 4\n";

#[tokio::test]
async fn module_imported_after_the_conftest_changed_the_environment_sees_that_change() {
    // `zoneinfo` reads PYTHONTZPATH once, when it is imported. Imported ahead without the
    // variable, every forked session would fail `test_zones`.
    let sample = Sample::with(
        LOADING,
        "import zoneinfo\nimport price\n\n\
         def test_zones():\n    assert zoneinfo.TZPATH == ('/nowhere/zones',)\n\n\
         def test_a():\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n",
    );
    sample.write(
        "conftest.py",
        "import os\n\nos.environ['PYTHONTZPATH'] = '/nowhere/zones'\n",
    );
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    assert_eq!(warm.results().warm_off, None);
    assert_eq!(warm.results().warm_sessions, 10);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn sessions_are_started_anew_when_a_forked_one_gives_other_results() {
    // Only a session forked from the waiting process has that process above it.
    let sample = Sample::with(
        LOADING,
        "import os\nimport price\n\n\
         def parent(pid):\n    \
         return int(open(f'/proc/{pid}/stat').read().rsplit(')', 1)[1].split()[1])\n\n\
         def test_not_forked():\n    \
         above = parent(os.getppid())\n    \
         assert b'chaos_warm' not in open(f'/proc/{above}/cmdline', 'rb').read()\n\n\
         def test_a():\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n",
    );
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    let off = warm.results().warm_off.unwrap();
    assert!(off.contains("other results"), "{off}");
    assert_eq!(warm.results().warm_sessions, 0);
}

/// Processes whose command line names the waiting process, and that work in `folder`.
#[cfg(target_os = "linux")]
fn waiting_processes(folder: &Path) -> Vec<u32> {
    let Ok(processes) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let ids = processes.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok());
    ids.filter(|pid: &u32| {
        let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let cwd = fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_default();
        line.windows(10).any(|w| w == b"chaos_warm") && cwd.starts_with(folder)
    })
    .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancel_while_the_waiting_process_waits_leaves_nothing_running() {
    let sample = Sample::with(LOADING, &marking_tests(""));
    assert_eq!(cancel_while_waiting(&sample, Run::default()).await, 1);
}

#[cfg(target_os = "linux")]
/// Tests of `LOADING` that leave a file named after their process in `marks` when they
/// start in a session forked from a waiting process, and then wait.
fn marking_tests(more: &str) -> String {
    format!(
        "import os\nimport time\nimport price\n{more}\n\
         def parent(pid):\n    \
         return int(open(f'/proc/{{pid}}/stat').read().rsplit(')', 1)[1].split()[1])\n\n\
         def mark():\n    \
         above = parent(os.getppid())\n    \
         if b'chaos_warm' in open(f'/proc/{{above}}/cmdline', 'rb').read():\n        \
         os.makedirs('/tmp/marks', exist_ok=True)\n        \
         open(f'/tmp/marks/{{os.getpid()}}', 'w').close()\n        \
         time.sleep(30)\n\n\
         def test_a():\n    mark()\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n"
    )
}

/// Cancels once a test runs in a forked session, and checks that nothing is left.
#[cfg(target_os = "linux")]
/// Gives how many waiting processes there were at that moment.
async fn cancel_while_waiting(sample: &Sample, run: Run<'_>) -> usize {
    let folder = sample.tmp.path().canonicalize().unwrap();
    let marks = folder.join("marks");
    let tests = sample.repo.join("tests/test_price.py");
    let text = fs::read_to_string(&tests).unwrap();
    fs::write(
        &tests,
        text.replace("/tmp/marks", &marks.display().to_string()),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let waiting = std::sync::Arc::new(std::sync::Mutex::new(0));
    let watcher = {
        let (stop, seen, waiting_count) = (stop.clone(), seen.clone(), waiting.clone());
        tokio::spawn(async move {
            loop {
                if fs::read_dir(&marks).is_ok_and(|mut found| found.next().is_some()) {
                    let found = waiting_processes(&folder);
                    // Sessions forked from a waiting process have its command line too.
                    let parent = |pid: &u32| {
                        let stat =
                            fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
                        let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
                        after
                            .split_whitespace()
                            .nth(1)
                            .and_then(|p| p.parse::<u32>().ok())
                    };
                    let roots = found
                        .iter()
                        .filter(|pid| parent(pid).is_none_or(|above| !found.contains(&above)));
                    *waiting_count.lock().unwrap() = roots.count();
                    *seen.lock().unwrap() = found;
                    stop.cancel();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    };
    let audit = sample
        .audit_on("price.py", run, stop, |_| {}, |_| {}, |_| {})
        .await;
    assert_eq!(audit.failure(), &Failure::Cancelled);
    watcher.await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty());
    // `audit_on` has checked that nothing works in the folder any more; this is the one.
    assert!(
        seen.iter()
            .all(|pid| !Path::new(&format!("/proc/{pid}")).exists())
    );
    *waiting.lock().unwrap()
}

#[tokio::test]
async fn module_first_imported_while_the_audited_file_loads_is_not_imported_ahead() {
    // With `2 - 1` the variable is not set, so `zoneinfo` must not have been imported ahead
    // with it: the mutant is killed when pytest starts anew (review C1).
    let sample = Sample::with(
        "import os\n\nLEVEL = 2 + 1\nif LEVEL > 2:\n    \
         os.environ['PYTHONTZPATH'] = '/chaos-probe'\nimport zoneinfo\n\n\n\
         def tz_path():\n    return zoneinfo.TZPATH\n",
        "import price\n\n\ndef test_tz():\n    assert price.tz_path() == ('/chaos-probe',)\n",
    );
    let (warm, cold) = with_and_without_warm(&sample, "price.py").await;
    let words = cold.words();
    // Only the operator decides whether the variable is set: with `2 + 2` or `3 + 1` the
    // level is still above 2.
    let level: Vec<_> = words
        .iter()
        .filter(|(m, _)| m.starts_with("3:9 2 + 1 "))
        .collect();
    assert!(
        !level.is_empty() && level.iter().all(|(_, w)| *w == "killed"),
        "{words:#?}"
    );
    assert_eq!(warm.results().warm_off, None);
    assert!(warm.results().warm_sessions > 1);
}

/// Imports these installed modules before the module under test.
fn tests_importing(modules: &str) -> String {
    format!(
        "import {modules}\nimport price\n\n\
         def test_a():\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n"
    )
}

#[tokio::test]
async fn packages_that_start_a_thread_or_keep_a_file_open_are_left_out() {
    let mut sample = Sample::with(
        LOADING,
        &tests_importing("plain, threaded, uses_threaded, keeps_a_file"),
    );
    sample.install("plain", "VALUE = 1\n");
    sample.install(
        "threaded",
        "import threading\nimport time\n\n\
         threading.Thread(target=time.sleep, args=(3600,), daemon=True).start()\n",
    );
    sample.install("uses_threaded", "import threaded\n");
    sample.install("keeps_a_file", "import os\n\nLOG = open(os.devnull, 'w')\n");
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    assert_eq!(warm.results().warm_off, None);
    assert_eq!(warm.results().warm_sessions, 10);
    assert_eq!(
        warm.results().warm_left_out,
        ["keeps_a_file", "threaded", "uses_threaded"]
    );
}

#[tokio::test]
async fn sessions_are_started_anew_when_an_installed_module_starts_a_process() {
    let mut sample = Sample::with(LOADING, &tests_importing("starts"));
    sample.install(
        "starts",
        "import subprocess\nimport sys\n\n\
         CHILD = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(3600)'])\n",
    );
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    let off = warm.results().warm_off.unwrap();
    assert!(off.contains("starts a process"), "{off}");
    assert_eq!(warm.results().warm_sessions, 0);
}

#[tokio::test]
async fn sessions_are_started_anew_when_the_waiting_process_cannot_fork() {
    let mut sample = Sample::with(LOADING, &tests_importing("no_fork"));
    // The check forks once; the first mutant gets no session and is started anew.
    sample.install(
        "no_fork",
        "import os\nimport sys\n\n\
         if sys.argv[0].endswith('chaos_warm.py'):\n    \
         usual, home, forks = os.fork, os.getpid(), []\n\n    \
         def once():\n        \
         if os.getpid() == home and forks:\n            raise OSError('one fork only')\n        \
         forks.append(1)\n        return usual()\n\n    \
         os.fork = once\n",
    );
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    let off = warm.results().warm_off.unwrap();
    assert!(off.contains("could not fork"), "{off}");
    assert_eq!(warm.results().warm_sessions, 0);
}

#[tokio::test]
async fn waiting_process_is_left_unused_when_it_would_not_pay_back() {
    // A forked session saves one import, less than the check costs, which runs this test.
    // That holds for two mutants that load, so without the numbers.
    let mut sample = Sample::with(
        LOADING,
        "import time\nimport price\n\n\
         def test_a():\n    time.sleep(2)\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n",
    );
    sample.off = vec![Mutator::Number];
    let run = Run {
        warm: WarmStart::WhenItPays,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    assert_eq!(audit.results().warm_sessions, 0);
    assert_eq!(audit.results().warm_off, None);
}

/// Mutants at module level, and in a function, so that every lane has a shared session.
#[cfg(target_os = "linux")]
const LOADING_AND_LATER: &str = "A = 1 + 2\nB = 3 + 4\nC = 5 + 6\nD = 7 + 8\n\n\n\
     def double(x):\n    return x * 2 - 0\n\n\n\
     def triple(x):\n    return x * 3 - 0\n";

/// Eight operators at module level and a function, so that every lane has a shared session
/// and still has mutants that load once the first lane has checked.
const EIGHT_LOADING: &str = "A = 1 + 2\nB = 3 + 4\nC = 5 + 6\nD = 7 + 8\n\
     E = 9 + 1\nF = 2 + 2\nG = 4 + 4\nH = 6 + 6\n\n\n\
     def double(x):\n    return x * 2 - 0\n";

/// Each session runs the slow test first, so a lane does not run out of mutants before
/// the check is done.
const TESTS_OF_EIGHT_LOADING: &str = "import time\nimport price\n\n\
     def test_0_slow():\n    time.sleep(0.2)\n\n\
     def test_values():\n    \
     assert (price.A, price.B, price.C, price.D) == (3, 7, 11, 15)\n    \
     assert (price.E, price.F, price.G, price.H) == (10, 4, 8, 12)\n\n\
     def test_double():\n    assert price.double(5) == 10\n";

#[tokio::test]
async fn outcomes_are_the_same_with_waiting_processes_on_two_lanes() {
    let sample = Sample::with(EIGHT_LOADING, TESTS_OF_EIGHT_LOADING);
    let (warm, _) = with_and_without_warm_on(&sample, "price.py", 2).await;
    assert_eq!(warm.results().workers, 2);
    assert_eq!(warm.results().warm_off, None);
    // Each lane forked from the waiting process it started from its own module list.
    assert_eq!(warm.results().warm_lanes, 2, "{:?}", warm.results());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancel_with_waiting_processes_on_two_lanes_leaves_nothing_running() {
    let sample = Sample::with(LOADING_AND_LATER, &marking_tests(""));
    sample.write("price.py", LOADING_AND_LATER);
    let run = Run {
        workers: Some(2),
        ..Run::default()
    };
    // Each lane started its own while the shared mutants ran.
    assert_eq!(cancel_while_waiting(&sample, run).await, 2);
}

#[tokio::test]
async fn sessions_are_started_anew_once_a_forked_one_left_files_for_the_next() {
    // The module keeps the temporary folder of the waiting process, so the check session
    // writes there, where the next forked session would see it.
    let mut sample = Sample::with(
        LOADING,
        "import os\nimport keeps_folder\nimport price\n\n\
         def test_a():\n    \
         open(os.path.join(keeps_folder.FOLDER, str(os.getpid())), 'w').close()\n    \
         assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n",
    );
    sample.install(
        "keeps_folder",
        "import tempfile\n\nFOLDER = tempfile.gettempdir()\n",
    );
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    let off = warm.results().warm_off.unwrap();
    assert!(off.contains("temporary folder"), "{off}");
    assert_eq!(warm.results().warm_sessions, 0);
}

#[tokio::test]
async fn sessions_are_started_anew_when_a_package_does_something_else_the_second_time() {
    let mut sample = Sample::with(LOADING, &tests_importing("threaded, second"));
    sample.install(
        "threaded",
        "import threading\nimport time\n\n\
         threading.Thread(target=time.sleep, args=(3600,), daemon=True).start()\n",
    );
    // Keeps a file open only in the waiting process that started anew without `threaded`.
    sample.install(
        "second",
        "import os\nimport sys\n\n\
         if len(sys.argv) > 3 and sys.argv[0].endswith('chaos_warm.py'):\n    \
         LOG = open(os.devnull)\n",
    );
    let (warm, _) = with_and_without_warm(&sample, "price.py").await;
    assert!(warm.all_are("killed"), "{:#?}", warm.words());
    let off = warm.results().warm_off.unwrap();
    assert!(off.contains("imported again"), "{off}");
    assert_eq!(warm.results().warm_sessions, 0);
}

#[tokio::test]
async fn waiting_process_that_fills_memory_while_it_imports_is_stopped() {
    // It imports in the background, during the shared mutants, and is watched as a job is.
    // Its memory is back before the mutants that load come, so only that watch can see it.
    let mut sample = Sample::with(
        &format!("{LOADING}\n\ndef double(x):\n    return x * 2\n"),
        "import time\nimport hungry\nimport price\n\n\
         def test_a():\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n\n\
         def test_double():\n    time.sleep(1)\n    assert price.double(5) == 10\n",
    );
    let small_machine = small_machine(&sample);
    sample.install(
        "hungry",
        &format!(
            "import os\nimport sys\nimport time\n\n\
             if sys.argv[0].endswith('chaos_warm.py'):\n{}\n        \
             del blocks\n        os.remove(os.path.join(os.environ['TAKEN'], str(os.getpid())))\n",
            fills(290, "1").replace("        assert False", "")
        ),
    );
    let run = Run {
        machine: &small_machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    let words = audit.words();
    assert!(
        words
            .iter()
            .all(|(m, w)| m.starts_with("11:") || w == "killed"),
        "{words:#?}"
    );
    let off = audit.results().warm_off.unwrap();
    assert!(off.contains("not enough memory"), "{off}");
    assert_eq!(audit.results().warm_sessions, 0);
}

/// `endless_loop` with two mutants at module level besides, so that a waiting process is
/// wanted and imports in the background while the mutant that never ends is tested.
fn endless_loop_that_also_loads() -> Sample {
    let mut sample = Sample::copy_of("endless_loop");
    // Without numbers and the rarer operators, so that one mutant is the only one that
    // never ends.
    sample.off = vec![Mutator::Number];
    sample.every_change = false;
    let source = fs::read_to_string(sample.repo.join("countdown.py")).unwrap();
    sample.write(
        "countdown.py",
        &format!("{source}\n\nSTART = 1 + 2\nSTEP = 3 + 4\n"),
    );
    sample.write(
        "tests/test_constants.py",
        "import countdown\n\n\n\
         def test_constants():\n    assert (countdown.START, countdown.STEP) == (3, 7)\n",
    );
    // Notes each start and each end, so that the runs that never end can be counted.
    let note = |mark: &str| {
        format!(
            "os.write(os.open({:?}, os.O_WRONLY | os.O_CREAT | os.O_APPEND), b'{mark}')",
            sample.tmp.path().join("runs")
        )
    };
    sample.write(
        "tests/test_countdown.py",
        &format!(
            "import os\n\nfrom countdown import countdown\n\n\n\
             def test_countdown():\n    {}\n    result = countdown(3)\n    {}\n    \
             assert result == 0\n",
            note("s"),
            note("e")
        ),
    );
    sample
}

/// How many runs of the test never ended since the last call.
fn runs_that_never_ended(sample: &Sample) -> usize {
    let runs = sample.tmp.path().join("runs");
    let marks = fs::read(&runs).unwrap_or_default();
    fs::remove_file(&runs).ok();
    let count = |mark| marks.iter().filter(|&&m| m == mark).count();
    count(b's') - count(b'e')
}

/// The outcomes of `endless_loop` without its number, which keep their lines, and the two
/// that load.
fn assert_endless_loop_that_also_loads(audit: &Audit, what: &str) {
    let words = audit.words();
    assert_eq!(words.len(), 9, "{what}: {words:#?}");
    let timed_out: Vec<_> = words.iter().filter(|(_, w)| *w == "timed out").collect();
    assert_eq!(timed_out.len(), 1, "{what}: {words:#?}");
    assert!(timed_out[0].0.starts_with("3:"), "{what}: {words:#?}");
    let killed = words.iter().filter(|(_, w)| *w == "killed").count();
    assert_eq!(killed, 7, "{what}: {words:#?}");
    // `n > 0` for `n != 0`: the countdown never starts below zero.
    let survived = words.iter().filter(|(_, w)| *w == "survived").count();
    assert_eq!(survived, 1, "{what}: {words:#?}");
}

#[tokio::test]
async fn mutant_that_times_out_while_the_waiting_process_imports_keeps_its_outcome() {
    // The import in the background is no other job: with one worker the mutant that never
    // ends is not tested again, and is never lost on the way.
    let sample = endless_loop_that_also_loads();
    let (warm, cold) = with_and_without_warm(&sample, "countdown.py").await;
    assert_endless_loop_that_also_loads(&warm, "with");
    assert_endless_loop_that_also_loads(&cold, "without");
    assert_eq!(warm.results().warm_off, None);
    assert_eq!(warm.results().warm_sessions, 2);
}

#[tokio::test]
async fn every_mutant_is_in_the_results_once_with_any_workers_and_waiting_process() {
    let sample = endless_loop_that_also_loads();
    runs_that_never_ended(&sample);
    for workers in [1, 2] {
        for warm in [WarmStart::Never, WarmStart::Always] {
            let what = format!("{workers} workers, {warm:?}");
            let run = Run {
                workers: Some(workers),
                warm,
                ..Run::default()
            };
            let audit = sample.audit_as("countdown.py", run).await.without_sandbox();
            let results = audit.result.as_ref().unwrap();
            assert_eq!(audit.mutants.len(), 9, "{what}");
            assert_eq!(results.outcomes.len(), audit.mutants.len(), "{what}");
            assert_eq!(audit.progress.last().unwrap().done, 9, "{what}");
            assert_endless_loop_that_also_loads(&audit, &what);
            // The mutant that never ends ran, and once more at most: alone, after it ran
            // beside another job or an import.
            let hung = runs_that_never_ended(&sample);
            if workers == 1 && warm == WarmStart::Never {
                assert_eq!(
                    hung, 1,
                    "{what}: nothing else ran, so it is not tried again"
                );
            } else {
                assert!((1..=2).contains(&hung), "{what}: {hung}");
            }
        }
    }
}

#[tokio::test]
async fn job_that_fits_alone_is_not_stopped_for_a_waiting_process_that_imports() {
    // The import and a job each fit, together they do not. A waiting process only saves time,
    // so it is the one that stops, and the job keeps the outcome it has without one.
    let mut sample = Sample::with(
        &format!("{LOADING}\n\ndef double(x):\n    return x * 2\n"),
        "import os\nimport time\nimport hungry\nimport price\n\n\
         def test_a():\n    assert price.A == 3\n\n\
         def test_b():\n    assert price.B == 7\n\n\
         def test_double():\n    \
         blocks = [b'x' * 10_000_000 for _ in range(20)]\n    \
         taken = os.path.join(os.environ['TAKEN'], str(os.getpid()))\n    \
         open(taken, 'w').write('200')\n    \
         time.sleep(0.5)\n    \
         os.remove(taken)\n    \
         del blocks\n    \
         assert price.double(5) == 10\n",
    );
    let small_machine = small_machine(&sample);
    sample.install(
        "hungry",
        "import os\nimport sys\nimport time\n\n\
         if sys.argv[0].endswith('chaos_warm.py'):\n    \
         blocks = [b'x' * 10_000_000 for _ in range(10)]\n    \
         taken = os.path.join(os.environ['TAKEN'], str(os.getpid()))\n    \
         open(taken, 'w').write('100')\n    \
         time.sleep(3)\n    \
         os.remove(taken)\n    \
         del blocks\n",
    );
    let run = Run {
        machine: &small_machine,
        ..Run::default()
    };
    let audit = sample.audit_as("price.py", run).await;
    assert!(audit.all_are("killed"), "{:#?}", audit.words());
    let off = audit.results().warm_off.unwrap();
    assert!(off.contains("not enough memory"), "{off}");
    assert_eq!(audit.results().warm_sessions, 0);
}
