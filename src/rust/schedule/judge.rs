//! Runs a change with the tests that reached it, and tells what that says. The top of `schedule.rs`
//! has the rules.

use super::Work;
use super::first_run::{Known, Seen};
use super::lane::{Active, Lane, Ran, Said};
use super::whole::Left;
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::rust::session::End;
use crate::schedule::bounds::Halt;
use crate::schedule::queue::{Task, drain};
use crate::schedule::trial::limit;
use crate::schedule::{Failure, Tally, reason};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
    /// What these reached in a later run, and not in the first one.
    pub reached_later: Mutex<BTreeMap<usize, BTreeSet<u32>>>,
    /// Tests that failed once with a change and never without it, and with which changes.
    strikes: Mutex<BTreeMap<usize, BTreeSet<u32>>>,
    /// Each change that was noticed, and by which test.
    kills: Mutex<Vec<(u32, usize)>>,
    /// The test that noticed the last of them. Often it notices the next one too.
    last_killer: Mutex<Option<usize>>,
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

/// A test that did not just pass with a change, while others may have run beside it. It runs again
/// with nothing beside it.
#[derive(Clone, Copy)]
struct Odd {
    test: usize,
    has_failed: bool,
    /// It came to the change before that. Then the same with nothing beside it is the second time.
    has_reached: bool,
}

/// What the tests of one change have said so far. A failure stays here until it is answered, also
/// when the change starts again for lack of memory.
#[derive(Default)]
struct Heard {
    passed: usize,
    /// These have to be asked with nothing beside them.
    odd: VecDeque<Odd>,
    doubtful: BTreeSet<usize>,
    why_not: Option<&'static str>,
}

impl Heard {
    /// Notes what `test` answers, and gives back how the change was noticed, if it was.
    fn note(&mut self, test: usize, answer: Answer) -> Option<Outcome> {
        match answer {
            Answer::Passes => self.passed += 1,
            Answer::Notices(outcome) => return Some(outcome),
            Answer::Nothing(reason) => {
                self.why_not.get_or_insert(reason);
            }
            Answer::Doubtful(reason) => {
                self.why_not.get_or_insert(reason);
                self.doubtful.insert(test);
            }
        }
        None
    }
}

impl<'a, P: Listen> Judge<'a, P> {
    pub fn new(work: &'a Work<'a>, seen: &'a Seen, tally: &'a Mutex<Tally<P>>) -> Judge<'a, P> {
        Judge {
            work,
            seen,
            tally,
            unreliable: Mutex::default(),
            unsteady: Mutex::default(),
            reached_later: Mutex::default(),
            strikes: Mutex::default(),
            kills: Mutex::default(),
            last_killer: Mutex::default(),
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
        self.withdraw(lanes).await?;
        if has_statics {
            self.try_whole(&mut lanes[0], &mut left).await?;
        }
        self.ask_beside_others(&mut lanes[0]).await?;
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

    /// Judges these changes one after the other. Nothing with another change ever runs beside a test.
    async fn judge_all(&self, lanes: &mut [Lane<'a>], ids: Vec<u32>) -> Result<(), Failure> {
        for id in ids {
            self.judge_one(lanes, id).await?;
        }
        self.withdraw(lanes).await
    }

    async fn judge_one(&self, lanes: &mut [Lane<'a>], id: u32) -> Result<(), Failure> {
        self.tally.lock().unwrap().trying(id);
        let task = Task::new(id);
        let mut heard = Heard::default();
        let mut tested = self.test(lanes, &task, &mut heard).await;
        if matches!(tested, Err(Halt::Memory)) {
            tested = self.test(&mut lanes[..1], &task, &mut heard).await;
        }
        self.take(id, tested, lanes.len())
    }

    /// A test that turned out to fail by itself has proven nothing before that either.
    async fn withdraw(&self, lanes: &mut [Lane<'a>]) -> Result<(), Failure> {
        loop {
            let doubted: Vec<u32> = {
                let unreliable = self.unreliable.lock().unwrap();
                let mut kills = self.kills.lock().unwrap();
                let doubted = kills.extract_if(.., |(_, by)| unreliable.contains(by));
                doubted.map(|(id, _)| id).collect()
            };
            if doubted.is_empty() {
                return Ok(());
            }
            for id in doubted {
                self.judge_one(lanes, id).await?;
            }
        }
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
        self.work.to_test().filter(has_survived).collect()
    }

    pub fn tests_of_survivors(&self) -> BTreeSet<usize> {
        let survivors: BTreeSet<u32> = self.survivors().into_iter().collect();
        let known = self.seen.known.iter();
        known
            .filter(|(_, known)| !known.reached.is_disjoint(&survivors))
            .map(|(&test, _)| test)
            .collect()
    }

    /// Tests a change with every test that reached it, up to the first that notices it: one program
    /// after the other, and the tests of a program side by side, as in `cargo test`.
    async fn test(
        &self,
        lanes: &mut [Lane<'a>],
        task: &Task,
        heard: &mut Heard,
    ) -> Result<Tested, Halt> {
        if let Some(test) = self.likely_killer(task.id)
            && heard.odd.iter().all(|odd| odd.test != test)
        {
            heard.odd.push_back(Odd {
                test,
                has_failed: false,
                has_reached: false,
            });
        }
        // Those that pass now run again beside the others, where they can still fail.
        if let Some(tested) = self.ask_odd(&mut lanes[0], task, heard).await? {
            return Ok(tested);
        }
        heard.passed = 0;
        for mut waiting in self.in_turn(task.id) {
            while !waiting.is_empty() {
                self.test_beside(lanes, task, &mut waiting, heard).await?;
                if let Some(tested) = self.ask_odd(&mut lanes[0], task, heard).await? {
                    return Ok(tested);
                }
            }
        }
        Ok(Tested::Outcome(conclude(heard)))
    }

    /// Asks those that did not just pass, one by one. Gives back what came of the change when that
    /// is known then.
    async fn ask_odd(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        heard: &mut Heard,
    ) -> Result<Option<Tested>, Halt> {
        while let Some(odd) = heard.odd.front_mut() {
            let by = odd.test;
            let answer = self.ask(lane, task, odd).await?;
            heard.odd.pop_front();
            if let Some(outcome) = heard.note(by, answer) {
                *self.last_killer.lock().unwrap() = Some(by);
                return Ok(Some(Tested::Killed { outcome, by }));
            }
            if heard.doubtful.len() >= MOST_DOUBTFUL {
                return Ok(Some(Tested::Outcome(conclude(heard))));
            }
        }
        Ok(None)
    }

    /// Trying that one alone first saves the others, and most of all one that hangs side by side.
    fn likely_killer(&self, id: u32) -> Option<usize> {
        let last = *self.last_killer.lock().unwrap();
        last.filter(|test| {
            let reaches = self.seen.known[test].reached.contains(&id);
            reaches && !self.unreliable.lock().unwrap().contains(test)
        })
    }

    /// The tests that reached a change, by program. First the program with the quickest one, and in
    /// each the quickest first.
    fn in_turn(&self, id: u32) -> Vec<Vec<usize>> {
        let mut programs: Vec<(usize, Vec<usize>)> = Vec::new();
        for test in self.seen.reaching(id) {
            let program = self.seen.tests[test].program;
            match programs.iter_mut().find(|(other, _)| *other == program) {
                Some((_, tests)) => tests.push(test),
                None => programs.push((program, vec![test])),
            }
        }
        programs.into_iter().map(|(_, tests)| tests).collect()
    }

    /// Runs these tests of one program side by side, until one does anything but pass. Then the
    /// others that run come to their end, and what has not begun is left in `waiting`. What passes
    /// counts: it had the same beside it as in `cargo test`.
    async fn test_beside(
        &self,
        lanes: &mut [Lane<'a>],
        task: &Task,
        waiting: &mut Vec<usize>,
        heard: &mut Heard,
    ) -> Result<(), Halt> {
        let active = Active {
            id: task.id,
            reruns_left: &task.reruns_left,
        };
        let count = lanes.len();
        // Every time there were too many for the memory one lane less goes on.
        let stays =
            |number: usize| number == 0 || number + self.work.bounds.watch.too_many() < count;
        let (left, heard) = (Mutex::default(), Mutex::new(heard));
        drain(
            lanes,
            std::mem::take(waiting),
            stays,
            |lane, test: usize| {
                let (left, heard): (&Mutex<Vec<usize>>, _) = (&left, &heard);
                async move {
                    if !heard.lock().unwrap().odd.is_empty() {
                        left.lock().unwrap().push(test);
                        return Ok(lane);
                    }
                    if self.unreliable.lock().unwrap().contains(&test) {
                        let mut heard = heard.lock().unwrap();
                        heard.why_not.get_or_insert(reason::ALSO_UNRELIABLE);
                        return Ok(lane);
                    }
                    let (said, reached) = match self.run(&mut *lane, test, Some(active)).await {
                        Ok(ran) if matches!(ran.said(), Said::Nothing | Said::Ignored) => {
                            let mut heard = heard.lock().unwrap();
                            heard.why_not.get_or_insert(why_nothing(&ran));
                            return Ok(lane);
                        }
                        Ok(ran) => (ran.said(), ran.end.reached.contains(&task.id)),
                        // It gets another turn, with all memory for itself.
                        Err(Halt::Memory) => (Said::Nothing, false),
                        Err(halt) => return Err(halt),
                    };
                    if said == Said::Passes && reached {
                        heard.lock().unwrap().passed += 1;
                    } else {
                        heard.lock().unwrap().odd.push_back(Odd {
                            test,
                            has_failed: matches!(said, Said::Fails | Said::Hangs),
                            has_reached: reached,
                        });
                    }
                    Ok(lane)
                }
            },
        )
        .await?;
        *waiting = left.into_inner().unwrap();
        Ok(())
    }

    /// Asks one test about a change, with nothing beside it.
    async fn ask(&self, lane: &mut Lane<'a>, task: &Task, odd: &mut Odd) -> Result<Answer, Halt> {
        let test = odd.test;
        let active = Active {
            id: task.id,
            reruns_left: &task.reruns_left,
        };
        let first = self.run(lane, test, Some(active)).await?;
        let reached = first.end.reached.contains(&task.id);
        match first.said() {
            // `cargo test` would have failed that time.
            Said::Passes if odd.has_failed => {
                return self.doubt(lane, task.id, test, reason::FAILED_ONCE).await;
            }
            Said::Passes if reached => return Ok(Answer::Passes),
            Said::Passes => return self.did_not_come(lane, active, test).await,
            Said::Nothing | Said::Ignored => return Ok(Answer::Nothing(why_nothing(&first))),
            Said::Fails | Said::Hangs => {}
        }
        let is_second = odd.has_failed && odd.has_reached;
        // From here on it is known, also when the next run finds no memory.
        odd.has_failed = true;
        odd.has_reached |= reached;
        if !reached {
            // So the change is not what it fails by.
            return self.doubt(lane, task.id, test, reason::OTHER_CAUSE).await;
        }
        let mut last = first;
        if !is_second {
            let again = self.run(lane, test, Some(active)).await?;
            match again.said() {
                Said::Fails | Said::Hangs if again.end.reached.contains(&task.id) => {}
                Said::Nothing | Said::Ignored => return Ok(Answer::Nothing(why_nothing(&again))),
                _ => return self.doubt(lane, task.id, test, reason::FAILED_ONCE).await,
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
        id: u32,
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
        strikes.insert(id);
        if fails || strikes.len() >= MOST_DOUBTFUL {
            self.unreliable.lock().unwrap().insert(test);
        }
        Ok(Answer::Doubtful(reason))
    }

    /// For each change the tests that do not tell whether they notice it: those that fail without a
    /// change now and then, or do something else each time, and those that did so with this change.
    pub fn odd_tests(&self) -> BTreeMap<u32, BTreeSet<usize>> {
        let mut odd: BTreeMap<u32, BTreeSet<usize>> = BTreeMap::new();
        let mut add = |test: usize, ids: &BTreeSet<u32>| {
            for &id in ids {
                odd.entry(id).or_default().insert(test);
            }
        };
        let unsteady = self.unsteady.lock().unwrap();
        for &test in unsteady
            .iter()
            .chain(self.unreliable.lock().unwrap().iter())
        {
            if let Some(known) = self.seen.known.get(&test) {
                add(test, &known.reached);
            }
        }
        for (&test, ids) in self.reached_later.lock().unwrap().iter() {
            add(test, ids);
        }
        for (&test, ids) in self.strikes.lock().unwrap().iter() {
            add(test, ids);
        }
        odd
    }

    /// Names the tests that failed with a change now and then, when that is why the change has no
    /// outcome. Those that are unreliable are told of already.
    pub fn doubt_note(&self) -> Option<String> {
        let tally = self.tally.lock().unwrap();
        let unreliable = self.unreliable.lock().unwrap();
        let strikes = self.strikes.lock().unwrap();
        let is_open = |id: &u32| {
            let outcome = tally.get(*id);
            matches!(
                outcome,
                Some(Outcome::NotMeasured {
                    reason: reason::FAILED_ONCE | reason::OTHER_CAUSE
                })
            )
        };
        let (mut tests, mut changes) = (Vec::new(), BTreeSet::new());
        for (test, ids) in strikes
            .iter()
            .filter(|(test, _)| !unreliable.contains(test))
        {
            let open: Vec<u32> = ids.iter().copied().filter(is_open).collect();
            if !open.is_empty() {
                tests.push(*test);
                changes.extend(open);
            }
        }
        let (these, they) = match tests.len() {
            0 => return None,
            1 => ("This test does", "It"),
            _ => ("These tests do", "They"),
        };
        let count = match changes.len() {
            1 => "1 change".to_string(),
            count => format!("{count} changes"),
        };
        let does = match tests.len() {
            1 => "nothing tells whether it notices",
            _ => "nothing tells whether they notice",
        };
        let names = self.seen.names(tests.into_iter()).join(", ");
        Some(format!(
            "{these} not always do the same with a change, so {does} {count}: {names}. \
             {they} did not fail without a change."
        ))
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
fn conclude(heard: &Heard) -> Outcome {
    let passed = heard.passed;
    match heard.why_not {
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
