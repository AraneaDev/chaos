//! Runs the steps of a `Trial`, in the shared session or in one of its own.

use super::lane::{Env, Halt, Lane, Start};
use super::reason;
use super::trial::{Step, Trial};
use crate::mutant::Outcome;
use crate::python::session::{Job, Session};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// What a mutant is killed by when pytest does not say which file could not be loaded.
const LOADING: &str = "loading the test files";

/// Tests a mutant that only tests reach.
pub async fn in_shared_session(
    lane: &mut Lane<'_>,
    mutant: u32,
    mut trial: Trial,
) -> Result<Outcome, Halt> {
    let mut last = None;
    loop {
        match trial.next() {
            Step::Finished(outcome) => return if_sure(lane, outcome, last).await,
            Step::Run { tests, limit } => {
                last = Some((tests[0].clone(), limit));
                trial.record(lane.run(job(mutant, tests), limit).await?);
            }
        }
    }
}

/// The first test of a job, and the limit of that job. Only that test decides about a
/// mutant, see `Trial`.
type Last = Option<(String, Duration)>;

/// `outcome`, unless what an earlier mutant has left behind can be the cause of it.
async fn if_sure(lane: &mut Lane<'_>, outcome: Outcome, last: Last) -> Result<Outcome, Halt> {
    if let (Outcome::Killed { .. } | Outcome::TimedOut, Some((test, limit))) = (&outcome, last)
        && !lane.is_sure_of(&test, limit).await?
    {
        return Ok(Outcome::NotMeasured {
            reason: reason::LEFT_BEHIND,
        });
    }
    Ok(outcome)
}

/// Tests a mutant that is reached while the project loads, so it has to be active from the
/// start of a session.
pub async fn in_own_session(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    mutant: u32,
    trial: Trial,
    start_time: Duration,
) -> Result<Outcome, Halt> {
    let normal = match trial.next() {
        Step::Run { limit, .. } => limit,
        Step::Finished(_) => super::trial::limit(0),
    };
    let limit = normal + 3 * start_time;
    let end = Instant::now() + limit;
    let session = match lane.start_with(mutant, limit).await? {
        Some(Start::Ready(session)) => session,
        Some(Start::Broken { places, .. }) => {
            let test = places.into_iter().next();
            return Ok(Outcome::Killed {
                test: test.unwrap_or_else(|| LOADING.to_string()),
            });
        }
        Some(Start::TimedOut) => return Ok(Outcome::TimedOut),
        None => {
            return Ok(Outcome::NotMeasured {
                reason: reason::LEFT_BEHIND,
            });
        }
        Some(Start::Failed(_)) => {
            return Ok(Outcome::NotMeasured {
                reason: reason::NO_SESSION,
            });
        }
    };
    let result = in_session(env, lane, &session, mutant, trial, end).await;
    lane.close_own(session).await;
    let (outcome, last) = result?;
    if_sure(lane, outcome, last).await
}

/// The first job may take until `end`.
async fn in_session(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    session: &Session,
    mutant: u32,
    mut trial: Trial,
    end: Instant,
) -> Result<(Outcome, Last), Halt> {
    let there: HashSet<&String> = session.tests().iter().collect();
    let same_tests = there == lane.tests().iter().collect();
    if !same_tests {
        // A test that is gone gives no result, and nobody knows whether a new one passes
        // without the mutant. A test that was there before can still fail.
        trial.keep_only(|id| there.iter().any(|test| *test == id));
    }
    let mut last = None;
    loop {
        match trial.next() {
            Step::Finished(outcome) => {
                let kill = matches!(outcome, Outcome::Killed { .. } | Outcome::TimedOut);
                let outcome = if same_tests || kill {
                    outcome
                } else {
                    Outcome::NotMeasured {
                        reason: reason::OTHER_TESTS,
                    }
                };
                return Ok((outcome, last));
            }
            Step::Run { tests, limit } => {
                let left = end.saturating_duration_since(Instant::now());
                let limit = if last.is_none() {
                    limit.max(left)
                } else {
                    limit
                };
                last = Some((tests[0].clone(), limit));
                let end = env.run(session, job(mutant, tests), limit).await?;
                lane.note_end(&end);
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
