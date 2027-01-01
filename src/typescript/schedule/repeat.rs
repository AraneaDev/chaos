//! Lets each test that caught something do so again. See `schedule/repeats.rs`.

use super::Round;
use super::lane::{Job, Lane};
use super::plan::{By, Said, limit};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::schedule::repeats::{Repeats, way};
use crate::schedule::signals::MOST_RERUNS;
use crate::typescript::session::{JobEnd, State, TestId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;

impl<'a, P: Listen> Round<'a, P> {
    /// Repeats catches of each test that has had no turn yet. Gives the tests that did not fail
    /// again, and false when there was no time.
    pub(super) async fn repeat(
        &self,
        lane: &mut Lane<'a>,
        repeats: &mut Repeats<TestId>,
    ) -> Result<(bool, HashSet<TestId>), Failure> {
        repeats.start(self.caught_by_a_test());
        let mut odd = HashSet::new();
        while let Some(turn) = repeats.next() {
            match self.fail_again(lane, turn).await {
                Ok(passed) => {
                    passed.iter().for_each(|test| repeats.has_passed(test));
                    odd.extend(passed);
                }
                Err(Halt::Failed(failure)) => return Err(failure),
                Err(Halt::Memory | Halt::Deadline) => return Ok((false, odd)),
            }
        }
        Ok((true, odd))
    }

    fn caught_by_a_test(&self) -> Vec<(TestId, u32, String)> {
        let odd = self.odd.lock().unwrap();
        let tally = self.tally.lock().unwrap();
        let by_test = odd.caught.iter().filter_map(|(&id, (_, by))| match by {
            By::Test {
                id: test, message, ..
            } => Some((test.clone(), id, way(message))),
            _ => None,
        });
        let is_caught = |id| matches!(tally.get(id), Some(Outcome::Killed { .. }));
        by_test.filter(|(_, id, _)| is_caught(*id)).collect()
    }

    /// Runs each of these tests with its mutant, first all together. Gives those that pass now.
    async fn fail_again(
        &self,
        lane: &mut Lane<'a>,
        mut turn: BTreeMap<TestId, u32>,
    ) -> Result<Vec<TestId>, Halt> {
        let failed = self.fail_together(lane, &turn).await?;
        turn.retain(|test, _| !failed.contains(test));
        let mut passed = Vec::new();
        // They can need what was there when they failed.
        for (test, id) in turn {
            if !self.fails_as_before(lane, id, &test).await? {
                passed.push(test);
            }
        }
        Ok(passed)
    }

    /// Runs the files of these tests once, each test with its own mutant. Gives those that fail.
    async fn fail_together(
        &self,
        lane: &mut Lane<'a>,
        turn: &BTreeMap<TestId, u32>,
    ) -> Result<BTreeSet<TestId>, Halt> {
        let first = self.known.first;
        // One that is reached while the file loads would be on too late, and those that run out of
        // time would take the time of the others.
        let can_share = |id: u32| {
            let plan = first.plan(id);
            let caught = self.odd.lock().unwrap().caught.get(&id).cloned();
            let in_time = matches!(
                caught,
                Some((
                    _,
                    By::Test {
                        timed_out: None,
                        ..
                    }
                ))
            );
            in_time && !plan.loading && !plan.from_start
        };
        let shared = turn.iter().filter(|(_, id)| can_share(**id));
        let shared: HashMap<&TestId, u32> = shared.map(|(test, id)| (test, *id)).collect();
        if shared.len() < 2 {
            return Ok(BTreeSet::new());
        }
        let files: HashSet<(&str, &PathBuf)> =
            (shared.keys().map(|test| (&*test.project, &test.file))).collect();
        // The others run along, since a test can need the one before it.
        let usable = first.tests.iter().filter(|test| {
            matches!(test.state, State::Passed | State::Skipped)
                && files.contains(&(&*test.id.project, &test.id.file))
        });
        let tests: Vec<TestId> = usable.map(|test| test.id.clone()).collect();
        let each: Vec<u32> = (tests.iter())
            .map(|test| shared.get(test).copied().unwrap_or(0))
            .collect();
        let job = Job {
            each: &each,
            ..super::off(self.work, &tests, self.place_of_all())
        };
        let ran = lane.run(job).await?;
        let (JobEnd::Done(result) | JobEnd::Undecided(result)) = ran.end else {
            return Ok(BTreeSet::new());
        };
        let failed = result.tests.into_iter().filter(|test| {
            let id = shared.get(&test.id);
            test.state == State::Failed && id.is_some_and(|id| test.reached.contains(id))
        });
        Ok(failed.map(|test| test.id).collect())
    }

    /// Whether this test fails again in a run like the one in which it caught this mutant.
    async fn fails_as_before(
        &self,
        lane: &mut Lane<'a>,
        id: u32,
        test: &TestId,
    ) -> Result<bool, Halt> {
        let caught = self.odd.lock().unwrap().caught.get(&id).cloned();
        let Some((tests, _)) = caught else {
            return Ok(false);
        };
        let plan = self.known.first.plan(id);
        let reruns_left = AtomicUsize::new(MOST_RERUNS);
        let job = Job {
            mutant: Some(id),
            tests: &tests,
            each: &[],
            limit: limit(self.work.first_took()),
            place: self.place(&plan),
            from_start: plan.from_start,
            more: false,
            reruns_left: Some(&reruns_left),
        };
        let ran = lane.run(job).await?;
        let is_same =
            matches!(Said::of(&ran.end), Said::Noticed(By::Test { id, .. }) if id == *test);
        Ok(is_same && ran.stopped_by.is_none())
    }
}
