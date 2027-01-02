//! The report of an earlier run, made again from what was saved and the code as it is now. Nothing
//! is copied and no test runs.

use crate::audit::{AuditError, Read, read_and_find, shown_name};
use crate::config::{Settings, UserSettings};
use crate::identity::{MutantKey, Subset, by_key};
use crate::ignored::{Entry, IgnoredChange, load_ignored};
use crate::mutant::{Mutant, Outcome};
use crate::project::locate;
use crate::report::{
    Facts, LineRange, NOT_MEASURED, NOT_RUN, ReasonCount, Report, Reused, SWITCH, none_started,
    score_of,
};
use crate::runs::{SavedResult, SavedRun};
use crate::schedule::{Results, reason};
use crate::verify::{Change, UnknownChange, why_not_made};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Reopened {
    /// With the numbers of the run, on the lines of now, and with every place that has survivors.
    /// What only the audit itself knew is empty: how long it took, how many test files it used,
    /// and for Rust what the build said.
    pub report: Report,
    /// Missed changes of code that is not there any more or is written otherwise, by number.
    pub gone: Vec<Change>,
    /// Missed changes that are not made any more though their code is still there, as `verify`
    /// tells them.
    pub unknown: Vec<UnknownChange>,
    /// The changes with a result, or that are ignored, by number. They are still in the code.
    pub mutants: BTreeMap<u32, Mutant>,
    /// How many tests ran with each change that survived, by its number.
    pub tests_run: BTreeMap<u32, usize>,
    /// The code of now.
    pub source: String,
    pub root: PathBuf,
}

/// A change that was ignored in the run, and is not any more.
const WAS_IGNORED: &str = "it was ignored in that run";

/// What is ignored by now counts as ignored, whatever the run says, as it would in a new audit.
pub fn reopen(run: &SavedRun, user: &UserSettings) -> Result<Reopened, AuditError> {
    let location = locate(&run.file, user)?;
    let settings = Settings {
        strings: run.strings,
        mutations_off: run.mutations_off.clone(),
        ..Settings::default()
    };
    let ranges = |lines: &Option<Vec<LineRange>>| -> Option<Vec<RangeInclusive<u32>>> {
        (lines.as_ref()).map(|lines| lines.iter().map(|l| l.from..=l.to).collect())
    };
    let subset = Subset {
        lines: ranges(&run.limit.lines),
        changed: ranges(&run.limit.changed_lines),
        ..Subset::default()
    };
    let language = location.language;
    let Read { source, found, .. } =
        read_and_find(&location.file, language, &settings, &subset, &|| false)?;
    let made = by_key(&source, &location.file, language, &found.mutants)?;
    let name = shown_name(&location.file, &location.root);
    let ignored = load_ignored(&location.root)?;
    let ignored = ignored.of_file(&name);

    let mut mutants: Vec<Mutant> = Vec::new();
    let mut outcomes = BTreeMap::new();
    let mut now_ignored = Vec::new();
    let mut now_ignored_mutants = Vec::new();
    let mut without: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut absent = Vec::new();
    let mut tests_run = BTreeMap::new();
    let mut reused_from = Vec::new();
    for saved in &run.mutants {
        let Some(mutant) = made.get(&saved.key) else {
            if is_missed(&saved.result) {
                absent.push(saved);
            }
            continue;
        };
        // The person knows it by the number of the run.
        let mutant = Mutant {
            id: saved.number,
            ..(*mutant).clone()
        };
        if let Some(entry) = ignored.get(&saved.key) {
            now_ignored.push(IgnoredChange {
                number: mutant.id,
                line: mutant.line,
                function: mutant.function.clone(),
                mutator: mutant.mutator,
                original: mutant.original.clone(),
                replacement: mutant.replacement.clone(),
                reason: entry.reason.clone(),
            });
            now_ignored_mutants.push(mutant);
            continue;
        }
        if let Some(run) = &saved.measured_in {
            reused_from.push(Reused {
                number: saved.number,
                run: run.to_string(),
            });
        }
        let mut no_result = |kind, reason: &str| {
            *without.entry((kind, reason.to_string())).or_default() += 1;
        };
        let outcome = match &saved.result {
            SavedResult::Killed { test } => Outcome::Killed { test: test.clone() },
            SavedResult::TimedOut => Outcome::TimedOut,
            SavedResult::Survived { tests_run: ran } => {
                tests_run.insert(saved.number, *ran);
                Outcome::Survived { tests_run: *ran }
            }
            SavedResult::NotReached => Outcome::NotReached,
            SavedResult::Possible { reach, tests } => Outcome::Possible {
                reach: *reach,
                tests: tests.clone(),
            },
            SavedResult::NotMeasured { reason } => {
                no_result(NOT_MEASURED, reason);
                continue;
            }
            SavedResult::NotRun { reason } => {
                no_result(NOT_RUN, reason);
                continue;
            }
            SavedResult::CouldNotBeSwitched { reason } => {
                no_result(SWITCH, reason);
                continue;
            }
            SavedResult::Ignored { .. } => {
                no_result(NOT_RUN, WAS_IGNORED);
                continue;
            }
        };
        outcomes.insert(saved.number, outcome);
        mutants.push(mutant);
    }
    let keys: Vec<&MutantKey> = absent.iter().map(|saved| &saved.key).collect();
    let reasons = why_not_made(&keys, &source, &location.file, language, &found, &made)?;
    let (mut gone, mut unknown) = (Vec::new(), Vec::new());
    for (saved, reason) in absent.into_iter().zip(reasons) {
        let change = Change::as_it_was(saved);
        match reason {
            Some(reason) => unknown.push(UnknownChange { change, reason }),
            None => gone.push(change),
        }
    }
    let results = Results {
        outcomes,
        files_left_out: run.test_files_left_out,
        other_files_not_tried: run.test_files_not_tried,
        no_test_loads_file: run.no_test_loads_file,
        unreliable_tests: run.unreliable_tests.clone(),
        failing_tests: run.failing_tests.clone(),
        still_running: run.still_running.clone(),
        partial: run.partial,
        // Told below, from the reasons.
        has_other_reason: true,
        ..Results::default()
    };
    let mut report = Report::build(&Facts {
        file: name,
        source: &source,
        seconds: 0,
        strings: run.strings,
        lines: run.limit.lines.clone(),
        changed_lines: run.limit.changed_lines.clone(),
        diff_base: run.limit.diff_base.clone(),
        max_survivors: usize::MAX,
        workers_allowed: None,
        mutants: &mutants,
        skipped: &found.skipped,
        left_out: &[],
        covered: run.covered,
        ignored: now_ignored,
        results: Some(&results),
    });
    let time_up = (NOT_RUN, reason::TIME_UP.to_string());
    report.stopped_at_time_limit = run.partial && without.contains_key(&time_up);
    add_reasons(&mut report, without);
    report.run = Some(run.id.to_string());
    report.notes.clone_from(&run.notes);
    report.reused = reused_from.len();
    report.reused_from = reused_from;
    mutants.extend(now_ignored_mutants);
    Ok(Reopened {
        mutants: mutants.into_iter().map(|m| (m.id, m)).collect(),
        report,
        gone,
        unknown,
        tests_run,
        source,
        root: location.root,
    })
}

/// The changes without a result, whose reasons an audit has from its own words.
fn add_reasons(report: &mut Report, without: BTreeMap<(&'static str, String), usize>) {
    for ((kind, reason), count) in without {
        let not_scored = &mut report.not_scored;
        not_scored.total += count;
        report.mutants += count;
        *match kind {
            SWITCH => &mut not_scored.could_not_be_switched,
            NOT_MEASURED => &mut not_scored.not_measured,
            _ => &mut not_scored.not_run,
        } += count;
        let same = |r: &&mut ReasonCount| r.kind == kind && r.reason == reason;
        match not_scored.reasons.iter_mut().find(same) {
            Some(there) => there.count += count,
            None => not_scored.reasons.push(ReasonCount {
                kind: kind.to_string(),
                reason,
                count,
            }),
        }
    }
    let order = |r: &ReasonCount| (r.kind.clone(), r.reason.clone());
    report.not_scored.reasons.sort_by_key(order);
    let ran = report.killed + report.timed_out + report.survived + report.possible;
    if none_started(ran > 0, report.not_started() > 0) {
        report.score = None;
    }
}

fn is_missed(result: &SavedResult) -> bool {
    matches!(
        result,
        SavedResult::Survived { .. } | SavedResult::NotReached | SavedResult::Possible { .. }
    )
}

/// The results of a run in numbers, without a look at the code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Count {
    pub caught: usize,
    pub timed_out: usize,
    pub survived: usize,
    pub not_reached: usize,
    /// Possible weak spots, which are not in the score.
    pub possible: usize,
    pub ignored: usize,
    /// Not measured, not run or not switched.
    pub no_result: usize,
    /// Those of `no_result` for which nothing could be started.
    pub not_started: usize,
}

impl Count {
    /// `ignored` as `Ignored::of_file` gives it for the file of the run.
    pub fn of(run: &SavedRun, ignored: &BTreeMap<MutantKey, &Entry>) -> Count {
        let mut count = Count::default();
        for saved in &run.mutants {
            let of_kind = match &saved.result {
                _ if ignored.contains_key(&saved.key) => &mut count.ignored,
                SavedResult::Killed { .. } => &mut count.caught,
                SavedResult::TimedOut => &mut count.timed_out,
                SavedResult::Survived { .. } => &mut count.survived,
                SavedResult::NotReached => &mut count.not_reached,
                SavedResult::Possible { .. } => &mut count.possible,
                SavedResult::NotMeasured { .. }
                | SavedResult::NotRun { .. }
                | SavedResult::CouldNotBeSwitched { .. }
                | SavedResult::Ignored { .. } => &mut count.no_result,
            };
            *of_kind += 1;
            if let SavedResult::NotMeasured { reason } = &saved.result
                && !ignored.contains_key(&saved.key)
                && reason::is_no_start(reason)
            {
                count.not_started += 1;
            }
        }
        count
    }

    pub fn missed(&self) -> usize {
        self.survived + self.not_reached
    }

    /// Everything there is still to do: what is missed and what is a possible weak spot.
    pub fn open(&self) -> usize {
        self.missed() + self.possible
    }

    pub fn scored(&self) -> usize {
        self.caught + self.timed_out + self.missed()
    }

    fn none_started(&self) -> bool {
        let ran = self.caught + self.timed_out + self.survived + self.possible;
        none_started(ran > 0, self.not_started > 0)
    }

    pub fn score(&self) -> Option<u8> {
        if self.none_started() {
            return None;
        }
        score_of((self.caught + self.timed_out) as u64, self.missed() as u64)
    }

    /// When all possible weak spots are missed.
    pub fn lowest_score(&self) -> Option<u8> {
        if self.none_started() {
            return None;
        }
        let caught = self.caught + self.timed_out;
        score_of(caught as u64, self.open() as u64)
    }

    pub fn add(&mut self, other: &Count) {
        self.caught += other.caught;
        self.timed_out += other.timed_out;
        self.survived += other.survived;
        self.not_reached += other.not_reached;
        self.possible += other.possible;
        self.ignored += other.ignored;
        self.no_result += other.no_result;
        self.not_started += other.not_started;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::audit::find_in;
    use crate::identity::keys;
    use crate::project::Language;
    use crate::runs::{Limit, RunId, SavedMutant, VERSION};
    use std::fs;
    use std::path::Path;

    const PYTHON: &str = "def discount(amount):\n    if amount > 100 and amount < 900:\n        return amount - 10\n    return amount\n";
    const TYPESCRIPT: &str = "export function discount(amount: number): number {\n  if (amount > 100 && amount < 900) {\n    return amount - 10;\n  }\n  return amount;\n}\n";
    const PHP: &str = "<?php\nfunction discount(int $amount): int {\n    if ($amount > 100 && $amount < 900) {\n        return $amount - 10;\n    }\n    return $amount;\n}\n";
    const RUST: &str = "pub fn discount(amount: i32) -> i32 {\n    if amount > 100 && amount < 900 {\n        return amount - 10;\n    }\n    match amount {\n        1 | 2 => 3,\n        _ => amount,\n    }\n}\n";

    struct Sample {
        tmp: tempfile::TempDir,
        run: SavedRun,
        /// As the audit gave it.
        report: Report,
    }

    impl Sample {
        fn user(&self) -> UserSettings {
            UserSettings {
                allowed_folders: vec![self.run.root.clone()],
                allow_project_commands: false,
                languages_off: Vec::new(),
                host: crate::host::HostCheck::default(),
            }
        }

        fn reopen(&self) -> Reopened {
            reopen(&self.run, &self.user()).unwrap()
        }

        fn write(&self, text: &str) {
            fs::write(&self.run.file, text).unwrap();
        }
    }

    /// A run that nothing has tested: every fifth change has the same kind of result.
    fn sample(name: &str, source: &str, others: &[(&str, &str)]) -> Sample {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let file = root.join(name);
        for (name, text) in others.iter().chain(&[(name, source)]) {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let language = Language::of(Path::new(name)).unwrap();
        let settings = Settings::default();
        let found = find_in(source, &file, language, &settings, &|| false).unwrap();
        assert!(found.mutants.len() > 9, "{name}");
        let outcome = |mutant: &Mutant| match mutant.id % 5 {
            0 => Outcome::Killed { test: "t".into() },
            1 | 2 => Outcome::Survived { tests_run: 4 },
            3 => Outcome::NotReached,
            _ => Outcome::NotRun {
                reason: reason::TIME_UP,
            },
        };
        let results = Results {
            outcomes: found.mutants.iter().map(|m| (m.id, outcome(m))).collect(),
            files_left_out: 1,
            partial: true,
            ..Results::default()
        };
        let mut report = Report::build(&Facts {
            file: name.to_string(),
            source,
            seconds: 0,
            strings: false,
            lines: None,
            changed_lines: None,
            diff_base: None,
            max_survivors: usize::MAX,
            workers_allowed: None,
            mutants: &found.mutants,
            skipped: &found.skipped,
            covered: 2,
            left_out: &[],
            ignored: Vec::new(),
            results: Some(&results),
        });
        report.run = Some("7f3a2c".into());
        report.notes = vec!["A note.".into()];
        let keys = keys(source, &file, language, &found.mutants).unwrap();
        let mutants = found
            .mutants
            .iter()
            .zip(keys)
            .map(|(mutant, key)| SavedMutant {
                number: mutant.id,
                key,
                line: mutant.line,
                result: (&results.outcomes[&mutant.id]).into(),
                measured_in: None,
            });
        let run = SavedRun {
            version: VERSION,
            source: None,
            covered: report.covered,
            id: "7f3a2c".parse().unwrap(),
            saved_at: 1,
            mutants: mutants.collect(),
            root,
            file,
            strings: false,
            mutations_off: Vec::new(),
            partial: true,
            left_tests_out: true,
            complete: false,
            limit: Limit::default(),
            fingerprint: None,
            notes: report.notes.clone(),
            test_files_left_out: 1,
            test_files_not_tried: 0,
            no_test_loads_file: false,
            failing_tests: Vec::new(),
            unreliable_tests: Vec::new(),
            still_running: None,
            skipped: None,
        };
        Sample { tmp, run, report }
    }

    /// A run with this id, for a test that needs no more than its counts.
    pub(crate) fn run_of(root: &Path, id: &RunId) -> SavedRun {
        SavedRun {
            id: id.clone(),
            root: root.to_path_buf(),
            ..python().run
        }
    }

    fn python() -> Sample {
        sample("price.py", PYTHON, &[])
    }

    #[test]
    fn a_run_gives_the_report_of_its_audit_again() {
        let manifest = "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
        let samples = [
            python(),
            sample("src/price.ts", TYPESCRIPT, &[("package.json", "{}")]),
            sample("src/price.php", PHP, &[("composer.json", "{}")]),
            sample("src/lib.rs", RUST, &[("Cargo.toml", manifest)]),
        ];
        for sample in samples {
            let again = sample.reopen();
            let as_json = |report: &Report| serde_json::to_value(report).unwrap();
            assert_eq!(as_json(&again.report), as_json(&sample.report));
            assert!(!again.report.survivors.is_empty());
            assert_eq!(again.gone, []);
            let ran = again.tests_run.values().copied();
            assert_eq!(ran.collect::<Vec<_>>(), vec![4; sample.report.survived]);
            let count = Count::of(&sample.run, &BTreeMap::new());
            assert_eq!(count.score(), sample.report.score);
            assert_eq!(count.survived, sample.report.survived);
            assert_eq!(count.not_reached, sample.report.not_reached);
        }
    }

    #[test]
    fn code_that_moved_is_on_its_line_of_now_and_code_that_changed_is_gone() {
        let sample = python();
        let missed = sample.report.survived + sample.report.not_reached;
        sample.write(&format!("# new\n\n{}", PYTHON.replace("- 10", "- 20")));
        let again = sample.reopen();
        // The line itself, and the blocks that it is a part of.
        assert!(again.gone.iter().any(|change| change.line == 3));
        let all_there = again
            .gone
            .iter()
            .all(|change| [2, 3].contains(&change.line));
        assert!(all_there, "{:?}", again.gone);
        let report = &again.report;
        assert_eq!(
            report.survived + report.not_reached + again.gone.len(),
            missed
        );
        let boundary = |report: &Report| {
            let mut places = report.survivors.iter();
            let place = places.find(|s| s.original.starts_with("amount >")).unwrap();
            (place.line, place.numbers.clone())
        };
        let (line, numbers) = boundary(&sample.report);
        assert_eq!(again.mutants[&numbers[0]].line, line + 2);
        assert_eq!(boundary(report), (line + 2, numbers));
        assert!(again.source.starts_with("# new"));
        drop(sample.tmp);
    }

    #[test]
    fn code_that_is_there_twice_by_now_is_not_gone() {
        let sample = python();
        let line = "    if amount > 100 and amount < 900:\n";
        assert!(PYTHON.contains(line));
        let twice = format!("{line}        pass\n{line}");
        sample.write(&PYTHON.replacen(line, &twice, 1));
        let detail = crate::tui::detail_for_tests(&sample.reopen());
        let words = format!("{:?}", detail.places);
        assert!(words.contains("another number of times"), "{words}");
    }

    #[test]
    fn a_run_of_which_nothing_could_be_started_has_no_score() {
        let mut sample = python();
        for (at, saved) in sample.run.mutants.iter_mut().enumerate() {
            saved.result = match at {
                0 => SavedResult::NotReached,
                _ => SavedResult::NotMeasured {
                    reason: reason::NO_JOB.to_string(),
                },
            };
        }
        let report = sample.reopen().report;
        assert_eq!((report.not_reached, report.score), (1, None));
        let count = Count::of(&sample.run, &BTreeMap::new());
        assert_eq!((count.score(), count.lowest_score()), (None, None));
    }

    #[test]
    fn what_is_ignored_since_the_run_does_not_count_any_more() {
        let sample = python();
        let place = &sample.report.survivors[0];
        let saved = (sample.run.mutants.iter())
            .find(|m| m.number == place.numbers[0])
            .unwrap();
        let mut entry = serde_json::to_value(&saved.key).unwrap();
        entry["file"] = "price.py".into();
        entry["reason"] = "Never occurs.".into();
        let text = serde_json::json!({"version": 1, "ignored": [entry]}).to_string();
        fs::create_dir(sample.run.root.join(".chaos")).unwrap();
        fs::write(sample.run.root.join(".chaos/ignored.json"), text).unwrap();
        let again = sample.reopen();
        assert_eq!(again.report.survived, sample.report.survived - 1);
        assert_eq!(again.report.mutants, sample.report.mutants);
        assert_eq!(again.report.ignored_mutants[0].number, saved.number);
        assert_eq!(again.report.ignored_mutants[0].reason, "Never occurs.");
        let ignored = load_ignored(&sample.run.root).unwrap();
        let count = Count::of(&sample.run, &ignored.of_file("price.py"));
        assert_eq!((count.ignored, count.survived), (1, again.report.survived));
        assert_eq!(count.score(), again.report.score);
    }
}
