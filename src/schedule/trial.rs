//! What to run for one mutant, and what each result means. Runs nothing itself, so that
//! every decision can be tested without pytest.

use super::reason;
use crate::mutant::Outcome;
use crate::python::session::{JobResult, TestResult, Unfinished};
use std::collections::VecDeque;
use std::time::Duration;

/// A test that has passed alone with nothing active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownTest {
    pub id: String,
    /// How long it took then.
    pub millis: u64,
}

/// How a job with the mutant active ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Done(JobResult),
    /// Its process ended by itself while a test was running.
    Died(Unfinished),
    /// It was stopped at its limit, `None` when no test had started.
    TimedOut(Option<Unfinished>),
    /// It could not be run.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Run these tests in one new child, up to the first that fails.
    Run {
        tests: Vec<String>,
        limit: Duration,
    },
    Finished(Outcome),
}

/// The test of one mutant. First all its tests share one child. From the first moment that
/// a result can be the fault of an earlier test in that child, every test gets its own.
pub struct Trial {
    tests: Vec<KnownTest>,
    /// The mutant, when a pass in a shared child only counts if the test reached it there.
    reaches: Option<u32>,
    passed: Vec<bool>,
    /// Positions in `tests`. The first job is the next or the running one.
    jobs: VecDeque<Vec<usize>>,
    lost: bool,
    outcome: Option<Outcome>,
}

impl Trial {
    /// `reaches` is `None` for a mutant that is reached while the project loads. `lost` is
    /// set when a process could not be measured in the first run, so that there may be more
    /// tests that reach the mutant.
    pub fn new(mut tests: Vec<KnownTest>, reaches: Option<u32>, lost: bool) -> Trial {
        tests.sort_by_key(|test| speed(test.millis));
        Trial {
            passed: vec![false; tests.len()],
            jobs: VecDeque::from([(0..tests.len()).collect()]),
            outcome: tests.is_empty().then_some(Outcome::NotMeasured {
                reason: reason::NO_TEST,
            }),
            tests,
            reaches,
            lost,
        }
    }

    /// Leaves tests out. Only before the first job.
    pub fn keep_only(&mut self, keep: impl Fn(&str) -> bool) {
        let kept = self.tests.drain(..).filter(|test| keep(&test.id)).collect();
        *self = Trial::new(kept, self.reaches, self.lost);
    }

    /// The next step, the same one until `record` is called.
    pub fn next(&self) -> Step {
        if let Some(outcome) = &self.outcome {
            return Step::Finished(outcome.clone());
        }
        match self.jobs.front() {
            Some(job) => Step::Run {
                tests: job.iter().map(|&t| self.tests[t].id.clone()).collect(),
                limit: limit(job.iter().map(|&t| self.tests[t].millis).sum()),
            },
            None => Step::Finished(self.all_passed()),
        }
    }

    fn all_passed(&self) -> Outcome {
        let reason = if self.passed.contains(&false) {
            reason::NO_RESULT
        } else if self.lost {
            reason::LOST_PROCESS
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
        match end {
            Ended::Done(result) => {
                self.lost |= result.lost_process;
                if let Some(failed) = self.note_passes(&job, &result.tests) {
                    self.blame(&job, failed, false);
                }
            }
            Ended::Died(at) => {
                self.lost |= at.lost_process;
                self.note_passes(&job, &at.finished);
                self.blame(&job, at.finished.len(), false);
            }
            Ended::TimedOut(Some(at)) => {
                self.lost |= at.lost_process;
                self.note_passes(&job, &at.finished);
                self.blame(&job, at.finished.len(), true);
            }
            Ended::TimedOut(None) | Ended::Failed => {
                self.outcome = Some(Outcome::NotMeasured {
                    reason: reason::NO_JOB,
                });
            }
        }
    }

    /// Notes the tests that passed and returns the position in `job` of one that failed.
    fn note_passes(&mut self, job: &[usize], results: &[TestResult]) -> Option<usize> {
        for (position, (&test, result)) in job.iter().zip(results).enumerate() {
            if result.id != self.tests[test].id {
                // Stays without a result, which ends as `NO_RESULT`.
                break;
            }
            if !result.passed {
                return Some(position);
            }
            // An earlier test in the child can have filled a cache, and then this one no
            // longer runs the mutant. Its pass says something only when it did, or alone.
            let counts = job.len() == 1
                || self
                    .reaches
                    .is_none_or(|mutant| result.reached.contains(&mutant));
            if counts {
                self.passed[test] = true;
            } else {
                self.jobs.push_back(vec![test]);
            }
        }
        None
    }

    /// The test at `position` in `job` failed, or the child ended or hung while it ran.
    fn blame(&mut self, job: &[usize], position: usize, hung: bool) {
        let Some(&test) = job.get(position) else {
            return;
        };
        if position == 0 {
            // Nothing ran before it, so it was the mutant: without it this test passes.
            self.outcome = Some(if hung {
                Outcome::TimedOut
            } else {
                Outcome::Killed {
                    test: self.tests[test].id.clone(),
                }
            });
            return;
        }
        self.jobs.push_front(vec![test]);
        self.jobs
            .extend(job[position + 1..].iter().map(|&test| vec![test]));
    }
}

/// How long a job may take whose tests took `millis` together with nothing active.
pub fn limit(millis: u64) -> Duration {
    Duration::from_millis(millis.saturating_mul(3).saturating_add(2000))
}

/// Tests run by order of size only, and within that in file order. Sorting by the exact time
/// would give another order, and so another failing test, on every run.
fn speed(millis: u64) -> u32 {
    millis.max(10).ilog10()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MUTANT: u32 = 7;

    fn trial(ids: &[&str]) -> Trial {
        let tests = ids.iter().map(|id| known(id, 10)).collect();
        Trial::new(tests, Some(MUTANT), false)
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
            loaded: Vec::new(),
            peak_bytes: 0,
            lost_process: false,
        })
    }

    fn after(finished: Vec<TestResult>) -> Unfinished {
        Unfinished {
            finished,
            lost_process: false,
        }
    }

    /// The tests that run next.
    fn tests_of(trial: &Trial) -> Vec<String> {
        match trial.next() {
            Step::Run { tests, .. } => tests,
            Step::Finished(outcome) => panic!("finished: {outcome:?}"),
        }
    }

    fn outcome_of(trial: &Trial) -> Outcome {
        match trial.next() {
            Step::Finished(outcome) => outcome,
            Step::Run { tests, .. } => panic!("still runs {tests:?}"),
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
            known("slow", 5000),
            known("b", 30),
            known("a", 2),
            known("c", 400),
        ];
        let trial = Trial::new(tests, Some(MUTANT), false);
        assert_eq!(tests_of(&trial), ["b", "a", "c", "slow"]);
        let Step::Run { limit, .. } = trial.next() else {
            panic!("nothing has run yet");
        };
        assert_eq!(limit, Duration::from_millis(3 * 5432 + 2000));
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

    /// The three ways in which the second of four tests can go wrong.
    fn second_goes_wrong() -> [Ended; 3] {
        [
            done(vec![pass("a"), fail("b")]),
            Ended::Died(after(vec![pass("a")])),
            Ended::TimedOut(Some(after(vec![pass("a")]))),
        ]
    }

    #[test]
    fn later_test_that_goes_wrong_is_confirmed_alone() {
        for end in second_goes_wrong() {
            let mut trial = trial(&["a", "b", "c", "d"]);
            trial.record(end);
            assert_eq!(tests_of(&trial), ["b"]);
            trial.record(done(vec![fail("b")]));
            assert_eq!(outcome_of(&trial), killed("b"));
        }
    }

    #[test]
    fn earlier_test_at_fault_means_the_rest_runs_one_by_one() {
        for end in second_goes_wrong() {
            let mut trial = trial(&["a", "b", "c", "d"]);
            trial.record(end);
            for id in ["b", "c", "d"] {
                assert_eq!(tests_of(&trial), [id]);
                trial.record(done(vec![pass(id)]));
            }
            assert_eq!(outcome_of(&trial), Outcome::Survived { tests_run: 4 });
        }
    }

    #[test]
    fn one_by_one_a_failure_is_a_kill() {
        let mut trial = trial(&["a", "b", "c"]);
        trial.record(done(vec![pass("a"), fail("b")]));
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
    fn pass_alone_counts_also_for_a_test_that_skips_itself() {
        let mut trial = trial(&["a", "b"]);
        trial.record(done(vec![pass("a"), result("b", true, &[])]));
        trial.record(done(vec![result("b", true, &[])]));
        assert_eq!(outcome_of(&trial), Outcome::Survived { tests_run: 2 });
    }

    #[test]
    fn missing_results_are_never_a_survivor() {
        let mut short = trial(&["a", "b"]);
        short.record(done(vec![pass("a")]));
        assert_eq!(outcome_of(&short), not_measured(reason::NO_RESULT));

        let mut other = trial(&["a", "b"]);
        other.record(done(vec![pass("a"), pass("c")]));
        assert_eq!(outcome_of(&other), not_measured(reason::NO_RESULT));

        for end in [Ended::Failed, Ended::TimedOut(None)] {
            let mut trial = trial(&["a"]);
            trial.record(end);
            assert_eq!(outcome_of(&trial), not_measured(reason::NO_JOB));
        }
        let none = Trial::new(Vec::new(), None, false);
        assert_eq!(outcome_of(&none), not_measured(reason::NO_TEST));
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
        let mut before = Trial::new(vec![known("a", 1)], Some(MUTANT), true);
        before.record(done(vec![pass("a")]));
        assert_eq!(outcome_of(&before), not_measured(reason::LOST_PROCESS));
        let mut halfway = trial(&["a", "b"]);
        halfway.record(Ended::Died(Unfinished {
            finished: vec![pass("a")],
            lost_process: true,
        }));
        halfway.record(done(vec![pass("b")]));
        assert_eq!(outcome_of(&halfway), not_measured(reason::LOST_PROCESS));
    }
}
