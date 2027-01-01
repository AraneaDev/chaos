//! The last try for a mutant of which the first one did not say enough.

use super::lane::{Job, Lane, Where};
use super::plan::{By, Said, Selection, can_be_load};
use super::{Round, Task, killed};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, reason};
use crate::typescript::session::JobEnd;
use std::sync::Arc;

impl<'a, P: Listen> Round<'a, P> {
    /// `test_alone`, with the outcome when there is no memory or time for it.
    pub(super) async fn outcome_alone(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
    ) -> Result<Outcome, Failure> {
        self.tally.lock().unwrap().trying(task.id);
        let reason = match self.test_alone(lane, task).await {
            Ok(outcome) => return Ok(outcome),
            Err(Halt::Memory) => reason::NO_MEMORY,
            Err(Halt::Deadline) => reason::TIME_UP,
            Err(Halt::Failed(failure)) => return Err(failure),
        };
        Ok(Outcome::NotRun { reason })
    }

    /// The last try: all tests that can notice the mutant, in a new
    /// session, and the same without it when they do.
    async fn test_alone(&self, lane: &mut Lane<'a>, task: &Task) -> Result<Outcome, Halt> {
        let tests: Selection = Arc::new(task.plan.whole.clone());
        let checked = self.run_off(lane, &tests, Where::Untouched).await?;
        let job = Job {
            mutant: Some(task.id),
            tests: &tests,
            each: &[],
            limit: checked.limit(),
            place: Where::Untouched,
            from_start: task.plan.from_start,
            more: false,
            reruns_left: Some(&task.reruns_left),
        };
        let ran = lane.run(job).await?;
        let not_measured = |reason| Outcome::NotMeasured { reason };
        if let Some(signal) = ran.stopped_by {
            return Ok(not_measured(reason::stopped(signal)));
        }
        Ok(match Said::of(&ran.end) {
            Said::Survived(tests_run) => Outcome::Survived { tests_run },
            Said::Passed { .. } => not_measured(reason::NOT_REACHED_AGAIN),
            Said::OtherCause(by) => {
                if let Some(by) = by {
                    (self.odd.lock().unwrap()).is_not_confirmed(task.id, &by);
                }
                not_measured(reason::OTHER_CAUSE)
            }
            Said::Nothing => not_measured(reason::NO_JOB),
            Said::Noticed(by) => {
                let starved = match (&by, &ran.end) {
                    (
                        By::Test {
                            timed_out: Some(after),
                            ..
                        },
                        JobEnd::Done(result),
                    ) => can_be_load(*after, 0, result.starved),
                    _ => false,
                };
                if let Some(signal) = checked.stopped_by {
                    not_measured(reason::stopped(signal))
                } else if starved {
                    not_measured(reason::BUSY)
                } else if !checked.confirms(&by) {
                    (self.odd.lock().unwrap()).is_not_confirmed(task.id, &by);
                    not_measured(reason::NOT_CONFIRMED)
                } else {
                    (self.odd.lock().unwrap()).is_caught(task.id, &tests, &by);
                    killed(&by)
                }
            }
        })
    }
}
