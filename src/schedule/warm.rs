//! Sessions for mutants that work while the file loads, forked from a process that has
//! imported the modules from outside the project once (`python::session::Warm`).
//!
//! Before the first of them, a session forked with nothing active runs the tests of the
//! first run, and so does a new session. Unless every result is the same, the audit goes
//! on without the waiting process and starts each session anew, as it does without it.

use super::Failure;
use super::first_run::{Seen, plain_job};
use super::lane::{Halt, Lane, Start};
use super::trial::{self, Ended};
use crate::python::session::JobResult;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Why the audit went on without it, for the report.
pub mod why {
    pub const DIFFERENT: &str = "the tests gave other results in a session forked from the \
         process that had imported the installed modules";
    pub const NOT_FORKED: &str = "the process that had imported the installed modules could \
         not fork a session";
    pub const NOT_STARTED: &str =
        "the process that imports the installed modules could not be started";
    pub const NO_MEMORY: &str = "there was not enough memory for the process that imports the \
         installed modules";
}

/// Whether the audit uses a waiting process, shared by all lanes.
#[derive(Default)]
pub struct Plan {
    state: Mutex<State>,
    /// Sessions with a mutant that were forked from one.
    sessions: AtomicUsize,
}

#[derive(Default)]
enum State {
    #[default]
    Unused,
    /// With what `Warm::start` needs.
    On(std::sync::Arc<Vec<u8>>),
    /// With the reason for the report, `None` when there is nothing to report.
    Off(Option<&'static str>),
}

impl Plan {
    /// What a lane needs to start its waiting process, while the plan is on.
    pub fn modules(&self) -> Option<std::sync::Arc<Vec<u8>>> {
        match &*self.state.lock().unwrap() {
            State::On(modules) => Some(modules.clone()),
            _ => None,
        }
    }

    pub fn is_on(&self) -> bool {
        self.modules().is_some()
    }

    /// From now on no lane uses it. The first reason counts.
    pub fn turn_off(&self, why: Option<&'static str>) {
        let mut state = self.state.lock().unwrap();
        if !matches!(*state, State::Off(_)) {
            *state = State::Off(why);
        }
    }

    pub fn off_reason(&self) -> Option<&'static str> {
        match *self.state.lock().unwrap() {
            State::Off(why) => why,
            _ => None,
        }
    }

    pub fn count_session(&self) {
        self.sessions.fetch_add(1, Ordering::Relaxed);
    }

    pub fn sessions(&self) -> usize {
        self.sessions.load(Ordering::Relaxed)
    }
}

/// How many lanes test the mutants that work while loading, each with a waiting process of
/// its own; 0 to start each session anew. A waiting process costs about one start of
/// pytest, so it is only worth it for at least two mutants, and a lane only for two more.
pub fn lanes(on: bool, loading: usize, lanes: usize) -> usize {
    if !on || loading < 2 {
        return 0;
    }
    lanes.min(loading / 2)
}

/// Starts the waiting process of `lane` and compares a session forked from it with a new
/// one. Leaves no session open. Tells whether the audit can use it.
pub async fn prepare(lane: &mut Lane<'_>, seen: &Seen) -> Result<bool, Failure> {
    let plan = &lane.env().warm;
    let Some(modules) = lane.imported_modules() else {
        return Ok(false);
    };
    plan.turn_on(modules);
    match lane.start_warm().await {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        Err(halt) => return stop(lane, halt).await,
    }
    let tests: Vec<String> = seen.tests.iter().map(|m| m.test.id.clone()).collect();
    let limit = trial::limit(seen.tests.iter().map(|m| m.test.millis).sum());
    let new = match lane.run(plain_job(tests.clone()), limit).await {
        Ok(end) => end,
        Err(halt) => return stop(lane, halt).await,
    };
    let forked = match lane.start_forked(0).await {
        Ok(Start::Ready) if lane.own_tests() == lane.tests() => {
            lane.run_open(plain_job(tests), limit).await
        }
        Ok(_) => Ok(Ended::Failed),
        Err(halt) => Err(halt),
    };
    lane.close_session().await;
    let forked = match forked {
        Ok(end) => end,
        Err(halt) => return stop(lane, halt).await,
    };
    if same(&new, &forked) {
        // Off when the session could not be forked, and was started anew instead.
        return Ok(plan.is_on());
    }
    plan.turn_off(Some(why::DIFFERENT));
    lane.close_warm().await;
    Ok(false)
}

/// The check was stopped before it could tell.
async fn stop(lane: &mut Lane<'_>, halt: Halt) -> Result<bool, Failure> {
    lane.env().warm.turn_off(None);
    lane.close().await;
    match halt {
        Halt::Failed(failure) => Err(failure),
        Halt::Deadline | Halt::Memory => Ok(false),
    }
}

/// Whether two jobs of the same tests gave the same results, apart from times and memory.
fn same(a: &Ended, b: &Ended) -> bool {
    let (Ended::Done(a), Ended::Done(b)) = (a, b) else {
        return false;
    };
    let tests = |result: &JobResult| -> Vec<_> {
        (result.tests.iter())
            .map(|t| (t.id.clone(), t.passed, t.skipped, t.reached.clone()))
            .collect()
    };
    tests(a) == tests(b)
        && a.loading == b.loading
        && a.loaded == b.loaded
        && a.lost_process == b.lost_process
}

impl Plan {
    fn turn_on(&self, modules: Vec<u8>) {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, State::Unused) {
            *state = State::On(std::sync::Arc::new(modules));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python::session::TestResult;

    #[test]
    fn a_waiting_process_needs_two_mutants_for_each_lane() {
        assert_eq!(lanes(true, 0, 4), 0);
        assert_eq!(lanes(true, 1, 4), 0);
        assert_eq!(lanes(true, 2, 4), 1);
        assert_eq!(lanes(true, 7, 4), 3);
        assert_eq!(lanes(true, 20, 4), 4);
        assert_eq!(lanes(false, 20, 4), 0);
    }

    fn done(passed: bool, reached: Vec<u32>, loading: Vec<u32>) -> Ended {
        let test = TestResult {
            id: "t".to_string(),
            passed,
            skipped: false,
            message: String::new(),
            millis: 3,
            reached,
        };
        Ended::Done(JobResult {
            tests: vec![test],
            loading,
            loaded: Vec::new(),
            peak_bytes: 10,
            lost_process: false,
        })
    }

    #[test]
    fn only_times_and_memory_may_differ() {
        let usual = done(true, vec![1], vec![2]);
        let Ended::Done(mut slower) = done(true, vec![1], vec![2]) else {
            unreachable!()
        };
        slower.tests[0].millis = 900;
        slower.peak_bytes = 1 << 30;
        assert!(same(&usual, &Ended::Done(slower)));
        assert!(!same(&usual, &done(false, vec![1], vec![2])));
        assert!(!same(&usual, &done(true, vec![], vec![2])));
        assert!(!same(&usual, &done(true, vec![1], vec![])));
        assert!(!same(&usual, &Ended::Failed));
    }
}
