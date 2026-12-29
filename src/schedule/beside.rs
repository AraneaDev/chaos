//! What a test notices while other workers run can be their work: the same test runs in two of
//! them at once, and one that uses a fixed file or port outside of the project then disturbs
//! itself. So a change that was caught beside something else is tested again with nothing beside
//! it, and only that result counts. This holds what every language needs for that.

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

/// How many tests the note names.
const NAMED: usize = 3;

/// Why there were not as many workers as the user allows. The report says "Ran on 2 workers of at
/// most 4: " before it.
pub const NO_GAIN: &str = "more would not save time";
pub const NO_ROOM: &str = "there is not enough free memory for more, or there are not enough cores";
pub const FEW_CHANGES: &str = "there are not more changes to test";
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
    pub fn add(&mut self, test: Option<String>) {
        self.tests.extend(test);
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
            0 => ("A test".to_string(), "It", "seems"),
            1 => ("1 test".to_string(), "It", "seems"),
            n => (format!("{n} tests"), "They", "seem"),
        };
        let more = match self.tests.len().saturating_sub(NAMED) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let names = match names.is_empty() {
            true => String::new(),
            false => format!(": {}{more}", names.join(", ")),
        };
        format!(
            "{tests} failed with {} while other changes were tested, and alone the outcome was \
             another one, which is what counts{names}. {they} {seem} to disturb what runs at the \
             same time, such as through a fixed file or port.",
            changes(self.changes, "", "").trim_end()
        )
    }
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

/// Whether more workers save time. `alone` is what all changes take with one. Of a change that is
/// caught one test runs once more with nothing beside it, and `once_more` is that time for all of
/// them, since nobody knows yet which are caught. `making` is what the other workers take to start.
pub fn is_worth_it(workers: usize, alone: Duration, once_more: Duration, making: Duration) -> bool {
    let workers = u32::try_from(workers).unwrap_or(u32::MAX).max(1);
    making + alone / workers + once_more < alone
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
        // Each change has ten tests, and then one.
        assert!(is_worth_it(4, secs(100), secs(10), secs(1)));
        assert!(!is_worth_it(4, secs(10), secs(10), secs(1)));
        assert!(!is_worth_it(1, secs(100), secs(10), secs(1)));
    }

    #[test]
    fn the_note_names_the_tests_and_says_when_one_worker_went_on() {
        let mut disturbed = Disturbed::default();
        assert!(disturbed.notes().is_empty());
        disturbed.add(Some("a".to_string()));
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
            disturbed.add(Some(name.to_string()));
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
        disturbed.tests.clear();
        let note = disturbed.notes().concat();
        assert!(note.starts_with("A test failed with 5 changes"), "{note}");
        assert!(note.contains("which is what counts. It seems"), "{note}");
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
