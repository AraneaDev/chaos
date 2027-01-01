//! Reusing what earlier runs measured: which of their results count for the mutants found now,
//! and what those runs said about the tests.

use super::*;
use crate::rust::build::is_of_build;
use crate::skips::SkippedTests;

/// The fingerprint of the project, when the file is still the one that was read: else the
/// mutants are of another file than the one in the fingerprint. The error is why not, as the end
/// of a sentence.
pub(super) fn fingerprint_of(
    project: &Project,
    settings: &Settings,
    runner: &TestRunner,
    source: &str,
) -> Result<String, String> {
    let print = match runner {
        TestRunner::Pytest => fingerprint(project, settings, None)?,
        TestRunner::Node(runner) => fingerprint(project, settings, Some(runner))?,
        TestRunner::PhpUnit(runner) => fingerprint_php(project, settings, runner)?,
        TestRunner::Cargo(workspace) => fingerprint_rust(project, workspace, settings)?,
    };
    let changed = || format!("{} changed while Chaos read it", project.file.display());
    let bytes = std::fs::read(&project.file).map_err(|_| changed())?;
    let now = match Language::of(&project.file) {
        Some(Language::Python) => decode_source(&bytes).ok(),
        Some(Language::TypeScript | Language::Php | Language::Rust) => {
            String::from_utf8(bytes).ok()
        }
        None => None,
    };
    match now {
        Some(now) if now == source => Ok(print),
        _ => Err(changed()),
    }
}

/// What earlier runs with this fingerprint measured, by the number each mutant has now, with
/// those runs.
pub(super) fn earlier_results(
    root: &Path,
    file: &Path,
    print: &str,
    source: &str,
    mutants: &[Mutant],
) -> (HashMap<u32, Earlier>, Vec<SavedRun>) {
    let runs = runs::earlier(root, file, print);
    let none = |runs| (HashMap::new(), runs);
    if runs.is_empty() {
        return none(runs);
    }
    let found = reusable(&runs);
    let Some(language) = Language::of(file) else {
        return none(runs);
    };
    // Without keys nothing can be matched, which only costs the tests.
    let Ok(made) = keys(source, file, language, mutants) else {
        return none(runs);
    };
    let matched = mutants.iter().zip(made);
    let by_id = matched
        .filter_map(|(mutant, key)| Some((mutant.id, found.get(&key)?.clone())))
        .collect();
    (by_id, runs)
}

/// Every run that results were read from found that no test loads the file.
pub(super) fn no_test_loads_in(runs: &[SavedRun], carriers: &[RunId]) -> bool {
    let mut theirs = runs
        .iter()
        .filter(|run| carriers.contains(&run.id))
        .peekable();
    theirs.peek().is_some() && theirs.all(|run| run.no_test_loads_file)
}

/// What was skipped in each run that results were read from, with those results. The newest first.
pub(super) fn skipped_in<'a>(
    runs: &[SavedRun],
    earlier: &HashMap<u32, Earlier>,
    outcomes: &'a BTreeMap<u32, Outcome>,
) -> Vec<(SkippedTests, Vec<&'a Outcome>)> {
    let of_run = |run: &SavedRun| {
        let skipped = run.skipped.clone()?.of_run(&run.id.to_string());
        let is_theirs = |id: &u32| earlier.get(id).is_some_and(|it| it.carrier == run.id);
        let outcomes = outcomes.iter().filter(|(id, _)| is_theirs(id));
        Some((skipped, outcomes.map(|(_, outcome)| outcome).collect()))
    };
    runs.iter().filter_map(of_run).collect()
}

/// How a note begins that another run has said. The id of the run and a colon follow.
pub(crate) const FROM_RUN: &str = "From run ";

/// What the runs that results were read from said about the tests, marked as theirs: a test file
/// that is broken or left out is still named when no test ran this time. Notes that this audit
/// has itself are left out, and so are those that are already marked. Each test that was left out is
/// named once, and not at all when this audit `has_run` the tests and so tells itself which fail now.
pub(super) fn repeat_notes<'a>(
    runs: &'a [SavedRun],
    carriers: &[RunId],
    notes: &mut Vec<String>,
    has_run: bool,
) {
    let mut named: BTreeSet<&'a String> = BTreeSet::new();
    for run in runs.iter().filter(|run| carriers.contains(&run.id)) {
        let id = &run.id;
        let mut theirs: Vec<String> = Vec::new();
        for note in &run.notes {
            // The one about skipped tests is made again, from the outcomes that are used.
            let is_of_skipped = |skipped: &SkippedTests| skipped.note == *note;
            if notes.contains(note) || run.skipped.as_ref().is_some_and(is_of_skipped) {
                continue;
            }
            let text = note.strip_prefix(FROM_RUN);
            let text = text.and_then(|rest| Some(rest.split_once(": ")?.1));
            if has_run && crate::report::is_of_left_out(text.unwrap_or(note)) {
                continue;
            }
            if note.starts_with(FROM_RUN) {
                theirs.push(note.clone());
            } else {
                theirs.push(format!("From run {id}: {note}"));
            }
        }
        if run.test_files_left_out > 0 {
            let n = run.test_files_left_out;
            let were = if n == 1 { "was" } else { "were" };
            theirs.push(format!(
                "From run {id}: {} that can load this file {were} not used.",
                crate::report::files(n)
            ));
        }
        if let Some(test) = &run.still_running {
            theirs.push(format!(
                "From run {id}: No time for the other test files: {test} was still running."
            ));
        }
        let mut new = |tests: &'a [String]| -> Vec<String> {
            let new = tests.iter().filter(|test| !has_run && named.insert(test));
            new.cloned().collect()
        };
        let (unreliable, failing) = (new(&run.unreliable_tests), new(&run.failing_tests));
        if !unreliable.is_empty() {
            let tests = crate::report::unreliable(&unreliable);
            theirs.push(format!("From run {id}: {tests}"));
        }
        if !failing.is_empty() {
            let tests = crate::report::failing(&failing);
            theirs.push(format!("From run {id}: {tests}"));
        }
        if run.test_files_not_tried > 0 {
            let n = run.test_files_not_tried;
            let (do_not, were) = if n == 1 {
                ("does not", "was")
            } else {
                ("do not", "were")
            };
            theirs.push(format!(
                "From run {id}: {} that {do_not} seem to load this file {were} not tried.",
                crate::report::files(n)
            ));
        }
        for note in theirs {
            if !notes.contains(&note) {
                notes.push(note);
            }
        }
    }
}

/// The results that are used again, as the tests would have given them.
#[derive(Default)]
pub(super) struct Carried {
    pub(super) outcomes: BTreeMap<u32, Outcome>,
    pub(super) left_out: Vec<LeftOut>,
    pub(super) reused: Vec<(u32, RunId)>,
}

impl Carried {
    /// What is known already, and the changes that still have to be tested.
    pub(super) fn of(read: &Read, earlier: &HashMap<u32, Earlier>) -> (Carried, Vec<Mutant>) {
        let mut carried = Carried::default();
        let is_known = |mutant: &Mutant, carried: &mut Carried| {
            (earlier.get(&mutant.id)).is_some_and(|result| carried.add(mutant.id, result))
        };
        let chosen = read.chosen.iter();
        let mut to_test: Vec<Mutant> = chosen
            .filter(|mutant| !is_known(mutant, &mut carried))
            .cloned()
            .collect();
        // An earlier build could not hold what covers one of these, so it is tested itself.
        for (mutant, by) in &read.covered {
            let is_gone = matches!(carried.outcomes.get(by), Some(Outcome::NotMeasured { .. }));
            if is_gone && !is_known(mutant, &mut carried) {
                to_test.push(mutant.clone());
            }
        }
        to_test.sort_by_key(|m| m.id);
        (carried, to_test)
    }

    /// False when the result has to be tested again after all.
    pub(super) fn add(&mut self, id: u32, earlier: &Earlier) -> bool {
        let outcome = match &earlier.result {
            SavedResult::Killed { test } => Outcome::Killed { test: test.clone() },
            SavedResult::Survived { tests_run } => Outcome::Survived {
                tests_run: *tests_run,
            },
            SavedResult::NotReached => Outcome::NotReached,
            // No test result, so not counted as one.
            SavedResult::CouldNotBeSwitched { reason: text } => {
                let reason = reason(text);
                self.left_out.push(LeftOut { id, reason });
                self.outcomes.insert(id, Outcome::NotMeasured { reason });
                return true;
            }
            // Of these only what the build of a Rust project says comes here.
            SavedResult::NotMeasured { reason: text } => {
                let reason = reason(text);
                self.outcomes.insert(id, Outcome::NotMeasured { reason });
                return true;
            }
            _ => return false,
        };
        self.outcomes.insert(id, outcome);
        self.reused.push((id, earlier.run.clone()));
        true
    }

    /// The changes among them that an earlier build of a Rust project did not have in it.
    pub(super) fn not_compiled(&self) -> Vec<LeftOut> {
        let outcomes = self.outcomes.iter();
        let not_compiled = outcomes.filter_map(|(&id, outcome)| match outcome {
            Outcome::NotMeasured { reason } if is_of_build(reason) => Some(LeftOut { id, reason }),
            _ => None,
        });
        not_compiled.collect()
    }
}
