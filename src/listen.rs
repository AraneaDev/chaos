//! What an audit tells while it runs. Who listens cannot answer, so listening changes nothing about
//! the audit. It must also not wait: the audit goes on when the call returns.

use crate::mutant::{Mutant, Outcome};
use crate::project::Language;
use crate::schedule::Progress;
use std::collections::BTreeMap;

/// A function that takes a `Progress` listens to no more than that.
pub trait Listen {
    fn progress(&self, progress: Progress);

    /// The code is read, and this is what will be tested.
    fn begin(&self, _begun: &Begun<'_>) {}

    /// All outcomes so far are void, except the known ones.
    fn start_over(&self) {}

    /// Replaces an earlier outcome of the same mutant, as it can prove wrong.
    fn outcome(&self, _id: u32, _outcome: &Outcome) {}

    /// The first run of the tests is over, and none got to these. Their outcome comes later, and
    /// another file with tests can still get to them.
    fn unreached(&self, _ids: &[u32]) {}

    /// The tests start on this mutant. With more workers there can be several at a time.
    fn trying(&self, _id: u32) {}
}

#[derive(Debug, Clone, Copy)]
pub struct Begun<'a> {
    pub source: &'a str,
    pub language: Language,
    /// All that count, with those that are known already.
    pub mutants: &'a [&'a Mutant],
    /// The outcomes of an earlier audit that are used again.
    pub known: &'a BTreeMap<u32, Outcome>,
}

impl<F: Fn(Progress)> Listen for F {
    fn progress(&self, progress: Progress) {
        self(progress);
    }
}

/// Who listens, borrowed.
pub(crate) struct Lent<'a, L: ?Sized>(pub &'a L);

impl<L: Listen + ?Sized> Listen for Lent<'_, L> {
    fn progress(&self, progress: Progress) {
        self.0.progress(progress);
    }

    fn begin(&self, begun: &Begun<'_>) {
        self.0.begin(begun);
    }

    fn start_over(&self) {
        self.0.start_over();
    }

    fn outcome(&self, id: u32, outcome: &Outcome) {
        self.0.outcome(id, outcome);
    }

    fn unreached(&self, ids: &[u32]) {
        self.0.unreached(ids);
    }

    fn trying(&self, id: u32) {
        self.0.trying(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::Tally;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Heard(RefCell<Vec<String>>);

    impl Heard {
        fn add(&self, text: String) {
            self.0.borrow_mut().push(text);
        }
    }

    impl Listen for Heard {
        fn progress(&self, progress: Progress) {
            self.add(format!("{} of {}", progress.done, progress.total));
        }

        fn start_over(&self) {
            self.add("start over".to_string());
        }

        fn outcome(&self, id: u32, outcome: &Outcome) {
            self.add(format!("{id} {outcome:?}"));
        }

        fn unreached(&self, ids: &[u32]) {
            self.add(format!("not yet {ids:?}"));
        }
    }

    fn audit(listen: impl Listen) {
        let missed = Outcome::Survived { tests_run: 1 };
        let mut tally = Tally::new(2, listen);
        tally.unreached([2, 4]);
        tally.unreached([]);
        tally.set_for_now(1, missed.clone());
        tally.set(2, Outcome::NotReached);
        tally.set(1, Outcome::TimedOut);
        tally.grow(3);
        tally.settle_all();
    }

    #[test]
    fn each_outcome_is_told_also_when_it_replaces_one() {
        let heard = Heard::default();
        audit(Lent(&heard));
        audit(Lent(&Lent(&heard as &dyn Listen)));
        let once = [
            "start over",
            "0 of 2",
            "not yet [2, 4]",
            "1 Survived { tests_run: 1 }",
            "0 of 2",
            "2 NotReached",
            "1 of 2",
            "1 TimedOut",
            "2 of 2",
            "2 of 3",
        ];
        assert_eq!(heard.0.into_inner(), [once, once].concat());
    }

    #[test]
    fn a_function_hears_the_progress_and_no_more() {
        let heard = RefCell::new(Vec::new());
        audit(|progress: Progress| heard.borrow_mut().push((progress.done, progress.total)));
        assert_eq!(heard.into_inner(), [(0, 2), (0, 2), (1, 2), (2, 2), (2, 3)]);
    }
}
