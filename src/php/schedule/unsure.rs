//! What to make of a mutant when a test that had to do with it fails now and then, also without a
//! mutant. Such a test proves nothing with one failure, and nothing when it passes. So what it
//! noticed has to come twice in a row between two runs that pass without the mutant, and else the
//! mutant is tested again with the other tests only.

use super::doubts::Doubts;
use super::known::{Known, Said, Tests};
use super::lane::Lane;
use super::{Round, Task, Without};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::schedule::bounds::Halt;
use crate::schedule::repeats::Repeats;
use crate::schedule::{Failure, reason};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// What was seen of tests that may fail by themselves.
#[derive(Default)]
pub struct Unsure {
    /// The tests that noticed each mutant, and the way in which they failed.
    caught: Mutex<BTreeMap<u32, (Tests, String)>>,
    /// Tests that failed with a mutant, when nothing tells whether that is its work.
    failed: Mutex<BTreeMap<u32, BTreeSet<String>>>,
    /// Tests that do less with a mutant beside them than they should.
    less: Mutex<BTreeMap<u32, BTreeSet<String>>>,
    /// The tests that failed in the last run without a mutant that did not pass.
    failed_now: Mutex<BTreeSet<String>>,
    /// Tests that failed without a mutant after they had passed that way.
    failed_since: Mutex<BTreeSet<String>>,
}

impl Unsure {
    pub fn is_caught(&self, id: u32, by: &Tests, way: String) {
        self.caught.lock().unwrap().insert(id, (by.clone(), way));
    }

    pub fn has_failed(&self, id: u32, tests: BTreeSet<String>) {
        let mut failed = self.failed.lock().unwrap();
        failed.entry(id).or_default().extend(tests);
    }

    pub fn does_less(&self, id: u32, tests: BTreeSet<String>) {
        let mut less = self.less.lock().unwrap();
        less.entry(id).or_default().extend(tests);
    }

    pub fn fails_now(&self, tests: BTreeSet<String>) {
        *self.failed_now.lock().unwrap() = tests;
    }

    /// Those of `fails_now` passed before.
    pub fn failed_since(&self) {
        let now = self.failed_now.lock().unwrap().clone();
        self.failed_since.lock().unwrap().extend(now);
    }

    pub fn add(&self, other: Unsure) {
        for (id, tests) in other.failed.into_inner().unwrap() {
            self.has_failed(id, tests);
        }
        for (id, tests) in other.less.into_inner().unwrap() {
            self.does_less(id, tests);
        }
    }
}

/// Which tests can fail by themselves, and for which mutants that matters.
#[derive(Default)]
pub struct Found {
    /// Their names.
    pub tests: BTreeSet<String>,
    /// The mutants to test with the other tests only.
    pub again: BTreeSet<u32>,
    /// There was no time to repeat what every test has noticed.
    pub is_late: bool,
}

impl<'a, P: Listen> Round<'a, P> {
    /// Looks once more at what these tests have noticed, when one of them can fail by itself.
    /// Adds to `doubts` those that turn out to do so.
    pub async fn look_at_kills(
        &self,
        lane: &mut Lane<'a>,
        doubts: &mut Doubts,
        found: &mut Found,
        repeats: &mut Repeats<Tests>,
    ) -> Result<(), Failure> {
        let failed = self.unsure.failed.lock().unwrap().clone();
        let without = self.unsure.failed_since.lock().unwrap().clone();
        let proven: BTreeSet<String> = (doubts.unsteady.keys().cloned()).chain(without).collect();
        found.tests.extend(proven.iter().cloned());
        found.tests.extend(failed.into_values().flatten());
        let mut caught = self.unsure.caught.lock().unwrap().clone();
        caught.retain(|&id, _| {
            let tally = self.tally.lock().unwrap();
            let outcome = tally.get(id);
            matches!(outcome, Some(Outcome::Killed { .. } | Outcome::TimedOut))
        });
        let (in_time, passed) = self.repeat(lane, &caught, repeats).await?;
        found.is_late |= !in_time;
        found.tests.extend(passed);
        for (id, (by, _)) in caught {
            let names = self.known.names_of(&by);
            let in_doubt: BTreeSet<String> = names.intersection(&found.tests).cloned().collect();
            if in_doubt.is_empty() || self.is_noticed_twice(lane, id, &by).await? {
                continue;
            }
            for name in in_doubt.intersection(&proven) {
                let reached = self.known.noticed_by_name(name);
                doubts
                    .unsteady
                    .entry(name.clone())
                    .or_default()
                    .extend(reached);
            }
            self.unsure.has_failed(id, in_doubt);
            found.again.insert(id);
        }
        // With these the tests stopped before all of them had their turn.
        let tally = self.tally.lock().unwrap();
        let of_this = self.known.reached().into_iter();
        found.again.extend(of_this.filter(|&id| {
            let Some(Outcome::NotMeasured { reason }) = tally.get(id) else {
                return false;
            };
            [
                reason::FAILED_ONCE,
                reason::OTHER_CAUSE,
                reason::NOT_CONFIRMED,
            ]
            .contains(reason)
        }));
        Ok(())
    }

    /// Whether these tests fail with a mutant twice in a row, and pass without it before and after.
    /// With that order one that fails in every second run does not get through.
    async fn is_noticed_twice(
        &self,
        lane: &mut Lane<'a>,
        id: u32,
        by: &Tests,
    ) -> Result<bool, Failure> {
        let task = Task::new(id);
        let all = async {
            if !matches!(self.run_without(lane, by).await?, Without::Pass(_)) {
                return Ok(false);
            }
            for _ in 0..2 {
                match self.run(lane, &task, by).await? {
                    Ok(run) if run.reached && matches!(run.said, Said::Defect(_)) => {}
                    _ => return Ok(false),
                }
            }
            let last = self.run_without(lane, by).await?;
            Ok(matches!(last, Without::Pass(_)))
        };
        match all.await {
            Ok(is_noticed) => Ok(is_noticed),
            Err(Halt::Failed(failure)) => Err(failure),
            Err(Halt::Memory | Halt::Deadline) => Ok(false),
        }
    }

    /// Tells of each mutant for which a test gives no answer which tests these are, so that it is
    /// a possible weak spot and not only a number.
    pub fn name_those_without_answer(&self, doubts: &Doubts, ids: &BTreeSet<u32>) {
        let failed = self.unsure.failed.lock().unwrap();
        let less = self.unsure.less.lock().unwrap();
        for &id in ids {
            let outcome = self.tally.lock().unwrap().get(id).cloned();
            let Some(outcome) = outcome else { continue };
            let mut names = doubts.about(id, &outcome);
            let why = match outcome {
                Outcome::NotMeasured { reason } if reason::is_of_a_test(reason) => Some(reason),
                Outcome::Survived { .. } => None,
                Outcome::NotReached if !names.is_empty() => None,
                _ => continue,
            };
            names.extend(failed.get(&id).into_iter().flatten().cloned());
            if why.is_some() {
                names.extend(less.get(&id).into_iter().flatten().cloned());
            }
            let all = self.known.who_can_notice(id);
            let has_others = match why {
                Some(reason::UNRELIABLE) => false,
                Some(reason::ALSO_UNRELIABLE) => true,
                _ => !all.is_subset(&names),
            };
            // All that got to it, and not one of them has said anything.
            let is_known = [reason::UNRELIABLE, reason::ALSO_UNRELIABLE];
            let is_known = why.is_some_and(|reason| is_known.contains(&reason));
            if names.is_empty() && why.is_some() && !is_known {
                (self.tally.lock().unwrap()).no_answer(id, &all, false);
            } else if !names.is_empty() {
                (self.tally.lock().unwrap()).no_answer(id, &names, has_others);
            }
        }
    }
}

impl Known {
    fn noticed_by_name(&self, name: &str) -> BTreeSet<u32> {
        let numbers = (0..self.count_of_groups()).filter(|&n| self.names_in(n).contains(name));
        numbers.flat_map(|number| self.noticed_by(number)).collect()
    }
}
