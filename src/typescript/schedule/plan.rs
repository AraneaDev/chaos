//! Which tests run for a mutant, and what their results say about it. Nothing here runs.

use crate::process::Signal;
use crate::typescript::session::{FirstRun, JobEnd, JobResult, Plan, State, TestId};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Tests that run together, in the order of the first run.
pub type Selection = Arc<Vec<TestId>>;

/// Tests that take no longer than this together run without a mutant before they decide about one.
const QUICK_MILLIS: u64 = 1500;
/// Tests that did not reach the mutant run along when they take no longer than this together.
/// Then the selections of many mutants are the same, and each is run once without a mutant.
const FEW_MILLIS: u64 = 500;

/// How long the tests take, to choose what runs first.
pub struct Known<'a> {
    pub first: &'a FirstRun,
    /// What a run of one test file costs besides its tests: a new process and the modules. A
    /// part of what the first run took, which is more than it costs once all is compiled.
    per_file: u64,
    millis: std::collections::HashMap<TestId, u64>,
}

type FileKey<'a> = (&'a str, &'a Path);

fn file_of(id: &TestId) -> FileKey<'_> {
    (&id.project, &id.file)
}

impl<'a> Known<'a> {
    pub fn new(first: &'a FirstRun, took: Duration) -> Known<'a> {
        let in_tests: u64 = first.tests.iter().map(|test| test.millis).sum();
        let files = u64::try_from(first.files.len().max(1)).unwrap_or(u64::MAX);
        let took = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        let millis = first
            .tests
            .iter()
            .map(|test| (test.id.clone(), test.millis));
        Known {
            first,
            per_file: took.saturating_sub(in_tests) / files,
            millis: millis.collect(),
        }
    }

    pub fn millis(&self, id: &TestId) -> u64 {
        self.millis.get(id).copied().unwrap_or(0)
    }

    fn sum<'t>(&self, tests: impl IntoIterator<Item = &'t TestId>) -> u64 {
        tests.into_iter().map(|id| self.millis(id)).sum()
    }

    /// Whether a run of these tests is sure to cost little: a file or two with fast tests. What a
    /// file costs besides its tests is only known on average, which says little about one.
    pub fn is_quick(&self, tests: &[TestId]) -> bool {
        let files: HashSet<FileKey<'_>> = tests.iter().map(file_of).collect();
        files.len() <= 2 && self.sum(tests) <= QUICK_MILLIS
    }

    /// About how long a run of these tests takes.
    pub fn cost(&self, tests: &[TestId]) -> Duration {
        let files: HashSet<FileKey<'_>> = tests.iter().map(file_of).collect();
        Duration::from_millis(files.len() as u64 * self.per_file + self.sum(tests))
    }

    /// About how long one of these tests takes by itself, as if each takes the same.
    pub fn usual_cost(&self, tests: &[TestId]) -> Duration {
        let one = self.sum(tests) / u64::try_from(tests.len().max(1)).unwrap_or(u64::MAX);
        Duration::from_millis(self.per_file + one)
    }

    /// The selections for a mutant, the last of which is all that can notice it. One before
    /// that is cheaper and is likely to notice it too. `kills` has how many mutants each test
    /// file has noticed so far. With `apart` each runs in a session of its own, in which only
    /// whole files do as they would in a run of everything.
    pub fn selections(
        &self,
        plan: &Plan,
        kills: &BTreeMap<(String, PathBuf), usize>,
        apart: bool,
    ) -> Vec<Selection> {
        let whole = Arc::new(plan.whole.clone());
        let files: BTreeSet<FileKey<'_>> = plan.whole.iter().map(file_of).collect();
        let reaching: BTreeSet<FileKey<'_>> = plan.reaching.iter().map(file_of).collect();
        let mut shared = self.first.files.iter().filter(|file| file.shared);
        let is_shared = shared.any(|file| files.contains(&(&*file.project, &*file.file)));
        if reaching.is_empty() || (apart && is_shared) {
            return vec![whole];
        }
        // With two files the first try would often cost more than it saves.
        let chosen: Vec<&TestId> = if files.len() > 2 {
            let in_file = |file: &FileKey<'_>| -> Vec<&TestId> {
                (plan.whole.iter())
                    .filter(|id| file_of(id) == *file)
                    .collect()
            };
            let best = reaching.iter().min_by_key(|file| {
                let noticed = kills.get(&(file.0.to_string(), file.1.to_path_buf()));
                let noticed = noticed.copied().unwrap_or(0);
                (std::cmp::Reverse(noticed), self.sum(in_file(file)))
            });
            best.map(in_file).unwrap_or_default()
        } else {
            plan.whole.iter().collect()
        };
        let needed: HashSet<&TestId> = plan.reaching.iter().collect();
        let reaches: Vec<&TestId> = (chosen.iter().copied())
            .filter(|id| needed.contains(id))
            .collect();
        let extra = self.sum(chosen.iter().copied()) - self.sum(reaches.iter().copied());
        let begin = if extra > FEW_MILLIS && !apart {
            reaches
        } else {
            chosen
        };
        if begin.is_empty() || begin.len() == whole.len() {
            return vec![whole];
        }
        vec![Arc::new(begin.into_iter().cloned().collect()), whole]
    }
}

/// How a selection does without a mutant.
#[derive(Debug, Clone, Default)]
pub struct Checked {
    /// What the run took, without the time that others took.
    pub took: Duration,
    /// Only a failure of these says something about a mutant.
    passed: HashSet<TestId>,
    /// Everything passed, and nothing else went wrong.
    pub clean: bool,
    /// Something did go wrong before this, in a session that had run other mutants or with
    /// files that a setup had made. So mutants need a session and files as new as these had.
    pub only_untouched: bool,
    /// A signal from outside stopped it each time, so it says nothing.
    pub stopped_by: Option<Signal>,
}

impl Checked {
    /// From a run without a mutant.
    pub fn of(end: &JobEnd, took: Duration) -> Checked {
        let (JobEnd::Done(result) | JobEnd::Undecided(result)) = end else {
            return Checked {
                took,
                ..Checked::default()
            };
        };
        let passed = result.tests.iter().filter(|t| t.state == State::Passed);
        Checked {
            took: took.saturating_sub(result.starved),
            passed: passed.map(|test| test.id.clone()).collect(),
            clean: result.failure().is_none(),
            only_untouched: false,
            stopped_by: None,
        }
    }

    /// How long the same tests may take with a mutant.
    pub fn limit(&self) -> Duration {
        limit(self.took)
    }

    /// Whether what noticed the mutant does not do so without one.
    pub fn confirms(&self, by: &By) -> bool {
        match by {
            // With a mutant that is on while the file loads, a test can have another name.
            By::Test { id, .. } => self.clean || self.passed.contains(id),
            By::Error(_) | By::Ended | By::Hang => self.clean,
        }
    }
}

/// How long tests may take that usually take `took`. vitest gives a test 5 seconds, so one that
/// a mutant makes a few seconds slower still passes there. The second part is for that.
pub fn limit(took: Duration) -> Duration {
    let three = took.saturating_mul(3);
    (three.saturating_add(Duration::from_secs(2)))
        .max((three / 2).saturating_add(Duration::from_secs(5)))
}

/// What noticed a mutant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum By {
    Test {
        id: TestId,
        /// It says itself that it ran out of time, after so many milliseconds.
        timed_out: Option<u64>,
    },
    /// A file that does not load, a hook, or an error that nothing caught.
    Error(String),
    /// The process of the tests ended.
    Ended,
    /// It was still busy at its limit.
    Hang,
}

impl By {
    /// For the outcome, which names what failed.
    pub fn name(&self) -> String {
        match self {
            By::Test { id, .. } => id.to_string(),
            By::Error(text) => text.clone(),
            By::Ended => "the process of the tests ended".to_string(),
            By::Hang => "the time limit".to_string(),
        }
    }
}

/// What a run with a mutant says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// Every test that can notice it has passed, so many, and they reached it.
    Survived(usize),
    /// What ran has passed. There is more to run, or it was not reached.
    Passed {
        reached: bool,
    },
    Noticed(By),
    /// Something failed before the mutant was reached.
    OtherCause,
    /// No result at all.
    Nothing,
}

impl Said {
    pub fn of(end: &JobEnd) -> Said {
        match end {
            JobEnd::Done(result) => match noticed(result) {
                Some(_) if !result.reached => Said::OtherCause,
                Some(by) => Said::Noticed(by),
                None if !result.reached => Said::Passed { reached: false },
                None => {
                    let passed = result.tests.iter().filter(|t| t.state == State::Passed);
                    Said::Survived(passed.count())
                }
            },
            JobEnd::Undecided(result) => Said::Passed {
                reached: result.reached,
            },
            // What was not reached cannot have ended it.
            JobEnd::Died { met: false, .. } => Said::OtherCause,
            JobEnd::Died { .. } => Said::Noticed(By::Ended),
            JobEnd::TimedOut { .. } => Said::Noticed(By::Hang),
            JobEnd::Cut | JobEnd::Stopped { .. } | JobEnd::Failed { .. } => Said::Nothing,
        }
    }
}

/// What failed first in this run, also when it says nothing about the mutant.
pub fn what_failed(end: &JobEnd) -> Option<String> {
    match end {
        JobEnd::Done(result) => noticed(result).map(|by| by.name()),
        _ => None,
    }
}

fn noticed(result: &JobResult) -> Option<By> {
    result.failure()?;
    if let Some(test) = result.tests.iter().find(|t| t.state == State::Failed) {
        // As vitest and jest say it.
        let message = test.message.to_lowercase();
        let says_so = ["timed out", "exceeded timeout"]
            .iter()
            .any(|text| message.contains(text));
        return Some(By::Test {
            id: test.id.clone(),
            timed_out: says_so.then_some(test.millis),
        });
    }
    let error = result.errors.iter().chain(&result.unhandled).next()?;
    Some(By::Error(match &error.file {
        Some(file) => file.display().to_string(),
        None => error.name.clone(),
    }))
}

/// Whether a busy machine can be why a test ran out of its own time: it usually takes a good
/// part of that, or other programs took a good part.
pub fn can_be_load(timed_out: u64, usual: u64, starved: Duration) -> bool {
    let part = timed_out / 4;
    usual >= part || starved >= Duration::from_millis(part.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typescript::session::{Outside, TestFile, TestResult};

    fn test(file: &str, name: &str, millis: u64, reached: &[u32]) -> TestResult {
        TestResult {
            id: TestId {
                project: String::new(),
                file: file.into(),
                names: vec![name.into()],
                nth: 0,
                task: name.into(),
            },
            state: State::Passed,
            millis,
            message: String::new(),
            reached: reached.to_vec(),
        }
    }

    fn first(tests: Vec<TestResult>) -> FirstRun {
        let files: BTreeSet<_> = tests.iter().map(|t| t.id.file.clone()).collect();
        let file = |file| TestFile {
            project: String::new(),
            file,
            shared: false,
            loading: Vec::new(),
            tokens: Vec::new(),
            others: Vec::new(),
        };
        FirstRun {
            files: files.into_iter().map(file).collect(),
            tests,
            errors: Vec::new(),
            unhandled: Vec::new(),
            outside: Outside::default(),
            others: Vec::new(),
            global_setup: false,
            notes: Vec::new(),
            failed_files: Vec::new(),
            late_files: Vec::new(),
            teardown_fails: false,
            peak: 0,
            signal: None,
            ..FirstRun::default()
        }
    }

    #[test]
    fn a_limit_leaves_room_for_what_vitest_itself_allows() {
        let of = |millis| limit(Duration::from_millis(millis)).as_millis();
        // One and a half times and 5 seconds, up to 2 seconds, and then three times and 2.
        assert_eq!([of(0), of(1000), of(2000)], [5000, 6500, 8000]);
        assert_eq!([of(4000), of(10_000)], [14_000, 32_000]);
    }

    fn names(selections: &[Selection]) -> Vec<String> {
        let mut names = Vec::new();
        for tests in selections {
            let tests: Vec<&str> = tests.iter().map(|id| id.names[0].as_str()).collect();
            names.push(tests.join(" "));
        }
        names
    }

    #[test]
    fn a_likely_file_runs_first_and_then_everything() {
        let first = first(vec![
            test("a", "a1", 90, &[1]),
            test("a", "a2", 5, &[]),
            test("b", "b1", 20, &[1, 2]),
            test("b", "b2", 5, &[]),
            test("c", "c1", 900, &[1]),
        ]);
        let known = Known::new(&first, Duration::ZERO);
        let mut kills = BTreeMap::new();
        let of = |id, kills: &_, apart| {
            let plan = first.plan(id);
            names(&known.selections(&plan, kills, apart))
        };
        let all = "a1 a2 b1 b2 c1";
        assert_eq!(of(1, &kills, false), ["b1 b2", all]);
        assert_eq!(of(1, &kills, true), ["b1 b2", all]);
        kills.insert((String::new(), "a".into()), 2);
        assert_eq!(of(1, &kills, false), ["a1 a2", all]);
        // In one file everything runs at once.
        assert_eq!(of(2, &kills, false), ["b1 b2"]);
    }

    #[test]
    fn slow_tests_that_did_not_reach_it_come_later() {
        let first = first(vec![test("a", "a1", 10, &[1]), test("a", "a2", 9000, &[])]);
        let plan = first.plan(1);
        let known = Known::new(&first, Duration::ZERO);
        let found = |apart| names(&known.selections(&plan, &BTreeMap::new(), apart));
        assert_eq!(found(false), ["a1", "a1 a2"]);
        // Without `a2` the file could do something else.
        assert_eq!(found(true), ["a1 a2"]);
    }

    fn result(tests: Vec<TestResult>, reached: bool) -> JobResult {
        JobResult {
            tests,
            files: Vec::new(),
            errors: Vec::new(),
            unhandled: Vec::new(),
            lost: Vec::new(),
            signal: None,
            cut: false,
            outside: Outside::default(),
            reached,
            starved: Duration::ZERO,
            missing: Vec::new(),
        }
    }

    #[test]
    fn only_a_full_run_that_reached_it_survives() {
        let passed = || vec![test("a", "a1", 1, &[])];
        let says = |end| Said::of(&end);
        assert_eq!(
            says(JobEnd::Done(result(passed(), true))),
            Said::Survived(1)
        );
        let passes = |reached| Said::Passed { reached };
        assert_eq!(says(JobEnd::Done(result(passed(), false))), passes(false));
        assert_eq!(
            says(JobEnd::Undecided(result(passed(), true))),
            passes(true)
        );
        let reason = String::new();
        assert_eq!(says(JobEnd::Failed { reason }), Said::Nothing);
        let finished = Vec::new();
        assert_eq!(
            says(JobEnd::TimedOut {
                finished,
                met: true
            }),
            Said::Noticed(By::Hang)
        );
    }

    #[test]
    fn a_failure_counts_only_when_it_is_the_work_of_the_mutant() {
        let mut failed = test("a", "a1", 5000, &[]);
        failed.state = State::Failed;
        failed.message = "Test timed out in 5000ms.".into();
        let tests = vec![failed.clone()];
        let unreached = JobEnd::Done(result(tests.clone(), false));
        assert_eq!(Said::of(&unreached), Said::OtherCause);
        let end = JobEnd::Done(result(tests, true));
        let Said::Noticed(by) = Said::of(&end) else {
            panic!("{end:?}");
        };
        let timed_out = Some(5000);
        let id = failed.id.clone();
        assert_eq!(by, By::Test { id, timed_out });
        // The same tests without a mutant.
        let checked = |end: &JobEnd| Checked::of(end, Duration::ZERO);
        let failing = checked(&end);
        assert!(!failing.confirms(&by) && !failing.confirms(&By::Hang));
        let mut passes = failed;
        passes.state = State::Passed;
        let one_fails = result(vec![passes.clone(), test("a", "a2", 1, &[])], true);
        let mut one_fails = one_fails;
        one_fails.tests[1].state = State::Failed;
        let one_fails = checked(&JobEnd::Done(one_fails));
        assert!(one_fails.confirms(&by) && !one_fails.confirms(&By::Hang));
        let clean = checked(&JobEnd::Done(result(vec![passes], true)));
        assert!(clean.confirms(&by) && clean.confirms(&By::Hang));
        // It did not even run.
        let hangs = checked(&JobEnd::TimedOut {
            finished: vec![],
            met: true,
        });
        assert!(!hangs.confirms(&by) && !hangs.confirms(&By::Ended));
    }

    #[test]
    fn load_explains_a_test_that_is_slow_or_had_to_wait() {
        let none = Duration::ZERO;
        assert!(!can_be_load(5000, 10, none));
        assert!(can_be_load(5000, 3000, none));
        assert!(can_be_load(5000, 10, Duration::from_millis(1500)));
    }
}
