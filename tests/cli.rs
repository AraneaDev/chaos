//! Runs the real `chaos` binary against small projects with real pytest.

mod common;

use assert_cmd::cargo::cargo_bin_cmd;
use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const PRICE: &str = "\
def total(a, b):
    return a + b


def discount(amount):
    if amount > 100:
        return amount - 10
    return amount
";

const PRICE_TESTS: &str = "\
from price import discount, total


def test_total():
    assert total(1, 2) == 3


def test_discount():
    assert discount(200) == 190
    assert discount(50) == 50
";

struct Project {
    // Short on purpose: a socket path is limited to about 100 bytes on macOS.
    tmp: TempDir,
    repo: PathBuf,
}

impl Project {
    fn new() -> Project {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(base.join("cfg/chaos")).unwrap();
        fs::create_dir_all(base.join("cache")).unwrap();
        fs::write(
            base.join("cfg/chaos/config.toml"),
            format!(
                "allowed_folders = [{:?}]\nallow_project_commands = true\n",
                base.display().to_string()
            ),
        )
        .unwrap();
        let project = Project { tmp, repo };
        project.write(
            "chaos.toml",
            &format!("python = {:?}\n", common::python().display().to_string()),
        );
        project.write(
            "pyproject.toml",
            "[tool.pytest.ini_options]\npythonpath = [\".\"]\naddopts = \"-p no:randomly\"\n",
        );
        project
    }

    /// The usual `price.py` with tests that miss the boundary at 100.
    fn priced() -> Project {
        let project = Project::new();
        project.write("price.py", PRICE);
        project.write("tests/test_price.py", PRICE_TESTS);
        project
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn base(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    fn sandboxes(&self) -> usize {
        let folder = self.base().join("cache/chaos/sandboxes");
        let Ok(entries) = fs::read_dir(folder) else {
            return 0;
        };
        entries
            .filter(|e| e.as_ref().unwrap().path().is_dir())
            .count()
    }

    fn env(&self, cmd: &mut Command) {
        cmd.current_dir(&self.repo)
            .env("XDG_CONFIG_HOME", self.base().join("cfg"))
            .env("XDG_CACHE_HOME", self.base().join("cache"))
            .env_remove("VIRTUAL_ENV");
    }

    fn chaos(&self, args: &[&str]) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("chaos");
        cmd.args(args)
            .current_dir(&self.repo)
            .env("XDG_CONFIG_HOME", self.base().join("cfg"))
            .env("XDG_CACHE_HOME", self.base().join("cache"))
            .env_remove("VIRTUAL_ENV")
            .timeout(Duration::from_secs(120));
        cmd
    }

    /// A hash of every file and its place, to see that nothing was changed or added.
    fn fingerprint(&self) -> BTreeMap<PathBuf, u64> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, u64>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.insert(path.clone(), 0);
                    walk(&path, out);
                } else {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    fs::read(&path).unwrap().hash(&mut hasher);
                    out.insert(path, hasher.finish());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.repo, &mut out);
        out
    }
}

fn run(project: &Project, args: &[&str]) -> (i32, String, String) {
    let output = project.chaos(args).output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn audit_prints_survivors_and_exits_0() {
    let project = Project::priced();
    let (code, out, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("price.py   score "), "{out}");
    assert!(out.contains("Survived, worst first ("), "{out}");
    // The tests never use 100 itself.
    assert!(out.contains("amount > 100  ->  amount >= 100"), "{out}");
    assert!(
        out.contains("No test uses a value exactly on this limit."),
        "{out}"
    );
    assert!(out.contains("String mutations are off."), "{out}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn failing_tests_exit_1_and_name_them() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        &format!("{PRICE_TESTS}\n\ndef test_broken():\n    assert total(1, 1) == 3\n"),
    );
    let (code, out, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("test_broken"), "{err}");
    assert!(out.is_empty(), "{out}");
    assert_eq!(project.sandboxes(), 0);
}

/// `41 caught, 2 timed out, 10 survived, 2 not reached by any test`
fn counts_of(text: &str) -> Vec<u64> {
    let line = text.lines().nth(1).unwrap();
    line.split(',')
        .map(|part| part.trim().split(' ').next().unwrap().parse().unwrap())
        .collect()
}

#[test]
fn json_has_the_same_numbers() {
    let project = Project::priced();
    let (_, text, err) = run(&project, &["audit", "price.py", "--max-survivors", "1"]);
    let (code, json, err_json) = run(
        &project,
        &["audit", "price.py", "--max-survivors", "1", "--json"],
    );
    assert_eq!(code, 0, "{err} {err_json}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let number = |key: &str| json[key].as_u64().unwrap();
    assert_eq!(
        counts_of(&text),
        [
            number("killed"),
            number("timed_out"),
            number("survived"),
            number("not_reached")
        ]
    );
    assert!(
        text.contains(&format!("   score {}   ", number("score"))),
        "{text}"
    );
    assert!(
        text.contains(&format!("   {} mutants   ", number("mutants"))),
        "{text}"
    );
    // Only one survivor is shown, and the others are counted.
    let shown = json["survivors"].as_array().unwrap().len() as u64;
    assert_eq!(shown, 1);
    assert_eq!(number("survivors_hidden"), number("survived") - shown);
    assert!(
        text.contains(&format!("({shown} of {})", number("survived"))),
        "{text}"
    );
    assert_eq!(
        json["not_scored"]["total"].as_u64().unwrap() > 0,
        text.contains(" not scored: ")
    );
}

#[test]
fn project_is_unchanged_afterwards() {
    let project = Project::priced();
    let before = project.fingerprint();
    let (code, _, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(project.fingerprint(), before);
    // A failing audit leaves it alone too.
    project.write("tests/test_price.py", "def test_x():\n    assert False\n");
    let before = project.fingerprint();
    let (code, _, _) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1);
    assert_eq!(project.fingerprint(), before);
}

fn stop_with(signal: libc::c_int) {
    let project = Project::priced();
    // Slow enough to be stopped in the middle.
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(20)\n"),
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(["audit", "price.py"]);
    project.env(&mut command);
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "no sandbox appeared"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "ended before it was stopped"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Let pytest start, so there is something to stop.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        child.try_wait().unwrap().is_none(),
        "ended before it was stopped"
    );
    // SAFETY: the pid is that of the child that was just started.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), signal) };
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn ctrl_c_leaves_no_sandbox() {
    stop_with(libc::SIGINT);
}

#[test]
fn sigterm_leaves_no_sandbox() {
    stop_with(libc::SIGTERM);
}

#[test]
fn empty_file_has_no_score() {
    let project = Project::priced();
    project.write("empty.py", "");
    let (code, out, err) = run(&project, &["audit", "empty.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("empty.py   no score   0 mutants"), "{out}");
    assert!(
        out.contains("No score: there was nothing to test."),
        "{out}"
    );
    assert!(!out.contains("score 0"), "{out}");
}

#[test]
fn constants_only_file_gets_a_score() {
    let project = Project::priced();
    project.write("limits.py", "LIMIT = 10\nNAMES = [1, 2]\n");
    project.write(
        "tests/test_limits.py",
        "import limits\n\n\ndef test_limits():\n    assert limits.LIMIT == 10\n    assert limits.NAMES == [1, 2]\n",
    );
    let (code, out, err) = run(&project, &["audit", "limits.py"]);
    assert_eq!(code, 0, "{err}");
    let header = out.lines().next().unwrap();
    assert!(header.starts_with("limits.py   score "), "{out}");
    assert!(!header.contains("no score"), "{out}");
    assert!(!header.contains(" 0 mutants"), "{out}");
}

#[test]
fn file_that_no_test_loads_scores_zero() {
    let project = Project::priced();
    project.write("lonely.py", "def f(a):\n    return a + 1\n");
    let (code, out, err) = run(&project, &["audit", "lonely.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("lonely.py   score 0   "), "{out}");
    assert!(out.contains("No test loads this file."), "{out}");
    assert!(!out.contains("Nothing was caught"), "{out}");
}

#[test]
fn test_file_is_refused() {
    let project = Project::priced();
    project.write("conftest.py", "");
    for file in ["tests/test_price.py", "conftest.py"] {
        let (code, out, err) = run(&project, &["audit", file]);
        assert_eq!(code, 1, "{out}");
        assert!(err.contains("is a test file"), "{err}");
        assert!(out.is_empty(), "{out}");
    }
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn lines_limit_the_mutants() {
    let project = Project::priced();
    let (_, all, _) = run(&project, &["audit", "price.py", "--json"]);
    let (code, part, err) = run(&project, &["audit", "price.py", "--lines", "1-2", "--json"]);
    assert_eq!(code, 0, "{err}");
    let count = |text: &str| {
        let json: serde_json::Value = serde_json::from_str(text).unwrap();
        json["mutants"].as_u64().unwrap()
    };
    assert!(count(&part) > 0 && count(&part) < count(&all));
    let json: serde_json::Value = serde_json::from_str(&part).unwrap();
    assert_eq!(json["lines"]["to"], 2);
}

#[test]
fn bad_arguments_exit_1_with_a_message() {
    let project = Project::priced();
    let (code, _, err) = run(&project, &["audit", "price.py", "--lines", "9-2"]);
    assert_eq!(code, 1);
    assert!(err.contains("9 is after 2"), "{err}");
}

/// Starts an audit that is stopped as soon as its sandbox exists, and returns the child.
fn start_audit_in(project: &Project) -> std::process::Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(["audit", "price.py"]);
    project.env(&mut command);
    command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn signal_child(child: &std::process::Child, signal: libc::c_int) {
    // SAFETY: the pid is that of a child that is still waited for by the test.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), signal) };
}

#[test]
fn a_second_signal_says_it_is_still_cleaning_up() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(20)\n"),
    );
    let mut child = start_audit_in(&project);
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(began.elapsed() < Duration::from_secs(60), "no sandbox");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1500));
    // Two different signals do not merge into one.
    signal_child(&child, libc::SIGTERM);
    signal_child(&child, libc::SIGINT);
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{err}");
    assert!(err.contains("still cleaning up"), "{err}");
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn cancelling_during_setup_leaves_nothing() {
    let project = Project::priced();
    // Runs only if the audit got as far as pytest.
    let marker = project.base().join("pytest-ran");
    project.write(
        "conftest.py",
        &format!("open({:?}, 'w').close()\n", marker.display().to_string()),
    );
    let mut child = start_audit_in(&project);
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(began.elapsed() < Duration::from_secs(60), "no sandbox");
        std::thread::sleep(Duration::from_millis(1));
    }
    signal_child(&child, libc::SIGTERM);
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{err}");
    assert!(err.contains("cancelled"), "{err}");
    assert!(!marker.exists(), "pytest had started: the test is too slow");
    assert_eq!(project.sandboxes(), 0);
}
