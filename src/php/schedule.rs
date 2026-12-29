//! Tests the mutants of a PHP file, each in new PHPUnit processes.
//!
//! - Runs without a mutant tell which tests reach which mutant.
//! - A mutant runs with the tests that reached it, up to the first defect: that is what makes
//!   PHPUnit itself not accept the run. One that was reached before the first test runs with all
//!   tests of that run.
//! - What notices a mutant is confirmed. It has to do so alone, and pass alone without the mutant.
//!   When it does not, it depends on other tests, and the next ones can still notice it. When none
//!   of these does, the tests that ran together count, if they pass without the mutant.
//! - It has survived only when every test that has to run with it has given an answer, in a run that
//!   PHPUnit accepts. Each data set is a test. In that run it was not skipped or incomplete, unless
//!   it always is, it reached the mutant itself if it did so in the first run, and it made as many
//!   assertions. A test that does less than that has answered too when the mutant is the reason: it
//!   does the same as in the first run once the mutant is off, beside the same tests, and does less
//!   again once it is on. All of that counts only when nothing else runs, since a test can also skip
//!   itself because of what another worker does. The number of assertions of a test that makes
//!   another one in each run says nothing.
//! - The first run can be the exception itself. So every run without a mutant is compared with an
//!   earlier one of the same tests, see `steady`, and at the end the first runs of the tests that
//!   noticed nothing are done once more. A mutant that a test reached which does not do the same in
//!   each of them has not survived, but is not measured.
//! - Tests without an answer run again beside others, with the mutant and without it: all of their
//!   files together, each whole file, and only those of a file. When one of them still has no
//!   answer, the mutant is not measured.
//! - When every mutant has an answer, the whole files of the tests that reached one that has survived
//!   run once with it, if they have more tests. One of those can see what a test before it has
//!   worked out and kept. When the audited file has statics, that can also be a test in another
//!   file, so all files that reach anything in it run then. They can also keep a test from
//!   reaching the mutant, and then its own file runs too. Files that do not pass together without
//!   the mutant run by themselves, and one that does not pass then says nothing. A defect has to
//!   come three times, since it can be about a test that has nothing to do with the mutant, and not
//!   from a test that does not do the same in every run. When this cannot be done or confirmed, the
//!   mutant has still survived, and the report is partial.
//! - A hang while other workers were busy counts when it comes back, and else the mutant is tested
//!   again when nothing else runs.
//! - What notices a mutant while other lanes are busy has to do so again when nothing else runs, see
//!   `schedule::beside`. All lanes wait for that now and then.
//! - At the end the tests that killed run once more without a mutant. What went wrong since is the
//!   work of something outside of the project, and those mutants are tested again.

mod alone;
mod answers;
mod doubts;
mod first_run;
mod known;
mod lane;
mod steady;
mod whole;

use crate::config::Settings;
use crate::find::Found;
use crate::limits::{Machine, worker_count};
use crate::mutant::{Mutant, Outcome};
use crate::php::instrument::Instrumented;
use crate::php::runner::Runner;
use crate::process::Signal;
use crate::project::Project;
use crate::sandbox::Sandbox;
use crate::schedule::beside::{self, Disturbed, Parts, is_worth_it};
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::queue::{Task, both, drain};
use crate::schedule::together::{
    FIRST_RUN_TOOK_LONG, NO_MEMORY_BESIDE, NO_TIME_BESIDE, TESTS_CLASH, copies, fitting_copies,
    join_all, stopped_beside,
};
use crate::schedule::{Failure, Progress, Results, Tally, reason, stopped_later_note};
use crate::select::Selection;
use alone::Doubted;
use answers::{NoAnswer, Sum, Taken};
use doubts::Doubts;
use first_run::{Seen, first_run, try_rest};
use known::{Defect, Known, Said, Shown, Tests};
use lane::{Lane, Ran};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use steady::Steady;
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

/// The first of these files, and how many more there are.
fn named(files: &[PathBuf], root: &Path) -> String {
    let names = files.iter().take(NAMED);
    let names = names.map(|file| {
        file.strip_prefix(root)
            .unwrap_or(file)
            .display()
            .to_string()
    });
    let names = names.collect::<Vec<_>>().join(", ");
    match files.len().saturating_sub(NAMED) {
        0 => names,
        more => format!("{names} and {more} more"),
    }
}

/// Tells which test files PHPUnit runs in the project and not here.
fn unusable_note(files: &[PathBuf], root: &Path) -> Option<String> {
    let word = match files.len() {
        0 => return None,
        1 => "file",
        _ => "files",
    };
    let names = named(files, root);
    Some(format!(
        "PHPUnit also takes {} test {word} that Chaos cannot use, such as one outside of the project \
         or one that `exclude` names: {names}. A change that only such a test notices counts \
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
    let set = |id, outcome| tally.lock().unwrap().set_or_wait(id, outcome);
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
    let (one_worker_reason, fewer_workers_reason) =
        more_lanes(&round, &mut lanes, &seen, &tasks, (&before, took), more).await?;
    let workers = lanes.len();
    let mut checked = round.test_all(&mut lanes, tasks).await?;
    lanes.truncate(1);
    let disturbed = std::mem::take(&mut *round.disturbed.lock().unwrap());
    seen.unreliable
        .append(&mut round.unreliable.lock().unwrap());

    let unreached: BTreeSet<u32> = written.difference(&reached).copied().collect();
    let runs = seen.runs.len();
    try_rest(work, &mut lanes[0], &mut seen, unreached.clone()).await?;
    let mut reached = BTreeSet::new();
    let mut last = None;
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
        last = Some(round);
    }
    for &id in unreached.difference(&reached) {
        set(id, seen.unreached(id));
    }
    // After the files that are tried last, which need the time more.
    let mut doubts = Doubts::default();
    let rounds: Vec<_> = [Some(round), last].into_iter().flatten().collect();
    for round in &rounds {
        checked &= round.look_again(&mut lanes[0], &mut doubts).await?;
    }
    // This can take the longest, and only looks for more than is known already.
    let known = Known::new(&seen.runs, &seen.unusable());
    let whole = Round::after(rounds, known);
    let mut left = whole
        .try_whole_files(&mut lanes[0], &doubts.unsteady)
        .await?;
    checked &= !left.is_late;
    tally.lock().unwrap().settle_all();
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
    for &id in &written {
        let outcome = tally.lock().unwrap().get(id).cloned();
        if let Some(reason) = outcome.and_then(|outcome| doubts.about(id, &outcome)) {
            set(id, Outcome::NotMeasured { reason });
        }
    }
    notes.extend(doubts.note());
    let has_left = !left.notes(&ctx.project.root).is_empty();
    // Those that PHPUnit stopped have a note of their own.
    let runs = seen.runs.iter().filter(|run| run.end.stopped_early);
    for file in runs.flat_map(|run| &run.files) {
        left.failing.remove(file);
    }
    notes.extend(left.notes(&ctx.project.root));
    notes.extend(std::mem::take(&mut seen.stopped));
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
        partial: !checked || cut_short || has_left,
        has_other_reason: checked && !cut_short && has_left,
        workers,
        one_worker_reason,
        fewer_workers_reason,
        disturbed,
        ..Results::default()
    }))
}

impl<P: Fn(Progress)> Tally<P> {
    /// Whole files can still notice one that has survived.
    fn set_or_wait(&mut self, id: u32, outcome: Outcome) {
        match outcome {
            Outcome::Survived { .. } => self.set_for_now(id, outcome),
            _ => self.set(id, outcome),
        }
    }
}

/// Adds lanes next to the first one, as many as are worth it and fit. One that cannot be made is
/// no error. The first reason is there when the tests do not allow more than one, the second tells
/// why there are not more in any case.
async fn more_lanes<'a, P: Fn(Progress)>(
    round: &Round<'a, P>,
    lanes: &mut Vec<Lane<'a>>,
    seen: &Seen,
    tasks: &[Task],
    (before, first_run): (&Machine, Duration),
    more: &'a OnceLock<Vec<Sandbox>>,
) -> Result<(Option<&'static str>, Option<&'static str>), Failure> {
    let work = round.work;
    let (ctx, settings) = (work.ctx, work.ctx.settings);
    let fitting = worker_count(before, work.bounds.watch.peak(), settings);
    let count = fitting.min(tasks.len());
    let limit = beside::limit_of(fitting, tasks.len());
    if count < 2 {
        return Ok((None, Some(limit)));
    }
    if !settings.workers_at_any_cost {
        let cost = |task: &Task| -> u64 {
            let tests = round.known.for_mutant(task.id);
            tests.iter().filter_map(|t| lanes[0].millis(t)).sum()
        };
        let alone = Duration::from_millis(tasks.iter().map(cost).sum());
        // As if each test takes the same.
        let once_more = |task: &Task| -> u64 {
            let tests = round.known.for_mutant(task.id);
            let tests: usize = tests
                .iter()
                .map(|t| round.known.count_of(&round.known.numbers(t)))
                .sum();
            cost(task) / u64::try_from(tests.max(1)).unwrap_or(u64::MAX)
        };
        let once_more = Duration::from_millis(tasks.iter().map(once_more).sum());
        // The copies are made one after the other, the rest is done side by side.
        let others = u32::try_from(count - 1).unwrap_or(u32::MAX);
        let making = ctx.sandbox.made().took * others + first_run;
        if !is_worth_it(count, alone, once_more, making) {
            return Ok((None, Some(beside::NO_GAIN)));
        }
    }
    if first_run > settings.time_limit / 10 {
        return Ok((Some(FIRST_RUN_TOOK_LONG), None));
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
    let limit = match lanes.len() < count {
        true => beside::NO_START,
        false => limit,
    };
    if lanes.len() < 2 {
        return Ok((None, Some(limit)));
    }
    let why_not = side_by_side(round, lanes).await?;
    if why_not.is_some() {
        lanes.truncate(1);
    }
    Ok((why_not, Some(limit)))
}

/// Why the tests cannot run in all lanes at the same time, `None` when they can. Those that use the
/// same port or the same file outside of the project cannot, and would kill mutants.
async fn side_by_side<'a, P: Fn(Progress)>(
    round: &Round<'a, P>,
    lanes: &mut [Lane<'a>],
) -> Result<Option<&'static str>, Failure> {
    let known = &round.known;
    let passes = async |lane: &mut Lane<'a>| {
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
                round.learn(&tests, &ran, lane.others_ran);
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
#[derive(Debug, Clone)]
enum Without {
    /// With what they did.
    Pass(Arc<Shown>),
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

/// What the lanes share while they test mutants.
#[derive(Default)]
struct Lists {
    /// To be tested alone as soon as all lanes wait.
    doubted: Mutex<Vec<Doubted>>,
    /// To be tested alone when all others are done.
    again: Mutex<Vec<Task>>,
}

/// The state of testing the mutants, for all lanes.
struct Round<'a, P> {
    work: &'a Work<'a>,
    known: Known,
    /// Whether the tests do the same in every run without a mutant.
    steady: Mutex<Steady>,
    tally: &'a Mutex<Tally<P>>,
    /// How tests do without a mutant, which runs once for all lanes.
    checks: Mutex<HashMap<Tests, Arc<OnceCell<Without>>>>,
    /// The tests that have noticed a mutant.
    kills: Mutex<Vec<(Tests, Task)>>,
    /// Tests that fail alone, with a mutant and without it.
    unreliable: Mutex<BTreeSet<String>>,
    /// The tests of each run that PHPUnit has accepted, for the mutants that have survived.
    survived: Mutex<BTreeMap<u32, Vec<Tests>>>,
    /// As `checks`, from runs with nothing beside them, when there is more than one lane.
    alone: Mutex<HashMap<Tests, Without>>,
    /// The first test that failed with each mutant while more than one lane was busy.
    failed_beside: Mutex<BTreeMap<u32, String>>,
    disturbed: Mutex<Disturbed>,
    /// The time to keep free for testing alone what was noticed beside other lanes.
    kept_free: Mutex<Duration>,
    /// There is more than one lane, or was.
    has_lanes: AtomicBool,
}

/// What can run at the same time as a mutant is tested.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Beside {
    /// Other lanes.
    Lanes,
    /// Nothing, since there is one lane.
    NoLane,
    /// Nothing, and nothing that ran before is trusted either.
    Nothing,
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    fn new(work: &'a Work<'a>, known: Known, tally: &'a Mutex<Tally<P>>) -> Round<'a, P> {
        Round {
            work,
            steady: Mutex::new(Steady::new(&known)),
            known,
            tally,
            checks: Mutex::default(),
            kills: Mutex::default(),
            unreliable: Mutex::default(),
            survived: Mutex::default(),
            alone: Mutex::default(),
            failed_beside: Mutex::default(),
            disturbed: Mutex::default(),
            kept_free: Mutex::default(),
            has_lanes: AtomicBool::new(false),
        }
    }

    /// One that goes on with what these have found. `known` has the tests of all of them.
    fn after(rounds: Vec<Round<'a, P>>, known: Known) -> Round<'a, P> {
        let all = Round::new(rounds[0].work, known, rounds[0].tally);
        for round in rounds {
            // What fails can have failed because other lanes were busy.
            let passes =
                |cell: &Arc<OnceCell<Without>>| matches!(cell.get(), Some(Without::Pass(_)));
            let checks = round.checks.into_inner().unwrap().into_iter();
            let mut kept = all.checks.lock().unwrap();
            kept.extend(checks.filter(|(_, cell)| passes(cell)));
            let mut survived = all.survived.lock().unwrap();
            for (id, ran) in round.survived.into_inner().unwrap() {
                survived.entry(id).or_default().extend(ran);
            }
        }
        all
    }

    fn set(&self, id: u32, outcome: Outcome) {
        self.tally.lock().unwrap().set_or_wait(id, outcome);
    }

    /// Tests all mutants, in all lanes. False when there was no time for the last check of what has
    /// noticed one. Now and then all lanes wait, and what was noticed beside others is tested alone.
    async fn test_all(&self, lanes: &mut [Lane<'a>], tasks: Vec<Task>) -> Result<bool, Failure> {
        let mut left = VecDeque::from(tasks);
        let lists = Lists::default();
        let mut count = lanes.len();
        self.has_lanes.store(count > 1, Ordering::Relaxed);
        let mut parts = Parts::new(count);
        while !left.is_empty() {
            let size = parts.next(count, left.len());
            let part = left.drain(..size).collect();
            // Every time there were too many for the memory one worker less goes on.
            let stays =
                |number: usize| number == 0 || number + self.work.bounds.watch.too_many() < count;
            drain(&mut lanes[..count], part, stays, |lane, task: Task| {
                let lists = &lists;
                async move {
                    self.test_one(lane, task, count, lists).await?;
                    Ok::<_, Failure>(lane)
                }
            })
            .await?;
            let doubted = std::mem::take(&mut *lists.doubted.lock().unwrap());
            self.test_doubted(&mut lanes[0], doubted).await?;
            let mut disturbed = self.disturbed.lock().unwrap();
            if count > 1 && disturbed.is_too_much() {
                disturbed.one_worker_after = !left.is_empty();
                count = 1;
                // What failed beside others is no longer looked at again alone.
                let passes =
                    |cell: &Arc<OnceCell<Without>>| matches!(cell.get(), Some(Without::Pass(_)));
                let mut checks = self.checks.lock().unwrap();
                checks.retain(|_, cell| passes(cell));
            }
        }
        let checked = self.check_again(&mut lanes[0], &lists.again).await?;
        let mut again = lists.again.into_inner().unwrap();
        again.sort_by_key(|task| task.id);
        for task in again {
            let outcome = self.outcome_alone(&mut lanes[0], &task).await?;
            self.set(task.id, outcome);
        }
        Ok(checked)
    }

    /// Tests a mutant in one of `count` lanes.
    async fn test_one(
        &self,
        lane: &mut Lane<'a>,
        task: Task,
        count: usize,
        lists: &Lists,
    ) -> Result<(), Failure> {
        let beside = match count {
            1 => Beside::NoLane,
            _ => Beside::Lanes,
        };
        let tested = self.test(lane, &task, beside).await;
        let is_doubtful = beside == Beside::Lanes && lane.has_been_beside;
        match tested {
            Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
            Ok(Tested::Killed { outcome, by }) if is_doubtful => {
                let took = lane.took;
                *self.kept_free.lock().unwrap() += took;
                self.keep_time_for(lane, &by);
                let kill = Some((outcome, by, took));
                lists.doubted.lock().unwrap().push(Doubted { task, kill });
            }
            Ok(Tested::Killed { outcome, by }) => {
                self.set(task.id, outcome);
                self.keep_time_for(lane, &by);
                self.kills.lock().unwrap().push((by, task));
            }
            Ok(Tested::Unsure(_)) if is_doubtful => {
                let kill = None;
                lists.doubted.lock().unwrap().push(Doubted { task, kill });
            }
            Ok(Tested::Unsure(_)) | Err(Halt::Memory) => lists.again.lock().unwrap().push(task),
            Err(Halt::Deadline) => {
                let reason = reason::TIME_UP;
                self.set(task.id, Outcome::NotRun { reason });
            }
            Err(Halt::Failed(failure)) => return Err(failure),
        }
        Ok(())
    }

    /// Tests a mutant.
    async fn test(&self, lane: &mut Lane<'a>, task: &Task, beside: Beside) -> Result<Tested, Halt> {
        lane.has_been_beside = false;
        let mut all = Vec::new();
        for tests in self.known.for_mutant(task.id) {
            all.extend(self.known.split(tests, &|tests| lane.fits(tests)));
        }
        let mut sum = Sum::default();
        for tests in all {
            if let Some(tested) = self.test_with(lane, task, tests, beside, &mut sum).await? {
                return Ok(tested);
            }
        }
        if let Some(reason) = sum.why_not {
            if reason == reason::FAILED_ONCE && beside == Beside::Lanes {
                return Ok(Tested::Unsure(reason));
            }
            return Ok(Tested::Outcome(Outcome::NotMeasured { reason }));
        }
        Ok(match sum.no_answer {
            None if sum.has_answer => {
                self.survived.lock().unwrap().insert(task.id, sum.ran);
                Tested::Outcome(Outcome::Survived {
                    tests_run: sum.tests_run,
                })
            }
            // Tests that need another file fail in every run.
            Some(NoAnswer::Fails) => {
                let reason = match sum.has_answer {
                    true => reason::ALSO_UNRELIABLE,
                    false => reason::UNRELIABLE,
                };
                if sum.fails_beside {
                    return Ok(Tested::Unsure(reason));
                }
                Tested::Outcome(Outcome::NotMeasured { reason })
            }
            Some(NoAnswer::DoesLess) if sum.reached => match sum.others_ran {
                true => Tested::Unsure(reason::DOES_LESS),
                false => Tested::Outcome(Outcome::NotMeasured {
                    reason: reason::DOES_LESS,
                }),
            },
            _ => Tested::Unsure(reason::NOT_REACHED_AGAIN),
        })
    }

    /// Tests a mutant with these tests in one process. `None` when they do not notice it, and then
    /// `sum` has what they say.
    async fn test_with(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        all: Tests,
        beside: Beside,
        sum: &mut Sum,
    ) -> Result<Option<Tested>, Halt> {
        let alone = beside == Beside::Nothing;
        sum.open = self.known.numbers(&all);
        let mut left = Some(all.clone());
        // Something has failed that says nothing by itself.
        let mut in_doubt = false;
        // Tests that fail alone without the mutant too.
        let mut dependent: BTreeSet<String> = BTreeSet::new();
        // One with the tests in `left` that has a defect.
        let mut had: Option<Box<Run>> = None;
        while let Some(tests) = left.take() {
            let run = match had.take() {
                Some(run) => run,
                None => match self.run(lane, task, &tests).await? {
                    Ok(run) => Box::new(run),
                    Err(reason) => return Ok(Some(Tested::Unsure(reason))),
                },
            };
            let defect = match &run.said {
                Said::Defect(defect) => defect.clone(),
                Said::Clean => {
                    let taken = self.take_answers(lane, task, &tests, &run, alone, sum);
                    match taken.await? {
                        Taken::All => break,
                        Taken::Unsure(reason) => return Ok(Some(Tested::Unsure(reason))),
                        Taken::Defect(run) => {
                            had = Some(run);
                            left = Some(tests);
                            continue;
                        }
                    }
                }
                Said::Open(reason) => {
                    sum.why_not.get_or_insert(*reason);
                    if !in_doubt {
                        return Ok(None);
                    }
                    break;
                }
                Said::Nothing => return Ok(Some(Tested::Unsure(reason::NO_JOB))),
            };
            if beside == Beside::Lanes && !defect.is_hang {
                let mut failed = self.failed_beside.lock().unwrap();
                failed.entry(task.id).or_insert_with(|| defect.name());
            }
            let suspects = self.known.suspects(&tests, &defect);
            if beside == Beside::Lanes && self.needs_no_more(lane, &suspects, &run) {
                return Ok(Some(killed(&defect, defect.is_hang, suspects)));
            }
            let mut found = Some((defect.clone(), run.reached));
            // Work of the other lanes can have kept it from its end.
            let hangs_beside = defect.is_hang && lane.others_ran;
            if suspects != tests || hangs_beside {
                let alone = match self.run(lane, task, &suspects).await? {
                    Ok(run) => run,
                    Err(reason) => return Ok(Some(Tested::Unsure(reason))),
                };
                found = match alone.said {
                    Said::Defect(defect) => Some((defect, alone.reached)),
                    Said::Clean | Said::Open(_) if hangs_beside => {
                        return Ok(Some(Tested::Unsure(reason::BUSY)));
                    }
                    Said::Clean => None,
                    Said::Open(reason) => {
                        sum.why_not.get_or_insert(reason);
                        None
                    }
                    Said::Nothing => return Ok(Some(Tested::Unsure(reason::NO_JOB))),
                };
            }
            if let Some((found, reached)) = found {
                match self.without(lane, &suspects, alone).await? {
                    Without::Pass(_) if !reached => {
                        return Ok(Some(Tested::Unsure(reason::OTHER_CAUSE)));
                    }
                    Without::Pass(_) => {
                        return Ok(Some(killed(&defect, found.is_hang, suspects)));
                    }
                    Without::Fail => {
                        // Work of another lane can be why, unless they fail alone as well.
                        sum.fails_beside |= beside == Beside::Lanes
                            && !self.alone.lock().unwrap().contains_key(&suspects);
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
        if in_doubt {
            // Together they can still notice it, such as when one leaves something for the next.
            match self.with_and_without(lane, task, &all, alone).await? {
                Together::Tested(tested) => return Ok(Some(tested)),
                Together::Clean(_) => {
                    // They failed with it before, and nothing explains that.
                    sum.why_not.get_or_insert(reason::FAILED_ONCE);
                    return Ok(None);
                }
                Together::Open(reason) => {
                    sum.why_not.get_or_insert(reason);
                    return Ok(None);
                }
                Together::Fails => {}
            }
        }
        if let Some(tested) = self.in_other_ways(lane, task, &all, alone, sum).await? {
            return Ok(Some(tested));
        }
        let names: Vec<&String> = sum
            .open
            .iter()
            .filter_map(|&n| self.known.name_of(n))
            .collect();
        let failing: Vec<&String> = (names.into_iter())
            .filter(|name| dependent.contains(*name))
            .collect();
        if !failing.is_empty() {
            sum.no_answer = Some(NoAnswer::Fails);
            if !sum.fails_beside {
                let mut unreliable = self.unreliable.lock().unwrap();
                unreliable.extend(failing.into_iter().cloned());
            }
        } else if !sum.open.is_empty() {
            sum.no_answer.get_or_insert(NoAnswer::DoesLess);
        }
        Ok(None)
    }

    /// Whether these tests can be tried alone at once, after a defect beside other lanes. Then only
    /// that decides, and trying them here first would say nothing more. That is still done for those
    /// that are known to fail alone without a mutant, since the next tests can notice it.
    fn needs_no_more(&self, lane: &Lane<'a>, suspects: &Tests, run: &Run) -> bool {
        let fails = matches!(
            self.alone.lock().unwrap().get(suspects),
            Some(Without::Fail)
        );
        lane.others_ran && run.reached && !fails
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
            Without::Pass(_) => {}
            Without::Fail => return Ok(Together::Fails),
            Without::Stopped(signal) => {
                return Ok(Together::Tested(Tested::Unsure(reason::stopped(signal))));
            }
        }
        self.with_passing(lane, task, tests).await
    }

    /// The same for tests that are known to pass without the mutant.
    async fn with_passing(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
    ) -> Result<Together, Halt> {
        // One that hangs beside others runs again.
        for is_last in [false, true] {
            let run = match self.run(lane, task, tests).await? {
                Ok(run) => run,
                Err(reason) => return Ok(Together::Tested(Tested::Unsure(reason))),
            };
            return Ok(match &run.said {
                Said::Defect(defect) if defect.is_hang && lane.others_ran && !is_last => continue,
                Said::Defect(_) => Together::Tested(run.noticed_by(tests)),
                Said::Nothing => Together::Tested(Tested::Unsure(reason::NO_JOB)),
                // The hang did not come back.
                _ if is_last => Together::Tested(Tested::Unsure(reason::BUSY)),
                Said::Clean => Together::Clean(Box::new(run)),
                Said::Open(reason) => Together::Open(reason),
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
    ) -> Result<Result<Run, &'static str>, Halt> {
        let ran = (lane.run_known(tests, Some((task.id, &task.reruns_left)))).await?;
        if let Some(signal) = ran.stopped_by {
            return Ok(Err(reason::stopped(signal)));
        }
        let (ctx, end) = (self.work.ctx, &ran.end);
        let original = &ctx.project.file;
        if end.outside.iter().flatten().any(|path| path == original) {
            let path = original.clone();
            return Err(Halt::Failed(Failure::OtherCopyLoaded { path }));
        }
        let said = self.known.said(tests, end);
        // Without the token it was another copy of the file.
        let is_there = end.tokens.iter().any(|token| token == ctx.token);
        let reached = is_there && end.reached().contains(&task.id);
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
            return self.without_alone(lane, tests).await;
        }
        // What is known from a run alone is better than what others can have disturbed.
        let known = self.alone.lock().unwrap().get(tests).cloned();
        if let Some(known) = known {
            return Ok(known);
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
            .cloned()
            .or_else(|not_kept| not_kept)
    }

    async fn run_without(&self, lane: &mut Lane<'a>, tests: &Tests) -> Result<Without, Halt> {
        let ran = lane.run_known(tests, None).await?;
        Ok(match ran.stopped_by {
            Some(signal) => Without::Stopped(signal),
            None if ran.end.is_clean() => Without::Pass(self.learn(tests, &ran, lane.others_ran)),
            None => Without::Fail,
        })
    }

    /// Compares a run without a mutant with the ones before.
    fn learn(&self, tests: &Tests, ran: &Ran, others_ran: bool) -> Arc<Shown> {
        let shown = Arc::new(Shown::of(&ran.end, others_ran));
        (self.steady.lock().unwrap()).add(&self.known, tests, &shown);
        shown
    }

    /// Keeps the time free that `check_again` needs, now that these have noticed a mutant too.
    fn keep_time_for(&self, lane: &Lane<'a>, by: &Tests) {
        let kills = self.kills.lock().unwrap();
        let all = kills.iter().map(|(tests, _)| tests).chain([by]);
        let millis = |tests: &Tests| lane.millis(tests).unwrap_or(0);
        let millis: u64 = joined(all).iter().map(millis).sum();
        let waiting = *self.kept_free.lock().unwrap();
        self.work
            .bounds
            .keep_free(Duration::from_millis(2 * millis + 50) + waiting);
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
                    Ok(without) => matches!(without, Without::Pass(_)),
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
                    Ok(without) => matches!(without, Without::Pass(_)),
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
    let outcome = noticed(defect, is_hang);
    Tested::Killed { outcome, by }
}

fn noticed(defect: &Defect, is_hang: bool) -> Outcome {
    if is_hang {
        Outcome::TimedOut
    } else {
        Outcome::Killed {
            test: defect.name(),
        }
    }
}

/// What tests say together about a mutant.
enum Together {
    /// They fail without it too.
    Fails,
    /// They notice it, or nobody knows.
    Tested(Tested),
    Clean(Box<Run>),
    Open(&'static str),
}

/// What a run with a mutant says.
struct Run {
    ran: Ran,
    said: Said,
    /// Whether the mutant was reached. When it was not, it is not the reason of a defect.
    reached: bool,
}

impl Run {
    /// What it says when these tests pass without the mutant.
    fn noticed_by(&self, tests: &Tests) -> Tested {
        match &self.said {
            Said::Defect(defect) if self.reached => killed(defect, defect.is_hang, tests.clone()),
            _ => Tested::Unsure(reason::OTHER_CAUSE),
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
