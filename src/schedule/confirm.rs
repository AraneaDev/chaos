//! Putting the project back does not help against what is outside it, such as a database. So
//! before the outcomes are final, every test that has noticed a mutant has to pass once more
//! without one.

use super::lane::{Env, Halt, Lane, Open};
use super::trial::{self, Ended, KnownTest};
use super::{Board, Failure, Progress, reason};
use crate::mutant::Outcome;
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
}

impl ToConfirm {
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
    } = board.take_to_confirm();
    let mut in_time = true;
    let mut note = |mutants: Vec<u32>, passes: Result<bool, Halt>| {
        let reason = match passes {
            Ok(true) => return Ok(()),
            Ok(false) => reason::NOT_CONFIRMED,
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
        note(
            while_loading,
            open.map(|open| matches!(open, Open::Ready { .. })),
        )?;
    }
    // All at once first: one job instead of one for each. Only when that does not pass, each
    // is run alone as before, so the outcomes and the name of a failing test stay the same.
    let mut together = false;
    if tests.len() > 1 {
        board.count_confirm_job();
        match passes_together(lane, &tests).await {
            Ok(true) => together = true,
            // No time is left for the checks alone either.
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

async fn passes_alone(lane: &mut Lane<'_>, test: String, millis: u64) -> Result<bool, Halt> {
    let job = Job {
        active: 0,
        tests: vec![test],
        stop_at_first_failure: true,
    };
    let end = lane.run(job, trial::limit(millis)).await?;
    Ok(matches!(&end, Ended::Done(result) if result.tests.iter().all(|test| test.passed)))
}

/// Whether all the tests pass one after the other in one job, in the order of their names.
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
    Ok(matches!(&end, Ended::Done(result) if result.tests.iter().all(|test| test.passed)))
}
