//! Tests that decide nothing, such as one that fails without any change, and which changes they get
//! to. A change that no other test notices and that one of these gets to can be a weak spot or not:
//! nobody knows until that test is repaired. So it is a possible weak spot, which is always shown.

use crate::mutant::Outcome;
use crate::schedule::reason;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// How many of them each change names. The report has the whole list once.
const NAMED: usize = 3;

/// What is known of the tests that were left out and a change.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// They run the changed code, and so do tests that work. Those do not notice the change.
    Also,
    /// Only they run the changed code.
    Only,
    /// No test that works runs the changed code. They failed, maybe before they got to it.
    Maybe,
}

/// The first of these tests, by name, and how many more there are.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Named {
    pub names: Vec<String>,
    pub more: usize,
}

impl Named {
    pub fn of<'t>(all: impl IntoIterator<Item = &'t str>) -> Named {
        let all: BTreeSet<&str> = all.into_iter().collect();
        Named {
            more: all.len().saturating_sub(NAMED),
            names: all.into_iter().take(NAMED).map(str::to_string).collect(),
        }
    }

    pub fn shown(&self) -> String {
        if self.names.is_empty() {
            return "a test that could not be used".to_string();
        }
        let names = self.names.join(", ");
        match self.more {
            0 => names,
            more => format!("{names} and {more} more"),
        }
    }
}

/// What a person should know of a possible weak spot, with the tests that have to work first.
pub(crate) fn why(reach: Reach, tests: &Named) -> String {
    let names = tests.shown();
    let is_one = tests.names.len() + tests.more < 2;
    match (reach, is_one) {
        (Reach::Also, true) => format!(
            "The tests that work do not notice it. A test that was left out runs this code too: {names}."
        ),
        (Reach::Also, false) => format!(
            "The tests that work do not notice it. Tests that were left out run this code too: {names}."
        ),
        (Reach::Only, true) => format!("Only a test that was left out runs this code: {names}."),
        (Reach::Only, false) => format!("Only tests that were left out run this code: {names}."),
        (Reach::Maybe, true) => format!(
            "No test that works runs this code. One that was left out may do so once it works: {names}."
        ),
        (Reach::Maybe, false) => format!(
            "No test that works runs this code. One of those that were left out may do so once it works: {names}."
        ),
    }
}

/// What stands beside a score, so that it never looks finished while there are any of these.
/// `score`, and `lowest` for when all of them are missed as well.
pub(crate) fn beside_score(
    possible: usize,
    score: Option<u8>,
    lowest: Option<u8>,
) -> Option<String> {
    let (spots, are, do_, them) = match possible {
        0 => return None,
        1 => ("possible weak spot", "is", "does", "it"),
        _ => ("possible weak spots", "are", "do", "them"),
    };
    // Changes that nothing notices any more leave the score, so it goes up when a test breaks.
    let lower = match (score, lowest) {
        (Some(score), Some(lowest)) if lowest < score => format!(
            ", so a test that breaks can make it higher: with {them} as missed it is {lowest}, not \
             {score}"
        ),
        _ => String::new(),
    };
    Some(format!(
        "Not finished: {possible} {spots} {are} open and {do_} not count in the score{lower}. No test that \
         works notices {them}, and a test that Chaos left out could. Repair the tests that were \
         left out, and then check {them} with verify."
    ))
}

#[derive(Debug, Clone)]
struct Test {
    name: String,
    reached: BTreeSet<u32>,
    /// It can have ended before it reached all that it does when it works.
    is_unfinished: bool,
}

/// The tests that an audit left out so far.
#[derive(Debug, Clone, Default)]
pub struct LeftOutTests(Vec<Test>);

impl LeftOutTests {
    /// The same test can come more than once, and then all that it reached counts.
    pub fn add(&mut self, name: &str, reached: impl IntoIterator<Item = u32>, is_unfinished: bool) {
        let index = self.0.iter().position(|test| test.name == name);
        let index = index.unwrap_or_else(|| {
            self.0.push(Test {
                name: name.to_string(),
                reached: BTreeSet::new(),
                is_unfinished: false,
            });
            self.0.len() - 1
        });
        self.0[index].reached.extend(reached);
        self.0[index].is_unfinished |= is_unfinished;
    }

    pub fn extend(&mut self, others: &LeftOutTests) {
        for test in &others.0 {
            let reached = test.reached.iter().copied();
            self.add(&test.name, reached, test.is_unfinished);
        }
    }

    /// This test did run with the change, beside the tests that it needs, and did not notice it.
    pub fn has_answered(&mut self, name: &str, id: u32) {
        for test in self.0.iter_mut().filter(|test| test.name == name) {
            test.reached.remove(&id);
        }
    }

    /// What this test reached and has not answered.
    pub fn reached_by(&self, name: &str) -> impl Iterator<Item = u32> {
        let tests = self.0.iter().filter(move |test| test.name == name);
        tests.flat_map(|test| test.reached.iter().copied())
    }

    pub fn is_reached_by(&self, name: &str, id: u32) -> bool {
        self.reached_by(name).any(|reached| reached == id)
    }

    pub fn is_reached(&self, id: u32) -> bool {
        self.0.iter().any(|test| test.reached.contains(&id))
    }

    fn named(&self, which: impl Fn(&Test) -> bool) -> Option<Named> {
        let mut names = self.0.iter().filter(|test| which(test)).peekable();
        names.peek()?;
        Some(Named::of(names.map(|test| test.name.as_str())))
    }

    /// The outcome of a change once these tests are counted. What a test that works noticed stays
    /// that way.
    pub fn judge(&self, id: u32, outcome: &Outcome) -> Outcome {
        let reaching = || self.named(|test| test.reached.contains(&id));
        let unfinished = || self.named(|test| test.is_unfinished);
        let (reach, tests) = match outcome {
            Outcome::Survived { .. } => (Reach::Also, reaching()),
            Outcome::NotReached => match reaching() {
                Some(tests) => (Reach::Only, Some(tests)),
                None => (Reach::Maybe, unfinished()),
            },
            Outcome::NotMeasured { reason } => {
                let reach = match *reason {
                    reason::ALSO_UNRELIABLE => Reach::Also,
                    reason::UNRELIABLE => Reach::Only,
                    reason::UNFINISHED | reason::ALL_UNRELIABLE => Reach::Maybe,
                    _ => return outcome.clone(),
                };
                let tests = reaching().or_else(unfinished);
                let tests = tests.or_else(|| self.named(|_| true));
                (reach, Some(tests.unwrap_or_default()))
            }
            _ => return outcome.clone(),
        };
        match tests {
            Some(tests) => Outcome::Possible { reach, tests },
            None => outcome.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn possible(reach: Reach, names: &[&str]) -> Outcome {
        let tests = Named::of(names.iter().copied());
        Outcome::Possible { reach, tests }
    }

    fn left_out() -> LeftOutTests {
        let mut left_out = LeftOutTests::default();
        left_out.add("b", [1, 2], false);
        left_out.add("a", [2], true);
        left_out
    }

    #[test]
    fn what_a_left_out_test_gets_to_is_a_possible_weak_spot() {
        let (left_out, survived) = (left_out(), Outcome::Survived { tests_run: 2 });
        let judge = |id, outcome: &Outcome| left_out.judge(id, outcome);
        assert_eq!(judge(1, &survived), possible(Reach::Also, &["b"]));
        assert_eq!(judge(2, &survived), possible(Reach::Also, &["a", "b"]));
        assert_eq!(judge(3, &survived), survived);
        let unreached = Outcome::NotReached;
        assert_eq!(judge(1, &unreached), possible(Reach::Only, &["b"]));
        // `a` failed, maybe before it got there.
        assert_eq!(judge(3, &unreached), possible(Reach::Maybe, &["a"]));
        assert_eq!(LeftOutTests::default().judge(3, &unreached), unreached);
    }

    #[test]
    fn what_a_test_noticed_or_nobody_could_measure_stays_as_it_is() {
        for outcome in [
            Outcome::Killed { test: "c".into() },
            Outcome::TimedOut,
            Outcome::NotRun {
                reason: reason::TIME_UP,
            },
            Outcome::NotMeasured {
                reason: reason::NO_MEMORY,
            },
        ] {
            assert_eq!(left_out().judge(1, &outcome), outcome);
        }
    }

    #[test]
    fn reasons_about_tests_that_cannot_be_used_become_possible_weak_spots_also_without_a_name() {
        for (reason, reach) in [
            (reason::ALSO_UNRELIABLE, Reach::Also),
            (reason::UNRELIABLE, Reach::Only),
            (reason::UNFINISHED, Reach::Maybe),
            (reason::ALL_UNRELIABLE, Reach::Maybe),
        ] {
            let outcome = Outcome::NotMeasured { reason };
            assert_eq!(
                LeftOutTests::default().judge(1, &outcome),
                possible(reach, &[])
            );
            assert_eq!(left_out().judge(1, &outcome), possible(reach, &["b"]));
            assert_eq!(left_out().judge(9, &outcome), possible(reach, &["a"]));
        }
    }

    #[test]
    fn a_test_that_answered_beside_others_no_longer_leaves_it_open() {
        let mut left_out = left_out();
        let survived = Outcome::Survived { tests_run: 2 };
        left_out.has_answered("b", 1);
        assert_eq!(left_out.judge(1, &survived), survived);
        assert_eq!(
            left_out.judge(2, &survived),
            possible(Reach::Also, &["a", "b"])
        );
    }

    #[test]
    fn many_names_are_cut_and_counted() {
        let many = Named::of(["d", "a", "c", "b", "a"]);
        assert_eq!(many.shown(), "a, b, c and 1 more");
        assert!(why(Reach::Also, &many).contains("Tests that were left out run"));
        assert!(why(Reach::Only, &Named::of(["a"])).ends_with("runs this code: a."));
    }
}
