//! Who listens to an audit has seen the same in the end as its results say.

use chaos::listen::Listen;
use chaos::mutant::Outcome;
use chaos::schedule::{Failure, Progress, Results};
use std::cell::RefCell;
use std::collections::BTreeMap;

pub struct Told<F> {
    outcomes: RefCell<BTreeMap<u32, Outcome>>,
    /// How often the tests started on one.
    tries: RefCell<BTreeMap<u32, usize>>,
    on_progress: F,
}

impl<F: Fn(Progress)> Told<F> {
    pub fn new(on_progress: F) -> Told<F> {
        Told {
            outcomes: RefCell::default(),
            tries: RefCell::default(),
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
        }
    }
}

impl<F: Fn(Progress)> Listen for &Told<F> {
    fn progress(&self, progress: Progress) {
        (self.on_progress)(progress);
    }

    fn start_over(&self) {
        self.outcomes.borrow_mut().clear();
    }

    fn outcome(&self, id: u32, outcome: &Outcome) {
        self.outcomes.borrow_mut().insert(id, outcome.clone());
    }

    fn trying(&self, id: u32) {
        *self.tries.borrow_mut().entry(id).or_default() += 1;
    }
}
