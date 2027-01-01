//! Lets each test that noticed something do so again. See `schedule/repeats.rs`.

use super::known::{Said, Tests};
use super::lane::Lane;
use super::{Round, Task};
use crate::listen::Listen;
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::schedule::repeats::Repeats;
use std::collections::{BTreeMap, BTreeSet};

impl<'a, P: Listen> Round<'a, P> {
    /// Repeats what each of these tests has noticed that had no turn yet. Gives the names of those
    /// that do not fail again, and false when there was no time.
    pub(super) async fn repeat(
        &self,
        lane: &mut Lane<'a>,
        caught: &BTreeMap<u32, (Tests, String)>,
        repeats: &mut Repeats<Tests>,
    ) -> Result<(bool, BTreeSet<String>), Failure> {
        let caught = caught.iter();
        repeats.start(caught.map(|(id, (by, way))| (by.clone(), *id, way.clone())));
        let mut odd = BTreeSet::new();
        while let Some(turn) = repeats.next() {
            match self.fail_again(lane, turn).await {
                Ok(passed) => {
                    for tests in passed {
                        repeats.has_passed(&tests);
                        odd.extend(self.known.names_of(&tests));
                    }
                }
                Err(Halt::Failed(failure)) => return Err(failure),
                Err(Halt::Memory | Halt::Deadline) => return Ok((false, odd)),
            }
        }
        Ok((true, odd))
    }

    /// Runs each of these with its mutant, first all together. Gives those that pass now.
    async fn fail_again(
        &self,
        lane: &mut Lane<'a>,
        mut turn: BTreeMap<Tests, u32>,
    ) -> Result<Vec<Tests>, Halt> {
        let failed = self.fail_together(lane, &turn).await?;
        let has_failed = |tests: &Tests| one_of(tests).is_some_and(|name| failed.contains(name));
        turn.retain(|tests, _| !has_failed(tests));
        let mut passed = Vec::new();
        for (tests, id) in turn {
            let fails = match self.run(lane, &Task::new(id), &tests).await? {
                Ok(run) => run.reached && matches!(run.said, Said::Defect(_)),
                Err(_) => false,
            };
            if !fails {
                passed.push(tests);
            }
        }
        Ok(passed)
    }

    /// Runs these tests together, each with its own mutant. Gives the names of those that fail.
    async fn fail_together(
        &self,
        lane: &mut Lane<'a>,
        turn: &BTreeMap<Tests, u32>,
    ) -> Result<BTreeSet<String>, Halt> {
        // One that is reached while a file loads would be on too late.
        let in_tests = |id: u32| !self.known.is_loading(id);
        let shared = turn.iter().filter(|(_, id)| in_tests(**id));
        let shared = shared.filter_map(|(tests, id)| Some((one_of(tests)?.clone(), *id)));
        let shared: BTreeMap<String, u32> = shared.collect();
        let mut failed = BTreeSet::new();
        if shared.len() < 2 {
            return Ok(failed);
        }
        let those = |tests: &&Tests| one_of(tests).is_some_and(|name| shared.contains_key(name));
        for all in super::joined(turn.keys().filter(those)) {
            for tests in self.known.split(all, &|tests| lane.fits(tests)) {
                let end = lane.run_each(&tests, &shared).await?;
                let fails = end.tests.into_iter().filter(|test| {
                    let id = test.method.as_ref().and_then(|name| shared.get(name));
                    let is_reached = id.is_some_and(|id| test.reached.contains(id));
                    is_reached && !test.passed && !test.blocked
                });
                failed.extend(fails.filter_map(|test| test.method));
            }
        }
        Ok(failed)
    }
}

/// The name of the test when there is one.
fn one_of(tests: &Tests) -> Option<&String> {
    match tests.methods.as_deref() {
        Some([name]) => Some(name),
        _ => None,
    }
}
