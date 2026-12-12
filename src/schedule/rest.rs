//! Uses the time that is left on the test files that do not seem to load the audited file,
//! for the mutants that nothing has reached. Nothing that goes wrong here is an error.

use super::first_run::{Alone, Measured, Seen, plain_job, reaching, run_alone};
use super::lane::{Env, Halt, Lane, Open};
use super::mutants::{in_own_session, in_shared_session};
use super::trial::{Ended, Trial};
use super::{Board, Failure, Progress, reason};
use crate::mutant::Outcome;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// What came of it.
#[derive(Default)]
pub struct Rest {
    /// The mutants that are still not reached.
    pub unreached: BTreeSet<u32>,
    pub files_not_tried: usize,
    /// A mutant was reached, and then there was no time to test it.
    pub out_of_time: bool,
}

/// What one file adds.
#[derive(Default)]
struct Tried {
    tests: Vec<Measured>,
    /// Mutants this file reached and that need a test.
    reached: BTreeSet<u32>,
    loading: BTreeSet<u32>,
}

/// Outcomes go to `board`, except those of the mutants that stay unreached.
pub async fn try_rest<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    board: &mut Board<P>,
    unreached: BTreeSet<u32>,
) -> Result<Rest, Failure> {
    let mut rest = Rest {
        unreached,
        ..Rest::default()
    };
    // Reached here and survived. A later file can still kill these.
    let mut survived: BTreeSet<u32> = BTreeSet::new();
    let files = &env.ctx.selection.rest;
    let mut groups: VecDeque<Vec<PathBuf>> = VecDeque::new();
    if !files.is_empty() {
        groups.push_back(files.clone());
    }
    while let Some(group) = groups.pop_front() {
        if rest.unreached.is_empty() || env.left().is_zero() {
            rest.files_not_tried += group.len();
            continue;
        }
        // Half of the time, so that one file that hangs leaves some for the others.
        match lane.open(&group, env.left() / 2, true).await {
            Ok(Open::Ready { skipped }) => rest.files_not_tried += skipped.len(),
            Err(Halt::Cancelled) => return Err(Failure::Cancelled),
            Ok(Open::Broken { .. } | Open::TimedOut) | Err(Halt::Deadline) => {
                // pytest did not say which file it is, so look for it in each half.
                if group.len() == 1 {
                    rest.files_not_tried += 1;
                } else {
                    let (one, other) = group.split_at(group.len() / 2);
                    groups.push_front(other.to_vec());
                    groups.push_front(one.to_vec());
                }
                continue;
            }
        }
        for file in lane.files().to_vec() {
            if rest.unreached.is_empty() || env.left().is_zero() {
                rest.files_not_tried += 1;
                continue;
            }
            let targets = rest.unreached.union(&survived).copied().collect();
            let tried = match try_file(env, lane, seen, &file, &targets).await {
                Ok(tried) => tried,
                Err(Halt::Deadline) => {
                    rest.out_of_time |= !seen.unreliably_reached.is_disjoint(&rest.unreached);
                    None
                }
                Err(Halt::Cancelled) => return Err(Failure::Cancelled),
            };
            let Some(tried) = tried else {
                rest.files_not_tried += 1;
                continue;
            };
            for id in tried.reached {
                let outcome = if tried.loading.contains(&id) {
                    let all = tried.tests.iter().map(|m| m.test.clone()).collect();
                    let trial = Trial::new(all, None, seen.lost);
                    in_own_session(env, lane, id, trial, seen.start_time).await
                } else {
                    let trial = Trial::new(reaching(&tried.tests, id), Some(id), seen.lost);
                    in_shared_session(lane, id, trial).await
                };
                let outcome = match outcome {
                    Ok(outcome) => outcome,
                    Err(Halt::Cancelled) => return Err(Failure::Cancelled),
                    Err(Halt::Deadline) => {
                        rest.out_of_time = true;
                        Outcome::NotMeasured {
                            reason: reason::TIME_UP,
                        }
                    }
                };
                rest.unreached.remove(&id);
                let outcome = with_earlier(board.outcomes.get(&id), outcome);
                if matches!(outcome, Outcome::Survived { .. }) {
                    survived.insert(id);
                } else {
                    survived.remove(&id);
                }
                board.set(id, outcome);
            }
        }
    }
    Ok(rest)
}

/// The outcome of a mutant that had already survived the tests of another file.
fn with_earlier(earlier: Option<&Outcome>, outcome: Outcome) -> Outcome {
    match (earlier, outcome) {
        (Some(Outcome::Survived { tests_run: before }), Outcome::Survived { tests_run }) => {
            Outcome::Survived {
                tests_run: before + tests_run,
            }
        }
        (_, outcome) => outcome,
    }
}

/// Runs a file in one job. Only when that reaches one of `targets`, its tests run one by
/// one as in the first run, because in one job they hide from each other what they reach.
/// `None` when the file cannot be used: it fails or hangs with nothing active.
async fn try_file(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    file: &Path,
    targets: &BTreeSet<u32>,
) -> Result<Option<Tried>, Halt> {
    let path = env.in_sandbox(file);
    let ids: Vec<String> = lane
        .tests()
        .iter()
        .filter(|id| env.file_of(id) == path)
        .cloned()
        .collect();
    let mut tried = Tried::default();
    if ids.is_empty() {
        return Ok(Some(tried));
    }
    let end = lane.run(plain_job(ids.clone()), env.left() / 2).await?;
    let Ended::Done(result) = end else {
        return Ok(None);
    };
    if result.tests.len() != ids.len() || result.tests.iter().any(|test| !test.passed) {
        return Ok(None);
    }
    seen.note(&result, env.ctx.token);
    let by_tests = result.tests.iter().flat_map(|test| &test.reached);
    let reached = by_tests.chain(&result.loading).copied().collect();
    tried.reached = targets.intersection(&reached).copied().collect();
    if tried.reached.is_empty() {
        return Ok(Some(tried));
    }
    // Whatever happens now, these are not mutants that nothing reaches.
    seen.unreliably_reached.extend(&tried.reached);
    for id in &ids {
        match run_alone(env, lane, seen, id, env.left() / 2).await? {
            Alone::Passed { measured, loading } => {
                tried.tests.push(measured);
                tried.loading.extend(loading);
            }
            Alone::Failed { .. } | Alone::TimedOut => return Ok(None),
        }
    }
    Ok(Some(tried))
}
