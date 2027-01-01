//! Uses the time that is left on the test files that do not seem to load the audited file,
//! for the mutants that nothing has reached. Nothing that goes wrong here is an error.

use super::confirm::confirm;
use super::first_run::{Alone, Measured, Seen, leave_out_broken, plain_job, reaching, run_alone};
use super::flaky::{Used, settle_flaky};
use super::lane::{Env, Halt, Lane, Open, why_broken};
use super::mutants::{Tested, in_own_session, in_shared_session};
use super::trial::{Ended, Repeat, Trial};
use super::{Board, Failure, reason};
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::process::Signal;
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
    /// The same because of a signal or the memory, with the reason for such a mutant.
    pub files_stopped: Option<&'static str>,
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
pub async fn try_rest<P: Listen>(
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
            Ok(Open::Ready { skipped }) => {
                // Nothing says that these would have something to do with the audited file, so
                // those that only work without the switches are no reason to stop.
                let by_chaos = leave_out_broken(env, lane, seen, skipped).await?;
                rest.files_not_tried += by_chaos.len();
            }
            Err(Halt::Failed(failure)) => return Err(failure),
            opened @ (Ok(Open::Broken { .. } | Open::Stopped(_) | Open::TimedOut)
            | Err(Halt::Deadline | Halt::Memory)) => {
                // pytest did not say which file it is, so look for it in each half.
                if group.len() == 1 {
                    match opened {
                        Ok(Open::TimedOut) | Err(Halt::Deadline) => rest.files_cut_short = true,
                        Ok(Open::Stopped(signal)) => {
                            rest.files_stopped = Some(reason::others_stopped(signal));
                        }
                        Err(_) => rest.files_stopped = Some(reason::OTHERS_NO_MEMORY),
                        Ok(Open::Broken { text, places, .. }) => {
                            let why = why_broken(&text, places.first().map(String::as_str));
                            let file = vec![(group[0].clone(), why)];
                            let by_chaos = leave_out_broken(env, lane, seen, file).await?;
                            rest.files_not_tried += by_chaos.len();
                            continue;
                        }
                        Ok(_) => {}
                    }
                    rest.files_not_tried += 1;
                } else {
                    let (one, other) = group.split_at(group.len() / 2);
                    groups.push_front(other.to_vec());
                    groups.push_front(one.to_vec());
                }
                continue;
            }
        }
        for file in lane.skipped_files() {
            seen.skips.add_other_group(file.clone());
        }
        let (mut group_tests, mut group_loading) = (Vec::new(), BTreeSet::new());
        for file in lane.files().to_vec() {
            if rest.unreached.is_empty() || env.left().is_zero() {
                rest.files_cut_short |= !rest.unreached.is_empty();
                rest.files_not_tried += 1;
                continue;
            }
            let targets = rest.unreached.union(&survived).copied().collect();
            let tried = match try_file(env, lane, seen, &file, &targets).await {
                Ok(Ok(tried)) => Some(tried),
                Ok(Err(why)) => {
                    match why {
                        Untried::Fails => {}
                        Untried::TimedOut => rest.files_cut_short = true,
                        Untried::Stopped(signal) => {
                            rest.files_stopped = Some(reason::others_stopped(signal));
                        }
                    }
                    None
                }
                Err(Halt::Deadline) => {
                    rest.files_cut_short = true;
                    rest.out_of_time |= !seen.unreliably_reached.is_disjoint(&rest.unreached);
                    None
                }
                Err(Halt::Memory) => {
                    rest.files_stopped = Some(reason::OTHERS_NO_MEMORY);
                    None
                }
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
                let mut trial = Trial::new(tests, id, while_loading, seen.lost);
                board.begin(env, lane, id, &trial);
                let tested = if while_loading {
                    in_own_session(lane, id, &mut trial).await
                } else {
                    in_shared_session(lane, id, &mut trial).await
                };
                let Tested {
                    outcome,
                    noticed,
                    repeat,
                    silent,
                } = match tested {
                    Ok(tested) => tested,
                    Err(Halt::Failed(failure)) => return Err(failure),
                    Err(Halt::Deadline) => {
                        rest.out_of_time = true;
                        let reason = reason::TIME_UP;
                        let outcome = Outcome::NotMeasured { reason };
                        Tested {
                            outcome,
                            noticed: None,
                            repeat: Repeat::default(),
                            silent: BTreeSet::new(),
                        }
                    }
                    Err(Halt::Memory) => Tested {
                        outcome: Outcome::NotRun {
                            reason: reason::NO_MEMORY,
                        },
                        noticed: None,
                        repeat: Repeat::default(),
                        silent: BTreeSet::new(),
                    },
                };
                rest.unreached.remove(&id);
                let outcome = with_earlier(board.outcome(id).as_ref(), outcome);
                if matches!(outcome, Outcome::Survived { .. }) {
                    survived.insert(id);
                } else {
                    survived.remove(&id);
                }
                let tested = Tested {
                    outcome,
                    noticed,
                    repeat,
                    silent,
                };
                board.take(id, tested);
            }
            group_tests.extend(tried.tests);
            group_loading.extend(tried.loading);
        }
        rest.out_of_time |= !confirm(env, lane, board).await?;
        let used = Used {
            tests: &group_tests,
            loading: &group_loading,
            lost: seen.lost,
        };
        rest.out_of_time |= !settle_flaky(env, lane, board, &used).await?;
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

/// Why a file gave nothing to use.
enum Untried {
    /// Its tests fail with nothing active.
    Fails,
    /// They took too long.
    TimedOut,
    /// As `Ended::Stopped`.
    Stopped(Signal),
}

/// Runs a file in one job. Only when that reaches one of `targets`, its tests run one by
/// one as in the first run, because in one job they hide from each other what they reach.
/// `Untried` when the file cannot be used.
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
    let end = lane
        .run_plain(plain_job(ids.clone()), env.left() / 2)
        .await?;
    let why_not = match &end {
        Ended::TimedOut(_) => Untried::TimedOut,
        Ended::Stopped(signal) => Untried::Stopped(*signal),
        Ended::Done(_) | Ended::Died(_) | Ended::Failed { .. } => Untried::Fails,
    };
    let (usable, loading) = match &end {
        Ended::Done(result) => {
            seen.note(result, env.ctx.token);
            let all_passed = result.tests.iter().all(|test| test.passed);
            let usable = all_passed && result.tests.len() == ids.len();
            (usable, result.loading.clone())
        }
        _ => (false, Vec::new()),
    };
    let results = end.results();
    let by_tests = results.iter().flat_map(|test| test.reached.iter().copied());
    let reached: BTreeSet<u32> = by_tests.chain(loading).collect();
    // Whatever happens now, these are not mutants that nothing reaches.
    seen.unreliably_reached.extend(&reached);
    if !usable {
        for test in results.iter().filter(|test| !test.passed) {
            let reached = reached.iter().copied();
            // One that does not load the audited file does not get to it when it works either.
            let is_unfinished = reached.len() > 0;
            seen.left_out.add(&test.id, reached, is_unfinished);
        }
        return Ok(Err(why_not));
    }
    tried.reached = targets.intersection(&reached).copied().collect();
    if tried.reached.is_empty() {
        for test in results {
            if reached.is_empty() {
                seen.skips.add_other(test.id, test.skip);
            } else {
                seen.skips.add(test.id, test.skip);
            }
        }
        return Ok(Ok(tried));
    }
    for id in &ids {
        match run_alone(env, lane, seen, id, env.left() / 2).await? {
            Alone::Passed(measured) => {
                tried.loading.extend(&measured.loading);
                tried.tests.push(measured);
            }
            Alone::Failed { .. } => {
                seen.left_out.add(id, reached.iter().copied(), false);
                return Ok(Err(Untried::Fails));
            }
            Alone::Stopped(signal) => return Ok(Err(Untried::Stopped(signal))),
            Alone::TimedOut => return Ok(Err(Untried::TimedOut)),
        }
    }
    Ok(Ok(tried))
}
