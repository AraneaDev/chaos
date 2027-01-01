//! Asks the tests that depend on others about the changes that are still open. Alone they fail, but
//! beside the other tests of their file they can pass, and then they can judge as well. Nothing that
//! goes wrong here is an error: a change that gets no answer stays a possible weak spot.

use super::first_run::{Seen, plain_job};
use super::lane::{Env, Halt, Lane};
use super::trial::{Ended, limit};
use super::{Board, Failure};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::python::session::{Job, JobResult};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

/// The part of the time that is left which the runs of one file may take: one in this many.
const PART: u32 = 2;

/// Runs the whole files of such tests with each change that they reach and that nothing has noticed.
/// Gives the changes in `unreached` that have an outcome now.
pub async fn ask_beside_others<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    board: &Board<P>,
    unreached: &BTreeSet<u32>,
) -> Result<BTreeSet<u32>, Failure> {
    let mut by_file: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for id in &seen.unreliable {
        by_file
            .entry(lane.file_of(id))
            .or_default()
            .push(id.clone());
    }
    let mut told = BTreeSet::new();
    for (file, needy) in by_file {
        match ask_file(env, lane, seen, board, unreached, &file, &needy).await {
            Ok(now) => told.extend(now),
            Err(Halt::Failed(failure)) => return Err(failure),
            Err(Halt::Deadline | Halt::Memory) => break,
        }
    }
    Ok(told)
}

async fn ask_file<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    board: &Board<P>,
    unreached: &BTreeSet<u32>,
    file: &PathBuf,
    needy: &[String],
) -> Result<BTreeSet<u32>, Halt> {
    let mut told = BTreeSet::new();
    let is_open = |id: &u32| match board.outcome(*id) {
        Some(outcome) => matches!(outcome, Outcome::Survived { .. }),
        None => unreached.contains(id),
    };
    let reached = needy.iter().flat_map(|name| seen.left_out.reached_by(name));
    let open: BTreeSet<u32> = reached.filter(is_open).collect();
    let tests = lane.tests().iter();
    let tests = tests.filter(|id| lane.file_of(id) == *file && !seen.failing.contains(id));
    let tests: Vec<String> = tests.cloned().collect();
    if open.is_empty() || tests.len() < 2 {
        return Ok(told);
    }
    let plain = lane.run_plain(plain_job(tests.clone()), env.left() / PART);
    let Some(without) = all_passed(plain.await?, &tests) else {
        return Ok(told);
    };
    let usual = limit(without.tests.iter().map(|test| test.millis).sum());
    let count = |is_loading: bool| {
        let open = open
            .iter()
            .filter(|id| seen.loading.contains(id) == is_loading);
        u32::try_from(open.count()).unwrap_or(u32::MAX)
    };
    let for_loading = (usual + lane.start_limit()).saturating_mul(count(true));
    if usual
        .saturating_mul(count(false))
        .saturating_add(for_loading)
        > env.left() / PART
    {
        return Ok(told);
    }
    for id in open {
        board.trying(id);
        let job = Job {
            active: id,
            tests: tests.clone(),
            each: Vec::new(),
            stop_at_first_failure: false,
        };
        let while_loading = seen.loading.contains(&id);
        let end = run_with(lane, job.clone(), usual, while_loading).await?;
        let Some(with) = end.filter(|with| while_loading || has_reached(with, id)) else {
            continue;
        };
        if let Some(test) = first_failing(&with, &tests) {
            // It counts when the same test does so again, right after that, and the whole file passes
            // once more without the change. In this order a test that fails every second time, or
            // that fails from some moment on, notices nothing.
            let again = run_with(lane, job, usual, while_loading).await?;
            let fails_again = again.and_then(|again| first_failing(&again, &tests));
            if fails_again.as_ref() != Some(&test) {
                continue;
            }
            let plain = lane.run_plain(plain_job(tests.clone()), usual).await?;
            if all_passed(plain, &tests).is_some() {
                board.set(id, Outcome::Killed { test });
                told.insert(id);
            }
            continue;
        }
        let mut answers = 0;
        for name in needy {
            let has_run = (with.tests.iter())
                .any(|t| t.id == *name && (while_loading || t.reached.contains(&id)));
            if has_run && seen.left_out.is_reached_by(name, id) {
                seen.left_out.has_answered(name, id);
                board.has_answered(name, id);
                answers += 1;
            }
        }
        // Another one that reached it can still notice it.
        if answers == 0 || seen.left_out.is_reached(id) {
            continue;
        }
        let before = match board.outcome(id) {
            Some(Outcome::Survived { tests_run }) => tests_run,
            _ => 0,
        };
        let tests_run = before + answers;
        board.set(id, Outcome::Survived { tests_run });
        told.insert(id);
    }
    Ok(told)
}

/// A run with a change. One that works while loading needs a session of its own. `None` when it did
/// not come to its end, or has other tests.
async fn run_with(
    lane: &mut Lane<'_>,
    job: Job,
    limit: Duration,
    while_loading: bool,
) -> Result<Option<JobResult>, Halt> {
    if !while_loading {
        return Ok(done(lane.run(job, limit).await?));
    }
    let limit = limit + lane.start_limit();
    let end = lane.run_in_own(job, limit, &mut 1).await?;
    let has_same_tests = lane.own_tests() == lane.tests();
    Ok(done(end).filter(|_| has_same_tests))
}

fn done(end: Ended) -> Option<JobResult> {
    match end {
        Ended::Done(result) => Some(result),
        _ => None,
    }
}

/// What a run without a change did, when every one of `tests` passed in it.
fn all_passed(end: Ended, tests: &[String]) -> Option<JobResult> {
    done(end).filter(|result| first_failing(result, tests).is_none())
}

/// The first of `tests` that did not pass.
fn first_failing(result: &JobResult, tests: &[String]) -> Option<String> {
    let has_passed = |id: &&String| result.tests.iter().any(|t| t.id == **id && t.passed);
    tests.iter().find(|id| !has_passed(id)).cloned()
}

fn has_reached(result: &JobResult, id: u32) -> bool {
    let by_tests = result.tests.iter().flat_map(|test| &test.reached);
    by_tests
        .chain(&result.loading)
        .any(|reached| *reached == id)
}
