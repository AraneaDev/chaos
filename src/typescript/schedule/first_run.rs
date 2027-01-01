//! The run without a mutant, and who is at fault when something fails in it.

use super::Work;
use super::lane::Lane;
use crate::left_out::LeftOutTests;
use crate::process::Signal;
use crate::report::OF_A_HOOK;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, said_by_failing, stopped_note};
use crate::typescript::instrument::Instrumented;
use crate::typescript::session::{
    Failure as Problem, FileId, FirstRun, JobEnd, SessionError, State, TestFile, TestFiles, TestId,
    TestResult, signal_of,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

/// How many names a note has at most.
const NAMES: usize = 10;
/// How often to look once more whether it is the copy that makes a test fail, or chance.
const LOOKS: usize = 2;
/// How many characters of a message go behind a name.
const MESSAGE: usize = 200;

/// What the first run has shown.
pub struct Seen {
    pub first: FirstRun,
    pub took: Duration,
    /// Tests that failed once and not again, or that fail without one that is left out. These can
    /// say nothing.
    pub unreliable: Vec<String>,
    /// Tests and files that fail on the file of the project too.
    pub failing: Vec<String>,
    /// All of these, with what they reach.
    pub left_out: LeftOutTests,
    /// The audited file was loaded.
    pub loaded: bool,
    /// Something did not run to its end, so more can reach the file than is known.
    pub is_incomplete: bool,
}

/// Runs the tests without a mutant, for at most half of the time.
pub async fn first_run(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    notes: &mut Vec<String>,
) -> Result<Seen, Failure> {
    let end = Instant::now() + work.bounds.left() / 2;
    let began = Instant::now();
    let mut ran = run_all(
        work,
        lane,
        asked(work).as_deref(),
        work.ctx.instrumented,
        end,
    )
    .await?;
    if let Ok(first) = &mut ran {
        first.note_unused();
    }
    judge(work, lane, (ran, began.elapsed()), end, notes).await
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
    let mut failing = Vec::new();
    let mut needy = Vec::new();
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
            took = began.elapsed();
            let both = still.also_in(&suspects);
            let signal = again.signal.map(Signal::Number);
            if !both.is_empty()
                && (signal.is_some() || !is_chance(work, lane, &first, &both, end).await?)
            {
                return Err(broken(both.names(), signal));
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
        }
        let passes = first.tests.iter().any(|test| test.state == State::Passed);
        if !passes && !is_open(&first) {
            return Err(Failure::TestsFail {
                names: failed.described(&failed.names()),
                output: failed.said.values().cloned().collect::<Vec<_>>().join("\n"),
            });
        }
        if suspects.is_empty() {
            // The last run was that of the file as it was.
            lane.open_again(end.saturating_duration_since(Instant::now()))
                .await?;
        }
        let names: Vec<String> = (failed.names().into_iter())
            .filter(|name| !unreliable.contains(name))
            .collect();
        // An error that nothing caught is of no test.
        let (errors, tests): (Vec<String>, Vec<String>) =
            (names.into_iter()).partition(|name| failed.unhandled.contains(name));
        if !errors.is_empty() {
            notes.push(format!(
                "These fail without any change to the code, so their results are not used: {}.",
                listed(&failed.described(&errors))
            ));
        }
        // The report names them all, and not why they fail.
        let described = failed.described(&tests);
        if described != tests {
            notes.extend(said_by_failing(&described));
        }
        let of_hook = |file: &PathBuf| has_passed_in(&first, file);
        let hooks = failed.files.iter().filter(|file| of_hook(file));
        let hooks: HashSet<String> = hooks.map(|file| file.display().to_string()).collect();
        let tests = tests.into_iter();
        failing = tests
            .map(|name| match hooks.contains(&name) {
                true => name + OF_A_HOOK,
                false => name,
            })
            .collect();
        needy = fail_without_these(lane, &mut first, end).await?;
        unreliable.extend(needy.iter().map(ToString::to_string));
        if !needy.is_empty() && !first.tests.iter().any(|test| test.state == State::Passed) {
            return Err(Failure::TestsFail {
                names: failed.described(&failed.names()),
                output: failed.said.values().cloned().collect::<Vec<_>>().join("\n"),
            });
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
    let left_out = left_out(&first, &needy, loaded);
    Ok(Seen {
        first,
        took,
        unreliable,
        failing,
        left_out,
        loaded,
        is_incomplete,
    })
}

/// Runs the tests that passed once more without the ones that failed, as long as that makes others
/// fail: those need one that is left out, so they cannot be used either. They count as failed from
/// now on.
async fn fail_without_these(
    lane: &mut Lane<'_>,
    first: &mut FirstRun,
    end: Instant,
) -> Result<Vec<TestId>, Failure> {
    let mut needy = Vec::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let ran = match lane.run_passed(first, left).await {
            Ok(JobEnd::Done(ran) | JobEnd::Undecided(ran)) => ran,
            Err(Halt::Failed(failure)) => return Err(failure),
            // Then a mutant that such a test notices gets no answer.
            Ok(_) | Err(Halt::Deadline | Halt::Memory) => return Ok(needy),
        };
        let fails = |id: &TestId| {
            let in_file = |error: &Problem| error.file.as_ref() == Some(&id.file);
            let has_failed = |test: &TestResult| test.id == *id && test.state == State::Failed;
            ran.tests.iter().any(has_failed) || ran.errors.iter().any(in_file)
        };
        let passed = (first.tests.iter_mut()).filter(|test| test.state == State::Passed);
        let before = needy.len();
        for test in passed.filter(|test| fails(&test.id)) {
            test.state = State::Failed;
            needy.push(test.id.clone());
        }
        if needy.len() == before {
            return Ok(needy);
        }
    }
}

/// What the tests reach that are not used. `needy` did run to their end.
fn left_out(first: &FirstRun, needy: &[TestId], loaded: bool) -> LeftOutTests {
    let mut left_out = LeftOutTests::default();
    let loading = |project: Option<&str>, path: &Path| {
        let of_file = move |file: &&TestFile| {
            file.file == path && project.is_none_or(|project| file.project == project)
        };
        let files = first.files.iter().filter(of_file);
        let ids = files.flat_map(|file| &file.loading);
        ids.chain(&first.outside.ids).copied().collect::<Vec<u32>>()
    };
    for test in &first.tests {
        if matches!(test.state, State::Failed | State::Unfinished) {
            let id = &test.id;
            let by_file = loading(Some(&id.project), &id.file);
            let reached = test.reached.iter().copied().chain(by_file);
            left_out.add(&id.to_string(), reached, !needy.contains(id));
        }
    }
    let of_errors = first.errors.iter().filter_map(|error| error.file.as_ref());
    for file in of_errors {
        let name = file.display().to_string();
        let name = match has_passed_in(first, file) {
            true => name + OF_A_HOOK,
            false => name,
        };
        left_out.add(&name, loading(None, file), true);
    }
    for file in first.lost.iter().map(|id| &id.file) {
        left_out.add(&file.display().to_string(), loading(None, file), true);
    }
    // One of the files that failed may be the one that uses it.
    let failed = (first.failed_files.iter().map(|(file, _)| file)).filter(|_| !loaded);
    for file in failed.chain(&first.late_files) {
        left_out.add(&file.display().to_string(), [], true);
    }
    left_out
}

/// When a test in a file works, what fails outside of a test is a hook, and its tests can judge.
fn has_passed_in(first: &FirstRun, file: &Path) -> bool {
    let passed = (first.tests.iter()).filter(|test| test.state == State::Passed);
    passed.map(|test| &test.id.file).any(|of| of == file)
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

/// Runs these test files. When a signal from outside stops that, they run again, with a note.
pub(super) async fn run_all(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    files: Option<&[PathBuf]>,
    source: &Instrumented,
    end: Instant,
) -> Ran {
    let list = OnceCell::new();
    let ran = run_once(work, lane, (files, &list), source, end).await;
    let signal = match &ran {
        Ok(Ok(first)) => first.signal.map(Signal::Number),
        Ok(Err(error)) => signal_in(error),
        Err(_) => None,
    };
    let Some(signal) = signal else {
        return ran;
    };
    let mut again = run_once(work, lane, (files, &list), source, end).await;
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
    (files, list): (Option<&[PathBuf]>, &OnceCell<TestFiles>),
    source: &Instrumented,
    end: Instant,
) -> Ran {
    let limit = end.saturating_duration_since(Instant::now());
    let runner = work.ctx.runner.kind.name();
    match lane.first_run(files, list, source, limit).await {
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

/// Whether none of `both`, which fail on the copy and not on the file as it was, keeps doing so.
async fn is_chance(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    first: &FirstRun,
    both: &Failed,
    end: Instant,
) -> Result<bool, Failure> {
    let files = files_of(work, first);
    let mut left = both.without(&Failed::default());
    for _ in 0..LOOKS {
        let own = on_original(work, lane, first, end).await?;
        let now = run_all(work, lane, files.as_deref(), work.ctx.instrumented, end).await?;
        let Ok(now) = now else { return Ok(false) };
        left = left.also_in(&Failed::of(&now).without(&own));
        if left.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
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

    /// What is in here and fails in `other` too.
    fn also_in(&self, other: &Failed) -> Failed {
        self.without(&self.without(other))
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
