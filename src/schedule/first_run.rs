//! Runs the tests with nothing active: which of them can be used, and which mutants does
//! each of them reach.

use super::flaky::Used;
use super::lane::{Env, Halt, Lane, Open, why_broken};
use super::signals::sent_by_machines;
use super::trial::{self, Candidate, Ended, KnownTest};
use super::{Failure, reason};
use crate::left_out::LeftOutTests;
use crate::mutant::Outcome;
use crate::process::Signal;
use crate::python::instrument::Instrumented;
use crate::python::session::{Job, JobResult};
use crate::skips::Skips;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A test that passes alone with nothing active, and what it reaches then.
#[derive(Clone)]
pub struct Measured {
    pub test: KnownTest,
    pub reached: Vec<u32>,
    /// Reached while the file was loaded, by the session or by this test.
    pub loading: Vec<u32>,
}

impl Measured {
    pub fn candidate(&self, mutant: u32) -> Candidate {
        Candidate {
            test: self.test.clone(),
            reached: self.reached.contains(&mutant) || self.loading.contains(&mutant),
        }
    }
}

/// What the runs with nothing active have shown.
#[derive(Default)]
pub struct Seen {
    /// Only tests that can be used, in the order of the rings and then that of pytest.
    pub tests: Vec<Measured>,
    pub unreliable: Vec<String>,
    /// Tests that fail on the original file too, also beside the others.
    pub failing: Vec<String>,
    /// Both, and those of `rest`, with what they reach.
    pub left_out: LeftOutTests,
    /// What to say of the first in `failing` when there is no test that can be used.
    pub failure: Option<Failure>,
    /// Every test that ran alone. Those of a file that does not seem to load the audited file only
    /// do so when that file reaches a mutant.
    pub skips: Skips,
    /// Mutants that were reached while the file was loaded.
    pub loading: BTreeSet<u32>,
    /// Mutants that unreliable tests reached. Those tests cannot be used, but it would be
    /// wrong to say that nothing reaches these mutants.
    pub unreliably_reached: BTreeSet<u32>,
    pub loaded: bool,
    pub other_copy: Option<PathBuf>,
    /// A process could not be measured, so there may be more that was reached.
    pub lost: bool,
    /// A test of a later ring that was running when its time was up.
    pub still_running: Option<String>,
    pub files_used: usize,
    /// Files that pytest cannot load.
    pub files_skipped: usize,
    /// Why, with the name of each.
    pub why_broken: Vec<String>,
    /// Tests whose process, or pytest, was stopped by a signal twice, and which one.
    stopped: BTreeMap<String, Signal>,
    all_rings_ran: bool,
}

impl Seen {
    /// A test file that cannot be loaded. Nobody knows what its tests would notice.
    fn cannot_load(&mut self, name: String, why: &str) {
        self.left_out.add(&name, [], true);
        self.why_broken.push(format!("{name} ({why})"));
        self.failing.push(name);
    }

    /// Takes what a result says about the file and not about a test.
    pub fn note(&mut self, result: &JobResult, token: &str) {
        self.lost |= result.lost_process;
        self.loaded |= result.reached_others
            || !result.loading.is_empty()
            || result.tests.iter().any(|test| !test.reached.is_empty());
        for file in &result.loaded {
            match &file.token {
                Some(found) => self.loaded |= found == token,
                None => {
                    self.other_copy.get_or_insert_with(|| file.path.clone());
                }
            }
        }
    }

    /// What `flaky.rs` goes by.
    pub fn used(&self) -> Used<'_> {
        Used {
            tests: &self.tests,
            loading: &self.loading,
            lost: self.lost,
        }
    }

    /// All mutants that can be tested.
    pub fn reached(&self) -> BTreeSet<u32> {
        let by_tests = self.tests.iter().flat_map(|test| &test.reached);
        by_tests.chain(&self.loading).copied().collect()
    }

    pub fn all_tests(&self, mutant: u32) -> Vec<Candidate> {
        self.tests.iter().map(|m| m.candidate(mutant)).collect()
    }

    pub fn tests_for(&self, mutant: u32) -> Vec<Candidate> {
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

pub fn reaching(tests: &[Measured], mutant: u32) -> Vec<Candidate> {
    tests
        .iter()
        .filter(|test| test.reached.contains(&mutant))
        .map(|test| test.candidate(mutant))
        .collect()
}

/// How one test alone ended.
pub enum Alone {
    Passed(Measured),
    /// With what it reached before that, as far as known.
    Failed {
        reached: Vec<u32>,
    },
    /// As `Ended::Stopped`.
    Stopped(Signal),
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
    let end = lane
        .run_plain(plain_job(vec![id.to_string()]), limit)
        .await?;
    if let Some(signal) = end.signal() {
        seen.stopped.insert(id.to_string(), signal);
    }
    let mut result = match end {
        Ended::Done(result) => result,
        Ended::TimedOut(_) => return Ok(Alone::TimedOut),
        Ended::Died(at) => {
            seen.lost |= at.lost_process;
            return Ok(Alone::Failed {
                reached: Vec::new(),
            });
        }
        Ended::Failed { .. } => {
            return Ok(Alone::Failed {
                reached: Vec::new(),
            });
        }
        Ended::Stopped(signal) => {
            seen.stopped.insert(id.to_string(), signal);
            return Ok(Alone::Stopped(signal));
        }
    };
    seen.note(&result, env.ctx.token);
    let loading = result.loading;
    if let Some(test) = result.tests.last() {
        seen.skips.add(test.id.clone(), test.skip.clone());
    }
    Ok(match result.tests.pop() {
        Some(test) if test.passed && test.id == id => Alone::Passed(Measured {
            test: KnownTest {
                id: test.id,
                millis: test.millis,
            },
            reached: test.reached,
            loading,
        }),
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
        each: Vec::new(),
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
        let open = lane.open(&files, left(), true).await;
        let skipped = match or_at_limit(open, Open::TimedOut)? {
            Open::Ready { skipped } => skipped,
            Open::Broken {
                text,
                places,
                signal,
            } => {
                let names = if places.is_empty() {
                    names_of(env, &files)
                } else {
                    places
                };
                let failure = blame_loading(env, lane, &files, names, text, signal).await;
                let Failure::CannotCollect { text } = &failure else {
                    return Err(failure);
                };
                // Another ring can have tests that work.
                for name in names_of(env, ring) {
                    let why = why_broken(text, Some(&name));
                    seen.cannot_load(name, &why);
                }
                seen.failure.get_or_insert(failure);
                seen.files_skipped += ring.len();
                continue;
            }
            Open::Stopped(signal) => return Err(Failure::Stopped { signal, test: None }),
            // A later ring that takes too long is one there was no time for.
            Open::TimedOut if number > 0 => return Ok(seen),
            Open::TimedOut => {
                return Err(Failure::TooSlow {
                    running: None,
                    finished: 0,
                    total: 0,
                });
            }
        };
        let count = skipped.len();
        let names = leave_out_broken(env, lane, &mut seen, skipped).await?;
        if !names.is_empty() {
            return Err(Failure::BrokenByChaos { names });
        }

        for file in lane.skipped_files() {
            seen.skips.add_group(file.clone());
        }
        let complete = run_ring(env, lane, &mut seen, number == 0, end).await?;
        if !complete {
            return Ok(seen);
        }
        seen.files_used += ring.len() - count;
        seen.files_skipped += count;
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
        .chain(seen.failing.iter().cloned())
        .collect();
    let new: Vec<String> = lane
        .tests()
        .iter()
        .filter(|id| !known.contains(*id))
        .cloned()
        .collect();

    let mut failing: Vec<(String, Vec<u32>)> = Vec::new();
    let mut complete = true;
    let total = new.len();
    for (finished, id) in new.into_iter().enumerate() {
        let alone = run_alone(env, lane, seen, &id, left()).await;
        if let Err(Halt::Memory) = alone {
            return Err(Failure::NotEnoughMemory { running: Some(id) });
        }
        match or_at_limit(alone, Alone::TimedOut)? {
            Alone::Passed(measured) => {
                seen.loading.extend(&measured.loading);
                seen.tests.push(measured);
            }
            Alone::Failed { reached } => failing.push((id, reached)),
            Alone::Stopped(_) => failing.push((id, Vec::new())),
            Alone::TimedOut if first => {
                return Err(Failure::TooSlow {
                    running: Some(id),
                    finished,
                    total,
                });
            }
            Alone::TimedOut => {
                seen.still_running = Some(id);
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

/// Finds out why tests fail alone. They are left out when they pass together with all others,
/// because they depend on those, and when they fail on the original file too. Otherwise the audit
/// cannot go on.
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
        .chain(&seen.failing)
        .chain(failing.iter().map(|(id, _)| id))
        .collect();
    let all: Vec<String> = lane
        .tests()
        .iter()
        .filter(|id| have_run.contains(id))
        .cloned()
        .collect();
    let usual = trial::limit(seen.tests.iter().map(|m| m.test.millis).sum());
    let together = lane
        .run_plain(plain_job(all.clone()), left.max(usual))
        .await;
    let together = or_at_limit(together, Ended::TimedOut(None))?;
    let mut stopped_together = None;
    if let Ended::Died(at) = &together
        && let (Some(signal), Some(id)) = (at.signal, all.get(at.finished.len()))
    {
        // The test that was running is the one after those that had ended.
        seen.stopped.insert(id.clone(), signal);
        stopped_together = Some((Some(id.clone()), signal));
    }
    if let Ended::Stopped(signal) = &together {
        stopped_together = Some((None, *signal));
    }
    if let Ended::Done(result) = &together {
        seen.note(result, env.ctx.token);
        seen.unreliably_reached.extend(&result.loading);
    }
    let results = together.results();

    let mut still_failing = Vec::new();
    let mut reached_by_failing = Vec::new();
    for (id, mut reached) in failing {
        let beside_others = results.iter().find(|test| test.id == id);
        reached.extend(beside_others.iter().flat_map(|test| &test.reached));
        // A process that a signal ended says nothing about the order of the tests.
        let needs_others = beside_others.is_some_and(|test| test.passed);
        if needs_others && !seen.stopped.contains_key(&id) {
            seen.unreliably_reached.extend(&reached);
            seen.left_out.add(&id, reached, false);
            seen.unreliable.push(id);
        } else {
            still_failing.push(id);
            reached_by_failing.push(reached);
        }
    }
    if still_failing.is_empty() {
        return Ok(());
    }
    let stopped = still_failing
        .iter()
        .find_map(|id| Some((Some(id.clone()), *seen.stopped.get(id)?)))
        .or(stopped_together);
    let (names, output) = blame(env, lane, &still_failing, &all, stopped).await?;
    // One that passes on the original fails because of Chaos, or only at times.
    let is_known = still_failing.iter().all(|id| names.contains(id));
    let failure = Failure::TestsFail { names, output };
    if !is_known {
        return Err(failure);
    }
    for (id, reached) in still_failing.into_iter().zip(reached_by_failing) {
        seen.unreliably_reached.extend(&reached);
        seen.left_out.add(&id, reached, true);
        seen.failing.push(id);
    }
    seen.failure.get_or_insert(failure);
    Ok(())
}

/// Pytest cannot load `files`. Loads them with the file as it was, to know whether they or
/// Chaos is wrong. With `signal` it was stopped by that, twice.
async fn blame_loading(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    files: &[PathBuf],
    names: Vec<String>,
    text: String,
    signal: Option<Signal>,
) -> Failure {
    lane.close().await;
    let source = unchanged(env.ctx.source);
    let mut lane = Lane::new(env, env.ctx.sandbox, &source);
    let open = lane.open(files, env.left(), false).await;
    lane.close().await;
    let by_machine = signal.filter(|signal| sent_by_machines(*signal));
    match open {
        Ok(Open::Ready { .. }) => match by_machine {
            Some(signal) => Failure::Stopped { signal, test: None },
            None => Failure::BrokenByChaos { names },
        },
        Ok(Open::Stopped(signal)) => Failure::Stopped { signal, test: None },
        Ok(Open::Broken { text, .. }) => Failure::CannotCollect { text },
        Ok(Open::TimedOut) | Err(Halt::Deadline) => Failure::CannotCollect { text },
        Err(Halt::Memory) => Failure::NotEnoughMemory { running: None },
        Err(Halt::Failed(failure)) => failure,
    }
}

/// Leaves test files out that cannot be loaded, also not with the audited file as it was. What is in
/// them nobody knows, so a change that nothing reaches is a possible weak spot. Gives the names of
/// those that can be loaded that way.
pub async fn leave_out_broken(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    skipped: Vec<(PathBuf, String)>,
) -> Result<Vec<String>, Failure> {
    if skipped.is_empty() {
        return Ok(Vec::new());
    }
    let files: Vec<PathBuf> = skipped.iter().map(|(file, _)| file.clone()).collect();
    let loaded = load_unchanged(env, lane, &files).await?;
    for (name, (_, why)) in names_of(env, &files).into_iter().zip(skipped) {
        if loaded.contains(&name) || seen.failing.contains(&name) {
            continue;
        }
        seen.failure.get_or_insert_with(|| Failure::CannotCollect {
            text: format!("{name}: {why}"),
        });
        seen.cannot_load(name, &why);
    }
    Ok(loaded)
}

/// Those of `files` that pytest can load when the audited file is as it was.
async fn load_unchanged(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    files: &[PathBuf],
) -> Result<Vec<String>, Failure> {
    lane.close().await;
    let source = unchanged(env.ctx.source);
    let mut lane = Lane::new(env, env.ctx.sandbox, &source);
    let open = lane.open(files, env.left() / 2, true).await;
    lane.close().await;
    match or_at_limit(open, Open::TimedOut)? {
        Open::Ready { .. } => Ok(names_of(env, lane.files())),
        Open::Broken { .. } | Open::Stopped(_) | Open::TimedOut => Ok(Vec::new()),
    }
}

/// Below the root of the project, as pytest names them.
fn names_of(env: &Env<'_>, files: &[PathBuf]) -> Vec<String> {
    let root = &env.ctx.project.root;
    let name = |file: &PathBuf| {
        file.strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string()
    };
    files.iter().map(name).collect()
}

/// Runs the tests on the file as it was, to know whether they or Chaos is wrong. `failing`
/// fail alone, and also when `all` run together. Returns those that do so there too, with pytest's
/// description of it, or why the audit cannot go on.
async fn blame(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    failing: &[String],
    all: &[String],
    stopped: Option<(Option<String>, Signal)>,
) -> Result<(Vec<String>, String), Failure> {
    // The unchanged file takes the place of the one this session reads.
    lane.close().await;
    let files = lane.files().to_vec();
    let source = unchanged(env.ctx.source);
    let mut lane = Lane::new(env, env.ctx.sandbox, &source);
    let result = failing_in(env, &mut lane, &files, failing, all).await;
    lane.close().await;
    match result {
        // What is known is that they fail. Nothing points to Chaos.
        Err(Halt::Deadline | Halt::Memory) => Err(Failure::TestsFail {
            names: failing.to_vec(),
            output: String::new(),
        }),
        Err(Halt::Failed(failure)) => Err(failure),
        // A process that was stopped from outside, and tests that pass on the original.
        Ok((names, _)) if names.is_empty() => Err(match stopped {
            Some((test, signal)) => Failure::Stopped { signal, test },
            None => Failure::BrokenByChaos {
                names: failing.to_vec(),
            },
        }),
        Ok(found) => Ok(found),
    }
}

/// Those of `failing` that fail in this lane too, both alone and when `all` run together,
/// and pytest's description of their failures alone.
async fn failing_in(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    files: &[PathBuf],
    failing: &[String],
    all: &[String],
) -> Result<(Vec<String>, String), Halt> {
    match lane.open(files, env.left(), false).await? {
        Open::Ready { .. } => {}
        Open::Broken { text, .. } => return Err(Halt::Failed(Failure::CannotCollect { text })),
        Open::Stopped(signal) => {
            return Err(Halt::Failed(Failure::Stopped { signal, test: None }));
        }
        Open::TimedOut => return Err(Halt::Deadline),
    }
    let there = |ids: &[String]| -> Vec<String> {
        let there = lane.tests();
        ids.iter()
            .filter(|id| there.contains(id))
            .cloned()
            .collect()
    };
    let (failing, all) = (there(failing), there(all));
    let mut alone = Vec::new();
    let mut output = String::new();
    for id in failing {
        let end = lane
            .run_plain(plain_job(vec![id.clone()]), env.left() / 2)
            .await?;
        let results = end.results();
        if !results.iter().any(|test| test.passed) {
            for test in &results {
                output.push_str(&test.message);
                output.push('\n');
            }
            alone.push(id);
        }
    }
    if !alone.is_empty() {
        let end = lane.run_plain(plain_job(all), env.left() / 2).await?;
        let results = end.results();
        alone.retain(|id| !results.iter().any(|test| test.passed && test.id == *id));
    }
    Ok((alone, output))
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
        Err(Halt::Memory) => Err(Failure::NotEnoughMemory { running: None }),
        Err(Halt::Failed(failure)) => Err(failure),
    }
}
