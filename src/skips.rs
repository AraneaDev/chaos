//! The tests that were skipped in the run without a change, and when a report tells of them.
//!
//! Such a test can be the only one that reaches a change, or the only one that notices it. Then the
//! score is lower than on a machine where the test does run.

use crate::audit::FROM_RUN;
use crate::mutant::Outcome;
use crate::tui::{HIDDEN, is_hidden};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// How many tests a note names.
const NAMED: usize = 3;
/// And how many characters of a name or a reason.
const LONGEST: usize = 120;
/// How long the sentence is that comes with every file where something survives.
const SHORT: usize = 160;

/// Why a test was skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Skip {
    /// What the runner says about it, empty when it says nothing.
    #[serde(default)]
    pub why: String,
    /// The project turns it off everywhere, as far as the runner tells, such as with `#[ignore]`.
    #[serde(default)]
    pub always: bool,
}

/// What was skipped as a whole, before the runner came to its tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedGroup {
    /// A test file or a class.
    pub name: String,
    /// How many tests it has, `None` when the runner did not get to see them.
    #[serde(default)]
    pub tests: Option<usize>,
    pub why: String,
}

/// The tests of an audit, by name, each with why it did not run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skips {
    /// `None` for a test that did run.
    tests: BTreeMap<String, Option<Skip>>,
    groups: BTreeMap<String, SkippedGroup>,
    /// Those of test files that do not seem to load the audited file. What they would reach is not
    /// known.
    others: BTreeMap<String, SkippedGroup>,
}

/// What was skipped, with what a report says of it. Saved with a run, for an audit that uses its
/// results again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedTests {
    pub note: String,
    /// The run in which they were skipped, when it was an earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<String>,
    /// With those that did run.
    total: usize,
    tests: BTreeMap<String, Skip>,
    groups: BTreeMap<String, SkippedGroup>,
    others: BTreeMap<String, SkippedGroup>,
    /// Whether some change was not reached without them. Follows from the outcomes, so it is not
    /// saved.
    #[serde(skip)]
    is_unreached: bool,
}

impl Skips {
    /// A test that runs more than once only counts as skipped when it never did run.
    pub fn add(&mut self, name: String, skip: Option<Skip>) {
        let known = self.tests.entry(name).or_insert_with(|| skip.clone());
        if skip.is_none() {
            *known = None;
        }
    }

    pub fn add_group(&mut self, group: SkippedGroup) {
        self.groups.insert(group.name.clone(), group);
    }

    /// A test of a file that does not seem to load the audited file and reached nothing in it. That
    /// others of the file ran says little: a program that is asked for its version does not come to
    /// what the skipped ones would start it for. One that is always off is left out: nothing says
    /// that it matters.
    pub fn add_other(&mut self, name: String, skip: Option<Skip>) {
        if let Some(Skip { why, always: false }) = skip {
            self.add_other_group(SkippedGroup {
                name,
                tests: Some(1),
                why,
            });
        }
    }

    /// The same for what was skipped as a whole.
    pub fn add_other_group(&mut self, group: SkippedGroup) {
        self.others.insert(group.name.clone(), group);
    }

    pub fn skipped(&self) -> SkippedTests {
        let tests = self.tests.iter();
        SkippedTests {
            note: String::new(),
            run: None,
            total: sum(self.groups.values().filter_map(|group| group.tests))
                .saturating_add(self.tests.len()),
            tests: tests
                .filter_map(|(name, skip)| Some((name.clone(), skip.clone()?)))
                .collect(),
            groups: self.groups.clone(),
            others: self.others.clone(),
            is_unreached: false,
        }
    }
}

impl SkippedTests {
    /// Marks it as of this earlier run, unless it is of one before that.
    pub fn of_run(mut self, run: &str) -> SkippedTests {
        self.run.get_or_insert_with(|| run.to_string());
        self
    }

    /// Whether these can have changed one of the outcomes that were measured without them. One that
    /// the project turns off everywhere is no surprise, so that only counts when some change is not
    /// reached.
    fn matters(&self, has: Has) -> bool {
        let depends = !self.groups.is_empty() || self.tests.values().any(|skip| !skip.always);
        let is_main = !self.tests.is_empty() || !self.groups.is_empty();
        match has {
            Has::NotReached => is_main || !self.others.is_empty(),
            Has::Survivors => depends,
            Has::Neither => false,
        }
    }

    /// What a report says of the skipped tests, `None` when they cannot have changed the result.
    /// Each of `sources` is what was skipped in a run, with the outcomes that come from it: this
    /// audit first, then earlier runs, the newest first. With `scored` it says what this does to
    /// the score.
    pub fn told(sources: Vec<(SkippedTests, Vec<&Outcome>)>, scored: bool) -> Option<SkippedTests> {
        let mut all: Option<SkippedTests> = None;
        for (mut skipped, outcomes) in sources {
            let has = Has::of(&outcomes);
            if !skipped.matters(has) {
                continue;
            }
            skipped.is_unreached = has == Has::NotReached;
            if !skipped.is_unreached {
                skipped.others.clear();
            }
            match &mut all {
                None => all = Some(skipped),
                Some(all) => all.absorb(skipped),
            }
        }
        let mut all = all?;
        all.forget_known_others();
        all.note = all.text(1, scored);
        Some(all)
    }

    /// The one note for the audits of several files, `None` when there is nothing to say. Each test
    /// is in it once, also when it was skipped for every file.
    pub fn told_of_files(files: Vec<(String, SkippedTests)>) -> Option<String> {
        let count = files.len();
        let mut files = files.into_iter();
        let (name, mut all) = files.next()?;
        if count == 1 {
            return Some(format!("{name}: {}", all.note));
        }
        for (_, skipped) in files {
            all.absorb(skipped);
        }
        all.forget_known_others();
        // It is of all these audits, whichever run each of them took its results from.
        all.run = None;
        Some(all.text(count, true))
    }

    /// How many the note is about. A test file that the runner did not look into counts as one.
    pub fn count(&self) -> usize {
        let groups = self.groups.values().chain(self.others.values());
        sum(groups.map(|group| group.tests.unwrap_or(1))).saturating_add(self.tests.len())
    }

    fn absorb(&mut self, other: SkippedTests) {
        self.total = self.total.max(other.total);
        self.tests.extend(other.tests);
        self.groups.extend(other.groups);
        self.others.extend(other.others);
        self.is_unreached |= other.is_unreached;
    }

    /// One that is told as a test of the file is not told as one that may have to do with it.
    fn forget_known_others(&mut self) {
        let (tests, groups) = (&self.tests, &self.groups);
        (self.others).retain(|name, _| !tests.contains_key(name) && !groups.contains_key(name));
    }

    /// `files` is how many audits it is about.
    fn text(&self, files: usize, scored: bool) -> String {
        let main = self.main();
        let mut said = Vec::new();
        if !main.is_empty() {
            said.push(self.text_of_main(main, files, scored));
        }
        if !self.others.is_empty() {
            said.push(self.text_of_others(files, scored && said.is_empty(), !said.is_empty()));
        }
        let from = match &self.run {
            Some(run) => format!("{FROM_RUN}{run}: "),
            None => String::new(),
        };
        format!("{from}{}", said.join(" "))
    }

    fn text_of_main(&self, main: Vec<Part>, files: usize, scored: bool) -> String {
        let count = sum(main.iter().filter_map(|part| part.tests));
        let whole = main.iter().filter(|part| part.tests.is_none()).count();
        let mut what = Vec::new();
        if count > 0 {
            what.push(match files {
                1 => format!("{count} of {}", many(self.total.max(count), "test")),
                // How many tests there are in all is not known: the audits can share them.
                _ => many(count, "test"),
            });
        }
        if whole > 0 {
            what.push(many(whole, "whole test file"));
        }
        let what = what.join(" and ");
        let (was, they) = match count.saturating_add(whole) {
            1 => ("was", "it"),
            _ => ("were", "they"),
        };
        let audits = format!("in the audits of {}", many(files, "file"));
        // Something nearly always survives, so this is said often, and has to be short.
        if !self.is_unreached {
            let start = match files {
                1 => format!("{what} {was} skipped here, which can be why a change survived: "),
                _ => format!("{what} {was} skipped {audits}, which can be why changes survived: "),
            };
            let room = SHORT.saturating_sub(start.chars().count());
            return format!("{start}{}", first_of(main, room));
        }
        let place = match files {
            1 => "in the run without a change",
            _ => &audits,
        };
        format!(
            "{what} {was} skipped {place}, and changes that only {they} would reach count as not \
             reached{}: {}.",
            score(scored),
            named(main)
        )
    }

    fn text_of_others(&self, files: usize, scored: bool, is_second: bool) -> String {
        let parts: Vec<Part> = self.others.values().map(Part::of_group).collect();
        let count = sum(parts.iter().filter_map(|part| part.tests));
        let whole = parts.iter().filter(|part| part.tests.is_none()).count();
        let mut what = Vec::new();
        if count > 0 {
            what.push(many(count, "test"));
        }
        if whole > 0 {
            what.push(many(whole, "whole test file"));
        }
        let (was, they) = match count.saturating_add(whole) {
            1 => ("was", "it"),
            _ => ("were", "they"),
        };
        let this = match files {
            1 => "this file",
            _ => "one of these files",
        };
        let too = if is_second { " too" } else { "" };
        format!(
            "{} that {} not seem to load {this} {was} skipped{too}. If {they} would reach it in \
             another way, such as by starting a program, those changes count as not reached{}: {}.",
            what.join(" and "),
            if count.saturating_add(whole) == 1 {
                "does"
            } else {
                "do"
            },
            score(scored),
            named(parts)
        )
    }

    fn main(&self) -> Vec<Part> {
        let tests = self.tests.iter().map(|(name, skip)| Part {
            name: line_of(name),
            tests: Some(1),
            skip: Skip {
                why: line_of(&skip.why),
                always: skip.always,
            },
        });
        self.groups
            .values()
            .map(Part::of_group)
            .chain(tests)
            .collect()
    }
}

/// The worst that came of some changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Has {
    NotReached,
    Survivors,
    Neither,
}

impl Has {
    fn of(outcomes: &[&Outcome]) -> Has {
        let has = |wanted: fn(&Outcome) -> bool| outcomes.iter().any(|outcome| wanted(outcome));
        if has(|outcome| matches!(outcome, Outcome::NotReached)) {
            Has::NotReached
        } else if has(|outcome| matches!(outcome, Outcome::Survived { .. })) {
            Has::Survivors
        } else {
            Has::Neither
        }
    }
}

/// One thing that a note can name.
struct Part {
    name: String,
    tests: Option<usize>,
    skip: Skip,
}

impl Part {
    fn of_group(group: &SkippedGroup) -> Part {
        let name = line_of(&group.name);
        Part {
            name: match group.tests {
                Some(tests) if tests > 1 => format!("all {tests} tests of {name}"),
                _ => name,
            },
            tests: group.tests,
            skip: Skip {
                why: line_of(&group.why),
                always: false,
            },
        }
    }
}

impl Part {
    fn with_reason(&self) -> String {
        match self.skip.why.as_str() {
            "" => self.name.clone(),
            why => format!("{} ({why})", self.name),
        }
    }
}

/// Those with a reason that was not named yet first: it says more than the next test with the same
/// one. What is always off comes last.
fn in_order(parts: Vec<Part>) -> Vec<Part> {
    let mut reasons = BTreeSet::new();
    let mut ordered: Vec<(bool, Part)> = (parts.into_iter())
        .map(|part| (!reasons.insert(part.skip.clone()), part))
        .collect();
    ordered.sort_by_key(|(is_again, part)| (part.skip.always, *is_again));
    ordered.into_iter().map(|(_, part)| part).collect()
}

/// The first ones with their reasons, and how many there are besides.
fn named(parts: Vec<Part>) -> String {
    let parts = in_order(parts);
    let shown: Vec<String> = parts.iter().take(NAMED).map(Part::with_reason).collect();
    format!("{}{}", shown.join(", "), and_more(&parts, NAMED))
}

/// The first one and how many there are besides, in at most `room` characters. The reason goes
/// first, and then the start of the name: its end tells which test it is.
fn first_of(parts: Vec<Part>, room: usize) -> String {
    let parts = in_order(parts);
    let Some(first) = parts.first() else {
        return String::new();
    };
    let end = format!("{}.", and_more(&parts, 1));
    let room = room.saturating_sub(end.chars().count());
    let length = first.name.chars().count();
    let with_reason = first.with_reason();
    if with_reason.chars().count() <= room {
        return with_reason + &end;
    }
    if length <= room {
        return format!("{}{end}", first.name);
    }
    let cut = "...";
    let from = length - room.saturating_sub(cut.len()).min(length);
    let name: String = first.name.chars().skip(from).collect();
    format!("{cut}{name}{end}")
}

fn and_more(parts: &[Part], named: usize) -> String {
    let left = parts.iter().skip(named);
    match sum(left.map(|part| part.tests.unwrap_or(1))) {
        0 => String::new(),
        left => format!(" and {left} more"),
    }
}

/// The counts can come from a saved run that is damaged.
fn sum(counts: impl Iterator<Item = usize>) -> usize {
    counts.fold(0, usize::saturating_add)
}

/// `None` for what cannot be read: it is only for a note, and not worth the results of a run.
pub fn if_readable<'de, D: Deserializer<'de>>(from: D) -> Result<Option<SkippedTests>, D::Error> {
    let value = serde_json::Value::deserialize(from)?;
    Ok(serde_json::from_value(value).ok())
}

fn many(count: usize, what: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {what}{s}")
}

fn score(scored: bool) -> &'static str {
    match scored {
        true => ", so the score can be too low",
        false => "",
    }
}

/// The first line with something on it, without a dot at its end, not too long and safe for a
/// terminal.
fn line_of(text: &str) -> String {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines.next().unwrap_or("").trim_end_matches('.');
    let safe = line.chars().map(|c| match c {
        '\t' => ' ',
        c if is_hidden(c) => HIDDEN,
        c => c,
    });
    let mut start: String = safe.clone().take(LONGEST).collect();
    if safe.count() > LONGEST {
        start.truncate(start.trim_end().len());
        start.push_str("...");
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    const KILLED: fn() -> Outcome = || Outcome::Killed { test: "a".into() };
    const SURVIVED: Outcome = Outcome::Survived { tests_run: 1 };

    fn outcomes(all: &[Outcome]) -> BTreeMap<u32, Outcome> {
        (1..).zip(all.iter().cloned()).collect()
    }

    fn skip(why: &str, always: bool) -> Option<Skip> {
        let why = why.to_string();
        Some(Skip { why, always })
    }

    fn skips(all: &[(&str, Option<Skip>)]) -> Skips {
        let mut skips = Skips::default();
        for (name, skip) in all {
            skips.add(name.to_string(), skip.clone());
        }
        skips
    }

    trait Note {
        fn note(&self, outcomes: &BTreeMap<u32, Outcome>, scored: bool) -> Option<String>;
    }

    impl Note for Skips {
        fn note(&self, outcomes: &BTreeMap<u32, Outcome>, scored: bool) -> Option<String> {
            let sources = vec![(self.skipped(), outcomes.values().collect())];
            Some(SkippedTests::told(sources, scored)?.note)
        }
    }

    #[test]
    fn what_reaches_a_terminal_is_one_safe_line() {
        let name = format!("new\nline {}", "x".repeat(3000));
        let one = skips(&[("a\u{1b}[2Jb\r\0c", skip("\u{1b}]0;t\u{7}\u{202e}", false))]);
        let note = one.note(&outcomes(&[Outcome::NotReached]), true).unwrap();
        assert!(note.ends_with(": a·[2Jb··c (·]0;t··)."), "{note}");
        let long = skips(&[(&name.replace('\n', " "), None), (&name, skip("", false))]);
        let note = long.note(&outcomes(&[Outcome::NotReached]), true).unwrap();
        assert!(note.ends_with(": new."), "{note}");
        let long = skips(&[(&name.replace('\n', " "), skip("", false))]);
        let note = long.note(&outcomes(&[Outcome::NotReached]), true).unwrap();
        assert!(note.len() < 300 && note.ends_with("xxx...."), "{note}");
    }

    #[test]
    fn the_note_follows_from_the_outcomes_of_each_run() {
        let off = |name: &str| skips(&[(name, skip("no db", false)), ("b", None)]).skipped();
        let (killed, unreached) = (KILLED(), Outcome::NotReached);
        let told = |sources| SkippedTests::told(sources, true).map(|it| it.note);
        // Of a run with a missed change, only what was caught is used again.
        assert_eq!(told(vec![(off("a").of_run("r1"), vec![&killed])]), None);
        let both = told(vec![
            (off("a"), vec![&SURVIVED]),
            (off("a").of_run("r1"), vec![&unreached]),
        ]);
        let both = both.unwrap();
        assert!(both.starts_with("1 of 2 tests was skipped"), "{both}");
        assert!(both.contains("count as not reached"), "{both}");
        // It stays of the run that skipped them.
        let old = off("a").of_run("r1").of_run("r2");
        let old = told(vec![(old, vec![&unreached])]).unwrap();
        assert!(old.starts_with("From run r1: 1 of 2"), "{old}");
    }

    #[test]
    fn a_file_that_does_not_seem_to_load_it_has_words_of_its_own() {
        let add = |name: &str, skip| {
            let mut skips = Skips::default();
            skips.add_other(name.to_string(), skip);
            skips
        };
        let unreached = outcomes(&[Outcome::NotReached]);
        let all = add("a", skip("needs x", false));
        assert_eq!(
            all.note(&unreached, true).unwrap(),
            "1 test that does not seem to load this file was skipped. If it would reach it in \
             another way, such as by starting a program, those changes count as not reached, so \
             the score can be too low: a (needs x)."
        );
        assert_eq!(all.note(&outcomes(&[SURVIVED]), true), None);
        assert_eq!(add("a", None).note(&unreached, true), None);
        let off = add("a", skip("slow", true));
        assert_eq!(off.note(&unreached, true), None);
    }

    #[test]
    fn a_damaged_count_does_not_stop_an_audit() {
        let most = usize::MAX;
        let group = |name: &str| format!(r#""{name}":{{"name":"{name}","tests":{most},"why":""}}"#);
        let groups = ["a", "b", "c", "d", "e"].map(group).join(",");
        let saved = format!(
            r#"{{"note":"","total":{most},"tests":{{}},"groups":{{{groups},"f":{{"name":"f","why":""}}}},
                "others":{{{groups2}}}}}"#,
            groups2 = groups.replace("\"a\"", "\"o\"")
        );
        let saved: SkippedTests = serde_json::from_str(&saved).unwrap();
        let told = SkippedTests::told(vec![(saved, vec![&Outcome::NotReached])], true);
        assert!(told.is_some());
    }

    #[test]
    fn it_names_each_reason_before_it_repeats_one() {
        let all = [
            ("a", skip("needs x", false)),
            ("b", skip("needs x", false)),
            ("c", skip("needs y.\nand more", false)),
            ("d", skip("", false)),
            ("e", None),
        ];
        assert_eq!(
            skips(&all)
                .note(&outcomes(&[KILLED(), Outcome::NotReached]), true)
                .unwrap(),
            "4 of 5 tests were skipped in the run without a change, and changes that only they \
             would reach count as not reached, so the score can be too low: a (needs x), \
             c (needs y), d and 1 more."
        );
    }

    #[test]
    fn with_only_survivors_it_is_one_short_sentence() {
        let survived = |all: &[(&str, Option<Skip>)]| {
            let note = skips(all).note(&outcomes(&[SURVIVED]), true).unwrap();
            assert!(note.chars().count() <= 160, "{note}");
            note
        };
        let start = "were skipped here, which can be why a change survived:";
        let no = |why: &str| skip(why, false);
        assert_eq!(
            survived(&[("a", no("needs x")), ("b", no("y")), ("c", None)]),
            format!("2 of 3 tests {start} a (needs x) and 1 more.")
        );
        // The reason goes first, and then the start of the name.
        let name = format!("tests/{}.py::test_a", "x".repeat(50));
        assert_eq!(
            survived(&[(&name, no(&"why ".repeat(20))), ("z", no(""))]),
            format!("2 of 2 tests {start} {name} and 1 more.")
        );
        let name = format!("tests/{}.py::test_a", "é".repeat(100));
        let note = survived(&[(&name, no("why")), ("z", no(""))]);
        assert!(
            note.starts_with(&format!("2 of 2 tests {start} ...éé")),
            "{note}"
        );
        assert!(note.ends_with("é.py::test_a and 1 more."), "{note}");
    }

    #[test]
    fn several_files_share_one_note() {
        let of = |name: &str, all: &[(&str, Option<Skip>)], outcome: Outcome| {
            let mut skips = skips(all);
            skips.add_other("z".into(), skip("no z", false));
            let sources = vec![(skips.skipped().of_run("r1"), vec![&outcome])];
            (name.to_string(), SkippedTests::told(sources, true).unwrap())
        };
        let told = SkippedTests::told_of_files;
        assert_eq!(told(vec![]), None);
        let x = || skip("x", false);
        let one = of("a.py", &[("a", x()), ("b", None)], SURVIVED);
        let note = "From run r1: 1 of 2 tests was skipped here, which can be why a change \
                    survived: a (x).";
        assert_eq!(told(vec![one.clone()]).unwrap(), format!("a.py: {note}"));
        let two = of("b.py", &[("a", x()), ("c", x())], SURVIVED);
        assert_eq!(
            told(vec![one.clone(), two.clone()]).unwrap(),
            "2 tests were skipped in the audits of 2 files, which can be why changes survived: \
             a (x) and 1 more."
        );
        // One file with a change that is not reached asks for the longer sentences.
        let three = of("c.py", &[("d", None)], Outcome::NotReached);
        assert_eq!([&one, &two, &three].map(|(_, it)| it.count()), [1, 2, 1]);
        assert_eq!(
            told(vec![one, two, three]).unwrap(),
            "2 tests were skipped in the audits of 3 files, and changes that only they would \
             reach count as not reached, so the score can be too low: a (x), c (x). 1 test that \
             does not seem to load one of these files was skipped too. If it would reach it in \
             another way, such as by starting a program, those changes count as not reached: z \
             (no z)."
        );
    }

    #[test]
    fn it_is_silent_when_the_score_cannot_change() {
        let one = skips(&[("a", skip("x", false)), ("b", None)]);
        assert_eq!(
            one.note(&outcomes(&[KILLED(), Outcome::TimedOut]), true),
            None
        );
        let none = skips(&[("b", None)]);
        assert_eq!(none.note(&outcomes(&[Outcome::NotReached]), true), None);
        assert_eq!(
            one.note(&outcomes(&[SURVIVED]), true).unwrap(),
            "1 of 2 tests was skipped here, which can be why a change survived: a (x)."
        );
        // It says nothing of a score, so a check of a run says the same.
        assert_eq!(
            one.note(&outcomes(&[SURVIVED]), false),
            one.note(&outcomes(&[SURVIVED]), true)
        );
    }

    #[test]
    fn one_that_is_always_off_is_told_when_something_is_not_reached() {
        let off = skips(&[("a", skip("slow", true)), ("b", None)]);
        assert_eq!(off.note(&outcomes(&[SURVIVED]), true), None);
        assert!(
            off.note(&outcomes(&[SURVIVED, Outcome::NotReached]), true)
                .is_some()
        );
        // The others say more.
        let both = skips(&[("a", skip("slow", true)), ("b", skip("needs x", false))]);
        let note = both.note(&outcomes(&[SURVIVED]), true).unwrap();
        assert!(note.ends_with(": b (needs x) and 1 more."), "{note}");
    }

    #[test]
    fn a_test_that_ran_once_was_not_skipped() {
        for all in [[skip("x", false), None], [None, skip("x", false)]] {
            let all = all.map(|skip| ("a", skip));
            assert_eq!(
                skips(&all).note(&outcomes(&[Outcome::NotReached]), true),
                None
            );
        }
    }

    #[test]
    fn whole_groups_count_too() {
        let mut all = skips(&[("a", None)]);
        let group = |name: &str, tests| SkippedGroup {
            name: name.into(),
            tests,
            why: "x".repeat(200),
        };
        all.add_group(group("B", Some(4)));
        let short = "x".repeat(120);
        let note = |all: &Skips| all.note(&outcomes(&[Outcome::NotReached]), true).unwrap();
        let said = note(&all);
        assert!(said.starts_with("4 of 5 tests were skipped"), "{said}");
        assert!(
            said.ends_with(&format!(": all 4 tests of B ({short}...).")),
            "{said}"
        );
        all.add_group(group("c.py", None));
        let said = note(&all);
        assert!(
            said.starts_with("4 of 5 tests and 1 whole test file were"),
            "{said}"
        );
        let mut only = Skips::default();
        only.add_group(group("c.py", None));
        assert!(
            note(&only).starts_with("1 whole test file was skipped"),
            "{}",
            note(&only)
        );
    }
}
