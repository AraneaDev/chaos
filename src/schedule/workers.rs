//! Tests mutants in several lanes at once. The outcomes are the same as with one lane: what
//! load can change is done once more with nothing else running.

use super::first_run::{Seen, plain_job};
use super::lane::{Env, Halt, Lane, Open, UnderLoad};
use super::mutants::{Tested, in_own_session, in_shared_session};
use super::together::{
    FIRST_RUN_TOOK_LONG, TESTS_CLASH, copies, fitting_copies, join_all, stopped_beside,
    try_join_all,
};
use super::trial::{self, Ended, Trial};
use super::warm;
use super::{Board, Failure, Progress, reason};
use crate::limits::{must_stop_one, worker_count};
use crate::mutant::Outcome;
use crate::python::instrument::{Instrumented, instrument_again};
use crate::sandbox::{Made, Sandbox};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// What a job costs besides its tests.
const PER_JOB: Duration = Duration::from_millis(30);
/// The extra copies of the project, each with the file that was made for it.
pub type Copies = OnceLock<Vec<(Sandbox, Instrumented)>>;

/// A mutant that has to be tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Task {
    pub id: u32,
    /// It is reached while the project loads, so it needs a session of its own.
    pub while_loading: bool,
    /// How often something of it may run again after a signal, in all lanes together.
    pub reruns_left: usize,
}

impl Task {
    fn trial(self, seen: &Seen) -> Trial {
        let tests = if self.while_loading {
            seen.all_tests(self.id)
        } else {
            seen.tests_for(self.id)
        };
        let mut trial = Trial::new(tests, self.id, self.while_loading, seen.lost);
        *trial.reruns_left() = self.reruns_left;
        trial
    }
}

/// Opens lanes next to `main`, as many as are worth it and fit. A lane that cannot be made
/// is no error. With a reason when the tests do not allow more than one.
pub async fn more_lanes<'a>(
    env: &'a Env<'a>,
    main: &mut Lane<'a>,
    seen: &Seen,
    tasks: &[Task],
    first_run: Duration,
    copies: &'a Copies,
) -> Result<(Vec<Lane<'a>>, Option<&'static str>), Failure> {
    let settings = env.ctx.settings;
    // Every lane has a session that waits and a job.
    let each = main.memory() + env.watch.peak();
    let machine = env.watch.machine();
    let count = worker_count(&machine, each, settings).min(tasks.len());
    let chosen = settings.workers.is_some();
    if count < 2 || !main.has_shared_open() {
        return Ok((Vec::new(), None));
    }
    let made = env.ctx.sandbox.made();
    if !chosen && !is_worth_it(count, main, seen, tasks, made) {
        return Ok((Vec::new(), None));
    }
    if first_run > settings.time_limit / 10 {
        return Ok((Vec::new(), Some(FIRST_RUN_TOOK_LONG)));
    }
    let extra = fitting_copies(env.ctx.sandbox).min(count - 1);
    let new = copy(env, extra).await?;
    let new = copies.get_or_init(|| new);

    let opening = new.iter().enumerate().map(|(number, (sandbox, source))| {
        let lane = main.another(number + 1, sandbox, source);
        Box::pin(open(env, lane, main.tests()))
    });
    let mut lanes = Vec::new();
    for lane in join_all(opening.collect()).await {
        lanes.extend(lane?);
    }
    if lanes.is_empty() {
        return Ok((lanes, None));
    }
    let why_not = why_not_side_by_side(env, main, &mut lanes, seen).await?;
    if why_not.is_some() {
        close_all(&mut lanes).await;
        lanes.clear();
    }
    Ok((lanes, why_not))
}

/// Whether more lanes save more time than it takes to make them.
fn is_worth_it(count: usize, main: &Lane<'_>, seen: &Seen, tasks: &[Task], made: Made) -> bool {
    let all_tests = Duration::from_millis(seen.tests.iter().map(|m| m.test.millis).sum());
    let one = |task: &Task| {
        if task.while_loading {
            main.start_time() + all_tests + PER_JOB
        } else {
            let tests = seen.tests.iter().filter(|m| m.reached.contains(&task.id));
            Duration::from_millis(tests.map(|m| m.test.millis).sum()) + PER_JOB
        }
    };
    let alone: Duration = tasks.iter().map(one).sum();
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    // The copies are made one after the other, the rest is done side by side.
    let making = made.took * (count - 1) + main.start_time() + all_tests;
    making + alone / count < alone
}

/// Makes copies of the project until one fails.
async fn copy(env: &Env<'_>, count: usize) -> Result<Vec<(Sandbox, Instrumented)>, Failure> {
    let sandboxes = copies(
        env,
        env.ctx.project,
        &env.ctx.settings.exclude,
        env.ctx.sandbox,
        count,
    )
    .await?;
    let mut made = Vec::new();
    for sandbox in sandboxes {
        let ctx = env.ctx;
        let runtime = sandbox.runtime_dir();
        let left_out = &ctx.instrumented.left_out;
        if let Ok(source) = instrument_again(ctx.source, ctx.switched, left_out, ctx.token, runtime)
        {
            made.push((sandbox, source));
        }
    }
    Ok(made)
}

/// `None` when its session cannot be used.
async fn open<'a>(
    env: &Env<'_>,
    mut lane: Lane<'a>,
    tests: &[String],
) -> Result<Option<Lane<'a>>, Failure> {
    if must_stop_one(&env.watch.machine()) {
        return Ok(None);
    }
    let files = lane.files().to_vec();
    match lane.open(&files, lane.start_limit(), false).await {
        Ok(Open::Ready { .. }) if lane.tests() == tests => return Ok(Some(lane)),
        Ok(_) | Err(Halt::Deadline | Halt::Memory) => {}
        Err(Halt::Failed(failure)) => return Err(failure),
    }
    lane.close().await;
    Ok(None)
}

/// Runs all tests in every lane at the same time, with nothing active. Tests that use the
/// same port or the same file outside the project fail then, and would kill mutants. Gives the
/// reason when that cannot be done.
async fn why_not_side_by_side<'a>(
    env: &Env<'_>,
    main: &mut Lane<'a>,
    lanes: &mut [Lane<'a>],
    seen: &Seen,
) -> Result<Option<&'static str>, Failure> {
    let tests: Vec<String> = seen.tests.iter().map(|m| m.test.id.clone()).collect();
    let usual = seen.tests.iter().map(|m| m.test.millis).sum();
    let limit = trial::limit(usual).min(env.left());
    let run =
        async |lane: &mut Lane<'a>| match lane.run_plain(plain_job(tests.clone()), limit).await {
            Ok(Ended::Done(result)) => {
                let failed = result.tests.into_iter().filter(|test| !test.passed);
                Ok(Ok(failed.map(|test| test.id).collect::<Vec<_>>()))
            }
            Ok(Ended::Stopped(signal)) => Ok(Err(stopped_beside(signal))),
            Ok(_) | Err(Halt::Deadline | Halt::Memory) => Ok(Err(TESTS_CLASH)),
            Err(Halt::Failed(failure)) => Err(failure),
        };
    let all = std::iter::once(&mut *main).chain(lanes.iter_mut());
    let runs = all.map(|lane| Box::pin(run(lane))).collect();
    let mut failed = Vec::new();
    for result in join_all(runs).await {
        match result? {
            Ok(names) => failed.extend(names),
            Err(reason) => return Ok(Some(reason)),
        }
    }
    if failed.is_empty() {
        return Ok(None);
    }
    // Some tests disturb each other in one process, and then fail here without any clash.
    let alone = match run(main).await? {
        Ok(names) => names,
        Err(reason) => return Ok(Some(reason)),
    };
    let clash = !failed.iter().all(|name| alone.contains(name));
    Ok(clash.then_some(TESTS_CLASH))
}

/// Tests all mutants, in all lanes. The first one is never given up.
pub async fn test_all<'a, P: Fn(Progress)>(
    env: &Env<'_>,
    main: &mut Lane<'a>,
    others: &mut [Lane<'a>],
    seen: &Seen,
    board: &Board<P>,
    tasks: Vec<Task>,
    warm_check: Option<(usize, usize)>,
) -> Result<(), Failure> {
    let queue = Mutex::new(VecDeque::from(tasks));
    let again = Mutex::new(Vec::new());
    let lanes = others.len() + 1;
    let work = async |lane: &mut Lane<'a>| -> Result<(), Failure> {
        if let Some((loading, lanes)) = warm_check
            && lane.number() == 0
        {
            // The other lanes start their sessions anew meanwhile.
            warm::check(lane, seen, loading, lanes).await?;
        }
        loop {
            let number = lane.number();
            // Every time there were too many for the memory one worker less goes on.
            if number > 0 && number + env.watch.too_many() >= lanes {
                lane.close().await;
                return Ok(());
            }
            let Some(task) = queue.lock().unwrap().pop_front() else {
                return Ok(());
            };
            if let Some(task) = test(env, lane, seen, board, task, false).await? {
                again.lock().unwrap().push(task);
            }
        }
    };
    let all = std::iter::once(&mut *main).chain(others.iter_mut());
    try_join_all(all.map(|lane| Box::pin(work(lane))).collect()).await?;

    let mut again = again.into_inner().unwrap();
    again.sort();
    for task in again {
        // The last try: what it measures stands, so that no mutant goes missing.
        test(env, main, seen, board, task, true).await?;
    }
    Ok(())
}

/// Tests one mutant. Gives the task back when the result can come from what else ran, but
/// never on the `last` try.
async fn test<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &Seen,
    board: &Board<P>,
    mut task: Task,
    last: bool,
) -> Result<Option<Task>, Failure> {
    let mut trial = task.trial(seen);
    board.begin(env, lane, &trial);
    lane.begin();
    let tested = if task.while_loading {
        in_own_session(lane, task.id, &mut trial).await
    } else {
        in_shared_session(lane, task.id, &mut trial).await
    };
    task.reruns_left = *trial.reruns_left();
    board.end(lane);
    let load = lane.under_load();
    let not_run = |reason| Tested {
        outcome: Outcome::NotRun { reason },
        noticed: None,
    };
    let tested = match tested {
        Ok(tested) if !last && can_differ(&tested.outcome, lane.number(), load) => {
            return Ok(Some(task));
        }
        Err(Halt::Memory) if !last && load.others_ran => return Ok(Some(task)),
        Ok(tested) => tested,
        Err(Halt::Memory) => not_run(reason::NO_MEMORY),
        Err(Halt::Deadline) => not_run(reason::TIME_UP),
        Err(Halt::Failed(failure)) => return Err(failure),
    };
    board.take(task.id, tested);
    Ok(None)
}

/// Whether the first lane can come to another outcome when it runs alone.
fn can_differ(outcome: &Outcome, lane: usize, load: UnderLoad) -> bool {
    match outcome {
        // Its session may be broken in a way that the one of the first lane is not.
        Outcome::NotMeasured {
            reason:
                reason::NO_JOB
                | reason::NO_SESSION
                | reason::STOPPED_BY_TERM
                | reason::STOPPED_BY_KILL
                | reason::STOPPED_BY_UNKNOWN,
        } => load.others_ran || lane > 0,
        Outcome::TimedOut => load.others_ran,
        _ => load.others_ran && load.too_slow,
    }
}

pub async fn close_all(lanes: &mut [Lane<'_>]) {
    join_all(
        lanes
            .iter_mut()
            .map(|lane| Box::pin(lane.close()))
            .collect(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_session_of_another_lane_is_not_final() {
        let alone = UnderLoad::default();
        let others_ran = UnderLoad {
            others_ran: true,
            ..alone
        };
        let not_measured = |reason| Outcome::NotMeasured { reason };
        for reason in [reason::NO_JOB, reason::NO_SESSION] {
            assert!(can_differ(&not_measured(reason), 1, alone), "{reason}");
            assert!(can_differ(&not_measured(reason), 0, others_ran));
            assert!(!can_differ(&not_measured(reason), 0, alone));
        }
        let test = String::new();
        assert!(!can_differ(&Outcome::Killed { test }, 1, others_ran));
        assert!(!can_differ(
            &not_measured(reason::OTHER_TESTS),
            1,
            others_ran
        ));
        assert!(can_differ(&Outcome::TimedOut, 1, others_ran));
        assert!(!can_differ(&Outcome::TimedOut, 1, alone));
        let too_slow = true;
        let slow = UnderLoad {
            too_slow,
            ..others_ran
        };
        assert!(can_differ(&Outcome::Survived { tests_run: 1 }, 1, slow));
    }
}
