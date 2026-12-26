//! Tests the mutants of a PHP file, each in new PHPUnit processes.
//!
//! - Runs without a mutant tell which tests reach which mutant.
//! - A mutant runs with the tests that reached it, up to the first defect: that is what makes
//!   PHPUnit itself not accept the run. One that was reached before the first test runs with all
//!   tests of that run.
//! - What notices a mutant is confirmed. It has to do so alone, and pass alone without the mutant.
//!   When it does not, it depends on other tests, and the next ones can still notice it. When none
//!   of these does, the tests that ran together count, if they pass without the mutant, and else
//!   the whole files of those without an answer.
//! - It has survived only when every test that reached it has given an answer: it ran, passed, and
//!   the mutant was reached again.
//! - At the end the tests that killed run once more without a mutant. What went wrong since is the
//!   work of something outside of the project, and those mutants are tested again.

mod first_run;
mod known;
mod lane;

use crate::config::Settings;
use crate::find::Found;
use crate::limits::{Machine, worker_count};
use crate::mutant::{Mutant, Outcome};
use crate::php::instrument::Instrumented;
use crate::php::runner::Runner;
use crate::project::Project;
use crate::python::select::Selection;
use crate::python::session::Signal;
use crate::sandbox::Sandbox;
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::signals::MOST_RERUNS;
use crate::schedule::together::{
    FIRST_RUN_TOOK_LONG, TESTS_CLASH, copies, fitting_copies, join_all, stopped_beside,
    try_join_all,
};
use crate::schedule::{Failure, Progress, Results, Tally, reason, stopped_later_note};
use first_run::{Seen, first_run, try_rest};
use known::{Defect, Known, Said, Tests};
use lane::{Lane, Ran};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

/// Everything that is known before the first test runs.
pub struct Context<'a> {
    pub project: &'a Project,
    pub sandbox: &'a Sandbox,
    /// The audited file as it is in the project.
    pub source: &'a str,
    /// What was found in `source`. Every mutant in it gets a switch.
    pub found: &'a Found,
    /// What `instrument` made of these.
    pub instrumented: &'a Instrumented,
    /// The token that was given to `instrument`.
    pub token: &'a str,
    /// The mutants to test. Nothing is said about the others.
    pub mutants: &'a [Mutant],
    pub selection: &'a Selection,
    pub settings: &'a Settings,
    /// When the whole audit must be over.
    pub deadline: Instant,
    /// Asked for often. `Machine::now`, except in tests.
    pub machine: &'a (dyn Fn() -> Machine + Sync),
    pub runner: &'a Runner,
}

/// What every lane needs.
struct Work<'a> {
    ctx: &'a Context<'a>,
    bounds: Bounds<'a>,
    /// The signals that have stopped a run which then ran again, and how often each did. Not those
    /// that a mutant has sent to its own process.
    stops: Mutex<Vec<(Signal, usize)>>,
}

impl Work<'_> {
    fn note_stop(&self, signal: Signal) {
        let mut all = self.stops.lock().unwrap();
        match all.iter_mut().find(|(other, _)| *other == signal) {
            Some((_, count)) => *count += 1,
            None => all.push((signal, 1)),
        }
    }
}

/// Tests every mutant, with the runner of the context. What a person should know about the tests is
/// added to `notes`. No process and no copy of the project that it has made is left when this
/// returns, also when its future is dropped. That can then take a moment.
pub async fn test_mutants(
    ctx: &Context<'_>,
    stop: CancellationToken,
    progress: impl Fn(Progress),
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    // In this order, because what is made last is dropped first.
    let work = Work {
        ctx,
        bounds: Bounds::new(ctx.deadline, ctx.machine, stop),
        stops: Mutex::default(),
    };
    let more: OnceLock<Vec<Sandbox>> = OnceLock::new();
    let tally = Mutex::new(Tally::new(ctx.mutants.len(), progress));
    notes.extend(unusable_note(&ctx.selection.unusable, &ctx.project.root));
    let results = {
        let testing = audit(&work, &more, &tally, notes);
        tokio::select! {
            biased;
            results = testing => results,
            () = work.bounds.watch.run() => unreachable!("it watches until it is dropped"),
        }
    };
    // Deleting many files takes a while.
    let _ = tokio::task::spawn_blocking(move || drop(more)).await;
    if work.bounds.stop.is_cancelled() && !matches!(results, Err(Failure::StillRunning { .. })) {
        return Err(Failure::Cancelled);
    }
    results
}

/// How many test files the note names.
const NAMED: usize = 3;

/// Tells which test files PHPUnit runs in the project and not here.
fn unusable_note(files: &[PathBuf], root: &Path) -> Option<String> {
    let names = files.iter().take(NAMED);
    let names = names.map(|file| {
        file.strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string()
    });
    let names = names.collect::<Vec<_>>().join(", ");
    let word = match files.len() {
        0 => return None,
        1 => "file",
        _ => "files",
    };
    let more = match files.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    Some(format!(
        "PHPUnit also takes {} test {word} that Chaos cannot use, such as one outside of the project \
         or one that `exclude` names: {names}{more}. A change that only such a test notices counts \
         as missed.",
        files.len()
    ))
}

async fn audit<'a, P: Fn(Progress)>(
    work: &'a Work<'a>,
    more: &'a OnceLock<Vec<Sandbox>>,
    tally: &'a Mutex<Tally<P>>,
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    let ctx = work.ctx;
    let selection = ctx.selection;
    let set = |id, outcome| tally.lock().unwrap().set(id, outcome);
    let mut written: BTreeSet<u32> = ctx.mutants.iter().map(|m| m.id).collect();
    for left_out in &ctx.instrumented.left_out {
        if written.remove(&left_out.id) {
            let reason = left_out.reason;
            set(left_out.id, Outcome::NotMeasured { reason });
        }
    }
    let finish = |results: Results| {
        let outcomes = tally.lock().unwrap().take();
        let not_run = |outcome: &Outcome| matches!(outcome, Outcome::NotRun { .. });
        Results {
            partial: results.partial || outcomes.values().any(not_run),
            outcomes,
            ..results
        }
    };
    if written.is_empty() || work.bounds.left().is_zero() {
        for &id in &written {
            let reason = reason::TIME_UP;
            set(id, Outcome::NotRun { reason });
        }
        return Ok(finish(Results {
            files_left_out: selection.total(),
            other_files_not_tried: selection.rest.len(),
            workers: 1,
            ..Results::default()
        }));
    }

    let mut lanes = vec![Lane::new(work, 0, ctx.sandbox)?];
    let before = work.bounds.watch.machine();
    let began = Instant::now();
    let mut seen = first_run(work, &mut lanes[0], &written, notes).await?;
    let took = began.elapsed();
    let known = Known::new(&seen.runs, &seen.unusable());
    let tests_used = known.count();
    let round = Round::new(work, known, tally);
    let reached = round.known.reached();
    let tasks: Vec<Task> = written
        .intersection(&reached)
        .map(|&id| Task::new(id))
        .collect();
    let one_worker_reason =
        more_lanes(&round, &mut lanes, &seen, &tasks, (&before, took), more).await?;
    let workers = lanes.len();
    let mut checked = round.test_all(&mut lanes, tasks).await?;
    lanes.truncate(1);
    seen.unreliable
        .append(&mut round.unreliable.lock().unwrap());

    let unreached: BTreeSet<u32> = written.difference(&reached).copied().collect();
    let runs = seen.runs.len();
    try_rest(work, &mut lanes[0], &mut seen, unreached.clone()).await?;
    let mut reached = BTreeSet::new();
    if seen.runs.len() > runs {
        let known = Known::new(&seen.runs[runs..], &seen.unusable());
        let round = Round::new(work, known, tally);
        reached = round.known.reached();
        // Those that nothing has noticed so far too, after the ones without any result.
        let first = unreached.intersection(&reached).copied();
        let before: BTreeMap<u32, Outcome> = {
            let tally = tally.lock().unwrap();
            let of = |&id: &u32| Some((id, tally.get(id)?.clone()));
            let is_open = |outcome: &Outcome| {
                matches!(
                    outcome,
                    Outcome::Survived { .. } | Outcome::NotMeasured { .. }
                )
            };
            let known = written.intersection(&reached).filter_map(of);
            known.filter(|(_, outcome)| is_open(outcome)).collect()
        };
        let tasks = first.chain(before.keys().copied()).map(Task::new);
        checked &= round.test_all(&mut lanes, tasks.collect()).await?;
        for (id, before) in before {
            let now = tally.lock().unwrap().get(id).cloned();
            set(id, now.map_or(before.clone(), |now| both(before, now)));
        }
        seen.unreliable
            .append(&mut round.unreliable.lock().unwrap());
    }
    for &id in unreached.difference(&reached) {
        set(id, seen.unreached(id));
    }
    for &id in &seen.no_answer {
        let survived = matches!(
            tally.lock().unwrap().get(id),
            Some(Outcome::Survived { .. })
        );
        if survived {
            let reason = reason::ALSO_UNRELIABLE;
            set(id, Outcome::NotMeasured { reason });
        }
    }
    notes.extend(stopped_later_note(&work.stops.lock().unwrap()));
    let cut_short = seen.is_cut_short() && unreached.difference(&reached).next().is_some();
    Ok(finish(Results {
        tests_used,
        files_used: seen.files_used,
        files_left_out: selection.total().saturating_sub(seen.files_used),
        other_files_not_tried: seen.files_not_tried,
        no_test_loads_file: !seen.loaded && seen.knows_all(),
        still_running: seen.still_running,
        unreliable_tests: seen.unreliable.into_iter().collect(),
        partial: !checked || cut_short,
        workers,
        one_worker_reason,
        ..Results::default()
    }))
}

/// The outcome of a mutant that was tested with some tests, which did not notice it, and then with
/// others.
fn both(before: Outcome, now: Outcome) -> Outcome {
    match (before, now) {
        (Outcome::Survived { tests_run: some }, Outcome::Survived { tests_run: others }) => {
            Outcome::Survived {
                tests_run: some + others,
            }
        }
        // The first tests still say nothing.
        (before, Outcome::Survived { .. }) => before,
        (_, now) => now,
    }
}

/// A mutant that has to be tested.
struct Task {
    id: u32,
    /// How often its runs can still be done again after a signal, in all lanes together.
    reruns_left: AtomicUsize,
}

impl Task {
    fn new(id: u32) -> Task {
        Task {
            id,
            reruns_left: AtomicUsize::new(MOST_RERUNS),
        }
    }
}

/// Adds lanes next to the first one, as many as are worth it and fit. One that cannot be made is
/// no error. With a reason when the tests do not allow more than one.
async fn more_lanes<'a, P: Fn(Progress)>(
    round: &Round<'a, P>,
    lanes: &mut Vec<Lane<'a>>,
    seen: &Seen,
    tasks: &[Task],
    (before, first_run): (&Machine, Duration),
    more: &'a OnceLock<Vec<Sandbox>>,
) -> Result<Option<&'static str>, Failure> {
    let work = round.work;
    let (ctx, settings) = (work.ctx, work.ctx.settings);
    let count = worker_count(before, work.bounds.watch.peak(), settings).min(tasks.len());
    if count < 2 {
        return Ok(None);
    }
    if settings.workers.is_none() {
        let cost = |task: &Task| -> u64 {
            let tests = round.known.for_mutant(task.id);
            tests.iter().filter_map(|t| lanes[0].millis(t)).sum()
        };
        let alone = Duration::from_millis(tasks.iter().map(cost).sum());
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        // The copies are made one after the other, the rest is done side by side.
        let making = ctx.sandbox.made().took * (count - 1) + first_run;
        if making + alone / count >= alone {
            return Ok(None);
        }
    }
    if first_run > settings.time_limit / 10 {
        return Ok(Some(FIRST_RUN_TOOK_LONG));
    }
    let extra = fitting_copies(ctx.sandbox).min(count - 1);
    let made = copies(
        &work.bounds,
        ctx.project,
        &settings.exclude,
        ctx.sandbox,
        extra,
    )
    .await?;
    for (number, sandbox) in more.get_or_init(|| made).iter().enumerate() {
        let mut lane = Lane::new(work, number + 1, sandbox)?;
        for run in &seen.runs {
            lane.know(&run.end);
        }
        lanes.push(lane);
    }
    if lanes.len() < 2 {
        return Ok(None);
    }
    let why_not = side_by_side(&round.known, lanes).await?;
    if why_not.is_some() {
        lanes.truncate(1);
    }
    Ok(why_not)
}

const NO_MEMORY_BESIDE: &str =
    "there was not enough memory to run the tests side by side without a change";
const NO_TIME_BESIDE: &str = "there was no time to see whether the tests can run side by side";

/// Why the tests cannot run in all lanes at the same time, `None` when they can. Those that use the
/// same port or the same file outside of the project cannot, and would kill mutants.
async fn side_by_side(
    known: &Known,
    lanes: &mut [Lane<'_>],
) -> Result<Option<&'static str>, Failure> {
    let passes = async |lane: &mut Lane<'_>| {
        for tests in known.all() {
            for tests in known.split(tests, &|tests| lane.fits(tests)) {
                let ran = match lane.run_known(&tests, None).await {
                    Ok(ran) => ran,
                    Err(Halt::Failed(failure)) => return Err(failure),
                    Err(Halt::Deadline) => return Ok(Some(NO_TIME_BESIDE)),
                    Err(Halt::Memory) => return Ok(Some(NO_MEMORY_BESIDE)),
                };
                if let Some(signal) = ran.stopped_by {
                    return Ok(Some(stopped_beside(signal)));
                }
                if !ran.end.is_clean() {
                    return Ok(Some(TESTS_CLASH));
                }
            }
        }
        Ok(None)
    };
    let all = lanes.iter_mut().map(|lane| Box::pin(passes(lane)));
    let all = join_all(all.collect()).await;
    let all: Vec<Option<&'static str>> = all.into_iter().collect::<Result<_, Failure>>()?;
    Ok(all.into_iter().flatten().next())
}

/// How tests do without a mutant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Without {
    Pass,
    Fail,
    /// Nobody knows, because of this signal.
    Stopped(Signal),
}

/// What came of a mutant.
enum Tested {
    Outcome(Outcome),
    Killed {
        outcome: Outcome,
        /// What noticed it.
        by: Tests,
    },
    /// Something else can be the reason of what happened. It is tested again when nothing else
    /// runs, and when that is so already this is why it is not measured.
    Unsure(&'static str),
}

/// The state of testing the mutants, for all lanes.
struct Round<'a, P> {
    work: &'a Work<'a>,
    known: Known,
    tally: &'a Mutex<Tally<P>>,
    /// How tests do without a mutant, which runs once for all lanes.
    checks: Mutex<HashMap<Tests, Arc<OnceCell<Without>>>>,
    /// The tests that have noticed a mutant.
    kills: Mutex<Vec<(Tests, Task)>>,
    /// Tests that fail alone, with a mutant and without it.
    unreliable: Mutex<BTreeSet<String>>,
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    fn new(work: &'a Work<'a>, known: Known, tally: &'a Mutex<Tally<P>>) -> Round<'a, P> {
        Round {
            work,
            known,
            tally,
            checks: Mutex::default(),
            kills: Mutex::default(),
            unreliable: Mutex::default(),
        }
    }

    fn set(&self, id: u32, outcome: Outcome) {
        self.tally.lock().unwrap().set(id, outcome);
    }

    /// Tests all mutants, in all lanes. False when there was no time for the last check.
    async fn test_all(&self, lanes: &mut [Lane<'a>], tasks: Vec<Task>) -> Result<bool, Failure> {
        let queue = Mutex::new(VecDeque::from(tasks));
        let again = Mutex::new(Vec::new());
        let count = lanes.len();
        let test = async |lane: &mut Lane<'a>| -> Result<(), Failure> {
            loop {
                // Every time there were too many for the memory one worker less goes on.
                let number = lane.number();
                if number > 0 && number + self.work.bounds.watch.too_many() >= count {
                    return Ok(());
                }
                let Some(task) = queue.lock().unwrap().pop_front() else {
                    return Ok(());
                };
                match self.test(lane, &task, false).await {
                    Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
                    Ok(Tested::Killed { outcome, by }) => {
                        self.set(task.id, outcome);
                        self.keep_time_for(lane, &by);
                        self.kills.lock().unwrap().push((by, task));
                    }
                    Ok(Tested::Unsure(_)) | Err(Halt::Memory) => again.lock().unwrap().push(task),
                    Err(Halt::Deadline) => {
                        let reason = reason::TIME_UP;
                        self.set(task.id, Outcome::NotRun { reason });
                    }
                    Err(Halt::Failed(failure)) => return Err(failure),
                }
            }
        };
        let all = lanes.iter_mut().map(|lane| Box::pin(test(lane))).collect();
        try_join_all(all).await?;
        let checked = self.check_again(&mut lanes[0], &again).await?;
        let mut again = again.into_inner().unwrap();
        again.sort_by_key(|task| task.id);
        for task in again {
            let outcome = match self.test(&mut lanes[0], &task, true).await {
                Ok(Tested::Outcome(outcome) | Tested::Killed { outcome, .. }) => outcome,
                Ok(Tested::Unsure(reason)) => Outcome::NotMeasured { reason },
                Err(Halt::Memory) => Outcome::NotRun {
                    reason: reason::NO_MEMORY,
                },
                Err(Halt::Deadline) => Outcome::NotRun {
                    reason: reason::TIME_UP,
                },
                Err(Halt::Failed(failure)) => return Err(failure),
            };
            self.set(task.id, outcome);
        }
        Ok(checked)
    }

    /// Tests a mutant. With `alone` nothing else runs, and nothing that ran before is trusted.
    async fn test(&self, lane: &mut Lane<'a>, task: &Task, alone: bool) -> Result<Tested, Halt> {
        let mut all = Vec::new();
        for tests in self.known.for_mutant(task.id) {
            all.extend(self.known.split(tests, &|tests| lane.fits(tests)));
        }
        let mut sum = Sum::default();
        for tests in all {
            if let Some(tested) = self.test_with(lane, task, tests, alone, &mut sum).await? {
                return Ok(tested);
            }
        }
        let unreliable = sum.no_answer.then_some(match sum.reached {
            true => reason::ALSO_UNRELIABLE,
            false => reason::UNRELIABLE,
        });
        Ok(match sum.why_not.or(unreliable) {
            None if sum.reached => Tested::Outcome(Outcome::Survived {
                tests_run: sum.tests_run,
            }),
            None => Tested::Unsure(reason::NOT_REACHED_AGAIN),
            Some(reason) => Tested::Outcome(Outcome::NotMeasured { reason }),
        })
    }

    /// Tests a mutant with these tests in one process. `None` when they do not notice it, and then
    /// `sum` has what they say.
    async fn test_with(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        all: Tests,
        alone: bool,
        sum: &mut Sum,
    ) -> Result<Option<Tested>, Halt> {
        let mut left = Some(all.clone());
        // Something has failed that says nothing by itself.
        let mut in_doubt = false;
        let mut clean = None;
        // Tests that fail alone without the mutant too.
        let mut dependent: Vec<String> = Vec::new();
        while let Some(tests) = left.take() {
            let run = match self.run(lane, task, &tests).await? {
                Ok(run) => run,
                Err(unsure) => return Ok(Some(unsure)),
            };
            let defect = match run.said {
                Said::Defect(defect) => defect,
                Said::Clean(count) => {
                    clean = Some((tests, count, run.ran));
                    break;
                }
                Said::Open(reason) => {
                    sum.why_not.get_or_insert(reason);
                    break;
                }
                Said::Nothing => return Ok(Some(Tested::Unsure(reason::NO_JOB))),
            };
            let suspects = self.known.suspects(&tests, &defect);
            let mut found = Some((defect.clone(), run.reached));
            // Work of the other lanes can have kept it from its end.
            if suspects != tests || (defect.is_hang && lane.others_ran) {
                let alone = match self.run(lane, task, &suspects).await? {
                    Ok(run) => run,
                    Err(unsure) => return Ok(Some(unsure)),
                };
                found = match alone.said {
                    Said::Defect(defect) => Some((defect, alone.reached)),
                    Said::Clean(_) => None,
                    Said::Open(reason) => {
                        sum.why_not.get_or_insert(reason);
                        None
                    }
                    Said::Nothing => return Ok(Some(Tested::Unsure(reason::NO_JOB))),
                };
            }
            if let Some((found, reached)) = found {
                match self.without(lane, &suspects, alone).await? {
                    Without::Pass if !reached => {
                        return Ok(Some(Tested::Unsure(reason::OTHER_CAUSE)));
                    }
                    Without::Pass => {
                        return Ok(Some(killed(&defect, found.is_hang, suspects)));
                    }
                    Without::Fail => {
                        let names = suspects.methods.iter().flatten().cloned();
                        dependent.extend(names);
                    }
                    Without::Stopped(signal) => {
                        return Ok(Some(Tested::Unsure(reason::stopped(signal))));
                    }
                }
            }
            in_doubt = true;
            left = self.known.without(&tests, &suspects);
        }
        let mut answered = None;
        let mut count = 0;
        if let Some((tests, tests_run, ran)) = clean {
            sum.add(tests_run, &ran, task.id);
            answered = Some(tests);
            count = tests_run;
        }
        if !in_doubt {
            return Ok(None);
        }
        // Together they can still notice it, such as when one leaves something for the next.
        match self.with_and_without(lane, task, &all, alone).await? {
            Together::Tested(tested) => return Ok(Some(tested)),
            Together::Clean(ran) => {
                // They failed with it before, and nothing explains that.
                sum.why_not.get_or_insert(reason::FAILED_ONCE);
                sum.add(0, &ran, task.id);
                return Ok(None);
            }
            Together::Open(reason) => {
                sum.why_not.get_or_insert(reason);
                return Ok(None);
            }
            Together::Fails => {}
        }
        // They can need a test of their file that does not reach the mutant.
        let (files, is_all) = self.known.files_without_answer(&all, answered.as_ref());
        let whole = Tests::all_in(&files);
        let mut has_answer = false;
        if !files.is_empty() && whole != all {
            match self.with_and_without(lane, task, &whole, alone).await? {
                Together::Tested(tested) => return Ok(Some(tested)),
                Together::Clean(ran) => {
                    has_answer = is_all;
                    if !ran.end.reached().contains(&task.id) {
                        sum.why_not.get_or_insert(reason::NOT_REACHED_AGAIN);
                    }
                    sum.add(
                        self.known.count_in(&all).saturating_sub(count),
                        &ran,
                        task.id,
                    );
                }
                Together::Open(reason) => {
                    sum.why_not.get_or_insert(reason);
                }
                // One of these can still notice it.
                Together::Fails if files.len() > 1 => {
                    for file in &files {
                        let file = Tests::all_in(std::slice::from_ref(file));
                        if let Together::Tested(tested) =
                            self.with_and_without(lane, task, &file, alone).await?
                        {
                            return Ok(Some(tested));
                        }
                    }
                }
                Together::Fails => {}
            }
        }
        if !has_answer {
            sum.no_answer = true;
            self.unreliable.lock().unwrap().extend(dependent);
        }
        Ok(None)
    }

    /// Tests that say something about the mutant only when they pass without it.
    async fn with_and_without(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
        alone: bool,
    ) -> Result<Together, Halt> {
        match self.without(lane, tests, alone).await? {
            Without::Pass => {}
            Without::Fail => return Ok(Together::Fails),
            Without::Stopped(signal) => {
                return Ok(Together::Tested(Tested::Unsure(reason::stopped(signal))));
            }
        }
        // One that hangs beside others runs again.
        for is_last in [false, true] {
            let run = match self.run(lane, task, tests).await? {
                Ok(run) => run,
                Err(unsure) => return Ok(Together::Tested(unsure)),
            };
            return Ok(match run.said {
                Said::Defect(defect) if defect.is_hang && lane.others_ran && !is_last => continue,
                Said::Defect(_) if !run.reached => {
                    Together::Tested(Tested::Unsure(reason::OTHER_CAUSE))
                }
                Said::Defect(defect) => {
                    Together::Tested(killed(&defect, defect.is_hang, tests.clone()))
                }
                Said::Clean(_) => Together::Clean(Box::new(run.ran)),
                Said::Open(reason) => Together::Open(reason),
                Said::Nothing => Together::Tested(Tested::Unsure(reason::NO_JOB)),
            });
        }
        unreachable!("the last time does not go on")
    }

    /// One run with the mutant. The inner error is when that says nothing about it.
    async fn run(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
    ) -> Result<Result<Run, Tested>, Halt> {
        let ran = (lane.run_known(tests, Some((task.id, &task.reruns_left)))).await?;
        if let Some(signal) = ran.stopped_by {
            return Ok(Err(Tested::Unsure(reason::stopped(signal))));
        }
        let (ctx, end) = (self.work.ctx, &ran.end);
        let original = &ctx.project.file;
        if end.outside.iter().flatten().any(|path| path == original) {
            let path = original.clone();
            return Err(Halt::Failed(Failure::OtherCopyLoaded { path }));
        }
        let said = self.known.said(tests, end);
        if matches!(said, Said::Clean(_)) && !end.tokens.iter().any(|t| t == ctx.token) {
            return Ok(Err(Tested::Unsure(reason::NOT_REACHED_AGAIN)));
        }
        let reached = end.reached().contains(&task.id);
        Ok(Ok(Run { ran, said, reached }))
    }

    /// How these tests do without a mutant. With `fresh` that is found out now.
    async fn without(
        &self,
        lane: &mut Lane<'a>,
        tests: &Tests,
        fresh: bool,
    ) -> Result<Without, Halt> {
        if fresh {
            return self.run_without(lane, tests).await;
        }
        let cell = {
            let mut checks = self.checks.lock().unwrap();
            Arc::clone(checks.entry(tests.clone()).or_default())
        };
        // One that was stopped from outside says nothing about the next mutant, so it is an error
        // here, and those are not kept.
        let check = async || match self.run_without(lane, tests).await {
            Ok(stopped @ Without::Stopped(_)) => Err(Ok(stopped)),
            Ok(known) => Ok(known),
            Err(halt) => Err(Err(halt)),
        };
        cell.get_or_try_init(check)
            .await
            .copied()
            .or_else(|not_kept| not_kept)
    }

    async fn run_without(&self, lane: &mut Lane<'a>, tests: &Tests) -> Result<Without, Halt> {
        let ran = lane.run_known(tests, None).await?;
        Ok(match ran.stopped_by {
            Some(signal) => Without::Stopped(signal),
            None if ran.end.is_clean() => Without::Pass,
            None => Without::Fail,
        })
    }

    /// Keeps the time free that `check_again` needs, now that these have noticed a mutant too.
    fn keep_time_for(&self, lane: &Lane<'a>, by: &Tests) {
        let kills = self.kills.lock().unwrap();
        let all = kills.iter().map(|(tests, _)| tests).chain([by]);
        let millis = |tests: &Tests| lane.millis(tests).unwrap_or(0);
        let millis: u64 = joined(all).iter().map(millis).sum();
        self.work
            .bounds
            .keep_free(Duration::from_millis(2 * millis + 50));
    }

    /// Runs the tests that have killed mutants once more without one, together, and each by itself
    /// when that does not pass. The mutants of those that fail now are added to `again`. False when
    /// there was no time, and then those have no outcome.
    async fn check_again(
        &self,
        lane: &mut Lane<'a>,
        again: &Mutex<Vec<Task>>,
    ) -> Result<bool, Failure> {
        let kills = std::mem::take(&mut *self.kills.lock().unwrap());
        self.work.bounds.keep_free(Duration::ZERO);
        let mut all_pass = true;
        for tests in joined(kills.iter().map(|(tests, _)| tests)) {
            for tests in self.known.split(tests, &|tests| lane.fits(tests)) {
                all_pass &= match self.run_without(lane, &tests).await {
                    Ok(without) => without == Without::Pass,
                    Err(Halt::Failed(failure)) => return Err(failure),
                    Err(Halt::Memory | Halt::Deadline) => false,
                };
            }
        }
        if all_pass {
            return Ok(true);
        }
        let mut in_time = true;
        let mut results: HashMap<Tests, bool> = HashMap::new();
        for (by, task) in kills {
            let passes = match results.get(&by) {
                Some(passes) => *passes,
                None => match self.run_without(lane, &by).await {
                    Ok(without) => without == Without::Pass,
                    Err(Halt::Memory) => false,
                    Err(Halt::Failed(failure)) => return Err(failure),
                    Err(Halt::Deadline) => {
                        in_time = false;
                        let reason = reason::NO_TIME_TO_CONFIRM;
                        self.set(task.id, Outcome::NotMeasured { reason });
                        continue;
                    }
                },
            };
            results.insert(by, passes);
            if !passes {
                again.lock().unwrap().push(task);
            }
        }
        Ok(in_time)
    }
}

/// `by` has noticed a mutant.
fn killed(defect: &Defect, is_hang: bool, by: Tests) -> Tested {
    let outcome = if is_hang {
        Outcome::TimedOut
    } else {
        Outcome::Killed {
            test: defect.name(),
        }
    };
    Tested::Killed { outcome, by }
}

/// What tests say together about a mutant.
enum Together {
    /// They fail without it too.
    Fails,
    /// They notice it, or nobody knows.
    Tested(Tested),
    Clean(Box<Ran>),
    Open(&'static str),
}

/// What a run with a mutant says.
struct Run {
    ran: Ran,
    said: Said,
    /// Whether the mutant was reached. When it was not, it is not the reason of a defect.
    reached: bool,
}

/// What the runs of a mutant say together, while none has noticed it.
#[derive(Default)]
struct Sum {
    tests_run: usize,
    /// It was reached in a run that passed.
    reached: bool,
    /// Why it cannot be said that it has survived.
    why_not: Option<&'static str>,
    /// A test that reached it does not say whether it notices it.
    no_answer: bool,
}

impl Sum {
    /// `ran` has passed, with `count` tests that have an answer by it.
    fn add(&mut self, count: usize, ran: &Ran, mutant: u32) {
        self.tests_run += count;
        self.reached |= ran.end.reached().contains(&mutant);
        if ran.end.lost.contains(&mutant) {
            self.why_not.get_or_insert(reason::LOST_PROCESS);
        }
    }
}

/// All these in as few runs as possible: those that are chosen by name in one, and each other as it
/// is.
fn joined<'t>(all: impl Iterator<Item = &'t Tests>) -> Vec<Tests> {
    let (mut files, mut methods) = (Vec::new(), Vec::new());
    let mut others: Vec<Tests> = Vec::new();
    let mut seen: HashSet<&Tests> = HashSet::new();
    for tests in all.filter(|tests| seen.insert(tests)) {
        match &tests.methods {
            Some(names) => {
                files.extend(tests.files.iter().cloned());
                methods.extend(names.iter().cloned());
            }
            None => others.push(tests.clone()),
        }
    }
    let mut first = HashSet::new();
    files.retain(|file| first.insert(file.clone()));
    methods.sort_unstable();
    methods.dedup();
    if !methods.is_empty() {
        let methods = Some(methods);
        others.insert(0, Tests { files, methods });
    }
    others
}
