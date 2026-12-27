//! What a test notices while other workers run can be their work: the same test runs in two of
//! them at once, and one that uses a fixed file or port outside of the project then disturbs
//! itself. So a change that was caught beside something else is tested again with nothing beside
//! it, and only that result counts. This holds what every language needs for that.

use std::collections::BTreeSet;
use std::time::Duration;

/// After so many changes that a test only seemed to catch, the rest of the audit goes on with one
/// worker. A single one can be chance, such as a port that another program had for a moment, and two
/// can be one clash, seen from both sides. A third says that the tests do this, and each one more
/// costs all tests of its change once more.
const MOST: usize = 3;

/// How many changes each worker gets, about, before the first time that all of them wait.
const FIRST: usize = 2;

/// How many tests the note names.
const NAMED: usize = 3;

/// The tests that failed beside other workers and passed with the same change alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Disturbed {
    pub tests: BTreeSet<String>,
    /// How many changes they seemed to catch.
    pub changes: usize,
    /// The rest of the audit had one worker because of that.
    pub one_worker_after: bool,
}

impl Disturbed {
    pub fn add(&mut self, test: String) {
        self.tests.insert(test);
        self.changes += 1;
    }

    /// Whether the rest of the audit is better done by one worker.
    pub fn is_too_much(&self) -> bool {
        self.changes >= MOST
    }

    pub fn note(&self) -> Option<String> {
        let names: Vec<&str> = self.tests.iter().take(NAMED).map(String::as_str).collect();
        let (tests, they, seem) = match self.tests.len() {
            0 => return None,
            1 => ("1 test".to_string(), "It", "seems"),
            n => (format!("{n} tests"), "They", "seem"),
        };
        let more = match self.tests.len().saturating_sub(NAMED) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let changes = match self.changes {
            1 => "1 change".to_string(),
            n => format!("{n} changes"),
        };
        let after = if self.one_worker_after {
            " After that the audit went on with 1 worker."
        } else {
            ""
        };
        Some(format!(
            "{tests} failed with {changes} while other changes were tested, and passed with the \
             same change alone, which is what counts: {}{more}. {they} {seem} to disturb what runs \
             at the same time, such as through a fixed file or port.{after}",
            names.join(", ")
        ))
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
        assert_eq!(disturbed.note(), None);
        disturbed.add("a".to_string());
        assert!(!disturbed.is_too_much());
        assert_eq!(
            disturbed.note().unwrap(),
            "1 test failed with 1 change while other changes were tested, and passed with the same \
             change alone, which is what counts: a. It seems to disturb what runs at the same \
             time, such as through a fixed file or port."
        );
        for name in ["b", "c", "d", "d"] {
            disturbed.add(name.to_string());
        }
        assert!(disturbed.is_too_much());
        disturbed.one_worker_after = true;
        let note = disturbed.note().unwrap();
        assert!(
            note.starts_with("4 tests failed with 5 changes while"),
            "{note}"
        );
        assert!(note.contains("a, b, c and 1 more. They seem to"), "{note}");
        assert!(note.ends_with("After that the audit went on with 1 worker."));
    }
}
