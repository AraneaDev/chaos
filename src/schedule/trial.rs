//! What to run for one mutant, and what each result means. Runs nothing itself, so that
//! every decision can be tested without pytest.

use super::reason;
use super::signals::{Judge, MOST_RERUNS, Verdict};
use crate::mutant::Outcome;
use crate::process::Signal;
use crate::python::session::{JobResult, TestResult, Unfinished};
use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

/// A test that has passed alone with nothing active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownTest {
    pub id: String,
    /// How long it took then.
    pub millis: u64,
}

/// One of the tests that a mutant is tried with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub test: KnownTest,
    /// Whether it reached the mutant in the first run, while it ran or by loading the file.
    /// The mutant changes nothing for a test that did not, so that one only has to pass.
    pub reached: bool,
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Done(JobResult),
    /// Its process ended by itself while a test was running.
    Died(Unfinished),
    /// It was stopped at its limit, `None` when no test had started.
    TimedOut(Option<Unfinished>),
    /// It could not be run. With the signal that ended pytest itself, when that was why.
    Failed {
        signal: Option<Signal>,
    },
    /// A signal ended it, and nobody knows whether the tests or the machine sent that. See
    /// `signals.rs`.
    Stopped(Signal),
}

impl Ended {
    /// Of the tests that have finished.
    pub fn results(self) -> Vec<TestResult> {
        match self {
            Ended::Done(result) => result.tests,
            Ended::Died(at) | Ended::TimedOut(Some(at)) => at.finished,
            Ended::TimedOut(None) | Ended::Failed { .. } | Ended::Stopped(_) => Vec::new(),
        }
    }

    /// The signal that ended a process, as `Judge` takes it.
    pub fn signal(&self) -> Option<Signal> {
        match self {
            Ended::Died(at) => at.signal,
            Ended::Failed { signal } => *signal,
            Ended::Done(_) | Ended::TimedOut(_) | Ended::Stopped(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Run these tests in one new child, up to the first that fails.
    Run {
        tests: Vec<String>,
        limit: Duration,
    },
    /// Find out whether the first `upto` of `tests` pass in this order with nothing active.
    Check {
        tests: Vec<KnownTest>,
        upto: usize,
    },
    Finished(Outcome),
}

/// The test of one mutant. First all its tests share one child. When one of them goes wrong
/// after others, the same tests have to pass without the mutant before it gets the blame.
/// If they do not, they disturb each other, and every test gets a child of its own.
pub struct Trial {
    tests: Vec<Candidate>,
    mutant: u32,
    /// The mutant is reached while the project loads, and not by each test.
    while_loading: bool,
    passed: Vec<bool>,
    /// Positions in `tests`. The first job is the next or the running one.
    jobs: VecDeque<Vec<usize>>,
    /// Waits for `record_check`.
    check: Option<Check>,
    /// A job went wrong once without a test that failed, by taking too long or not. Only for a
    /// mutant that is reached while loading.
    odd: Option<bool>,
    lost: bool,
    /// A test that reached the mutant in the first run no longer does, so it has no valid
    /// result.
    no_longer_reached: bool,
    outcome: Option<Outcome>,
    decided_by: Option<usize>,
    /// The tests of its job up to that one, when it failed and did not hang.
    failed_after: Vec<usize>,
    /// What a signal that ended a job says.
    judge: Judge,
}

/// The test at `position` of `job` went wrong, after others in the same child that may have
/// reached the mutant.
struct Check {
    job: Vec<usize>,
    position: usize,
    hung: bool,
    /// Set when passing is not enough, and the whole job has to go wrong with the mutant again.
    /// Holds the tests that had ended.
    then_again: Option<Vec<TestResult>>,
}

impl Trial {
    /// `lost` is set when a process could not be measured in the first run, so that there
    /// may be more tests that reach the mutant.
    pub fn new(mut tests: Vec<Candidate>, mutant: u32, while_loading: bool, lost: bool) -> Trial {
        tests.sort_by_key(|t| speed(t.test.millis));
        Trial {
            passed: vec![false; tests.len()],
            jobs: VecDeque::from([(0..tests.len()).collect()]),
            outcome: tests.is_empty().then_some(Outcome::NotMeasured {
                reason: reason::NO_TEST,
            }),
            tests,
            mutant,
            while_loading,
            check: None,
            odd: None,
            lost,
            no_longer_reached: false,
            decided_by: None,
            failed_after: Vec::new(),
            judge: Judge::of_a_mutant(MOST_RERUNS),
        }
    }

    /// Leaves tests out. Only before the first job.
    pub fn keep_only(&mut self, keep: impl Fn(&str) -> bool) {
        let kept = self.tests.drain(..).filter(|t| keep(&t.test.id)).collect();
        let reruns_left = *self.reruns_left();
        *self = Trial::new(kept, self.mutant, self.while_loading, self.lost);
        *self.reruns_left() = reruns_left;
    }

    /// How often something of this mutant may still run again after a signal.
    pub fn reruns_left(&mut self) -> &mut usize {
        self.judge.reruns_left()
    }

    pub fn is_while_loading(&self) -> bool {
        self.while_loading
    }

    /// The tests that reached the mutant in the first run.
    pub fn reaching(&self) -> impl Iterator<Item = &str> {
        let reaching = self.tests.iter().filter(|test| test.reached);
        reaching.map(|test| &*test.test.id)
    }

    /// Those of them that did not pass with it.
    pub fn silent(&self) -> BTreeSet<String> {
        let all = self.tests.iter().zip(&self.passed);
        let silent = all.filter(|(test, passed)| test.reached && !**passed);
        silent.map(|(test, _)| test.test.id.clone()).collect()
    }

    /// How long the slowest of its tests took with nothing active.
    pub fn slowest(&self) -> u64 {
        self.tests.iter().map(|t| t.test.millis).max().unwrap_or(0)
    }

    /// The test that went wrong, when the outcome is that of a mutant that was noticed.
    pub fn decided_by(&self) -> Option<&KnownTest> {
        self.decided_by.map(|test| &self.tests[test].test)
    }

    /// The job in the shared session in which that test, the last one, fails again if it is the
    /// mutant that it fails by. Empty when there is no such job.
    pub fn repeats(&self) -> Vec<KnownTest> {
        if self.while_loading {
            return Vec::new();
        }
        let tests = self.failed_after.iter();
        tests.map(|&test| self.tests[test].test.clone()).collect()
    }

    /// The next step, the same one until `record` or `record_check` is called.
    pub fn next(&self) -> Step {
        if let Some(outcome) = &self.outcome {
            return Step::Finished(outcome.clone());
        }
        if let Some(check) = &self.check {
            return Step::Check {
                tests: check
                    .job
                    .iter()
                    .map(|&t| self.tests[t].test.clone())
                    .collect(),
                upto: check.position + 1,
            };
        }
        match self.jobs.front() {
            Some(job) => Step::Run {
                tests: job.iter().map(|&t| self.tests[t].test.id.clone()).collect(),
                limit: limit(job.iter().map(|&t| self.tests[t].test.millis).sum()),
            },
            None => Step::Finished(self.all_passed()),
        }
    }

    fn all_passed(&self) -> Outcome {
        let reason = if self.lost {
            reason::LOST_PROCESS
        } else if self.no_longer_reached {
            reason::NOT_REACHED_AGAIN
        } else if self.passed.contains(&false) || !self.tests.iter().any(|t| t.reached) {
            reason::NO_RESULT
        } else {
            return Outcome::Survived {
                tests_run: self.tests.len(),
            };
        };
        Outcome::NotMeasured { reason }
    }

    /// Takes the result of the job that `next` gave.
    pub fn record(&mut self, end: Ended) {
        let Some(job) = self.jobs.pop_front() else {
            return;
        };
        let end = match self.judge.judge(end.signal()) {
            Verdict::Stands => end,
            Verdict::RunAgain => {
                self.jobs.push_front(job);
                return;
            }
            Verdict::NotMeasured { signal } => Ended::Stopped(signal),
        };
        match end {
            Ended::Done(result) => {
                self.odd = None;
                self.lost |= result.lost_process;
                let loading = self.while_loading && result.loading.contains(&self.mutant);
                if let Some(failed) = self.note_passes(&job, &result.tests, loading) {
                    let ran = &result.tests[..=failed];
                    let reached = loading || ran.iter().any(|t| t.reached.contains(&self.mutant));
                    if reached || self.lost {
                        self.went_wrong(job, failed, false);
                    } else {
                        // The mutant has not run, so it cannot have done it. Alone this
                        // test may still reach it.
                        self.no_longer_reached |= failed == 0 && self.tests[job[0]].reached;
                        self.one_by_one(&job[failed.max(1)..]);
                    }
                }
            }
            // Nothing of a test has run, so no test can have noticed the mutant.
            Ended::Died(at) if at.before_first => {
                self.outcome = Some(Outcome::NotMeasured {
                    reason: reason::NO_JOB,
                });
            }
            Ended::Died(at) => self.ended_halfway(job, &at, false),
            Ended::TimedOut(Some(at)) => self.ended_halfway(job, &at, true),
            Ended::TimedOut(None) | Ended::Failed { .. } => {
                self.outcome = Some(Outcome::NotMeasured {
                    reason: reason::NO_JOB,
                });
            }
            Ended::Stopped(signal) => {
                self.outcome = Some(Outcome::NotMeasured {
                    reason: reason::stopped(signal),
                });
            }
        }
    }

    fn ended_halfway(&mut self, job: Vec<usize>, at: &Unfinished, hung: bool) {
        self.lost |= at.lost_process;
        let position = at.finished.len();
        if self.while_loading {
            // Nothing tries this again later. It can have a cause of its own on a busy machine, so
            // the same tests have to pass without the mutant and then go wrong with it again.
            match self.odd.take() {
                None if position < job.len() => {
                    self.odd = Some(hung);
                    self.check = Some(Check {
                        job,
                        position,
                        hung,
                        then_again: Some(at.finished.clone()),
                    });
                    return;
                }
                Some(before) if before != hung => {
                    let reason = reason::TWO_WAYS;
                    self.outcome = Some(Outcome::NotMeasured { reason });
                    return;
                }
                _ => {}
            }
        }
        self.note_passes(&job, &at.finished, false);
        // Nobody knows what the last test had reached, so it can be the mutant.
        self.went_wrong(job, position, hung);
    }

    /// Takes the answer to the question that `next` gave.
    pub fn record_check(&mut self, they_pass: bool) {
        let Some(check) = self.check.take() else {
            return;
        };
        match check.then_again {
            Some(_) if they_pass => {
                self.jobs.push_front(check.job);
                return;
            }
            Some(finished) => {
                self.odd = None;
                if check.position == 0 {
                    // The first test goes wrong without the mutant too.
                    let reason = reason::NOT_CONFIRMED;
                    self.outcome = Some(Outcome::NotMeasured { reason });
                    return;
                }
                self.note_passes(&check.job, &finished, false);
            }
            None if they_pass => {
                self.decide(&check.job[..=check.position], check.hung);
                return;
            }
            None => {}
        }
        self.one_by_one(&check.job[check.position..]);
    }

    fn one_by_one(&mut self, tests: &[usize]) {
        self.jobs.extend(tests.iter().map(|&test| vec![test]));
    }

    /// Notes the tests that passed and returns the position in `job` of one that failed.
    /// `loading` is set when the mutant was reached before the first of them.
    fn note_passes(
        &mut self,
        job: &[usize],
        results: &[TestResult],
        loading: bool,
    ) -> Option<usize> {
        for (position, (&test, result)) in job.iter().zip(results).enumerate() {
            if result.id != self.tests[test].test.id {
                // Stays without a result, which ends as `NO_RESULT`.
                break;
            }
            if !result.passed {
                return Some(position);
            }
            // An earlier test in the child can have filled a cache, and then this one no
            // longer runs the mutant. Its pass only says something when it did. If it does
            // not even do so alone, something outside the project hides the mutant from it,
            // unless it has never reached it.
            if loading || result.reached.contains(&self.mutant) {
                self.passed[test] = true;
            } else if job.len() > 1 {
                self.jobs.push_back(vec![test]);
            } else if self.tests[test].reached {
                self.no_longer_reached = true;
            } else {
                self.passed[test] = true;
            }
        }
        None
    }

    /// The test at `position` in `job` failed, or the child ended or hung while it ran.
    fn went_wrong(&mut self, job: Vec<usize>, position: usize, hung: bool) {
        match job.get(position) {
            // Nothing ran before it, and without the mutant this test passes.
            Some(&test) if position == 0 => self.decide(&[test], hung),
            Some(_) => {
                self.check = Some(Check {
                    job,
                    position,
                    hung,
                    then_again: None,
                });
            }
            None => {}
        }
    }

    /// The mutant made the last of these tests go wrong.
    fn decide(&mut self, tests: &[usize], hung: bool) {
        let Some(&test) = tests.last() else {
            return;
        };
        if !hung {
            self.failed_after = tests.to_vec();
        }
        self.decided_by = Some(test);
        self.outcome = Some(if hung {
            Outcome::TimedOut
        } else {
            Outcome::Killed {
                test: self.tests[test].test.id.clone(),
            }
        });
    }
}

/// How long a job may take whose tests took `millis` together with nothing active.
pub fn limit(millis: u64) -> Duration {
    Duration::from_millis(millis.saturating_mul(3).saturating_add(2000))
}

/// Tests run by order of size only, and within that in file order. Sorting by the exact time
/// would give another order, and so another failing test, on every run. Up to a second counts
/// as the same: a test that starts Python takes 50 ms, or 150 when the machine is busy.
pub(crate) fn speed(millis: u64) -> u32 {
    millis.max(1000).ilog10()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MUTANT: u32 = 7;

    fn trial(ids: &[&str]) -> Trial {
        let tests = ids.iter().map(|id| reaching(id, 10)).collect();
        Trial::new(tests, MUTANT, false, false)
    }

    fn reaching(id: &str, millis: u64) -> Candidate {
        let test = known(id, millis);
        Candidate {
            test,
            reached: true,
        }
    }

    /// Only the tests in `reached` reach the mutant, by loading the file themselves.
    fn loading_trial(ids: &[&str], reached: &[&str]) -> Trial {
        let tests = ids.iter().map(|id| Candidate {
            test: known(id, 10),
            reached: reached.contains(id),
        });
        Trial::new(tests.collect(), MUTANT, true, false)
    }

    /// As `done`, for a job that loaded the file.
    fn done_loading(tests: Vec<TestResult>) -> Ended {
        match done(tests) {
            Ended::Done(result) => Ended::Done(JobResult {
                loading: vec![MUTANT],
                ..result
            }),
            other => other,
        }
    }

    fn known(id: &str, millis: u64) -> KnownTest {
        KnownTest {
            id: id.to_string(),
            millis,
        }
    }

    fn result(id: &str, passed: bool, reached: &[u32]) -> TestResult {
        TestResult {
            id: id.to_string(),
            passed,
            skipped: false,
            skip: None,
            message: String::new(),
            millis: 1,
            reached: reached.to_vec(),
        }
    }

    fn pass(id: &str) -> TestResult {
        result(id, true, &[MUTANT])
    }

    fn fail(id: &str) -> TestResult {
        result(id, false, &[MUTANT])
    }

    fn done(tests: Vec<TestResult>) -> Ended {
        Ended::Done(JobResult {
            tests,
            loading: Vec::new(),
            reached_others: false,
            loaded: Vec::new(),
            peak_bytes: 0,
            lost_process: false,
        })
    }

    fn after(finished: Vec<TestResult>) -> Unfinished {
        Unfinished {
            finished,
            ..Unfinished::default()
        }
    }

    /// The tests that run next.
    fn tests_of(trial: &Trial) -> Vec<String> {
        match trial.next() {
            Step::Run { tests, .. } => tests,
            other => panic!("no job but {other:?}"),
        }
    }

    fn outcome_of(trial: &Trial) -> Outcome {
        match trial.next() {
            Step::Finished(outcome) => outcome,
            other => panic!("not finished but {other:?}"),
        }
    }

    fn killed(test: &str) -> Outcome {
        Outcome::Killed {
            test: test.to_string(),
        }
    }

    fn not_measured(reason: &'static str) -> Outcome {
        Outcome::NotMeasured { reason }
    }

    #[test]
    fn survives_when_all_tests_pass_in_one_job() {
        let mut trial = trial(&["a", "b"]);
        assert_eq!(tests_of(&trial), ["a", "b"]);
        trial.record(done(vec![pass("a"), pass("b")]));
        assert_eq!(outcome_of(&trial), Outcome::Survived { tests_run: 2 });
    }

    #[test]
    fn slow_tests_come_last_and_small_differences_do_not_matter() {
        let tests = vec![
            reaching("slow", 15_000),
            reaching("b", 30),
            reaching("a", 2),
            reaching("c", 1500),
        ];
        let trial = Trial::new(tests, MUTANT, false, false);
        assert_eq!(tests_of(&trial), ["b", "a", "c", "slow"]);
        let Step::Run { limit, .. } = trial.next() else {
            panic!("nothing has run yet");
        };
        assert_eq!(limit, Duration::from_millis(3 * 16_532 + 2000));
    }

    #[test]
    fn load_during_the_first_run_does_not_change_the_order() {
        // The first one starts Python. Measured with the machine at rest and busy.
        for (starts, quick) in [(52, 2), (144, 8), (167, 3)] {
            let tests = vec![reaching("starts", starts), reaching("quick", quick)];
            let trial = Trial::new(tests, MUTANT, false, false);
            assert_eq!(tests_of(&trial), ["starts", "quick"], "{starts} ms");
        }
    }

    #[test]
    fn first_test_that_fails_is_a_kill_at_once() {
        for end in [done(vec![fail("a")]), Ended::Died(after(vec![]))] {
            let mut trial = trial(&["a", "b"]);
            trial.record(end);
            assert_eq!(outcome_of(&trial), killed("a"));
        }
        let mut trial = trial(&["a", "b"]);
        trial.record(Ended::TimedOut(Some(after(vec![]))));
        assert_eq!(outcome_of(&trial), Outcome::TimedOut);
    }

    #[test]
    fn end_before_the_first_test_is_not_a_kill() {
        let mut trial = trial(&["a", "b"]);
        trial.record(Ended::Died(Unfinished {
            before_first: true,
            ..after(vec![])
        }));
        let reason = reason::NO_JOB;
        assert_eq!(outcome_of(&trial), Outcome::NotMeasured { reason });
    }

    #[test]
    fn while_loading_a_process_that_ends_or_hangs_has_to_do_so_twice() {
        let died = || Ended::Died(after(vec![]));
        let hung = || Ended::TimedOut(Some(after(vec![])));
        let ends: [(fn() -> Ended, Outcome); 2] = [
            (|| Ended::Died(after(vec![])), killed("a")),
            (|| Ended::TimedOut(Some(after(vec![]))), Outcome::TimedOut),
        ];
        for (end, expected) in ends {
            let mut trial = loading_trial(&["a"], &["a"]);
            trial.record(end());
            assert_eq!(check_of(&trial), ["a"]);
            trial.record_check(true);
            assert_eq!(tests_of(&trial), ["a"]);
            trial.record(end());
            assert_eq!(outcome_of(&trial), expected);

            // It passes the second time.
            let mut trial = loading_trial(&["a"], &["a"]);
            trial.record(end());
            trial.record_check(true);
            trial.record(done(vec![pass("a")]));
            assert_eq!(outcome_of(&trial), Outcome::Survived { tests_run: 1 });

            // The test goes wrong without the mutant too.
            let mut trial = loading_trial(&["a"], &["a"]);
            trial.record(end());
            trial.record_check(false);
            let reason = reason::NOT_CONFIRMED;
            assert_eq!(outcome_of(&trial), Outcome::NotMeasured { reason });
        }
        let mut trial = loading_trial(&["a"], &["a"]);
        trial.record(died());
        trial.record_check(true);
        trial.record(hung());
        let reason = reason::TWO_WAYS;
        assert_eq!(outcome_of(&trial), Outcome::NotMeasured { reason });
    }

    /// The three ways in which the second of four tests can go wrong.
    fn second_goes_wrong() -> [Ended; 3] {
        [
            done(vec![pass("a"), fail("b")]),
            Ended::Died(after(vec![pass("a")])),
            Ended::TimedOut(Some(after(vec![pass("a")]))),
        ]
    }

    /// The tests that have to pass without the mutant.
    fn check_of(trial: &Trial) -> Vec<String> {
        match trial.next() {
            Step::Check { tests, upto } => {
                tests[..upto].iter().map(|test| test.id.clone()).collect()
            }
            other => panic!("no check but {other:?}"),
        }
    }

    #[test]
    fn later_test_that_goes_wrong_is_a_kill_when_the_same_tests_pass_without_the_mutant() {
        let outcomes = [killed("b"), killed("b"), Outcome::TimedOut];
        for (end, outcome) in second_goes_wrong().into_iter().zip(outcomes) {
            let mut trial = trial(&["a", "b", "c", "d"]);
            trial.record(end);
            assert_eq!(check_of(&trial), ["a", "b"]);
            trial.record_check(true);
            assert_eq!(outcome_of(&trial), outcome);
            assert_eq!(trial.decided_by().unwrap().id, "b");
        }
    }

    #[test]
    fn tests_that_disturb_each_other_run_one_by_one() {
        for end in second_goes_wrong() {
            let mut trial = trial(&["a", "b", "c", "d"]);
            trial.record(end);
            trial.record_check(false);
            for id in ["b", "c", "d"] {
                assert_eq!(tests_of(&trial), [id]);
                trial.record(done(vec![pass(id)]));
            }
            assert_eq!(outcome_of(&trial), Outcome::Survived { tests_run: 4 });
            assert_eq!(trial.decided_by(), None);
        }
    }

    #[test]
    fn one_by_one_a_failure_is_a_kill() {
        let mut trial = trial(&["a", "b", "c"]);
        trial.record(done(vec![pass("a"), fail("b")]));
        trial.record_check(false);
        trial.record(done(vec![pass("b")]));
        trial.record(Ended::Died(after(vec![])));
        assert_eq!(outcome_of(&trial), killed("c"));
    }

    #[test]
    fn pass_without_reaching_the_mutant_is_tried_again_alone() {
        let mut trial = trial(&["fills", "checks"]);
        trial.record(done(vec![pass("fills"), result("checks", true, &[])]));
        assert_eq!(tests_of(&trial), ["checks"]);
        trial.record(done(vec![fail("checks")]));
        assert_eq!(outcome_of(&trial), killed("checks"));
    }

    #[test]
    fn mutant_that_no_job_reaches_is_not_measured() {
        let unreached = |id, passed| result(id, passed, &[]);
        let mut passes = trial(&["a", "b"]);
        passes.record(done(vec![unreached("a", true), unreached("b", true)]));
        for id in ["a", "b"] {
            assert_eq!(tests_of(&passes), [id]);
            passes.record(done(vec![unreached(id, true)]));
        }
        assert_eq!(outcome_of(&passes), not_measured(reason::NOT_REACHED_AGAIN));

        // Nor can it be what makes a test fail.
        let mut fails = trial(&["a"]);
        fails.record(done(vec![unreached("a", false)]));
        assert_eq!(outcome_of(&fails), not_measured(reason::NOT_REACHED_AGAIN));

        // Another test that reaches it says nothing about this one.
        for first in [["a", "b"], ["b", "a"]] {
            let mut one = trial(&first);
            let both = first.map(|id| {
                if id == "a" {
                    pass(id)
                } else {
                    unreached(id, true)
                }
            });
            one.record(done(both.to_vec()));
            assert_eq!(tests_of(&one), ["b"]);
            one.record(done(vec![unreached("b", true)]));
            assert_eq!(outcome_of(&one), not_measured(reason::NOT_REACHED_AGAIN));
        }
    }

    #[test]
    fn test_without_a_valid_result_does_not_hide_a_kill_by_another() {
        let mut later = trial(&["a", "b", "c"]);
        later.record(done(vec![
            result("a", true, &[]),
            result("b", true, &[]),
            pass("c"),
        ]));
        later.record(done(vec![result("a", true, &[])]));
        later.record(done(vec![fail("b")]));
        assert_eq!(outcome_of(&later), killed("b"));

        // Fails without having reached it, so the tests after it still have to run.
        let mut first = trial(&["a", "b"]);
        first.record(done(vec![result("a", false, &[])]));
        assert_eq!(tests_of(&first), ["b"]);
        first.record(done(vec![fail("b")]));
        assert_eq!(outcome_of(&first), killed("b"));

        let mut second = trial(&["a", "b", "c"]);
        second.record(done(vec![result("a", true, &[]), result("b", false, &[])]));
        for id in ["a", "b", "c"] {
            assert_eq!(tests_of(&second), [id]);
            second.record(done(vec![pass(id)]));
        }
        assert_eq!(outcome_of(&second), Outcome::Survived { tests_run: 3 });
    }

    #[test]
    fn mutant_in_loading_code_has_to_be_reached_while_loading() {
        let end = |loading| match done(vec![result("a", true, &[])]) {
            Ended::Done(result) => Ended::Done(JobResult { loading, ..result }),
            other => other,
        };
        for (loading, outcome) in [
            (vec![MUTANT], Outcome::Survived { tests_run: 1 }),
            (vec![], not_measured(reason::NOT_REACHED_AGAIN)),
        ] {
            let mut trial = Trial::new(vec![reaching("a", 1)], MUTANT, true, false);
            trial.record(end(loading));
            assert_eq!(outcome_of(&trial), outcome);
        }
    }

    #[test]
    fn test_that_never_reached_the_mutant_only_has_to_pass_alone() {
        let survived = Outcome::Survived { tests_run: 2 };
        let quiet = |id| result(id, true, &[]);

        // The tests disturb each other.
        let mut trial = loading_trial(&["lazy", "clean"], &["lazy"]);
        trial.record(done_loading(vec![
            quiet("lazy"),
            result("clean", false, &[]),
        ]));
        trial.record_check(false);
        assert_eq!(tests_of(&trial), ["clean"]);
        trial.record(done(vec![quiet("clean")]));
        assert_eq!(outcome_of(&trial), survived);

        // Their process ended, and then nobody knows what the first ones had loaded.
        let mut trial = loading_trial(&["clean", "lazy"], &["lazy"]);
        trial.record(Ended::Died(after(vec![quiet("clean")])));
        trial.record_check(false);
        assert_eq!(tests_of(&trial), ["clean"]);
        trial.record(done(vec![quiet("clean")]));
        assert_eq!(tests_of(&trial), ["lazy"]);
        trial.record(done_loading(vec![quiet("lazy")]));
        assert_eq!(outcome_of(&trial), survived);
    }

    #[test]
    fn test_that_never_reached_the_mutant_does_not_vouch_for_the_others() {
        let quiet = |id, passed| done(vec![result(id, passed, &[])]);
        let halfway = || {
            let mut trial = loading_trial(&["clean", "lazy"], &["lazy"]);
            trial.record(Ended::Died(after(vec![result("clean", true, &[])])));
            trial.record_check(false);
            trial
        };
        let mut gone = halfway();
        gone.record(quiet("clean", true));
        gone.record(quiet("lazy", true));
        assert_eq!(outcome_of(&gone), not_measured(reason::NOT_REACHED_AGAIN));

        // It fails without the mutant, so that is not what made it fail.
        let mut fails = halfway();
        fails.record(quiet("clean", false));
        fails.record(done_loading(vec![result("lazy", true, &[])]));
        assert_eq!(outcome_of(&fails), not_measured(reason::NO_RESULT));

        // No test that reached it is left.
        let mut nobody = loading_trial(&["clean"], &[]);
        nobody.record(quiet("clean", true));
        assert_eq!(outcome_of(&nobody), not_measured(reason::NO_RESULT));
    }

    #[test]
    fn missing_results_are_never_a_survivor() {
        let mut short = trial(&["a", "b"]);
        short.record(done(vec![pass("a")]));
        assert_eq!(outcome_of(&short), not_measured(reason::NO_RESULT));

        let mut other = trial(&["a", "b"]);
        other.record(done(vec![pass("a"), pass("c")]));
        assert_eq!(outcome_of(&other), not_measured(reason::NO_RESULT));

        for end in [Ended::Failed { signal: None }, Ended::TimedOut(None)] {
            let mut trial = trial(&["a"]);
            trial.record(end);
            assert_eq!(outcome_of(&trial), not_measured(reason::NO_JOB));
        }
        let none = Trial::new(Vec::new(), MUTANT, true, false);
        assert_eq!(outcome_of(&none), not_measured(reason::NO_TEST));
    }

    fn stopped_by(signal: i32, finished: Vec<TestResult>) -> Ended {
        Ended::Died(Unfinished {
            signal: Some(Signal::Number(signal)),
            ..after(finished)
        })
    }

    #[test]
    fn process_stopped_by_term_or_kill_is_run_again_before_it_is_a_kill() {
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let mut trial = trial(&["a", "b"]);
            trial.record(stopped_by(signal, vec![pass("a")]));
            // The same job again, from its first test, and not a check or a verdict.
            assert_eq!(tests_of(&trial), ["a", "b"], "{signal}");
            trial.record(done(vec![pass("a"), pass("b")]));
            assert_eq!(outcome_of(&trial), Outcome::Survived { tests_run: 2 });
        }
    }

    #[test]
    fn every_job_is_run_again_once_when_a_signal_stopped_it() {
        let mut trial = trial(&["a", "b", "c"]);
        trial.record(stopped_by(libc::SIGTERM, vec![]));
        trial.record(done(vec![pass("a"), fail("b")]));
        trial.record_check(false);
        // `b` alone is another job, and it gets its own second chance.
        assert_eq!(tests_of(&trial), ["b"]);
        trial.record(stopped_by(libc::SIGTERM, vec![]));
        assert_eq!(tests_of(&trial), ["b"]);
        trial.record(done(vec![pass("b")]));
        assert_eq!(tests_of(&trial), ["c"]);
    }

    #[test]
    fn jobs_are_run_again_a_few_times_only_and_the_next_signal_is_not_a_kill() {
        let tests: Vec<String> = (0..10).map(|n| format!("t{n}")).collect();
        let names: Vec<&str> = tests.iter().map(String::as_str).collect();
        let mut trial = trial(&names);
        trial.record(done(vec![pass("t0"), fail("t1")]));
        trial.record_check(false);
        // Each job of one test is stopped the first time and passes the second time.
        let mut reruns = 0;
        loop {
            let job = tests_of(&trial);
            trial.record(stopped_by(libc::SIGTERM, vec![]));
            if matches!(trial.next(), Step::Finished(_)) {
                break;
            }
            assert_eq!(tests_of(&trial), job);
            reruns += 1;
            trial.record(done(vec![pass(&job[0])]));
        }
        assert_eq!(reruns, 3);
        let Outcome::NotMeasured { reason } = outcome_of(&trial) else {
            panic!("{:?}", outcome_of(&trial));
        };
        assert!(reason.contains("signal 15 (SIGTERM)"), "{reason}");
        assert_eq!(trial.decided_by(), None);
    }

    #[test]
    fn signal_to_pytest_is_judged_as_one_to_the_job() {
        let failed = || Ended::Failed {
            signal: Some(Signal::Number(libc::SIGKILL)),
        };
        let mut once = trial(&["a"]);
        once.record(failed());
        assert_eq!(tests_of(&once), ["a"]);
        once.record(done(vec![pass("a")]));
        assert_eq!(outcome_of(&once), Outcome::Survived { tests_run: 1 });

        let mut twice = trial(&["a"]);
        twice.record(failed());
        twice.record(failed());
        assert_eq!(outcome_of(&twice), not_measured(reason::NO_JOB));
    }

    #[test]
    fn process_that_is_stopped_again_by_the_same_job_is_the_mutant() {
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let mut trial = trial(&["a", "b"]);
            trial.record(stopped_by(signal, vec![]));
            trial.record(stopped_by(signal, vec![]));
            assert_eq!(outcome_of(&trial), killed("a"), "{signal}");
        }
    }

    #[test]
    fn other_signals_are_the_mutant_at_once() {
        for signal in [libc::SIGSEGV, libc::SIGABRT, libc::SIGINT] {
            let mut trial = trial(&["a", "b"]);
            trial.record(stopped_by(signal, vec![]));
            assert_eq!(outcome_of(&trial), killed("a"), "{signal}");
        }
    }

    #[test]
    fn lost_process_spoils_a_survivor_and_not_a_kill() {
        let lost = |tests| match done(tests) {
            Ended::Done(result) => Ended::Done(JobResult {
                lost_process: true,
                ..result
            }),
            other => other,
        };
        let mut survivor = trial(&["a"]);
        survivor.record(lost(vec![pass("a")]));
        assert_eq!(outcome_of(&survivor), not_measured(reason::LOST_PROCESS));

        let mut kill = trial(&["a"]);
        kill.record(lost(vec![fail("a")]));
        assert_eq!(outcome_of(&kill), killed("a"));

        // Known from the first run, or from a job that ended halfway.
        let mut before = Trial::new(vec![reaching("a", 1)], MUTANT, false, true);
        before.record(done(vec![pass("a")]));
        assert_eq!(outcome_of(&before), not_measured(reason::LOST_PROCESS));
        let mut halfway = trial(&["a", "b"]);
        halfway.record(Ended::Died(Unfinished {
            finished: vec![pass("a")],
            lost_process: true,
            ..Unfinished::default()
        }));
        halfway.record_check(false);
        halfway.record(done(vec![pass("b")]));
        assert_eq!(outcome_of(&halfway), not_measured(reason::LOST_PROCESS));
    }
}
