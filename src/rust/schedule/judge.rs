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
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Notify;

/// How many tests may fail with a change without a proof, before nothing is said about it.
const MOST_DOUBTFUL: usize = 3;
/// How often a test that failed once with a change and then passed runs without it, to tell whether
/// it does that by itself.
const LOOKS: usize = 3;
/// After this many changes, what was noticed among them is tried again with nothing beside it. When
/// the time is up, only those of the last part have no result.
const PART: usize = 64;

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
    Killed { outcome: Outcome, by: usize },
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
}

/// A change that waits for a turn with nothing beside it.
struct Later {
    task: Task,
    /// The test that did not just pass beside others.
    first: Option<First>,
}

#[derive(Clone, Copy)]
struct First {
    test: usize,
    /// It came to the change and did not pass. The same with nothing beside it is then the second
    /// time.
    has_failed: bool,
}

impl Later {
    fn new(id: u32) -> Later {
        Later {
            task: Task::new(id),
            first: None,
        }
    }
}

/// A change in the first round, in which others are tested at the same time.
struct Open {
    task: Task,
    /// The tests that have not run with it, the quickest first.
    tests: VecDeque<usize>,
    passed: usize,
    why_not: Option<&'static str>,
}

/// The changes of the first round, and the tests that run now. No test runs beside itself: `cargo
/// test` never does that, so two of one can be in each other's way.
struct Board {
    waiting: VecDeque<Open>,
    busy: BTreeSet<usize>,
}

enum Turn {
    Test(Open, usize),
    /// All its tests have had their turn.
    Done(Open),
    /// Each test that comes next runs with another change.
    Wait,
    Over,
}

impl Board {
    fn next(&mut self, unreliable: &BTreeSet<usize>) -> Turn {
        for at in 0..self.waiting.len() {
            let open = &mut self.waiting[at];
            while let Some(test) = open.tests.front()
                && unreliable.contains(test)
            {
                open.tests.pop_front();
                open.why_not.get_or_insert(reason::ALSO_UNRELIABLE);
            }
            let test = open.tests.front().copied();
            if test.is_some_and(|test| self.busy.contains(&test)) {
                continue;
            }
            let Some(mut open) = self.waiting.remove(at) else {
                break;
            };
            let Some(test) = open.tests.pop_front() else {
                return Turn::Done(open);
            };
            self.busy.insert(test);
            return Turn::Test(open, test);
        }
        match self.waiting.is_empty() && self.busy.is_empty() {
            true => Turn::Over,
            false => Turn::Wait,
        }
    }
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
            self.try_whole(&mut lanes[0], &mut left).await?;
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

    /// Judges all these changes. In the first round all lanes work, and only what passes counts.
    async fn judge_all(&self, lanes: &mut [Lane<'a>], ids: Vec<u32>) -> Result<(), Failure> {
        for part in ids.chunks(PART) {
            let mut later = match lanes.len() {
                1 => part.iter().copied().map(Later::new).collect(),
                _ => self.judge_beside(lanes, part).await?,
            };
            later.sort_by_key(|later| later.task.id);
            self.judge_alone(&mut lanes[0], later).await?;
        }
        self.withdraw(&mut lanes[0]).await
    }

    /// Runs these changes side by side. Gives back those for which a test did anything but pass, or
    /// for which there was too little memory.
    async fn judge_beside(
        &self,
        lanes: &mut [Lane<'a>],
        ids: &[u32],
    ) -> Result<Vec<Later>, Failure> {
        let open = |&id: &u32| Open {
            task: Task::new(id),
            tests: self.seen.reaching(id).into(),
            passed: 0,
            why_not: None,
        };
        let board = Mutex::new(Board {
            waiting: ids.iter().map(open).collect(),
            busy: BTreeSet::new(),
        });
        let (later, freed) = (Mutex::new(Vec::new()), Notify::new());
        let count = lanes.len();
        // Every time there were too many for the memory one lane less goes on.
        let stays =
            |number: usize| number == 0 || number + self.work.bounds.watch.too_many() < count;
        drain(
            lanes,
            (0..count).collect(),
            |_| true,
            |lane, number| {
                let (board, later, freed) = (&board, &later, &freed);
                async move {
                    while stays(number) {
                        let mut changed = std::pin::pin!(freed.notified());
                        changed.as_mut().enable();
                        let turn = {
                            let unreliable = self.unreliable.lock().unwrap();
                            board.lock().unwrap().next(&unreliable)
                        };
                        match turn {
                            Turn::Test(open, test) => {
                                let ran = self.test_beside(&mut *lane, open, test, later).await;
                                let mut board = board.lock().unwrap();
                                board.busy.remove(&test);
                                if let Some(open) = ran? {
                                    board.waiting.push_front(open);
                                }
                                freed.notify_waiters();
                            }
                            Turn::Done(open) => {
                                let outcome = conclude(open.passed, open.why_not);
                                self.take(open.task.id, Ok(Tested::Outcome(outcome)), count)?;
                                freed.notify_waiters();
                            }
                            Turn::Wait => changed.await,
                            Turn::Over => break,
                        }
                    }
                    Ok::<_, Failure>(lane)
                }
            },
        )
        .await?;
        Ok(later.into_inner().unwrap())
    }

    /// `None` when the change is ready, or has to wait for a turn alone.
    async fn test_beside(
        &self,
        lane: &mut Lane<'a>,
        mut open: Open,
        test: usize,
        later: &Mutex<Vec<Later>>,
    ) -> Result<Option<Open>, Failure> {
        let id = open.task.id;
        let active = Active {
            id,
            reruns_left: &open.task.reruns_left,
        };
        let ran = match self.run(lane, test, Some(active)).await {
            Ok(ran) => ran,
            Err(Halt::Memory) => {
                let task = open.task;
                later.lock().unwrap().push(Later { task, first: None });
                return Ok(None);
            }
            Err(halt) => return self.take(id, Err(halt), 1).map(|()| None),
        };
        let reached = ran.end.reached.contains(&id);
        let said = ran.said();
        match said {
            Said::Passes if reached => open.passed += 1,
            Said::Nothing | Said::Ignored => {
                open.why_not.get_or_insert(why_nothing(&ran));
            }
            Said::Passes | Said::Fails | Said::Hangs => {
                let has_failed = reached && said != Said::Passes;
                let first = Some(First { test, has_failed });
                let task = open.task;
                later.lock().unwrap().push(Later { task, first });
                return Ok(None);
            }
        }
        Ok(Some(open))
    }

    /// A test that turned out to fail by itself has proven nothing before that either.
    async fn withdraw(&self, lane: &mut Lane<'a>) -> Result<(), Failure> {
        loop {
            let doubted: Vec<Later> = {
                let unreliable = self.unreliable.lock().unwrap();
                let mut kills = self.kills.lock().unwrap();
                let doubted = kills.extract_if(.., |(_, by)| unreliable.contains(by));
                doubted.map(|(id, _)| Later::new(id)).collect()
            };
            if doubted.is_empty() {
                return Ok(());
            }
            self.judge_alone(lane, doubted).await?;
        }
    }

    /// Judges these changes with nothing beside them.
    async fn judge_alone(&self, lane: &mut Lane<'a>, all: Vec<Later>) -> Result<(), Failure> {
        for Later { task, first } in all {
            let mut tested = self.test(lane, &task, first).await;
            if matches!(tested, Err(Halt::Memory)) {
                tested = self.test(lane, &task, first).await;
            }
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

    /// Tests a change with every test that reached it, up to the first that notices it. Nothing else
    /// may run.
    async fn test(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        first: Option<First>,
    ) -> Result<Tested, Halt> {
        let mut tests = self.seen.reaching(task.id);
        // The sort leaves all others in their order.
        tests.sort_by_key(|&test| first.is_none_or(|first| first.test != test));
        let (mut passed, mut doubtful, mut why_not) = (0, 0, None);
        for test in tests {
            if self.unreliable.lock().unwrap().contains(&test) {
                why_not.get_or_insert(reason::ALSO_UNRELIABLE);
                continue;
            }
            let has_failed = first.is_some_and(|it| it.test == test && it.has_failed);
            match self.ask(lane, task, test, has_failed).await? {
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
            }
        }
        Ok(Tested::Outcome(conclude(passed, why_not)))
    }

    /// Asks one test about a change. `has_failed` says that it did so before, beside others.
    async fn ask(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        test: usize,
        has_failed: bool,
    ) -> Result<Answer, Halt> {
        let active = Active {
            id: task.id,
            reruns_left: &task.reruns_left,
        };
        let first = self.run(lane, test, Some(active)).await?;
        let reached = first.end.reached.contains(&task.id);
        match first.said() {
            Said::Passes if reached => return Ok(Answer::Passes),
            Said::Passes => return self.did_not_come(lane, active, test).await,
            Said::Nothing | Said::Ignored => return Ok(Answer::Nothing(why_nothing(&first))),
            Said::Fails | Said::Hangs => {}
        }
        if !reached {
            // So the change is not what it fails by.
            return self.doubt(lane, test, reason::OTHER_CAUSE).await;
        }
        let mut last = first;
        if !has_failed {
            let again = self.run(lane, test, Some(active)).await?;
            match again.said() {
                Said::Fails | Said::Hangs if again.end.reached.contains(&task.id) => {}
                Said::Nothing | Said::Ignored => return Ok(Answer::Nothing(why_nothing(&again))),
                _ => return self.doubt(lane, test, reason::FAILED_ONCE).await,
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
    ) -> Result<Answer, Halt> {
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
        reason: &'static str,
    ) -> Result<Answer, Halt> {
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

/// What the tests of a change say together when none notices it.
fn conclude(passed: usize, why_not: Option<&'static str>) -> Outcome {
    match why_not {
        None => Outcome::Survived { tests_run: passed },
        Some(reason::ALSO_UNRELIABLE) if passed == 0 => Outcome::NotMeasured {
            reason: reason::UNRELIABLE,
        },
        Some(reason) => Outcome::NotMeasured { reason },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_test_is_given_out_while_it_runs() {
        let open = |id: u32, tests: &[usize]| Open {
            task: Task::new(id),
            tests: tests.iter().copied().collect(),
            passed: 0,
            why_not: None,
        };
        let mut board = Board {
            waiting: VecDeque::from([open(1, &[5, 6]), open(2, &[5]), open(3, &[7, 6])]),
            busy: BTreeSet::new(),
        };
        let none = BTreeSet::new();
        let next = |board: &mut Board, unreliable: &BTreeSet<usize>| {
            let turn = board.next(unreliable);
            match &turn {
                Turn::Test(open, test) => ("test", open.task.id, *test),
                Turn::Done(open) => ("done", open.task.id, 0),
                Turn::Wait => ("wait", 0, 0),
                Turn::Over => ("over", 0, 0),
            }
        };
        assert_eq!(next(&mut board, &none), ("test", 1, 5));
        // The second one waits for the same test.
        assert_eq!(next(&mut board, &none), ("test", 3, 7));
        assert_eq!(next(&mut board, &none), ("wait", 0, 0));
        board.busy.remove(&5);
        board.waiting.push_front(open(1, &[6]));
        assert_eq!(next(&mut board, &none), ("test", 1, 6));
        assert_eq!(next(&mut board, &BTreeSet::from([5])), ("done", 2, 0));
        assert_eq!(next(&mut board, &none), ("wait", 0, 0));
        board.busy.clear();
        assert_eq!(next(&mut board, &none), ("over", 0, 0));
    }
}
