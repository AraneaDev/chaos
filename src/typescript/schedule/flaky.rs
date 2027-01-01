//! What to make of a mutant when a test that had to do with it also fails without one, and not each
//! time. Such a test proves nothing with one failure, and nothing when it passes. So what it noticed
//! has to come twice in a row between two runs that pass without the mutant. Else the mutant is
//! tested again with the other tests only.

use super::lane::{Job, Lane, Where};
use super::plan::{By, Checked, Said, Selection};
use super::{Round, Task};
use crate::left_out::LeftOutTests;
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::schedule::bounds::Halt;
use crate::schedule::repeats::Repeats;
use crate::schedule::signals::MOST_RERUNS;
use crate::schedule::{Failure, reason};
use crate::typescript::session::{JobEnd, Plan, State, TestId};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

/// What was seen of tests that may fail by themselves.
#[derive(Default)]
pub struct Odd {
    /// The tests that failed without a mutant after the first run, with what ran then.
    failed: HashMap<TestId, Selection>,
    /// What noticed each mutant.
    pub caught: BTreeMap<u32, (Selection, By)>,
    /// The tests that failed in the last try of a mutant, and also without it or before they
    /// reached it.
    with: BTreeMap<u32, BTreeSet<TestId>>,
}

impl Odd {
    /// Takes in a run of `tests` without a mutant.
    pub fn ran_off(&mut self, tests: &Selection, end: &JobEnd) {
        let (JobEnd::Done(result) | JobEnd::Undecided(result)) = end else {
            return;
        };
        let failed = result.tests.iter().filter(|t| t.state == State::Failed);
        for test in failed {
            let entry = self.failed.entry(test.id.clone());
            entry.or_insert_with(|| Arc::clone(tests));
        }
    }

    pub fn is_caught(&mut self, id: u32, tests: &Selection, by: &By) {
        self.caught.insert(id, (Arc::clone(tests), by.clone()));
    }

    pub fn is_not_confirmed(&mut self, id: u32, by: &By) {
        if let By::Test { id: test, .. } = by {
            self.with.entry(id).or_default().insert(test.clone());
        }
    }
}

impl<'a, P: Listen> Round<'a, P> {
    /// Goes over the mutants that such tests had to do with. Gives the names of these tests, and
    /// false when there was no time for the last check.
    pub(super) async fn settle_odd(
        &self,
        lane: &mut Lane<'a>,
        ids: &BTreeSet<u32>,
        repeats: &mut Repeats<TestId>,
    ) -> Result<(bool, BTreeSet<String>), Failure> {
        let failed = self.odd.lock().unwrap().failed.clone();
        let mut odd = self.fail_now_and_then(lane, &failed).await?;
        let mut suspects: HashSet<TestId> = failed.into_keys().collect();
        // What was noticed twice.
        let mut sure = BTreeSet::new();
        let is_unconfirmed = |id: &u32| {
            let tally = self.tally.lock().unwrap();
            matches!(
                tally.get(*id),
                Some(Outcome::NotMeasured {
                    reason: reason::NOT_CONFIRMED | reason::OTHER_CAUSE
                })
            )
        };
        // How many tests of each mutant were left out because of it. Each time there are more, the
        // others are asked again, so that nothing is said for them.
        let mut without: BTreeMap<u32, usize> = BTreeMap::new();
        let (mut in_time, mut is_told) = (true, false);
        loop {
            // The others that were asked can have caught something too.
            let (has_repeated, more) = self.repeat(lane, repeats).await?;
            in_time &= has_repeated;
            suspects.extend(more);
            let mut again = self
                .not_noticed_twice(lane, &suspects, &mut odd, &mut sure)
                .await?;
            let with = self.odd.lock().unwrap().with.clone();
            let has_more = |id: &u32| with[id].len() > without.get(id).copied().unwrap_or(0);
            let unconfirmed = with.keys().copied().filter(is_unconfirmed);
            again.extend(unconfirmed.filter(has_more));
            if again.is_empty() && is_told {
                break;
            }
            is_told = true;
            without.extend(with.iter().map(|(&id, tests)| (id, tests.len())));
            in_time &= self.ask_others(lane, ids, again, &odd).await?;
        }
        self.name_those_without_answer(ids, &odd);
        Ok((in_time, odd.iter().map(ToString::to_string).collect()))
    }

    /// The caught mutants that a test in doubt had to do with and that are not noticed again, twice
    /// in a row. That test is odd from now on. The others are `sure`.
    async fn not_noticed_twice(
        &self,
        lane: &mut Lane<'a>,
        suspects: &HashSet<TestId>,
        odd: &mut HashSet<TestId>,
        sure: &mut BTreeSet<u32>,
    ) -> Result<BTreeSet<u32>, Failure> {
        let caught = self.odd.lock().unwrap().caught.clone();
        let mut again = BTreeSet::new();
        for (id, (tests, by)) in caught {
            let outcome = self.tally.lock().unwrap().get(id).cloned();
            let is_caught = matches!(outcome, Some(Outcome::Killed { .. } | Outcome::TimedOut));
            if !is_caught || sure.contains(&id) {
                continue;
            }
            let in_doubt: Vec<TestId> = match &by {
                By::Test { id, .. } => suspects.get(id).cloned().into_iter().collect(),
                _ => (tests.iter().filter(|test| odd.contains(*test)).cloned()).collect(),
            };
            if in_doubt.is_empty() {
                continue;
            }
            if self.is_noticed_twice(lane, id, &tests, &by).await? {
                sure.insert(id);
                continue;
            }
            odd.extend(in_doubt);
            again.insert(id);
        }
        Ok(again)
    }

    /// Leaves the tests in doubt out, and tests the mutants of `again` with the others. False when
    /// there was no time.
    async fn ask_others(
        &self,
        lane: &mut Lane<'a>,
        ids: &BTreeSet<u32>,
        again: BTreeSet<u32>,
        odd: &HashSet<TestId>,
    ) -> Result<bool, Failure> {
        let first = self.known.first;
        let with = self.odd.lock().unwrap().with.clone();
        let is_with = |id: u32, test: &TestId| with.get(&id).is_some_and(|all| all.contains(test));
        let mut left_out = LeftOutTests::default();
        let plans: BTreeMap<u32, Plan> = match odd.is_empty() && again.is_empty() {
            true => BTreeMap::new(),
            false => ids.iter().map(|&id| (id, first.plan(id))).collect(),
        };
        for (&id, plan) in &plans {
            for test in plan.reaching.iter().filter(|test| odd.contains(*test)) {
                left_out.add(&test.to_string(), [id], false);
            }
            let more = with.get(&id).filter(|_| again.contains(&id));
            for test in more.into_iter().flatten() {
                left_out.add(&test.to_string(), [id], false);
            }
        }
        self.tally.lock().unwrap().leave_out(&left_out);
        let mut tasks = Vec::new();
        for id in again {
            let Some(plan) = plans.get(&id) else { continue };
            let is_good = |test: &&TestId| !odd.contains(*test) && !is_with(id, test);
            let good = |tests: &[TestId]| tests.iter().filter(is_good).cloned().collect();
            let plan = Plan {
                reaching: good(&plan.reaching),
                whole: good(&plan.whole),
                ..plan.clone()
            };
            if plan.reaching.is_empty() {
                let reason = reason::UNRELIABLE;
                self.set(id, Outcome::NotMeasured { reason });
                continue;
            }
            tasks.push(Task {
                id,
                plan,
                reruns_left: AtomicUsize::new(MOST_RERUNS),
            });
        }
        tasks.sort_by_key(|task| task.plan.from_start);
        Ok(tasks.is_empty() || self.test_all(lane, tasks).await?)
    }

    /// Those of `failed` that do not do the same in two runs without a mutant. The others can have
    /// failed by what a mutant left in the session, or fail whenever these tests run.
    async fn fail_now_and_then(
        &self,
        lane: &mut Lane<'a>,
        failed: &HashMap<TestId, Selection>,
    ) -> Result<HashSet<TestId>, Failure> {
        let selections: BTreeSet<&Selection> = failed.values().collect();
        let mut odd = HashSet::new();
        for tests in selections {
            let mut runs: Vec<Checked> = Vec::new();
            for _ in 0..2 {
                match self.run_off(lane, tests, Where::Untouched).await {
                    Ok(checked) if checked.stopped_by.is_none() => runs.push(checked),
                    Ok(_) | Err(Halt::Memory | Halt::Deadline) => break,
                    Err(Halt::Failed(failure)) => return Err(failure),
                }
            }
            if let [one, other] = &*runs {
                let suspects = failed.iter().filter(|(_, of)| *of == tests);
                let changes = suspects.filter(|(id, _)| one.has_passed(id) != other.has_passed(id));
                odd.extend(changes.map(|(id, _)| id.clone()));
            }
        }
        Ok(odd)
    }

    async fn is_noticed_twice(
        &self,
        lane: &mut Lane<'a>,
        id: u32,
        tests: &Selection,
        by: &By,
    ) -> Result<bool, Failure> {
        let from_start = self.known.first.plan(id).from_start;
        let reruns_left = AtomicUsize::new(MOST_RERUNS);
        let all = async {
            let before = self.run_off(lane, tests, Where::Untouched).await?;
            if !before.confirms(by) {
                return Ok(false);
            }
            for _ in 0..2 {
                let job = Job {
                    mutant: Some(id),
                    tests,
                    each: &[],
                    limit: before.limit(),
                    place: Where::Untouched,
                    from_start,
                    more: false,
                    reruns_left: Some(&reruns_left),
                };
                let ran = lane.run(job).await?;
                let is_same = match (Said::of(&ran.end), by) {
                    (Said::Noticed(By::Test { id: now, .. }), By::Test { id, .. }) => now == *id,
                    (Said::Noticed(now), by) => now == *by,
                    _ => false,
                };
                if ran.stopped_by.is_some() || !is_same {
                    return Ok(false);
                }
            }
            let after = self.run_off(lane, tests, Where::Untouched).await?;
            Ok(after.confirms(by))
        };
        match all.await {
            Ok(is_noticed) => Ok(is_noticed),
            Err(Halt::Failed(failure)) => Err(failure),
            Err(Halt::Memory | Halt::Deadline) => Ok(false),
        }
    }

    /// So that each of these mutants is a possible weak spot and not only a number.
    fn name_those_without_answer(&self, ids: &BTreeSet<u32>, odd: &HashSet<TestId>) {
        let with = self.odd.lock().unwrap().with.clone();
        let known = [
            reason::UNRELIABLE,
            reason::ALSO_UNRELIABLE,
            reason::UNFINISHED,
        ];
        for &id in ids {
            let outcome = self.tally.lock().unwrap().get(id).cloned();
            let Some(Outcome::NotMeasured { reason }) = outcome else {
                continue;
            };
            if !reason::is_of_a_test(reason) || known.contains(&reason) {
                continue;
            }
            let reaching = self.known.first.plan(id).reaching;
            let is_silent = |test: &&TestId| {
                odd.contains(*test) || with.get(&id).is_some_and(|all| all.contains(*test))
            };
            let mut names: BTreeSet<String> = (reaching.iter().filter(is_silent))
                .map(ToString::to_string)
                .collect();
            names.extend(with.get(&id).into_iter().flatten().map(ToString::to_string));
            let all: BTreeSet<String> = reaching.iter().map(ToString::to_string).collect();
            if names.is_empty() {
                names.clone_from(&all);
            }
            let has_others = !all.is_subset(&names);
            (self.tally.lock().unwrap()).no_answer(id, &names, has_others);
        }
    }
}
