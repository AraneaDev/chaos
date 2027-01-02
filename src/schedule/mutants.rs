//! Runs the steps of a `Trial`, in the shared session or in one of its own.

use super::confirm::Noticed;
use super::lane::{Halt, Lane, Start};
use super::reason;
use super::signals::sent_by_machines;
use super::trial::{KnownTest, Step, Trial};
use crate::mutant::Outcome;
use crate::python::session::Job;
use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

/// What a mutant is killed by when pytest does not say which file could not be loaded.
const LOADING: &str = "loading the test files";

/// What came of testing a mutant. With `noticed` the outcome is not final before `confirm`.
pub struct Tested {
    pub outcome: Outcome,
    pub noticed: Option<Noticed>,
    /// As `Trial::repeats`.
    pub repeats: Vec<KnownTest>,
    /// The tests that reached the mutant and did not pass with it, or gave no result.
    pub silent: BTreeSet<String>,
}

impl Tested {
    fn by(trial: &Trial, outcome: Outcome) -> Tested {
        Tested {
            outcome,
            noticed: trial.decided_by().cloned().map(Noticed::By),
            repeats: trial.repeats(),
            silent: trial.silent(),
        }
    }

    fn not_measured(reason: &'static str) -> Tested {
        Tested {
            outcome: Outcome::NotMeasured { reason },
            noticed: None,
            repeats: Vec::new(),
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

/// Starts the session of a mutant, or gives the reason why that proves nothing.
///
/// A start that ends or hangs without a word about what is broken can have a cause of its own on a
/// busy machine. It is the work of the mutant when a second one goes the same way and one without the
/// mutant starts right after it. When the second one starts, the tests tell.
async fn start(
    lane: &mut Lane<'_>,
    mutant: u32,
    limit: Duration,
    reruns_left: &mut usize,
) -> Result<Result<Start, &'static str>, Halt> {
    let first = lane.start_own(mutant, limit, reruns_left).await?;
    let Some(how) = unexplained(&first) else {
        return Ok(Ok(first));
    };
    let (what, text) = match &first {
        Start::Broken { text, .. } => ("pytest ended while it loaded the tests", text.as_str()),
        _ => ("pytest took too long to load the tests", ""),
    };
    // After one of these signals it was started again already, and ended by the same one.
    let is_twice = matches!(&first, Start::Broken { signal: Some(signal), .. }
        if sent_by_machines(*signal));
    let mut is_same = true;
    if !is_twice {
        let second = lane.start_own(mutant, limit, reruns_left).await?;
        match unexplained(&second) {
            None => {
                lane.env().note_lost(mutant, what, text);
                return Ok(Ok(second));
            }
            Some(now) => is_same = now == how,
        }
    }
    Ok(match (lane.starts_without_mutant().await?, is_same) {
        (true, true) => Ok(first),
        (true, false) => {
            lane.env().note_lost(mutant, what, text);
            Err(reason::NO_SESSION)
        }
        (false, _) => {
            lane.env().note_lost(mutant, what, text);
            Err(reason::NOT_CONFIRMED)
        }
    })
}

/// How a start went wrong when nothing tells what is broken. `None` inside is that it took too long.
fn unexplained(start: &Start) -> Option<Option<String>> {
    match start {
        Start::Broken { status, .. } => status.clone().map(Some),
        Start::TimedOut => Some(None),
        Start::Ready | Start::Stopped(_) | Start::Failed(_) => None,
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
    let started = match start(lane, mutant, limit, trial.reruns_left()).await? {
        Ok(started) => started,
        Err(reason) => return Ok(Tested::not_measured(reason)),
    };
    let outcome = match started {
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
        Start::Failed(text) => {
            let what = "pytest could not be started";
            lane.env().note_lost(mutant, what, &text);
            return Ok(Tested::not_measured(reason::NO_SESSION));
        }
    };
    if let Some(outcome) = outcome {
        return Ok(Tested {
            outcome,
            noticed: Some(Noticed::WhileLoading),
            repeats: Vec::new(),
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
        stop_at_first_failure: true,
    }
}
