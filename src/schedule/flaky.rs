//! What to make of a change when a test that noticed it also fails without it, which the first run
//! did not show. Such a test proves nothing with one failure, and nothing when it passes. So what
//! it noticed has to come twice in a row between two runs without the change that pass. Else the
//! change is tested again with the other tests only.

use super::first_run::{Measured, reaching};
use super::lane::{Env, Halt, Lane};
use super::mutants::{in_own_session, in_shared_session};
use super::tasks::not_run;
use super::trial::{self, Ended, KnownTest, Trial};
use super::{Board, Failure};
use crate::left_out::LeftOutTests;
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::python::session::Job;
use crate::schedule::signals::MOST_RERUNS;
use std::collections::{BTreeMap, BTreeSet};

/// The tests that an audit used, as far as it still can.
pub struct Used<'a> {
    pub tests: &'a [Measured],
    /// The changes that are reached while the project loads.
    pub loading: &'a BTreeSet<u32>,
    /// As in `Seen`.
    pub lost: bool,
}

/// Goes over what the tests have noticed that turned out to fail by themselves. False when there
/// was no time for all of it.
pub async fn settle_flaky<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &Board<P>,
    used: &Used<'_>,
) -> Result<bool, Failure> {
    let mut flaky: BTreeSet<String> = BTreeSet::new();
    let mut in_time = true;
    loop {
        let found = board.take_flaky();
        if found.is_empty() {
            return Ok(in_time);
        }
        let mut left_out = LeftOutTests::default();
        for of in used.tests.iter().filter(|of| found.contains(&of.test.id)) {
            let reached = of.reached.iter().chain(&of.loading).copied();
            left_out.add(&of.test.id, reached, false);
        }
        board.leave_out(&left_out);
        flaky.extend(found);
        let good: Vec<Measured> = (used.tests.iter())
            .filter(|of| !flaky.contains(&of.test.id))
            .cloned()
            .collect();
        let mut again: BTreeMap<(bool, u32), String> = BTreeMap::new();
        for (id, by) in board.noticed_by(&flaky) {
            let test = used.tests.iter().find(|of| of.test.id == by);
            let Some(test) = test else { continue };
            let while_loading = used.loading.contains(&id);
            let is_hang = board.outcome(id) == Some(Outcome::TimedOut);
            if !is_noticed_twice(lane, id, &test.test, while_loading, is_hang).await? {
                // Those with a session of their own last, as each closes the shared one.
                again.insert((while_loading, id), by);
            }
        }
        for ((while_loading, id), by) in again {
            let tests = match while_loading {
                true => good.iter().map(|of| of.candidate(id)).collect(),
                false => reaching(&good, id),
            };
            if !tests.iter().any(|test| test.reached) {
                board.no_answer(id, &BTreeSet::from([by]));
                continue;
            }
            let mut trial = Trial::new(tests, id, while_loading, used.lost);
            board.begin(env, lane, id, &trial);
            let tested = match while_loading {
                true => in_own_session(lane, id, &mut trial).await,
                false => in_shared_session(lane, id, &mut trial).await,
            };
            board.end();
            board.take(id, tested.or_else(not_run)?);
        }
        in_time &= super::confirm::confirm(env, lane, board).await?;
    }
}

async fn is_noticed_twice(
    lane: &mut Lane<'_>,
    id: u32,
    test: &KnownTest,
    while_loading: bool,
    is_hang: bool,
) -> Result<bool, Failure> {
    let limit = trial::limit(test.millis);
    let job = |active| Job {
        active,
        tests: vec![test.id.clone()],
        each: Vec::new(),
        stop_at_first_failure: true,
    };
    let passes = |end: &Ended| {
        let Ended::Done(result) = end else {
            return false;
        };
        let mut tests = result.tests.iter();
        tests.any(|it| it.id == test.id && it.passed)
    };
    let all = async {
        if !passes(&lane.run_plain(job(0), limit).await?) {
            return Ok(false);
        }
        for _ in 0..2 {
            let end = match while_loading {
                true => {
                    let limit = limit + lane.start_limit();
                    lane.run_in_own(job(id), limit, &mut { MOST_RERUNS })
                        .await?
                }
                false => lane.run(job(id), limit).await?,
            };
            let is_noticed = match &end {
                Ended::Done(result) => {
                    let mut reached = result.tests.iter().flat_map(|test| &test.reached);
                    !passes(&end) && (while_loading || reached.any(|reached| *reached == id))
                }
                Ended::Died(_) => true,
                Ended::TimedOut(Some(_)) => is_hang,
                _ => false,
            };
            if !is_noticed {
                return Ok(false);
            }
        }
        Ok(passes(&lane.run_plain(job(0), limit).await?))
    };
    match all.await {
        Ok(is_noticed) => Ok(is_noticed),
        Err(Halt::Failed(failure)) => Err(failure),
        Err(Halt::Memory | Halt::Deadline) => Ok(false),
    }
}
