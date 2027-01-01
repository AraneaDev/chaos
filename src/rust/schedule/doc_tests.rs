//! The doc tests, after all other tests and only for the changes that none of those has noticed.
//!
//! Each doc test is a program of its own here, see `build::doc_tests`, so they are judged as any
//! other test: a kill needs a second failure and a pass without the change, with nothing beside it.
//! What is different:
//!
//! - One that fails without a change does not stop the audit. When it also fails on the file of the
//!   project it is named and decides nothing: `cargo test` learns nothing from it either. When it
//!   passes there it could have noticed a change, so what it reaches is not measured.
//! - A pass takes nothing back. A change that the other tests could not measure stays that way.
//! - Without time for all of them, or when they cannot be built, one of them could have noticed what
//!   seems to survive. That is not measured then.

use super::first_run::{LeftOut, Pass, Seen, Test, known, run_all};
use super::lane::{Lane, Said};
use super::{NOT_ALL_RAN, Work, judge, say_less};
use crate::left_out::LeftOutTests;
use crate::listen::Listen;
use crate::mutant::Outcome;
use crate::rust::build::{BuildError, Examples, doc_tests, fail_without_changes, has_doc_tests};
use crate::rust::build::{run_without_changes, shows_example, without_const};
use crate::rust::instrument::Instrumented;
use crate::rust::kept::first_with;
use crate::rust::session::End;
use crate::sandbox::CopyStates;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, Progress, Tally, reason};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(super) const NOT_KNOWN: &str = "there was no time to find out whether a doc test can notice it";
/// For those that have no name, or of which nobody knows which one it is.
const A_DOC_TEST: &str = "a doc test";

/// What the report needs of them.
#[derive(Debug, Default)]
pub struct DocTestsRun {
    pub run: usize,
    /// Those that decided about changes.
    pub used: usize,
    pub has_reached: bool,
    /// About the doc tests themselves.
    pub notes: Vec<String>,
    /// About the changes that were tried with them.
    pub notes_of_file: Vec<String>,
    /// Failed or changed their minds without a change, and have no note.
    pub unreliable: Vec<String>,
    pub is_partial: bool,
    /// It is partial because the time was up.
    pub is_late: bool,
    /// Also on the file of the project, or none can be built there.
    pub do_some_fail: bool,
}

/// Whether the package has doc tests that run.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Known {
    Some,
    /// Only some that can notice a change in a `const` function, while they compile.
    OnlyCompiled,
    None,
    /// Or not looked at, because it seems to have them.
    Unknown,
}

/// Looks for doc tests before the changes are judged, because there can be no time for that later.
/// When the sources show examples, that would take as long as building them, and is left out.
pub async fn look_for_doc_tests(work: &Work<'_>, built: &Instrumented) -> Result<Known, Failure> {
    let workspace = work.ctx.workspace;
    if !workspace.chosen.iter().any(|target| target.doctest) {
        return Ok(Known::None);
    }
    let folders = vec![workspace.folder.clone()];
    let shown = tokio::task::spawn_blocking(move || first_with(&folders, shows_example)).await;
    if !matches!(shown, Ok(None)) {
        return Ok(Known::Unknown);
    }
    work.copy(CopyStates::put_back_loaded).await?;
    let end = Instant::now() + work.bounds.left() / 10;
    let found = has_doc_tests(&work.build_context(), built, end).await;
    // As in `try_doc_tests`.
    work.note_loaded().await?;
    Ok(match unless_stopped(found)? {
        Ok(Examples::Run) => Known::Some,
        Ok(Examples::OnlyCompile) => Known::OnlyCompiled,
        Ok(Examples::None) => Known::None,
        Err(_) => Known::Unknown,
    })
}

/// Who listens to the audit hears which change the doc tests run with. Their outcomes come later,
/// with what the other tests said.
struct Tries<'a, P>(&'a Mutex<Tally<P>>);

impl<P: Listen> Listen for Tries<'_, P> {
    fn progress(&self, _: Progress) {}

    fn trying(&self, id: u32) {
        self.0.lock().unwrap().trying(id);
    }
}

/// By package and name, as the build knows them.
type Names = BTreeSet<(String, String)>;

pub async fn try_doc_tests<P: Listen>(
    work: &Work<'_>,
    built: &Instrumented,
    tally: &Mutex<Tally<P>>,
    workers: usize,
    there: Known,
) -> Result<DocTestsRun, Failure> {
    let mut done = DocTestsRun::default();
    let is_open = |id: &u32| {
        let tally = tally.lock().unwrap();
        !matches!(
            tally.get(*id),
            None | Some(Outcome::Killed { .. } | Outcome::TimedOut)
        )
    };
    let all = work.to_test().filter(is_open);
    let mut open: BTreeSet<u32> = all
        .filter(|id| built.switched.binary_search(id).is_ok())
        .collect();
    if there == Known::OnlyCompiled {
        let inside = without_const(built);
        open.retain(|id| inside.contains(id));
    }
    if open.is_empty() || there == Known::None {
        return Ok(done);
    }
    if work.bounds.left().is_zero() {
        done.too_late(tally, &open, there);
        return Ok(done);
    }

    work.copy(CopyStates::put_back_loaded).await?;
    let end = Instant::now() + work.bounds.left() / 2;
    let made = doc_tests(&work.build_context(), built, end).await;
    // Cargo can have made a folder for the tests, and the file can be written anew.
    work.note_loaded().await?;
    let made = match unless_stopped(made)? {
        Ok(made) => made,
        Err(BuildError::TooSlow) => {
            done.too_late(tally, &open, there);
            return Ok(done);
        }
        Err(BuildError::NoMemory) => {
            not_measured(tally, &open, reason::NO_MEMORY);
            done.without("there was not enough memory to build them.");
            return Ok(done);
        }
        Err(error) => {
            if does_run_without(work).await? {
                can_notice(tally, &open, [A_DOC_TEST]);
                done.without(&format!("Chaos could not build them:\n{error}"));
            } else {
                done.do_some_fail = true;
                let mut left_out = LeftOutTests::default();
                left_out.add(A_DOC_TEST, [], true);
                tally.lock().unwrap().leave_out(&left_out);
                done.notes.push(format!(
                    "The doc tests of this package cannot be built, also without a change:\n{error}"
                ));
            }
            return Ok(done);
        }
    };

    let first = work.programs().len();
    let packages: BTreeSet<&String> = made.ready.iter().map(|test| &test.package).collect();
    let tests = made.ready.iter().enumerate().map(|(number, test)| {
        let name = test.program.target.clone();
        Test {
            program: first + number,
            shown: match packages.len() {
                1 => name.clone(),
                _ => format!("{name} ({})", test.package),
            },
            name,
        }
    });
    let tests: Vec<Test> = tests.collect();
    let programs = made.ready.iter().map(|test| test.program.clone());
    let _ = work.doc_tests.set(programs.collect());
    let mut lanes: Vec<Lane> = (0..workers).map(|number| Lane::new(work, number)).collect();
    let pass = match first_pass(work, &mut lanes, &tests).await {
        Err(Failure::NotEnoughMemory { .. }) => {
            not_measured(tally, &open, reason::NO_MEMORY);
            done.without("there was not enough memory to run them.");
            return Ok(done);
        }
        pass => pass?,
    };
    let mut seen = Seen {
        known: known(work, pass.passed),
        not_run: pass.not_run,
        still_running: pass.still_running,
        ..Seen::default()
    };
    let mut failing: BTreeMap<usize, BTreeSet<u32>> = BTreeMap::new();
    for (test, (end, _)) in pass.failed {
        let limit = lanes[0].half();
        let again = match lanes[0].run_one(&tests[test], None, None, limit).await {
            Ok(again) => Some(again),
            Err(Halt::Failed(failure)) => return Err(failure),
            Err(Halt::Deadline | Halt::Memory) => None,
        };
        let mut reached = end.reached;
        let said = again.as_ref().map(|again| again.said());
        reached.extend(again.into_iter().flat_map(|again| again.end.reached));
        if said == Some(Said::Fails) && !matches!(end.end, End::Unclear) {
            failing.insert(test, reached);
        } else {
            if said != Some(Said::Passes) {
                seen.unfinished.insert(test);
            }
            seen.left_out.insert(test, (LeftOut::Unsteady, reached));
        }
    }

    // Which of those that do not work also fail on the file of the project.
    let name = |test: usize| {
        let test = &made.ready[test];
        (test.package.clone(), test.program.target.clone())
    };
    let mut unusable = made.not_ready.clone();
    unusable.extend(failing.keys().map(|&test| name(test)));
    let suspects = unusable.union(&made.not_compiled).cloned().collect();
    let (broken, mixed) = broken(work, &suspects).await?;
    let mut left_out = LeftOutTests::default();
    for (test, reached) in failing {
        if broken.contains(&name(test)) {
            left_out.add(&tests[test].shown, reached, true);
        } else {
            seen.unfinished.insert(test);
            seen.left_out.insert(test, (LeftOut::SeesSwitches, reached));
        }
    }
    let sees_constants = made.sees_constants || !made.not_compiled.is_subset(&broken);
    let mixed: Names = mixed.intersection(&unusable).cloned().collect();
    let sees = unusable
        .iter()
        .filter(|it| !broken.contains(it) && !mixed.contains(it));
    let sees: Names = sees.cloned().collect();
    seen.tests = tests;
    for (_, doc_test) in made.not_ready.union(&made.not_compiled) {
        if broken.iter().any(|(_, it)| it == doc_test) {
            left_out.add(doc_test, [], true);
        }
    }
    left_out.extend(&seen.left_out_tests());

    let own = Mutex::new(Tally::new(open.len(), Tries(tally)));
    own.lock().unwrap().leave_out(&seen.left_out_tests());
    let reached = seen.reached();
    for &id in open.difference(&reached) {
        let has_survived = matches!(
            tally.lock().unwrap().get(id),
            Some(Outcome::Survived { .. })
        );
        let outcome = match seen.why_unreached(id) {
            None => Outcome::NotReached,
            // The others have reached it, so that says nothing.
            Some(reason::UNFINISHED) if has_survived => Outcome::NotReached,
            Some(reason::RINGS_LEFT_OUT) if has_survived => Outcome::NotMeasured {
                reason: NOT_ALL_RAN,
            },
            Some(reason) => Outcome::NotMeasured { reason },
        };
        own.lock().unwrap().set(id, outcome);
    }
    let ids = open.intersection(&reached).copied().collect();
    let (round, left, _) = judge(work, &seen, &own, &mut lanes, ids, false).await?;
    let doubt_note = round.doubt_note();
    say_less(work, &seen, &round);

    left_out.extend(&round.unreliable_tests());
    left_out.extend(own.lock().unwrap().left_out());
    tally.lock().unwrap().leave_out(&left_out);
    let mut late = 0;
    for (id, outcome) in own.lock().unwrap().take_raw() {
        late += usize::from(join(&mut tally.lock().unwrap(), id, outcome));
    }
    if sees_constants {
        let inside = open.intersection(&made.in_constants).copied().collect();
        can_notice(tally, &inside, [A_DOC_TEST]);
    }
    // What such a one would have reached nobody knows.
    let unknown = made.not_ready.iter();
    let unknown = unknown.filter(|test| sees.contains(test) || mixed.contains(test));
    can_notice(tally, &open, unknown.map(|(_, name)| &**name));
    // As when they cannot be built with the changes.
    done.is_partial |= !sees.is_empty() || !mixed.is_empty();

    done.run = seen.tests.len() - seen.not_run.len();
    done.used = seen.known.len();
    done.has_reached = !reached.is_empty() || !seen.left_out.is_empty();
    let unsteady = seen.left_out.iter();
    let unsteady = unsteady.filter(|(_, (why, _))| *why == LeftOut::Unsteady);
    let mut unreliable = round.unreliable.lock().unwrap().clone();
    unreliable.extend(unsteady.map(|(&test, _)| test));
    done.unreliable = seen.names(unreliable.into_iter());
    if late > 0 || !seen.not_run.is_empty() || left.is_late {
        done.no_time(late);
    }
    let more = left.notes();
    done.is_partial |= !more.is_empty();
    done.notes_of_file.extend(more);
    done.notes_of_file.extend(doubt_note);
    let of = |all: &Names| -> String {
        let names: Vec<&str> = all.iter().map(|(_, name)| name.as_str()).collect();
        names.join(", ")
    };
    done.do_some_fail = !broken.is_empty();
    if !broken.is_empty() {
        let (these, them) = match broken.len() {
            1 => ("This doc test fails", "it"),
            _ => ("These doc tests fail", "them"),
        };
        done.notes.push(format!(
            "{these} without any change to the code, so no change is judged by {them}: {}.",
            of(&broken)
        ));
    }
    if !sees.is_empty() {
        let (these, them) = match sees.len() {
            1 => ("This doc test works", "it"),
            _ => ("These doc tests work", "them"),
        };
        done.notes.push(format!(
            "{these} on the original file and not on the one with the changes of Chaos in it, so \
             no change is judged by {them}: {}.",
            of(&sees)
        ));
    }
    if !mixed.is_empty() {
        done.notes.push(format!(
            "More doc tests have this name, and only some of them work without a change, so no \
             change is judged by those that fail: {}.",
            of(&mixed)
        ));
    }
    Ok(done)
}

impl DocTestsRun {
    /// None of them has run.
    fn too_late<P: Listen>(&mut self, tally: &Mutex<Tally<P>>, open: &BTreeSet<u32>, there: Known) {
        if there != Known::Unknown {
            return self.no_time(not_measured(tally, open, NOT_ALL_RAN));
        }
        let those = match not_measured(tally, open, NOT_KNOWN) {
            0 => return,
            1 => "1 change was".to_string(),
            count => format!("{count} changes were"),
        };
        (self.is_partial, self.is_late) = (true, true);
        self.notes_of_file.push(format!(
            "{those} not tried with doc tests: there was no time to find out whether there are any."
        ));
    }

    /// `count` changes would have survived or were not reached.
    fn no_time(&mut self, count: usize) {
        (self.is_partial, self.is_late) = (true, true);
        let those = match count {
            0 => return,
            1 => "1 change was".to_string(),
            count => format!("{count} changes were"),
        };
        self.notes_of_file.push(format!(
            "{those} not tried with all doc tests: there was not enough time."
        ));
    }

    fn without(&mut self, why: &str) {
        self.is_partial = true;
        self.notes
            .push(format!("The doc tests have not run, because {why}"));
    }
}

/// These doc tests can notice each of `ids`, and cannot be asked. So what would have survived or
/// was not reached is a possible weak spot.
fn can_notice<'t, P: Listen>(
    tally: &Mutex<Tally<P>>,
    ids: &BTreeSet<u32>,
    tests: impl IntoIterator<Item = &'t str>,
) {
    let tests: BTreeSet<String> = tests.into_iter().map(str::to_string).collect();
    if tests.is_empty() {
        return;
    }
    let mut tally = tally.lock().unwrap();
    for &id in ids {
        match tally.get(id) {
            Some(Outcome::Survived { .. }) => tally.no_answer(id, &tests, true),
            Some(Outcome::NotReached) => tally.may_be_reached_by(id, &tests),
            _ => {}
        }
    }
}

/// Takes back that these survived or were not reached, and tells how many that were.
fn not_measured<P: Listen>(
    tally: &Mutex<Tally<P>>,
    ids: &BTreeSet<u32>,
    reason: &'static str,
) -> usize {
    let mut tally = tally.lock().unwrap();
    let is_said = |id: &&u32| {
        let outcome = tally.get(**id);
        matches!(
            outcome,
            Some(Outcome::Survived { .. } | Outcome::NotReached)
        )
    };
    let those: Vec<u32> = ids.iter().filter(is_said).copied().collect();
    for &id in &those {
        tally.set(id, Outcome::NotMeasured { reason });
    }
    those.len()
}

/// Puts what the doc tests say of a change with what the others said. Tells whether it has no
/// outcome any more for lack of time.
fn join<P: Listen>(tally: &mut Tally<P>, id: u32, outcome: Outcome) -> bool {
    let before = match tally.get(id) {
        Some(Outcome::Survived { tests_run }) => Some(*tests_run),
        Some(Outcome::NotReached) => None,
        _ => {
            if matches!(outcome, Outcome::Killed { .. } | Outcome::TimedOut) {
                tally.set(id, outcome);
            }
            return false;
        }
    };
    let (outcome, is_late) = match outcome {
        Outcome::NotReached => return false,
        Outcome::Survived { tests_run } => {
            let tests_run = tests_run + before.unwrap_or(0);
            (Outcome::Survived { tests_run }, false)
        }
        Outcome::NotRun { reason } if reason != reason::TIME_UP => {
            (Outcome::NotMeasured { reason }, false)
        }
        Outcome::NotRun { .. } => {
            let reason = NOT_ALL_RAN;
            (Outcome::NotMeasured { reason }, true)
        }
        Outcome::NotMeasured {
            reason: reason::UNRELIABLE,
        } if before.is_some() => {
            let reason = reason::ALSO_UNRELIABLE;
            (Outcome::NotMeasured { reason }, false)
        }
        Outcome::NotMeasured { reason } => {
            let is_late = [NOT_ALL_RAN, reason::RINGS_LEFT_OUT].contains(&reason);
            (Outcome::NotMeasured { reason }, is_late)
        }
        outcome => (outcome, false),
    };
    tally.set(id, outcome);
    is_late
}

/// Runs all once without a change.
async fn first_pass<'a>(
    work: &'a Work<'a>,
    lanes: &mut Vec<Lane<'a>>,
    tests: &[Test],
) -> Result<Pass, Failure> {
    let until = Instant::now() + work.bounds.left() / 2;
    let all: Vec<usize> = (0..tests.len()).collect();
    let pass = run_all(work, lanes, tests, all.clone(), until).await?;
    if work.puts_back.load(Ordering::Relaxed) || work.has_changed().await?.is_none() {
        return Ok(pass);
    }
    work.put_back_from_now_on().await?;
    lanes.truncate(1);
    run_all(work, lanes, tests, all, until).await
}

/// Those that do not pass on the file of the project, and the names of which only some do. None
/// when that could not be found out.
async fn broken(work: &Work<'_>, tests: &Names) -> Result<(Names, Names), Failure> {
    if tests.is_empty() {
        return Ok(Default::default());
    }
    work.copy(CopyStates::put_back_loaded).await?;
    let end = Instant::now() + work.bounds.left() / 2;
    let fail = fail_without_changes(&work.build_context(), tests, end).await;
    work.note_loaded().await?;
    Ok(unless_stopped(fail)?.unwrap_or_default())
}

/// Whether doc tests run on the file of the project. Also when that could not be found out.
async fn does_run_without(work: &Work<'_>) -> Result<bool, Failure> {
    work.copy(CopyStates::put_back_loaded).await?;
    let end = Instant::now() + work.bounds.left() / 2;
    let run = run_without_changes(&work.build_context(), end).await;
    work.note_loaded().await?;
    Ok(unless_stopped(run)?.unwrap_or(true))
}

/// Only what ends the whole audit is an error of it.
fn unless_stopped<T>(done: Result<T, BuildError>) -> Result<Result<T, BuildError>, Failure> {
    match done {
        Err(BuildError::Halt(Halt::Failed(
            failure @ (Failure::Cancelled | Failure::StillRunning { .. }),
        ))) => Err(failure),
        Err(BuildError::Halt(Halt::Deadline)) => Ok(Err(BuildError::TooSlow)),
        Err(BuildError::Halt(Halt::Memory)) => Ok(Err(BuildError::NoMemory)),
        done => Ok(done),
    }
}
