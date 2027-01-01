//! Runs the steps of a `Trial`, in the shared session or in one of its own.

use super::confirm::Noticed;
use super::lane::{Halt, Lane, Start};
use super::reason;
use super::trial::{Repeat, Step, Trial};
use crate::mutant::Outcome;
use crate::python::session::Job;
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

/// What a mutant is killed by when pytest does not say which file could not be loaded.
const LOADING: &str = "loading the test files";

/// What came of testing a mutant. With `noticed` the outcome is not final before `confirm`.
pub struct Tested {
    pub outcome: Outcome,
    pub noticed: Option<Noticed>,
    /// As `Trial::repeat`.
    pub repeat: Repeat,
    /// The tests that reached the mutant and did not pass with it, or gave no result.
    pub silent: BTreeSet<String>,
}

impl Tested {
    fn by(trial: &Trial, outcome: Outcome) -> Tested {
        Tested {
            outcome,
            noticed: trial.decided_by().cloned().map(Noticed::By),
            repeat: trial.repeat(),
            silent: trial.silent(),
        }
    }

    fn not_measured(reason: &'static str) -> Tested {
        Tested {
            outcome: Outcome::NotMeasured { reason },
            noticed: None,
            repeat: Repeat::default(),
            silent: BTreeSet::new(),
        }
    }
}

/// Tests a mutant that only tests reach.
pub async fn in_shared_session(
    lane: &mut Lane<'_>,
    mutant: u32,
    trial: &mut Trial,
) -> Result<Tested, Halt> {
    loop {
        match trial.next() {
            Step::Finished(outcome) => return Ok(Tested::by(trial, outcome)),
            Step::Check { tests, upto } => {
                trial.record_check(lane.pass_in_order(&tests, upto, false).await?);
            }
            Step::Run { tests, limit } => {
                trial.record(lane.run(job(mutant, tests), limit).await?);
            }
        }
    }
}

/// Tests a mutant that is reached while the project loads, so it has to be active from the
/// start of a session.
pub async fn in_own_session(
    lane: &mut Lane<'_>,
    mutant: u32,
    trial: &mut Trial,
) -> Result<Tested, Halt> {
    let normal = match trial.next() {
        Step::Run { limit, .. } => limit,
        _ => super::trial::limit(0),
    };
    // The start and the first job together.
    let limit = normal + 3 * lane.start_time();
    let end = Instant::now() + limit;
    let outcome = match lane.start_own(mutant, limit, trial.reruns_left()).await? {
        Start::Ready => None,
        Start::Broken { places, .. } => {
            let test = places.into_iter().next();
            Some(Outcome::Killed {
                test: test.unwrap_or_else(|| LOADING.to_string()),
            })
        }
        Start::Stopped(signal) => {
            return Ok(Tested::not_measured(reason::stopped(signal)));
        }
        Start::TimedOut => Some(Outcome::TimedOut),
        Start::Failed(_) => return Ok(Tested::not_measured(reason::NO_SESSION)),
    };
    if let Some(outcome) = outcome {
        return Ok(Tested {
            outcome,
            noticed: Some(Noticed::WhileLoading),
            repeat: Repeat::default(),
            silent: BTreeSet::new(),
        });
    }

    let there: HashSet<&String> = lane.own_tests().iter().collect();
    let same_tests = there == lane.tests().iter().collect();
    if !same_tests {
        // A test that is gone gives no result, and nobody knows whether a new one passes
        // without the mutant. A test that was there before can still fail.
        trial.keep_only(|id| there.iter().any(|test| *test == id));
    }
    let mut first = true;
    loop {
        match trial.next() {
            Step::Finished(outcome) => {
                let tested = Tested::by(trial, outcome);
                return Ok(if same_tests || tested.noticed.is_some() {
                    tested
                } else {
                    Tested::not_measured(reason::OTHER_TESTS)
                });
            }
            Step::Check { tests, upto } => {
                // This closes the own session, so the answer should do for other mutants
                // too. They run the same tests.
                trial.record_check(lane.pass_in_order(&tests, upto, true).await?);
            }
            Step::Run { tests, limit } => {
                let limit = if std::mem::take(&mut first) {
                    limit.max(end.saturating_duration_since(Instant::now()))
                } else {
                    limit
                };
                let reruns_left = trial.reruns_left();
                let end = lane.run_in_own(job(mutant, tests), limit, reruns_left);
                let end = end.await?;
                trial.record(end);
            }
        }
    }
}

fn job(active: u32, tests: Vec<String>) -> Job {
    Job {
        active,
        tests,
        each: Vec::new(),
        stop_at_first_failure: true,
    }
}
