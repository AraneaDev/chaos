//! Tests the mutants of a PHP file, each in new PHPUnit processes.
//!
//! - Runs without a mutant tell which tests reach which mutant.
//! - A mutant runs with the tests that reached it, up to the first defect: that is what makes
//!   PHPUnit itself not accept the run. One that was reached before the first test runs with all
//!   tests of that run.
//! - What notices a mutant is confirmed. It has to do so alone, and pass alone without the mutant.
//!   When it does not, it depends on other tests, and the next ones can still notice it. When none
//!   of these does, the tests that ran together count, if they pass without the mutant.
//! - Runs load compiled code when a trial shows that the tests do the same with it, see `compiled`.
//! - It has survived only when every test that has to run with it has given an answer, in a run that
//!   PHPUnit accepts. Each data set is a test. In that run it was not skipped or incomplete, unless
//!   it always is, it reached the mutant itself if it did so in the first run, and it made as many
//!   assertions. A test that does less than that has answered too when the mutant is the reason: it
//!   does the same as in the first run once the mutant is off, beside the same tests, and does less
//!   again once it is on. The number of assertions of a test that makes another one in each run says
//!   nothing.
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
//! - One mutant is tested at a time. A test can get its answer from what another one has started,
//!   such as a server, and with another mutant beside it that would hide what its own does.
//! - Each test that killed has to do so again with one or more of its mutants, see `repeat`.
//! - At the end the tests that killed run once more without a mutant. What went wrong since is the
//!   work of something outside of the project, and those mutants are tested again.

mod answers;
mod compiled;
mod doubts;
mod first_run;
mod known;
mod lane;
mod repeat;
mod steady;
mod unsure;
mod whole;

use crate::config::Settings;
use crate::find::Found;
use crate::left_out::LeftOutTests;
use crate::limits::Machine;
use crate::listen::Listen;
use crate::mutant::{Mutant, Outcome};
use crate::php::instrument::Instrumented;
use crate::php::runner::Runner;
use crate::process::Signal;
use crate::project::Project;
use crate::sandbox::Sandbox;
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::queue::Task;
use crate::schedule::repeats::Repeats;
use crate::schedule::{
    Failure, Results, Tally, reason, said_by_failing, stopped_later_note, why_one_worker,
};
use crate::select::Selection;
use answers::{NoAnswer, Sum, Taken};
use doubts::Doubts;
use first_run::{first_run, try_rest};
use known::{Defect, Known, Said, Shown, Tests};
use lane::{Lane, Ran};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use steady::Steady;
use tokio_util::sync::CancellationToken;
use unsure::{Found as FoundUnsure, Unsure};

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

/// What every step of the audit needs.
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
/// added to `notes`. No process that it has started is left when this returns, also when its future
/// is dropped. That can then take a moment.
pub async fn test_mutants(
    ctx: &Context<'_>,
    stop: CancellationToken,
    listen: impl Listen,
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    let work = Work {
        ctx,
        bounds: Bounds::new(ctx.deadline, ctx.machine, stop),
        stops: Mutex::default(),
    };
    let tally = Mutex::new(Tally::new(ctx.mutants.len(), listen));
    notes.extend(unusable_note(&ctx.selection.unusable, &ctx.project.root));
    let results = {
        let testing = audit(&work, &tally, notes);
        tokio::select! {
            biased;
            results = testing => results,
            () = work.bounds.watch.run() => unreachable!("it watches until it is dropped"),
        }
    };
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

async fn audit<'a, P: Listen>(
    work: &'a Work<'a>,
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
            fewer_workers_reason: why_one_worker(ctx.settings),
            ..Results::default()
        }));
    }

    let lane = &mut Lane::new(work, ctx.sandbox)?;
    let mut seen = first_run(work, lane, &written, notes).await?;
    if let Some(failure) = seen.failure.take()
        && seen.runs.is_empty()
    {
        return Err(failure);
    }
    tally.lock().unwrap().leave_out(&seen.left_out);
    let known = Known::new(&seen.runs, &seen.unusable());
    let tests_used = known.count();
    let round = Round::new(work, known, tally);
    let mut repeats = Repeats::default();
    let reached = round.known.reached();
    let not_reached = written.difference(&reached).copied();
    let not_reached = not_reached.filter(|&id| seen.unreached(id) == Outcome::NotReached);
    tally.lock().unwrap().unreached(not_reached);
    let tasks = written.intersection(&reached).map(|&id| Task::new(id));
    compiled::try_compiled(lane, &seen.runs, tasks.clone().count()).await?;
    let mut checked = round.test_all(lane, tasks.collect()).await?;
    seen.unreliable
        .append(&mut round.unreliable.lock().unwrap());

    let unreached: BTreeSet<u32> = written.difference(&reached).copied().collect();
    let runs = seen.runs.len();
    try_rest(work, lane, &mut seen, unreached.clone()).await?;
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
        checked &= round.test_all(lane, tasks.collect()).await?;
        for (id, before) in before {
            let now = tally.lock().unwrap().get(id).cloned();
            set(id, now.map_or(before.clone(), |now| both(before, now)));
        }
        seen.unreliable
            .append(&mut round.unreliable.lock().unwrap());
        last = Some(round);
    }
    tally.lock().unwrap().leave_out(&seen.left_out);
    for &id in unreached.difference(&reached) {
        set(id, seen.unreached(id));
    }
    // After the files that are tried last, which need the time more.
    let mut doubts = Doubts::default();
    let mut rounds: Vec<_> = [Some(round), last].into_iter().flatten().collect();
    for round in &rounds {
        checked &= round.look_again(lane, &mut doubts).await?;
    }
    let mut unsure = FoundUnsure::default();
    for round in &rounds {
        (round.look_at_kills(lane, &mut doubts, &mut unsure, &mut repeats)).await?;
    }
    // The others that are asked then can turn out to fail by themselves too.
    while !unsure.again.is_empty() {
        let (again, out) = (std::mem::take(&mut unsure.again), unsure.tests.len());
        let unusable = seen.unusable().into_iter().chain(unsure.tests.clone());
        let known = Known::new(&seen.runs, &unusable.collect());
        let others = Round::new(work, known, tally);
        let reached = others.known.reached();
        let tasks = again.intersection(&reached).map(|&id| Task::new(id));
        checked &= others.test_all(lane, tasks.collect()).await?;
        for &id in again.difference(&reached) {
            let reason = reason::UNRELIABLE;
            set(id, Outcome::NotMeasured { reason });
        }
        (others.look_at_kills(lane, &mut doubts, &mut unsure, &mut repeats)).await?;
        rounds.push(others);
        if unsure.tests.len() == out {
            break;
        }
    }
    checked &= !unsure.is_late;
    // This can take the longest, and only looks for more than is known already.
    let known = Known::new(&seen.runs, &seen.unusable());
    let whole = Round::after(rounds, known);
    unsure.tests.extend(doubts.unsteady.keys().cloned());
    let mut left = whole.try_whole_files(lane, &unsure.tests).await?;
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
    whole.name_those_without_answer(&doubts, &written);
    notes.extend(doubts.note());
    let has_left = !left.notes(&ctx.project.root).is_empty();
    // Those that PHPUnit stopped have a note of their own.
    let runs = seen.runs.iter().filter(|run| run.end.stopped_early);
    for file in runs.flat_map(|run| &run.files) {
        left.failing.remove(file);
    }
    notes.extend(std::mem::take(&mut seen.stopped));
    let mut notes_of_file = left.notes(&ctx.project.root);
    notes_of_file.extend(said_by_failing(&seen.why_broken));
    notes_of_file.extend(stopped_later_note(&work.stops.lock().unwrap()));
    let cut_short = seen.is_cut_short() && unreached.difference(&reached).next().is_some();
    Ok(finish(Results {
        tests_used,
        files_used: seen.files_used,
        files_left_out: selection.total().saturating_sub(seen.files_used),
        other_files_not_tried: seen.files_not_tried,
        no_test_loads_file: !seen.loaded && seen.knows_all() && seen.why_broken.is_empty(),
        still_running: seen.still_running,
        unreliable_tests: seen.unreliable.into_iter().collect(),
        failing_tests: seen.broken.into_iter().collect(),
        skips: seen.skips,
        partial: !checked || cut_short || has_left,
        has_other_reason: checked && !cut_short && has_left,
        workers: 1,
        fewer_workers_reason: why_one_worker(ctx.settings),
        notes_of_file,
        ..Results::default()
    }))
}

impl<P: Listen> Tally<P> {
    /// Whole files can still notice one that has survived.
    fn set_or_wait(&mut self, id: u32, outcome: Outcome) {
        match outcome {
            Outcome::Survived { .. } => self.set_for_now(id, outcome),
            _ => self.set(id, outcome),
        }
    }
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
        /// As `Defect::way`.
        way: String,
    },
    /// Something else can be the reason of what happened. It is tested again at the end, and when
    /// that is so already this is why it is not measured.
    Unsure(&'static str),
}

/// The state of testing the mutants.
struct Round<'a, P> {
    work: &'a Work<'a>,
    known: Known,
    /// Whether the tests do the same in every run without a mutant.
    steady: Mutex<Steady>,
    tally: &'a Mutex<Tally<P>>,
    /// How tests do without a mutant.
    checks: Mutex<HashMap<Tests, Without>>,
    /// The tests that have noticed a mutant.
    kills: Mutex<Vec<(Tests, Task)>>,
    /// Tests that fail alone, with a mutant and without it.
    unreliable: Mutex<BTreeSet<String>>,
    /// The tests of each run that PHPUnit has accepted, for the mutants that have survived.
    survived: Mutex<BTreeMap<u32, Vec<Tests>>>,
    unsure: Unsure,
}

impl<'a, P: Listen> Round<'a, P> {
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
            unsure: Unsure::default(),
        }
    }

    /// One that goes on with what these have found. `known` has the tests of all of them.
    fn after(rounds: Vec<Round<'a, P>>, known: Known) -> Round<'a, P> {
        let all = Round::new(rounds[0].work, known, rounds[0].tally);
        for round in rounds {
            // What failed runs again when it is asked for, since it can have failed only once.
            let checks = round.checks.into_inner().unwrap().into_iter();
            let mut kept = all.checks.lock().unwrap();
            kept.extend(checks.filter(|(_, without)| matches!(without, Without::Pass(_))));
            let mut survived = all.survived.lock().unwrap();
            for (id, ran) in round.survived.into_inner().unwrap() {
                survived.entry(id).or_default().extend(ran);
            }
            all.unsure.add(round.unsure);
        }
        all
    }

    fn set(&self, id: u32, outcome: Outcome) {
        self.tally.lock().unwrap().set_or_wait(id, outcome);
    }

    /// Tests all mutants. False when there was no time for the last check of what has noticed one.
    async fn test_all(&self, lane: &mut Lane<'a>, tasks: Vec<Task>) -> Result<bool, Failure> {
        let mut again = Vec::new();
        for task in tasks {
            match self.test(lane, &task, false).await {
                Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
                Ok(Tested::Killed { outcome, by, way }) => {
                    self.set(task.id, outcome);
                    self.unsure.is_caught(task.id, &by, way);
                    self.keep_time_for(lane, &by);
                    self.kills.lock().unwrap().push((by, task));
                }
                Ok(Tested::Unsure(_)) | Err(Halt::Memory) => again.push(task),
                Err(Halt::Deadline) => {
                    let reason = reason::TIME_UP;
                    self.set(task.id, Outcome::NotRun { reason });
                }
                Err(Halt::Failed(failure)) => return Err(failure),
            }
        }
        let checked = self.check_again(lane, &mut again).await?;
        again.sort_by_key(|task| task.id);
        for task in again {
            let outcome = self.last_try(lane, &task).await?;
            self.set(task.id, outcome);
        }
        Ok(checked)
    }

    /// The outcome of one that is tested again, with nothing that ran before trusted.
    async fn last_try(&self, lane: &mut Lane<'a>, task: &Task) -> Result<Outcome, Failure> {
        Ok(match self.test(lane, task, true).await {
            Ok(Tested::Outcome(outcome)) => outcome,
            Ok(Tested::Killed { outcome, by, way }) => {
                self.unsure.is_caught(task.id, &by, way);
                outcome
            }
            Ok(Tested::Unsure(reason)) => Outcome::NotMeasured { reason },
            Err(Halt::Memory) => Outcome::NotRun {
                reason: reason::NO_MEMORY,
            },
            Err(Halt::Deadline) => Outcome::NotRun {
                reason: reason::TIME_UP,
            },
            Err(Halt::Failed(failure)) => return Err(failure),
        })
    }

    /// Tests a mutant. With `fresh` nothing is taken from what tests did before without one.
    async fn test(&self, lane: &mut Lane<'a>, task: &Task, fresh: bool) -> Result<Tested, Halt> {
        self.tally.lock().unwrap().trying(task.id);
        let mut all = Vec::new();
        for tests in self.known.for_mutant(task.id) {
            all.extend(self.known.split(tests, &|tests| lane.fits(tests)));
        }
        let mut sum = Sum::default();
        for tests in all {
            if let Some(tested) = self.test_with(lane, task, tests, fresh, &mut sum).await? {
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
            Some(NoAnswer::DoesLess) if sum.reached => Tested::Outcome(Outcome::NotMeasured {
                reason: reason::DOES_LESS,
            }),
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
        fresh: bool,
        sum: &mut Sum,
    ) -> Result<Option<Tested>, Halt> {
        sum.open = self.known.numbers(&all);
        let mut left = Some(all.clone());
        // Something has failed that says nothing by itself.
        let mut in_doubt = false;
        // Tests that fail alone without the mutant too.
        let mut dependent: BTreeSet<String> = BTreeSet::new();
        // Tests that something went wrong in with the mutant.
        let mut failed: BTreeSet<String> = BTreeSet::new();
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
                    let taken = self.take_answers(lane, task, &tests, &run, sum);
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
            failed.extend(self.known.names_of(&suspects));
            let mut found = Some((defect.clone(), run.reached));
            if suspects != tests {
                let alone = match self.run(lane, task, &suspects).await? {
                    Ok(run) => run,
                    Err(reason) => return Ok(Some(Tested::Unsure(reason))),
                };
                found = match alone.said {
                    Said::Defect(defect) => Some((defect, alone.reached)),
                    Said::Clean => None,
                    Said::Open(reason) => {
                        sum.why_not.get_or_insert(reason);
                        None
                    }
                    Said::Nothing => return Ok(Some(Tested::Unsure(reason::NO_JOB))),
                };
            }
            if let Some((found, reached)) = found {
                match self.without(lane, &suspects, fresh).await? {
                    Without::Pass(_) if !reached => {
                        self.unsure.has_failed(task.id, failed);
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
            match self.with_and_without(lane, task, &all, fresh).await? {
                Together::Tested(tested) => return Ok(Some(tested)),
                Together::Clean(_) => {
                    // They failed with it before, and nothing explains that.
                    sum.why_not.get_or_insert(reason::FAILED_ONCE);
                    self.unsure.has_failed(task.id, failed);
                    return Ok(None);
                }
                Together::Open(reason) => {
                    sum.why_not.get_or_insert(reason);
                    return Ok(None);
                }
                Together::Fails => {}
            }
        }
        if let Some(tested) = self.in_other_ways(lane, task, &all, fresh, sum).await? {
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
            let mut left_out = LeftOutTests::default();
            for name in &failing {
                left_out.add(name, [task.id], false);
            }
            self.tally.lock().unwrap().leave_out(&left_out);
            let mut unreliable = self.unreliable.lock().unwrap();
            unreliable.extend(failing.into_iter().cloned());
        } else if !sum.open.is_empty() {
            sum.no_answer.get_or_insert(NoAnswer::DoesLess);
            let open = sum.open.iter().flat_map(|&n| self.known.names_in(n));
            self.unsure.does_less(task.id, open.collect());
        }
        Ok(None)
    }

    /// Tests that say something about the mutant only when they pass without it.
    async fn with_and_without(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        tests: &Tests,
        fresh: bool,
    ) -> Result<Together, Halt> {
        match self.without(lane, tests, fresh).await? {
            Without::Pass(_) => {}
            Without::Fail => return Ok(Together::Fails),
            Without::Stopped(signal) => {
                return Ok(Together::Tested(Tested::Unsure(reason::stopped(signal))));
            }
        }
        let run = match self.run(lane, task, tests).await? {
            Ok(run) => run,
            Err(reason) => return Ok(Together::Tested(Tested::Unsure(reason))),
        };
        Ok(match &run.said {
            Said::Defect(_) => Together::Tested(run.noticed_by(tests)),
            Said::Nothing => Together::Tested(Tested::Unsure(reason::NO_JOB)),
            Said::Clean => Together::Clean(Box::new(run)),
            Said::Open(reason) => Together::Open(reason),
        })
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
        if !fresh && let Some(known) = self.checks.lock().unwrap().get(tests) {
            return Ok(known.clone());
        }
        let without = self.run_without(lane, tests).await?;
        // One that was stopped from outside says nothing about the next mutant.
        if !fresh && !matches!(without, Without::Stopped(_)) {
            let mut checks = self.checks.lock().unwrap();
            checks.insert(tests.clone(), without.clone());
        }
        Ok(without)
    }

    async fn run_without(&self, lane: &mut Lane<'a>, tests: &Tests) -> Result<Without, Halt> {
        let ran = lane.run_known(tests, None).await?;
        Ok(match ran.stopped_by {
            Some(signal) => Without::Stopped(signal),
            None if ran.end.is_clean() => Without::Pass(self.learn(tests, &ran)),
            None => {
                let shown = Arc::new(Shown::of(&ran.end));
                (self.steady.lock().unwrap()).add_failed(&self.known, tests, &shown);
                let failed = ran.end.tests.iter().filter(|test| !test.passed);
                let names = failed.map(|test| test.method.as_ref().unwrap_or(&test.id).clone());
                self.unsure.fails_now(names.collect());
                Without::Fail
            }
        })
    }

    /// Whether tests that passed without a mutant do so now. Keeps the names of those that do not.
    fn passes_still(&self, without: &Without) -> bool {
        if matches!(without, Without::Fail) {
            self.unsure.failed_since();
        }
        matches!(without, Without::Pass(_))
    }

    /// Compares a run without a mutant with the ones before.
    fn learn(&self, tests: &Tests, ran: &Ran) -> Arc<Shown> {
        let shown = Arc::new(Shown::of(&ran.end));
        (self.steady.lock().unwrap()).add(&self.known, tests, &shown);
        shown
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
        again: &mut Vec<Task>,
    ) -> Result<bool, Failure> {
        let kills = std::mem::take(&mut *self.kills.lock().unwrap());
        self.work.bounds.keep_free(Duration::ZERO);
        let mut all_pass = true;
        for tests in joined(kills.iter().map(|(tests, _)| tests)) {
            for tests in self.known.split(tests, &|tests| lane.fits(tests)) {
                all_pass &= match self.run_without(lane, &tests).await {
                    Ok(without) => self.passes_still(&without),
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
                    Ok(without) => self.passes_still(&without),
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
                again.push(task);
            }
        }
        Ok(in_time)
    }
}

/// `by` has noticed a mutant.
fn killed(defect: &Defect, is_hang: bool, by: Tests) -> Tested {
    let outcome = noticed(defect, is_hang);
    let way = defect.way();
    Tested::Killed { outcome, by, way }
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
