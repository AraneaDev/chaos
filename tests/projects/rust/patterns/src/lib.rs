//! Patterns with alternatives and ranges. The tests write down when values go away, how often a
//! guard runs and what a closure takes along, so they fail when a switch changes any of that while
//! it is off.

#![deny(unreachable_patterns, unused_variables)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

pub type Log = Rc<RefCell<Vec<&'static str>>>;

/// It says when it goes away.
pub struct Noisy(pub &'static str, pub Log);

impl Drop for Noisy {
    fn drop(&mut self) {
        self.1.borrow_mut().push(self.0);
    }
}

fn say(log: &Log, word: &'static str) {
    log.borrow_mut().push(word);
}

fn make(log: &Log, name: &'static str) -> Noisy {
    say(log, "made");
    Noisy(name, log.clone())
}

pub enum Kind {
    One(Noisy),
    Two(Noisy),
    Counted(u8, Noisy),
    Nothing,
}

/// The arm takes the value out of what is matched.
pub fn moved(kind: Kind, log: &Log) -> u8 {
    match kind {
        Kind::One(it) | Kind::Two(it) => {
            say(log, "arm");
            drop(it);
            1
        }
        Kind::Counted(1 | 2, it) => {
            say(log, it.0);
            2
        }
        _ => 0,
    }
}

/// What the pattern does not take goes away at the end of the function.
pub fn not_taken(kind: Kind, log: &Log) -> u8 {
    let count = match kind {
        Kind::One(_) | Kind::Two(_) => 1,
        Kind::Counted(3..=5, _) => 2,
        _ => 0,
    };
    say(log, "after");
    count
}

/// What is made in the head stays until the end of the statement.
pub fn temporary(log: &Log, count: u8) -> u8 {
    let sum = match (make(log, "gone"), count) {
        (_, 1 | 2) => {
            say(log, "arm");
            1
        }
        _ => 0,
    } + {
        say(log, "rest");
        1
    };
    say(log, "after");
    sum
}

/// Only the switch does not compile: the guard holds the value that the arm takes apart.
pub fn taken_apart(log: &Log, count: u8) -> u8 {
    match (make(log, "gone"), count) {
        (it, 1 | 2) => {
            say(log, it.0);
            1
        }
        _ => 0,
    }
}

/// It runs once for each side that fits.
pub fn guarded(pair: (u8, u8), log: &Log) -> u8 {
    match pair {
        (1, _) | (_, 1)
            if {
                say(log, "guard");
                pair.0 == 9
            } =>
        {
            1
        }
        (2 | 3, _)
            if {
                say(log, "second");
                true
            } =>
        {
            2
        }
        _ => 0,
    }
}

/// The list can change in the arm, though the value came from it.
pub fn grown(list: &mut Vec<Kind>) -> usize {
    match list.last_mut() {
        Some(Kind::One(_) | Kind::Two(_)) | None => {
            list.push(Kind::Nothing);
            list.len()
        }
        _ => 0,
    }
}

/// Only the switch does not compile: nobody may look while the name can change it.
pub fn renamed(kind: &mut Kind) -> bool {
    match kind {
        Kind::One(it) | Kind::Two(it) => {
            it.0 = "new";
            true
        }
        _ => false,
    }
}

/// Until edition 2024 the lock is still held in the `else`. Nothing waits for it, so taking it twice
/// fails and does not hang.
pub fn is_held(lock: &Mutex<Option<u8>>) -> Option<bool> {
    if let Some(1 | 2) = *lock.try_lock().unwrap() {
        None
    } else {
        Some(lock.try_lock().is_err())
    }
}

/// Before edition 2024 this gets no switch.
pub fn taken_from(list: &mut Vec<u8>) -> usize {
    let mut count = 0;
    while let Some(1 | 2) = list.pop() {
        count += 1;
    }
    count
}

pub fn or_nothing(value: Option<u8>) -> u8 {
    let Some(count @ (1 | 2)) = value else {
        return 0;
    };
    count
}

pub const fn sized(count: u8) -> u8 {
    match count {
        1 | 2 => 1,
        3..=7 => 2,
        _ => 0,
    }
}

/// The closure takes only the number, so the first part goes away with the function.
pub fn captured(log: &Log) -> u8 {
    let pair = (make(log, "first"), 2u8);
    let look = move || match pair {
        (_, 1 | 2) => 1,
        _ => 0,
    };
    say(log, "closure");
    let count = look();
    drop(look);
    say(log, "end");
    count
}

pub fn letters(sign: char, kind: &Kind) -> (bool, bool) {
    (
        matches!(sign, 'a' | 'b' | '0'..='9'),
        matches!(kind, Kind::One(it) | Kind::Two(it) if it.0 == "x"),
    )
}

/// Each of them also takes what the other one does, but for the ends.
pub fn overlapping(count: u8) -> bool {
    matches!(count, 1..=5 | 3..=9)
}

/// Neither of the two can go: the last arm does the same.
pub fn is_gone(word: &str) -> bool {
    match word {
        "rm" | "unlink" => false,
        "rmdir" => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(log: &Log) -> String {
        std::mem::take(&mut *log.borrow_mut()).join(" ")
    }

    #[test]
    fn values_that_are_moved() {
        let log = Log::default();
        let noisy = |name| Noisy(name, log.clone());
        assert_eq!(moved(Kind::One(noisy("a")), &log), 1);
        assert_eq!(moved(Kind::Two(noisy("b")), &log), 1);
        assert_eq!(said(&log), "arm a arm b");
        assert_eq!(moved(Kind::Counted(2, noisy("c")), &log), 2);
        assert_eq!(moved(Kind::Counted(1, noisy("c")), &log), 2);
        assert_eq!(moved(Kind::Counted(9, noisy("e")), &log), 0);
        assert_eq!(moved(Kind::Nothing, &log), 0);
        assert_eq!(said(&log), "c c c c e");
    }

    #[test]
    fn values_that_stay() {
        let log = Log::default();
        let noisy = |name| Noisy(name, log.clone());
        assert_eq!(not_taken(Kind::One(noisy("a")), &log), 1);
        assert_eq!(not_taken(Kind::Two(noisy("b")), &log), 1);
        assert_eq!(not_taken(Kind::Counted(3, noisy("c")), &log), 2);
        assert_eq!(not_taken(Kind::Counted(5, noisy("d")), &log), 2);
        assert_eq!(not_taken(Kind::Counted(6, noisy("e")), &log), 0);
        assert_eq!(said(&log), "after a after b after c after d after e");
    }

    #[test]
    fn values_without_a_name() {
        let log = Log::default();
        assert_eq!([1, 2, 3].map(|count| temporary(&log, count)), [2, 2, 1]);
        let with_arm = "made arm rest gone after";
        assert_eq!(
            said(&log),
            format!("{with_arm} {with_arm} made rest gone after")
        );
        assert_eq!([1, 2, 3].map(|count| taken_apart(&log, count)), [1, 1, 0]);
        assert_eq!(said(&log), "made gone gone made gone gone made gone");
    }

    #[test]
    fn guards() {
        let log = Log::default();
        let pairs = [(1, 1), (2, 5), (3, 5), (5, 1), (1, 5)];
        assert_eq!(pairs.map(|pair| guarded(pair, &log)), [0, 2, 2, 0, 0]);
        assert_eq!(said(&log), "guard guard second second guard guard");
    }

    #[test]
    fn values_that_change() {
        let log = Log::default();
        let noisy = || Noisy("a", log.clone());
        let mut list = vec![];
        assert_eq!(grown(&mut list), 1);
        assert_eq!(grown(&mut list), 0);
        list.push(Kind::One(noisy()));
        assert_eq!(grown(&mut list), 3);
        list.push(Kind::Two(noisy()));
        assert_eq!(grown(&mut list), 5);
        assert!(renamed(&mut Kind::One(noisy())));
        assert!(renamed(&mut Kind::Two(noisy())));
        assert!(!renamed(&mut Kind::Nothing));
    }

    #[test]
    fn a_lock() {
        let held = |value| is_held(&Mutex::new(value));
        assert_eq!((held(Some(1)), held(Some(2))), (None, None));
        let is_old = env!("CARGO_PKG_NAME") == "patterns";
        assert_eq!(held(None), Some(is_old));
    }

    #[test]
    fn lets() {
        assert_eq!(taken_from(&mut vec![5, 1, 2, 1]), 3);
        assert_eq!(taken_from(&mut vec![]), 0);
        assert_eq!([1, 2, 3].map(|count| or_nothing(Some(count))), [1, 2, 0]);
    }

    #[test]
    fn numbers() {
        assert_eq!([0, 1, 2, 3, 7, 8].map(sized), [0, 1, 1, 2, 2, 0]);
        let counts = [0, 1, 3, 4, 5, 9, 10];
        let expected = [false, true, true, true, true, true, false];
        assert_eq!(counts.map(overlapping), expected);
    }

    #[test]
    fn a_closure() {
        let log = Log::default();
        assert_eq!(captured(&log), 1);
        assert_eq!(said(&log), "made closure end first");
    }

    #[test]
    fn letters_and_words() {
        let log = Log::default();
        let one = Kind::One(Noisy("x", log.clone()));
        let two = Kind::Two(Noisy("x", log));
        assert_eq!(letters('a', &one), (true, true));
        assert_eq!(letters('0', &two), (true, true));
        assert_eq!(letters('9', &Kind::Nothing), (true, false));
        assert_eq!(letters('z', &Kind::Nothing), (false, false));
        assert!(is_gone("rmdir") && !is_gone("rm"));
    }
}
