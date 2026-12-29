//! Testing mutants again with nothing beside them, when other lanes can be why a test failed.

use super::lane::{Job, Lane, Where};
use super::plan::{By, Said, Selection, can_be_load};
use super::{Caught, Round, Task, killed};
use crate::mutant::Outcome;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, Progress, reason};
use crate::typescript::session::JobEnd;
use std::collections::BTreeMap;
use std::sync::Arc;

impl<'a, P: Fn(Progress)> Round<'a, P> {
    /// Tests a mutant alone that was noticed beside other lanes: first with the test that did so,
    /// then with all that ran before it too, and when those say nothing, with all in a new session.
    pub(super) async fn test_caught(
        &self,
        lane: &mut Lane<'a>,
        caught: Caught,
        killed_by: &mut BTreeMap<Selection, Vec<Task>>,
    ) -> Result<(), Failure> {
        let Caught {
            task, by, tests, ..
        } = caught;
        let first = match &by {
            By::Test { id, .. } if tests.contains(id) => Arc::new(vec![id.clone()]),
            _ => Arc::clone(&tests),
        };
        let needs_more = first != tests;
        let mut noticed_by = first;
        let mut now = self.notices_alone(lane, &task, &noticed_by).await;
        if needs_more && matches!(now, Ok(None)) {
            noticed_by = tests;
            now = self.notices_alone(lane, &task, &noticed_by).await;
            if matches!(now, Ok(Some(_))) {
                self.disturbed.lock().unwrap().add_in_order();
            }
        }
        let outcome = match now {
            Ok(Some(now)) => {
                self.set(task.id, killed(&now));
                killed_by.entry(noticed_by).or_default().push(task);
                return Ok(());
            }
            Ok(None) => self.outcome_alone(lane, &task).await?,
            Err(Halt::Memory) => Outcome::NotRun {
                reason: reason::NO_MEMORY,
            },
            Err(Halt::Deadline) => Outcome::NotRun {
                reason: reason::TIME_UP,
            },
            Err(Halt::Failed(failure)) => return Err(failure),
        };
        // Without time nobody knows.
        if outcome == killed(&by) {
            self.disturbed.lock().unwrap().add_in_order();
        } else if !matches!(outcome, Outcome::TimedOut | Outcome::NotRun { .. }) {
            self.disturbed.lock().unwrap().add(Some(by.name()));
        }
        self.set(task.id, outcome);
        Ok(())
    }

    /// Tests a mutant alone with which `name` failed beside other lanes in a way that says nothing
    /// about it, such as before it came to the mutant.
    pub(super) async fn test_failed(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        name: String,
    ) -> Result<(), Failure> {
        let outcome = self.outcome_alone(lane, task).await?;
        if matches!(outcome, Outcome::Survived { .. } | Outcome::Killed { .. }) {
            self.disturbed.lock().unwrap().add(Some(name));
        }
        self.set(task.id, outcome);
        Ok(())
    }

    /// Whether these tests notice a mutant while nothing else runs, and pass without it.
    async fn notices_alone(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Selection,
    ) -> Result<Option<By>, Halt> {
        let place = self.place(&task.plan);
        let known = self.alone.lock().unwrap().get(tests).cloned();
        let checked = match known {
            Some(checked) => checked,
            None => {
                let checked = self.run_off(lane, tests, place).await?;
                if checked.stopped_by.is_none() {
                    let mut alone = self.alone.lock().unwrap();
                    alone.insert(Arc::clone(tests), checked.clone());
                }
                checked
            }
        };
        if !checked.clean {
            return Ok(None);
        }
        let job = Job {
            mutant: Some(task.id),
            tests,
            limit: checked.limit(),
            place,
            from_start: task.plan.from_start,
            more: false,
            reruns_left: Some(&task.reruns_left),
        };
        let ran = lane.run(job).await?;
        if ran.stopped_by.is_some() {
            return Ok(None);
        }
        Ok(match Said::of(&ran.end) {
            Said::Noticed(by) if checked.confirms(&by) && !self.can_be_load(&by, &ran.end) => {
                Some(by)
            }
            _ => None,
        })
    }

    /// `test_alone`, with the outcome when there is no memory or time for it.
    pub(super) async fn outcome_alone(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
    ) -> Result<Outcome, Failure> {
        let reason = match self.test_alone(lane, task).await {
            Ok(outcome) => return Ok(outcome),
            Err(Halt::Memory) => reason::NO_MEMORY,
            Err(Halt::Deadline) => reason::TIME_UP,
            Err(Halt::Failed(failure)) => return Err(failure),
        };
        Ok(Outcome::NotRun { reason })
    }

    /// The last try, while nothing else runs: all tests that can notice the mutant, in a new
    /// session, and the same without it when they do.
    async fn test_alone(&self, lane: &mut Lane<'a>, task: &Task) -> Result<Outcome, Halt> {
        let tests: Selection = Arc::new(task.plan.whole.clone());
        let checked = self.run_off(lane, &tests, Where::Untouched).await?;
        let job = Job {
            mutant: Some(task.id),
            tests: &tests,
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
            Said::OtherCause => not_measured(reason::OTHER_CAUSE),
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
                    not_measured(reason::NOT_CONFIRMED)
                } else {
                    killed(&by)
                }
            }
        })
    }
}
