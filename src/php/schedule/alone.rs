//! Testing mutants again with nothing beside them, when other lanes can be why a test failed.

use super::known::{Said, Tests};
use super::lane::Lane;
use super::{Round, Run, Task, Tested, Without, noticed};
use crate::mutant::Outcome;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, Progress, reason};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// A mutant of which the result can be the work of another lane.
pub struct Doubted {
    pub task: Task,
    /// The outcome when it was noticed, with what did so and how long that took.
    pub kill: Option<(Outcome, Tests, Duration)>,
}

/// What the lanes share while they test mutants.
#[derive(Default)]
pub struct Lists {
    /// To be tested alone as soon as all lanes wait.
    pub doubted: Mutex<Vec<Doubted>>,
    /// To be tested alone when all others are done.
    pub again: Mutex<Vec<Task>>,
}

/// What can run at the same time as a mutant is tested.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Beside {
    /// Other lanes.
    Lanes,
    /// Nothing, since there is one lane.
    NoLane,
    /// Nothing, and nothing that ran before is trusted either.
    Nothing,
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    /// Tests a mutant in one of `count` lanes.
    pub(super) async fn test_one(
        &self,
        lane: &mut Lane<'a>,
        task: Task,
        count: usize,
        lists: &Lists,
    ) -> Result<(), Failure> {
        let beside = match count {
            1 => Beside::NoLane,
            _ => Beside::Lanes,
        };
        let tested = self.test(lane, &task, beside).await;
        let is_doubtful = beside == Beside::Lanes && lane.has_been_beside;
        match tested {
            Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
            Ok(Tested::Killed { outcome, by }) if is_doubtful => {
                let took = lane.took;
                *self.kept_free.lock().unwrap() += took;
                self.keep_time_for(lane, &by);
                let kill = Some((outcome, by, took));
                lists.doubted.lock().unwrap().push(Doubted { task, kill });
            }
            Ok(Tested::Killed { outcome, by }) => {
                self.set(task.id, outcome);
                self.keep_time_for(lane, &by);
                self.kills.lock().unwrap().push((by, task));
            }
            Ok(Tested::Unsure(_)) if is_doubtful => {
                let kill = None;
                lists.doubted.lock().unwrap().push(Doubted { task, kill });
            }
            Ok(Tested::Unsure(_)) | Err(Halt::Memory) => lists.again.lock().unwrap().push(task),
            Err(Halt::Deadline) => {
                let reason = reason::TIME_UP;
                self.set(task.id, Outcome::NotRun { reason });
            }
            Err(Halt::Failed(failure)) => return Err(failure),
        }
        Ok(())
    }

    /// Whether these tests can be tried alone at once, after a defect beside other lanes. Then only
    /// that decides, and trying them here first would say nothing more. That is still done for those
    /// that are known to fail alone without a mutant, since the next tests can notice it.
    pub(super) fn needs_no_more(&self, lane: &Lane<'a>, suspects: &Tests, run: &Run) -> bool {
        let fails = matches!(
            self.alone.lock().unwrap().get(suspects),
            Some(Without::Fail)
        );
        lane.others_ran && run.reached && !fails
    }

    /// Tests these while nothing else runs.
    pub(super) async fn test_doubted(
        &self,
        lane: &mut Lane<'a>,
        mut doubted: Vec<Doubted>,
    ) -> Result<(), Failure> {
        doubted.sort_by_key(|doubted| doubted.task.id);
        for Doubted { task, kill } in doubted {
            let name = self.failed_beside.lock().unwrap().remove(&task.id);
            if let Some((_, by, took)) = &kill {
                {
                    let mut kept_free = self.kept_free.lock().unwrap();
                    *kept_free = kept_free.saturating_sub(*took);
                }
                self.keep_time_for(lane, by);
                match self.notices_alone(lane, &task, by).await {
                    Ok(Some(outcome)) => {
                        self.set(task.id, outcome);
                        self.kills.lock().unwrap().push((by.clone(), task));
                        continue;
                    }
                    // `outcome_alone` says what is missing.
                    Ok(None) | Err(Halt::Memory | Halt::Deadline) => {}
                    Err(Halt::Failed(failure)) => return Err(failure),
                }
            }
            let outcome = self.outcome_alone(lane, &task).await?;
            // One that needs the tests before it notices the mutant again, and one that fails
            // alone in any case is not disturbed either. Without time nobody knows.
            let fails_anyway = |by| {
                let alone = self.alone.lock().unwrap();
                matches!(alone.get(by), Some(Without::Fail))
            };
            let is_disturbed = match (&kill, &outcome) {
                (_, Outcome::TimedOut | Outcome::NotRun { .. }) => false,
                (Some((before, by, _)), now) => before != now && !fails_anyway(by),
                (None, now) => {
                    name.is_some()
                        && matches!(now, Outcome::Survived { .. } | Outcome::Killed { .. })
                }
            };
            let mut disturbed = self.disturbed.lock().unwrap();
            if is_disturbed {
                disturbed.add(name);
            } else if kill.is_some_and(|(before, ..)| before == outcome) {
                disturbed.add_in_order();
            }
            drop(disturbed);
            self.set(task.id, outcome);
        }
        Ok(())
    }

    /// The outcome when these tests notice a mutant while nothing else runs, and pass without it.
    async fn notices_alone(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
    ) -> Result<Option<Outcome>, Halt> {
        let Ok(run) = self.run(lane, task, tests).await? else {
            return Ok(None);
        };
        let Said::Defect(defect) = &run.said else {
            return Ok(None);
        };
        if !run.reached {
            return Ok(None);
        }
        let known = self.alone.lock().unwrap().get(tests).cloned();
        let without = match known {
            Some(known) => known,
            None => self.without_alone(lane, tests).await?,
        };
        Ok(match without {
            Without::Pass(_) => Some(noticed(defect, defect.is_hang)),
            Without::Fail | Without::Stopped(_) => None,
        })
    }

    /// The last try, with all tests.
    pub(super) async fn outcome_alone(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
    ) -> Result<Outcome, Failure> {
        Ok(match self.test(lane, task, Beside::Nothing).await {
            Ok(Tested::Outcome(outcome) | Tested::Killed { outcome, .. }) => outcome,
            Ok(Tested::Unsure(reason)) => Outcome::NotMeasured { reason },
            Err(Halt::Memory) => Outcome::NotRun {
                reason: reason::NO_MEMORY,
            },
            Err(Halt::Deadline) => Outcome::NotRun {
                reason: reason::TIME_UP,
            },
            Err(Halt::Failed(failure)) => return Err(failure),
        })
    }

    /// How these tests do now without a mutant. That is kept when there is more than one lane.
    pub(super) async fn without_alone(
        &self,
        lane: &mut Lane<'a>,
        tests: &Tests,
    ) -> Result<Without, Halt> {
        let without = self.run_without(lane, tests).await?;
        let is_kept = self.has_lanes.load(Ordering::Relaxed) && !lane.others_ran;
        if is_kept && !matches!(without, Without::Stopped(_)) {
            let mut alone = self.alone.lock().unwrap();
            alone.insert(tests.clone(), without.clone());
        }
        Ok(without)
    }
}
