//! Putting the project back does not help against what is outside it, such as a database. So
//! before the outcomes are final, every test that has noticed a mutant has to pass again
//! without one: all of them in one job first, and each alone only when that job does not
//! pass.
//!
//! The joint job passes a test that only passes after another killing test has repaired
//! state outside the project, such as by dropping a table it left behind; that kill stands
//! (R70). The first run keeps only tests that pass alone, so this needs state outside the
//! project that a mutant job changed.

use super::lane::{Env, Halt, Lane, Open};
use super::trial::{self, Ended, KnownTest};
use super::workers::Task;
use super::{Board, Failure, Progress, reason};
use crate::mutant::Outcome;
use crate::process::Signal;
use crate::python::session::Job;
use std::collections::BTreeMap;
use std::time::Duration;

/// What a mutant was noticed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Noticed {
    By(KnownTest),
    /// The test files could not be loaded with it, or not in time.
    WhileLoading,
}

/// The tests that still have to be checked, all from the files the lane has now.
#[derive(Default)]
pub struct ToConfirm {
    /// How long each test took, and the mutants it has noticed.
    tests: BTreeMap<String, (u64, Vec<u32>)>,
    while_loading: Vec<u32>,
    /// The mutants that were noticed beside other workers and have to be tested alone first, each
    /// with the test that did so, and whether it needs a session of its own.
    waiting: BTreeMap<u32, (Option<KnownTest>, bool)>,
}

impl ToConfirm {
    pub fn wait(&mut self, task: Task, noticed: Option<&Noticed>) {
        let test = match noticed {
            Some(Noticed::By(test)) => Some(test.clone()),
            Some(Noticed::WhileLoading) | None => None,
        };
        self.waiting.insert(task.id, (test, task.while_loading));
    }

    pub fn waits_no_longer(&mut self, mutant: u32) {
        self.waiting.remove(&mutant);
    }

    /// The time to keep free for testing alone what was noticed beside others, and for the checks
    /// of the tests that did so. `start` is how long a session takes to start.
    pub fn time_alone(&self, start: Duration) -> Duration {
        let mut tests = BTreeMap::new();
        let mut alone = Duration::ZERO;
        for (test, own) in self.waiting.values() {
            let millis = test.as_ref().map_or(0, |test| test.millis);
            alone += Duration::from_millis(millis + 50);
            if *own {
                alone += start;
            }
            if let Some(test) = test.as_ref().filter(|t| !self.tests.contains_key(&t.id)) {
                tests.insert(&test.id, test.millis);
            }
        }
        let checks = tests
            .values()
            .map(|millis| Duration::from_millis(2 * millis + 50));
        alone + checks.sum::<Duration>()
    }

    pub fn add(&mut self, mutant: u32, noticed: Noticed) {
        match noticed {
            Noticed::By(test) => {
                let entry = self.tests.entry(test.id);
                entry.or_insert((test.millis, Vec::new())).1.push(mutant);
            }
            Noticed::WhileLoading => self.while_loading.push(mutant),
        }
    }

    pub fn needs_start(&self) -> bool {
        !self.while_loading.is_empty()
    }

    /// The time to keep free for the checks, when tests that take `running` milliseconds may
    /// come to need one too. `start` is how long a session takes to start, if that is needed.
    pub fn time_needed(&self, start: Duration, running: impl Iterator<Item = u64>) -> Duration {
        let tests = self.tests.values().map(|(millis, _)| *millis);
        let each = tests
            .chain(running)
            .map(|millis| Duration::from_millis(2 * millis + 50));
        each.sum::<Duration>() + 2 * start
    }
}

/// Runs the checks. Kills that cannot be confirmed become `NotMeasured`. False when there
/// was no time for all of them.
pub async fn confirm<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &Board<P>,
) -> Result<bool, Failure> {
    env.keep_free(Duration::ZERO);
    let ToConfirm {
        tests,
        while_loading,
        ..
    } = board.take_to_confirm();
    let mut in_time = true;
    let mut note = |mutants: Vec<u32>, passes: Result<Checked, Halt>| {
        let reason = match passes {
            Ok(Checked::Passes) => return Ok(()),
            Ok(Checked::Fails) => reason::NOT_CONFIRMED,
            Ok(Checked::Stopped(signal)) => reason::stopped(signal),
            Err(Halt::Deadline) => {
                in_time = false;
                reason::NO_TIME_TO_CONFIRM
            }
            Err(Halt::Memory) => reason::NO_MEMORY,
            Err(Halt::Failed(failure)) => return Err(failure),
        };
        for id in mutants {
            board.set(id, Outcome::NotMeasured { reason });
        }
        Ok(())
    };
    if !while_loading.is_empty() {
        let files = lane.files().to_vec();
        let open = lane.open(&files, lane.start_limit(), false).await;
        let checked = open.map(|open| match open {
            Open::Ready { .. } => Checked::Passes,
            Open::Broken { .. } | Open::TimedOut => Checked::Fails,
            Open::Stopped(signal) => Checked::Stopped(signal),
        });
        note(while_loading, checked)?;
    }
    // All at once first: one job instead of one for each. Only when that does not pass, each
    // is run alone as before, so the outcomes and the name of a failing test stay the same.
    let mut together = false;
    if tests.len() > 1 {
        board.count_confirm_job();
        match passes_together(lane, &tests).await {
            Ok(true) => together = true,
            // No time is left for the checks alone either. This loses the kills of tests that
            // a loop of single checks could still have confirmed before the end: accepted,
            // because the joint job needs less time than the loop and a deadline here means
            // a hang or a misjudged reserve.
            Err(Halt::Deadline) => {
                let mutants = tests.into_values().flat_map(|(_, mutants)| mutants);
                note(mutants.collect(), Err(Halt::Deadline))?;
                return Ok(false);
            }
            Err(Halt::Failed(failure)) => return Err(failure),
            // A test that fails after another, takes too long, or ends the process: the checks
            // alone tell which, and whether it counts.
            Ok(false) | Err(Halt::Memory) => {}
        }
    }
    if !together {
        for (test, (millis, mutants)) in tests {
            board.count_confirm_job();
            note(mutants, passes_alone(lane, test, millis).await)?;
        }
    }
    Ok(in_time)
}

/// What a check without the mutant gave.
enum Checked {
    Passes,
    Fails,
    /// As `Ended::Stopped`.
    Stopped(Signal),
}

async fn passes_alone(lane: &mut Lane<'_>, test: String, millis: u64) -> Result<Checked, Halt> {
    let job = Job {
        active: 0,
        tests: vec![test.clone()],
        stop_at_first_failure: true,
    };
    Ok(match lane.run_plain(job, trial::limit(millis)).await? {
        Ended::Stopped(signal) => Checked::Stopped(signal),
        end if every_one_passed(std::iter::once(&test), &end) => Checked::Passes,
        _ => Checked::Fails,
    })
}

/// Whether all the tests pass one after the other in one job, in the order of their names. A
/// signal needs no judge here: without a yes, each test is checked alone.
async fn passes_together(
    lane: &mut Lane<'_>,
    tests: &BTreeMap<String, (u64, Vec<u32>)>,
) -> Result<bool, Halt> {
    let job = Job {
        active: 0,
        tests: tests.keys().cloned().collect(),
        stop_at_first_failure: true,
    };
    let usual = tests.values().map(|(millis, _)| *millis).sum();
    let end = lane.run(job, trial::limit(usual)).await?;
    Ok(every_one_passed(tests.keys(), &end))
}

/// True when each of `ids` is among the results and passed. A test that was not reported,
/// for example because a hook deselected it, has not passed. In a joint job it would hide
/// behind the others.
fn every_one_passed<'a>(mut ids: impl Iterator<Item = &'a String>, end: &Ended) -> bool {
    let Ended::Done(result) = end else {
        return false;
    };
    ids.all(|id| {
        result
            .tests
            .iter()
            .any(|test| test.id == *id && test.passed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python::session::{JobResult, TestResult};

    fn done(passed: &[&str]) -> Ended {
        let tests = passed
            .iter()
            .map(|id| TestResult {
                id: (*id).to_string(),
                passed: true,
                skipped: false,
                message: String::new(),
                millis: 1,
                reached: vec![],
            })
            .collect();
        Ended::Done(JobResult {
            tests,
            loading: vec![],
            reached_others: false,
            loaded: vec![],
            peak_bytes: 0,
            lost_process: false,
        })
    }

    #[test]
    fn a_test_that_was_not_reported_has_not_passed() {
        let ids = ["t::a".to_string(), "t::b".to_string()];
        assert!(every_one_passed(ids.iter(), &done(&["t::a", "t::b"])));
        assert!(!every_one_passed(ids.iter(), &done(&["t::a"])));
        assert!(!every_one_passed(ids.iter(), &done(&[])));
        assert!(!every_one_passed(
            ids.iter(),
            &Ended::Failed { signal: None }
        ));
    }
}
