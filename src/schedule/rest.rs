//! Uses the time that is left on the test files that do not seem to load the audited file,
//! for the mutants that nothing has reached. Nothing that goes wrong here is an error.

use super::confirm::confirm;
use super::first_run::{Alone, Measured, Seen, plain_job, reaching, run_alone};
use super::lane::{Env, Halt, Lane, Open};
use super::mutants::{Tested, in_own_session, in_shared_session};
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
    /// A file was not tried to its end because of time: it took too long, or no time was
    /// left. Then a mutant it did not reach may still be one it reaches.
    pub files_cut_short: bool,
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
    board: &Board<P>,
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
            rest.files_cut_short |= !rest.unreached.is_empty();
            rest.files_not_tried += group.len();
            continue;
        }
        // Half of the time, so that one file that hangs leaves some for the others.
        match lane.open(&group, env.left() / 2, true).await {
            Ok(Open::Ready { skipped }) => rest.files_not_tried += skipped.len(),
            Err(Halt::Failed(failure)) => return Err(failure),
            opened @ (Ok(Open::Broken { .. } | Open::TimedOut)
            | Err(Halt::Deadline | Halt::Memory)) => {
                // pytest did not say which file it is, so look for it in each half.
                if group.len() == 1 {
                    rest.files_cut_short |=
                        matches!(opened, Ok(Open::TimedOut) | Err(Halt::Deadline));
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
                rest.files_cut_short |= !rest.unreached.is_empty();
                rest.files_not_tried += 1;
                continue;
            }
            let targets = rest.unreached.union(&survived).copied().collect();
            let tried = match try_file(env, lane, seen, &file, &targets).await {
                Ok(Ok(tried)) => Some(tried),
                Ok(Err(Untried { timed_out })) => {
                    rest.files_cut_short |= timed_out;
                    None
                }
                Err(Halt::Deadline) => {
                    rest.files_cut_short = true;
                    rest.out_of_time |= !seen.unreliably_reached.is_disjoint(&rest.unreached);
                    None
                }
                Err(Halt::Memory) => None,
                Err(Halt::Failed(failure)) => return Err(failure),
            };
            let Some(tried) = tried else {
                rest.files_not_tried += 1;
                continue;
            };
            // Those with a session of their own last, as each closes the shared one.
            let (own, shared): (Vec<u32>, Vec<u32>) = tried
                .reached
                .iter()
                .partition(|id| tried.loading.contains(id));
            for id in shared.into_iter().chain(own) {
                let while_loading = tried.loading.contains(&id);
                let tests = if while_loading {
                    tried.tests.iter().map(|m| m.candidate(id)).collect()
                } else {
                    reaching(&tried.tests, id)
                };
                let trial = Trial::new(tests, id, while_loading, seen.lost);
                board.begin(env, lane, &trial);
                let tested = if while_loading {
                    in_own_session(lane, id, trial).await
                } else {
                    in_shared_session(lane, id, trial).await
                };
                let Tested { outcome, noticed } = match tested {
                    Ok(tested) => tested,
                    Err(Halt::Failed(failure)) => return Err(failure),
                    Err(Halt::Deadline) => {
                        rest.out_of_time = true;
                        let reason = reason::TIME_UP;
                        let outcome = Outcome::NotMeasured { reason };
                        let noticed = None;
                        Tested { outcome, noticed }
                    }
                    Err(Halt::Memory) => Tested {
                        outcome: Outcome::NotRun {
                            reason: reason::NO_MEMORY,
                        },
                        noticed: None,
                    },
                };
                rest.unreached.remove(&id);
                let outcome = with_earlier(board.outcome(id).as_ref(), outcome);
                if matches!(outcome, Outcome::Survived { .. }) {
                    survived.insert(id);
                } else {
                    survived.remove(&id);
                }
                board.take(id, Tested { outcome, noticed });
            }
        }
        rest.out_of_time |= !confirm(env, lane, board).await?;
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
/// Why a file gave nothing to use.
struct Untried {
    /// Its tests took too long, rather than failing.
    timed_out: bool,
}

async fn try_file(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    file: &Path,
    targets: &BTreeSet<u32>,
) -> Result<Result<Tried, Untried>, Halt> {
    let path = lane.in_sandbox(file);
    let ids: Vec<String> = lane
        .tests()
        .iter()
        .filter(|id| lane.file_of(id) == path)
        .cloned()
        .collect();
    let mut tried = Tried::default();
    if ids.is_empty() {
        return Ok(Ok(tried));
    }
    let end = lane.run(plain_job(ids.clone()), env.left() / 2).await?;
    let timed_out = matches!(end, Ended::TimedOut(_));
    let (usable, loading) = match &end {
        Ended::Done(result) => {
            seen.note(result, env.ctx.token);
            let all_passed = result.tests.iter().all(|test| test.passed);
            let usable = all_passed && result.tests.len() == ids.len();
            (usable, result.loading.clone())
        }
        _ => (false, Vec::new()),
    };
    let by_tests = end.results().into_iter().flat_map(|test| test.reached);
    let reached: BTreeSet<u32> = by_tests.chain(loading).collect();
    // Whatever happens now, these are not mutants that nothing reaches.
    seen.unreliably_reached.extend(&reached);
    if !usable {
        return Ok(Err(Untried { timed_out }));
    }
    tried.reached = targets.intersection(&reached).copied().collect();
    if tried.reached.is_empty() {
        return Ok(Ok(tried));
    }
    for id in &ids {
        match run_alone(env, lane, seen, id, env.left() / 2).await? {
            Alone::Passed(measured) => {
                tried.loading.extend(&measured.loading);
                tried.tests.push(measured);
            }
            Alone::Failed { .. } => return Ok(Err(Untried { timed_out: false })),
            Alone::TimedOut => return Ok(Err(Untried { timed_out: true })),
        }
    }
    Ok(Ok(tried))
}
