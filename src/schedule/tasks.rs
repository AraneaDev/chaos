//! Tests the mutants one after the other. An outcome that load can change is measured once more at
//! the end, when nothing else runs.

use super::first_run::Seen;
use super::lane::{Env, Halt, Lane, UnderLoad};
use super::mutants::{Tested, in_own_session, in_shared_session};
use super::trial::Trial;
use super::{Board, Failure, reason};
use crate::listen::Listen;
use crate::mutant::Outcome;
use std::collections::BTreeSet;

/// A mutant that has to be tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Task {
    pub id: u32,
    /// It is reached while the project loads, so it needs a session of its own.
    pub while_loading: bool,
    /// How often something of it may run again after a signal.
    pub reruns_left: usize,
}

impl Task {
    fn trial(self, seen: &Seen) -> Trial {
        let tests = if self.while_loading {
            seen.all_tests(self.id)
        } else {
            seen.tests_for(self.id)
        };
        let mut trial = Trial::new(tests, self.id, self.while_loading, seen.lost);
        *trial.reruns_left() = self.reruns_left;
        trial
    }
}

/// Tests all these mutants.
pub async fn test_all<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &Seen,
    board: &Board<P>,
    tasks: Vec<Task>,
) -> Result<(), Failure> {
    let mut again = Vec::new();
    for task in tasks {
        again.extend(test(env, lane, seen, board, task, false).await?);
    }
    again.sort();
    for task in again {
        // The last try: what it measures stands, so that no mutant goes missing.
        test(env, lane, seen, board, task, true).await?;
    }
    Ok(())
}

/// The outcome of a mutant for which there was no memory or no time.
pub fn not_run(halt: Halt) -> Result<Tested, Failure> {
    let reason = match halt {
        Halt::Memory => reason::NO_MEMORY,
        Halt::Deadline => reason::TIME_UP,
        Halt::Failed(failure) => return Err(failure),
    };
    Ok(Tested {
        outcome: Outcome::NotRun { reason },
        noticed: None,
        repeats: Vec::new(),
        silent: BTreeSet::new(),
    })
}

/// Runs the tests of `trial` with its mutant.
async fn run<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &Board<P>,
    task: &mut Task,
    trial: &mut Trial,
) -> Result<Tested, Halt> {
    board.begin(env, lane, task.id, trial);
    lane.begin();
    let tested = if task.while_loading {
        in_own_session(lane, task.id, trial).await
    } else {
        in_shared_session(lane, task.id, trial).await
    };
    task.reruns_left = *trial.reruns_left();
    board.end();
    tested
}

/// Tests one mutant. Gives the task back when the result can come from what else ran, but
/// never on the last try.
async fn test<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &Seen,
    board: &Board<P>,
    mut task: Task,
    is_last: bool,
) -> Result<Option<Task>, Failure> {
    let mut trial = task.trial(seen);
    let tested = run(env, lane, board, &mut task, &mut trial).await;
    let load = lane.under_load();
    let tested = match tested {
        Ok(tested) if !is_last && can_differ(&tested.outcome, load) => return Ok(Some(task)),
        Err(Halt::Memory) if !is_last && load.others_ran => return Ok(Some(task)),
        Ok(tested) => tested,
        Err(halt) => not_run(halt)?,
    };
    board.take(task.id, tested);
    Ok(None)
}

/// Whether there can be another outcome when nothing else runs. Beside a mutant that is only the
/// waiting process of `warm.rs`, while it imports.
fn can_differ(outcome: &Outcome, load: UnderLoad) -> bool {
    match outcome {
        Outcome::NotMeasured {
            reason:
                reason::NO_JOB
                | reason::NO_SESSION
                | reason::NO_START_WITHOUT
                | reason::TWO_WAYS
                | reason::STOPPED_BY_TERM
                | reason::STOPPED_BY_KILL
                | reason::STOPPED_BY_UNKNOWN,
        }
        | Outcome::TimedOut => load.others_ran,
        _ => load.others_ran && load.too_slow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_load_can_change_is_not_final() {
        let alone = UnderLoad::default();
        let others_ran = UnderLoad {
            others_ran: true,
            ..alone
        };
        let too_slow = true;
        let slow = UnderLoad {
            too_slow,
            ..others_ran
        };
        let not_measured = |reason| Outcome::NotMeasured { reason };
        for outcome in [
            not_measured(reason::NO_JOB),
            not_measured(reason::NO_SESSION),
            not_measured(reason::STOPPED_BY_KILL),
            Outcome::TimedOut,
        ] {
            assert!(can_differ(&outcome, others_ran), "{outcome:?}");
            assert!(!can_differ(&outcome, alone), "{outcome:?}");
        }
        for outcome in [
            not_measured(reason::OTHER_TESTS),
            Outcome::Survived { tests_run: 1 },
        ] {
            assert!(!can_differ(&outcome, others_ran), "{outcome:?}");
            assert!(can_differ(&outcome, slow), "{outcome:?}");
        }
    }
}
