//! Tests the changes of a Rust file. All of them are in one build, and each run turns one on.
//!
//! - Every test runs in a process of its own, first without a change. That tells what it reaches, how
//!   long it takes and how much memory it uses.
//! - A test that does not pass that way decides nothing. It is run on the file of the project too, to
//!   tell why: it needs its neighbours, it reads the source, or the project is broken.
//! - A change runs the tests that reached it, the quickest first, up to the first that notices it.
//!   That counts when the same test fails again with the change and passes without it. A test that
//!   fails without it decides nothing any more, and what it has proven before is judged again. One
//!   that fails once with a change and never without one is still good for the others, up to the third
//!   time. After three tests without a proof the change is not measured.
//! - A change has survived when each of these tests passed and reached it in that run.
//! - One change is tried at a time. Its tests run as in `cargo test`: one program after the other, and
//!   the tests of a program side by side. So no test ever runs beside itself or beside one with
//!   another change, and a pass is worth as much as there. The same goes for the first run and the
//!   last look, without a change.
//! - The first test that fails, or passes without coming to the change, stops the others, and runs
//!   again with nothing beside it. One that failed has to fail once more then and pass without the
//!   change. When it passes instead, it has failed once: that is a doubt, not a pass, because
//!   `cargo test` would have shown it. One that gives no result says nothing about the change.
//! - The test that caught the change before runs first, by itself, when it comes to this one too. That
//!   only saves time: when it passes, it runs again beside the others.
//! - The tests of the survivors run once more without a change, see `whole`. One that does something
//!   else now says nothing about a survivor.
//! - When the file can keep something in the process, each survivor runs once with the whole programs
//!   of its tests, because a test can see what another has left behind. When only another file can, a
//!   note says so. See `kept`.
//! - The doc tests come last, and only for changes that no other test has noticed. See `doc_tests`.
//! - A process that was not told which change is on writes down what it reaches. Such a change is not
//!   measured, unless a test noticed it.
//! - All lanes use one copy of the project, and one folder of cargo for what the tests write. When the
//!   tests change one of them there is one lane, and both are put back before each run.

mod doc_tests;
mod first_run;
mod judge;
mod lane;
mod whole;

use super::build::{
    BuildContext, BuildError, BuildFolder, Built, DOES_NOT_COMPILE, build, build_original,
    target_of_build,
};
use super::cargo::{Program, Workspace};
use super::helper;
use super::kept::first_that_keeps;
use super::session::make_lost_file;
use crate::config::Settings;
use crate::find::Found;
use crate::limits::{Machine, worker_count};
use crate::listen::Listen;
use crate::mutant::{Mutant, Outcome};
use crate::process::Signal;
use crate::project::Project;
use crate::sandbox::{CopyStates, PutBackError, Sandbox};
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::{Failure, OfRust, Results, Tally, reason, stopped_later_note};
use doc_tests::{look_for_doc_tests, try_doc_tests};
use first_run::{LeftOut, Seen, first_run, list};
use judge::Judge;
use lane::Lane;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use tokio_util::sync::CancellationToken;
use whole::{Left, these};

/// Why there were not as many workers as the user allows. The report says "Ran on 2 workers of at
/// most 4: " before it.
const NO_ROOM: &str =
    "there is not enough memory free or allowed for more, or there are not enough cores";
const FEW_TESTS: &str = "no test program has more tests";

/// What a test is taken to need before the first one has run.
const USUAL_PEAK: u64 = 64 * 1024 * 1024;

const NOT_ALL_RAN: &str =
    "there was no time to run every test, and one of the others can notice it";

/// The reasons that only this module gives. Time, memory or another try can change each of them.
#[cfg(test)]
pub(crate) const OF_THIS_RUN: [&str; 2] = [NOT_ALL_RAN, doc_tests::NOT_KNOWN];

/// Everything that is known before the build.
pub struct Context<'a> {
    pub project: &'a Project,
    pub workspace: &'a Workspace,
    pub sandbox: &'a Sandbox,
    /// The audited file as it is in the project.
    pub source: &'a str,
    /// What was found in `source`. Every change in it gets a switch.
    pub found: &'a Found,
    /// The changes to test. Nothing is said about the others.
    pub mutants: &'a [Mutant],
    /// Changes that need no test as long as the build can hold another one, by the number of that
    /// one. They have a switch already, so that testing them after all costs no build.
    pub covered: &'a [(u32, u32)],
    pub settings: &'a Settings,
    /// When the whole audit must be over.
    pub deadline: Instant,
    /// Asked for often. `Machine::now`, except in tests.
    pub machine: &'a (dyn Fn() -> Machine + Sync),
    /// A number of this audit, at least 1.
    pub token: u32,
    pub folder: &'a BuildFolder,
}

/// What every lane needs.
struct Work<'a> {
    ctx: &'a Context<'a>,
    bounds: Bounds<'a>,
    helper: OnceLock<PathBuf>,
    /// The changes to test, which are known after the build.
    to_test: OnceLock<BTreeSet<u32>>,
    /// Of the file with the changes in it, after the build.
    programs: OnceLock<Vec<Program>>,
    /// The doc tests, each a program. Their numbers go on where those of `programs` end.
    doc_tests: OnceLock<Vec<Program>>,
    /// That file.
    changed: OnceLock<String>,
    /// The signals that have stopped a run which then ran again, and how often each did. Not those
    /// that a change has sent to its own process.
    stops: Mutex<Vec<(Signal, usize)>>,
    /// What processes reached that were not told which change is on.
    lost: Mutex<BTreeSet<u32>>,
    /// The copy is put back before each run. Then there is only one lane.
    puts_back: AtomicBool,
}

impl Work<'_> {
    fn to_test(&self) -> impl Iterator<Item = u32> {
        self.to_test.get().into_iter().flatten().copied()
    }

    fn programs(&self) -> &[Program] {
        self.programs.get().map_or(&[], Vec::as_slice)
    }

    fn program(&self, number: usize) -> &Program {
        let programs = self.programs();
        let doc_test =
            || &self.doc_tests.get().map_or(&[][..], Vec::as_slice)[number - programs.len()];
        programs.get(number).unwrap_or_else(doc_test)
    }

    fn note_stop(&self, signal: Signal) {
        let mut all = self.stops.lock().unwrap();
        match all.iter_mut().find(|(other, _)| *other == signal) {
            Some((_, count)) => *count += 1,
            None => all.push((signal, 1)),
        }
    }

    fn note_lost(&self, lost: &BTreeSet<u32>) {
        self.lost.lock().unwrap().extend(lost);
    }

    fn build_context(&self) -> BuildContext<'_> {
        let ctx = self.ctx;
        BuildContext {
            workspace: ctx.workspace,
            sandbox: ctx.sandbox,
            file: &ctx.project.file,
            source: ctx.source,
            found: ctx.found,
            token: ctx.token,
            folder: ctx.folder,
            helper: self.helper.get().map_or(Path::new(""), PathBuf::as_path),
            bounds: &self.bounds,
            settings: ctx.settings,
        }
    }

    /// Something with the copy, which can take a moment.
    async fn copy<T: Send + 'static>(
        &self,
        work: impl FnOnce(&CopyStates) -> Result<T, PutBackError> + Send + 'static,
    ) -> Result<T, Failure> {
        let states = self.ctx.sandbox.states();
        let done = tokio::task::spawn_blocking(move || work(&states)).await;
        let done = done.map_err(|error| Failure::Runner {
            text: format!("Chaos could not look at its copy of the project: {error}"),
        })?;
        Ok(done?)
    }

    /// Why the copy has to be put back before each run, if the tests have changed it.
    async fn has_changed(&self) -> Result<Option<&'static str>, Failure> {
        // A path in the copy is relative.
        let why = |place: PathBuf| match place.is_absolute() {
            true => first_run::TESTS_WRITE_BESIDE,
            false => first_run::TESTS_WRITE,
        };
        Ok(self.copy(CopyStates::changed).await?.map(why))
    }

    /// Takes the copy as it is now for how each run finds it, with the folders that cargo has made
    /// for the tests, `CARGO_TARGET_TMPDIR`.
    async fn note_loaded(&self) -> Result<(), Failure> {
        let folders = self.ctx.folder.of_tests();
        self.copy(move |states| states.note_loaded_with(&folders))
            .await
    }

    async fn before_a_run(&self) -> Result<(), Failure> {
        if self.puts_back.load(Ordering::Relaxed) {
            self.copy(CopyStates::put_back_loaded).await?;
        }
        Ok(())
    }

    async fn put_back_from_now_on(&self) -> Result<(), Failure> {
        self.puts_back.store(true, Ordering::Relaxed);
        self.copy(CopyStates::put_back_loaded).await
    }

    /// Builds the file of the project, beside the programs with the changes.
    async fn original_programs(&self) -> Result<Vec<Program>, Failure> {
        self.copy(CopyStates::put_back_loaded).await?;
        let programs = build_original(&self.build_context()).await;
        // It has written the file anew.
        self.note_loaded().await?;
        programs.map_err(failure)
    }

    /// Puts the file of the project in the copy, or the one with the changes. A test can read it.
    async fn use_original(&self, is_original: bool) -> Result<(), Failure> {
        let ctx = self.ctx;
        self.copy(CopyStates::put_back_loaded).await?;
        let changed = self.changed.get().map_or(ctx.source, String::as_str);
        let text = if is_original { ctx.source } else { changed };
        let put = ctx.sandbox.replace_file(&ctx.project.file, text);
        put.map_err(|error| Failure::CannotPutBack {
            text: error.to_string(),
        })?;
        self.note_loaded().await
    }
}

/// Whether the build has proven that a change cannot be made. Every other reason, of the build or of
/// `instrument`, means that the change is not measured. So does one that is not known here.
fn is_invalid(reason: &str) -> bool {
    reason == DOES_NOT_COMPILE
}

fn failure(error: BuildError) -> Failure {
    match error {
        BuildError::Halt(Halt::Failed(failure)) => failure,
        BuildError::DoesNotBuild { .. } => Failure::DoesNotBuild {
            text: error.to_string(),
        },
        error => Failure::Runner {
            text: error.to_string(),
        },
    }
}

fn too_slow() -> Failure {
    Failure::Runner {
        text: "The tests take too long for the time limit. Set a higher `time_limit` in chaos.toml"
            .to_string(),
    }
}

/// Builds the project with all changes and tests those of the context. What a person should know
/// about the tests is added to `notes`. No process that it has started is left when this returns,
/// also when its future is dropped. That can then take a moment.
pub async fn test_mutants(
    ctx: &Context<'_>,
    stop: CancellationToken,
    listen: impl Listen,
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    let work = Work {
        ctx,
        bounds: Bounds::new(ctx.deadline, ctx.machine, stop),
        helper: OnceLock::new(),
        to_test: OnceLock::new(),
        programs: OnceLock::new(),
        doc_tests: OnceLock::new(),
        changed: OnceLock::new(),
        stops: Mutex::default(),
        lost: Mutex::default(),
        puts_back: AtomicBool::new(false),
    };
    let tally = Mutex::new(Tally::new(ctx.mutants.len(), listen));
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

async fn build_all(work: &Work<'_>) -> Result<Built, Failure> {
    let ctx = work.ctx;
    let failed = |text: String| Failure::Runner { text };
    let runtime = ctx.sandbox.runtime_dir();
    let last = ctx.found.mutants.iter().map(|m| m.id).max().unwrap_or(0);
    let lost = make_lost_file(runtime, last)
        .map_err(|error| failed(format!("Chaos could not prepare the audit: {error}")))?;
    let target = target_of_build(ctx.workspace);
    let helper = helper::compile(&ctx.workspace.toolchain, target.as_deref(), runtime, &lost).await;
    let _ = (work.helper).set(helper.map_err(|error| failed(error.to_string()))?);
    build(&work.build_context()).await.map_err(failure)
}

async fn audit<'a, P: Listen>(
    work: &'a Work<'a>,
    tally: &'a Mutex<Tally<P>>,
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    let ctx = work.ctx;
    let set = |id, outcome| tally.lock().unwrap().set(id, outcome);
    let began = Instant::now();
    let mut built = build_all(work).await?;
    let _ = work.programs.set(std::mem::take(&mut built.programs));
    let _ = work.changed.set(built.instrumented.source.clone());
    work.note_loaded().await?;
    if !built.not_built.is_empty() {
        notes.push(format!(
            "The tests of {} did not run, because a feature that they need is off. `cargo test` \
             passes them over too. Turn it on with `features` in chaos.toml.",
            built.not_built.join(", ")
        ));
    }
    let mut rust = OfRust {
        programs: work.programs().iter().map(|p| p.target.clone()).collect(),
        building: began.elapsed(),
        ..OfRust::default()
    };

    let left_out = || built.left_out.iter().chain(&built.instrumented.left_out);
    let gone: BTreeSet<u32> = left_out().map(|l| l.id).collect();
    let mut open: BTreeSet<u32> = ctx.mutants.iter().map(|m| m.id).collect();
    let covered = ctx.covered.iter().filter(|(_, by)| gone.contains(by));
    open.extend(covered.map(|(id, _)| id));
    tally.lock().unwrap().grow(open.len());
    let _ = work.to_test.set(open.clone());
    for left_out in left_out() {
        if open.remove(&left_out.id) {
            let reason = left_out.reason;
            set(left_out.id, Outcome::NotMeasured { reason });
            if is_invalid(reason) {
                rust.left_out.push(left_out.clone());
            }
        }
    }
    rust.not_compiled = std::mem::take(&mut built.left_out);
    let finish = |results: Results, rust: OfRust| {
        let outcomes = tally.lock().unwrap().take();
        let not_run = |outcome: &Outcome| matches!(outcome, Outcome::NotRun { .. });
        Results {
            partial: results.partial || outcomes.values().any(not_run),
            outcomes,
            files_used: rust.programs.len(),
            of_rust: Some(rust),
            ..results
        }
    };
    if open.is_empty() || work.bounds.left().is_zero() {
        for &id in &open {
            let reason = reason::TIME_UP;
            set(id, Outcome::NotRun { reason });
        }
        let results = Results {
            workers: 1,
            ..Results::default()
        };
        return Ok(finish(results, rust));
    }

    let began = Instant::now();
    let before = work.bounds.watch.machine();
    let count = worker_count(&before, USUAL_PEAK, ctx.settings);
    let mut lanes: Vec<Lane> = (0..count).map(|number| Lane::new(work, number)).collect();
    let tests = list(work, &lanes[0]).await?;
    let mut seen = first_run(work, &mut lanes, tests, notes).await?;
    let failure = seen.failure.take();
    rust.first_run = began.elapsed();
    rust.tests_run = seen.known.len() + seen.left_out.len();

    let began = Instant::now();
    if seen.one_lane.is_some() {
        lanes.truncate(1);
    } else {
        let peak = work.bounds.watch.peak().max(USUAL_PEAK);
        lanes.truncate(worker_count(&before, peak, ctx.settings));
    }
    let mut fitting = lanes.len();
    // Only the tests of one program run side by side, so more lanes than that have nothing to do.
    lanes.truncate(seen.most_in_a_program().max(1));
    let mut one_lane = seen.one_lane;
    tally.lock().unwrap().leave_out(&seen.left_out_tests());
    let reached = seen.reached();
    for &id in open.difference(&reached) {
        set(
            id,
            match seen.why_unreached(id) {
                Some(reason) => Outcome::NotMeasured { reason },
                None => Outcome::NotReached,
            },
        );
    }
    let ids: Vec<u32> = open.intersection(&reached).copied().collect();
    let has_statics = built.instrumented.has_statics;
    let there = look_for_doc_tests(work, &built.instrumented).await?;
    if there == doc_tests::Known::None
        && let Some(failure) = failure
    {
        return Err(failure);
    }
    let (round, left, why) = judge(work, &seen, tally, &mut lanes, ids, has_statics).await?;
    if let Some(why) = why {
        one_lane = Some(why);
        fitting = 1;
    }
    let later = round.unreliable_tests();
    tally.lock().unwrap().leave_out(&later);
    let doubt_note = round.doubt_note();
    say_less(work, &seen, &round);
    let doc_tests = try_doc_tests(work, &built.instrumented, tally, fitting, there).await?;
    if doc_tests.used == 0
        && let Some(failure) = failure
    {
        return Err(failure);
    }
    tally.lock().unwrap().settle_all();
    rust.changes = began.elapsed();
    rust.doc_tests = doc_tests.run;
    rust.do_doc_tests_fail = doc_tests.do_some_fail;

    // All doc tests count as one program.
    let most_tests = seen.most_in_a_program().max(doc_tests.run).max(1);
    let workers = fitting.min(most_tests);
    let mut notes_of_file = left.notes();
    let is_whole = notes_of_file.is_empty() && !doc_tests.is_partial;
    let is_cut_short = !seen.not_run.is_empty();
    let is_late = left.is_late || doc_tests.is_late || is_cut_short;
    notes.extend(doc_tests.notes);
    notes_of_file.extend(doc_tests.notes_of_file);
    notes_of_file.extend(doubt_note);
    if !has_statics {
        notes_of_file.extend(kept_elsewhere(work, round.with_neighbours()).await?);
    }
    notes_of_file.extend(stopped_later_note(&work.stops.lock().unwrap()));
    let mut unreliable: BTreeSet<usize> = round.unreliable.lock().unwrap().clone();
    let left_out = seen.left_out.iter();
    // The others have a note of their own.
    let has_own = |why: &LeftOut| matches!(why, LeftOut::SeesSwitches | LeftOut::Fails);
    let of_first = left_out.clone().filter(|(_, (why, _))| !has_own(why));
    unreliable.extend(of_first.map(|(&test, _)| test));
    let mut unreliable = seen.names(unreliable.into_iter());
    let failing = left_out.filter(|(_, (why, _))| *why == LeftOut::Fails);
    unreliable.extend(doc_tests.unreliable);
    let results = Results {
        tests_used: seen.known.len() + doc_tests.used,
        unreliable_tests: unreliable,
        failing_tests: seen.names(failing.map(|(&test, _)| test)),
        skips: seen.skips.clone(),
        no_test_loads_file: seen.reached().is_empty()
            && !doc_tests.has_reached
            && seen.left_out.is_empty()
            && work.lost.lock().unwrap().is_empty()
            && !is_cut_short,
        still_running: seen
            .still_running
            .map(|test| seen.tests[test].shown.clone()),
        partial: is_late || !is_whole,
        has_other_reason: !is_late && !is_whole,
        notes_of_file,
        workers,
        one_worker_reason: one_lane.filter(|_| ctx.settings.workers != Some(1)),
        // No time is weighed here: the lanes work on one change together, so what fits is used.
        fewer_workers_reason: Some(if workers < fitting {
            FEW_TESTS
        } else {
            NO_ROOM
        }),
        ..Results::default()
    };
    Ok(finish(results, rust))
}

/// Judges these changes, and once more from the start when a test has written in the copy with a
/// change on. Then there is one lane left, and the reason is given back.
async fn judge<'a, P: Listen>(
    work: &'a Work<'a>,
    seen: &'a Seen,
    tally: &'a Mutex<Tally<P>>,
    lanes: &mut Vec<Lane<'a>>,
    ids: Vec<u32>,
    has_statics: bool,
) -> Result<(Judge<'a, P>, Left, Option<&'static str>), Failure> {
    let round = Judge::new(work, seen, tally);
    let left = round.judge(lanes, ids.clone(), has_statics).await?;
    if work.puts_back.load(Ordering::Relaxed) {
        return Ok((round, left, None));
    }
    let Some(why) = work.has_changed().await? else {
        return Ok((round, left, None));
    };
    // A test only does this with a change on, and any other can have seen it. That can also be why
    // a test failed, so nothing that was found so far counts.
    work.put_back_from_now_on().await?;
    lanes.truncate(1);
    // The same goes for what tests that need their neighbours have answered.
    tally.lock().unwrap().leave_out(&seen.left_out_tests());
    for id in seen.only_left_out(work.to_test()) {
        let reason = reason::UNRELIABLE;
        tally
            .lock()
            .unwrap()
            .set(id, Outcome::NotMeasured { reason });
    }
    let round = Judge::new(work, seen, tally);
    let left = round.judge(lanes, ids, has_statics).await?;
    Ok((round, left, Some(why)))
}

/// Tells that another file can keep something from one test to the next. Whole programs with each
/// survivor can take longer than the rest of the audit, so that only happens for the audited file.
async fn kept_elsewhere(work: &Work<'_>, survivors: usize) -> Result<Option<String>, Failure> {
    if survivors == 0 {
        return Ok(None);
    }
    let workspace = work.ctx.workspace;
    let mut folders = vec![workspace.folder.clone()];
    folders.extend(workspace.members.iter().cloned());
    let found = tokio::task::spawn_blocking(move || first_that_keeps(&folders)).await;
    let found = found.map_err(|error| Failure::Runner {
        text: format!("Chaos could not look through the sources: {error}"),
    })?;
    Ok(found.map(|file| {
        let shown = file.strip_prefix(&workspace.root).unwrap_or(&file);
        format!(
            "{} not tried with all tests in one process. {} can keep something from one test to \
             the next, so `cargo test` may still notice {}.",
            these(survivors),
            shown.display(),
            if survivors == 1 { "it" } else { "them" }
        )
    }))
}

/// Takes back what the tests cannot prove: a survivor, or a change that no test seems to reach.
/// When that is because of a test, the change is a possible weak spot, with the names of these tests.
fn say_less<P: Listen>(work: &Work<'_>, seen: &Seen, round: &Judge<'_, P>) {
    let lost = work.lost.lock().unwrap().clone();
    let odd = round.odd_tests();
    for id in work.to_test() {
        let (outcome, is_open) = {
            let tally = round.tally.lock().unwrap();
            (tally.get(id).cloned(), tally.is_reached_by_left_out(id))
        };
        let why = match outcome {
            Some(Outcome::NotMeasured { reason }) if reason::is_of_a_test(reason) => Some(reason),
            Some(Outcome::Survived { .. } | Outcome::NotReached) => None,
            _ => continue,
        };
        if why.is_none() && lost.contains(&id) {
            let reason = reason::LOST_PROCESS;
            round.set(id, Outcome::NotMeasured { reason });
            continue;
        }
        let has_survived = matches!(outcome, Some(Outcome::Survived { .. }));
        let reaching: BTreeSet<usize> = seen.reaching(id).into_iter().collect();
        let mut tests: BTreeSet<usize> = odd.get(&id).cloned().unwrap_or_default();
        let has_others = match why {
            Some(reason::UNRELIABLE) => false,
            Some(reason::ALSO_UNRELIABLE) => true,
            Some(_) if tests.is_empty() => {
                tests.extend(&reaching);
                false
            }
            _ => !reaching.is_subset(&tests),
        };
        if !tests.is_empty() {
            let names = seen.names(tests.into_iter()).into_iter().collect();
            let mut tally = round.tally.lock().unwrap();
            tally.no_answer(id, &names, has_others);
        } else if has_survived && is_open {
            let reason = reason::ALSO_UNRELIABLE;
            round.set(id, Outcome::NotMeasured { reason });
        } else if has_survived && !seen.not_run.is_empty() {
            let reason = NOT_ALL_RAN;
            round.set(id, Outcome::NotMeasured { reason });
        }
    }
}
