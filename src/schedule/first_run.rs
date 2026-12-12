//! Runs the tests with nothing active: which of them can be used, and which mutants does
//! each of them reach.

use super::lane::{Env, Halt, Lane, Open};
use super::trial::{self, Ended, KnownTest};
use super::{Failure, reason};
use crate::mutant::Outcome;
use crate::python::instrument::Instrumented;
use crate::python::session::{Job, JobResult, TestResult};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A test that passes alone with nothing active, and what it reaches then.
pub struct Measured {
    pub test: KnownTest,
    pub reached: Vec<u32>,
}

/// What the runs with nothing active have shown.
#[derive(Default)]
pub struct Seen {
    /// Only tests that can be used, in the order of the rings and then that of pytest.
    pub tests: Vec<Measured>,
    pub unreliable: Vec<String>,
    /// Mutants that were reached while the file was loaded.
    pub loading: BTreeSet<u32>,
    /// Mutants that unreliable tests reached. Those tests cannot be used, but it would be
    /// wrong to say that nothing reaches these mutants.
    pub unreliably_reached: BTreeSet<u32>,
    pub loaded: bool,
    pub other_copy: Option<PathBuf>,
    /// A process could not be measured, so there may be more that was reached.
    pub lost: bool,
    /// How long the first session took to start.
    pub start_time: Duration,
    pub files_used: usize,
    /// Files that pytest cannot load, after a fallback.
    pub files_skipped: usize,
    all_rings_ran: bool,
}

impl Seen {
    /// Takes what a result says about the file and not about a test.
    pub fn note(&mut self, result: &JobResult, token: &str) {
        self.lost |= result.lost_process;
        self.loaded |=
            !result.loading.is_empty() || result.tests.iter().any(|test| !test.reached.is_empty());
        for file in &result.loaded {
            match &file.token {
                Some(found) => self.loaded |= found == token,
                None => {
                    self.other_copy.get_or_insert_with(|| file.path.clone());
                }
            }
        }
    }

    /// All mutants that can be tested.
    pub fn reached(&self) -> BTreeSet<u32> {
        let by_tests = self.tests.iter().flat_map(|test| &test.reached);
        by_tests.chain(&self.loading).copied().collect()
    }

    pub fn all_tests(&self) -> Vec<KnownTest> {
        self.tests.iter().map(|m| m.test.clone()).collect()
    }

    pub fn tests_for(&self, mutant: u32) -> Vec<KnownTest> {
        reaching(&self.tests, mutant)
    }

    /// Whether a mutant that no test has reached is really not reached.
    pub fn knows_all(&self) -> bool {
        self.unknown().is_none()
    }

    fn unknown(&self) -> Option<&'static str> {
        if self.lost {
            Some(reason::LOST_PROCESS)
        } else if self.tests.is_empty() && !self.unreliable.is_empty() {
            Some(reason::ALL_UNRELIABLE)
        } else if !self.all_rings_ran {
            Some(reason::RINGS_LEFT_OUT)
        } else {
            None
        }
    }

    /// The outcome of a mutant that no usable test has reached.
    pub fn unreached(&self, mutant: u32) -> Outcome {
        let reason = if self.unreliably_reached.contains(&mutant) {
            Some(reason::UNRELIABLE)
        } else {
            self.unknown()
        };
        reason.map_or(Outcome::NotReached, |reason| Outcome::NotMeasured {
            reason,
        })
    }
}

pub fn reaching(tests: &[Measured], mutant: u32) -> Vec<KnownTest> {
    tests
        .iter()
        .filter(|test| test.reached.contains(&mutant))
        .map(|test| test.test.clone())
        .collect()
}

/// How one test alone ended.
pub enum Alone {
    Passed {
        measured: Measured,
        loading: Vec<u32>,
    },
    /// With what it reached before that, as far as known.
    Failed {
        reached: Vec<u32>,
    },
    TimedOut,
}

/// Runs one test in a child of its own, so that nothing an earlier test has left, such as
/// a filled cache, hides what it reaches.
pub async fn run_alone(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    id: &str,
    limit: Duration,
) -> Result<Alone, Halt> {
    let end = lane.run(plain_job(vec![id.to_string()]), limit).await?;
    let mut result = match end {
        Ended::Done(result) => result,
        Ended::TimedOut(_) => return Ok(Alone::TimedOut),
        Ended::Died(at) => {
            seen.lost |= at.lost_process;
            return Ok(Alone::Failed {
                reached: Vec::new(),
            });
        }
        Ended::Failed => {
            return Ok(Alone::Failed {
                reached: Vec::new(),
            });
        }
    };
    seen.note(&result, env.ctx.token);
    let loading = result.loading;
    Ok(match result.tests.pop() {
        Some(test) if test.passed && test.id == id => Alone::Passed {
            measured: Measured {
                test: KnownTest {
                    id: test.id,
                    millis: test.millis,
                },
                reached: test.reached,
            },
            loading,
        },
        test => Alone::Failed {
            reached: test
                .into_iter()
                .flat_map(|test| test.reached)
                .chain(loading)
                .collect(),
        },
    })
}

/// A job with nothing active.
pub fn plain_job(tests: Vec<String>) -> Job {
    Job {
        active: 0,
        tests,
        stop_at_first_failure: false,
    }
}

/// Runs ring after ring while there are mutants in `wanted` that nothing has reached, for
/// at most half of the time.
pub async fn first_run(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    wanted: &BTreeSet<u32>,
) -> Result<Seen, Failure> {
    let mut seen = Seen::default();
    // If the steps before this one took long, half of what they left.
    let half = env.left().min(env.ctx.settings.time_limit) / 2;
    let end = Instant::now() + half;
    let left = || end.saturating_duration_since(Instant::now());

    let selection = env.ctx.selection;
    for (number, ring) in selection.rings.iter().enumerate() {
        if wanted.is_subset(&seen.reached()) || (number > 0 && left().is_zero()) {
            return Ok(seen);
        }
        let files = [lane.files(), ring].concat();
        let began = Instant::now();
        let open = lane.open(&files, left(), selection.fallback).await;
        let skipped = match or_at_limit(open, Open::TimedOut)? {
            Open::Ready { skipped } => skipped.len(),
            Open::Broken { text } => return Err(Failure::CannotCollect { text }),
            // A later ring that takes too long is one there was no time for.
            Open::TimedOut if number > 0 => return Ok(seen),
            Open::TimedOut => {
                return Err(Failure::CannotCollect {
                    text: format!("it was still loading them after {} seconds", half.as_secs()),
                });
            }
        };
        if number == 0 {
            seen.start_time = began.elapsed();
        }

        let complete = run_ring(env, lane, &mut seen, number == 0, end).await?;
        if !complete {
            return Ok(seen);
        }
        seen.files_used += ring.len() - skipped;
        seen.files_skipped += skipped;
    }
    seen.all_rings_ran = true;
    Ok(seen)
}

/// Runs the tests that are new in this session, until `end`. False when there was no time
/// for all of them.
async fn run_ring(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    first: bool,
    end: Instant,
) -> Result<bool, Failure> {
    let left = || end.saturating_duration_since(Instant::now());
    let known: HashSet<String> = seen
        .tests
        .iter()
        .map(|m| m.test.id.clone())
        .chain(seen.unreliable.iter().cloned())
        .collect();
    let new: Vec<String> = lane
        .tests()
        .iter()
        .filter(|id| !known.contains(*id))
        .cloned()
        .collect();

    let mut failing: Vec<(String, Vec<u32>)> = Vec::new();
    let mut complete = true;
    for id in new {
        let alone = run_alone(env, lane, seen, &id, left()).await;
        match or_at_limit(alone, Alone::TimedOut)? {
            Alone::Passed { measured, loading } => {
                seen.loading.extend(loading);
                seen.tests.push(measured);
            }
            Alone::Failed { reached } => failing.push((id, reached)),
            Alone::TimedOut if first => {
                let mut names: Vec<String> = failing.into_iter().map(|(id, _)| id).collect();
                names.push(id);
                return Err(Failure::TestsFail { names });
            }
            Alone::TimedOut => {
                complete = false;
                break;
            }
        }
    }
    if !failing.is_empty() {
        settle(env, lane, seen, failing, left()).await?;
    }
    Ok(complete)
}

/// Finds out why tests fail alone. When they pass together with all others they depend on
/// those, and are left out. Otherwise the audit cannot go on.
async fn settle(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    failing: Vec<(String, Vec<u32>)>,
    left: Duration,
) -> Result<(), Failure> {
    let have_run: HashSet<&String> = seen
        .tests
        .iter()
        .map(|m| &m.test.id)
        .chain(&seen.unreliable)
        .chain(failing.iter().map(|(id, _)| id))
        .collect();
    let all = lane
        .tests()
        .iter()
        .filter(|id| have_run.contains(id))
        .cloned()
        .collect();
    let usual = trial::limit(seen.tests.iter().map(|m| m.test.millis).sum());
    let together = lane.run(plain_job(all), left.max(usual)).await;
    let together = or_at_limit(together, Ended::TimedOut(None))?;
    if let Ended::Done(result) = &together {
        seen.note(result, env.ctx.token);
        seen.unreliably_reached.extend(&result.loading);
    }
    let results = results_of(together);

    let mut still_failing = Vec::new();
    for (id, reached) in failing {
        match results.iter().find(|test| test.id == id && test.passed) {
            Some(test) => {
                seen.unreliably_reached.extend(reached);
                seen.unreliably_reached.extend(&test.reached);
                seen.unreliable.push(id);
            }
            None => still_failing.push(id),
        }
    }
    if still_failing.is_empty() {
        return Ok(());
    }
    let files = lane.files().to_vec();
    // The unchanged file takes the place of the one this session reads.
    lane.close().await;
    Err(blame(env, &files, still_failing).await)
}

fn results_of(end: Ended) -> Vec<TestResult> {
    match end {
        Ended::Done(result) => result.tests,
        Ended::Died(at) | Ended::TimedOut(Some(at)) => at.finished,
        Ended::TimedOut(None) | Ended::Failed => Vec::new(),
    }
}

/// Runs `failing` on the file as it was, to know whether the tests or Chaos is wrong.
async fn blame(env: &Env<'_>, files: &[PathBuf], failing: Vec<String>) -> Failure {
    let source = unchanged(env.ctx.source);
    let mut lane = Lane::new(env, &source);
    let result = failing_in(env, &mut lane, files, &failing).await;
    lane.close().await;
    match result {
        Err(Halt::Cancelled) => Failure::Cancelled,
        // What is known is that they fail. Nothing points to Chaos.
        Err(Halt::Deadline) => Failure::TestsFail { names: failing },
        Ok(Err(failure)) => failure,
        Ok(Ok(names)) if names.is_empty() => Failure::BrokenByChaos { names: failing },
        Ok(Ok(names)) => Failure::TestsFail { names },
    }
}

/// Those of `tests` that fail in this lane, both alone and together.
async fn failing_in(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    files: &[PathBuf],
    tests: &[String],
) -> Result<Result<Vec<String>, Failure>, Halt> {
    match lane.open(files, env.left(), false).await? {
        Open::Ready { .. } => {}
        Open::Broken { text } => return Ok(Err(Failure::CannotCollect { text })),
        Open::TimedOut => return Err(Halt::Deadline),
    }
    let mut failing = tests.to_vec();
    failing.retain(|id| lane.tests().contains(id));
    let mut alone = Vec::new();
    for id in failing {
        let end = lane
            .run(plain_job(vec![id.clone()]), env.left() / 2)
            .await?;
        if !results_of(end).iter().any(|test| test.passed) {
            alone.push(id);
        }
    }
    if !alone.is_empty() {
        let end = lane.run(plain_job(alone.clone()), env.left() / 2).await?;
        let results = results_of(end);
        alone.retain(|id| !results.iter().any(|test| test.passed && test.id == *id));
    }
    Ok(Ok(alone))
}

/// The audited file without switches, in the form a session takes.
fn unchanged(source: &str) -> Instrumented {
    let ends = source.bytes().filter(|b| matches!(b, b'\n' | b'\r'));
    Instrumented {
        source: source.to_string(),
        line_map: (1..).take(ends.count() + 1).collect(),
        left_out: Vec::new(),
    }
}

/// In the first run the end of all time is no different from the end of its own.
fn or_at_limit<T>(result: Result<T, Halt>, at_limit: T) -> Result<T, Failure> {
    match result {
        Ok(result) => Ok(result),
        Err(Halt::Deadline) => Ok(at_limit),
        Err(Halt::Cancelled) => Err(Failure::Cancelled),
    }
}
