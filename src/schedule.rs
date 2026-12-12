//! Decides which tests run for which mutant, and what the results mean.

mod first_run;
mod lane;
mod mutants;
mod rest;
mod trial;

use crate::config::Settings;
use crate::mutant::{Mutant, Outcome};
use crate::project::Project;
use crate::python::instrument::Instrumented;
use crate::python::select::Selection;
use crate::sandbox::Sandbox;
use first_run::first_run;
use lane::{Env, Halt, Lane};
use mutants::{in_own_session, in_shared_session};
use rest::try_rest;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Instant;
use tokio_util::sync::CancellationToken;
use trial::Trial;

/// Everything that is known before the first test runs.
pub struct Context<'a> {
    pub project: &'a Project,
    pub sandbox: &'a Sandbox,
    /// The audited file as it is in the project.
    pub source: &'a str,
    pub instrumented: &'a Instrumented,
    /// The token that was given to `instrument`.
    pub token: &'a str,
    pub mutants: &'a [Mutant],
    pub selection: &'a Selection,
    pub settings: &'a Settings,
    /// When the whole audit must be over, `settings.time_limit` after its start.
    pub deadline: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Results {
    /// One for every mutant.
    pub outcomes: BTreeMap<u32, Outcome>,
    /// Tests that decided about mutants, without the unreliable ones and those of `rest`.
    pub tests_used: usize,
    /// Test files in the rings that were run.
    pub files_used: usize,
    /// Test files in rings that were not run, or not completely.
    pub files_left_out: usize,
    /// Test files that do not seem to load the audited file and were not run completely:
    /// from `Selection::rest`, or after a fallback the ones pytest cannot load.
    pub other_files_not_tried: usize,
    /// Tests that fail alone and pass together with the others, so they depend on those.
    pub unreliable_tests: Vec<String>,
    pub no_test_loads_file: bool,
    /// The time was up before every mutant was tested.
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("These tests fail without any change to the code: {}", .names.join(", "))]
    TestsFail { names: Vec<String> },
    #[error(
        "These tests pass on the original file and fail on the copy Chaos has prepared: {}. \
         A possible cause is that they look at the names in the module, because Chaos adds \
         two: `_chaos_sys` and `_chaos_rt`",
        .names.join(", ")
    )]
    BrokenByChaos { names: Vec<String> },
    #[error("The tests load another copy of the file: {}", .path.display())]
    OtherCopyLoaded { path: PathBuf },
    #[error("pytest cannot load the tests:\n{text}")]
    CannotCollect { text: String },
    #[error("The audit was cancelled")]
    Cancelled,
}

/// How many of the mutants have an outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

/// Tests every mutant. No process is left when this returns. When its future is dropped,
/// what still runs is killed, but nobody waits for it.
pub async fn test_mutants(
    ctx: &Context<'_>,
    stop: CancellationToken,
    progress: impl Fn(Progress),
) -> Result<Results, Failure> {
    let env = Env { ctx, stop };
    let mut lane = Lane::new(&env, ctx.instrumented);
    let mut board = Board::new(ctx.mutants.len(), progress);
    let results = audit(&env, &mut lane, &mut board).await;
    lane.close().await;
    if env.stop.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    results
}

async fn audit<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &mut Board<P>,
) -> Result<Results, Failure> {
    for left_out in &env.ctx.instrumented.left_out {
        let reason = left_out.reason;
        board.set(left_out.id, Outcome::NotMeasured { reason });
    }
    let written: BTreeSet<u32> = env
        .ctx
        .mutants
        .iter()
        .map(|m| m.id)
        .filter(|id| !board.outcomes.contains_key(id))
        .collect();
    if env.left().is_zero() {
        let reason = reason::TIME_UP;
        for &id in &written {
            board.set(id, Outcome::NotRun { reason });
        }
        return Ok(Results {
            outcomes: std::mem::take(&mut board.outcomes),
            tests_used: 0,
            files_used: 0,
            files_left_out: env.ctx.selection.total(),
            other_files_not_tried: env.ctx.selection.rest.len(),
            unreliable_tests: Vec::new(),
            no_test_loads_file: false,
            partial: !written.is_empty(),
        });
    }
    let mut seen = first_run(env, lane, &written).await?;
    if !seen.loaded
        && let Some(path) = seen.other_copy.take()
    {
        return Err(Failure::OtherCopyLoaded { path });
    }

    // Those with a session of their own come last: each costs a start of the project.
    let reached = seen.reached();
    let (own, shared): (Vec<u32>, Vec<u32>) = written
        .intersection(&reached)
        .partition(|id| seen.loading.contains(id));
    for id in shared {
        let trial = Trial::new(seen.tests_for(id), Some(id), seen.lost);
        let outcome = in_shared_session(lane, id, trial).await;
        board.set(id, or_not_run(outcome)?);
    }
    for id in own {
        let trial = Trial::new(seen.all_tests(), None, seen.lost);
        let outcome = in_own_session(env, lane, id, trial, seen.start_time).await;
        board.set(id, or_not_run(outcome)?);
    }

    let unreached: BTreeSet<u32> = written.difference(&reached).copied().collect();
    let rest = try_rest(env, lane, &mut seen, board, unreached).await?;
    for &id in &rest.unreached {
        board.set(id, seen.unreached(id));
    }
    let no_test_loads_file = !seen.loaded && seen.knows_all();
    let partial = rest.out_of_time
        || (board.outcomes.values()).any(|outcome| matches!(outcome, Outcome::NotRun { .. }));
    Ok(Results {
        outcomes: std::mem::take(&mut board.outcomes),
        tests_used: seen.tests.len(),
        files_used: seen.files_used,
        files_left_out: env.ctx.selection.total() - seen.files_used - seen.files_skipped,
        other_files_not_tried: seen.files_skipped + rest.files_not_tried,
        unreliable_tests: seen.unreliable,
        no_test_loads_file,
        partial,
    })
}

/// A mutant without an outcome because the time is up.
fn or_not_run(outcome: Result<Outcome, Halt>) -> Result<Outcome, Failure> {
    match outcome {
        Ok(outcome) => Ok(outcome),
        Err(Halt::Deadline) => Ok(Outcome::NotRun {
            reason: reason::TIME_UP,
        }),
        Err(Halt::Cancelled) => Err(Failure::Cancelled),
    }
}

/// The outcomes so far. Tells how far it is after every new one.
struct Board<P> {
    outcomes: BTreeMap<u32, Outcome>,
    total: usize,
    progress: P,
}

impl<P: Fn(Progress)> Board<P> {
    fn new(total: usize, progress: P) -> Board<P> {
        let board = Board {
            outcomes: BTreeMap::new(),
            total,
            progress,
        };
        board.tell();
        board
    }

    fn set(&mut self, id: u32, outcome: Outcome) {
        self.outcomes.insert(id, outcome);
        self.tell();
    }

    fn tell(&self) {
        (self.progress)(Progress {
            done: self.outcomes.len(),
            total: self.total,
        });
    }
}

/// Why a mutant has no outcome.
mod reason {
    pub const NO_TEST: &str = "no test that works by itself";
    pub const NO_RESULT: &str = "a test gave no result";
    pub const NO_JOB: &str = "its tests could not be started";
    pub const LEFT_BEHIND: &str =
        "its tests also fail without it, after what an earlier mutant has left behind";
    pub const NO_SESSION: &str = "pytest could not be started";
    pub const LOST_PROCESS: &str =
        "the tests start a process in which Chaos cannot switch mutants on";
    pub const OTHER_TESTS: &str = "it changes which tests there are";
    pub const UNRELIABLE: &str = "only reached by tests that could not be used";
    pub const ALL_UNRELIABLE: &str = "all tests depend on other tests";
    pub const RINGS_LEFT_OUT: &str =
        "not reached by the tests that were run, and there was no time for the others";
    pub const TIME_UP: &str = "the time limit was reached";
}
