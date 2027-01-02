//! Runs real pytest sessions on small projects.

mod common;

use chaos::mutant::Mutant;
use chaos::process::Signal;
use chaos::project::Project;
use chaos::python::find::{FindOptions, find_mutants};
use chaos::python::instrument::{Instrumented, instrument};
use chaos::python::session::{
    Job, JobEnd, JobResult, Session, SessionError, TestResult, Unfinished, Warm, WarmStart,
};
use chaos::sandbox::Sandbox;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
const CART: &str = include_str!("projects/python/basic/shop/cart.py");

/// A project in a temporary folder, with its sandbox and the mutants of one file.
struct World {
    // Dropped in this order: the sandbox lies in the temporary folder.
    sandbox: Sandbox,
    project: Project,
    mutants: Vec<Mutant>,
    instrumented: Instrumented,
    repo: PathBuf,
    _tmp: TempDir,
}

/// Files to write before the sandbox is made.
struct Files {
    tmp: TempDir,
    repo: PathBuf,
}

impl Files {
    fn new() -> Files {
        // Short on purpose: a socket path is limited to about 100 bytes on macOS.
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        fs::create_dir(&repo).unwrap();
        Files { tmp, repo }
    }

    /// The `basic` sample project.
    fn basic() -> Files {
        let files = Files::new();
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/projects/python/basic");
        for name in [
            "pyproject.toml",
            "shop/__init__.py",
            "shop/cart.py",
            "tests/test_cart.py",
        ] {
            files.write(name, &fs::read_to_string(sample.join(name)).unwrap());
        }
        files
    }

    /// `basic` with other tests.
    fn with_tests(tests: &str) -> Files {
        let files = Files::basic();
        files.write("tests/test_cart.py", tests);
        files
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn world(self) -> World {
        self.world_for("shop/cart.py", common::python())
    }

    fn world_for(self, file: &str, python: PathBuf) -> World {
        let file = self.repo.join(file);
        let project = Project {
            copy_root: self.repo.clone(),
            root: self.repo.clone(),
            file: file.clone(),
            python,
            python_version: (3, 14),
            pytest_version: (9, 2),
            plugins: ["xdist", "pytest_cov", "randomly"].map(String::from).into(),
            notes: vec![],
        };
        let cache = self.repo.with_file_name("k");
        let sandbox = Sandbox::create_in(&project, &[], &cache).unwrap();
        let source = fs::read_to_string(&file).unwrap();
        let mutants = find_mutants(&source, &FindOptions::default())
            .unwrap()
            .mutants;
        let instrumented = instrument(&source, &mutants, TOKEN, sandbox.runtime_dir()).unwrap();
        World {
            sandbox,
            project,
            mutants,
            instrumented,
            repo: self.repo,
            _tmp: self.tmp,
        }
    }
}

impl World {
    async fn try_start(
        &self,
        active: u32,
        stop: CancellationToken,
    ) -> Result<Session, SessionError> {
        Session::start(
            &self.project,
            &self.sandbox,
            &self.instrumented,
            &[PathBuf::from("tests")],
            active,
            stop,
        )
        .await
    }

    async fn start(&self) -> Session {
        self.start_with(0).await
    }

    async fn start_with(&self, active: u32) -> Session {
        match self.try_start(active, CancellationToken::new()).await {
            Ok(session) => session,
            Err(error) => panic!("{error}"),
        }
    }

    /// The ids of all mutants inside a function, or `<module>`.
    fn ids_in(&self, function: &str) -> Vec<u32> {
        let ids: Vec<u32> = self
            .mutants
            .iter()
            .filter(|m| m.function == function)
            .map(|m| m.id)
            .collect();
        assert!(!ids.is_empty(), "no mutant in {function}");
        ids
    }

    /// The one mutant that turns `original` into `replacement`.
    fn id_of(&self, original: &str, replacement: &str) -> u32 {
        let found: Vec<_> = self
            .mutants
            .iter()
            .filter(|m| m.original == original && m.replacement == replacement)
            .collect();
        assert_eq!(found.len(), 1, "{:#?}", self.mutants);
        found[0].id
    }

    /// `price` is subtracted from the total and no longer added.
    fn total_mutant(&self) -> u32 {
        self.id_of("result + price", "result - price")
    }

    fn sandboxed(&self, rel: &str) -> PathBuf {
        self.sandbox.path_of(&self.repo.join(rel))
    }
}

fn id(test: &str) -> String {
    format!("tests/test_cart.py::{test}")
}

/// Runs the tests, all of them when `tests` is empty.
async fn run(session: &Session, active: u32, tests: &[&str]) -> JobResult {
    match end_of(session, active, tests).await {
        JobEnd::Done(result) => result,
        other => panic!("{other:?}"),
    }
}

async fn end_of(session: &Session, active: u32, tests: &[&str]) -> JobEnd {
    session
        .run(job(session, active, tests), CancellationToken::new())
        .await
}

fn job(session: &Session, active: u32, tests: &[&str]) -> Job {
    Job {
        active,
        tests: if tests.is_empty() {
            session.tests().to_vec()
        } else {
            tests.iter().map(|test| id(test)).collect()
        },
        stop_at_first_failure: false,
    }
}

fn test<'a>(result: &'a JobResult, name: &str) -> &'a TestResult {
    result
        .tests
        .iter()
        .find(|t| t.id == id(name))
        .unwrap_or_else(|| panic!("{name} is not in {result:#?}"))
}

fn failed(result: &JobResult) -> Vec<&str> {
    result
        .tests
        .iter()
        .filter(|t| !t.passed)
        .map(|t| t.id.rsplit("::").next().unwrap())
        .collect()
}

fn contains_all(reached: &[u32], ids: &[u32]) -> bool {
    ids.iter().all(|id| reached.contains(id))
}

fn contains_none(reached: &[u32], ids: &[u32]) -> bool {
    ids.iter().all(|id| !reached.contains(id))
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// State, parent, group and command of a process. A `Z` has ended, and nobody has asked how.
fn described(pid: i32) -> String {
    let columns = "pid=,ppid=,pgid=,stat=,etime=,wchan=,command=";
    let told = Command::new("ps")
        .args(["-o", columns, "-p", &pid.to_string()])
        .output();
    let told = told.map(|told| String::from_utf8_lossy(&told.stdout).trim().to_string());
    // The signals that wait and that are blocked, and what it waits for. Only on Linux.
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let names = ["Threads", "SigPnd", "ShdPnd", "SigBlk", "SigIgn", "SigCgt"];
    let signals = status
        .lines()
        .filter(|line| names.iter().any(|name| line.starts_with(name)));
    let signals: Vec<&str> = signals.collect();
    format!(
        "{} {}",
        told.unwrap_or_default(),
        signals.join(" ").replace('\t', " ")
    )
}

/// The system has no event for the end of a process that is not a child, so this asks.
async fn wait_until_gone(pids: &[i32]) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while pids.iter().any(|&pid| alive(pid)) {
        if Instant::now() >= deadline {
            let left = pids.iter().filter(|&&pid| alive(pid));
            let left: Vec<String> = left.map(|&pid| described(pid)).collect();
            panic!("still running of {pids:?}:\n{}", left.join("\n"));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Waits for a file that a test in a session writes in one go, by renaming.
async fn wait_for_file(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            return text;
        }
        assert!(Instant::now() < deadline, "{} never came", path.display());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn first_run_reports_tests_and_reach() {
    let world = Files::basic().world();
    let session = world.start().await;
    let names = [
        "test_new_cart_is_empty",
        "test_add",
        "test_total",
        "test_tax",
        "test_is_large",
    ];
    let mut found = session.tests().to_vec();
    found.sort();
    let mut expected = names.map(id).to_vec();
    expected.sort();
    assert_eq!(found, expected);

    let result = run(&session, 0, &names).await;
    assert_eq!(
        result.tests.iter().map(|t| &t.id).collect::<Vec<_>>(),
        names.map(id).iter().collect::<Vec<_>>(),
        "the given order"
    );
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    assert!(result.tests.iter().all(|t| t.message.is_empty()));

    let reached = &test(&result, "test_total").reached;
    assert!(contains_all(reached, &world.ids_in("Cart.total")));
    assert!(contains_none(reached, &world.ids_in("Cart.tax")));
    assert!(contains_none(reached, &world.ids_in("Cart.is_large")));
    let reached = &test(&result, "test_add").reached;
    assert!(contains_none(reached, &world.ids_in("Cart.total")));
    assert!(contains_all(
        &test(&result, "test_tax").reached,
        &world.ids_in("Cart.total")
    ));

    assert_eq!(result.loaded.len(), 1, "{:?}", result.loaded);
    assert_eq!(result.loaded[0].path, world.sandboxed("shop/cart.py"));
    assert_eq!(result.loaded[0].token.as_deref(), Some(TOKEN));
    assert!(!result.lost_process);
    // Any Python with pytest takes more than 10 MB, and a small project far less than 1 GB.
    assert!((10 << 20..1 << 30).contains(&result.peak_bytes));
    session.close().await;
}

#[tokio::test]
async fn active_mutant_fails_the_right_test() {
    let world = Files::basic().world();
    let session = world.start().await;
    let mut job = job(
        &session,
        world.total_mutant(),
        &["test_add", "test_total", "test_tax"],
    );
    job.stop_at_first_failure = true;
    let JobEnd::Done(result) = session.run(job, CancellationToken::new()).await else {
        panic!("no result");
    };
    assert_eq!(result.tests.len(), 2, "test_tax is not run: {result:#?}");
    assert!(test(&result, "test_add").passed);
    let total = test(&result, "test_total");
    assert!(!total.passed);
    assert!(
        total.message.contains("assert -12 == 12"),
        "{}",
        total.message
    );

    // The next job starts clean.
    assert_eq!(failed(&run(&session, 0, &[]).await), [""; 0]);
    session.close().await;
}

#[tokio::test]
async fn constants_count_as_loading() {
    let world = Files::basic().world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    let constants = world.ids_in("<module>");
    assert!(contains_all(&result.loading, &constants));
    for test in &result.tests {
        assert!(contains_none(&test.reached, &constants), "{test:?}");
    }
    assert!(contains_none(&result.loading, &world.ids_in("Cart.total")));
    session.close().await;
}

#[tokio::test]
async fn an_id_reached_while_loading_and_in_a_test_is_in_both_lists() {
    let files =
        Files::with_tests("from shop.cart import rate\ndef test_rate():\n    assert rate() == 3\n");
    files.write(
        "shop/cart.py",
        "def rate():\n    return 1 + 2\n\nRATE = rate()\n",
    );
    let world = files.world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    let ids = world.ids_in("rate");
    assert!(contains_all(&result.loading, &ids), "{result:#?}");
    assert!(contains_all(&test(&result, "test_rate").reached, &ids));
    session.close().await;
}

#[tokio::test]
async fn loading_mutant_works_from_the_start() {
    let world = Files::basic().world();
    let constant = world.ids_in("<module>")[0];
    // Two sessions in one sandbox at the same time.
    let usual = world.start().await;
    let session = world.start_with(constant).await;
    assert_eq!(failed(&run(&session, constant, &[]).await), ["test_tax"]);
    assert_eq!(failed(&run(&usual, constant, &[]).await), [""; 0]);
    session.close().await;
    usual.close().await;
}

#[tokio::test]
async fn jobs_run_in_parallel() {
    let world = Files::with_tests(
        r#"
import os, time
import pytest
import shop.cart

@pytest.mark.parametrize("me, other", ["ab", "ba"])
def test_meet(me, other):
    # Each job waits for the other, so one after the other would never end well.
    open(me, "w").close()
    until = time.monotonic() + 20
    while not os.path.exists(other):
        assert time.monotonic() < until, "the other job does not run"
        time.sleep(0.005)
"#,
    )
    .world();
    let session = world.start().await;
    let (a, b) = tokio::join!(
        run(&session, 0, &["test_meet[a-b]"]),
        run(&session, 0, &["test_meet[b-a]"])
    );
    for result in [a, b] {
        assert_eq!(failed(&result), [""; 0], "{result:#?}");
    }
    session.close().await;
}

#[tokio::test]
async fn cleared_environment_keeps_the_mutant() {
    let world = Files::with_tests(
        r#"
import os
from unittest.mock import patch
from shop.cart import Cart

def test_total():
    with patch.dict(os.environ, clear=True):
        cart = Cart()
        cart.add("pen", 2)
        assert cart.total() == 2
"#,
    )
    .world();
    let session = world.start().await;
    let result = run(&session, world.total_mutant(), &[]).await;
    assert_eq!(failed(&result), ["test_total"]);
    assert!(!result.lost_process);
    session.close().await;
}

const STARTS_PYTHON: &str = r#"
import subprocess, sys

CODE = "from shop.cart import Cart; c = Cart(); c.add('pen', 2); print(c.total())"

def total(**options):
    ended = subprocess.run([sys.executable, "-c", CODE], stdout=subprocess.PIPE, text=True, check=True, **options)
    return int(ended.stdout)

def test_other():
    pass

"#;

#[tokio::test]
async fn started_python_process_uses_the_mutant() {
    let world = Files::with_tests(&format!(
        "{STARTS_PYTHON}def test_total():\n    assert total() == 2\n"
    ))
    .world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    let reached = &test(&result, "test_total").reached;
    assert!(contains_all(reached, &world.ids_in("Cart.total")));
    assert!(contains_none(reached, &world.ids_in("Cart.tax")));
    // The constant is loaded inside this test, by the process it starts.
    assert!(contains_all(reached, &world.ids_in("<module>")));
    assert!(test(&result, "test_other").reached.is_empty());
    assert!(!result.lost_process);

    let result = run(&session, world.total_mutant(), &[]).await;
    assert_eq!(failed(&result), ["test_total"]);
    session.close().await;
}

#[tokio::test]
async fn started_process_without_environment_is_noticed() {
    let world = Files::with_tests(&format!(
        "{STARTS_PYTHON}
def test_total():
    assert total(env={{}}) == 2

def test_own_group():
    assert total(env={{}}, start_new_session=True) == 2

def test_out_of_sight():
    # Python in a group of its own, started by a process in another one.
    code = f'import subprocess, sys; subprocess.run([sys.executable, \"-c\", {{CODE!r}}], start_new_session=True)'
    subprocess.run([sys.executable, '-c', code], env={{}}, start_new_session=True, check=True)
"
    ))
    .world();
    let session = world.start().await;
    for name in ["test_total", "test_own_group"] {
        // Found by its process group or its parent, so it is measured like any other.
        let result = run(&session, 0, &[name]).await;
        assert!(result.tests[0].passed, "{result:#?}");
        assert!(!result.lost_process, "{name}");
        let reached = &result.tests[0].reached;
        assert!(contains_all(reached, &world.ids_in("Cart.total")), "{name}");
        let result = run(&session, world.total_mutant(), &[name]).await;
        assert_eq!(failed(&result), [name]);
        assert!(!result.lost_process, "{name}");
    }
    assert!(run(&session, 0, &["test_out_of_sight"]).await.lost_process);
    session.close().await;
}

#[tokio::test]
async fn processes_forked_by_a_test_count_for_it() {
    let world = Files::with_tests(
        r#"
import os
from shop.cart import Cart

def test_total():
    pid = os.fork()
    if pid == 0:
        Cart().total()
        os._exit(0)
    os.waitpid(pid, 0)

def test_fork_that_comes_back():
    pid = os.fork()
    if pid == 0:
        raise RuntimeError("leaves the test in the forked process")
    os.waitpid(pid, 0)

def test_counts():
    with open("count", "a") as file:
        file.write("once")

def test_closes_every_file():
    os.closerange(3, 1000)
"#,
    )
    .world();
    let session = world.start().await;
    let result = run(
        &session,
        0,
        &["test_fork_that_comes_back", "test_total", "test_counts"],
    )
    .await;
    assert_eq!(result.tests.len(), 3);
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    let count = fs::read_to_string(world.sandboxed("count")).unwrap();
    assert_eq!(count, "once", "the forked process does not go on");
    let total = world.ids_in("Cart.total")[0];
    assert!(test(&result, "test_total").reached.contains(&total));
    let result = run(&session, 0, &["test_closes_every_file"]).await;
    assert_eq!(result.tests.len(), 1);
    session.close().await;
}

#[tokio::test]
async fn installed_copy_is_found() {
    let files = Files::basic();
    let installed = files.repo.with_file_name("site-packages");
    fs::create_dir_all(installed.join("shop")).unwrap();
    fs::write(installed.join("shop/__init__.py"), "").unwrap();
    fs::write(installed.join("shop/cart.py"), CART).unwrap();
    files.write(
        "conftest.py",
        &format!("import sys\nsys.path.insert(0, {installed:?})\n"),
    );
    let world = files.world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(result.loaded.len(), 1, "{:?}", result.loaded);
    assert_eq!(result.loaded[0].path, installed.join("shop/cart.py"));
    assert_eq!(result.loaded[0].token, None);
    session.close().await;
}

#[tokio::test]
async fn unrelated_module_with_the_same_file_name_is_no_copy() {
    let files = Files::with_tests("import shop.cart, cart, other.cart\ndef test_it():\n    pass\n");
    let elsewhere = files.repo.with_file_name("site-packages");
    fs::create_dir_all(elsewhere.join("other")).unwrap();
    fs::write(elsewhere.join("cart.py"), "").unwrap();
    fs::write(elsewhere.join("other/cart.py"), "").unwrap();
    files.write(
        "conftest.py",
        &format!("import sys\nsys.path.append({elsewhere:?})\n"),
    );
    let world = files.world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(result.loaded.len(), 1, "{:?}", result.loaded);
    assert_eq!(result.loaded[0].token.as_deref(), Some(TOKEN));
    session.close().await;
}

/// Every file in a folder with its content, to see that nothing was written there.
fn snapshot(folder: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let is_dir = entry.file_type().unwrap().is_dir();
            if is_dir {
                folders.push(entry.path());
            }
            let content = (!is_dir).then(|| fs::read(entry.path()).unwrap_or_default());
            found.insert(entry.path(), content);
        }
    }
    found
}

/// `basic` with a `src` folder and a virtual environment inside the project, which sees
/// the packages of the test interpreter. `install` writes to its site-packages.
fn with_environment(install: impl FnOnce(&Path, &Path)) -> (Files, PathBuf) {
    let files = Files::with_tests(&format!(
        r#"
import os
import sys
import plain
import shop
from shop.cart import Cart
{STARTS_PYTHON}
def test_total():
    cart = Cart()
    cart.add("pen", 2)
    assert cart.total() == 2

def test_process(tmp_path):
    # Elsewhere, so that only the installation can find the package.
    assert total(cwd=tmp_path) == 2

def test_system(tmp_path):
    program = tmp_path / "program.py"
    program.write_text(CODE)
    assert os.system(f"cd {{tmp_path}} && {{sys.executable}} program.py > out") == 0
    assert (tmp_path / "out").read_text() == "2\n"

def test_places():
    assert not shop.__file__.startswith({0:?}), "the package itself"
    assert "/site-packages/" in plain.__file__
    assert plain.customized, "the environment's own sitecustomize has run"
    assert not any(path.startswith({0:?}) and "/.venv/" not in path for path in sys.path)
"#,
        "REPO"
    ));
    let tests = files.repo.join("tests/test_cart.py");
    let text = fs::read_to_string(&tests).unwrap();
    fs::write(&tests, text.replace("REPO", files.repo.to_str().unwrap())).unwrap();
    fs::create_dir(files.repo.join("src")).unwrap();
    fs::rename(files.repo.join("shop"), files.repo.join("src/shop")).unwrap();

    let answer = |python: &Path, code: &str| {
        let output = Command::new(python).args(["-c", code]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
    };
    let environment = files.repo.join(".venv");
    let made = Command::new(common::python())
        .args(["-m", "venv", "--without-pip"])
        .arg(&environment)
        .status()
        .unwrap();
    assert!(made.success());
    let python = environment.join("bin/python");
    let site = "import sysconfig; print(sysconfig.get_path('purelib'))";
    let packages = answer(&python, site);
    assert!(packages.starts_with(&environment), "{packages:?}");
    let with_pytest = answer(
        &common::python(),
        "import os, pytest; print(os.path.dirname(os.path.dirname(pytest.__file__)))",
    );
    fs::write(
        packages.join("a_pytest.pth"),
        format!("{}\n", with_pytest.display()),
    )
    .unwrap();
    fs::write(packages.join("plain.py"), "customized = False\n").unwrap();
    fs::write(
        packages.join("sitecustomize.py"),
        "import plain\nplain.customized = True\n",
    )
    .unwrap();
    install(&packages, &files.repo);
    (files, python)
}

async fn check_editable(files: Files, python: PathBuf) {
    let before = snapshot(&files.repo);
    let world = files.world_for("src/shop/cart.py", python);
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    assert_eq!(result.loaded.len(), 1, "{:?}", result.loaded);
    assert_eq!(result.loaded[0].path, world.sandboxed("src/shop/cart.py"));
    assert_eq!(result.loaded[0].token.as_deref(), Some(TOKEN));
    assert!(!result.lost_process);
    let result = run(&session, world.total_mutant(), &[]).await;
    let mut names = failed(&result);
    names.sort();
    assert_eq!(names, ["test_process", "test_system", "test_total"]);
    assert!(!result.lost_process);
    session.close().await;
    assert!(snapshot(&world.repo) == before, "the project has changed");
}

fn install_path_file(packages: &Path, repo: &Path) {
    let line = format!("{}\n", repo.join("src").display());
    fs::write(packages.join("shop.pth"), line).unwrap();
}

/// The way setuptools writes it.
const FINDER: &str = r#"
import sys
from importlib.util import spec_from_file_location
from pathlib import Path

MAPPING = {"shop": "PACKAGE"}

class EditableFinder:
    @classmethod
    def find_spec(cls, fullname, _path=None, _target=None):
        for name, place in MAPPING.items():
            if fullname == name or fullname.startswith(f"{name}."):
                rest = fullname.replace(name, "", 1).strip(".").split(".")
                base = Path(place, *rest)
                for candidate in (base / "__init__.py", base.with_suffix(".py")):
                    if candidate.exists():
                        return spec_from_file_location(fullname, candidate)
        return None

def install():
    sys.meta_path.append(EditableFinder)
"#;

fn install_mapping_finder(packages: &Path, repo: &Path) {
    let package = repo.join("src/shop");
    fs::write(
        packages.join("__editable___shop_finder.py"),
        FINDER.replace("PACKAGE", package.to_str().unwrap()),
    )
    .unwrap();
    fs::write(
        packages.join("__editable__.shop.pth"),
        "import __editable___shop_finder; __editable___shop_finder.install()\n",
    )
    .unwrap();
}

#[tokio::test]
async fn editable_install_with_a_path_file_uses_the_sandbox() {
    let (files, python) = with_environment(install_path_file);
    check_editable(files, python).await;
}

#[tokio::test]
async fn editable_install_with_a_mapping_finder_uses_the_sandbox() {
    let (files, python) = with_environment(install_mapping_finder);
    check_editable(files, python).await;
}

#[tokio::test]
async fn strict_and_shuffled_projects_work() {
    let files = Files::basic();
    files.write(
        "pyproject.toml",
        r#"
[tool.pytest.ini_options]
addopts = ["-W", "error", "--strict-markers", "--strict-config", "--cov=shop", "-x"]
filterwarnings = ["error"]
asyncio_default_fixture_loop_scope = "function"
"#,
    );
    // A thread makes Python 3.12 and newer warn about every fork.
    files.write(
        "conftest.py",
        r#"
import threading, warnings
threading.Thread(target=threading.Event().wait, daemon=True).start()

def pytest_configure():
    # Outside the tests pytest does not look, so this keeps what comes up there.
    def keep(message, *_):
        with open("warned", "a") as file:
            print(message, file=file)
    warnings.simplefilter("always")
    warnings.showwarning = keep
"#,
    );
    files.write(
        "tests/test_random.py",
        "import random\ndef test_numbers():\n    assert False, random.random()\n",
    );
    let world = files.world();
    let outcome = |result: JobResult| {
        result
            .tests
            .into_iter()
            .map(|t| (t.id, t.passed, t.message, t.reached))
            .collect::<Vec<_>>()
    };
    let first = world.start().await;
    let one = outcome(run(&first, 0, &[]).await);
    assert_eq!(one.len(), 6, "goes on after a failure");
    assert_eq!(one.iter().filter(|t| !t.1).count(), 1, "{one:#?}");
    assert_eq!(outcome(run(&first, 0, &[]).await), one);
    first.close().await;
    // A new session shuffles and draws the same.
    let second = world.start().await;
    assert_eq!(outcome(run(&second, 0, &[]).await), one);
    second.close().await;
    let warned = fs::read_to_string(world.sandboxed("warned")).unwrap_or_default();
    assert_eq!(warned, "", "the plugin adds no warnings");
}

#[tokio::test]
async fn collect_error_carries_pytests_text() {
    let world = Files::with_tests("import does_not_exist\n").world();
    let Err(SessionError::Collect { text, places }) =
        world.try_start(0, CancellationToken::new()).await
    else {
        panic!("a collect error is expected");
    };
    assert_eq!(places, ["tests/test_cart.py"]);
    assert!(text.contains("tests/test_cart.py"), "{text}");
    assert!(text.contains("No module named 'does_not_exist'"), "{text}");
}

#[tokio::test]
async fn pytest_that_ends_early_is_reported_with_the_end_of_its_output() {
    let files = Files::basic();
    files.write(
        "conftest.py",
        "raise RuntimeError('start' + 'x' * 100_000 + 'broken conftest')\n",
    );
    let world = files.world();
    let Err(SessionError::Ended {
        status,
        signal,
        output,
    }) = world.try_start(0, CancellationToken::new()).await
    else {
        panic!("an early end is expected");
    };
    assert_eq!(signal, None);
    assert!(status.contains("exit status: 4"), "{status}");
    assert!(output.contains("broken conftest"), "{output}");
    assert!(output.len() <= 64 * 1024 && !output.contains("start"));
}

#[tokio::test]
async fn pytest_that_a_signal_stops_while_it_loads_says_which_one() {
    for (signal, number) in [("SIGTERM", libc::SIGTERM), ("SIGKILL", libc::SIGKILL)] {
        let files = Files::basic();
        files.write(
            "conftest.py",
            &format!("import os, signal\nos.kill(os.getpid(), signal.{signal})\n"),
        );
        let world = files.world();
        let Err(SessionError::Ended { signal, .. }) =
            world.try_start(0, CancellationToken::new()).await
        else {
            panic!("an early end is expected");
        };
        assert_eq!(signal, Some(Signal::Number(number)));
    }
}

#[tokio::test]
async fn signal_that_chaos_sends_itself_is_not_reported() {
    // It closes its connection and stays, so Chaos has to end it.
    let files = Files::basic();
    files.write(
        "conftest.py",
        "import chaos_plugin, signal, threading\n\
         signal.signal(signal.SIGIO, signal.SIG_IGN)\n\
         chaos_plugin._connection.socket.shutdown(2)\nthreading.Event().wait()\n",
    );
    let world = files.world();
    let Err(SessionError::Ended { signal, status, .. }) =
        world.try_start(0, CancellationToken::new()).await
    else {
        panic!("an early end is expected");
    };
    assert_eq!(signal, None, "{status}");
}

/// A `conftest.py` that never lets pytest get to the tests.
const HANGS: &str = r#"
import os, subprocess, threading
started = [subprocess.Popen(["sleep", "600"], start_new_session=new) for new in (False, True)]
with open("pids.new", "w") as file:
    print(os.getpid(), *(p.pid for p in started), file=file)
os.rename("pids.new", "pids")
threading.Event().wait()
"#;

#[tokio::test]
async fn project_that_hangs_while_loading_can_be_stopped() {
    let files = Files::basic();
    files.write("conftest.py", HANGS);
    let world = files.world();
    let stop = CancellationToken::new();
    let pids = world.sandboxed("pids");
    let (ended, pids) = tokio::join!(world.try_start(0, stop.clone()), async {
        let pids = wait_for_file(&pids).await;
        stop.cancel();
        pids
    });
    assert!(matches!(ended, Err(SessionError::Stopped { .. })));
    wait_until_gone(&numbers(&pids)).await;
}

#[tokio::test]
async fn job_that_cannot_reach_chaos_tells_which_step_went_wrong() {
    // The process of the first job looks for the connection in the wrong place.
    let world = Files::with_tests(
        "import chaos_plugin, os, socket\n\ndone = []\n\n\
         def wrong():\n    real = socket.socket.connect\n    \
         def connect(self, place):\n        real(self, place + '-gone')\n    \
         if not done:\n        socket.socket.connect = connect\n\n\
         os.register_at_fork(after_in_child=wrong, after_in_parent=lambda: done.append(1))\n\n\
         def test_fine():\n    pass\n",
    )
    .world();
    let session = world.start().await;
    let JobEnd::Failed { reason } = end_of(&session, 0, &["test_fine"]).await else {
        panic!("it has no connection");
    };
    for part in ["exit code 70", "self.socket.connect", "FileNotFoundError"] {
        assert!(reason.contains(part), "{reason}");
    }
    let end = end_of(&session, 0, &["test_fine"]).await;
    assert!(matches!(end, JobEnd::Done(_)), "{end:?}");
    session.close().await;
}

/// macOS can refuse `setpgid` when a parent and its child ask for the same at once.
#[tokio::test]
async fn refused_process_group_is_an_error_only_when_it_is_not_there() {
    for (refusal, fine) in [
        ("after it was made", true),
        ("once", true),
        ("always", false),
    ] {
        let (files, python) = with_environment(|packages, repo| {
            install_path_file(packages, repo);
            fs::write(packages.join("refuse.pth"), "import refuse\n").unwrap();
            let code = REFUSED_GROUP.replace("REFUSAL", refusal);
            fs::write(packages.join("refuse.py"), code).unwrap();
        });
        files.write(
            "tests/test_group.py",
            "import os\n\ndef test_group():\n    assert os.getpgrp() == os.getpid()\n    \
             assert os.getpgid(os.getppid()) == os.getppid()\n",
        );
        let world = files.world_for("src/shop/cart.py", python);
        let session = world.start().await;
        let end = end_of(&session, 0, &[]).await;
        session.close().await;
        if !fine {
            let JobEnd::Failed { reason } = end else {
                panic!("it may not run in the group of its parent: {end:?}");
            };
            assert!(reason.contains("PermissionError"), "{reason}");
            continue;
        }
        let JobEnd::Done(result) = end else {
            panic!("refused {refusal}: {end:?}");
        };
        assert_eq!(failed(&result), [""; 0], "refused {refusal}: {result:#?}");

        let warm = world.warm().await;
        let session = world.fork(&warm, 0).await;
        let result = run(&session, 0, &[]).await;
        assert_eq!(failed(&result), [""; 0], "refused {refusal}: {result:#?}");
        session.close().await;
        warm.close_or_stop(&CancellationToken::new()).await.unwrap();
    }
}

/// Runs at the start of every Python process. The parent is always refused, so that only the
/// child can make the group.
const REFUSED_GROUP: &str = r#"
import os

real = os.setpgid
refused = []

def setpgid(pid, group):
    if pid != 0:
        raise PermissionError(1, "Operation not permitted")
    if "REFUSAL" == "always" or not refused:
        refused.append(1)
        if "REFUSAL" == "after it was made":
            real(pid, group)
        raise PermissionError(1, "Operation not permitted")
    real(pid, group)

os.setpgid = setpgid
os.register_at_fork(after_in_child=refused.clear)
"#;

#[tokio::test]
async fn jobs_end_when_the_pytest_process_is_killed() {
    let world = Files::with_tests(ENDLESS).world();
    let session = world.start().await;
    let path = world.sandboxed("pids");
    let (end, pids) = tokio::join!(end_of(&session, 0, &["test_endless"]), async {
        let pids = numbers(&wait_for_file(&path).await);
        // SAFETY: a plain system call on a process this test has started.
        unsafe { libc::kill(pids[0], libc::SIGKILL) };
        pids
    });
    assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
    let end = end_of(&session, 0, &["test_quick"]).await;
    assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
    session.close().await;
    // Nobody else can end the one in a session of its own.
    assert!(!pids[2..].iter().any(|&pid| alive(pid)));
    wait_until_gone(&pids).await;
}

fn numbers(text: &str) -> Vec<i32> {
    text.split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect()
}

/// A test that never ends, with one process in its own group and one outside it.
const ENDLESS: &str = r#"
import os, subprocess, threading
import shop.cart

def test_quick():
    pass

def test_endless():
    os.write(1, b"NOISE")
    started = [subprocess.Popen(["sleep", "600"], start_new_session=new) for new in (False, True)]
    with open("pids.new", "w") as file:
        print(os.getppid(), os.getpid(), *(p.pid for p in started), file=file)
    os.rename("pids.new", "pids")
    threading.Event().wait()
"#;

#[tokio::test]
async fn cancelled_job_is_stopped_with_its_group() {
    let world = Files::with_tests(ENDLESS).world();
    let session = world.start().await;
    let stop = CancellationToken::new();
    let pids = world.sandboxed("pids");
    let (end, pids) = tokio::join!(
        session.run(job(&session, 0, &["test_endless"]), stop.clone()),
        async {
            let pids = wait_for_file(&pids).await;
            stop.cancel();
            pids
        }
    );
    let JobEnd::Stopped {
        at: Some(Unfinished { finished, .. }),
    } = end
    else {
        panic!("{end:?}");
    };
    assert_eq!(finished, []);
    let pids = numbers(&pids);
    // Also the one in a session of its own.
    wait_until_gone(&pids[1..]).await;
    assert!(alive(pids[0]), "the session goes on");
    assert!(run(&session, 0, &["test_quick"]).await.tests[0].passed);
    session.close().await;
    assert!(!alive(pids[0]));
}

#[tokio::test]
async fn dropped_run_and_closed_session_leave_nothing_running() {
    let world = Files::with_tests(ENDLESS).world();
    let session = world.start().await;
    let path = world.sandboxed("pids");
    let first = tokio::select! {
        end = end_of(&session, 0, &["test_endless"]) => panic!("{end:?}"),
        pids = wait_for_file(&path) => numbers(&pids),
    };
    wait_until_gone(&first[1..]).await;

    // The second one is still running when the session goes, with nobody to cancel it.
    fs::remove_file(&path).unwrap();
    let session = std::sync::Arc::new(session);
    let running = tokio::spawn({
        let session = std::sync::Arc::clone(&session);
        async move { end_of(&session, 0, &["test_endless"]).await }
    });
    let second = numbers(&wait_for_file(&path).await);
    running.abort();
    drop(session);
    wait_until_gone(&second).await;
}

/// Starts a process the way a daemon does: in its own session, and its parent has ended.
/// Without its environment nothing but its place in the system shows where it came from.
#[cfg(target_os = "linux")]
const DETACH: &str = r#"
import os, time

def detach(command=("sleep", "600")):
    read, write = os.pipe()
    if os.fork() == 0:
        os.setsid()
        if os.fork() == 0:
            os.write(write, str(os.getpid()).encode())
            os.execvpe(command[0], command, {"PATH": os.environ["PATH"]})
        os._exit(0)
    os.wait()
    return int(os.read(read, 20))
"#;
#[cfg(not(target_os = "linux"))]
const DETACH: &str = "";

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_in_its_own_session_is_gone_after_the_job() {
    let world = Files::with_tests(&format!(
        "{DETACH}{}",
        r#"
import shop.cart

def test_detach():
    with open("pids.new", "w") as file:
        print(detach(), detach(), file=file)
    os.rename("pids.new", "pids")

def test_detached_process_that_ends_leaves_no_trace():
    pid = detach(("true",))
    end = time.monotonic() + 5
    while os.path.exists(f"/proc/{pid}"):
        assert time.monotonic() < end, "nobody asks for its exit code"
        time.sleep(0.01)

def test_dies_after_detaching():
    test_detach()
    os._exit(1)
"#
    ))
    .world();
    let session = world.start().await;
    let path = world.sandboxed("pids");
    for test in ["test_detach", "test_dies_after_detaching"] {
        end_of(&session, 0, &[test]).await;
        let pids = numbers(&fs::read_to_string(&path).unwrap());
        assert_eq!(pids.len(), 2);
        assert!(!pids.iter().any(|&pid| alive(pid)), "after {test}");
        fs::remove_file(&path).unwrap();
    }
    let result = run(
        &session,
        0,
        &["test_detached_process_that_ends_leaves_no_trace"],
    )
    .await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    session.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn detached_python_keeps_the_mutant_of_its_job() {
    let world = Files::with_tests(&format!(
        "{DETACH}{}",
        r#"
import sys
import shop.cart

CODE = "from shop.cart import Cart; c = Cart(); c.add('pen', 2); open('told', 'w').write(str(c.total()))"

def test_detached():
    command = (sys.executable, "-c", CODE)
    if os.fork() == 0:
        os.setsid()
        if os.fork() == 0:
            time.sleep(0.1)
            os.execv(sys.executable, command)
        os._exit(0)
    os.wait()
    end = time.monotonic() + 10
    while not os.path.exists("told") or not open("told").read():
        assert time.monotonic() < end
        time.sleep(0.01)
    told = open("told").read()
    os.remove("told")
    assert told == "2"
"#
    ))
    .world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    assert!(!contains_all(&result.loading, &world.ids_in("Cart.total")));
    assert!(contains_all(
        &test(&result, "test_detached").reached,
        &world.ids_in("Cart.total")
    ));
    let result = run(&session, world.total_mutant(), &[]).await;
    assert_eq!(failed(&result), ["test_detached"]);
    assert!(!result.lost_process);
    session.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn processes_from_loading_survive_a_job_and_end_with_the_session() {
    let world = Files::with_tests(&format!(
        "{DETACH}{}",
        r#"
import subprocess
import shop.cart

# One with its parent, and one like a server that puts itself in the background.
PIDS = [subprocess.Popen(["sleep", "600"]).pid, detach()]

def test_they_are_there():
    with open("pids", "w") as file:
        print(*PIDS, detach(), file=file)
    for pid in PIDS:
        os.kill(pid, 0)
"#
    ))
    .world();
    let session = world.start().await;
    let mut pids = Vec::new();
    for _ in 0..3 {
        assert_eq!(failed(&run(&session, 0, &[]).await), [""; 0]);
        pids = numbers(&fs::read_to_string(world.sandboxed("pids")).unwrap());
        assert!(alive(pids[0]) && alive(pids[1]), "they are of the session");
        assert!(!alive(pids[2]), "this one is of the job");
    }
    session.close().await;
    assert!(!pids.iter().any(|&pid| alive(pid)));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_that_forks_while_it_is_killed_leaves_none() {
    // Each generation starts the next one in a session of its own and ends, 400 at most.
    let world = Files::with_tests(
        r#"
import os, time
import shop.cart

def test_chain():
    log = os.open("pids", os.O_WRONLY | os.O_CREAT | os.O_APPEND)
    if os.fork() == 0:
        for _ in range(400):
            os.setsid()
            os.write(log, f"{os.getpid()} ".encode())
            time.sleep(0.005)
            if os.fork():
                os._exit(0)
        time.sleep(20)
        os._exit(0)
    time.sleep(0.05)
"#,
    )
    .world();
    let session = world.start().await;
    assert_eq!(failed(&run(&session, 0, &[]).await), [""; 0]);
    let path = world.sandboxed("pids");
    let pids = numbers(&fs::read_to_string(&path).unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(numbers(&fs::read_to_string(&path).unwrap()), pids);
    assert!(pids.len() > 1 && pids.len() < 400, "{}", pids.len());
    assert!(!pids.iter().any(|&pid| alive(pid)));
    session.close().await;
}

/// Shuts every socket of this process, as its end would.
fn close_connections() {
    for file in 3..1024 {
        // SAFETY: a plain system call, which refuses what is no socket.
        unsafe { libc::shutdown(file, libc::SHUT_RDWR) };
    }
}

/// Set to the `moment` of `kill_dash_nine` in the process that holds a session.
const HOLDER: &str = "CHAOS_TEST_HOLDER";

/// Not a test of its own: the process that `kill_dash_nine` kills.
#[tokio::test]
#[ignore = "started by the kill_dash_nine tests"]
async fn holds_a_session() {
    let Ok(moment) = std::env::var(HOLDER) else {
        return;
    };
    let files = Files::with_tests(&if moment == "orphan" {
        format!(
            "{DETACH}{}",
            ENDLESS.replace("*(p.pid", "detach(), *(p.pid")
        )
    } else {
        ENDLESS.to_string()
    });
    if moment == "loading" {
        files.write("conftest.py", HANGS);
    }
    let world = files.world();
    println!("\nfolder {}", world.repo.parent().unwrap().display());
    let pids = world.sandboxed("pids");
    let warm = if ["warm", "closed"].contains(&moment.as_str()) {
        Some(world.warm().await)
    } else {
        None
    };
    let waiting = warm.as_ref().map(|warm| format!(" {}", warm.pid()));
    tokio::join!(
        async {
            let session = match &warm {
                Some(warm) => world.fork(warm, 0).await,
                None => world.start().await,
            };
            end_of(&session, 0, &["test_endless"]).await;
        },
        async {
            let pids = wait_for_file(&pids).await;
            if moment == "closed" {
                // Nothing else of this process runs meanwhile, because there is one thread.
                close_connections();
                std::thread::sleep(Duration::from_secs(1));
            }
            println!("pids {}{}", pids.trim(), waiting.unwrap_or_default());
        }
    );
}

#[tokio::test]
async fn kill_dash_nine_during_a_job_leaves_nothing_running() {
    kill_dash_nine("job", 4).await;
}

#[tokio::test]
async fn kill_dash_nine_with_a_waiting_process_leaves_nothing_running() {
    // The four of a job in a forked session, and the waiting process.
    kill_dash_nine("warm", 5).await;
}

/// The connections of a process that is killed are closed before Linux tells its children. A
/// waiting process that saw this first killed the session, which then ended nothing itself.
#[tokio::test]
async fn kill_dash_nine_that_closes_the_connections_first_leaves_nothing_running() {
    kill_dash_nine("closed", 5).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn kill_dash_nine_ends_a_process_whose_parent_is_gone() {
    kill_dash_nine("orphan", 5).await;
}

#[tokio::test]
async fn kill_dash_nine_while_loading_leaves_nothing_running() {
    kill_dash_nine("loading", 3).await;
}

async fn kill_dash_nine(moment: &str, processes: usize) {
    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "holds_a_session", "--ignored", "--nocapture"])
        .env(HOLDER, moment)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut folder = None;
    let mut seen = String::new();
    let mut pids = Vec::new();
    for line in BufReader::new(holder.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        seen += &line;
        if let Some(path) = line.strip_prefix("folder ") {
            folder = Some(PathBuf::from(path));
        } else if let Some(list) = line.strip_prefix("pids ") {
            pids = numbers(list);
            break;
        }
    }
    assert_eq!(pids.len(), processes, "{seen}");
    holder.kill().unwrap();
    assert_eq!(holder.wait().unwrap().signal(), Some(libc::SIGKILL));
    wait_until_gone(&pids).await;
    fs::remove_dir_all(folder.unwrap()).unwrap();
    assert!(!seen.contains("NOISE"), "output of a test reached Chaos's");
}

#[tokio::test]
async fn job_whose_process_dies_says_how() {
    let world = Files::with_tests(
        r#"
import os, signal
import shop.cart
def test_exit():
    os._exit(3)
def test_signal():
    os.kill(os.getpid(), signal.SIGSEGV)
def test_fine():
    pass
"#,
    )
    .world();
    let session = world.start().await;
    for (name, expected) in [("test_exit", "exit code 3"), ("test_signal", "SIGSEGV")] {
        let end = end_of(&session, 0, &["test_fine", name, "test_fine"]).await;
        let JobEnd::Died { status, at } = end else {
            panic!("{name} ends its process");
        };
        assert!(status.contains(expected), "{status}");
        // It tells which test was running: the one after those that had ended.
        assert_eq!(at.finished.len(), 1);
        assert_eq!(at.finished[0].id, id("test_fine"));
        assert!(at.finished[0].passed && !at.lost_process, "{at:?}");
    }
    let JobEnd::Failed { reason } = end_of(&session, 0, &["test_unknown"]).await else {
        panic!("there is no such test");
    };
    assert!(reason.contains("test_unknown"), "{reason}");
    assert!(run(&session, 0, &["test_fine"]).await.tests[0].passed);
    session.close().await;
}

/// A job whose process is stopped by a signal before its first test has started is still a
/// process that was stopped, and not a job that could not be run.
#[tokio::test]
async fn job_whose_process_is_stopped_before_its_first_test_says_which_signal() {
    let files = Files::with_tests("def test_fine():\n    pass\n");
    files.write(
        "conftest.py",
        "import os, signal\n\n\
         # Right after the fork of a job, before the plugin has said anything.\n\
         os.register_at_fork(\n    \
         after_in_child=lambda: os.kill(os.getpid(), signal.SIGTERM)\n)\n",
    );
    let world = files.world();
    let session = world.start().await;
    let end = end_of(&session, 0, &["test_fine"]).await;
    let JobEnd::Died { status, at } = end else {
        panic!("its process was stopped: {end:?}");
    };
    assert!(status.contains("SIGTERM"), "{status}");
    assert_eq!(
        (at.signal, at.finished.len()),
        (Some(Signal::Number(libc::SIGTERM)), 0)
    );
    session.close().await;
}

/// No test did anything yet, so the change did not make one of them hang.
#[tokio::test]
async fn job_that_is_cancelled_before_its_first_test_says_that_none_had_started() {
    let files = Files::with_tests("def test_fine():\n    pass\n");
    files.write(
        "conftest.py",
        "import os, time\n\n\
         # As a machine that stands still right after the fork of a job.\n\
         os.register_at_fork(after_in_child=lambda: time.sleep(60))\n",
    );
    let world = files.world();
    let session = world.start().await;
    let stop = CancellationToken::new();
    let (end, ()) = tokio::join!(
        session.run(job(&session, 0, &["test_fine"]), stop.clone()),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            stop.cancel();
        }
    );
    assert!(matches!(end, JobEnd::Stopped { at: None }), "{end:?}");
    assert!(!session.ended());
    session.close().await;
}

#[tokio::test]
async fn job_that_is_stopped_halfway_keeps_what_it_knew() {
    let world = Files::with_tests(
        r#"
import contextlib, os, stat, threading
from shop.cart import Cart
def test_total():
    Cart().total()
def test_close_sockets():
    for file in range(3, 1000):
        with contextlib.suppress(OSError):
            if stat.S_ISSOCK(os.fstat(file).st_mode):
                os.close(file)
def test_endless():
    threading.Event().wait()
"#,
    )
    .world();
    let session = world.start().await;
    let stop = CancellationToken::new();
    let (end, ()) = tokio::join!(
        session.run(
            job(
                &session,
                0,
                &["test_total", "test_close_sockets", "test_endless"]
            ),
            stop.clone()
        ),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            stop.cancel();
        }
    );
    let JobEnd::Stopped { at: Some(at) } = end else {
        panic!("{end:?}");
    };
    let ids: Vec<&str> = at.finished.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, [id("test_total"), id("test_close_sockets")]);
    let total = world.ids_in("Cart.total")[0];
    assert!(at.finished[0].reached.contains(&total), "{at:?}");
    assert!(!session.ended());
    session.close().await;
}

#[tokio::test]
async fn shared_fixtures_live_in_the_child() {
    let world = Files::with_tests(
        r#"
import os
import pytest
from shop.cart import Cart

def note(text):
    with open("log", "a") as file:
        print(text, os.getpid(), file=file)

@pytest.fixture(scope="session")
def total():
    note("up")
    cart = Cart()
    cart.add("pen", 2)
    yield cart.total()
    note("down")

def test_first(total):
    note("first")

def test_second(total):
    assert total == 2

def test_third():
    pass

@pytest.fixture(scope="module")
def breaks_at_the_end():
    yield
    raise RuntimeError("teardown is broken")

def test_teardown(breaks_at_the_end):
    pass

@pytest.fixture
def broken():
    raise RuntimeError("setup is broken")

def test_setup(broken):
    pass
"#,
    )
    .world();
    let session = world.start().await;
    let log = world.sandboxed("log");
    assert!(!log.exists(), "nothing is set up in the waiting process");
    let result = run(
        &session,
        0,
        &[
            "test_first",
            "test_second",
            "test_third",
            "test_setup",
            "test_teardown",
        ],
    )
    .await;
    assert_eq!(failed(&result), ["test_setup", "test_teardown"]);
    assert!(
        test(&result, "test_teardown")
            .message
            .contains("teardown is broken")
    );
    assert!(
        test(&result, "test_setup")
            .message
            .contains("setup is broken")
    );
    // Set up once for both, so both depend on what it reached.
    let ids = world.ids_in("Cart.total");
    assert!(contains_all(&test(&result, "test_first").reached, &ids));
    assert!(contains_all(&test(&result, "test_second").reached, &ids));
    assert!(contains_none(&test(&result, "test_third").reached, &ids));

    // Also torn down when the job stops early.
    let mut job = job(
        &session,
        world.total_mutant(),
        &["test_second", "test_first"],
    );
    job.stop_at_first_failure = true;
    let JobEnd::Done(result) = session.run(job, CancellationToken::new()).await else {
        panic!("no result");
    };
    assert_eq!(result.tests.len(), 1);
    let text = fs::read_to_string(&log).unwrap();
    let lines: Vec<(&str, &str)> = text.lines().map(|l| l.split_once(' ').unwrap()).collect();
    let words: Vec<&str> = lines.iter().map(|l| l.0).collect();
    assert_eq!(words, ["up", "first", "down", "up", "down"]);
    assert_eq!(lines[0].1, lines[2].1);
    assert_eq!(lines[3].1, lines[4].1);
    assert_ne!(lines[0].1, lines[3].1);
    session.close().await;
}

#[tokio::test]
async fn skipped_tests_and_expected_failures_pass_and_tell_what_they_reached() {
    let world = Files::with_tests(
        r#"
import pytest
from shop.cart import Cart

def test_skipped():
    Cart().total()
    pytest.skip()

@pytest.mark.xfail
def test_expected():
    Cart().total()
    assert False

@pytest.mark.xfail(strict=True)
def test_strict():
    pass

def test_exit():
    pytest.exit("enough")

def test_after():
    Cart().total()
"#,
    )
    .world();
    let session = world.start().await;
    let names = [
        "test_skipped",
        "test_expected",
        "test_strict",
        "test_exit",
        "test_after",
    ];
    let result = run(&session, 0, &names).await;
    assert_eq!(failed(&result), ["test_strict", "test_exit"], "{result:#?}");
    for (name, skipped) in [
        ("test_skipped", true),
        ("test_expected", true),
        ("test_strict", false),
        ("test_after", false),
    ] {
        assert_eq!(test(&result, name).skipped, skipped, "{name}");
    }
    let reached = &test(&result, "test_after").reached;
    assert!(!reached.is_empty());
    assert_eq!(&test(&result, "test_skipped").reached, reached);
    assert_eq!(&test(&result, "test_expected").reached, reached);
    session.close().await;
}

#[tokio::test]
async fn what_a_test_leaves_running_is_gone_when_its_job_has_ended() {
    // The project is put back right after the job, so nothing may write to it any more.
    let world = Files::with_tests(
        r#"
import subprocess
import shop.cart

def test_writers():
    for number in range(8):
        subprocess.Popen(["sh", "-c", f"while :; do echo {number} > written-{number}; done"])
"#,
    )
    .world();
    let session = world.start().await;
    for _ in 0..10 {
        assert!(failed(&run(&session, 0, &["test_writers"]).await).is_empty());
        for number in 0..8 {
            let _ = fs::remove_file(world.sandbox.root().join(format!("written-{number}")));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        for number in 0..8 {
            let file = world.sandbox.root().join(format!("written-{number}"));
            assert!(!file.exists(), "{} is still written", file.display());
        }
    }
    session.close().await;
}

#[tokio::test]
async fn parallel_jobs_have_their_own_output_folders_and_working_directory() {
    let files = Files::with_tests(
        r#"
import os, tempfile
import pytest
import shop.cart

@pytest.mark.parametrize("letter", "abcd")
def test_own(letter, capfd, tmp_path, tmp_path_factory):
    assert os.path.exists("pyproject.toml"), "another test changed the working directory"
    folder = tempfile.mkdtemp()
    os.chdir(folder)
    for _ in range(300):
        os.write(1, letter.encode() * 1000)
    assert capfd.readouterr().out == letter * 300_000
    assert os.read(0, 1) == b"", "stdin is empty"
    places = [folder, str(tmp_path_factory.getbasetemp())]
    for place in places:
        assert "/s-" in place and "/j" in place, place
    assert False, "places " + " ".join(places)
"#,
    );
    files.write(
        "pyproject.toml",
        "[tool.pytest.ini_options]\naddopts = \"--basetemp=shared\"\n",
    );
    let world = files.world();
    let session = world.start().await;
    let (a, b, c, d) = tokio::join!(
        run(&session, 0, &["test_own[a]"]),
        run(&session, 0, &["test_own[b]"]),
        run(&session, 0, &["test_own[c]"]),
        run(&session, 0, &["test_own[d]"]),
    );
    let mut places = Vec::new();
    for result in [a, b, c, d] {
        let message = &result.tests[0].message;
        let (_, found) = message
            .split_once("AssertionError: places ")
            .unwrap_or_else(|| panic!("{message}"));
        let line = found.lines().next().unwrap();
        places.extend(line.split(' ').map(PathBuf::from));
    }
    assert_eq!(places.len(), 8);
    for place in &places {
        assert_eq!(places.iter().filter(|p| *p == place).count(), 1);
        assert!(!place.exists(), "deleted after the job");
    }
    session.close().await;
}

#[tokio::test]
async fn folder_for_temporary_files_of_the_project_is_not_emptied() {
    // pytest deletes everything in it when the project asks for it while loading.
    let files = Files::basic();
    let outside = files.write("../outside/keep.txt", "keep");
    files.write(
        "pyproject.toml",
        &format!(
            "[tool.pytest.ini_options]\naddopts = \"--basetemp={}\"\n",
            files.repo.with_file_name("outside").display()
        ),
    );
    files.write(
        "conftest.py",
        "def pytest_sessionstart(session):\n    session.config._tmp_path_factory.getbasetemp()\n",
    );
    let world = files.world();
    world.start().await.close().await;
    assert_eq!(fs::read_to_string(outside).unwrap(), "keep");
}

#[tokio::test]
async fn parallel_jobs_do_not_share_the_file_that_catches_output() {
    let world = Files::with_tests(
        r#"
import os, time
import pytest
import shop.cart

@pytest.mark.parametrize("me, other", ["ab", "ba"])
def test_position(me, other):
    os.write(1, b"x" * 100)
    open(me, "w").close()
    # Until the other job has written too.
    until = time.monotonic() + 20
    while not os.path.exists(other) and time.monotonic() < until:
        time.sleep(0.005)
    assert os.lseek(1, 0, os.SEEK_CUR) == 100
"#,
    )
    .world();
    let session = world.start().await;
    let (a, b) = tokio::join!(
        run(&session, 0, &["test_position[a-b]"]),
        run(&session, 0, &["test_position[b-a]"]),
    );
    for result in [a, b] {
        assert_eq!(failed(&result), [""; 0], "{result:#?}");
    }
    session.close().await;
}

#[tokio::test]
async fn threads_started_by_a_test_count_for_it() {
    let world = Files::with_tests(
        r#"
import threading
from shop.cart import Cart
def test_thread():
    thread = threading.Thread(target=Cart().total)
    thread.start()
    thread.join()
def test_other():
    pass
"#,
    )
    .world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    let total = world.ids_in("Cart.total")[0];
    assert!(test(&result, "test_thread").reached.contains(&total));
    assert!(test(&result, "test_other").reached.is_empty());
    session.close().await;
}

#[tokio::test]
async fn tracebacks_show_the_original_lines_and_no_bytecode_is_kept() {
    let files = Files::with_tests(
        r#"
import sys, traceback
from shop.cart import Cart
def test_lines():
    cart = Cart()
    cart.add("pen", "two")
    try:
        cart.tax()
    except TypeError as error:
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__)]
    assert lines[1:] == [LINES]
    assert Cart.total.__code__.co_firstlineno == FIRST
"#,
    );
    let line_of = |text: &str| 1 + CART.lines().position(|l| l.contains(text)).unwrap();
    let path = files.repo.join("tests/test_cart.py");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace(
            "LINES",
            &format!("{}, {}", line_of("self.total()"), line_of("result + price")),
        )
        .replace("FIRST", &line_of("def total").to_string());
    fs::write(&path, text).unwrap();
    let world = files.world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    session.close().await;
    assert!(!world.sandboxed("shop/__pycache__").exists());
}

#[tokio::test]
async fn peak_is_that_of_the_job_itself() {
    let world = Files::with_tests(
        "import shop.cart\ndef test_large():\n    assert len(bytearray(b'x') * 200_000_000)\ndef test_small():\n    pass\n",
    )
    .world();
    let session = world.start().await;
    let large = run(&session, 0, &["test_large"]).await.peak_bytes;
    let small = run(&session, 0, &["test_small"]).await.peak_bytes;
    assert!(large > small + 150_000_000, "{large} {small}");
    session.close().await;
}

#[tokio::test]
async fn ids_reached_during_collection_count_as_loading() {
    let files = Files::with_tests(
        r#"
import pytest
from shop.cart import one, two

VALUE = one()

def test_value():
    assert VALUE == 3

@pytest.mark.parametrize("value", [two()])
def test_parameter(value):
    assert value == 7
"#,
    );
    files.write(
        "shop/cart.py",
        "def one():\n    return 1 + 2\n\n\ndef two():\n    return 3 + 4\n",
    );
    let world = files.world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    for function in ["one", "two"] {
        let ids = world.ids_in(function);
        assert!(
            contains_all(&result.loading, &ids),
            "{function} {result:#?}"
        );
        for test in &result.tests {
            assert!(contains_none(&test.reached, &ids), "{test:?}");
        }
    }
    session.close().await;
}

#[tokio::test]
async fn process_with_an_environment_from_loading_uses_the_mutant_of_the_job() {
    let world = Files::with_tests(&format!(
        "{STARTS_PYTHON}
import os
ENV = {{**os.environ, 'EXTRA': '1'}}

def test_total():
    assert total(env=ENV) == 2

def test_own_group():
    assert total(env=ENV, start_new_session=True) == 2

def test_out_of_sight():
    # The shell that starts it has a group of its own, and Python gets one more.
    code = f'import subprocess, sys; subprocess.run([sys.executable, \"-c\", {{CODE!r}}], start_new_session=True)'
    subprocess.run([sys.executable, '-c', code], env=ENV, start_new_session=True, check=True)
"
    ))
    .world();
    let session = world.start().await;
    for name in ["test_total", "test_own_group"] {
        let result = run(&session, 0, &[name]).await;
        assert!(
            result.tests[0].passed && !result.lost_process,
            "{result:#?}"
        );
        let reached = &result.tests[0].reached;
        assert!(contains_all(reached, &world.ids_in("Cart.total")), "{name}");
        let result = run(&session, world.total_mutant(), &[name]).await;
        assert_eq!(failed(&result), [name]);
    }
    let out_of_sight = &["test_out_of_sight"];
    let result = run(&session, world.total_mutant(), out_of_sight).await;
    assert!(result.lost_process);
    // Without a mutant there is nothing that it could have missed.
    assert!(!run(&session, 0, out_of_sight).await.lost_process);
    assert!(!run(&session, 0, &["test_other"]).await.lost_process);
    session.close().await;
}

#[tokio::test]
async fn helper_process_from_loading_is_noticed() {
    let world = Files::with_tests(
        r#"
import subprocess, sys

CODE = """
import sys
from shop.cart import Cart
for line in sys.stdin:
    cart = Cart()
    cart.add("pen", 2)
    print(cart.total(), flush=True)
"""
HELPER = subprocess.Popen(
    [sys.executable, "-c", CODE], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
)

def test_helper():
    HELPER.stdin.write("go\n")
    HELPER.stdin.flush()
    assert HELPER.stdout.readline() == "2\n"
"#,
    )
    .world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    assert_eq!(failed(&result), [""; 0], "{result:#?}");
    assert!(contains_all(&result.loading, &world.ids_in("Cart.total")));
    assert!(
        !result.lost_process,
        "the helper has no mutant and needs none"
    );
    let total = world.total_mutant();
    let result = run(&session, total, &[]).await;
    assert!(
        result.lost_process,
        "the helper does not know the mutant of the job"
    );
    session.close().await;

    // A session that starts with the mutant gives it to the helper too.
    let session = world.start_with(total).await;
    let result = run(&session, total, &[]).await;
    assert_eq!(failed(&result), ["test_helper"]);
    assert!(!result.lost_process, "the helper has the right mutant");
    assert!(run(&session, 0, &[]).await.lost_process);
    session.close().await;
}

#[tokio::test]
async fn process_that_ended_while_loading_is_not_lost() {
    let world = Files::with_tests(&format!(
        "{STARTS_PYTHON}
VALUE = total()
LEFT = subprocess.Popen([sys.executable, '-c', CODE], stdout=subprocess.DEVNULL)
# Ended, but nobody has asked for its exit code.
import os
os.waitid(os.P_PID, LEFT.pid, os.WEXITED | os.WNOWAIT)
"
    ))
    .world();
    let session = world.start().await;
    let result = run(&session, 0, &["test_other"]).await;
    assert!(!result.lost_process);
    assert!(contains_all(&result.loading, &world.ids_in("Cart.total")));
    session.close().await;
}

#[tokio::test]
async fn subtests_do_not_decide_for_the_whole_test() {
    let world = Files::with_tests(
        r#"
import unittest
import pytest
from shop.cart import Cart

def test_skips_one(subtests):
    Cart().total()
    with subtests.test("skipped"):
        pytest.skip()
    with subtests.test("fine"):
        pass

def test_fails_one(subtests):
    Cart().total()
    with subtests.test("skipped"):
        pytest.skip()
    with subtests.test("broken"):
        assert False, "subtest is broken"

class TestCase(unittest.TestCase):
    def test_skips(self):
        Cart().total()
        for number in range(2):
            with self.subTest(number=number):
                if number == 0:
                    self.skipTest("not this one")

    def test_fails(self):
        Cart().total()
        for number in range(2):
            with self.subTest(number=number):
                self.assertEqual(number, 0, "subtest is broken")
"#,
    )
    .world();
    let session = world.start().await;
    let result = run(&session, 0, &[]).await;
    let mut names = failed(&result);
    names.sort();
    assert_eq!(names, ["test_fails", "test_fails_one"], "{result:#?}");
    let total = world.ids_in("Cart.total")[0];
    for test in &result.tests {
        assert!(test.reached.contains(&total), "{test:?}");
        assert_eq!(test.passed, !test.message.contains("subtest is broken"));
    }
    session.close().await;
}

#[tokio::test]
async fn output_streams_held_by_the_project_stay_open() {
    let files = Files::with_tests(
        r#"
import os
from shop.cart import LOG, show

def test_streams(capsys):
    show("text")
    LOG.warning("logged")
    print("printed")
    assert capsys.readouterr().out == "printed\n"
    assert os.lseek(1, 0, os.SEEK_CUR) == len("text\nlogged\n")
"#,
    );
    files.write(
        "shop/cart.py",
        r#"
import logging
import sys

LOG = logging.getLogger("shop")
LOG.addHandler(logging.StreamHandler(sys.stdout))
logging.raiseExceptions = True

def show(value, out=sys.stdout):
    print(value, file=out)
"#,
    );
    let world = files.world();
    let session = world.start().await;
    for _ in 0..2 {
        let result = run(&session, 0, &[]).await;
        assert_eq!(failed(&result), [""; 0], "{result:#?}");
    }
    session.close().await;
}

#[tokio::test]
async fn reach_of_fixtures_requested_by_fixtures_counts() {
    let world = Files::with_tests(
        r#"
import pytest
from shop.cart import Cart

@pytest.fixture(scope="session")
def inner():
    return Cart().total()

@pytest.fixture(scope="session")
def outer(request):
    return request.getfixturevalue("inner")

def test_inner(inner):
    pass

def test_both(inner, outer):
    pass

def test_outer(outer):
    pass

def test_neither():
    pass
"#,
    )
    .world();
    let session = world.start().await;
    let names = ["test_inner", "test_both", "test_outer", "test_neither"];
    let result = run(&session, 0, &names).await;
    let total = world.ids_in("Cart.total")[0];
    for name in &names[..3] {
        assert!(test(&result, name).reached.contains(&total), "{name}");
    }
    assert!(test(&result, "test_neither").reached.is_empty());
    session.close().await;
}

#[tokio::test]
async fn settings_of_the_project_do_not_stop_pytest() {
    let cases = [
        ("no xdist", "addopts = '-p no:xdist'"),
        ("no cov", "addopts = '-p no:cov -p no:pytest_cov'"),
        ("workers", "addopts = '-n 2 --dist loadfile'"),
        ("coverage", "addopts = '--cov=shop --cov-fail-under=100'"),
        ("last failed", "addopts = '--lf --lfnf=none'"),
        ("order", "addopts = '--ff --nf'"),
        ("stepwise", "addopts = '--sw --sw-skip'"),
        ("clear", "addopts = '--cache-clear'"),
        ("last seed", "addopts = '--randomly-seed=last'"),
        (
            "strict",
            "addopts = '--strict-config'\ncache_dir = 'own-cache'\nfilterwarnings = ['error']",
        ),
        ("no cache", "addopts = '-p no:cacheprovider'"),
    ];
    let checks = cases.map(|(name, settings)| Box::pin(check_settings(name, settings)));
    let problems = join_all(checks.into()).await.concat();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

async fn check_settings(name: &str, settings: &str) -> Vec<String> {
    let files = Files::basic();
    files.write(
        "pyproject.toml",
        &format!(
            "[tool.pytest.ini_options]\nasyncio_default_fixture_loop_scope = 'function'\n{settings}\n"
        ),
    );
    let world = files.world();
    let mut problems = Vec::new();
    match world.try_start(0, CancellationToken::new()).await {
        Ok(session) => {
            let result = run(&session, 0, &[]).await;
            if result.tests.len() != 5 || !failed(&result).is_empty() {
                problems.push(format!("{name}: {result:#?}"));
            }
            session.close().await;
        }
        Err(error) => {
            let text = error.to_string();
            let start: Vec<&str> = text.lines().take(4).collect();
            problems.push(format!("{name}: {}", start.join(" | ")));
        }
    }
    for left in [".pytest_cache", "own-cache", ".coverage"] {
        if world.sandboxed(left).exists() {
            problems.push(format!("{name}: wrote {left}"));
        }
    }
    problems
}

#[tokio::test]
async fn cache_fixture_works_and_is_not_shared_by_jobs() {
    let world = Files::with_tests(
        r#"
import shop.cart
def test_cache(cache):
    assert cache.get("shop/value", None) is None
    cache.set("shop/value", 1)
    assert cache.get("shop/value", None) == 1
"#,
    )
    .world();
    let session = world.start().await;
    for _ in 0..2 {
        let result = run(&session, 0, &[]).await;
        assert_eq!(failed(&result), [""; 0], "{result:#?}");
    }
    session.close().await;
}

/// Ways to start Python that leave out what Chaos needs to send it to the sandbox.
const ESCAPES: &str = r##"
import os, pathlib, shutil, subprocess, sys
import pytest
import shop.cart

def start(*arguments, **options):
    subprocess.run([sys.executable, *arguments], check=True, **options)

def test_empty():
    start("-c", "pass", env={})

def test_replaced():
    start("-c", "pass", env={**os.environ, "PYTHONPATH": "/nowhere"})

def test_cleared(monkeypatch):
    monkeypatch.delenv("PYTHONPATH")
    start("-c", "pass")

@pytest.mark.parametrize("option", ["-I", "-E", "-S", "-bE", "-Wdefault"])
def test_option(option):
    start("-X", "utf8", option, "-c", "pass")

def test_spawn():
    pid = os.posix_spawn(sys.executable, [sys.executable, "-c", "pass"], {})
    os.waitpid(pid, 0)

def test_exec():
    pid = os.fork()
    if pid == 0:
        os.execve(sys.executable, [sys.executable, "-c", "pass"], {})
    os.waitpid(pid, 0)

def test_script(tmp_path):
    script = tmp_path / "tool"
    script.write_text(f"#!{sys.executable}\npass\n")
    script.chmod(0o755)
    subprocess.run([script], env={}, check=True)

def shell(command, **options):
    subprocess.run(command, shell=True, check=True, **options)

def test_shell_variables():
    shell(f"{sys.executable} -c pass", env={"PATH": os.environ["PATH"]})

def test_shell_path():
    shell(f"PYTHONPATH=lib {sys.executable} -c pass")

def test_shell_option():
    shell(f"cd / && {sys.executable} -X utf8 -I -c pass")

def test_shell_in_shell():
    shell(f'sh -c "{sys.executable} -I -c pass"')

def test_shell_empty():
    shell(f"env -i {sys.executable} -c pass")

def test_shell_command(tmp_path):
    script = tmp_path / "tool"
    script.write_text(f"#!{sys.executable} -I\npass\n")
    script.chmod(0o755)
    shell(f"{script} --version")

def test_shell_script(tmp_path):
    script = tmp_path / "run.sh"
    script.write_text(f"{sys.executable} -c pass\n")
    subprocess.run(["sh", script], env={}, check=True)

def test_env_program():
    subprocess.run(["env", "-i", sys.executable, "-c", "pass"], check=True)

@pytest.mark.parametrize("runner", ["make", "just", "uv"])
def test_runner(runner, tmp_path):
    # Any program with this name, since not all of them are on every machine.
    program = tmp_path / runner
    shutil.copy(shutil.which("true"), program)
    subprocess.run([program, "run", "test"], env={"PATH": os.environ["PATH"]}, check=True)

def test_xargs():
    command = ["xargs", sys.executable, "-c", "pass"]
    subprocess.run(command, env={"PATH": os.environ["PATH"]}, stdin=subprocess.DEVNULL, check=True)

def test_usual_runners(tmp_path):
    program = tmp_path / "make"
    shutil.copy(shutil.which("true"), program)
    subprocess.run([program, "test"], check=True)
    subprocess.run(["xargs", sys.executable, "-c", "pass"], stdin=subprocess.DEVNULL, check=True)
    subprocess.run(["xargs", "true"], env={"PATH": os.environ["PATH"]}, stdin=subprocess.DEVNULL, check=True)

def test_system():
    assert os.system(f"{sys.executable} -I -c pass") == 0

def test_nested():
    start("-c", "import subprocess, sys; subprocess.run([sys.executable, '-I', '-c', 'pass'])")

def test_usual_shell(tmp_path):
    shell(f"{sys.executable} -c pass")
    assert os.system(f"{sys.executable} -c pass") == 0
    assert os.system(b"true") == 0
    for options in ({}, {"env": {"PATH": os.environ["PATH"]}}):
        shell("git --version && echo $PYTHONPATH", **options)
    shell("PYTHONPATH=lib git --version; env -i true")
    start("-c", "import os, subprocess, sys; subprocess.run([sys.executable, '-c', 'pass'])")

def test_usual():
    start("-c", "pass")
    start("-c", "pass", "-I", env={**os.environ, "EXTRA": "1"})
    subprocess.run(["true"], env={}, check=True)
    subprocess.run([pathlib.Path("/bin/sh"), b"-c", "true"], env={b"A": b"1"}, check=True)
    with pytest.raises(OSError):
        subprocess.run(["does-not-exist"], env={})
    with pytest.raises(TypeError):
        subprocess.run([1, 2], env={})
"##;

async fn lost_tests(world: &World) -> Vec<String> {
    let session = world.start().await;
    let mut lost = Vec::new();
    for ids in session.tests().chunks(4) {
        let jobs = ids.iter().map(|id| {
            let job = Job {
                active: 0,
                tests: vec![id.clone()],
                stop_at_first_failure: false,
            };
            Box::pin(session.run(job, CancellationToken::new()))
        });
        for (id, end) in ids.iter().zip(join_all(jobs.collect()).await) {
            let JobEnd::Done(result) = end else {
                panic!("{id} has no result: {end:?}");
            };
            assert!(result.tests[0].passed, "{result:#?}");
            if result.lost_process {
                lost.push(id.rsplit("::").next().unwrap().to_string());
            }
        }
    }
    session.close().await;
    lost.sort();
    lost
}

#[tokio::test]
async fn python_that_can_load_the_original_file_is_noticed() {
    for install in [install_path_file, install_mapping_finder] {
        let (files, python) = with_environment(install);
        files.write("tests/test_cart.py", ESCAPES);
        let world = files.world_for("src/shop/cart.py", python);
        assert_eq!(
            lost_tests(&world).await,
            [
                "test_cleared",
                "test_empty",
                "test_env_program",
                "test_exec",
                "test_nested",
                "test_option[-E]",
                "test_option[-I]",
                "test_option[-S]",
                "test_option[-bE]",
                "test_replaced",
                "test_runner[just]",
                "test_runner[make]",
                "test_runner[uv]",
                "test_script",
                "test_shell_command",
                "test_shell_empty",
                "test_shell_in_shell",
                "test_shell_option",
                "test_shell_path",
                "test_shell_script",
                "test_shell_variables",
                "test_spawn",
                "test_system",
                "test_xargs",
            ]
        );
    }
}

#[tokio::test]
async fn isolated_python_is_fine_when_the_original_cannot_be_imported() {
    let world = Files::with_tests(ESCAPES).world();
    assert_eq!(lost_tests(&world).await, [""; 0]);
}

#[tokio::test]
async fn closing_lets_the_project_clean_up() {
    let files = Files::basic();
    files.write(
        "conftest.py",
        r#"
import atexit, os, subprocess

def note(text):
    with open("log", "a") as file:
        print(text, file=file)

def pytest_sessionstart(session):
    session.server = subprocess.Popen(["sleep", "600"], start_new_session=True)
    left = subprocess.Popen(["sleep", "600"], start_new_session=True)
    note(f"{session.server.pid} {left.pid}")
    atexit.register(note, "atexit")

def pytest_sessionfinish(session):
    session.server.terminate()
    note(f"finish {session.server.wait()}")

def pytest_unconfigure():
    note("unconfigure")
"#,
    );
    let world = files.world();
    let session = world.start().await;
    run(&session, 0, &[]).await;
    session.close().await;
    let log = fs::read_to_string(world.sandboxed("log")).unwrap();
    let (pids, rest) = log.split_once('\n').unwrap();
    assert_eq!(rest, "finish -15\nunconfigure\natexit\n");
    wait_until_gone(&numbers(pids)).await;
}

#[tokio::test]
async fn clean_up_that_hangs_is_cut_off() {
    let files = Files::basic();
    files.write(
        "conftest.py",
        r#"
import os, threading
def pytest_sessionfinish():
    with open("pid", "w") as file:
        file.write(str(os.getpid()))
    threading.Event().wait()
"#,
    );
    let world = files.world();
    let session = world.start().await;
    let began = Instant::now();
    session.close().await;
    assert!(began.elapsed() >= Duration::from_secs(4), "it gets time");
    let pid = fs::read_to_string(world.sandboxed("pid")).unwrap();
    assert!(!alive(pid.parse().unwrap()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_can_start_at_the_same_moment() {
    for _ in 0..5 {
        let world = std::sync::Arc::new(Files::basic().world());
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(4));
        let mut starts = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let (world, barrier) = (world.clone(), barrier.clone());
            starts.spawn(async move {
                barrier.wait().await;
                let session = world.try_start(0, CancellationToken::new()).await;
                let session = session.map_err(|error| error.to_string())?;
                let result = run(&session, 0, &["test_total"]).await;
                session.close().await;
                Ok::<_, String>(result.tests[0].passed && result.loaded[0].token.is_some())
            });
        }
        while let Some(result) = starts.join_next().await {
            assert_eq!(result.unwrap(), Ok(true));
        }
    }
}

#[tokio::test]
async fn unreadable_message_is_named_in_the_error() {
    let files = Files::basic();
    files.write(
        "conftest.py",
        "import chaos_plugin\nchaos_plugin._connection.socket.sendall(b'nonsense\\n')\n",
    );
    let world = files.world();
    let Err(error) = world.try_start(0, CancellationToken::new()).await else {
        panic!("an error is expected");
    };
    let text = error.to_string();
    assert!(text.contains("line 1 column"), "{text}");
}

/// Not a check but a measurement.
#[tokio::test]
#[ignore = "measures the cost of a job"]
async fn cost_of_200_small_jobs() {
    let world = Files::basic().world();
    let session = world.start().await;
    for side_by_side in [1, 4] {
        let began = Instant::now();
        for _ in 0..200 / side_by_side {
            let mut jobs = Vec::new();
            for _ in 0..side_by_side {
                jobs.push(Box::pin(run(&session, 0, &["test_add"])));
            }
            for result in join_all(jobs).await {
                assert!(result.tests[0].passed);
            }
        }
        println!("200 jobs, {side_by_side} at a time: {:?}", began.elapsed());
    }
    session.close().await;
}

// --- Sessions forked from a waiting process --------------------------------------------

impl World {
    /// A waiting process with the modules that a session with nothing active imported.
    async fn warm(&self) -> Warm {
        let usual = self.start().await;
        let modules = usual
            .imported_modules()
            .expect("a session notes its modules");
        // It can hold values from a `.env` file, and goes once it is read.
        assert!(usual.imported_modules().is_none());
        usual.close().await;
        let stop = CancellationToken::new();
        let (p, s, i) = (&self.project, &self.sandbox, &self.instrumented);
        match Warm::start(p, s, i, &modules, stop, |_| {}).await {
            Ok(WarmStart::Ready(warm)) => *warm,
            Ok(WarmStart::Unusable(why)) => panic!("unusable: {why}"),
            Ok(WarmStart::Failed(why)) => panic!("failed: {why}"),
            Ok(WarmStart::Stopped) => panic!("stopped"),
            Err(error) => panic!("{error}"),
        }
    }

    async fn fork(&self, warm: &Warm, active: u32) -> Session {
        let (p, s, i) = (&self.project, &self.sandbox, &self.instrumented);
        let files = [PathBuf::from("tests")];
        let stop = CancellationToken::new();
        match Session::fork_and_tell(warm, p, s, i, (&files, active), stop, |_| {}).await {
            Ok(session) => session,
            Err(error) => panic!("{error}"),
        }
    }
}

/// What a result says about the code, without times.
#[cfg(target_os = "linux")]
fn reach(result: &JobResult) -> Vec<(String, bool, Vec<u32>)> {
    let tests = result.tests.iter();
    let mut all: Vec<_> = tests
        .map(|t| (t.id.clone(), t.passed, t.reached.clone()))
        .collect();
    all.push(("loading".to_string(), true, result.loading.clone()));
    all
}

#[cfg(target_os = "linux")]
fn parent_of(pid: i32) -> i32 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    fields[1].parse().unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn session_forked_from_a_waiting_process_gives_the_same_results() {
    let world = Files::basic().world();
    let constant = world.ids_in("<module>")[0];
    let usual = world.start().await;
    let expected = reach(&run(&usual, 0, &[]).await);
    usual.close().await;

    let warm = world.warm().await;
    let session = world.fork(&warm, 0).await;
    assert_eq!(parent_of(session.pytest()), warm.pid(), "it was forked");
    assert_eq!(reach(&run(&session, 0, &[]).await), expected);
    let first = session.pytest();
    session.close().await;
    wait_until_gone(&[first]).await;

    // A mutant that works while the project loads is switched on in the forked session.
    let session = world.fork(&warm, constant).await;
    assert_eq!(failed(&run(&session, constant, &[]).await), ["test_tax"]);
    session.close().await;
    let pid = warm.pid();
    warm.close_or_stop(&CancellationToken::new()).await.unwrap();
    assert!(!alive(pid));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn killed_forked_session_leaves_nothing_running() {
    let world = Files::with_tests(ENDLESS).world();
    let warm = world.warm().await;
    let session = world.fork(&warm, 0).await;
    let path = world.sandboxed("pids");
    let (end, pids) = tokio::join!(end_of(&session, 0, &["test_endless"]), async {
        let pids = numbers(&wait_for_file(&path).await);
        // SAFETY: a plain system call on a process this test has started.
        unsafe { libc::kill(pids[0], libc::SIGKILL) };
        pids
    });
    assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
    session.close().await;
    assert!(alive(warm.pid()), "the waiting process stays");
    assert!(!pids[2..].iter().any(|&pid| alive(pid)));
    wait_until_gone(&pids).await;
    warm.close_or_stop(&CancellationToken::new()).await.unwrap();
}

/// The session ends with it, and that says nothing about the project.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn session_whose_waiting_process_is_killed_at_the_start_is_not_forked() {
    let world = Files::basic().world();
    let warm = world.warm().await;
    let (files, stop) = ([PathBuf::from("tests")], CancellationToken::new());
    let start = (&files[..], 0);
    let (project, sandbox, file) = (&world.project, &world.sandbox, &world.instrumented);
    // SAFETY: a plain system call on a process this test has started.
    let kill = |_| assert_eq!(unsafe { libc::kill(warm.pid(), libc::SIGKILL) }, 0);
    let forked = Session::fork_and_tell(&warm, project, sandbox, file, start, stop, kill).await;
    match forked {
        Err(SessionError::NotForked(_)) => {}
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("a session that starts ends with its waiting process"),
    }
    let _ = warm.close_or_stop(&CancellationToken::new()).await;
}

/// Only the waiting process can say how a session forked from it ended, and here it is held by
/// SIGSTOP at that moment.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn signal_that_the_waiting_process_tells_late_or_never_is_not_lost() {
    for late in [true, false] {
        let world = Files::basic().world();
        let warm = world.warm().await;
        let (files, stop) = ([PathBuf::from("tests")], CancellationToken::new());
        let (project, sandbox, file) = (&world.project, &world.sandbox, &world.instrumented);
        let waiting = warm.pid();
        // SAFETY: plain system calls on processes this test has started.
        let kill = |pid| unsafe {
            assert_eq!(libc::kill(waiting, libc::SIGSTOP), 0);
            assert_eq!(libc::kill(pid, libc::SIGKILL), 0);
        };
        let go_on = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            if late {
                // SAFETY: as above.
                unsafe { libc::kill(waiting, libc::SIGCONT) };
            }
        });
        let start = (&files[..], 0);
        let forked = Session::fork_and_tell(&warm, project, sandbox, file, start, stop, kill);
        let forked = tokio::time::timeout(Duration::from_secs(20), forked).await;
        match forked.expect("it waits for a process that does not react") {
            Err(SessionError::Ended { signal, .. }) if late => {
                assert_eq!(signal, Some(Signal::Number(libc::SIGKILL)));
            }
            Err(SessionError::NotForked(_)) if !late => {}
            Err(other) => panic!("{late}: {other:?}"),
            Ok(_) => panic!("it was killed"),
        }
        go_on.join().unwrap();
        warm.close_or_stop(&CancellationToken::new()).await.unwrap();
        assert!(!alive(waiting));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn waiting_process_that_does_not_react_forks_nothing() {
    let world = Files::basic().world();
    let warm = world.warm().await;
    // SAFETY: a plain system call on a process this test has started.
    assert_eq!(unsafe { libc::kill(warm.pid(), libc::SIGSTOP) }, 0);
    let (files, stop) = ([PathBuf::from("tests")], CancellationToken::new());
    let (project, sandbox, file) = (&world.project, &world.sandbox, &world.instrumented);
    let forked = Session::fork_and_tell(&warm, project, sandbox, file, (&files, 0), stop, |_| {
        panic!("nothing was forked")
    });
    let forked = tokio::time::timeout(Duration::from_secs(20), forked).await;
    match forked.expect("it waits for a process that does not react") {
        Err(SessionError::NotForked(_)) => {}
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("nothing can fork it"),
    }
    let _ = warm.close_or_stop(&CancellationToken::new()).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn forked_process_of_a_killed_forked_session_is_ended() {
    // Forked and not started anew, it has the environment of the waiting process, and
    // nobody is left that knows it.
    let world = Files::with_tests(
        r#"
import os, threading, time
import shop.cart

def test_endless():
    read, write = os.pipe()
    if os.fork() == 0:
        os.setsid()
        if os.fork() == 0:
            os.write(write, str(os.getpid()).encode())
            time.sleep(600)
        os._exit(0)
    os.wait()
    with open("pids.new", "w") as file:
        print(os.getppid(), os.read(read, 20).decode(), file=file)
    os.rename("pids.new", "pids")
    threading.Event().wait()
"#,
    )
    .world();
    let warm = world.warm().await;
    let session = world.fork(&warm, 0).await;
    let path = world.sandboxed("pids");
    let (end, pids) = tokio::join!(end_of(&session, 0, &["test_endless"]), async {
        let pids = numbers(&wait_for_file(&path).await);
        // SAFETY: a plain system call on a process this test has started.
        unsafe { libc::kill(pids[0], libc::SIGKILL) };
        pids
    });
    assert!(matches!(end, JobEnd::Failed { .. }), "{end:?}");
    session.close().await;
    assert!(
        !alive(pids[1]),
        "the forked process is ended with the session"
    );
    warm.close_or_stop(&CancellationToken::new()).await.unwrap();
}

#[tokio::test]
async fn dropped_waiting_process_leaves_nothing_running() {
    let world = Files::basic().world();
    let warm = world.warm().await;
    let session = world.fork(&warm, 0).await;
    let pids = [warm.pid(), session.pytest()];
    drop(session);
    drop(warm);
    wait_until_gone(&pids).await;
}

/// Runs futures side by side, in the order of the list.
async fn join_all<F: Future + Unpin>(mut running: Vec<F>) -> Vec<F::Output> {
    let mut done: Vec<Option<F::Output>> = running.iter().map(|_| None).collect();
    std::future::poll_fn(move |context| {
        for (future, slot) in running.iter_mut().zip(&mut done) {
            if slot.is_none()
                && let std::task::Poll::Ready(value) = std::pin::Pin::new(future).poll(context)
            {
                *slot = Some(value);
            }
        }
        if done.iter().all(Option::is_some) {
            std::task::Poll::Ready(done.iter_mut().filter_map(Option::take).collect())
        } else {
            std::task::Poll::Pending
        }
    })
    .await
}

#[tokio::test]
async fn a_test_that_crashes_leaves_no_dump() {
    let files = Files::with_tests(
        "import resource\n\
         from shop.cart import Cart\n\n\
         def test_limit():\n    \
             Cart()\n    \
             import sys\n    \
             allowed = 1 if sys.platform == 'linux' else 0\n    \
             assert resource.getrlimit(resource.RLIMIT_CORE)[0] == allowed\n",
    );
    let world = files.world();
    let session = world.start().await;
    assert_eq!(failed(&run(&session, 0, &[]).await), [""; 0]);
    session.close().await;
}
