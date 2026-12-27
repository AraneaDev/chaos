//! Runs a change with the tests that reached it, and tells what that says. The top of `schedule.rs`
//! has the rules.

use super::Work;
use super::first_run::{Known, Seen};
use super::lane::{Active, Lane, Ran, Said};
use super::whole::Left;
use crate::mutant::Outcome;
use crate::rust::session::End;
use crate::schedule::bounds::Halt;
use crate::schedule::queue::{Task, drain};
use crate::schedule::trial::limit;
use crate::schedule::{Failure, Progress, Tally, reason};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// How many tests may fail with a change without a proof, before nothing is said about it.
const MOST_DOUBTFUL: usize = 3;
/// How often a test that failed once with a change and then passed runs without it, to tell whether
/// it does that by itself.
const LOOKS: usize = 3;

/// What the changes are judged with, for all lanes.
pub struct Judge<'a, P> {
    pub work: &'a Work<'a>,
    pub seen: &'a Seen,
    pub tally: &'a Mutex<Tally<P>>,
    /// Tests that failed without a change too. They decide nothing any more.
    pub unreliable: Mutex<BTreeSet<usize>>,
    /// Tests that did not do the same with nothing beside them, and did not fail.
    pub unsteady: Mutex<BTreeSet<usize>>,
    /// Tests that failed once with a change and never without it, and with how many changes.
    strikes: Mutex<BTreeMap<usize, usize>>,
    /// Each change that was noticed, and by which test.
    kills: Mutex<Vec<(u32, usize)>>,
}

/// What came of a change.
enum Tested {
    Outcome(Outcome),
    Killed {
        outcome: Outcome,
        by: usize,
    },
    /// The work of other lanes can be the reason. It is tested again when nothing else runs, first
    /// with the test that hung if one did.
    Alone {
        hung: Option<usize>,
    },
}

/// What one test says about a change.
enum Answer {
    /// It passed, and reached the change in that run.
    Passes,
    Notices(Outcome),
    /// Nobody knows how it ended, or whether it comes to the change.
    Nothing(&'static str),
    /// It failed, and not every time.
    Doubtful(&'static str),
    Alone {
        hangs: bool,
    },
}

/// A change that waits for a turn with nothing beside it.
struct Later {
    task: Task,
    hung: Option<usize>,
}

impl<'a, P: Fn(Progress)> Judge<'a, P> {
    pub fn new(work: &'a Work<'a>, seen: &'a Seen, tally: &'a Mutex<Tally<P>>) -> Judge<'a, P> {
        Judge {
            work,
            seen,
            tally,
            unreliable: Mutex::default(),
            unsteady: Mutex::default(),
            strikes: Mutex::default(),
            kills: Mutex::default(),
        }
    }

    /// Judges these changes, and has the last looks at those that survive. The last looks are left
    /// out when the copy has changed and is not put back.
    pub async fn judge(
        &self,
        lanes: &mut [Lane<'a>],
        ids: Vec<u32>,
        has_statics: bool,
    ) -> Result<Left, Failure> {
        let mut left = Left::default();
        self.work.bounds.keep_free(Duration::ZERO);
        self.judge_all(lanes, ids).await?;
        let puts_back = self.work.puts_back.load(Ordering::Relaxed);
        if !puts_back && self.work.has_changed().await?.is_some() {
            return Ok(left);
        }
        self.look_again(lanes, &mut left).await?;
        self.withdraw(&mut lanes[0]).await?;
        if has_statics {
            self.try_whole(lanes, &mut left).await?;
        }
        Ok(left)
    }

    /// One that has survived is not done yet: the last looks can still notice it.
    pub fn set(&self, id: u32, outcome: Outcome) {
        let mut tally = self.tally.lock().unwrap();
        match outcome {
            Outcome::Survived { .. } => tally.set_for_now(id, outcome),
            _ => tally.set(id, outcome),
        }
    }

    /// Judges all these changes, in all lanes.
    async fn judge_all(&self, lanes: &mut [Lane<'a>], ids: Vec<u32>) -> Result<(), Failure> {
        let later: Mutex<Vec<Later>> = Mutex::default();
        let count = lanes.len();
        // Every time there were too many for the memory one lane less goes on.
        let stays =
            |number: usize| number == 0 || number + self.work.bounds.watch.too_many() < count;
        let tasks = ids.into_iter().map(Task::new).collect();
        drain(lanes, tasks, stays, |lane, task: Task| {
            let later = &later;
            async move {
                match self.test(&mut *lane, &task, None).await {
                    Ok(Tested::Alone { hung }) => later.lock().unwrap().push(Later { task, hung }),
                    Err(Halt::Memory) => later.lock().unwrap().push(Later { task, hung: None }),
                    tested => self.take(task.id, tested, count)?,
                }
                Ok::<_, Failure>(lane)
            }
        })
        .await?;
        let mut later = later.into_inner().unwrap();
        later.sort_by_key(|later| later.task.id);
        self.judge_alone(&mut lanes[0], later).await?;
        self.withdraw(&mut lanes[0]).await
    }

    /// A test that turned out to fail by itself has proven nothing before that either.
    async fn withdraw(&self, lane: &mut Lane<'a>) -> Result<(), Failure> {
        loop {
            let doubted: Vec<Later> = {
                let unreliable = self.unreliable.lock().unwrap();
                let mut kills = self.kills.lock().unwrap();
                let doubted = kills.extract_if(.., |(_, by)| unreliable.contains(by));
                let task = |(id, _)| Later {
                    task: Task::new(id),
                    hung: None,
                };
                doubted.map(task).collect()
            };
            if doubted.is_empty() {
                return Ok(());
            }
            self.judge_alone(lane, doubted).await?;
        }
    }

    async fn judge_alone(&self, lane: &mut Lane<'a>, all: Vec<Later>) -> Result<(), Failure> {
        for Later { task, hung } in all {
            let tested = self.test(lane, &task, hung).await;
            self.take(task.id, tested, 1)?;
        }
        Ok(())
    }

    fn take(&self, id: u32, tested: Result<Tested, Halt>, lanes: usize) -> Result<(), Failure> {
        let not_run = |reason| Outcome::NotRun { reason };
        let outcome = match tested {
            Ok(Tested::Outcome(outcome)) => outcome,
            Ok(Tested::Killed { outcome, by }) => {
                self.kills.lock().unwrap().push((id, by));
                outcome
            }
            // Something still ran beside it when nothing of this audit did.
            Ok(Tested::Alone { .. }) => Outcome::NotMeasured {
                reason: reason::BUSY,
            },
            Err(Halt::Memory) => not_run(reason::NO_MEMORY),
            Err(Halt::Deadline) => not_run(reason::TIME_UP),
            Err(Halt::Failed(failure)) => return Err(failure),
        };
        let has_survived = matches!(outcome, Outcome::Survived { .. });
        self.set(id, outcome);
        if has_survived {
            self.keep_time(lanes);
        }
        Ok(())
    }

    /// Keeps the time free that the tests of all survivors need to run once more.
    fn keep_time(&self, lanes: usize) {
        let millis = |test: usize| self.seen.known[&test].millis;
        let millis: u64 = self.tests_of_survivors().into_iter().map(millis).sum();
        let lanes = u64::try_from(lanes).unwrap_or(1);
        let time = Duration::from_millis(millis / lanes + 50);
        self.work.bounds.keep_free(time);
    }

    pub fn survivors(&self) -> Vec<u32> {
        let tally = self.tally.lock().unwrap();
        let has_survived = |id: &u32| matches!(tally.get(*id), Some(Outcome::Survived { .. }));
        let all = self.work.ctx.mutants.iter().map(|m| m.id);
        all.filter(has_survived).collect()
    }

    pub fn tests_of_survivors(&self) -> BTreeSet<usize> {
        let survivors: BTreeSet<u32> = self.survivors().into_iter().collect();
        let known = self.seen.known.iter();
        known
            .filter(|(_, known)| !known.reached.is_disjoint(&survivors))
            .map(|(&test, _)| test)
            .collect()
    }

    /// Tests a change with every test that reached it, up to the first that notices it.
    async fn test(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        hung: Option<usize>,
    ) -> Result<Tested, Halt> {
        let mut tests = self.seen.reaching(task.id);
        // The sort leaves all others in their order.
        tests.sort_by_key(|&test| Some(test) != hung);
        let (mut passed, mut doubtful, mut why_not) = (0, 0, None);
        for test in tests {
            if self.unreliable.lock().unwrap().contains(&test) {
                why_not.get_or_insert(reason::ALSO_UNRELIABLE);
                continue;
            }
            match self.ask(lane, task, test, Some(test) == hung).await? {
                Answer::Passes => passed += 1,
                Answer::Notices(outcome) => return Ok(Tested::Killed { outcome, by: test }),
                Answer::Nothing(reason) => {
                    why_not.get_or_insert(reason);
                }
                Answer::Doubtful(reason) => {
                    why_not.get_or_insert(reason);
                    doubtful += 1;
                    if doubtful == MOST_DOUBTFUL {
                        break;
                    }
                }
                Answer::Alone { hangs } => {
                    return Ok(Tested::Alone {
                        hung: hangs.then_some(test),
                    });
                }
            }
        }
        Ok(Tested::Outcome(match why_not {
            None => Outcome::Survived { tests_run: passed },
            Some(reason::ALSO_UNRELIABLE) if passed == 0 => Outcome::NotMeasured {
                reason: reason::UNRELIABLE,
            },
            Some(reason) => Outcome::NotMeasured { reason },
        }))
    }

    /// Asks one test about a change. `has_hung` says that it did before, beside others.
    async fn ask(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        test: usize,
        has_hung: bool,
    ) -> Result<Answer, Halt> {
        let active = Active {
            id: task.id,
            reruns_left: &task.reruns_left,
        };
        let first = self.run(lane, test, Some(active)).await?;
        let reached = first.end.reached.contains(&task.id);
        match first.said() {
            Said::Passes if reached => return Ok(Answer::Passes),
            Said::Passes => return self.did_not_come(lane, active, test, &first).await,
            Said::Nothing | Said::Ignored => return Ok(Answer::Nothing(why_nothing(&first))),
            Said::Hangs if first.others_ran => return Ok(Answer::Alone { hangs: true }),
            Said::Fails | Said::Hangs => {}
        }
        if !reached {
            // So the change is not what it fails by.
            return self.doubt(lane, test, &first, reason::OTHER_CAUSE).await;
        }
        let mut last = first;
        if !(has_hung && last.said() == Said::Hangs) {
            let again = self.run(lane, test, Some(active)).await?;
            match again.said() {
                Said::Hangs if again.others_ran => return Ok(Answer::Alone { hangs: true }),
                Said::Fails | Said::Hangs if again.end.reached.contains(&task.id) => {}
                Said::Nothing | Said::Ignored => return Ok(Answer::Nothing(why_nothing(&again))),
                _ => return self.doubt(lane, test, &again, reason::FAILED_ONCE).await,
            }
            last = again;
        }
        let without = self.run(lane, test, None).await?;
        Ok(match without.said() {
            Said::Passes => Answer::Notices(match last.said() {
                Said::Hangs => Outcome::TimedOut,
                _ => Outcome::Killed {
                    test: self.seen.tests[test].shown.clone(),
                },
            }),
            // Another change can be in its way, and then it is still a good test.
            Said::Fails | Said::Hangs if without.others_ran => Answer::Alone { hangs: false },
            Said::Fails | Said::Hangs => {
                self.unreliable.lock().unwrap().insert(test);
                Answer::Doubtful(reason::NOT_CONFIRMED)
            }
            Said::Nothing | Said::Ignored => Answer::Nothing(why_nothing(&without)),
        })
    }

    /// A test passed and did not come to the change, which it did in the first run.
    async fn did_not_come(
        &self,
        lane: &mut Lane<'a>,
        active: Active<'_>,
        test: usize,
        first: &Ran,
    ) -> Result<Answer, Halt> {
        if first.others_ran {
            return Ok(Answer::Alone { hangs: false });
        }
        // Nothing of this audit explains it, so whatever it does next, it changes its mind.
        self.unsteady.lock().unwrap().insert(test);
        let again = self.run(lane, test, Some(active)).await?;
        let reached = again.end.reached.contains(&active.id);
        Ok(match again.said() {
            Said::Passes if reached => Answer::Passes,
            Said::Fails | Said::Hangs if reached => Answer::Doubtful(reason::UNSTEADY),
            _ => Answer::Nothing(reason::UNSTEADY),
        })
    }

    /// A test failed with a change and nothing proves that the change is why. Looks whether it does
    /// that by itself. A change can also make a test unsteady, and then the test is still good for
    /// the other changes.
    async fn doubt(
        &self,
        lane: &mut Lane<'a>,
        test: usize,
        last: &Ran,
        reason: &'static str,
    ) -> Result<Answer, Halt> {
        if last.others_ran {
            return Ok(Answer::Alone { hangs: false });
        }
        let mut fails = false;
        for _ in 0..LOOKS {
            fails = match self.run(lane, test, None).await?.said() {
                Said::Fails | Said::Hangs => true,
                Said::Passes | Said::Nothing | Said::Ignored => false,
            };
            if fails {
                break;
            }
        }
        let mut strikes = self.strikes.lock().unwrap();
        let strikes = strikes.entry(test).or_default();
        *strikes += 1;
        if fails || *strikes == MOST_DOUBTFUL {
            self.unreliable.lock().unwrap().insert(test);
        }
        Ok(Answer::Doubtful(reason))
    }

    /// Runs one test as the first run knows it, with a change or without one.
    pub async fn run(
        &self,
        lane: &mut Lane<'a>,
        test: usize,
        active: Option<Active<'_>>,
    ) -> Result<Ran, Halt> {
        let Known { millis, memory, .. } = &self.seen.known[&test];
        // The same memory for both, or a test could fail with a change by the limit alone.
        let of = &self.seen.tests[test];
        lane.run_one(of, active, Some(*memory), limit(*millis))
            .await
    }
}

/// Why a run says nothing.
pub fn why_nothing(ran: &Ran) -> &'static str {
    match (ran.stopped_by, &ran.end.end) {
        (Some(signal), _) => reason::stopped(signal),
        (None, End::NotDone { .. }) if !ran.end.other_build => reason::NO_JOB,
        _ => reason::NO_RESULT,
    }
}
