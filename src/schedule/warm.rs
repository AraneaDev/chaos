//! Sessions for mutants that work while the file loads, forked from a process that has
//! imported the modules from outside the project once (`python::session::Warm`).
//!
//! Each lane starts its waiting process in the background as soon as its shared session is
//! ready, so that it has imported by the time the mutants that work while loading come.
//! Before the first lane forks a session with a mutant, it forks one with nothing active
//! and runs the tests of the first run there. Unless every result is the same as in the
//! first run, the audit goes on without waiting processes and starts each session anew, as
//! it does without them. Meanwhile the other lanes start their sessions anew. A waiting
//! process is only used when the time it took to import says that it pays back in time.

use super::Failure;
use super::first_run::{Seen, plain_job};
use super::lane::{Halt, Lane, Start};
use super::signals::{Judge, Verdict};
use super::trial::{self, Ended};
use crate::config::WarmStart;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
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
    pub const OTHER_LANE: &str = "the processes that imported the installed modules for two \
         workers imported different modules";
}

/// Whether the audit uses waiting processes, shared by all lanes.
#[derive(Default)]
pub struct Plan {
    state: Mutex<State>,
    /// Sessions with a mutant that were forked from one.
    sessions: AtomicUsize,
    /// The lanes that forked them.
    lanes: Mutex<BTreeSet<usize>>,
    /// Packages the waiting processes leave out, with the reason.
    left_out: Mutex<BTreeMap<String, String>>,
    /// What the first waiting process that was ready imported: from which files, how many
    /// modules, and which packages it left out. The others have to be the same.
    first: Mutex<Option<Imported>>,
}

/// The files of a lane, how many modules its waiting process imported, and which packages
/// it left out.
type Imported = (Vec<PathBuf>, usize, BTreeSet<String>);

#[derive(Default)]
enum State {
    #[default]
    Unused,
    /// The lanes start their waiting processes, which are not checked yet.
    Wanted,
    On,
    /// With the reason for the report, `None` when there is nothing to report.
    Off(Option<&'static str>),
}

impl Plan {
    /// Whether lanes fork their sessions from waiting processes: the check has passed.
    pub fn is_on(&self) -> bool {
        matches!(*self.state.lock().unwrap(), State::On)
    }

    /// Whether lanes start waiting processes, or keep those they have.
    pub fn is_wanted(&self) -> bool {
        matches!(*self.state.lock().unwrap(), State::Wanted | State::On)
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

    pub fn count_session(&self, lane: usize) {
        self.sessions.fetch_add(1, Ordering::Relaxed);
        self.lanes.lock().unwrap().insert(lane);
    }

    /// How many lanes forked sessions.
    pub fn lanes(&self) -> usize {
        self.lanes.lock().unwrap().len()
    }

    pub fn sessions(&self) -> usize {
        self.sessions.load(Ordering::Relaxed)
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

    /// Notes what a waiting process imported. False when it differs from the first one: a
    /// lane is only checked through the first lane, so they have to be alike.
    pub fn note_ready(
        &self,
        files: &[PathBuf],
        modules: usize,
        left_out: &BTreeMap<String, String>,
    ) -> bool {
        let names: BTreeSet<String> = left_out.keys().cloned().collect();
        let mut first = self.first.lock().unwrap();
        match &*first {
            None => {
                *first = Some((files.to_vec(), modules, names));
                true
            }
            Some((first_files, first_modules, first_names)) => {
                *first_names == names && (first_files != files || *first_modules == modules)
            }
        }
    }

    fn want(&self) {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, State::Unused) {
            *state = State::Wanted;
        }
    }

    fn turn_on(&self) {
        let mut state = self.state.lock().unwrap();
        if matches!(*state, State::Wanted) {
            *state = State::On;
        }
    }
}

/// How many mutants that work while loading come to each lane.
fn per_lane(loading: usize, lanes: usize) -> usize {
    loading.div_ceil(lanes.clamp(1, loading.max(1)))
}

/// Before the shared mutants: whether the lanes start waiting processes, for `loading`
/// mutants on `lanes` lanes. The imports take less than a whole start, so when even that
/// would not pay, nothing is started.
pub fn want(lane: &Lane<'_>, seen: &Seen, loading: usize, lanes: usize) -> bool {
    let wanted = match lane.env().ctx.settings.warm_start {
        WarmStart::Never => false,
        WarmStart::Always => loading > 0,
        WarmStart::WhenItPays => {
            let start = lane.start_time();
            loading >= 2
                && pays(
                    start,
                    Duration::ZERO,
                    start,
                    tests_time(seen),
                    loading,
                    lanes,
                )
        }
    };
    if wanted {
        lane.env().warm.want();
    }
    wanted
}

fn tests_time(seen: &Seen) -> Duration {
    Duration::from_millis(seen.tests.iter().map(|m| m.test.millis).sum())
}

/// Whether forking saves more time than the check costs, in the lane that waits longest.
/// Every lane but the first starts its first mutant anew while the first lane checks, so
/// each saves the imports of all its sessions but one. The check costs a forked start,
/// which is a start without the imports, and one run of the tests; and a first pass of
/// the imports, in case it had to start anew without packages to leave out.
fn pays(
    import: Duration,
    first_pass: Duration,
    start: Duration,
    tests: Duration,
    loading: usize,
    lanes: usize,
) -> bool {
    let saved = import * (per_lane(loading, lanes) as u32).saturating_sub(1);
    let check = start.saturating_sub(import) + tests + first_pass;
    saved > check.max(MIN_CHECK)
}

/// The least a check costs, whatever the times say: a fork and the messages around it.
const MIN_CHECK: Duration = Duration::from_millis(50);

/// The first lane, before its first mutant that works while loading: waits for its waiting
/// process, decides whether it pays, and compares a session forked from it with nothing
/// active with the first run. Leaves no session open. The plan is on or off afterwards.
pub async fn check(
    lane: &mut Lane<'_>,
    seen: &Seen,
    loading: usize,
    lanes: usize,
) -> Result<(), Failure> {
    let plan = &lane.env().warm;
    if !plan.is_wanted() {
        return Ok(());
    }
    match lane.ready_warm(true).await {
        Ok(true) => {}
        Ok(false) => {
            // Without a list of modules nothing has said why.
            plan.turn_off(None);
            return Ok(());
        }
        Err(halt) => return stop(lane, halt).await,
    }
    let (import, first_pass) = lane.warm_import_time().unwrap_or_default();
    let ids: Vec<String> = seen.tests.iter().map(|m| m.test.id.clone()).collect();
    let limit = trial::limit(seen.tests.iter().map(|m| m.test.millis).sum());
    // The fork first: it closes the shared session, which the first session anew would
    // close as well, and how long that took counts for the check.
    let forked = match lane.start_forked(0).await {
        Ok(Start::Ready) if lane.own_tests() == lane.tests() => {
            let (start, tests) = (lane.start_time(), tests_time(seen) + lane.close_time());
            if lane.env().ctx.settings.warm_start == WarmStart::WhenItPays
                && !pays(import, first_pass, start, tests, loading, lanes)
            {
                plan.turn_off(None);
                lane.close_session().await;
                lane.close_warm().await;
                return Ok(());
            }
            run_checked(lane, ids, limit).await
        }
        Ok(_) => Ok(Ended::Failed { signal: None }),
        Err(halt) => Err(halt),
    };
    // Not in the background: the next session in this sandbox would start while this one
    // still ends, and then could not start its tests.
    lane.close_session().await;
    let forked = match forked {
        Ok(end) => end,
        Err(halt) => return stop(lane, halt).await,
    };
    if as_first_run(seen, &forked) {
        // Stays off when the session could not be forked, and was started anew instead.
        plan.turn_on();
        return Ok(());
    }
    plan.turn_off(Some(why::DIFFERENT));
    lane.close_warm().await;
    Ok(())
}

/// Runs the tests in the forked session, which is forked again when it ended.
async fn run_checked(
    lane: &mut Lane<'_>,
    ids: Vec<String>,
    limit: Duration,
) -> Result<Ended, Halt> {
    let mut judge = Judge::of_one_step();
    loop {
        if !lane.has_shared_open() && !matches!(lane.start_forked(0).await?, Start::Ready) {
            return Ok(Ended::Failed { signal: None });
        }
        let end = lane.run_open(plain_job(ids.clone()), limit).await?;
        match judge.judge(end.signal()) {
            Verdict::Stands => return Ok(end),
            Verdict::RunAgain => {}
            Verdict::NotMeasured { signal } => return Ok(Ended::Stopped(signal)),
        }
    }
}

/// The check was stopped before it could tell.
async fn stop(lane: &mut Lane<'_>, halt: Halt) -> Result<(), Failure> {
    lane.env().warm.turn_off(None);
    lane.close().await;
    match halt {
        Halt::Failed(failure) => Err(failure),
        Halt::Deadline | Halt::Memory => Ok(()),
    }
}

/// Whether one job of all tests of the first run gives what the first run found, where
/// each ran alone: the same tests pass, and together they reach the same mutants. Which
/// test reaches what can depend on the tests before it, so only the whole is compared.
fn as_first_run(seen: &Seen, ended: &Ended) -> bool {
    let Ended::Done(result) = ended else {
        return false;
    };
    let passed: BTreeSet<&str> = (result.tests.iter())
        .filter(|test| test.passed)
        .map(|test| test.id.as_str())
        .collect();
    let expected: BTreeSet<&str> = seen.tests.iter().map(|m| m.test.id.as_str()).collect();
    let reached: BTreeSet<u32> = (result.tests.iter())
        .flat_map(|test| &test.reached)
        .chain(&result.loading)
        .copied()
        .collect();
    let expected_reached: BTreeSet<u32> = (seen.tests.iter())
        .flat_map(|m| m.reached.iter().chain(&m.loading))
        .chain(&seen.loading)
        .copied()
        .collect();
    result.tests.len() == seen.tests.len()
        && passed == expected
        && reached == expected_reached
        && !result.lost_process
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::python::session::{JobResult, TestResult};
    use crate::schedule::first_run::Measured;
    use crate::schedule::trial::KnownTest;

    #[test]
    fn a_waiting_process_is_used_when_its_imports_save_more_time_than_the_check_costs() {
        let ms = Duration::from_millis;
        // 2 mutants on 1 lane: the second saves 220 ms, the check costs 60 ms.
        assert!(pays(ms(220), ms(0), ms(275), ms(6), 2, 1));
        // 4 on 4 lanes: each lane has one, which starts anew while the check runs.
        assert!(!pays(ms(300), ms(0), ms(400), ms(10), 4, 4));
        // Little to import.
        assert!(!pays(ms(20), ms(0), ms(250), ms(10), 2, 1));
        // Slow tests make the check dear.
        assert!(!pays(ms(300), ms(0), ms(400), ms(2000), 8, 2));
        // So does a first pass of the imports, left behind for packages to leave out.
        assert!(!pays(ms(300), ms(400), ms(400), ms(10), 4, 2));
    }

    #[test]
    fn mutants_are_spread_over_the_lanes_that_get_one() {
        assert_eq!(per_lane(2, 1), 2);
        assert_eq!(per_lane(4, 2), 2);
        assert_eq!(per_lane(5, 2), 3);
        assert_eq!(per_lane(3, 8), 1);
        assert_eq!(per_lane(0, 4), 0);
    }

    fn measured(id: &str, reached: Vec<u32>, loading: Vec<u32>) -> Measured {
        Measured {
            test: KnownTest {
                id: id.to_string(),
                millis: 3,
            },
            reached,
            loading,
        }
    }

    fn done(tests: &[(&str, bool, Vec<u32>)], loading: Vec<u32>) -> Ended {
        let tests = (tests.iter())
            .map(|(id, passed, reached)| TestResult {
                id: id.to_string(),
                passed: *passed,
                skipped: false,
                message: String::new(),
                millis: 900,
                reached: reached.clone(),
            })
            .collect();
        Ended::Done(JobResult {
            tests,
            loading,
            reached_others: false,
            loaded: Vec::new(),
            peak_bytes: 1 << 30,
            lost_process: false,
        })
    }

    #[test]
    fn a_forked_session_has_to_give_what_the_first_run_found() {
        let mut seen = Seen::default();
        seen.tests = vec![
            measured("a", vec![1], vec![5]),
            measured("b", vec![1, 2], vec![5]),
        ];
        seen.loading = [5].into();
        // Together, `b` need not reach 1 again, and times and memory may differ.
        assert!(as_first_run(
            &seen,
            &done(&[("a", true, vec![1]), ("b", true, vec![2])], vec![5])
        ));
        assert!(!as_first_run(
            &seen,
            &done(&[("a", true, vec![1]), ("b", false, vec![2])], vec![5])
        ));
        assert!(!as_first_run(
            &seen,
            &done(&[("a", true, vec![1]), ("b", true, vec![])], vec![5])
        ));
        assert!(!as_first_run(
            &seen,
            &done(&[("a", true, vec![1]), ("b", true, vec![2])], vec![])
        ));
        assert!(!as_first_run(
            &seen,
            &done(&[("a", true, vec![1, 2])], vec![5])
        ));
        assert!(!as_first_run(&seen, &Ended::Failed { signal: None }));
    }
}
