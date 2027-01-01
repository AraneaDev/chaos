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
use super::trial::{self, Ended, KnownTest, Repeat};
use super::{Board, Failure, reason};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::process::Signal;
use crate::python::session::Job;
use std::collections::{BTreeMap, BTreeSet};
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
    /// Which test noticed each mutant, and how it can do so again, when it can.
    repeats: BTreeMap<u32, (String, Repeat)>,
    while_loading: Vec<u32>,
}

impl ToConfirm {
    /// `repeat` is as in `Trial`.
    pub fn add(&mut self, mutant: u32, noticed: Noticed, repeat: Repeat) {
        match noticed {
            Noticed::By(test) => {
                if !repeat.tests.is_empty() {
                    self.repeats.insert(mutant, (test.id.clone(), repeat));
                }
                let entry = self.tests.entry(test.id);
                entry.or_insert((test.millis, Vec::new())).1.push(mutant);
            }
            Noticed::WhileLoading => self.while_loading.push(mutant),
        }
    }

    pub fn needs_start(&self) -> bool {
        !self.while_loading.is_empty()
    }

    /// The time to keep free for the checks, when a test that takes `running` milliseconds may
    /// come to need one too. `start` is how long a session takes to start, if that is needed.
    pub fn time_needed(&self, start: Duration, running: Option<u64>) -> Duration {
        let tests = self.tests.values().map(|(millis, _)| *millis);
        let each = tests
            .chain(running)
            .map(|millis| Duration::from_millis(2 * millis + 50));
        each.sum::<Duration>() + 2 * start
    }
}

/// Runs the checks. Kills that cannot be confirmed become `NotMeasured`. False when there
/// was no time for all of them.
pub async fn confirm<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &Board<P>,
) -> Result<bool, Failure> {
    env.keep_free(Duration::ZERO);
    let ToConfirm {
        tests,
        repeats,
        while_loading,
    } = board.take_to_confirm();
    // A test that fails now and then can pass the check by chance. When there is time enough, it also
    // has to fail again with its mutants, see `repeats.rs`.
    let usual = trial::limit(tests.values().map(|(millis, _)| *millis).sum());
    let has_time = env.left() > 6 * usual;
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
    if has_time {
        let mut turns = board.take_repeats();
        let caught = repeats.iter();
        turns.start(caught.map(|(id, (test, repeat))| (test.clone(), *id, repeat.way.clone())));
        while let Some(turn) = turns.next() {
            match fail_again(lane, turn, &repeats).await {
                Ok(passed) => {
                    for test in passed {
                        turns.has_passed(&test);
                        board.is_flaky(&test);
                    }
                }
                Err(Halt::Failed(failure)) => return Err(failure),
                Err(Halt::Deadline | Halt::Memory) => break,
            }
        }
        board.keep_repeats(turns);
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
            let checked = passes_alone(lane, test.clone(), millis).await;
            if matches!(checked, Ok(Checked::Fails)) {
                board.is_flaky(&test);
            }
            note(mutants, checked)?;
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
        each: Vec::new(),
        stop_at_first_failure: true,
    };
    Ok(match lane.run_plain(job, trial::limit(millis)).await? {
        Ended::Stopped(signal) => Checked::Stopped(signal),
        end if every_one_passed(std::iter::once(&test), &end) => Checked::Passes,
        _ => Checked::Fails,
    })
}

/// Runs each of these tests with its mutant, first all in one job. Gives those that pass now.
async fn fail_again(
    lane: &mut Lane<'_>,
    mut turn: BTreeMap<String, u32>,
    repeats: &BTreeMap<u32, (String, Repeat)>,
) -> Result<Vec<String>, Halt> {
    if turn.len() > 1 {
        let failed = fail_together(lane, &turn, repeats).await?;
        turn.retain(|test, _| !failed.contains(test));
    }
    let mut passed = Vec::new();
    for (test, id) in turn {
        let tests = &repeats[&id].1.tests;
        // Alone, or after the others when it passes alone.
        let alone = &tests[tests.len().saturating_sub(1)..];
        let fails = fails_with(lane, id, alone).await?
            || (tests.len() > 1 && fails_with(lane, id, tests).await?);
        if !fails {
            passed.push(test);
        }
    }
    Ok(passed)
}

/// Runs these tests in one job, each with its own mutant. Gives those that fail.
async fn fail_together(
    lane: &mut Lane<'_>,
    turn: &BTreeMap<String, u32>,
    repeats: &BTreeMap<u32, (String, Repeat)>,
) -> Result<BTreeSet<String>, Halt> {
    let job = Job {
        active: 0,
        tests: turn.keys().cloned().collect(),
        each: turn.values().copied().collect(),
        stop_at_first_failure: false,
    };
    let last = turn.values().filter_map(|id| repeats[id].1.tests.last());
    let limit = trial::limit(last.map(|test| test.millis).sum());
    let results = lane.run(job, limit).await?.results();
    let failed = results.into_iter().filter(|test| {
        let id = turn.get(&test.id);
        !test.passed && id.is_some_and(|id| test.reached.contains(id))
    });
    Ok(failed.map(|test| test.id).collect())
}

async fn fails_with(lane: &mut Lane<'_>, mutant: u32, tests: &[KnownTest]) -> Result<bool, Halt> {
    let job = Job {
        active: mutant,
        tests: tests.iter().map(|test| test.id.clone()).collect(),
        each: Vec::new(),
        stop_at_first_failure: true,
    };
    let limit = trial::limit(tests.iter().map(|test| test.millis).sum());
    let end = lane.run(job, limit).await?;
    Ok(!every_one_passed(tests.iter().map(|test| &test.id), &end))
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
        each: Vec::new(),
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
                skip: None,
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
