//! The last looks at the changes that have survived: their tests once more without a change, and
//! whole programs in which one test can see what another has left behind.

use super::first_run::{LeftOut, by_program};
use super::judge::Judge;
use super::lane::{Active, Lane, Ran, Said};
use crate::left_out::LeftOutTests;
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::rust::session::{End, Tests, memory_for};
use crate::schedule::bounds::Halt;
use crate::schedule::queue::{Task, drain};
use crate::schedule::trial::limit;
use crate::schedule::{Failure, reason};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

/// What the last looks could not do.
#[derive(Default)]
pub struct Left {
    /// There was no time for all of it.
    pub is_late: bool,
    /// The survivors that were not tried with whole programs for that reason.
    untried: BTreeSet<u32>,
    has_no_memory: bool,
    /// The programs that do not pass as a whole without a change.
    failing: BTreeSet<String>,
}

impl Left {
    /// Each reason but the time, which the report has a line for.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.has_no_memory {
            notes.push(
                "Some changes that survived did not get their last check: there was not enough \
                 memory."
                    .to_string(),
            );
        }
        if !self.untried.is_empty() {
            notes.push(format!(
                "{} not tried with all tests in one process: there was not enough time.",
                these(self.untried.len())
            ));
        }
        if !self.failing.is_empty() {
            let failing: Vec<&str> = self.failing.iter().map(String::as_str).collect();
            notes.push(format!(
                "Some changes that survived were not tried with all tests in one process, which do \
                 not pass that way without a change: {}.",
                failing.join(", ")
            ));
        }
        notes
    }
}

/// The beginning of a note.
pub fn these(survivors: usize) -> String {
    match survivors {
        1 => "1 change that survived was".to_string(),
        count => format!("{count} changes that survived were"),
    }
}

/// A run of a whole program without a change that passed.
struct Whole {
    millis: u64,
    memory: u64,
}

/// What a run that notices something shows, to see whether the next one shows the same.
#[derive(Debug, PartialEq, Eq)]
enum Shows {
    Fail(Vec<String>),
    End,
    Hang,
}

/// What a whole program says about a change.
enum Answer {
    /// It does not notice it, and whether it came to it.
    Nothing {
        has_reached: bool,
    },
    Notices(Outcome),
    /// Something else can be the reason, or it did not come back.
    Unsure(&'static str),
}

impl<'a, P: Listen> Judge<'a, P> {
    /// Runs the tests of the survivors once more without a change. Those that fail now, or reach
    /// something else than before, do not do the same in every run.
    pub async fn look_again(&self, lanes: &mut [Lane<'a>], left: &mut Left) -> Result<(), Failure> {
        self.work.bounds.keep_free(Duration::ZERO);
        let done = self.unsteady.lock().unwrap().clone();
        let tests = self.tests_of_survivors().into_iter();
        let tests: Vec<usize> = tests.filter(|test| !done.contains(test)).collect();
        let tests = by_program(&self.seen.tests, tests);
        let (late, again) = (Mutex::new(&mut *left), Mutex::new(Vec::new()));
        // What unsteady tests reach now, and did not before.
        let more: Mutex<BTreeSet<u32>> = Mutex::default();
        let look = |ran: Result<Ran, Halt>, test: usize, is_last: bool| {
            let ran = match ran {
                Ok(ran) => ran,
                Err(Halt::Failed(failure)) => return Err(failure),
                Err(Halt::Deadline) => {
                    late.lock().unwrap().is_late = true;
                    return Ok(());
                }
                Err(Halt::Memory) if !is_last => {
                    again.lock().unwrap().push(test);
                    return Ok(());
                }
                Err(Halt::Memory) => {
                    late.lock().unwrap().has_no_memory = true;
                    return Ok(());
                }
            };
            let said = ran.said();
            if said == Said::Hangs && ran.others_ran && !is_last {
                again.lock().unwrap().push(test);
                return Ok(());
            }
            let before = &self.seen.known[&test].reached;
            if said != Said::Passes || ran.end.reached != *before {
                self.unsteady.lock().unwrap().insert(test);
                (more.lock().unwrap()).extend(ran.end.reached.difference(before));
            }
            if matches!(said, Said::Fails | Said::Hangs) {
                self.unreliable.lock().unwrap().insert(test);
            }
            Ok(())
        };
        let (count, look) = (lanes.len(), &look);
        let stays =
            |number: usize| number == 0 || number + self.work.bounds.watch.too_many() < count;
        for tests in tests {
            drain(lanes, tests, stays, |lane, test: usize| async move {
                let ran = self.run(&mut *lane, test, None).await;
                look(ran, test, false)?;
                Ok::<_, Failure>(lane)
            })
            .await?;
        }
        let alone = std::mem::take(&mut *again.lock().unwrap());
        for test in alone {
            let ran = self.run(&mut lanes[0], test, None).await;
            look(ran, test, true)?;
        }
        // No test seemed to come here, and one does now and then.
        for id in more.into_inner().unwrap() {
            let is_unreached = {
                let tally = self.tally.lock().unwrap();
                matches!(tally.get(id), Some(Outcome::NotReached))
            };
            if is_unreached {
                let reason = reason::UNSTEADY;
                self.set(id, Outcome::NotMeasured { reason });
            }
        }
        Ok(())
    }

    /// The tests that fail without a change now, and did not in the first run.
    pub fn unreliable_tests(&self) -> LeftOutTests {
        let mut all = LeftOutTests::default();
        for &test in self.unreliable.lock().unwrap().iter() {
            let reached = self.seen.known.get(&test).map(|known| &known.reached);
            let reached = reached.into_iter().flatten().copied();
            all.add(&self.seen.tests[test].shown, reached, false);
        }
        all
    }

    /// Runs each survivor with the whole programs of its tests, in one process and one thread. One
    /// after the other: a program never runs beside itself or beside another one.
    pub async fn try_whole(&self, lane: &mut Lane<'a>, left: &mut Left) -> Result<(), Failure> {
        let mut wholes: BTreeMap<usize, (Vec<String>, Whole)> = BTreeMap::new();
        // The programs that got no time.
        let mut late: BTreeSet<usize> = BTreeSet::new();
        let of_survivors = self.programs_of(self.tests_of_survivors());
        for program in of_survivors {
            let names = self.whole_program(program);
            // One test alone is what was run already.
            if names.len() < 2 {
                continue;
            }
            match self.whole_without(lane, program, &names).await {
                Ok(Some(whole)) => {
                    wholes.insert(program, (names, whole));
                }
                Ok(None) => {
                    let name = &self.work.programs()[program].target;
                    left.failing.insert(name.clone());
                }
                Err(Halt::Deadline) => {
                    late.insert(program);
                }
                Err(Halt::Memory) => left.has_no_memory = true,
                Err(Halt::Failed(failure)) => return Err(failure),
            }
        }
        for id in self.survivors() {
            let task = Task::new(id);
            let mut is_late = false;
            let mut is_told = false;
            for program in self.programs_of(self.seen.reaching(id)) {
                is_late |= late.contains(&program);
                if !wholes.contains_key(&program) || !self.is_survivor(id) {
                    continue;
                }
                if !std::mem::replace(&mut is_told, true) {
                    self.tally.lock().unwrap().trying(id);
                }
                let mut answer = self.ask_whole(lane, &task, program, &wholes).await;
                if matches!(answer, Err(Halt::Memory)) {
                    answer = self.ask_whole(lane, &task, program, &wholes).await;
                }
                match answer {
                    Ok(Answer::Nothing { .. }) => {}
                    Ok(Answer::Notices(outcome)) => self.set(id, outcome),
                    Ok(Answer::Unsure(reason)) => self.set(id, Outcome::NotMeasured { reason }),
                    Err(Halt::Deadline) => is_late = true,
                    Err(Halt::Memory) => left.has_no_memory = true,
                    Err(Halt::Failed(failure)) => return Err(failure),
                }
            }
            if is_late && self.is_survivor(id) {
                left.is_late = true;
                left.untried.insert(id);
            }
        }
        Ok(())
    }

    /// Asks the tests that need their neighbours about the changes that they reach and that nothing
    /// has noticed, by running their whole program. A change that gets no answer stays a possible weak
    /// spot, so nothing that goes wrong here has to be told.
    pub async fn ask_beside_others(&self, lane: &mut Lane<'a>) -> Result<(), Failure> {
        let mut needy: BTreeMap<usize, Vec<(&String, &BTreeSet<u32>)>> = BTreeMap::new();
        for (&test, (kind, reached)) in &self.seen.left_out {
            if *kind == LeftOut::NeedsOthers && !self.seen.unfinished.contains(&test) {
                let of = &self.seen.tests[test];
                let tests = needy.entry(of.program).or_default();
                tests.push((&of.shown, reached));
            }
        }
        for (program, tests) in needy {
            let open = self.work.to_test().filter(|id| self.is_open(*id));
            let open = open.filter(|id| tests.iter().any(|(_, reached)| reached.contains(id)));
            let open: Vec<u32> = open.collect();
            let names = self.whole_program(program);
            if open.is_empty() || names.len() < 2 {
                continue;
            }
            let whole = match self.whole_without(lane, program, &names).await {
                Ok(Some(whole)) => whole,
                Ok(None) | Err(Halt::Deadline | Halt::Memory) => continue,
                Err(Halt::Failed(failure)) => return Err(failure),
            };
            let count = u32::try_from(open.len()).unwrap_or(u32::MAX);
            if limit(whole.millis).saturating_mul(count) > self.work.bounds.left() / 2 {
                continue;
            }
            let wholes = BTreeMap::from([(program, (names, whole))]);
            for id in open {
                self.tally.lock().unwrap().trying(id);
                let task = Task::new(id);
                match self.ask_whole(lane, &task, program, &wholes).await {
                    Ok(Answer::Notices(outcome)) => self.set(id, outcome),
                    Ok(Answer::Nothing { has_reached: true }) => {
                        let by = tests.iter().filter(|(_, reached)| reached.contains(&id));
                        let names: Vec<&String> = by.map(|(name, _)| *name).collect();
                        self.have_answered(id, &names);
                    }
                    Ok(Answer::Nothing { .. } | Answer::Unsure(_)) => {}
                    Err(Halt::Deadline | Halt::Memory) => return Ok(()),
                    Err(Halt::Failed(failure)) => return Err(failure),
                }
            }
        }
        Ok(())
    }

    /// Whether nothing noticed it, or only tests reach it that were left out.
    fn is_open(&self, id: u32) -> bool {
        let tally = self.tally.lock().unwrap();
        let only_unreliable = Outcome::NotMeasured {
            reason: reason::UNRELIABLE,
        };
        let outcome = tally.get(id);
        matches!(outcome, Some(Outcome::Survived { .. })) || outcome == Some(&only_unreliable)
    }

    /// These did not notice the change beside their neighbours.
    fn have_answered(&self, id: u32, names: &[&String]) {
        let is_settled = {
            let mut tally = self.tally.lock().unwrap();
            for name in names {
                tally.has_answered(name, id);
            }
            !tally.is_reached_by_left_out(id)
        };
        if is_settled && !self.is_survivor(id) {
            let tests_run = names.len();
            self.set(id, Outcome::Survived { tests_run });
        }
    }

    fn programs_of(&self, tests: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let tests = tests.into_iter();
        tests.map(|test| self.seen.tests[test].program).collect()
    }

    /// How many survivors have tests in a program with more tests than that one.
    pub fn with_neighbours(&self) -> usize {
        let mut has_more: BTreeMap<usize, bool> = BTreeMap::new();
        let survivors = self.survivors().into_iter();
        let with = survivors.filter(|&id| {
            let mut programs = self.programs_of(self.seen.reaching(id)).into_iter();
            programs
                .any(|it| *(has_more.entry(it)).or_insert_with(|| self.whole_program(it).len() > 1))
        });
        with.count()
    }

    fn is_survivor(&self, id: u32) -> bool {
        let tally = self.tally.lock().unwrap();
        matches!(tally.get(id), Some(Outcome::Survived { .. }))
    }

    /// The tests of a program that can pass together: all but those that see the switches or are not
    /// steady.
    fn whole_program(&self, program: usize) -> Vec<String> {
        let unreliable = self.unreliable.lock().unwrap();
        let can_pass = |test: &usize| match self.seen.left_out.get(test) {
            Some((kind, _)) => *kind == LeftOut::NeedsOthers,
            None => !unreliable.contains(test),
        };
        let tests = self.seen.tests.iter().enumerate();
        let own = tests.filter(|(test, of)| {
            // The ignored ones are not known, and those without a turn may well pass.
            let is_there = self.seen.known.contains_key(test)
                || self.seen.left_out.contains_key(test)
                || self.seen.not_run.contains(test);
            of.program == program && is_there && can_pass(test)
        });
        own.map(|(_, of)| of.name.clone()).collect()
    }

    /// `None` when they do not pass together.
    async fn whole_without(
        &self,
        lane: &mut Lane<'a>,
        program: usize,
        names: &[String],
    ) -> Result<Option<Whole>, Halt> {
        let of = &self.work.programs()[program];
        let limit = lane.half();
        let ran = lane.run(of, Tests::Several(names), None, None, limit);
        let ran = ran.await?;
        let memory = self.work.ctx.settings.memory_limit_mb;
        match ran.said() {
            Said::Passes => Ok(Some(Whole {
                millis: u64::try_from(ran.end.took.as_millis()).unwrap_or(u64::MAX),
                memory: memory_for(ran.end.peak, ran.end.writable, memory),
            })),
            Said::Hangs => Err(Halt::Deadline),
            _ => Ok(None),
        }
    }

    async fn ask_whole(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        program: usize,
        wholes: &BTreeMap<usize, (Vec<String>, Whole)>,
    ) -> Result<Answer, Halt> {
        let (names, whole) = &wholes[&program];
        let of = &self.work.programs()[program];
        let active = Active {
            id: task.id,
            reruns_left: &task.reruns_left,
        };
        let limit = limit(whole.millis);
        let run = async |lane: &mut Lane<'a>, active| {
            let tests = Tests::Several(names);
            lane.run(of, tests, active, Some(whole.memory), limit).await
        };
        let mut shown: Option<Shows> = None;
        for _ in 0..2 {
            let ran = run(lane, Some(active)).await?;
            let now = match ran.said() {
                Said::Passes if shown.is_none() => {
                    let has_reached = ran.end.reached.contains(&task.id);
                    return Ok(Answer::Nothing { has_reached });
                }
                Said::Passes => return Ok(Answer::Unsure(reason::FAILED_ONCE)),
                Said::Nothing | Said::Ignored => {
                    return Ok(Answer::Unsure(super::judge::why_nothing(&ran)));
                }
                Said::Hangs => Shows::Hang,
                Said::Fails => match &ran.end.end {
                    End::Failed { names } => Shows::Fail(names.clone()),
                    _ => Shows::End,
                },
            };
            if !ran.end.reached.contains(&task.id) {
                return Ok(Answer::Unsure(reason::OTHER_CAUSE));
            }
            if shown.is_some_and(|before| before != now) {
                return Ok(Answer::Unsure(reason::UNSTEADY));
            }
            shown = Some(now);
        }
        // The first pass without it was `whole_without`.
        let without = run(lane, None).await?;
        Ok(match (without.said(), shown) {
            (Said::Passes, Some(Shows::Hang)) => Answer::Notices(Outcome::TimedOut),
            (Said::Passes, Some(Shows::Fail(failed))) => {
                let test = self.shown(program, &failed);
                Answer::Notices(Outcome::Killed { test })
            }
            (Said::Passes, _) => Answer::Notices(Outcome::Killed {
                test: format!("all tests of {} in one process", of.target),
            }),
            _ => Answer::Unsure(reason::NOT_CONFIRMED),
        })
    }

    /// The first of these tests, as the report names it.
    fn shown(&self, program: usize, failed: &[String]) -> String {
        let first = failed.first().map_or("", String::as_str);
        let mut tests = self.seen.tests.iter();
        let test = tests.find(|test| test.program == program && test.name == first);
        test.map_or_else(|| first.to_string(), |test| test.shown.clone())
    }
}
