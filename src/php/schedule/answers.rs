//! What the tests that ran with a mutant say about it when none of them notices it. The top of
//! `schedule.rs` tells what counts as an answer.

use super::known::{Answer, Said, Shown, Tests};
use super::lane::Lane;
use super::{Round, Run, Task, Tested, Together, Without};
use crate::schedule::bounds::Halt;
use crate::schedule::{Progress, reason};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

/// How often tests run at most to see whether their number of assertions is new each time, and how
/// often when it is the same in all of these. A test that has one of two numbers by chance shows
/// only one of them in 1 of 128 cases then.
const NUMBER_RUNS: usize = 16;
const SAME_NUMBER_RUNS: usize = 8;
/// How many of these have to be unlike the most usual number. With fewer that one is what the test
/// does, and the others are when something was in its way.
const OTHER_NUMBERS: usize = 3;

/// What came of looking for answers in a run that PHPUnit has accepted.
pub enum Taken {
    /// `Sum` has them.
    All,
    /// Nobody knows.
    Unsure(&'static str),
    /// The same tests ran again with the mutant, and now one of them has a defect.
    Defect(Box<Run>),
}

/// Why a test has not answered.
pub enum NoAnswer {
    /// It fails without the mutant too.
    Fails,
    /// It passes, and does less than in the first run.
    DoesLess,
}

/// What the runs of a mutant say together, while none has noticed it.
#[derive(Default)]
pub struct Sum {
    pub tests_run: usize,
    /// The groups that have not answered yet, of the tests that run now.
    pub open: BTreeSet<usize>,
    /// The tests of each run that PHPUnit has accepted.
    pub ran: Vec<Tests>,
    /// A test has answered.
    pub has_answer: bool,
    /// It was reached in a run that passed.
    pub reached: bool,
    /// Why it cannot be said that it has survived.
    pub why_not: Option<&'static str>,
    /// A test that reached it does not say whether it notices it.
    pub no_answer: Option<NoAnswer>,
    /// Other lanes were busy at the same time.
    pub others_ran: bool,
    /// A test failed without the mutant while other lanes were busy.
    pub fails_beside: bool,
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    /// Tests a mutant with the groups in `Sum::open`, which have not answered yet, each time beside
    /// other tests than in `all`. They can need a test of their file that does not reach the
    /// mutant, or do less because another test did it for them. `Some` when one notices it, and
    /// else `sum` keeps those without an answer.
    pub async fn in_other_ways(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        all: &Tests,
        alone: bool,
        sum: &mut Sum,
    ) -> Result<Option<Tested>, Halt> {
        let mut tried = vec![all.clone()];
        let together = self.known.whole_files(&sum.open);
        let mut ways: VecDeque<(Option<Tests>, BTreeSet<usize>)> =
            VecDeque::from([(together, sum.open.clone())]);
        for file in self.known.by_file(&sum.open) {
            ways.push_back((self.known.whole_files(&file), file.clone()));
            ways.push_back((None, file));
        }
        while let Some((tests, wanted)) = ways.pop_front() {
            let wanted: BTreeSet<usize> = wanted.intersection(&sum.open).copied().collect();
            if wanted.is_empty() {
                continue;
            }
            let Some(tests) = tests.or_else(|| self.known.only(&wanted)) else {
                continue;
            };
            if tried.contains(&tests) {
                continue;
            }
            match self.with_and_without(lane, task, &tests, alone).await? {
                Together::Tested(tested) => return Ok(Some(tested)),
                Together::Clean(run) => {
                    let taken = self.take_answers(lane, task, &tests, &run, alone, sum);
                    match taken.await? {
                        Taken::All => {}
                        Taken::Unsure(reason) => return Ok(Some(Tested::Unsure(reason))),
                        // They have just passed without the mutant.
                        Taken::Defect(run) => return Ok(Some(run.noticed_by(&tests))),
                    }
                }
                Together::Open(reason) => {
                    sum.why_not.get_or_insert(reason);
                }
                Together::Fails => {}
            }
            tried.push(tests);
        }
        Ok(None)
    }

    /// Takes the groups out of `Sum::open` that say by this run that they do not notice the mutant.
    /// PHPUnit has accepted it. Only when one of them did something else than in the first run, the
    /// same tests run without the mutant and once more with it, to see whether that is the work of
    /// the mutant.
    pub async fn take_answers(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
        run: &Run,
        alone: bool,
        sum: &mut Sum,
    ) -> Result<Taken, Halt> {
        let id = task.id;
        sum.others_ran |= lane.others_ran;
        if run.ran.end.lost.contains(&id) {
            sum.why_not.get_or_insert(reason::LOST_PROCESS);
        }
        if !run.reached {
            return Ok(Taken::All);
        }
        sum.reached = true;
        sum.ran.push(tests.clone());
        let mut with = vec![Shown::of(&run.ran.end, lane.others_ran)];
        let mut without: Vec<Arc<Shown>> = Vec::new();
        // What is kept can be from when others ran, and an answer cannot rest on that.
        let fresh = alone || !lane.others_ran;
        let mut left = self.known.numbers(tests);
        left.retain(|number| sum.open.contains(number));
        let before = left.clone();
        loop {
            let answer = |&number: &usize| {
                let steady = self.steady.lock().unwrap();
                let is_new = steady.is_new(number);
                self.known.answer(number, id, &with, &without, is_new)
            };
            left.retain(|number| answer(number) != Answer::Given);
            let is_any = |wanted| left.iter().any(|number| answer(number) == wanted);
            let more = match without.len() {
                0 if !left.is_empty() => self.without(lane, tests, fresh).await?,
                _ if is_any(Answer::Unclear) => {
                    if with[0].others_ran || without.iter().any(|shown| shown.others_ran) {
                        return Ok(Taken::Unsure(reason::DOES_LESS));
                    }
                    let unclear = left
                        .iter()
                        .filter(|number| answer(number) == Answer::Unclear);
                    let unclear: BTreeSet<usize> = unclear.copied().collect();
                    if !self.look_at_numbers(lane, &unclear).await? {
                        return Ok(Taken::Unsure(reason::DOES_LESS));
                    }
                    continue;
                }
                _ if with.len() == 1 && is_any(Answer::Once) => {
                    if with[0].others_ran || without.iter().any(|shown| shown.others_ran) {
                        return Ok(Taken::Unsure(reason::DOES_LESS));
                    }
                    let run = match self.run(lane, task, tests).await? {
                        Ok(run) => run,
                        Err(reason) => return Ok(Taken::Unsure(reason)),
                    };
                    match run.said {
                        Said::Defect(defect) if defect.is_hang && lane.others_ran => {
                            return Ok(Taken::Unsure(reason::BUSY));
                        }
                        Said::Defect(_) => return Ok(Taken::Defect(Box::new(run))),
                        Said::Nothing => return Ok(Taken::Unsure(reason::NO_JOB)),
                        Said::Open(reason) => {
                            sum.why_not.get_or_insert(reason);
                            break;
                        }
                        Said::Clean if lane.others_ran => {
                            return Ok(Taken::Unsure(reason::DOES_LESS));
                        }
                        Said::Clean => {}
                    }
                    if run.ran.end.lost.contains(&id) {
                        sum.why_not.get_or_insert(reason::LOST_PROCESS);
                    }
                    if !run.reached {
                        break;
                    }
                    with.push(Shown::of(&run.ran.end, false));
                    continue;
                }
                _ => break,
            };
            match more {
                Without::Pass(shown) => {
                    sum.others_ran |= shown.others_ran;
                    without.push(shown);
                }
                Without::Fail => break,
                Without::Stopped(signal) => return Ok(Taken::Unsure(reason::stopped(signal))),
            }
        }
        let answered: BTreeSet<usize> = before.difference(&left).copied().collect();
        sum.has_answer |= !answered.is_empty();
        sum.tests_run += self.known.count_of(&answered);
        sum.open.retain(|number| !answered.contains(number));
        Ok(Taken::All)
    }

    /// Finds out which tests in these groups make another number of assertions in each run, once
    /// for the whole audit. False when other workers were busy, and then nobody knows.
    pub async fn look_at_numbers(
        &self,
        lane: &mut Lane<'a>,
        groups: &BTreeSet<usize>,
    ) -> Result<bool, Halt> {
        for groups in self.known.by_file(groups) {
            let tests = self.known.whole_files(&groups);
            let tests = tests.or_else(|| self.known.only(&groups));
            // How often each test had which number.
            let mut seen: BTreeMap<usize, Vec<BTreeMap<Option<u64>, usize>>> = BTreeMap::new();
            for &group in &groups {
                let count = self.known.count_of(&[group].into());
                seen.insert(group, vec![BTreeMap::new(); count]);
            }
            let others = |counts: &BTreeMap<Option<u64>, usize>| {
                counts.values().sum::<usize>() - counts.values().max().copied().unwrap_or(0)
            };
            let is_new = |counts: &BTreeMap<_, _>| others(counts) >= OTHER_NUMBERS;
            for run in 0..NUMBER_RUNS {
                let Some(tests) = &tests else { break };
                let is_done = |all: &Vec<BTreeMap<_, _>>| {
                    let is_same = all.iter().all(|counts| others(counts) == 0);
                    all.iter().any(is_new) || (run >= SAME_NUMBER_RUNS && is_same)
                };
                if seen.values().all(is_done) {
                    break;
                }
                let Without::Pass(shown) = self.run_without(lane, tests).await? else {
                    break;
                };
                if shown.others_ran {
                    return Ok(false);
                }
                for (&group, all) in &mut seen {
                    let now = self.known.in_run(group, &shown).unwrap_or_default();
                    for (counts, did) in all.iter_mut().zip(now) {
                        *counts.entry(did.assertions).or_default() += 1;
                    }
                }
            }
            let mut steady = self.steady.lock().unwrap();
            for (group, all) in seen {
                steady.set_is_new(group, all.iter().map(is_new).collect());
            }
        }
        Ok(true)
    }
}
