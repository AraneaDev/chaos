//! What a test notices while other workers run can be their work: the same test runs in two of
//! them at once, and one that uses a fixed file or port outside of the project then disturbs
//! itself. So a change that was caught beside something else is tested again with nothing beside
//! it, and only that result counts. This holds what every language needs for that.

use crate::mutant::Outcome;
use std::collections::BTreeSet;
use std::time::Duration;

/// After so many changes that a test only seemed to catch, the rest of the audit goes on with one
/// worker. A single one can be chance, such as a port that another program had for a moment, and two
/// can be one clash, seen from both sides. A third says that the tests do this, and each one more
/// costs all tests of its change once more. The same goes for tests that catch a change only after
/// the tests before them.
const MOST: usize = 3;

/// How many changes each worker gets, about, before the first time that all of them wait.
const FIRST: usize = 2;

/// How many changes one worker tests, when more seem to save no time, before that is weighed again.
pub const SAMPLE: usize = 8;

/// How many tests the note names.
const NAMED: usize = 3;

/// Why there were not as many workers as the user allows. The report says "Ran on 2 workers of at
/// most 4: " before it.
pub const NO_GAIN: &str = "more were not expected to save time";
pub const NO_ROOM: &str =
    "there is not enough memory free or allowed for more, or there are not enough cores";
pub const FEW_CHANGES: &str = "there are not more changes to test";
pub const FEW_TESTS: &str = "no test program has more tests";
pub const NO_START: &str = "more copies of the project could not be made or started";

/// Why no more than these can be of use, when `fitting` workers fit.
pub fn limit_of(fitting: usize, changes: usize) -> &'static str {
    if changes < fitting {
        FEW_CHANGES
    } else {
        NO_ROOM
    }
}

/// What came of testing again alone what was caught, or could not be measured, beside other
/// workers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Disturbed {
    /// The tests that failed beside others, when the outcome was another one alone.
    pub tests: BTreeSet<String>,
    /// With how many changes that was so.
    pub changes: usize,
    /// How many changes one test caught beside others, and alone only after the tests before it.
    pub in_order: usize,
    /// The rest of the audit had one worker because of that.
    pub one_worker_after: bool,
}

impl Disturbed {
    /// The outcome of a change was another one alone. `test` is the one that failed beside others.
    pub fn add(&mut self, test: String) {
        self.tests.insert(test);
        self.changes += 1;
    }

    /// The test that caught a change did not do so by itself, but it did with the tests before it.
    pub fn add_in_order(&mut self) {
        self.in_order += 1;
    }

    /// Whether the rest of the audit is better done by one worker.
    pub fn is_too_much(&self) -> bool {
        self.changes >= MOST || self.in_order >= MOST
    }

    /// What the report says about it.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.changes > 0 {
            notes.push(self.disturbed_note());
        }
        // By itself this only took some time.
        if self.in_order >= MOST && self.one_worker_after {
            notes.push(format!(
                "{} caught by a test that needs the tests before it, so testing each again alone \
                 took more than one run.",
                changes(self.in_order, "was", "were")
            ));
        }
        if let Some(last) = notes.last_mut().filter(|_| self.one_worker_after) {
            last.push_str(" After that the audit went on with 1 worker.");
        }
        notes
    }

    fn disturbed_note(&self) -> String {
        let names: Vec<&str> = self.tests.iter().take(NAMED).map(String::as_str).collect();
        let (tests, they, seem) = match self.tests.len() {
            1 => ("1 test".to_string(), "It", "seems"),
            n => (format!("{n} tests"), "They", "seem"),
        };
        let more = match self.tests.len().saturating_sub(NAMED) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        format!(
            "{tests} failed with {} while other changes were tested, and alone the outcome was \
             another one, which is what counts: {}{more}. {they} {seem} to disturb what runs at \
             the same time, such as through a fixed file or port.",
            changes(self.changes, "", "").trim_end(),
            names.join(", ")
        )
    }
}

/// Whether other workers are why a test failed with a change, by the outcomes beside them and alone.
/// One that ran out of time beside others was only slow, and without time nobody knows.
pub fn is_disturbed(beside: &Outcome, alone: &Outcome) -> bool {
    !matches!(beside, Outcome::TimedOut)
        && !matches!(alone, Outcome::TimedOut | Outcome::NotRun { .. })
        && beside != alone
}

fn changes(count: usize, one: &str, more: &str) -> String {
    match count {
        1 => format!("1 change {one}"),
        n => format!("{n} changes {more}"),
    }
}

/// How many changes the workers test before all of them wait, so that what they caught can be
/// tested alone. The first time comes soon, since tests that disturb each other show it at once,
/// and each next part is twice as large, since waiting costs time.
pub struct Parts {
    next: usize,
}

impl Parts {
    pub fn new(workers: usize) -> Parts {
        Parts {
            next: FIRST * workers,
        }
    }

    /// The size of the next part, when `left` changes have to be tested. One worker never waits.
    pub fn next(&mut self, workers: usize, left: usize) -> usize {
        if workers < 2 {
            return left;
        }
        let size = self.next.min(left);
        self.next = self.next.saturating_mul(2);
        size
    }
}

/// Which part of the changes is caught.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Share(f64);

impl Share {
    /// As long as nobody knows.
    pub const ALL: Share = Share(1.0);

    /// As with the changes that have these outcomes.
    pub fn of(outcomes: impl IntoIterator<Item = Option<Outcome>>) -> Share {
        let (mut caught, mut all) = (0u32, 0u32);
        for outcome in outcomes {
            all += 1;
            let is_caught = matches!(outcome, Some(Outcome::Killed { .. } | Outcome::TimedOut));
            caught += u32::from(is_caught);
        }
        match all {
            0 => Share::ALL,
            all => Share(f64::from(caught) / f64::from(all)),
        }
    }
}

/// What changes take, to weigh whether more workers save time.
#[derive(Debug, Clone, Copy)]
pub struct Costs {
    /// All of them with one worker.
    pub alone: Duration,
    /// Of a change that is caught beside others one test runs once more with nothing beside it. This
    /// is that time for all of them.
    pub once_more: Duration,
    /// What the other workers take to start.
    pub making: Duration,
}

impl Costs {
    /// Whether so many workers save time, when `share` of the changes is caught.
    pub fn are_less_with(&self, workers: usize, share: Share) -> bool {
        let workers = u32::try_from(workers).unwrap_or(u32::MAX).max(1);
        self.making + self.alone / workers + self.once_more.mul_f64(share.0) < self.alone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_part_is_small_and_one_worker_gets_everything() {
        let mut parts = Parts::new(4);
        assert_eq!(
            [100, 92, 76, 44].map(|left| parts.next(4, left)),
            [8, 16, 32, 44]
        );
        assert_eq!(parts.next(1, 1000), 1000);
    }

    #[test]
    fn more_workers_are_for_changes_that_many_tests_reach() {
        let secs = Duration::from_secs;
        let costs = |alone, once_more| Costs {
            alone: secs(alone),
            once_more: secs(once_more),
            making: secs(1),
        };
        // Each change has ten tests, and then one.
        assert!(costs(100, 10).are_less_with(4, Share::ALL));
        assert!(!costs(10, 10).are_less_with(4, Share::ALL));
        assert!(!costs(100, 10).are_less_with(1, Share::ALL));
    }

    #[test]
    fn a_change_that_survives_runs_no_test_once_more() {
        let killed = || {
            let test = "a".to_string();
            Some(Outcome::Killed { test })
        };
        let survived = || Some(Outcome::Survived { tests_run: 1 });
        // One test for each of 40 changes, as slow as each other.
        let costs = Costs {
            alone: Duration::from_secs(12),
            once_more: Duration::from_secs(12),
            making: Duration::from_secs(2),
        };
        let is_worth_it =
            |outcomes: [Option<Outcome>; 4]| costs.are_less_with(2, Share::of(outcomes));
        assert!(is_worth_it([
            survived(),
            survived(),
            survived(),
            survived()
        ]));
        assert!(is_worth_it([survived(), killed(), survived(), survived()]));
        assert!(!is_worth_it([killed(), killed(), survived(), survived()]));
        assert!(!is_worth_it([
            killed(),
            Some(Outcome::TimedOut),
            killed(),
            killed()
        ]));
        assert_eq!(Share::of([]), Share::ALL);
    }

    #[test]
    fn a_change_that_was_slow_beside_others_disturbs_nothing() {
        let killed = |test: &str| Outcome::Killed {
            test: test.to_string(),
        };
        let survived = Outcome::Survived { tests_run: 1 };
        let no_time = Outcome::NotRun { reason: "no time" };
        assert!(is_disturbed(&killed("a"), &survived));
        assert!(is_disturbed(&killed("a"), &killed("b")));
        assert!(!is_disturbed(&killed("a"), &killed("a")));
        assert!(!is_disturbed(&killed("a"), &Outcome::TimedOut));
        assert!(!is_disturbed(&killed("a"), &no_time));
        assert!(!is_disturbed(&Outcome::TimedOut, &survived));
    }

    #[test]
    fn the_note_names_the_tests_and_says_when_one_worker_went_on() {
        let mut disturbed = Disturbed::default();
        assert!(disturbed.notes().is_empty());
        disturbed.add("a".to_string());
        assert!(!disturbed.is_too_much());
        assert_eq!(
            disturbed.notes(),
            [
                "1 test failed with 1 change while other changes were tested, and alone the \
              outcome was another one, which is what counts: a. It seems to disturb what runs at \
              the same time, such as through a fixed file or port."
            ]
        );
        for name in ["b", "c", "d", "d"] {
            disturbed.add(name.to_string());
        }
        assert!(disturbed.is_too_much());
        disturbed.one_worker_after = true;
        let note = disturbed.notes().concat();
        assert!(
            note.starts_with("4 tests failed with 5 changes while"),
            "{note}"
        );
        assert!(note.contains("a, b, c and 1 more. They seem to"), "{note}");
        assert!(note.ends_with("After that the audit went on with 1 worker."));
    }

    #[test]
    fn tests_that_need_those_before_them_are_too_much_after_three() {
        let mut disturbed = Disturbed::default();
        disturbed.add_in_order();
        disturbed.add_in_order();
        assert!(!disturbed.is_too_much());
        disturbed.add_in_order();
        assert!(disturbed.is_too_much());
        // Nothing went another way because of it.
        assert!(disturbed.notes().is_empty());
        disturbed.one_worker_after = true;
        assert_eq!(
            disturbed.notes(),
            [
                "3 changes were caught by a test that needs the tests before it, so testing each \
              again alone took more than one run. After that the audit went on with 1 worker."
            ]
        );
    }

    #[test]
    fn what_limits_the_workers_is_the_machine_or_the_changes() {
        assert_eq!(limit_of(4, 9), NO_ROOM);
        assert_eq!(limit_of(4, 4), NO_ROOM);
        assert_eq!(limit_of(4, 3), FEW_CHANGES);
    }
}
