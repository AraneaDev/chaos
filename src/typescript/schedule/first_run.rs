//! The run without a mutant, and who is at fault when something fails in it.

use super::lane::Lane;
use super::{Work, close_all};
use crate::python::session::Signal;
use crate::schedule::bounds::Halt;
use crate::schedule::together::{TESTS_CLASH, join_all};
use crate::schedule::{Failure, stopped_note};
use crate::typescript::instrument::Instrumented;
use crate::typescript::session::{
    Failure as Problem, FileId, FirstRun, SessionError, State, TestFiles, TestId, signal_of,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

/// How many names a note has at most.
const NAMES: usize = 10;
/// How many characters of a message go behind a name.
const MESSAGE: usize = 200;

/// What the first run has shown.
pub struct Seen {
    pub first: FirstRun,
    pub took: Duration,
    /// Tests that failed once and not again, which can say nothing.
    pub unreliable: Vec<String>,
    /// The audited file was loaded.
    pub loaded: bool,
    /// Something did not run to its end, so more can reach the file than is known.
    pub is_incomplete: bool,
}

/// Runs the tests without a mutant, for at most half of the time. The lanes share the files.
/// When something goes wrong that way, the first lane runs all of them, and the others go when
/// that shows that the tests cannot run side by side. Then the answer says so.
pub async fn first_runs(
    work: &Work<'_>,
    lanes: &mut Vec<Lane<'_>>,
    notes: &mut Vec<String>,
) -> Result<(Seen, Option<&'static str>), Failure> {
    let end = Instant::now() + work.bounds.left() / 2;
    let asked = asked(work);
    let asked = asked.as_deref();
    let source = work.ctx.instrumented;
    // Also for a lane that starts again, or every file would not run exactly once.
    let list = OnceCell::new();
    let mut failed = None;
    // There was no memory for all of them.
    let mut is_short = false;
    if lanes.len() > 1 {
        let count = lanes.len();
        let part = async |lane: &mut Lane<'_>| {
            let began = Instant::now();
            let part = (lane.number(), count);
            (
                run(work, lane, (asked, &list), part, source, end).await,
                began.elapsed(),
            )
        };
        let runs = lanes.iter_mut().map(|lane| Box::pin(part(lane)));
        let mut parts = Vec::new();
        // What it would have taken one lane.
        let mut took = Duration::ZERO;
        for (run, time) in join_all(runs.collect()).await {
            took += time;
            match run {
                Ok(Ok(first)) => parts.push(first),
                // One lane needs less memory, and shows whether the error has to do with it.
                Ok(Err(_)) => {}
                Err(Failure::NotEnoughMemory { .. }) => is_short = true,
                Err(failure) => return Err(failure),
            }
        }
        if work.bounds.stop.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        if parts.len() == count
            && let Some(first) = FirstRun::joined(parts)
            && list.get().is_some_and(|list| list.check(&first).is_ok())
        {
            let wrong = Failed::of(&first);
            if wrong.is_empty() {
                let seen = judge(work, &mut lanes[0], (Ok(first), took), end, notes).await?;
                return Ok((seen, None));
            }
            failed = Some(wrong);
        }
        close_all(&mut lanes[1..]).await;
    }
    let began = Instant::now();
    let all = run(work, &mut lanes[0], (asked, &list), (0, 1), source, end).await?;
    let all = all.map(|first| FirstRun::joined(vec![first]).expect("there is one part"));
    let took = began.elapsed();
    let seen = judge(work, &mut lanes[0], (all, took), end, notes).await?;
    let mut clash = None;
    if lanes.len() > 1 {
        let alone = Failed::of(&seen.first);
        if failed.is_some_and(|failed| !failed.without(&alone).is_empty()) {
            clash = Some(TESTS_CLASH);
        }
        if clash.is_some() || is_short {
            lanes.truncate(1);
        }
    }
    Ok((seen, clash))
}

type Ran = Result<Result<FirstRun, SessionError>, Failure>;

/// The test files of the setting `tests`, as files or folders.
pub(super) fn asked(work: &Work<'_>) -> Option<Vec<PathBuf>> {
    let tests = work.ctx.settings.tests.as_ref()?;
    let in_project = |test: &String| work.ctx.project.root.join(test);
    Some(tests.iter().map(in_project).collect())
}

/// What the first run says. What fails there is run on the file of the project too. When it
/// fails there as well it is left out, with a note.
async fn judge(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    (ran, mut took): (Result<FirstRun, SessionError>, Duration),
    end: Instant,
    notes: &mut Vec<String>,
) -> Result<Seen, Failure> {
    let ctx = work.ctx;
    let mut first = match ran {
        Ok(first) => first,
        Err(error) => {
            // Perhaps that is the work of the switches.
            let unchanged = Instrumented::unchanged(ctx.source);
            let mut text = error.to_string();
            let signal = signal_in(&error);
            if signal.is_none() && ctx.instrumented.is_type_checked() {
                // `test_mutants` tries again without type checks, and that run finds out.
                return Err(Failure::BrokenBySwitches { names: vec![text] });
            }
            let asked = asked(work);
            return Err(
                match run_all(work, lane, asked.as_deref(), &unchanged, end).await? {
                    Ok(_) => match signal {
                        Some(_) => broken(Vec::new(), signal),
                        None => broken(vec![text], None),
                    },
                    Err(_) => {
                        if signal.is_some() {
                            text.push_str("\nThis often means the machine was short of memory.");
                        }
                        Failure::Runner { text }
                    }
                },
            );
        }
    };
    let failed = Failed::of(&first);
    let mut unreliable = Vec::new();
    if !failed.is_empty() {
        let passes = first.tests.iter().any(|test| test.state == State::Passed);
        if !passes && ctx.instrumented.is_type_checked() {
            // As above: perhaps a global setup could not build the file.
            let names = failed.described(&failed.names());
            return Err(Failure::BrokenBySwitches { names });
        }
        let own = on_original(work, lane, &first, end).await?;
        let suspects = failed.without(&own);
        if !suspects.is_empty() {
            let began = Instant::now();
            let files = files_of(work, &first);
            let again = run_all(work, lane, files.as_deref(), ctx.instrumented, end).await?;
            let again = again.map_err(|error| Failure::Runner {
                text: error.to_string(),
            })?;
            let still = Failed::of(&again).without(&own);
            let names = still.in_both(&suspects);
            if !names.is_empty() {
                return Err(broken(names, again.signal.map(Signal::Number)));
            }
            unreliable = suspects.names();
            unreliable.extend(still.names());
            // What has failed once is not used, whatever it did the other time.
            let notes = std::mem::take(&mut first.notes);
            let late_files = std::mem::take(&mut first.late_files);
            let failed_files = std::mem::take(&mut first.failed_files);
            first = merged(again, &failed);
            first.notes = notes;
            first.late_files = late_files;
            first.failed_files = failed_files;
            took = began.elapsed();
        }
        let passes = first.tests.iter().any(|test| test.state == State::Passed);
        if !passes && !is_open(&first) {
            return Err(Failure::TestsFail {
                names: failed.described(&failed.names()),
                output: failed.said.values().cloned().collect::<Vec<_>>().join("\n"),
            });
        }
        let names: Vec<String> = (failed.names().into_iter())
            .filter(|name| !unreliable.contains(name))
            .collect();
        if !names.is_empty() {
            notes.push(format!(
                "These fail without any change to the code, so their results are not used: {}.",
                listed(&failed.described(&names))
            ));
        }
    }
    for note in &first.notes {
        if !notes.contains(note) {
            notes.push(note.clone());
        }
    }
    let token = |tokens: &[String]| tokens.iter().any(|token| token == ctx.token);
    let loaded = token(&first.outside.tokens) || first.files.iter().any(|f| token(&f.tokens));
    let shown: Vec<String> = first
        .others
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    if !loaded && let Some(path) = first.others.first() {
        return Err(Failure::OtherCopyLoaded { path: path.clone() });
    }
    if !shown.is_empty() {
        notes.push(format!(
            "Some tests load another copy of this file, in which nothing is changed: {}. They \
             cannot notice a change.",
            listed(&shown)
        ));
    }
    let is_incomplete = !first.errors.is_empty()
        || !first.late_files.is_empty()
        // One of these may be the one that uses it.
        || (!loaded && !first.failed_files.is_empty())
        || !first.lost.is_empty()
        || !unreliable.is_empty()
        || (first.tests.iter()).any(|t| matches!(t.state, State::Failed | State::Unfinished));
    Ok(Seen {
        first,
        took,
        unreliable,
        loaded,
        is_incomplete,
    })
}

/// Whether a test file failed before it could load the audited file, while another one works and
/// none loads it. Then nobody knows whether a test reaches a mutant. An error of no file in
/// particular is of the whole run.
fn is_open(first: &FirstRun) -> bool {
    if first.is_loaded() || !first.unhandled.is_empty() {
        return false;
    }
    let failed_tests = (first.tests.iter())
        .filter(|test| matches!(test.state, State::Failed | State::Unfinished))
        .map(|test| Some(test.id.file.as_path()));
    let failed: HashSet<Option<&Path>> = (first.errors.iter().map(|e| e.file.as_deref()))
        .chain(failed_tests)
        .chain(first.failed_files.iter().map(|(file, _)| Some(&**file)))
        .chain(first.late_files.iter().map(|file| Some(&**file)))
        .chain(first.lost.iter().map(|id| Some(&*id.file)))
        .collect();
    let works = |id: &FileId| !failed.contains(&Some(&id.file));
    !failed.contains(&None) && first.ran.iter().any(works)
}

/// The test files that are asked for, and the list that the first lane makes of them.
type Files<'a> = (Option<&'a [PathBuf]>, &'a OnceCell<TestFiles>);

/// Runs all of these in one lane.
pub(super) async fn run_all(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    files: Option<&[PathBuf]>,
    source: &Instrumented,
    end: Instant,
) -> Ran {
    run(work, lane, (files, &OnceCell::new()), (0, 1), source, end).await
}

/// When a signal from outside stops it, it runs again, with a note.
async fn run(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    files: Files<'_>,
    part: (usize, usize),
    source: &Instrumented,
    end: Instant,
) -> Ran {
    let ran = run_once(work, lane, files, part, source, end).await;
    let signal = match &ran {
        Ok(Ok(first)) => first.signal.map(Signal::Number),
        Ok(Err(error)) => signal_in(error),
        Err(_) => None,
    };
    let Some(signal) = signal else {
        return ran;
    };
    let mut again = run_once(work, lane, files, part, source, end).await;
    if let Ok(Ok(first)) = &mut again {
        first.notes.push(stopped_note(signal));
    }
    again
}

fn signal_in(error: &SessionError) -> Option<Signal> {
    match error {
        SessionError::Ended { status, .. } => signal_of(status),
        _ => None,
    }
}

async fn run_once(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    (files, list): Files<'_>,
    part: (usize, usize),
    source: &Instrumented,
    end: Instant,
) -> Ran {
    let limit = end.saturating_duration_since(Instant::now());
    let runner = work.ctx.runner.kind.name();
    match lane.first_run(files, list, part, source, limit).await {
        Ok(Ok(first)) => Ok(Ok(first)),
        Ok(Err(Some(error))) => Ok(Err(error)),
        Ok(Err(None)) | Err(Halt::Deadline) => Err(Failure::TooSlowFor { runner }),
        Err(Halt::Memory) => Err(Failure::NotEnoughMemory { running: None }),
        Err(Halt::Failed(failure)) => Err(failure),
    }
}

/// The project works with the file as it was, so the switches are at fault, unless a signal from
/// outside explains it.
fn broken(names: Vec<String>, signal: Option<Signal>) -> Failure {
    match signal {
        Some(signal) => Failure::Stopped {
            signal,
            test: names.into_iter().next(),
        },
        None => Failure::BrokenBySwitches { names },
    }
}

/// What fails on the file as the project has it.
async fn on_original(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    first: &FirstRun,
    end: Instant,
) -> Result<Failed, Failure> {
    let unchanged = Instrumented::unchanged(work.ctx.source);
    let files = files_of(work, first);
    match run_all(work, lane, files.as_deref(), &unchanged, end).await? {
        Ok(first) => Ok(Failed::of(&first)),
        Err(error) => Err(Failure::Runner {
            text: error.to_string(),
        }),
    }
}

/// The test files of a run, in the copy. When none has run, those that should have.
fn files_of(work: &Work<'_>, first: &FirstRun) -> Option<Vec<PathBuf>> {
    let ctx = work.ctx;
    if first.files.is_empty() {
        return asked(work);
    }
    let top = ctx.sandbox.path_of(&ctx.project.copy_root);
    Some(first.files.iter().map(|f| top.join(&f.file)).collect())
}

/// The second run, without the results of what failed in the first.
fn merged(mut again: FirstRun, failed: &Failed) -> FirstRun {
    for test in &mut again.tests {
        if failed.tests.contains(&test.id) {
            test.state = State::Failed;
        }
    }
    again
}

fn listed(names: &[String]) -> String {
    let mut text = names[..names.len().min(NAMES)].join(", ");
    if names.len() > NAMES {
        text.push_str(&format!(" and {} more", names.len() - NAMES));
    }
    text
}

/// What does not pass in a run without a mutant.
#[derive(Debug, Default)]
struct Failed {
    /// What vitest says about each, by the name that it has in `names`.
    said: BTreeMap<String, String>,
    tests: HashSet<TestId>,
    /// In the order of the run.
    ordered: Vec<TestId>,
    files: BTreeSet<PathBuf>,
    /// Errors that nothing caught. They can say something else every time, so only whether
    /// there are any is compared.
    unhandled: BTreeSet<String>,
}

impl Failed {
    fn of(first: &FirstRun) -> Failed {
        let state = |test: &State| matches!(test, State::Failed | State::Unfinished);
        let ordered: Vec<TestId> = (first.tests.iter())
            .filter(|test| state(&test.state))
            .map(|test| test.id.clone())
            .collect();
        let name = |problem: &Problem| format!("{}: {}", problem.name, problem.message);
        let tests = first.tests.iter();
        let tests = tests.map(|test| (test.id.to_string(), test.message.clone()));
        let files = first.errors.iter();
        let files = files.filter_map(|e| Some((e.file.as_ref()?.display().to_string(), name(e))));
        Failed {
            said: tests
                .chain(files)
                .filter(|(_, text)| !text.is_empty())
                .collect(),
            tests: ordered.iter().cloned().collect(),
            ordered,
            files: first.errors.iter().filter_map(|e| e.file.clone()).collect(),
            unhandled: first.unhandled.iter().map(name).collect(),
        }
    }

    fn is_empty(&self) -> bool {
        self.tests.is_empty() && self.files.is_empty() && self.unhandled.is_empty()
    }

    /// What is in here and does not fail in `other` too.
    fn without(&self, other: &Failed) -> Failed {
        let ordered = self.ordered.iter().filter(|id| !other.tests.contains(id));
        let ordered: Vec<TestId> = ordered.cloned().collect();
        let unhandled = if other.unhandled.is_empty() {
            self.unhandled.clone()
        } else {
            BTreeSet::new()
        };
        Failed {
            said: self.said.clone(),
            tests: ordered.iter().cloned().collect(),
            ordered,
            files: self.files.difference(&other.files).cloned().collect(),
            unhandled,
        }
    }

    fn in_both(&self, other: &Failed) -> Vec<String> {
        let gone = Failed {
            unhandled: if other.unhandled.is_empty() {
                self.unhandled.clone()
            } else {
                BTreeSet::new()
            },
            ..self.without(other)
        };
        let gone = gone.names();
        let names = self.names().into_iter();
        names.filter(|name| !gone.contains(name)).collect()
    }

    /// These names, each with the first line of what vitest says about it.
    fn described(&self, names: &[String]) -> Vec<String> {
        let line = |name: &String| {
            let line = self
                .said
                .get(name)?
                .lines()
                .find(|line| !line.trim().is_empty())?;
            Some(line.trim().chars().take(MESSAGE).collect::<String>())
        };
        let one = |name: &String| match line(name) {
            Some(line) => format!("{name} ({line})"),
            None => name.clone(),
        };
        names.iter().map(one).collect()
    }

    fn names(&self) -> Vec<String> {
        let tests = self.ordered.iter().map(ToString::to_string);
        let files = self.files.iter().map(|file| file.display().to_string());
        tests
            .chain(files)
            .chain(self.unhandled.iter().cloned())
            .collect()
    }
}
