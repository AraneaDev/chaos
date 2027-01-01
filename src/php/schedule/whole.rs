//! The last step for the mutants that have survived: runs of whole test files. The top of
//! `schedule.rs` tells why.

use super::known::{Said, Tests};
use super::lane::Lane;
use super::{Round, Task, Tested, Without, named};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, reason};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// How often whole files have to notice a mutant that the tests which reached it do not. A test
/// beside these can fail now and then by itself.
const DEFECTS: usize = 3;

/// What the runs of whole files could not find out.
#[derive(Default)]
pub struct Left {
    /// There was no time for all of it.
    pub is_late: bool,
    /// Some did not fit in the memory.
    has_no_memory: bool,
    /// Files that do not pass as a whole without a mutant.
    pub failing: BTreeSet<PathBuf>,
    /// The mutants that they noticed, and that nothing showed again.
    not_passing: BTreeSet<u32>,
    /// The mutants that a test noticed which does not do the same in every run.
    unsteady: BTreeSet<u32>,
}

impl Left {
    fn add(&mut self, other: Left) {
        self.is_late |= other.is_late;
        self.has_no_memory |= other.has_no_memory;
        self.failing.extend(other.failing);
        self.not_passing.extend(other.not_passing);
        self.unsteady.extend(other.unsteady);
    }

    /// Each reason but the time, which the report has a line for.
    pub fn notes(&self, root: &Path) -> Vec<String> {
        let mut notes = Vec::new();
        if self.has_no_memory {
            notes.push(
                "Some changes that survived were not tried with whole test files: there was not \
                 enough memory."
                    .to_string(),
            );
        }
        if !self.failing.is_empty() {
            let files: Vec<PathBuf> = self.failing.iter().cloned().collect();
            notes.push(format!(
                "Some changes that survived were not tried with whole test files, which do not \
                 pass that way without a change: {}.",
                named(&files, root)
            ));
        }
        let mut not_confirmed = |mutants: &BTreeSet<u32>, why: &str| {
            let (n, word, with) = match mutants.len() {
                0 => return,
                1 => (1, "change is", "it"),
                n => (n, "changes are", "them"),
            };
            notes.push(format!(
                "{n} {word} not counted as caught, although whole test files failed with {with}: \
                 {why}."
            ));
        };
        not_confirmed(
            &self.not_passing,
            "after that they did not pass without a change",
        );
        not_confirmed(
            &self.unsteady,
            "the test that did so does not do the same in every run without a change",
        );
        notes
    }
}

impl<'a, P: Listen> Round<'a, P> {
    /// Runs whole files with each mutant that has survived. What cannot be done leaves a mutant as
    /// it was, and is in the answer. `unsteady` has the tests that do not do the same in every run,
    /// so that these notice nothing.
    pub async fn try_whole_files(
        &self,
        lane: &mut Lane<'a>,
        unsteady: &BTreeSet<String>,
    ) -> Result<Left, Failure> {
        // The files between which statics of the audited file can keep a value.
        let has_statics = self.work.ctx.instrumented.has_statics;
        let keeping = has_statics.then(|| self.known.files_that_reach()).flatten();
        let whole = WholeFiles { keeping, unsteady };
        let survived = std::mem::take(&mut *self.survived.lock().unwrap());
        let mut before = BTreeMap::new();
        let mut left = Left::default();
        for (id, ran) in survived {
            let outcome = self.tally.lock().unwrap().get(id).cloned();
            let Some(outcome @ Outcome::Survived { .. }) = outcome else {
                continue;
            };
            let task = Task::new(id);
            let mut now = Left::default();
            let mut tested = self
                .with_their_neighbours(lane, &task, &whole, &ran, &mut now)
                .await;
            if matches!(tested, Ok(Some(Tested::Unsure(_)))) {
                now = Left::default();
                tested = self
                    .with_their_neighbours(lane, &task, &whole, &ran, &mut now)
                    .await;
            }
            match tested {
                Ok(None) => left.add(now),
                Err(Halt::Memory) => left.has_no_memory = true,
                Ok(Some(Tested::Outcome(outcome))) => self.set(id, outcome),
                Ok(Some(Tested::Unsure(reason))) => self.set(id, Outcome::NotMeasured { reason }),
                Ok(Some(Tested::Killed {
                    outcome: now, by, ..
                })) => {
                    self.set(id, now);
                    self.keep_time_for(lane, &by);
                    self.kills.lock().unwrap().push((by, task));
                    before.insert(id, outcome);
                }
                Err(Halt::Deadline) => {
                    left.is_late = true;
                    break;
                }
                Err(Halt::Failed(failure)) => return Err(failure),
            }
            self.tally.lock().unwrap().settle(id);
        }
        let mut again = Vec::new();
        left.is_late |= !self.check_again(lane, &mut again).await?;
        left.not_passing = again.iter().map(|task| task.id).collect();
        // There was no time to see whether these pass without it.
        let is_open = |id: &u32| {
            let tally = self.tally.lock().unwrap();
            matches!(tally.get(*id), Some(Outcome::NotMeasured { .. }))
        };
        let open: Vec<u32> = before.keys().copied().filter(is_open).collect();
        for id in left.not_passing.iter().chain(&open) {
            self.set(*id, before[id].clone());
        }
        Ok(left)
    }

    /// Runs the whole files of the tests that reached a mutant, which none of these has noticed: a
    /// test beside them can use what one of them has worked out. With `WholeFiles::keeping` these
    /// files run together first, since a value can be kept from one to another. `ran` has what
    /// PHPUnit has accepted before. `None` when nothing new comes of it, and `left` then has what
    /// could not be found out.
    async fn with_their_neighbours(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        whole: &WholeFiles<'_>,
        ran: &[Tests],
        left: &mut Left,
    ) -> Result<Option<Tested>, Halt> {
        let keeping = whole.keeping.as_ref();
        let reached_by = self.known.reached_by(task.id);
        if reached_by.is_empty() {
            return Ok(None);
        }
        let own = self.known.whole_files(&reached_by);
        let by_itself = |file: &PathBuf| Tests::all_in(std::slice::from_ref(file));
        let has_run = |file: &PathBuf| {
            let all = self.known.numbers(&by_itself(file));
            let mut ran = ran.iter().map(|ran| self.known.numbers(ran));
            !all.is_empty() && ran.any(|ran| all.is_subset(&ran))
        };
        // The order of the files matters when they keep something.
        let is_done = |tests: &Tests| match keeping {
            Some(keeping) if tests == keeping && tests.files.len() > 1 => {
                ran.iter().any(|ran| self.known.same(ran) == *tests)
            }
            _ => tests.files.iter().all(has_run),
        };
        let mut ways: VecDeque<Tests> = keeping.or(own.as_ref()).cloned().into_iter().collect();
        let mut tried: Vec<Tests> = Vec::new();
        let mut has_lost = false;
        while let Some(tests) = ways.pop_front() {
            if tried.contains(&tests) || is_done(&tests) {
                continue;
            }
            if tried.is_empty() {
                self.tally.lock().unwrap().trying(task.id);
            }
            let of_each = tests.files.iter().map(by_itself);
            match self.noticed_each_time(lane, task, &tests).await? {
                Whole::Tested(Tested::Killed { outcome, .. }) if whole.is_unsteady(&outcome) => {
                    left.unsteady.insert(task.id);
                    ways.extend(of_each);
                }
                Whole::Tested(tested) => return Ok(Some(tested)),
                Whole::Lost => has_lost = true,
                // One that did not get to it can have been kept from that by another file.
                Whole::Accepted { reached_in } => {
                    let own_files = own.iter().flat_map(|own| &own.files);
                    let missing: Vec<&PathBuf> = own_files
                        .clone()
                        .filter(|file| !reached_in.contains(*file))
                        .collect();
                    match &own {
                        Some(own)
                            if Some(&tests) == keeping
                                && tests != *own
                                && missing.len() == own.files.len() =>
                        {
                            ways.push_back(own.clone());
                        }
                        _ => ways.extend(missing.into_iter().map(by_itself)),
                    }
                }
                Whole::NoMemory => {
                    left.has_no_memory = true;
                    ways.extend(of_each);
                }
                Whole::Fails => {
                    // Else each of them tells by itself, and nothing is kept between them.
                    if tests.files.len() == 1 || Some(&tests) == keeping {
                        left.failing.extend(tests.files.iter().cloned());
                    }
                    ways.extend(of_each);
                }
            }
            tried.push(tests);
        }
        let reason = reason::LOST_PROCESS;
        Ok(has_lost.then_some(Tested::Outcome(Outcome::NotMeasured { reason })))
    }

    /// Whether whole files notice a mutant in each of `DEFECTS` runs, and pass without it.
    async fn noticed_each_time(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
    ) -> Result<Whole, Halt> {
        match self.without(lane, tests, false).await {
            Ok(Without::Pass(_)) => {}
            Ok(Without::Fail | Without::Stopped(_)) => return Ok(Whole::Fails),
            Err(Halt::Memory) => return Ok(Whole::NoMemory),
            Err(halt) => return Err(halt),
        }
        for number in 1..=DEFECTS {
            let run = match self.run(lane, task, tests).await {
                Ok(Ok(run)) => run,
                Ok(Err(reason)) => return Ok(Whole::Tested(Tested::Unsure(reason))),
                Err(Halt::Memory) => return Ok(Whole::NoMemory),
                Err(halt) => return Err(halt),
            };
            match run.said {
                Said::Defect(_) if run.reached && number < DEFECTS => {}
                Said::Defect(_) => return Ok(Whole::Tested(run.noticed_by(tests))),
                Said::Nothing => return Ok(Whole::Tested(Tested::Unsure(reason::NO_JOB))),
                _ if run.ran.end.lost.contains(&task.id) => return Ok(Whole::Lost),
                // PHPUnit accepts it, also when the mutant changes which tests there are.
                Said::Clean | Said::Open(_) => {
                    let end = &run.ran.end;
                    let reached_in = if end.loading.contains(&task.id) {
                        tests.files.iter().cloned().collect()
                    } else {
                        let tests = end.tests.iter();
                        let reaching = tests.filter(|test| test.reached.contains(&task.id));
                        reaching.map(|test| test.file.clone()).collect()
                    };
                    return Ok(Whole::Accepted { reached_in });
                }
            }
        }
        unreachable!("the last time does not go on")
    }
}

/// How to run whole files, for all mutants.
struct WholeFiles<'t> {
    /// The files between which statics of the audited file can keep a value.
    keeping: Option<Tests>,
    /// The tests that do not do the same in every run without a mutant.
    unsteady: &'t BTreeSet<String>,
}

impl WholeFiles<'_> {
    /// Whether it is the work of a test that can do so without the mutant.
    fn is_unsteady(&self, outcome: &Outcome) -> bool {
        let Outcome::Killed { test } = outcome else {
            return false;
        };
        let method = test.split_once('#').map_or(&**test, |(method, _)| method);
        self.unsteady.contains(test) || self.unsteady.contains(method)
    }
}

/// What whole files say about a mutant that the tests which reached it do not notice.
enum Whole {
    /// They notice it, or nobody knows.
    Tested(Tested),
    /// They do not.
    Accepted {
        /// The files with a test that got to it.
        reached_in: BTreeSet<PathBuf>,
    },
    /// They do not, and a process reached it without having it on.
    Lost,
    /// They do not pass without it.
    Fails,
    NoMemory,
}
