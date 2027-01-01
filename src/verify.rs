//! Tests again what an earlier audit had missed, after somebody has added tests. The steps are
//! those of an audit, with fewer mutants.

use crate::audit::{
    AuditError, Job, Reuse, STILL_LOOKING, Tested, any, blocking, remove_builds, shown_name,
};
use crate::config::{UserSettings, load_settings};
use crate::find::Found;
use crate::identity::{MutantKey, Subset, by_key, keys};
use crate::ignored::load_ignored;
use crate::left_out::why;
use crate::limits::Machine;
use crate::mutant::{Mutant, Mutator, Place, Skipped};
use crate::project::{Language, locate};
use crate::report::{
    NOT_MEASURED, NOT_RUN, PossibleWeakSpot, RAISE_THE_LIMIT, SWITCH, Shown, copy_is_left, failing,
    hint_in, name, no_test_loads, rank, stopped_at_time_limit, unreliable,
};
use crate::runs::{self, RunId, SavedMutant, SavedResult, SavedRun, results_of};
use crate::rust::build::BuildFolders;
use crate::schedule::{Failure, Progress, Results};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Every change that the run had missed, or that was a possible weak spot in it, is in exactly one of
/// the lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct VerifyReport {
    /// Relative to the project folder.
    pub file: String,
    /// The run that was checked. It stays as it is, and so do the numbers of its changes.
    pub run: String,
    /// The whole check, from the start.
    pub seconds: u64,
    /// Changes that the tests notice now.
    pub now_caught: Vec<Change>,
    /// Changes that were tested again and still no test notices, worst first.
    pub still_missed: Vec<Change>,
    /// Possible weak spots: changes that were tested again and that no test that works notices, while
    /// a test that was left out could. The work is not finished: repair those tests first. Each
    /// has them in its hint. Absent when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub still_possible: Vec<Change>,
    /// Tests that fail without any change to the code, so they were left out. Absent when there are
    /// none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing_tests: Vec<String>,
    /// Changes of code that is not there any more or is written otherwise, so they were not
    /// tested. That says nothing about the tests.
    pub gone: Vec<Change>,
    /// Changes that could still be made and for which there is no result, with the reason.
    pub unknown: Vec<UnknownChange>,
    /// Changes that somebody has set aside, which are not tested.
    pub ignored: usize,
    /// Changes that had no result in that run either, which are not tested.
    pub not_checked: usize,
    /// The check stopped before every result was in.
    pub partial: bool,
    /// What you should know about the project and its tests.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Change {
    /// Its number in the run.
    pub number: u32,
    /// Where it is now, or where it was when it is gone.
    pub line: u32,
    pub function: String,
    pub mutator: Mutator,
    pub original: String,
    pub replacement: String,
    /// What the tests do not notice, as in the text, or which tests to repair. Only for still missed
    /// changes and possible weak spots.
    pub hint: Option<String>,
}

impl Change {
    pub(crate) fn possible(spot: &PossibleWeakSpot) -> Change {
        Change {
            number: spot.number,
            line: spot.line,
            function: spot.function.clone(),
            mutator: spot.mutator,
            original: spot.original.clone(),
            replacement: spot.replacement.clone(),
            hint: Some(spot.why.clone()),
        }
    }

    /// As the run knows it: the code without layout, on the line it had then.
    pub(crate) fn as_it_was(saved: &SavedMutant) -> Change {
        Change {
            number: saved.number,
            line: saved.line,
            function: saved.key.function.clone(),
            mutator: saved.key.mutator,
            original: saved.key.original.clone(),
            replacement: saved.key.replacement.clone(),
            hint: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct UnknownChange {
    #[serde(flatten)]
    pub change: Change,
    pub reason: String,
}

/// Why each of these is not made from the code of now, or nothing when its code is gone.
pub(crate) fn why_not_made(
    absent: &[&MutantKey],
    source: &str,
    file: &Path,
    language: Language,
    found: &Found,
    made: &HashMap<MutantKey, &Mutant>,
) -> Result<Vec<Option<String>>, AuditError> {
    if absent.is_empty() {
        return Ok(Vec::new());
    }
    // A key without the count of equal ones.
    let uncounted = |key: &MutantKey| MutantKey {
        occurrence: 0,
        of: 0,
        ..key.clone()
    };
    let made_uncounted: HashSet<MutantKey> = made.keys().map(uncounted).collect();
    let skipped = skipped_places(source, &found.skipped);
    let places = keys(source, file, language, &skipped)?;
    let why = |key: &&MutantKey| {
        if made_uncounted.contains(&uncounted(key)) {
            return Some(OTHER_COUNT.to_string());
        }
        let place = (places.iter().zip(&found.skipped)).find(|(place, _)| {
            // Nobody knows the rest of the key of what was not made.
            place.statement == key.statement
                && place.mutator == key.mutator
                && place.original == key.original
        });
        place.map(|(_, skipped)| format!("{SWITCH}: {}", skipped.reason))
    };
    Ok(absent.iter().map(why).collect())
}

/// What has become of a change that the run had missed.
enum Now<'a> {
    /// It is still made, and this came out.
    Made(&'a Mutant, Option<&'a SavedResult>),
    /// Its code is still there, but nothing has tested it.
    NotMade(String),
    Gone,
}

/// For a change that no test runs the code of. The other hints say what the tests do not notice.
const NOT_REACHED_HINT: &str = "None of the tests that ran reaches this code.";
/// For a part of a pattern. A test can get to the rest of it.
const NOT_USED_HINT: &str = "None of the tests that ran uses this value here.";
/// When another part may take the value as well.
const NOT_NEEDED_HINT: &str = "None of the tests that ran uses a value here that only this takes.";

pub(crate) fn not_reached_hint(mutant: &Mutant) -> &'static str {
    match mutant.place {
        Place::Pattern { overlaps: true, .. } => NOT_NEEDED_HINT,
        Place::Pattern { .. } => NOT_USED_HINT,
        _ => NOT_REACHED_HINT,
    }
}

const OTHER_COUNT: &str = "this change stands another number of times in its function now, so which one it was is not known";

/// Tests again what survived or was not reached in this run. The time limit is that of
/// `chaos.toml` without one, and counts from here.
pub async fn verify(
    run: &RunId,
    time_limit: Option<Duration>,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<VerifyReport, AuditError> {
    let began = Instant::now();
    let run = blocking({
        let id = run.clone();
        move || runs::load(&id)
    })
    .await??;
    let location = locate(&run.file, user)?;
    let mut report = VerifyReport::empty(&run, shown_name(&location.file, &location.root));
    let ignored = blocking({
        let root = location.root.clone();
        move || load_ignored(&root)
    })
    .await??;
    let of_file = ignored.of_file(&report.file);
    // What is ignored by now is not tested, whatever that run says.
    let is_ignored = |m: &SavedMutant| of_file.contains_key(&m.key);
    let was_ignored = |m: &SavedMutant| matches!(m.result, SavedResult::Ignored { .. });
    let mutants = run.mutants.iter();
    report.ignored = (mutants.clone())
        .filter(|m| (is_missed(&m.result) || was_ignored(m)) && is_ignored(m))
        .count();
    // Then it had no result either.
    report.not_checked += (mutants.clone())
        .filter(|m| was_ignored(m) && !is_ignored(m))
        .count();
    let missed: Vec<SavedMutant> = mutants
        .filter(|m| is_missed(&m.result) && !is_ignored(m))
        .cloned()
        .collect();
    if missed.is_empty() {
        // Otherwise the notes come from the project, which has those of `locate` too.
        report.notes = location.notes;
        return Ok(report);
    }

    let mut notes = location.notes.clone();
    let builds = Arc::new(BuildFolders::default());
    let tested = async {
        let mut settings = load_settings(&location.root)?;
        if let Some(limit) = time_limit {
            settings.time_limit = limit;
        }
        // What is made has to be what that run made, or a change would look gone because of a
        // setting that changed since.
        settings.strings = run.strings;
        settings.mutations_off.clone_from(&run.mutations_off);
        let job = Job {
            user,
            subset: Subset {
                lines: None,
                changed: None,
                only: Some(missed.iter().map(|m| m.key.clone()).collect()),
                ignored: of_file.keys().cloned().collect(),
            },
            settings,
            began,
            reuse: Reuse::Never,
            builds: &builds,
            machine: &Machine::now,
        };
        let language = location.language;
        let tested = job
            .run(location, stop.clone(), any(&progress), &mut notes)
            .await?;
        let compare = move || {
            let mut report = report;
            report.compare(&missed, &tested, language)?;
            if stop.is_cancelled() {
                return Err(Failure::Cancelled.into());
            }
            report.add_notes(&tested, language);
            Ok::<_, AuditError>(report)
        };
        blocking(compare).await?
    }
    .await;
    remove_builds(builds).await?;
    let mut report = tested.map_err(|error: AuditError| error.noted(&notes))?;
    notes.append(&mut report.notes);
    report.notes = notes;
    report.seconds = began.elapsed().as_secs();
    Ok(report)
}

fn is_missed(result: &SavedResult) -> bool {
    matches!(
        result,
        SavedResult::Survived { .. } | SavedResult::NotReached | SavedResult::Possible { .. }
    )
}

fn has_no_result(result: &SavedResult) -> bool {
    matches!(
        result,
        SavedResult::NotMeasured { .. }
            | SavedResult::NotRun { .. }
            | SavedResult::CouldNotBeSwitched { .. }
    )
}

impl VerifyReport {
    fn empty(run: &SavedRun, file: String) -> VerifyReport {
        VerifyReport {
            file,
            run: run.id.to_string(),
            seconds: 0,
            now_caught: Vec::new(),
            still_missed: Vec::new(),
            still_possible: Vec::new(),
            failing_tests: Vec::new(),
            gone: Vec::new(),
            unknown: Vec::new(),
            ignored: 0,
            not_checked: (run.mutants.iter())
                .filter(|m| has_no_result(&m.result))
                .count(),
            partial: false,
            notes: Vec::new(),
        }
    }

    /// Puts each of `missed` in its list.
    fn compare(
        &mut self,
        missed: &[SavedMutant],
        tested: &Tested,
        language: Language,
    ) -> Result<(), AuditError> {
        self.partial = !tested.all_looked_at || tested.results.as_ref().is_some_and(|r| r.partial);
        if !tested.all_looked_at {
            for saved in missed {
                self.add(saved, Now::NotMade(STILL_LOOKING.to_string()), language);
            }
            return Ok(());
        }
        let (source, file) = (&tested.read.source, &tested.project.file);
        let found = &tested.read.found;
        let made = by_key(source, file, language, &found.mutants)?;
        let results = (tested.results.as_ref())
            .map(|results| results_of(&tested.read.chosen, results, &tested.left_out))
            .unwrap_or_default();

        let mut absent = Vec::new();
        for saved in missed {
            match made.get(&saved.key) {
                Some(mutant) => {
                    let now = Now::Made(mutant, results.get(&mutant.id));
                    self.add(saved, now, language);
                }
                None => absent.push(saved),
            }
        }
        let keys: Vec<&MutantKey> = absent.iter().map(|saved| &saved.key).collect();
        let reasons = why_not_made(&keys, source, file, language, found, &made)?;
        for (saved, reason) in absent.into_iter().zip(reasons) {
            self.add(saved, reason.map_or(Now::Gone, Now::NotMade), language);
        }
        for list in [&mut self.now_caught, &mut self.gone] {
            list.sort_by_key(|change| change.number);
        }
        self.unknown.sort_by_key(|unknown| unknown.change.number);
        for list in [&mut self.still_missed, &mut self.still_possible] {
            list.sort_by_key(|change| (rank(change.mutator), change.line, change.number));
        }
        Ok(())
    }

    fn add(&mut self, saved: &SavedMutant, now: Now<'_>, language: Language) {
        let then = || Change::as_it_was(saved);
        let (mutant, result) = match now {
            Now::Made(mutant, result) => (mutant, result),
            Now::NotMade(reason) => {
                let change = then();
                self.unknown.push(UnknownChange { change, reason });
                return;
            }
            Now::Gone => {
                self.gone.push(then());
                return;
            }
        };
        let change = Change {
            number: saved.number,
            line: mutant.line,
            function: mutant.function.clone(),
            mutator: mutant.mutator,
            original: mutant.original.clone(),
            replacement: mutant.replacement.clone(),
            hint: None,
        };
        let reason = match result {
            Some(SavedResult::Killed { .. } | SavedResult::TimedOut) => {
                self.now_caught.push(change);
                return;
            }
            Some(SavedResult::Survived { .. }) => {
                let hint = Some(hint_in(mutant, language).to_string());
                self.still_missed.push(Change { hint, ..change });
                return;
            }
            Some(SavedResult::NotReached) => {
                let hint = Some(not_reached_hint(mutant).to_string());
                self.still_missed.push(Change { hint, ..change });
                return;
            }
            Some(SavedResult::Possible { reach, tests }) => {
                let hint = Some(why(*reach, tests));
                self.still_possible.push(Change { hint, ..change });
                return;
            }
            Some(SavedResult::NotMeasured { reason }) => format!("{NOT_MEASURED}: {reason}"),
            Some(SavedResult::NotRun { reason }) => format!("{NOT_RUN}: {reason}"),
            Some(SavedResult::CouldNotBeSwitched { reason }) => format!("{SWITCH}: {reason}"),
            // Ignored ones are not tested, so this check never gives one.
            Some(SavedResult::Ignored { .. }) | None => NOT_RUN.to_string(),
        };
        self.unknown.push(UnknownChange { change, reason });
    }

    /// What an audit says about its tests in lines of their own.
    fn add_notes(&mut self, tested: &Tested, language: Language) {
        if self.partial {
            let at_limit = |results: &Results| stopped_at_time_limit(results);
            self.notes
                .push(if tested.results.as_ref().is_none_or(at_limit) {
                    format!("Partial: stopped at the time limit. {RAISE_THE_LIMIT}")
                } else {
                    "Partial: stopped early.".to_string()
                });
        }
        if let Some(results) = &tested.results {
            if results.no_test_loads_file {
                self.notes.push(no_test_loads(language).to_string());
            }
            self.failing_tests.clone_from(&results.failing_tests);
            if !results.unreliable_tests.is_empty() {
                self.notes.push(unreliable(&results.unreliable_tests));
            }
        }
        if let Some(folder) = &tested.left_behind {
            self.notes.push(copy_is_left(&folder.display().to_string()));
        }
    }

    fn checked(&self) -> usize {
        self.now_caught.len()
            + self.still_missed.len()
            + self.still_possible.len()
            + self.gone.len()
            + self.unknown.len()
    }
}

/// The places that Chaos leaves alone, as if each had a mutant, so that they have keys.
fn skipped_places(source: &str, skipped: &[Skipped]) -> Vec<Mutant> {
    let place = |(skipped, id): (&Skipped, u32)| Mutant {
        id,
        mutator: skipped.mutator,
        line: skipped.line,
        column: 1,
        function: String::new(),
        original: source[skipped.span.start..skipped.span.end].to_string(),
        replacement: String::new(),
        span: skipped.span,
        place: Place::Expression,
        default_value: false,
        compared: None,
        answer: None,
        written: None,
    };
    skipped.iter().zip(1..).map(place).collect()
}

impl Shown for VerifyReport {
    fn notes(&self) -> &[String] {
        &self.notes
    }

    fn text(&self) -> String {
        let mut out = format!(
            "{}   run {} checked again   {}s\n",
            self.file, self.run, self.seconds
        );
        if self.checked() == 0 && self.ignored > 0 {
            out.push_str("No test ran: what that run had missed is ignored now.\n");
        } else if self.checked() == 0 && self.not_checked > 0 {
            // Some changes were not measured then, so it cannot be said that nothing was missed.
            out.push_str("That run had no missed change to check, so no test ran.\n");
        } else if self.checked() == 0 {
            out.push_str("That run had missed nothing, so no test ran.\n");
        } else {
            let possible = match self.still_possible.len() {
                0 => String::new(),
                1 => " 1 still a possible weak spot,".to_string(),
                n => format!(" {n} still possible weak spots,"),
            };
            let _ = writeln!(
                out,
                "{} now caught, {} still missed,{possible} {} gone, {} unknown",
                self.now_caught.len(),
                self.still_missed.len(),
                self.gone.len(),
                self.unknown.len()
            );
        }
        if !self.still_possible.is_empty() {
            let _ = writeln!(
                out,
                "Not finished: no test that works notices {}, and a test that Chaos left out could. \
                 Repair the tests that were left out, and check this run again.",
                match self.still_possible.len() {
                    1 => "that possible weak spot",
                    _ => "those possible weak spots",
                }
            );
        }
        if !self.failing_tests.is_empty() {
            let _ = writeln!(out, "{}", failing(&self.failing_tests));
        }
        if self.ignored > 0 {
            let _ = writeln!(out, "{} ignored.", self.ignored);
        }
        if self.not_checked > 0 {
            let _ = writeln!(
                out,
                "Not checked: {} that had no result in that run either.",
                self.not_checked
            );
        }
        for note in &self.notes {
            let _ = writeln!(out, "{note}");
        }

        list(&mut out, "Now caught", &self.now_caught);
        list(&mut out, "Still missed, worst first", &self.still_missed);
        let possible = "Still possible weak spots, worst first";
        list(&mut out, possible, &self.still_possible);
        let gone = "Gone, because this code has changed (the line is where it was)";
        list(&mut out, gone, &self.gone);
        let mut reasons: Vec<&str> = Vec::new();
        for UnknownChange { reason, .. } in &self.unknown {
            if !reasons.contains(&reason.as_str()) {
                reasons.push(reason);
            }
        }
        for reason in reasons {
            let of_reason = self.unknown.iter().filter(|u| u.reason == reason);
            let changes: Vec<Change> = of_reason.map(|u| u.change.clone()).collect();
            let title = format!("Unknown, {reason}");
            list(&mut out, &title, &changes);
        }
        out
    }
}

/// One line for each change. A hint comes once below the changes of one place that share it.
pub(crate) fn list(out: &mut String, title: &str, changes: &[Change]) {
    if changes.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{title}:");
    let width = |of: &dyn Fn(&Change) -> usize| changes.iter().map(of).max().unwrap_or(0);
    let w_line = width(&|c| c.line.to_string().len());
    let w_function = width(&|c| c.function.chars().count());
    let w_kind = width(&|c| name(c.mutator).len());
    for (index, change) in changes.iter().enumerate() {
        let _ = writeln!(
            out,
            " line {:<w_line$}  {:<w_function$}   {:<w_kind$}   {}  ->  {}   #{}",
            change.line,
            change.function,
            name(change.mutator),
            change.original,
            change.replacement,
            change.number
        );
        let place = |c: &Change| (c.line, c.mutator, c.original.clone(), c.hint.clone());
        let goes_on = (changes.get(index + 1)).is_some_and(|next| place(next) == place(change));
        if let Some(hint) = &change.hint
            && !goes_on
        {
            let _ = writeln!(out, "          {hint}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::left_out::{Named, Reach};
    use crate::mutant::Span;

    fn mutant(id: u32, replacement: &str) -> Mutant {
        Mutant {
            id,
            mutator: Mutator::Boundary,
            line: 12,
            column: 8,
            function: "f".into(),
            original: "a > b".into(),
            replacement: replacement.into(),
            span: Span { start: 0, end: 5 },
            place: Place::Expression,
            default_value: false,
            compared: None,
            answer: None,
            written: None,
        }
    }

    fn saved(number: u32, replacement: &str) -> SavedMutant {
        SavedMutant {
            number,
            key: MutantKey {
                function: "f".into(),
                statement: "if a>b".into(),
                mutator: Mutator::Boundary,
                original: "a>b".into(),
                replacement: replacement.into(),
                occurrence: 1,
                of: 1,
            },
            line: 3,
            result: SavedResult::NotReached,
            measured_in: None,
        }
    }

    fn empty(results: Vec<SavedResult>) -> VerifyReport {
        let mutants = results.into_iter().zip(1..).map(|(result, number)| {
            let saved = saved(number, "a<b");
            SavedMutant { result, ..saved }
        });
        let run = SavedRun {
            version: runs::VERSION,
            source: None,
            covered: 0,
            id: "7f3a2c".parse().unwrap(),
            saved_at: 0,
            root: "/p".into(),
            file: "/p/a.py".into(),
            strings: false,
            mutations_off: vec![],
            partial: false,
            left_tests_out: false,
            complete: true,
            limit: runs::Limit::default(),
            fingerprint: None,
            notes: Vec::new(),
            test_files_left_out: 0,
            test_files_not_tried: 0,
            no_test_loads_file: false,
            failing_tests: Vec::new(),
            unreliable_tests: Vec::new(),
            still_running: None,
            mutants: mutants.collect(),
            skipped: None,
        };
        VerifyReport::empty(&run, "a.py".into())
    }

    fn reason() -> String {
        "why".into()
    }

    #[test]
    fn only_a_test_that_noticed_it_makes_a_change_caught() {
        let results = [
            Some(SavedResult::Killed { test: "t".into() }),
            Some(SavedResult::TimedOut),
            Some(SavedResult::Survived { tests_run: 2 }),
            Some(SavedResult::NotReached),
            Some(SavedResult::NotMeasured { reason: reason() }),
            Some(SavedResult::NotRun { reason: reason() }),
            Some(SavedResult::CouldNotBeSwitched { reason: reason() }),
            None,
        ];
        let mut report = empty(vec![]);
        for (result, number) in results.iter().zip(1..) {
            // The number is that of the run, also when the mutant has another one now.
            let now = mutant(number + 100, "a >= b");
            let now = Now::Made(&now, result.as_ref());
            report.add(&saved(number, "a>=b"), now, Language::Python);
        }
        report.add(&saved(9, "a>=b"), Now::Gone, Language::Python);
        let not_made = Now::NotMade(reason());
        report.add(&saved(10, "a>=b"), not_made, Language::Python);

        let numbers = |list: &[Change]| list.iter().map(|c| c.number).collect::<Vec<_>>();
        assert_eq!(numbers(&report.now_caught), [1, 2]);
        assert_eq!(numbers(&report.still_missed), [3, 4]);
        assert_eq!(numbers(&report.gone), [9]);
        let unknown = report.unknown.iter();
        let unknown: Vec<_> = unknown
            .map(|u| (u.change.number, u.reason.as_str()))
            .collect();
        assert_eq!(
            unknown,
            [
                (5, "not measured: why"),
                (6, "not run: why"),
                (7, "could not be switched: why"),
                (8, "not run"),
                (10, "why"),
            ]
        );
        // Where it is now, and where it was when it is not made any more.
        assert_eq!(report.now_caught[0].line, 12);
        assert_eq!(report.now_caught[0].original, "a > b");
        assert_eq!(report.gone[0].line, 3);
        let hints = |list: &[Change]| list.iter().map(|c| c.hint.clone()).collect::<Vec<_>>();
        let limit = "No test notices what happens exactly on this limit.";
        let unreached = "None of the tests that ran reaches this code.";
        let missed = [Some(limit.to_string()), Some(unreached.to_string())];
        assert_eq!(hints(&report.still_missed), missed);
        assert_eq!(hints(&report.now_caught), [None, None]);
        assert_eq!(hints(&report.gone), [None]);
        assert!(report.unknown.iter().all(|u| u.change.hint.is_none()));
    }

    #[test]
    fn a_possible_weak_spot_is_not_finished() {
        let possible = SavedResult::Possible {
            reach: Reach::Only,
            tests: Named::of(["test_b"]),
        };
        let mut report = empty(vec![possible.clone(), SavedResult::NotReached]);
        let now = mutant(1, "a >= b");
        let caught = SavedResult::TimedOut;
        report.add(
            &saved(1, ""),
            Now::Made(&now, Some(&possible)),
            Language::Python,
        );
        report.add(
            &saved(2, ""),
            Now::Made(&now, Some(&caught)),
            Language::Python,
        );
        assert_eq!(report.still_possible.len(), 1);
        let text = report.text();
        for wanted in [
            "1 now caught, 0 still missed, 1 still a possible weak spot, 0 gone",
            "Not finished: ",
            "Still possible weak spots",
            "Only a test that was left out runs this code: test_b.",
        ] {
            assert!(text.contains(wanted), "no {wanted:?} in {text}");
        }
        assert!(is_missed(&possible), "it is tested again");
    }

    #[test]
    fn a_part_of_a_pattern_says_what_no_test_uses() {
        let mut report = empty(vec![]);
        for overlaps in [false, true] {
            let mut now = mutant(1, "without 1");
            let span = Span { start: 0, end: 1 };
            now.place = Place::Pattern {
                whole: span,
                edit: span,
                gone: crate::mutant::Gone::Alternative,
                overlaps,
            };
            let now = Now::Made(&now, Some(&SavedResult::NotReached));
            report.add(&saved(1, "without 1"), now, Language::Rust);
        }
        let hints: Vec<_> = report
            .still_missed
            .iter()
            .map(|c| c.hint.as_deref())
            .collect();
        assert_eq!(hints, [Some(NOT_USED_HINT), Some(NOT_NEEDED_HINT)]);
    }

    #[test]
    fn what_had_no_result_is_counted_and_what_was_caught_is_not() {
        let report = empty(vec![
            SavedResult::Killed { test: "t".into() },
            SavedResult::TimedOut,
            SavedResult::NotMeasured { reason: reason() },
            SavedResult::NotRun { reason: reason() },
            SavedResult::CouldNotBeSwitched { reason: reason() },
        ]);
        assert_eq!(report.not_checked, 3);
        assert_eq!(
            report.text(),
            "a.py   run 7f3a2c checked again   0s\n\
             That run had no missed change to check, so no test ran.\n\
             Not checked: 3 that had no result in that run either.\n"
        );
        // Only a run that measured every change can have missed nothing.
        let report = empty(vec![SavedResult::Killed { test: "t".into() }]);
        assert!(
            report
                .text()
                .contains("That run had missed nothing, so no test ran."),
            "{}",
            report.text()
        );
    }

    #[test]
    fn the_text_has_the_counts_first_and_hints_only_for_what_is_missed() {
        let mut report = empty(vec![]);
        let survived = SavedResult::Survived { tests_run: 1 };
        let (killed, not_reached) = (SavedResult::TimedOut, SavedResult::NotReached);
        let made = [
            (7, "a >= b", &killed),
            (8, "a < b", &survived),
            (19, "a <= b", &survived),
            (20, "a == b", &not_reached),
        ];
        for (number, replacement, result) in made {
            let now = mutant(1, replacement);
            let now = Now::Made(&now, Some(result));
            report.add(&saved(number, ""), now, Language::Python);
        }
        report.add(&saved(21, "a!=b"), Now::Gone, Language::Python);
        for (number, reason) in [(22, "x"), (23, "y"), (24, "x")] {
            let now = Now::NotMade(reason.into());
            report.add(&saved(number, "a!=b"), now, Language::Python);
        }
        report.notes.push("A note.".into());
        let expected = "\
a.py   run 7f3a2c checked again   0s
1 now caught, 3 still missed, 1 gone, 3 unknown
A note.

Now caught:
 line 12  f   boundary   a > b  ->  a >= b   #7

Still missed, worst first:
 line 12  f   boundary   a > b  ->  a < b   #8
 line 12  f   boundary   a > b  ->  a <= b   #19
          No test notices what happens exactly on this limit.
 line 12  f   boundary   a > b  ->  a == b   #20
          None of the tests that ran reaches this code.

Gone, because this code has changed (the line is where it was):
 line 3  f   boundary   a>b  ->  a!=b   #21

Unknown, x:
 line 3  f   boundary   a>b  ->  a!=b   #22
 line 3  f   boundary   a>b  ->  a!=b   #24

Unknown, y:
 line 3  f   boundary   a>b  ->  a!=b   #23
";
        assert_eq!(report.text(), expected);
    }
}
