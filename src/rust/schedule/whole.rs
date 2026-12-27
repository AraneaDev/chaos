//! The last looks at the changes that have survived: their tests once more without a change, and
//! whole programs in which one test can see what another has left behind.

use super::first_run::LeftOut;
use super::judge::Judge;
use super::lane::{Active, Lane, Ran, Said};
use crate::mutant::Outcome;
use crate::rust::session::{End, Tests, memory_for};
use crate::schedule::bounds::Halt;
use crate::schedule::queue::{Task, drain};
use crate::schedule::trial::limit;
use crate::schedule::{Failure, Progress, reason};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

/// What the last looks could not do.
#[derive(Default)]
pub struct Left {
    /// There was no time for all of it.
    pub is_late: bool,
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
    Nothing,
    Notices(Outcome),
    /// Something else can be the reason, or it did not come back.
    Unsure(&'static str),
    Alone,
}

impl<'a, P: Fn(Progress)> Judge<'a, P> {
    /// Runs the tests of the survivors once more without a change. Those that fail now, or reach
    /// something else than before, do not do the same in every run.
    pub async fn look_again(&self, lanes: &mut [Lane<'a>], left: &mut Left) -> Result<(), Failure> {
        self.work.bounds.keep_free(Duration::ZERO);
        let done = self.unsteady.lock().unwrap().clone();
        let tests = self.tests_of_survivors().into_iter();
        let tests: Vec<usize> = tests.filter(|test| !done.contains(test)).collect();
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
        drain(lanes, tests, stays, |lane, test: usize| async move {
            let ran = self.run(&mut *lane, test, None).await;
            look(ran, test, false)?;
            Ok::<_, Failure>(lane)
        })
        .await?;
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

    /// Runs each survivor with the whole programs of its tests, in one process and one thread.
    pub async fn try_whole(&self, lanes: &mut [Lane<'a>], left: &mut Left) -> Result<(), Failure> {
        let mut wholes: BTreeMap<usize, (Vec<String>, Whole)> = BTreeMap::new();
        let of_survivors = self.tests_of_survivors();
        let program_of = |test: &usize| self.seen.tests[*test].program;
        let programs: BTreeSet<usize> = of_survivors.iter().map(program_of).collect();
        for program in programs {
            let names = self.whole_program(program);
            // One test alone is what was run already.
            if names.len() < 2 {
                continue;
            }
            let name = &self.work.programs()[program].target;
            match self.whole_without(&mut lanes[0], program, &names).await {
                Ok(Some(whole)) => {
                    wholes.insert(program, (names, whole));
                }
                Ok(None) => {
                    left.failing.insert(name.clone());
                }
                Err(Halt::Deadline) => left.is_late = true,
                Err(Halt::Memory) => left.has_no_memory = true,
                Err(Halt::Failed(failure)) => return Err(failure),
            }
        }
        let mut tasks = Vec::new();
        for id in self.survivors() {
            let programs: BTreeSet<usize> =
                (self.seen.reaching(id).iter().map(program_of)).collect();
            let with = programs.into_iter().filter(|it| wholes.contains_key(it));
            tasks.extend(with.map(|program| (Task::new(id), program)));
        }
        let (rest, later) = (Mutex::new(&mut *left), Mutex::new(Vec::new()));
        let (wholes, count) = (&wholes, lanes.len());
        let stays =
            |number: usize| number == 0 || number + self.work.bounds.watch.too_many() < count;
        drain(lanes, tasks, stays, |lane, (task, program)| {
            let (rest, later) = (&rest, &later);
            async move {
                match self.ask_whole(&mut *lane, &task, program, wholes).await {
                    Ok(Answer::Alone) | Err(Halt::Memory) => {
                        later.lock().unwrap().push((task, program));
                    }
                    answer => self.take_whole(&task, answer, *rest.lock().unwrap())?,
                }
                Ok::<_, Failure>(lane)
            }
        })
        .await?;
        for (task, program) in later.into_inner().unwrap() {
            let answer = self.ask_whole(&mut lanes[0], &task, program, wholes).await;
            self.take_whole(&task, answer, left)?;
        }
        Ok(())
    }

    fn take_whole(
        &self,
        task: &Task,
        answer: Result<Answer, Halt>,
        left: &mut Left,
    ) -> Result<(), Failure> {
        match answer {
            Ok(Answer::Nothing) => {}
            Ok(Answer::Notices(outcome)) => self.set(task.id, outcome),
            Ok(answer @ (Answer::Unsure(_) | Answer::Alone)) => {
                let reason = match answer {
                    Answer::Unsure(reason) => reason,
                    _ => reason::BUSY,
                };
                // Another program can have noticed it.
                if self.is_survivor(task.id) {
                    self.set(task.id, Outcome::NotMeasured { reason });
                }
            }
            Err(Halt::Deadline) => left.is_late = true,
            Err(Halt::Memory) => left.has_no_memory = true,
            Err(Halt::Failed(failure)) => return Err(failure),
        }
        Ok(())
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
        if !self.is_survivor(task.id) {
            return Ok(Answer::Nothing);
        }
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
                Said::Passes if shown.is_none() => return Ok(Answer::Nothing),
                Said::Passes => return Ok(Answer::Unsure(reason::FAILED_ONCE)),
                Said::Nothing | Said::Ignored => {
                    return Ok(Answer::Unsure(super::judge::why_nothing(&ran)));
                }
                Said::Hangs if ran.others_ran => return Ok(Answer::Alone),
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
            (Said::Hangs, _) if without.others_ran => Answer::Alone,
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
