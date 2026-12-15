//! Sessions for mutants that work while the file loads, forked from a process that has
//! imported the modules from outside the project once (`python::session::Warm`).
//!
//! Before the first of them, a session forked with nothing active runs the tests of the
//! first run, and so does a new session. Unless every result is the same, the audit goes
//! on without the waiting process and starts each session anew, as it does without it.
//! It is only used when the time it took to import says that it pays back.

use super::Failure;
use super::first_run::{Seen, plain_job};
use super::lane::{Halt, Lane, Start};
use super::trial::{self, Ended};
use crate::config::WarmStart;
use crate::python::session::JobResult;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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
    /// Packages the waiting processes leave out, with the reason.
    left_out: Mutex<BTreeMap<String, String>>,
}

#[derive(Default)]
enum State {
    #[default]
    Unused,
    On,
    /// With the reason for the report, `None` when there is nothing to report.
    Off(Option<&'static str>),
}

impl Plan {
    pub fn is_on(&self) -> bool {
        matches!(*self.state.lock().unwrap(), State::On)
    }

    /// What a waiting process found to leave out, so that those of other lanes leave it out
    /// from the start.
    pub fn left_out(&self) -> BTreeMap<String, String> {
        self.left_out.lock().unwrap().clone()
    }

    pub fn add_left_out(&self, found: &BTreeMap<String, String>) {
        let mut left_out = self.left_out.lock().unwrap();
        left_out.extend(found.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    /// The packages left out, for the report: only when sessions were forked.
    pub fn left_out_names(&self) -> Vec<String> {
        if self.sessions() == 0 {
            return Vec::new();
        }
        self.left_out.lock().unwrap().keys().cloned().collect()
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
/// one. Leaves no session open. Tells whether the audit can use it, for `loading` mutants
/// on `lanes` lanes.
pub async fn prepare(
    lane: &mut Lane<'_>,
    seen: &Seen,
    loading: usize,
    lanes: usize,
) -> Result<bool, Failure> {
    let tests_time = Duration::from_millis(seen.tests.iter().map(|m| m.test.millis).sum());
    let when_it_pays = lane.env().ctx.settings.warm_start == WarmStart::WhenItPays;
    // The imports take less than a whole start: when even that would not pay, it is not
    // worth starting the process to find out.
    let start_time = lane.start_time();
    if when_it_pays && !pays(start_time, loading, lanes, tests_time, start_time) {
        return Ok(false);
    }
    let plan = &lane.env().warm;
    plan.turn_on();
    match lane.start_warm().await {
        Ok(true) => {}
        Ok(false) => {
            // Without a list of modules the plan is still on.
            plan.turn_off(None);
            return Ok(false);
        }
        Err(halt) => return stop(lane, halt).await,
    }
    let tests: Vec<String> = seen.tests.iter().map(|m| m.test.id.clone()).collect();
    let import_time = lane.warm_import_time().unwrap_or_default();
    if when_it_pays && !pays(import_time, loading, lanes, tests_time, start_time) {
        plan.turn_off(None);
        lane.close_warm().await;
        return Ok(false);
    }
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

/// Whether forking `loading` sessions from waiting processes on `lanes` lanes saves more than
/// the check costs. Each lane's waiting process costs about the import time; each forked
/// session saves it. The check runs the tests twice and starts a forked session, which takes
/// the start time without the imports.
fn pays(
    import_time: Duration,
    loading: usize,
    lanes: usize,
    tests_time: Duration,
    start_time: Duration,
) -> bool {
    let saved = import_time * loading.saturating_sub(lanes) as u32;
    let check = 2 * tests_time + start_time.saturating_sub(import_time);
    saved > PAYBACK * check.max(MIN_CHECK)
}

/// How much more than the check the import has to save: the estimate is rough.
const PAYBACK: u32 = 2;
/// The least a check costs, whatever the times say.
const MIN_CHECK: Duration = Duration::from_millis(200);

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
    fn turn_on(&self) {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, State::Unused) {
            *state = State::On;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python::session::TestResult;

    #[test]
    fn a_waiting_process_is_used_when_its_imports_save_more_than_the_check_costs() {
        let ms = Duration::from_millis;
        // 300 ms of imports for 8 mutants on 2 lanes saves 1.8 s; the check costs 0.5 s.
        assert!(pays(ms(300), 8, 2, ms(100), ms(600)));
        // Two mutants on one lane save one import, less than the check.
        assert!(!pays(ms(300), 2, 1, ms(100), ms(600)));
        // Little to import, as in a project of the standard library only.
        assert!(!pays(ms(20), 20, 1, ms(10), ms(250)));
        // Slow tests make the check dear.
        assert!(!pays(ms(300), 8, 2, ms(2000), ms(600)));
    }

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
