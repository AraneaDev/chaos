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
//! - At the end the tests that killed run once more without a mutant. What went wrong since is the
//!   work of something outside of the project, and those mutants are tested again.

mod first_run;
mod known;
mod lane;
mod steady;

use crate::config::Settings;
use crate::find::Found;
use crate::limits::{Machine, worker_count};
use crate::mutant::{Mutant, Outcome};
use crate::php::instrument::Instrumented;
use crate::php::runner::Runner;
use crate::php::session::End;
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
use crate::schedule::trial;
use crate::schedule::{Failure, Progress, Results, Tally, reason, stopped_later_note};
use first_run::{Seen, first_run, try_rest};
use known::{Answer, Defect, Known, Said, Shown, Tests};
use lane::{Lane, Ran, Source};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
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

/// How often tests run at most to see whether their number of assertions is new each time, and how
/// often when it is the same in all of these. A test that has one of two numbers by chance shows
/// only one of them in 1 of 128 cases then.
const NUMBER_RUNS: usize = 16;
const SAME_NUMBER_RUNS: usize = 8;
/// How many of these have to be unlike the most usual number. With fewer that one is what the test
/// does, and the others are when something was in its way.
const OTHER_NUMBERS: usize = 3;

/// How often whole files have to notice a mutant that the tests which reached it do not. A test
/// beside these can fail now and then by itself.
const DEFECTS: usize = 3;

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

impl<P: Fn(Progress)> Tally<P> {
    /// Whole files can still notice one that has survived.
    fn set_or_wait(&mut self, id: u32, outcome: Outcome) {
        match outcome {
            Outcome::Survived { .. } => self.set_for_now(id, outcome),
            _ => self.set(id, outcome),
        }
    }
}

/// What the last look at the tests that noticed nothing has shown.
#[derive(Default)]
struct Doubts {
    /// Tests that do not do the same in every run without a mutant.
    unsteady: BTreeSet<String>,
    /// The mutants that these can notice.
    reached: BTreeSet<u32>,
    /// Those that a test can notice which was skipped or incomplete, and did not run again.
    skipped_once: BTreeSet<u32>,
}

impl Doubts {
    /// Why a mutant with this outcome is not measured after all.
    fn about(&self, id: u32, outcome: &Outcome) -> Option<&'static str> {
        let is_reached = self.reached.contains(&id);
        match outcome {
            Outcome::Survived { .. } | Outcome::NotReached if is_reached => Some(reason::UNSTEADY),
            // That it does less then is not because fewer tests run.
            outcome if does_less(outcome) && is_reached => Some(reason::UNSTEADY),
            Outcome::Survived { .. } if self.skipped_once.contains(&id) => {
                Some(reason::SKIPPED_ONCE)
            }
            _ => None,
        }
    }

    fn note(&self) -> Option<String> {
        let names: Vec<&str> = self.unsteady.iter().map(String::as_str).collect();
        let (n, names) = (names.len(), names.join(", "));
        let (word, does) = match n {
            0 => return None,
            1 => ("test", "does"),
            _ => ("tests", "do"),
        };
        Some(format!(
            "{n} {word} {does} not do the same in every run without a change: {names}"
        ))
    }
}

/// What the runs of whole files could not find out.
#[derive(Default)]
struct Left {
    /// There was no time for all of it.
    is_late: bool,
    /// Some did not fit in the memory.
    has_no_memory: bool,
    /// Files that do not pass as a whole without a mutant.
    failing: BTreeSet<PathBuf>,
    /// The mutants that they noticed, and that nothing showed again.
    not_passing: BTreeSet<u32>,
    /// The mutants that a test noticed which does not do the same in every run.
    unsteady: BTreeSet<u32>,
}

impl Left {
    fn add(&mut self, other: Left) {
        self.is_late |= other.is_late;
        self.has_no_memory |= other.has_no_memory;
        self.failing.extend(other.failing);
        self.not_passing.extend(other.not_passing);
        self.unsteady.extend(other.unsteady);
    }

    /// Each reason but the time, which the report has a line for.
    fn notes(&self, root: &Path) -> Vec<String> {
        let mut notes = Vec::new();
        if self.has_no_memory {
            notes.push(
                "Some changes that survived were not tried with whole test files: there was not \
                 enough memory."
                    .to_string(),
            );
        }
        if !self.failing.is_empty() {
            let files: Vec<PathBuf> = self.failing.iter().cloned().collect();
            notes.push(format!(
                "Some changes that survived were not tried with whole test files, which do not \
                 pass that way without a change: {}.",
                named(&files, root)
            ));
        }
        let mut not_confirmed = |mutants: &BTreeSet<u32>, why: &str| {
            let (n, word, with) = match mutants.len() {
                0 => return,
                1 => (1, "change is", "it"),
                n => (n, "changes are", "them"),
            };
            notes.push(format!(
                "{n} {word} not counted as caught, although whole test files failed with {with}: \
                 {why}."
            ));
        };
        not_confirmed(
            &self.not_passing,
            "after that they did not pass without a change",
        );
        not_confirmed(
            &self.unsteady,
            "the test that did so does not do the same in every run without a change",
        );
        notes
    }
}

fn does_less(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::NotMeasured { reason } if *reason == reason::DOES_LESS)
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
    let why_not = side_by_side(round, lanes).await?;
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
    /// noticed one.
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
        if let Some(reason) = sum.why_not {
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
        alone: bool,
        sum: &mut Sum,
    ) -> Result<Option<Tested>, Halt> {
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
            let suspects = self.known.suspects(&tests, &defect);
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
            let mut unreliable = self.unreliable.lock().unwrap();
            unreliable.extend(failing.into_iter().cloned());
        } else if !sum.open.is_empty() {
            sum.no_answer.get_or_insert(NoAnswer::DoesLess);
        }
        Ok(None)
    }

    /// Runs whole files with each mutant that has survived, now that nothing else runs. What cannot
    /// be done leaves a mutant as it was, and is in the answer. `unsteady` has the tests that do not
    /// do the same in every run, so that these notice nothing.
    async fn try_whole_files(
        &self,
        lane: &mut Lane<'a>,
        unsteady: &BTreeSet<String>,
    ) -> Result<Left, Failure> {
        // The files between which statics of the audited file can keep a value.
        let has_statics = self.work.ctx.instrumented.has_statics;
        let keeping = has_statics.then(|| self.known.files_that_reach()).flatten();
        let whole = WholeFiles { keeping, unsteady };
        let survived = std::mem::take(&mut *self.survived.lock().unwrap());
        let mut before = BTreeMap::new();
        let mut left = Left::default();
        for (id, ran) in survived {
            let outcome = self.tally.lock().unwrap().get(id).cloned();
            let Some(outcome @ Outcome::Survived { .. }) = outcome else {
                continue;
            };
            let task = Task::new(id);
            let mut now = Left::default();
            let mut tested = self
                .with_their_neighbours(lane, &task, &whole, &ran, &mut now)
                .await;
            if matches!(tested, Ok(Some(Tested::Unsure(_)))) {
                now = Left::default();
                tested = self
                    .with_their_neighbours(lane, &task, &whole, &ran, &mut now)
                    .await;
            }
            match tested {
                Ok(None) => left.add(now),
                Err(Halt::Memory) => left.has_no_memory = true,
                Ok(Some(Tested::Outcome(outcome))) => self.set(id, outcome),
                Ok(Some(Tested::Unsure(reason))) => self.set(id, Outcome::NotMeasured { reason }),
                Ok(Some(Tested::Killed { outcome: now, by })) => {
                    self.set(id, now);
                    self.keep_time_for(lane, &by);
                    self.kills.lock().unwrap().push((by, task));
                    before.insert(id, outcome);
                }
                Err(Halt::Deadline) => {
                    left.is_late = true;
                    break;
                }
                Err(Halt::Failed(failure)) => return Err(failure),
            }
            self.tally.lock().unwrap().settle(id);
        }
        let again = Mutex::new(Vec::new());
        left.is_late |= !self.check_again(lane, &again).await?;
        let again = again.into_inner().unwrap();
        left.not_passing = again.iter().map(|task| task.id).collect();
        // There was no time to see whether these pass without it.
        let is_open = |id: &u32| {
            let tally = self.tally.lock().unwrap();
            matches!(tally.get(*id), Some(Outcome::NotMeasured { .. }))
        };
        let open: Vec<u32> = before.keys().copied().filter(is_open).collect();
        for id in left.not_passing.iter().chain(&open) {
            self.set(*id, before[id].clone());
        }
        Ok(left)
    }

    /// Runs the whole files of the tests that reached a mutant, which none of these has noticed: a
    /// test beside them can use what one of them has worked out. With `WholeFiles::keeping` these
    /// files run together first, since a value can be kept from one to another. `ran` has what
    /// PHPUnit has accepted before. `None` when nothing new comes of it, and `left` then has what
    /// could not be found out.
    async fn with_their_neighbours(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        whole: &WholeFiles<'_>,
        ran: &[Tests],
        left: &mut Left,
    ) -> Result<Option<Tested>, Halt> {
        let keeping = whole.keeping.as_ref();
        let reached_by = self.known.reached_by(task.id);
        if reached_by.is_empty() {
            return Ok(None);
        }
        let own = self.known.whole_files(&reached_by);
        let by_itself = |file: &PathBuf| Tests::all_in(std::slice::from_ref(file));
        let has_run = |file: &PathBuf| {
            let all = self.known.numbers(&by_itself(file));
            let mut ran = ran.iter().map(|ran| self.known.numbers(ran));
            !all.is_empty() && ran.any(|ran| all.is_subset(&ran))
        };
        // The order of the files matters when they keep something.
        let is_done = |tests: &Tests| match keeping {
            Some(keeping) if tests == keeping && tests.files.len() > 1 => {
                ran.iter().any(|ran| self.known.same(ran) == *tests)
            }
            _ => tests.files.iter().all(has_run),
        };
        let mut ways: VecDeque<Tests> = keeping.or(own.as_ref()).cloned().into_iter().collect();
        let mut tried: Vec<Tests> = Vec::new();
        let mut has_lost = false;
        while let Some(tests) = ways.pop_front() {
            if tried.contains(&tests) || is_done(&tests) {
                continue;
            }
            let of_each = tests.files.iter().map(by_itself);
            match self.noticed_each_time(lane, task, &tests).await? {
                Whole::Tested(Tested::Killed { outcome, .. }) if whole.is_unsteady(&outcome) => {
                    left.unsteady.insert(task.id);
                    ways.extend(of_each);
                }
                Whole::Tested(tested) => return Ok(Some(tested)),
                Whole::Lost => has_lost = true,
                // One that did not get to it can have been kept from that by another file.
                Whole::Accepted { reached_in } => {
                    let own_files = own.iter().flat_map(|own| &own.files);
                    let missing: Vec<&PathBuf> = own_files
                        .clone()
                        .filter(|file| !reached_in.contains(*file))
                        .collect();
                    match &own {
                        Some(own)
                            if Some(&tests) == keeping
                                && tests != *own
                                && missing.len() == own.files.len() =>
                        {
                            ways.push_back(own.clone());
                        }
                        _ => ways.extend(missing.into_iter().map(by_itself)),
                    }
                }
                Whole::NoMemory => {
                    left.has_no_memory = true;
                    ways.extend(of_each);
                }
                Whole::Fails => {
                    // Else each of them tells by itself, and nothing is kept between them.
                    if tests.files.len() == 1 || Some(&tests) == keeping {
                        left.failing.extend(tests.files.iter().cloned());
                    }
                    ways.extend(of_each);
                }
            }
            tried.push(tests);
        }
        let reason = reason::LOST_PROCESS;
        Ok(has_lost.then_some(Tested::Outcome(Outcome::NotMeasured { reason })))
    }

    /// Whether whole files notice a mutant in each of `DEFECTS` runs, and pass without it.
    async fn noticed_each_time(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
    ) -> Result<Whole, Halt> {
        match self.without(lane, tests, false).await {
            Ok(Without::Pass(_)) => {}
            Ok(Without::Fail | Without::Stopped(_)) => return Ok(Whole::Fails),
            Err(Halt::Memory) => return Ok(Whole::NoMemory),
            Err(halt) => return Err(halt),
        }
        for number in 1..=DEFECTS {
            let run = match self.run(lane, task, tests).await {
                Ok(Ok(run)) => run,
                Ok(Err(reason)) => return Ok(Whole::Tested(Tested::Unsure(reason))),
                Err(Halt::Memory) => return Ok(Whole::NoMemory),
                Err(halt) => return Err(halt),
            };
            match run.said {
                Said::Defect(_) if run.reached && number < DEFECTS => {}
                Said::Defect(_) => return Ok(Whole::Tested(run.noticed_by(tests))),
                Said::Nothing => return Ok(Whole::Tested(Tested::Unsure(reason::NO_JOB))),
                _ if run.ran.end.lost.contains(&task.id) => return Ok(Whole::Lost),
                // PHPUnit accepts it, also when the mutant changes which tests there are.
                Said::Clean | Said::Open(_) => {
                    let end = &run.ran.end;
                    let reached_in = if end.loading.contains(&task.id) {
                        tests.files.iter().cloned().collect()
                    } else {
                        let tests = end.tests.iter();
                        let reaching = tests.filter(|test| test.reached.contains(&task.id));
                        reaching.map(|test| test.file.clone()).collect()
                    };
                    return Ok(Whole::Accepted { reached_in });
                }
            }
        }
        unreachable!("the last time does not go on")
    }

    /// Tests a mutant with the groups in `Sum::open`, which have not answered yet, each time beside
    /// other tests than in `all`. They can need a test of their file that does not reach the
    /// mutant, or do less because another test did it for them. `Some` when one notices it, and
    /// else `sum` keeps those without an answer.
    async fn in_other_ways(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        all: &Tests,
        alone: bool,
        sum: &mut Sum,
    ) -> Result<Option<Tested>, Halt> {
        let mut tried = vec![all.clone()];
        let together = self.known.whole_files(&sum.open);
        let mut ways: VecDeque<(Option<Tests>, BTreeSet<usize>)> =
            VecDeque::from([(together, sum.open.clone())]);
        for file in self.known.by_file(&sum.open) {
            ways.push_back((self.known.whole_files(&file), file.clone()));
            ways.push_back((None, file));
        }
        while let Some((tests, wanted)) = ways.pop_front() {
            let wanted: BTreeSet<usize> = wanted.intersection(&sum.open).copied().collect();
            if wanted.is_empty() {
                continue;
            }
            let Some(tests) = tests.or_else(|| self.known.only(&wanted)) else {
                continue;
            };
            if tried.contains(&tests) {
                continue;
            }
            match self.with_and_without(lane, task, &tests, alone).await? {
                Together::Tested(tested) => return Ok(Some(tested)),
                Together::Clean(run) => {
                    let taken = self.take_answers(lane, task, &tests, &run, alone, sum);
                    match taken.await? {
                        Taken::All => {}
                        Taken::Unsure(reason) => return Ok(Some(Tested::Unsure(reason))),
                        // They have just passed without the mutant.
                        Taken::Defect(run) => return Ok(Some(run.noticed_by(&tests))),
                    }
                }
                Together::Open(reason) => {
                    sum.why_not.get_or_insert(reason);
                }
                Together::Fails => {}
            }
            tried.push(tests);
        }
        Ok(None)
    }

    /// Takes the groups out of `Sum::open` that say by this run that they do not notice the mutant.
    /// PHPUnit has accepted it. Only when one of them did something else than in the first run, the
    /// same tests run without the mutant and once more with it, to see whether that is the work of
    /// the mutant.
    async fn take_answers(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
        run: &Run,
        alone: bool,
        sum: &mut Sum,
    ) -> Result<Taken, Halt> {
        let id = task.id;
        sum.others_ran |= lane.others_ran;
        if run.ran.end.lost.contains(&id) {
            sum.why_not.get_or_insert(reason::LOST_PROCESS);
        }
        if !run.reached {
            return Ok(Taken::All);
        }
        sum.reached = true;
        sum.ran.push(tests.clone());
        let mut with = vec![Shown::of(&run.ran.end, lane.others_ran)];
        let mut without: Vec<Arc<Shown>> = Vec::new();
        // What is kept can be from when others ran, and an answer cannot rest on that.
        let fresh = alone || !lane.others_ran;
        let mut left = self.known.numbers(tests);
        left.retain(|number| sum.open.contains(number));
        let before = left.clone();
        loop {
            let answer = |&number: &usize| {
                let steady = self.steady.lock().unwrap();
                let is_new = steady.is_new(number);
                self.known.answer(number, id, &with, &without, is_new)
            };
            left.retain(|number| answer(number) != Answer::Given);
            let is_any = |wanted| left.iter().any(|number| answer(number) == wanted);
            let more = match without.len() {
                0 if !left.is_empty() => self.without(lane, tests, fresh).await?,
                _ if is_any(Answer::Unclear) => {
                    if with[0].others_ran || without.iter().any(|shown| shown.others_ran) {
                        return Ok(Taken::Unsure(reason::DOES_LESS));
                    }
                    let unclear = left
                        .iter()
                        .filter(|number| answer(number) == Answer::Unclear);
                    let unclear: BTreeSet<usize> = unclear.copied().collect();
                    if !self.look_at_numbers(lane, &unclear).await? {
                        return Ok(Taken::Unsure(reason::DOES_LESS));
                    }
                    continue;
                }
                _ if with.len() == 1 && is_any(Answer::Once) => {
                    if with[0].others_ran || without.iter().any(|shown| shown.others_ran) {
                        return Ok(Taken::Unsure(reason::DOES_LESS));
                    }
                    let run = match self.run(lane, task, tests).await? {
                        Ok(run) => run,
                        Err(reason) => return Ok(Taken::Unsure(reason)),
                    };
                    match run.said {
                        Said::Defect(defect) if defect.is_hang && lane.others_ran => {
                            return Ok(Taken::Unsure(reason::BUSY));
                        }
                        Said::Defect(_) => return Ok(Taken::Defect(Box::new(run))),
                        Said::Nothing => return Ok(Taken::Unsure(reason::NO_JOB)),
                        Said::Open(reason) => {
                            sum.why_not.get_or_insert(reason);
                            break;
                        }
                        Said::Clean if lane.others_ran => {
                            return Ok(Taken::Unsure(reason::DOES_LESS));
                        }
                        Said::Clean => {}
                    }
                    if run.ran.end.lost.contains(&id) {
                        sum.why_not.get_or_insert(reason::LOST_PROCESS);
                    }
                    if !run.reached {
                        break;
                    }
                    with.push(Shown::of(&run.ran.end, false));
                    continue;
                }
                _ => break,
            };
            match more {
                Without::Pass(shown) => {
                    sum.others_ran |= shown.others_ran;
                    without.push(shown);
                }
                Without::Fail => break,
                Without::Stopped(signal) => return Ok(Taken::Unsure(reason::stopped(signal))),
            }
        }
        let answered: BTreeSet<usize> = before.difference(&left).copied().collect();
        sum.has_answer |= !answered.is_empty();
        sum.tests_run += self.known.count_of(&answered);
        sum.open.retain(|number| !answered.contains(number));
        Ok(Taken::All)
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

    /// Finds out which tests in these groups make another number of assertions in each run, once
    /// for the whole audit. False when other workers were busy, and then nobody knows.
    async fn look_at_numbers(
        &self,
        lane: &mut Lane<'a>,
        groups: &BTreeSet<usize>,
    ) -> Result<bool, Halt> {
        for groups in self.known.by_file(groups) {
            let tests = self.known.whole_files(&groups);
            let tests = tests.or_else(|| self.known.only(&groups));
            // How often each test had which number.
            let mut seen: BTreeMap<usize, Vec<BTreeMap<Option<u64>, usize>>> = BTreeMap::new();
            for &group in &groups {
                let count = self.known.count_of(&[group].into());
                seen.insert(group, vec![BTreeMap::new(); count]);
            }
            let others = |counts: &BTreeMap<Option<u64>, usize>| {
                counts.values().sum::<usize>() - counts.values().max().copied().unwrap_or(0)
            };
            let is_new = |counts: &BTreeMap<_, _>| others(counts) >= OTHER_NUMBERS;
            for run in 0..NUMBER_RUNS {
                let Some(tests) = &tests else { break };
                let is_done = |all: &Vec<BTreeMap<_, _>>| {
                    let is_same = all.iter().all(|counts| others(counts) == 0);
                    all.iter().any(is_new) || (run >= SAME_NUMBER_RUNS && is_same)
                };
                if seen.values().all(is_done) {
                    break;
                }
                let Without::Pass(shown) = self.run_without(lane, tests).await? else {
                    break;
                };
                if shown.others_ran {
                    return Ok(false);
                }
                for (&group, all) in &mut seen {
                    let now = self.known.in_run(group, &shown).unwrap_or_default();
                    for (counts, did) in all.iter_mut().zip(now) {
                        *counts.entry(did.assertions).or_default() += 1;
                    }
                }
            }
            let mut steady = self.steady.lock().unwrap();
            for (group, all) in seen {
                steady.set_is_new(group, all.iter().map(is_new).collect());
            }
        }
        Ok(true)
    }

    /// Does the first runs once more that have tests of the mutants which nothing noticed, now that
    /// nothing else runs. Adds to `doubts` what the runs without a mutant do not agree about. False
    /// when not all of it could be done.
    async fn look_again(&self, lane: &mut Lane<'a>, doubts: &mut Doubts) -> Result<bool, Failure> {
        // Those that rest on what the tests do without a mutant.
        let open_when = |is_open: &dyn Fn(&Outcome) -> bool| -> BTreeSet<u32> {
            let tally = self.tally.lock().unwrap();
            let ids = self.work.ctx.mutants.iter().map(|mutant| mutant.id);
            ids.filter(|&id| tally.get(id).is_some_and(is_open))
                .collect()
        };
        let is_unnoticed =
            |outcome: &Outcome| matches!(outcome, Outcome::Survived { .. }) || does_less(outcome);
        let open = open_when(&is_unnoticed);
        let mut not_repeated = BTreeSet::new();
        for tests in self.known.first_runs_of(&open) {
            if (self.steady.lock().unwrap()).is_repeated(&self.known, &tests) {
                continue;
            }
            let half = || self.work.bounds.left() / 2;
            let limit = lane.millis(&tests).map_or_else(half, trial::limit);
            // One that fails now does not keep the others from telling what they do.
            match lane.run_all(&tests, Source::Changed(None), limit).await {
                Ok((mut ran, _)) if matches!(ran.end.end, End::Finished { .. }) => {
                    let is_clean = ran.end.is_clean();
                    ran.end.accept_own();
                    let shown = self.learn(&tests, &ran, false);
                    if is_clean {
                        let passes = Arc::new(OnceCell::from(Without::Pass(shown)));
                        self.checks.lock().unwrap().insert(tests, passes);
                    }
                }
                Err(Halt::Failed(failure)) => return Err(failure),
                Ok(_) | Err(Halt::Memory | Halt::Deadline) => {
                    not_repeated.insert(tests);
                }
            }
        }
        let mut is_done = not_repeated.is_empty();
        let open =
            open_when(&|outcome| is_unnoticed(outcome) || matches!(outcome, Outcome::NotReached));
        let in_doubt = self.steady.lock().unwrap().in_doubt(&self.known, &open);
        match self.look_at_numbers(lane, &in_doubt).await {
            Err(Halt::Failed(failure)) => return Err(failure),
            looked => is_done &= looked.is_ok(),
        }
        let (unsteady, reached) = self.steady.lock().unwrap().unsteady(&self.known, &open);
        doubts.unsteady.extend(unsteady);
        doubts.reached.extend(reached);
        for group in self.known.skipped_in(&not_repeated) {
            doubts.skipped_once.extend(self.known.noticed_by(group));
        }
        Ok(is_done)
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
    Clean(Box<Run>),
    Open(&'static str),
}

/// How to run whole files, for all mutants.
struct WholeFiles<'t> {
    /// The files between which statics of the audited file can keep a value.
    keeping: Option<Tests>,
    /// The tests that do not do the same in every run without a mutant.
    unsteady: &'t BTreeSet<String>,
}

impl WholeFiles<'_> {
    /// Whether it is the work of a test that can do so without the mutant.
    fn is_unsteady(&self, outcome: &Outcome) -> bool {
        let Outcome::Killed { test } = outcome else {
            return false;
        };
        let method = test.split_once('#').map_or(&**test, |(method, _)| method);
        self.unsteady.contains(test) || self.unsteady.contains(method)
    }
}

/// What whole files say about a mutant that the tests which reached it do not notice.
enum Whole {
    /// They notice it, or nobody knows.
    Tested(Tested),
    /// They do not.
    Accepted {
        /// The files with a test that got to it.
        reached_in: BTreeSet<PathBuf>,
    },
    /// They do not, and a process reached it without having it on.
    Lost,
    /// They do not pass without it.
    Fails,
    NoMemory,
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

/// What came of looking for answers in a run that PHPUnit has accepted.
enum Taken {
    /// `Sum` has them.
    All,
    /// Nobody knows.
    Unsure(&'static str),
    /// The same tests ran again with the mutant, and now one of them has a defect.
    Defect(Box<Run>),
}

/// Why a test has not answered.
enum NoAnswer {
    /// It fails without the mutant too.
    Fails,
    /// It passes, and does less than in the first run.
    DoesLess,
}

/// What the runs of a mutant say together, while none has noticed it.
#[derive(Default)]
struct Sum {
    tests_run: usize,
    /// The groups that have not answered yet, of the tests that run now.
    open: BTreeSet<usize>,
    /// The tests of each run that PHPUnit has accepted.
    ran: Vec<Tests>,
    /// A test has answered.
    has_answer: bool,
    /// It was reached in a run that passed.
    reached: bool,
    /// Why it cannot be said that it has survived.
    why_not: Option<&'static str>,
    /// A test that reached it does not say whether it notices it.
    no_answer: Option<NoAnswer>,
    /// Other lanes were busy at the same time.
    others_ran: bool,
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
