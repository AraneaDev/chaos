//! The tests that were skipped in the run without a change, and when a report tells of them.
//!
//! Such a test can be the only one that reaches a change, or the only one that notices it. Then the
//! score is lower than on a machine where the test does run.

use crate::mutant::Outcome;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// How many tests a note names.
const NAMED: usize = 3;
/// And how many characters of a reason.
const WHY: usize = 120;

/// Why a test was skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct Skip {
    /// What the runner says about it, empty when it says nothing.
    #[serde(default)]
    pub why: String,
    /// The project turns it off everywhere, as far as the runner tells, such as with `#[ignore]`.
    #[serde(default)]
    pub always: bool,
}

/// What was skipped as a whole, before the runner came to its tests.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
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

    /// What a report says of them, `None` when they cannot have changed the result. One that the
    /// project turns off everywhere is no surprise, so that is only told when some change is not
    /// reached. With `scored` it says what this does to the score.
    pub fn note(&self, outcomes: &BTreeMap<u32, Outcome>, scored: bool) -> Option<String> {
        let mut all = self.skipped();
        let is_here = |wanted: fn(&Outcome) -> bool| outcomes.values().any(wanted);
        let is_unreached = is_here(|outcome| matches!(outcome, Outcome::NotReached));
        let has_survivor = is_here(|outcome| matches!(outcome, Outcome::Survived { .. }));
        let is_told = is_unreached || (has_survivor && all.iter().any(|(_, _, skip)| !skip.always));
        if all.is_empty() || !is_told {
            return None;
        }
        // A reason that was not named yet says more than the next test with the same one.
        let mut reasons = BTreeSet::new();
        let mut again = BTreeSet::new();
        for (name, _, skip) in &all {
            if !reasons.insert(skip.clone()) {
                again.insert(name.clone());
            }
        }
        all.sort_by_key(|(name, _, skip)| (skip.always, again.contains(name)));

        let count = all.iter().filter_map(|(_, tests, _)| *tests).sum::<usize>();
        let files = all.iter().filter(|(_, tests, _)| tests.is_none()).count();
        let of_groups = self.groups.values().filter_map(|group| group.tests);
        let total = self.tests.len() + of_groups.sum::<usize>();
        let mut what = Vec::new();
        if count > 0 {
            let s = if total == 1 { "" } else { "s" };
            what.push(format!("{count} of {total} test{s}"));
        }
        if files > 0 {
            let s = if files == 1 { "" } else { "s" };
            what.push(format!("{files} whole test file{s}"));
        }
        let is_one = count + files == 1;
        let (was, they) = match is_one {
            true => ("was", "it"),
            false => ("were", "they"),
        };
        let s = if is_one { "s" } else { "" };
        let counts = match is_unreached {
            true => format!("changes that only {they} would reach count as not reached"),
            false => format!("changes that only {they} notice{s} count as survived"),
        };
        let score = match scored {
            true => ", so the score can be too low",
            false => "",
        };
        let named = all.iter().take(NAMED);
        let shown = named
            .clone()
            .map(|(name, _, skip)| match first_line(&skip.why) {
                Some(why) => format!("{name} ({why})"),
                None => name.clone(),
            });
        let shown: Vec<String> = shown.collect();
        let left = count + files - named.map(|(_, tests, _)| tests.unwrap_or(1)).sum::<usize>();
        let more = match left {
            0 => String::new(),
            left => format!(" and {left} more"),
        };
        Some(format!(
            "{} {was} skipped in the run without a change, and {counts}{score}: {}{more}.",
            what.join(" and "),
            shown.join(", ")
        ))
    }

    /// Everything that was skipped, with how many tests that is.
    fn skipped(&self) -> Vec<(String, Option<usize>, Skip)> {
        let groups = self.groups.values().map(|group| {
            let name = match group.tests {
                Some(tests) if tests > 1 => format!("all {tests} tests of {}", group.name),
                _ => group.name.clone(),
            };
            let why = group.why.clone();
            (name, group.tests, Skip { why, always: false })
        });
        let tests = self.tests.iter();
        let tests = tests.filter_map(|(name, skip)| Some((name.clone(), Some(1), skip.clone()?)));
        groups.chain(tests).collect()
    }
}

/// The first line with something on it, not too long and without a dot at its end.
fn first_line(why: &str) -> Option<String> {
    let line = why.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line.trim_end_matches('.');
    if line.chars().count() <= WHY {
        return Some(line.to_string());
    }
    let start: String = line.chars().take(WHY).collect();
    Some(format!("{}...", start.trim_end()))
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
