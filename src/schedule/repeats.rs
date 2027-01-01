//! Which catches to try again, for a test that seldom fails by itself. No run without a change has
//! shown that, so each test that caught something has to catch it again, the oddest first. To repeat
//! every catch would cost as much as the audit. So the tests share runs, each with a change of its
//! own, and these go on as long as they cost little.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

/// What the repeats may cost, as a part of the time that it took to test the changes.
const PART: u32 = 15;
/// How many turns each test has anyway. With two, one that fails in every second or third run does
/// not get through.
const TURNS: usize = 2;

/// The catches to repeat, of tests that are known by a `T`.
pub struct Repeats<T> {
    /// When testing began, and how long the repeats took since.
    began: Instant,
    took: Duration,
    /// Since when the last turn runs.
    turn: Option<Instant>,
    turns: usize,
    left: BTreeMap<T, VecDeque<u32>>,
    /// The tests that have had their turn.
    done: BTreeSet<T>,
}

impl<T> Default for Repeats<T> {
    fn default() -> Repeats<T> {
        Repeats {
            began: Instant::now(),
            took: Duration::ZERO,
            turn: None,
            turns: 0,
            left: BTreeMap::new(),
            done: BTreeSet::new(),
        }
    }
}

impl<T: Clone + Ord> Repeats<T> {
    /// What each test caught, with the way in which it failed then. A test that has had its turn
    /// gets no other.
    pub fn start(&mut self, caught: impl IntoIterator<Item = (T, u32, String)>) {
        let mut all: BTreeMap<T, Vec<(u32, String)>> = BTreeMap::new();
        for (test, id, way) in caught {
            if !self.done.contains(&test) {
                all.entry(test).or_default().push((id, way));
            }
        }
        let in_order = |caught: &[(u32, String)]| {
            let mut ids = oddest_first(caught);
            ids.extend(ids.clone().iter().take(TURNS.saturating_sub(ids.len())));
            ids
        };
        self.turns = 0;
        self.done.extend(all.keys().cloned());
        let all = all.into_iter();
        self.left = all.map(|(test, all)| (test, in_order(&all))).collect();
    }

    /// For each test the next change to repeat. `None` when there is no more, or no more time for it.
    pub fn next(&mut self) -> Option<BTreeMap<T, u32>> {
        if let Some(since) = self.turn.take() {
            self.took += since.elapsed();
        }
        let testing = self.began.elapsed().saturating_sub(self.took);
        let has_room = self.turns < TURNS || self.took < testing / PART;
        if !has_room || self.left.is_empty() {
            self.left.clear();
            return None;
        }
        self.turns += 1;
        self.turn = Some(Instant::now());
        let left = self.left.iter_mut();
        let turn = left.filter_map(|(test, ids)| Some((test.clone(), ids.pop_front()?)));
        let turn = turn.collect();
        self.left.retain(|_, ids| !ids.is_empty());
        Some(turn)
    }

    /// This one did not fail again, which is enough to know.
    pub fn has_passed(&mut self, test: &T) {
        self.left.remove(test);
    }
}

/// The order in which to repeat what one test caught, given the way in which it failed each time. By
/// chance it fails in the same way each time, and not often. So the rarest way comes first, and one
/// of each way before the second of any.
fn oddest_first(caught: &[(u32, String)]) -> VecDeque<u32> {
    let mut ways: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for (id, way) in caught {
        ways.entry(way).or_default().push(*id);
    }
    let mut ways: Vec<Vec<u32>> = ways.into_values().collect();
    ways.sort_by_key(|ids| (ids.len(), ids[0]));
    let most = ways.iter().map(Vec::len).max().unwrap_or(0);
    let turns = (0..most).flat_map(|turn| ways.iter().filter_map(move |ids| ids.get(turn)));
    turns.copied().collect()
}

/// The way in which a test failed by what its runner says with a trace: the last line of code in it,
/// which is that of the test or near it.
pub fn way_in(message: &str) -> String {
    let mut lines = message.lines().rev().map(str::trim);
    let is_place = |line: &&str| {
        let parts: Vec<&str> = line.split(':').collect();
        parts.windows(2).any(|parts| {
            let is_code = [".php", ".py"].iter().any(|end| parts[0].ends_with(end));
            is_code && parts[1].trim().parse::<u32>().is_ok()
        })
    };
    (lines.find(is_place)).map_or_else(|| way(message), str::to_string)
}

/// The way in which a test failed: its message without the values in there, which are others for each
/// change.
pub fn way(message: &str) -> String {
    const VALUES: [&str; 8] = [
        "undefined",
        "null",
        "None",
        "NaN",
        "Infinity",
        "-Infinity",
        "true",
        "false",
    ];
    let mut text = String::new();
    let mut quote = None;
    for c in message.chars() {
        match quote {
            Some(open) if c == open || c == '\n' => quote = None,
            Some(_) => {}
            None if matches!(c, '\'' | '"' | '`') => quote = Some(c),
            None => text.push(c),
        }
    }
    let is_value =
        |word: &str| word.contains(|c: char| c.is_ascii_digit()) || VALUES.contains(&word);
    let words: Vec<&str> = text.split_whitespace().filter(|w| !is_value(w)).collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_of_each_way_comes_first_and_the_rarest_before_the_others() {
        let caught = |all: &[(u32, &str)]| -> Vec<(u32, String)> {
            all.iter().map(|(id, way)| (*id, way.to_string())).collect()
        };
        let all = caught(&[(1, "a"), (2, "a"), (3, "b"), (4, "a"), (5, "b"), (6, "c")]);
        assert_eq!(oddest_first(&all), [6, 3, 1, 5, 2, 4]);
        assert!(oddest_first(&[]).is_empty());
    }

    #[test]
    fn each_test_has_two_turns_however_short_the_time_and_no_second_start() {
        let mut repeats = Repeats::default();
        let caught = [("a", 1), ("a", 2), ("a", 6), ("b", 3)];
        repeats.start(caught.map(|(test, id)| (test, id, String::new())));
        assert_eq!(repeats.next(), Some(BTreeMap::from([("a", 1), ("b", 3)])));
        assert_eq!(repeats.next(), Some(BTreeMap::from([("a", 2), ("b", 3)])));
        // By now the repeats took all of the time.
        assert_eq!(repeats.next(), None);
        let caught = [("b", 4), ("c", 5)];
        repeats.start(caught.map(|(test, id)| (test, id, String::new())));
        assert_eq!(repeats.next(), Some(BTreeMap::from([("c", 5)])));
    }

    #[test]
    fn the_last_line_of_code_is_the_way_when_there_is_one() {
        let php = "Failed asserting that 1 is 2.\n\n/p/src/A.php:3\n/p/tests/ATest.php:12\n";
        assert_eq!(way_in(php), "/p/tests/ATest.php:12");
        let python = "E  assert 1 == 2\n\ntests/test_a.py:5: AssertionError";
        assert_eq!(way_in(python), "tests/test_a.py:5: AssertionError");
        assert_eq!(way_in("took 12 ms"), "took ms");
    }

    #[test]
    fn values_do_not_make_another_way() {
        let one = way("expected 12 to be 3 // Object.is equality");
        assert_eq!(one, way("expected 5 to be 104 // Object.is equality"));
        assert_eq!(
            way("expected 'a' to be 'bc'"),
            way("expected '' to be 'd e'")
        );
        assert_eq!(
            one,
            way("expected undefined to be -4 // Object.is equality")
        );
        assert_ne!(one, way("expected 0.05 to be greater than 0.1"));
    }
}
