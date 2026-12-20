//! What a run of tests gives, and which tests decide about a mutant.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// From how many digits on a number in an error is taken for a time, a port or a process.
const LONG_NUMBER: usize = 4;
/// How many files a note names.
const NAMES: usize = 10;
/// And how many characters of an error.
const WHY: usize = 300;

/// Which test. The same in every session of the same copy.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TestId {
    /// The vitest project, empty when there is only one without a name.
    pub project: String,
    /// Relative to `Project::copy_root`.
    pub file: PathBuf,
    /// Those of the groups around it and its own.
    pub names: Vec<String>,
    /// Which one it is of those with the same names, from 0.
    pub nth: u32,
    /// The id vitest gives it, from its place in the file. A name can have the time in it, so
    /// this is what it is chosen by when its file loads as it did before.
    pub task: String,
}

impl TestId {
    fn file_key(&self) -> (&str, &Path) {
        (&self.project, &self.file)
    }
}

impl fmt::Display for TestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.project.is_empty() {
            write!(f, "[{}] ", self.project)?;
        }
        write!(f, "{}", self.file.display())?;
        for name in &self.names {
            write!(f, " > {name}")?;
        }
        if self.nth > 0 {
            write!(f, " ({})", self.nth + 1)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// As vitest counts it, so also a test that is expected to fail and did.
    Passed,
    Failed,
    /// Skipped by the project or marked as todo. It says nothing about a mutant.
    Skipped,
    /// Its process ended before it did.
    Unfinished,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestResult {
    pub id: TestId,
    pub state: State,
    pub millis: u64,
    /// What vitest says about the failure, else empty.
    pub message: String,
    /// Ids of the mutants the test reached, also in its `beforeEach` and the like. Tests that
    /// ran at the same time share theirs. The ids in `TestFile::loading` come on top of these.
    #[serde(default)]
    pub reached: Vec<u32>,
}

/// What was measured for a test file as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestFile {
    pub project: String,
    /// As in `TestId`.
    pub file: PathBuf,
    /// Whether its project runs all files in one process, which keeps what they change.
    pub shared: bool,
    /// Ids reached outside of a test: while modules load, in hooks around a group, and in
    /// programs and worker threads that its tests start. Every test of the file counts as
    /// reaching them.
    pub loading: Vec<u32>,
    /// Of the instrumented files that were loaded. Empty when the audited file was not.
    pub tokens: Vec<String>,
    /// Loaded files with the name of the audited file, when that itself was not loaded.
    pub others: Vec<PathBuf>,
}

impl TestFile {
    fn key(&self) -> (&str, &Path) {
        (&self.project, &self.file)
    }
}

/// A failure that belongs to no test.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Failure {
    pub name: String,
    pub message: String,
    /// The test file that did not load, or where a hook around a group failed. `None` for an
    /// error that nothing caught.
    #[serde(default)]
    pub file: Option<PathBuf>,
}

impl Failure {
    /// Without long numbers, which can be a time or a port.
    pub(super) fn key(&self) -> (Option<PathBuf>, String, String) {
        let mut text = String::new();
        let mut digits = String::new();
        for c in self.message.chars().chain([' ']) {
            if c.is_ascii_digit() {
                digits.push(c);
                continue;
            }
            if digits.len() < LONG_NUMBER {
                text.push_str(&digits);
            }
            digits.clear();
            text.push(c);
        }
        (self.file.clone(), self.name.clone(), text)
    }
}

/// What the Node process of the session itself has loaded, for the config or a global setup of
/// the project. That happens once and comes before any test.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Outside {
    /// A mutant in here needs a session of its own, with `Options::active_from_start`.
    pub ids: Vec<u32>,
    pub tokens: Vec<String>,
}

/// The tests and files are in the order in which they ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct FirstRun {
    pub tests: Vec<TestResult>,
    pub files: Vec<TestFile>,
    /// Files and groups that fail, whatever their tests do.
    pub errors: Vec<Failure>,
    /// Errors that nothing caught.
    pub unhandled: Vec<Failure>,
    pub outside: Outside,
    /// Files with the name of the audited one that a test file loaded without loading that
    /// itself, such as a build of it.
    pub others: Vec<PathBuf>,
    /// Whether the project has a global setup. It runs once per session, so what a test
    /// changes in there (a row in a database, what a server remembers) is still there for the
    /// next mutant. A kill has to be seen again in a fresh session.
    #[serde(rename = "globalSetup")]
    pub global_setup: bool,
    /// What was left out and what to know about the project, one or two sentences each.
    pub notes: Vec<String>,
    /// Files that ran only to see whether they use the audited file, or because they share a
    /// process with others, and failed without having loaded it. With each what was wrong.
    #[serde(default)]
    pub failed_files: Vec<(PathBuf, String)>,
    /// The same for those that took too long, so nobody knows what they use.
    #[serde(default)]
    pub late_files: Vec<PathBuf>,
    /// The teardown of the global setup fails without a mutant, so it never says anything.
    #[serde(default)]
    pub teardown_fails: bool,
    /// Files whose process ended before vitest had told about all of their tests.
    #[serde(default)]
    pub lost: Vec<FileId>,
    /// Every file that was run, whatever came of it, also those that are left out.
    #[serde(default)]
    pub ran: Vec<FileId>,
    /// Those of which the source does not lead to the audited file did not run, with a note.
    #[serde(default)]
    pub skipped: bool,
    /// The most memory that the files in here needed, as `Session::first_part` measured it.
    #[serde(skip)]
    pub peak: u64,
    /// The signal that ended a process of the tests, when nothing in vitest sent it.
    #[serde(default)]
    pub signal: Option<i32>,
    /// Only vitest has this.
    #[serde(default)]
    pub checks: Checks,
}

/// What can fail a test besides the test itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Checks {
    pub setups: Vec<SetupFile>,
    /// An error that nothing catches fails no test and no run.
    pub ignores_unhandled: bool,
}

/// A file that runs before each test file of a vitest project.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SetupFile {
    pub project: String,
    /// As in `TestId`.
    pub file: PathBuf,
    /// Of its text.
    pub digest: String,
}

/// What the teardown of a global setup gives after a first run.
#[derive(Debug, Deserialize)]
pub(super) struct LastErrors {
    errors: Vec<Failure>,
    outside: Outside,
}

/// The tests for one mutant, in the order in which they run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// The tests that reached it. Running these first can show sooner that one fails. That
    /// they pass decides nothing: the first test of a file can keep what it got from the
    /// mutant, and another one look at it.
    pub reaching: Vec<TestId>,
    /// All tests that can notice it, and which must pass before it has survived: every test of
    /// each file that reached it. When files share a process, one can look at what an earlier
    /// one has left there, so then it is every file of that project.
    /// Tests that did not pass without a mutant are not in here. Empty when nothing came by.
    pub whole: Vec<TestId>,
    /// Whether it has to be on from before the test files load.
    pub loading: bool,
    /// Whether it needs a session of its own, with `Options::active_from_start`: the process
    /// that keeps vitest loaded came by it too.
    pub from_start: bool,
}

impl FirstRun {
    /// The parts of a first run as one. `None` when there are none, or when the sessions do not
    /// agree on what they have loaded themselves: then one can have left out a file that
    /// another would have kept.
    pub fn joined(parts: Vec<FirstRun>) -> Option<FirstRun> {
        let mut parts = parts.into_iter();
        let mut first = parts.next()?;
        for part in parts {
            if part.outside != first.outside {
                return None;
            }
            first.tests.extend(part.tests);
            first.files.extend(part.files);
            first.errors.extend(part.errors);
            first.unhandled.extend(part.unhandled);
            first.global_setup |= part.global_setup;
            add_new(&mut first.others, &part.others);
            add_new(&mut first.notes, &part.notes);
            first.failed_files.extend(part.failed_files);
            first.late_files.extend(part.late_files);
            first.teardown_fails |= part.teardown_fails;
            first.lost.extend(part.lost);
            first.ran.extend(part.ran);
            first.skipped |= part.skipped;
            first.peak = first.peak.max(part.peak);
            first.signal = first.signal.or(part.signal);
        }
        first.note_unused();
        Some(first)
    }

    /// One note for all parts, so this comes once the numbers are known.
    pub(super) fn note_unused(&mut self) {
        let mut why = Vec::new();
        if !self.failed_files.is_empty() {
            // Without any file that uses it, one of these may have been the one.
            let is_loaded = self.is_loaded();
            let names = self.failed_files.iter().map(|(file, why)| match is_loaded {
                true => file.display().to_string(),
                false => format!("{} ({why})", file.display()),
            });
            let files = listed(names);
            why.push(format!(
                "fails in the copy of the project and did not load it: {files}"
            ));
        }
        if !self.late_files.is_empty() {
            let late = self
                .late_files
                .iter()
                .map(|file| file.display().to_string());
            why.push(format!("did not finish: {}", listed(late)));
        }
        let count = self.failed_files.len() + self.late_files.len();
        if count > 0 {
            self.notes.push(format!(
                "{count} test file{} ran only to see whether {} this file, and {} not used. What \
                 {}. If one matters, name it in the \"tests\" setting.",
                if count == 1 { "" } else { "s" },
                if count == 1 { "it uses" } else { "they use" },
                if count == 1 { "is" } else { "are" },
                why.join(". What ")
            ));
        }
    }

    /// Forgets that anything has reached a mutant that is not one of these.
    pub fn keep_reached(&mut self, mutants: &HashSet<u32>) {
        let in_tests = self.tests.iter_mut().map(|test| &mut test.reached);
        let in_files = self.files.iter_mut().map(|file| &mut file.loading);
        for ids in (in_tests.chain(in_files)).chain([&mut self.outside.ids]) {
            ids.retain(|id| mutants.contains(id));
        }
    }

    /// Whether anything has loaded the audited file.
    pub fn is_loaded(&self) -> bool {
        !self.outside.tokens.is_empty() || self.files.iter().any(|file| !file.tokens.is_empty())
    }

    /// Adds what the end of the global setup gave.
    pub(super) fn ended(&mut self, last: LastErrors) {
        if last.errors.is_empty() {
            add_new(&mut self.outside.ids, &last.outside.ids);
            add_new(&mut self.outside.tokens, &last.outside.tokens);
        }
        if let Some(error) = last.errors.first() {
            self.teardown_fails = true;
            self.notes.push(format!(
                "The teardown of the global setup fails without any change to the code, so what \
                 it does is not used: {}",
                error.message
            ));
        }
    }

    /// Adds a file that ran on its own. `false` when it fails and nothing says that it uses the
    /// audited file.
    pub(super) fn add(&mut self, result: JobResult) -> bool {
        let uses = result.files.iter().any(|file| !file.tokens.is_empty());
        let fails = result.failure().is_some() || !result.lost.is_empty();
        // What the process of vitest has loaded can be a server, which any test can ask.
        let can_use = uses || !result.outside.tokens.is_empty();
        for file in &result.files {
            add_new(&mut self.others, &file.others);
        }
        add_new(&mut self.outside.ids, &result.outside.ids);
        add_new(&mut self.outside.tokens, &result.outside.tokens);
        if fails && !uses {
            return false;
        }
        if !can_use {
            return true;
        }
        for lost in &result.lost {
            self.notes.push(format!(
                "The tests of {} are not used: their process ended before they did.",
                lost.file.display()
            ));
        }
        self.tests.extend(result.tests);
        self.files.extend(result.files);
        self.errors.extend(result.errors);
        self.unhandled.extend(result.unhandled);
        true
    }

    /// Which tests decide about mutant `id`.
    pub fn plan(&self, id: u32) -> Plan {
        let from_start = self.outside.ids.contains(&id);
        let loading: HashSet<(&str, &Path)> = (self.files.iter())
            .filter(|file| from_start || file.loading.contains(&id))
            .map(TestFile::key)
            .collect();
        let reaches =
            |test: &TestResult| loading.contains(&test.id.file_key()) || test.reached.contains(&id);
        let mut files: HashSet<(&str, &Path)> = loading.clone();
        files.extend(
            self.tests
                .iter()
                .filter(|t| reaches(t))
                .map(|t| t.id.file_key()),
        );
        let shared = || self.files.iter().filter(|file| file.shared);
        let sharing: HashSet<&str> = (shared().filter(|file| files.contains(&file.key())))
            .map(|file| file.project.as_str())
            .collect();
        files.extend(
            (shared().filter(|file| sharing.contains(file.project.as_str()))).map(TestFile::key),
        );
        // A test that skips itself may not do so with the mutant.
        let usable = (self.tests.iter())
            .filter(|test| matches!(test.state, State::Passed | State::Skipped))
            .filter(|test| files.contains(&test.id.file_key()));
        let mut plan = Plan {
            loading: !loading.is_empty(),
            from_start,
            ..Plan::default()
        };
        for test in usable {
            if test.state == State::Passed && reaches(test) {
                plan.reaching.push(test.id.clone());
            }
            plan.whole.push(test.id.clone());
        }
        plan
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct JobResult {
    /// With a mutant, nothing after the first failure.
    pub tests: Vec<TestResult>,
    pub files: Vec<TestFile>,
    /// Without those of the first run, as for `unhandled`.
    pub errors: Vec<Failure>,
    pub unhandled: Vec<Failure>,
    /// Files whose process ended before they did.
    pub lost: Vec<FileId>,
    /// As in `FirstRun`.
    #[serde(default)]
    pub signal: Option<i32>,
    pub outside: Outside,
    /// The first failure has ended the run before anything was told about it.
    #[serde(default)]
    pub cut: bool,
    /// Whether anything came by the mutant that was switched on. A failure without that has
    /// another cause.
    #[serde(rename = "met")]
    pub reached: bool,
    /// How long other programs kept it from running. A test that ran out of time may have done
    /// so for that.
    #[serde(skip)]
    pub starved: Duration,
    /// Tests that were asked for and are gone. Only a mutant that is on while the file loads
    /// can do that, and a run of the whole project would not notice.
    #[serde(skip)]
    pub missing: Vec<TestId>,
}

/// A test file can be in several projects.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileId {
    pub project: String,
    pub file: PathBuf,
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.project.is_empty() {
            write!(f, "[{}] ", self.project)?;
        }
        write!(f, "{}", self.file.display())
    }
}

impl JobResult {
    /// What kept this file from loading the audited one, in short and without its name.
    pub(super) fn why_unused(&self) -> String {
        let test = self.tests.iter().find(|test| test.state == State::Failed);
        let error = self.errors.iter().chain(&self.unhandled).next();
        let why = match (test, error) {
            (Some(test), _) => test.message.clone(),
            (None, Some(error)) => format!("{}: {}", error.name, error.message),
            (None, None) => "its process ended".to_string(),
        };
        short(&why)
    }

    /// Why a run of these tests fails, `None` when it passes.
    pub fn failure(&self) -> Option<String> {
        let test = self.tests.iter().find(|test| test.state == State::Failed);
        test.map(|test| format!("{}: {}", test.id, test.message))
            .or_else(|| {
                let error = self.errors.iter().chain(&self.unhandled).next()?;
                Some(match &error.file {
                    Some(file) => format!("{}: {}", file.display(), error.message),
                    None => format!("{}: {}", error.name, error.message),
                })
            })
    }
}

fn listed(names: impl ExactSizeIterator<Item = String>) -> String {
    let count = names.len();
    let mut text = names.take(NAMES).collect::<Vec<_>>().join(", ");
    if count > NAMES {
        text.push_str(&format!(" and {} more", count - NAMES));
    }
    text
}

/// The first line of an error that says something.
pub(super) fn short(text: &str) -> String {
    let line = text.lines().find(|line| !line.trim().is_empty());
    (line.unwrap_or("no reason was given").trim().chars())
        .take(WHY)
        .collect()
}

fn add_new<T: Clone + PartialEq>(to: &mut Vec<T>, from: &[T]) {
    for one in from {
        if !to.contains(one) {
            to.push(one.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test(project: &str, file: &str, name: &str, state: State, reached: &[u32]) -> TestResult {
        TestResult {
            id: TestId {
                project: project.into(),
                file: file.into(),
                names: vec![name.into()],
                nth: 0,
                task: name.into(),
            },
            state,
            millis: 1,
            message: String::new(),
            reached: reached.to_vec(),
        }
    }

    fn file(project: &str, file: &str, shared: bool, loading: &[u32]) -> TestFile {
        TestFile {
            project: project.into(),
            file: file.into(),
            shared,
            loading: loading.to_vec(),
            tokens: Vec::new(),
            others: Vec::new(),
        }
    }

    fn names(ids: &[TestId]) -> Vec<&str> {
        ids.iter().map(|id| id.names[0].as_str()).collect()
    }

    #[test]
    fn what_is_not_tested_is_not_reached() {
        use State::Passed;
        let run = |in_test: &[u32], in_file: &[u32], outside: &[u32]| FirstRun {
            tests: vec![test("", "a", "a1", Passed, in_test)],
            files: vec![file("", "a", false, in_file)],
            outside: Outside {
                ids: outside.to_vec(),
                tokens: vec!["t".into()],
            },
            ..FirstRun::default()
        };
        let mut first = run(&[1, 2, 3], &[2, 4], &[4, 5]);
        first.keep_reached(&HashSet::from([2, 5]));
        assert_eq!(first, run(&[2], &[2], &[5]));
        assert!(first.is_loaded());
    }

    #[test]
    fn a_plan_has_every_test_that_can_notice_the_mutant() {
        use State::{Failed, Passed, Skipped, Unfinished};
        let first = FirstRun {
            tests: vec![
                test("", "a", "a1", Passed, &[1]),
                test("", "a", "a2", Passed, &[]),
                test("", "a", "a3", Failed, &[1]),
                test("", "a", "a4", Skipped, &[]),
                test("", "a", "a5", Unfinished, &[1]),
                test("", "b", "b1", Passed, &[2]),
                test("s", "a", "s1", Passed, &[]),
                test("s", "b", "s2", Passed, &[4]),
                test("s", "c", "s3", Passed, &[]),
            ],
            files: vec![
                file("", "a", false, &[3]),
                file("", "b", false, &[]),
                file("s", "a", true, &[]),
                file("s", "b", true, &[]),
                file("s", "c", true, &[]),
            ],
            errors: Vec::new(),
            unhandled: Vec::new(),
            outside: Outside {
                ids: vec![5],
                tokens: Vec::new(),
            },
            others: Vec::new(),
            global_setup: false,
            notes: Vec::new(),
            failed_files: Vec::new(),
            late_files: Vec::new(),
            teardown_fails: false,
            peak: 0,
            signal: None,
            ..FirstRun::default()
        };
        let told = |id: u32| {
            let plan = first.plan(id);
            let tests = [names(&plan.reaching), names(&plan.whole)].map(|names| names.join(" "));
            (tests, plan.loading, plan.from_start)
        };
        let told_is = |id, reaching: &str, whole: &str, loading, from_start| {
            let tests = [reaching.to_string(), whole.to_string()];
            assert_eq!(told(id), (tests, loading, from_start), "{id}");
        };
        told_is(1, "a1", "a1 a2 a4", false, false);
        told_is(2, "b1", "b1", false, false);
        told_is(3, "a1 a2", "a1 a2 a4", true, false);
        told_is(4, "s2", "s1 s2 s3", false, false);
        let all = "a1 a2 b1 s1 s2 s3";
        told_is(5, all, "a1 a2 a4 b1 s1 s2 s3", true, true);
        told_is(6, "", "", false, false);
    }

    #[test]
    fn a_failure_is_known_again_whatever_its_port_and_not_whatever_its_result() {
        let key = |message: &str| {
            let failure = Failure {
                name: "Error".into(),
                message: message.into(),
                file: None,
            };
            failure.key()
        };
        assert_eq!(key("port 45671 is taken"), key("port 51002 is taken"));
        assert_ne!(key("got 3"), key("got 4"));
        assert_ne!(key("4"), key("got 4"));
    }

    #[test]
    fn parts_become_one_with_one_note() {
        let files =
            |name: &str, count| (0..count).map(|n| format!("{name}{n}")).collect::<Vec<_>>();
        let part = |failed, late, tokens: &str| {
            let first = serde_json::json!({
                "tests": [], "files": [], "errors": [], "unhandled": [], "others": ["a.js"],
                "outside": {"ids": [], "tokens": tokens.split_terminator(' ').collect::<Vec<_>>()},
                "globalSetup": false, "notes": ["same"],
                "failed_files": (files("f", failed).iter())
                    .map(|file| (file, format!("no {file}")))
                    .collect::<Vec<_>>(), "late_files": files("l", late),
            });
            serde_json::from_value::<FirstRun>(first).unwrap()
        };
        let joined = FirstRun::joined(vec![part(2, 0, ""), part(1, 4, "")]).unwrap();
        assert_eq!(joined.others, [PathBuf::from("a.js")]);
        assert_eq!(joined.notes.len(), 2, "{:?}", joined.notes);
        assert!(joined.notes[1].starts_with("7 test files"));
        assert!(joined.notes[1].contains("did not load it: f0 (no f0), f1 (no f1), f0 (no f0)."));
        assert!(joined.notes[1].contains("did not finish: l0, l1, l2, l3."));
        let joined = FirstRun::joined(vec![part(2, 0, "t"), part(0, 0, "t")]).unwrap();
        assert!(joined.notes[1].contains("did not load it: f0, f1."));
        let joined = FirstRun::joined(vec![part(0, 0, ""), part(0, 0, "")]).unwrap();
        assert_eq!(joined.notes, ["same"]);
        // Only one of them knows that a server has loaded the file.
        assert_eq!(
            FirstRun::joined(vec![part(0, 0, ""), part(0, 0, "t")]),
            None
        );
    }
}
