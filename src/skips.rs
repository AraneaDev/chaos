//! The tests that were skipped in the run without a change, and when a report tells of them.
//!
//! Such a test can be the only one that reaches a change, or the only one that notices it. Then the
//! score is lower than on a machine where the test does run.

use crate::audit::FROM_RUN;
use crate::mutant::Outcome;
use crate::tui::{HIDDEN, is_hidden};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// How many tests a note names.
const NAMED: usize = 3;
/// And how many characters of a name or a reason.
const LONGEST: usize = 120;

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

    /// The tests of a file that does not seem to load the audited file and reached nothing in it.
    ///
    /// When some of them ran, that says that the file has nothing to do with it, unless its `text`
    /// names the audited file. One that is always off is left out: nothing says that it matters.
    pub fn add_other(
        &mut self,
        tests: Vec<(String, Option<Skip>)>,
        text: impl FnOnce() -> Option<String>,
        audited: &Path,
    ) {
        let is_skipped = |(_, skip): &(String, Option<Skip>)| skip.is_some();
        if !tests.iter().any(is_skipped)
            || !(tests.iter().all(is_skipped) || text().is_some_and(|text| names(&text, audited)))
        {
            return;
        }
        for (name, skip) in tests {
            if let Some(Skip { why, always: false }) = skip {
                self.add_other_group(SkippedGroup {
                    name,
                    tests: Some(1),
                    why,
                });
            }
        }
    }

    /// The same for what was skipped as a whole.
    pub fn add_other_group(&mut self, group: SkippedGroup) {
        self.others.insert(group.name.clone(), group);
    }

    pub fn skipped(&self) -> SkippedTests {
        let tests = self.tests.iter();
        let of_groups = self.groups.values().filter_map(|group| group.tests);
        SkippedTests {
            note: String::new(),
            run: None,
            total: self.tests.len() + of_groups.sum::<usize>(),
            tests: tests
                .filter_map(|(name, skip)| Some((name.clone(), skip.clone()?)))
                .collect(),
            groups: self.groups.clone(),
            others: self.others.clone(),
        }
    }
}

/// Whether a text has the name of this file as a word, or for a file such as `__init__.py` that of
/// its folder.
fn names(text: &str, file: &Path) -> bool {
    let stem = |path: &Path| Some(path.file_stem()?.to_str()?.to_string());
    let name = match stem(file) {
        Some(name) if name.starts_with("__") => file.parent().and_then(stem),
        name => name,
    };
    let is_of_word = |c: char| c.is_alphanumeric() || c == '_';
    name.is_some_and(|name| {
        text.match_indices(&name).any(|(at, _)| {
            !text[..at].ends_with(is_of_word) && !text[at + name.len()..].starts_with(is_of_word)
        })
    })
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
        let mut is_unreached = false;
        for (mut skipped, outcomes) in sources {
            let has = Has::of(&outcomes);
            if !skipped.matters(has) {
                continue;
            }
            is_unreached |= has == Has::NotReached;
            if has != Has::NotReached {
                skipped.others.clear();
            }
            match &mut all {
                None => all = Some(skipped),
                Some(all) => {
                    all.total = all.total.max(skipped.total);
                    all.tests.extend(skipped.tests);
                    all.groups.extend(skipped.groups);
                    all.others.extend(skipped.others);
                }
            }
        }
        let mut all = all?;
        let SkippedTests {
            tests,
            groups,
            others,
            ..
        } = &mut all;
        others.retain(|name, _| !tests.contains_key(name) && !groups.contains_key(name));
        all.note = all.text(is_unreached, scored);
        Some(all)
    }

    fn text(&self, is_unreached: bool, scored: bool) -> String {
        let main = self.main();
        let mut said = Vec::new();
        if !main.is_empty() {
            said.push(self.text_of_main(main, is_unreached, scored));
        }
        if !self.others.is_empty() {
            said.push(self.text_of_others(scored && said.is_empty(), !said.is_empty()));
        }
        let from = match &self.run {
            Some(run) => format!("{FROM_RUN}{run}: "),
            None => String::new(),
        };
        format!("{from}{}", said.join(" "))
    }

    fn text_of_main(&self, main: Vec<Part>, is_unreached: bool, scored: bool) -> String {
        let count = main.iter().filter_map(|part| part.tests).sum::<usize>();
        let files = main.iter().filter(|part| part.tests.is_none()).count();
        let total = self.total.max(count);
        let mut what = Vec::new();
        if count > 0 {
            what.push(format!("{count} of {}", many(total, "test")));
        }
        if files > 0 {
            what.push(many(files, "whole test file"));
        }
        let (was, they, s) = match count + files {
            1 => ("was", "it", "s"),
            _ => ("were", "they", ""),
        };
        let counts = match is_unreached {
            true => format!("changes that only {they} would reach count as not reached"),
            false => format!("changes that only {they} notice{s} count as survived"),
        };
        format!(
            "{} {was} skipped in the run without a change, and {counts}{}: {}.",
            what.join(" and "),
            score(scored),
            named(main)
        )
    }

    fn text_of_others(&self, scored: bool, is_second: bool) -> String {
        let parts: Vec<Part> = self.others.values().map(Part::of_group).collect();
        let count = parts.iter().filter_map(|part| part.tests).sum::<usize>();
        let files = parts.iter().filter(|part| part.tests.is_none()).count();
        let mut what = Vec::new();
        if count > 0 {
            what.push(many(count, "test"));
        }
        if files > 0 {
            what.push(many(files, "whole test file"));
        }
        let (was, they) = match count + files {
            1 => ("was", "it"),
            _ => ("were", "they"),
        };
        let too = if is_second { " too" } else { "" };
        format!(
            "{} that {} not seem to load this file {was} skipped{too}. If {they} would reach it in \
             another way, such as by starting a program, those changes count as not reached{}: {}.",
            what.join(" and "),
            if count + files == 1 { "does" } else { "do" },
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

/// The first ones with their reasons, and how many there are besides.
fn named(mut parts: Vec<Part>) -> String {
    // A reason that was not named yet says more than the next test with the same one.
    let mut reasons = BTreeSet::new();
    let is_again: Vec<bool> = (parts.iter())
        .map(|part| !reasons.insert(part.skip.clone()))
        .collect();
    let mut ordered: Vec<(bool, Part)> = is_again.into_iter().zip(parts.drain(..)).collect();
    ordered.sort_by_key(|(is_again, part)| (part.skip.always, *is_again));
    let shown: Vec<String> = (ordered.iter().take(NAMED))
        .map(|(_, part)| match part.skip.why.as_str() {
            "" => part.name.clone(),
            why => format!("{} ({why})", part.name),
        })
        .collect();
    let left = ordered.iter().skip(NAMED);
    let more = match left.map(|(_, part)| part.tests.unwrap_or(1)).sum::<usize>() {
        0 => String::new(),
        left => format!(" and {left} more"),
    };
    format!("{}{more}", shown.join(", "))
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
        let one = |name: &str, skip| (name.to_string(), skip);
        let file = Path::new("shop/price.py");
        let add = |tests, text: &str| {
            let mut skips = Skips::default();
            skips.add_other(tests, || Some(text.to_string()), file);
            skips
        };
        let unreached = outcomes(&[Outcome::NotReached]);
        let all = add(vec![one("a", skip("needs x", false))], "");
        assert_eq!(
            all.note(&unreached, true).unwrap(),
            "1 test that does not seem to load this file was skipped. If it would reach it in \
             another way, such as by starting a program, those changes count as not reached, so \
             the score can be too low: a (needs x)."
        );
        assert_eq!(all.note(&outcomes(&[SURVIVED]), true), None);
        // The others of its file ran and did not come to it.
        let some = || vec![one("a", skip("needs x", false)), one("b", None)];
        assert_eq!(add(some(), "prices, my_price").note(&unreached, true), None);
        assert!(
            add(some(), "run('shop.price')")
                .note(&unreached, true)
                .is_some()
        );
        let off = add(vec![one("a", skip("slow", true))], "price");
        assert_eq!(off.note(&unreached, true), None);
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
            "1 of 2 tests was skipped in the run without a change, and changes that only it \
             notices count as survived, so the score can be too low: a (x)."
        );
        let of_verify = one.note(&outcomes(&[SURVIVED]), false).unwrap();
        assert!(
            of_verify.ends_with("count as survived: a (x)."),
            "{of_verify}"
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
        assert!(note.ends_with(": b (needs x), a (slow)."), "{note}");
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
