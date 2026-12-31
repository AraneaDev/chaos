//! Who listens to an audit has seen the same in the end as its results say.

use chaos::listen::Listen;
use chaos::mutant::Outcome;
use chaos::schedule::{Failure, Progress, Results};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

pub struct Told<F> {
    outcomes: RefCell<BTreeMap<u32, Outcome>>,
    /// How often the tests started on one.
    tries: RefCell<BTreeMap<u32, usize>>,
    /// What no test gets to, as far as that was told before the tests started on one.
    early: RefCell<BTreeSet<u32>>,
    /// The one that the tests started on last.
    last: Cell<Option<u32>>,
    /// Those that got an answer while another one was told to be tried.
    behind: RefCell<Vec<u32>>,
    /// Those that were told to be tried and have no answer since.
    waiting: RefCell<BTreeSet<u32>>,
    /// Those that got an answer when no test ran any more, as after the doc tests of Rust: each
    /// was told when it was tried, and their answers are joined with the others at the end.
    at_the_end: RefCell<Vec<u32>>,
    has_doc_tests: bool,
    on_progress: F,
}

impl<F: Fn(Progress)> Told<F> {
    pub fn new(on_progress: F) -> Told<F> {
        Told {
            outcomes: RefCell::default(),
            tries: RefCell::default(),
            early: RefCell::default(),
            last: Cell::default(),
            behind: RefCell::default(),
            waiting: RefCell::default(),
            at_the_end: RefCell::default(),
            has_doc_tests: false,
            on_progress,
        }
    }

    #[allow(dead_code)]
    pub fn with_doc_tests(on_progress: F) -> Told<F> {
        Told {
            has_doc_tests: true,
            ..Told::new(on_progress)
        }
    }

    pub fn check(&self, results: &Result<Results, Failure>) {
        let Ok(results) = results else {
            return;
        };
        assert_eq!(*self.outcomes.borrow(), results.outcomes);
        let behind = self.behind.borrow();
        assert!(
            behind.is_empty(),
            "not told to be tried by then: {behind:?}"
        );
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
        self.last.set(None);
        self.behind.borrow_mut().clear();
        self.waiting.borrow_mut().clear();
        self.at_the_end.borrow_mut().clear();
    }

    fn outcome(&self, id: u32, outcome: &Outcome) {
        let before = self.outcomes.borrow_mut().insert(id, outcome.clone());
        // One that survived can get that outcome back, without another run.
        let is_answer = match outcome {
            Outcome::Killed { .. } | Outcome::TimedOut => before.as_ref() != Some(outcome),
            Outcome::Survived { .. } => before.is_none(),
            _ => false,
        };
        let was_waiting = self.waiting.borrow_mut().remove(&id);
        if is_answer && self.last.get() != Some(id) {
            let place = match self.has_doc_tests && was_waiting {
                true => &self.at_the_end,
                false => &self.behind,
            };
            place.borrow_mut().push(id);
        }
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
        self.last.set(Some(id));
        self.waiting.borrow_mut().insert(id);
        // So that was not the end.
        let mut early = self.at_the_end.borrow_mut();
        self.behind.borrow_mut().append(&mut early);
        *self.tries.borrow_mut().entry(id).or_default() += 1;
    }
}
