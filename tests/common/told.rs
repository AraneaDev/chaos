//! Who listens to an audit has seen the same in the end as its results say.

use chaos::listen::Listen;
use chaos::mutant::Outcome;
use chaos::schedule::{Failure, Progress, Results};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

pub struct Told<F> {
    outcomes: RefCell<BTreeMap<u32, Outcome>>,
    /// How often the tests started on one.
    tries: RefCell<BTreeMap<u32, usize>>,
    /// What no test gets to, as far as that was told before the tests started on one.
    early: RefCell<BTreeSet<u32>>,
    on_progress: F,
}

impl<F: Fn(Progress)> Told<F> {
    pub fn new(on_progress: F) -> Told<F> {
        Told {
            outcomes: RefCell::default(),
            tries: RefCell::default(),
            early: RefCell::default(),
            on_progress,
        }
    }

    pub fn check(&self, results: &Result<Results, Failure>) {
        let Ok(results) = results else {
            return;
        };
        assert_eq!(*self.outcomes.borrow(), results.outcomes);
        let tries = self.tries.borrow();
        for (id, outcome) in &results.outcomes {
            if matches!(outcome, Outcome::Survived { .. }) {
                assert!(tries.contains_key(id), "{id} was never told to be tried");
            }
            if *outcome == Outcome::NotReached {
                let is_early = self.early.borrow().contains(id);
                assert!(is_early, "{id} is not reached, and that was told late");
            }
        }
    }
}

impl<F: Fn(Progress)> Listen for &Told<F> {
    fn progress(&self, progress: Progress) {
        (self.on_progress)(progress);
    }

    fn start_over(&self) {
        self.outcomes.borrow_mut().clear();
        self.tries.borrow_mut().clear();
        self.early.borrow_mut().clear();
    }

    fn outcome(&self, id: u32, outcome: &Outcome) {
        self.outcomes.borrow_mut().insert(id, outcome.clone());
        if *outcome == Outcome::NotReached {
            self.unreached(&[id]);
        }
    }

    fn unreached(&self, ids: &[u32]) {
        if self.tries.borrow().is_empty() {
            self.early.borrow_mut().extend(ids);
        }
    }

    fn trying(&self, id: u32) {
        *self.tries.borrow_mut().entry(id).or_default() += 1;
    }
}
