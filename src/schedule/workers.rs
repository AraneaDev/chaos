//! Tests mutants in several lanes at once. The outcomes are the same as with one lane: what
//! load can change is done once more with nothing else running.

use super::first_run::{Seen, plain_job};
use super::lane::{Env, Halt, Lane, Open, UnderLoad};
use super::mutants::{Tested, in_own_session, in_shared_session};
use super::trial::{self, Ended, Trial};
use super::warm;
use super::{Board, Failure, Progress, reason};
use crate::limits::{must_stop_one, worker_count};
use crate::mutant::Outcome;
use crate::python::instrument::{Instrumented, instrument_again};
use crate::python::session::Signal;
use crate::sandbox::{Made, Sandbox};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock};
use std::task::Poll;
use std::time::Duration;

/// What a job costs besides its tests.
const PER_JOB: Duration = Duration::from_millis(30);
/// Disk space that extra copies leave free.
const FREE_SPACE: u64 = 512 * 1024 * 1024;

const FIRST_RUN_TOOK_LONG: &str = "running the tests once took more than a tenth of the time \
     limit, so there was no time to see whether they can run side by side";
const TESTS_CLASH: &str = "the tests fail or take too long when they run side by side";
const STOPPED_BY_TERM: &str = "the tests were stopped by signal 15 (SIGTERM) when they ran side \
     by side, which often means that the machine was short of memory";
const STOPPED_BY_KILL: &str = "the tests were stopped by signal 9 (SIGKILL) when they ran side \
     by side, which often means that the machine was short of memory";

const STOPPED_BY_UNKNOWN: &str = "the tests ended when they ran side by side and it is not known \
     how, which can mean that the machine was short of memory";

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
    let free = env.ctx.sandbox.free_space().unwrap_or(0);
    let extra = fitting_copies(free, made.bytes).min(count - 1);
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

/// How many copies of `bytes` fit on the disk.
fn fitting_copies(free: u64, bytes: u64) -> usize {
    let room = free.saturating_sub(FREE_SPACE).checked_div(bytes);
    room.map_or(usize::MAX, |count| {
        usize::try_from(count).unwrap_or(usize::MAX)
    })
}

/// Makes copies of the project until one fails.
async fn copy(env: &Env<'_>, count: usize) -> Result<Vec<(Sandbox, Instrumented)>, Failure> {
    let project = env.ctx.project.clone();
    let exclude = env.ctx.settings.exclude.clone();
    let cache = env.ctx.sandbox.cache().to_path_buf();
    let stop = env.stop.clone();
    let deadline = env.ctx.deadline;
    let copying = move || -> Vec<Sandbox> {
        // A copy of a large project takes a while, and the time limit covers it too.
        let copies = (0..count).map_while(|_| {
            let go_on = !stop.is_cancelled() && std::time::Instant::now() < deadline;
            go_on.then(|| Sandbox::create_in(&project, &exclude, &cache).ok())?
        });
        copies.collect()
    };
    let sandboxes = match tokio::task::spawn_blocking(copying).await {
        Ok(sandboxes) => sandboxes,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    };
    let mut made = Vec::new();
    for sandbox in sandboxes {
        if let Some(path) = env.ctx.sandbox.changed_between(&sandbox) {
            return Err(Failure::ProjectChanged { path });
        }
        let ctx = env.ctx;
        let runtime = sandbox.runtime_dir();
        let left_out = &ctx.instrumented.left_out;
        if let Ok(source) = instrument_again(ctx.source, ctx.mutants, left_out, ctx.token, runtime)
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
            Ok(Ended::Stopped(Signal::Number(libc::SIGTERM))) => Ok(Err(STOPPED_BY_TERM)),
            Ok(Ended::Stopped(Signal::Unknown)) => Ok(Err(STOPPED_BY_UNKNOWN)),
            Ok(Ended::Stopped(_)) => Ok(Err(STOPPED_BY_KILL)),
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

/// Runs futures side by side, in the order of the list.
async fn join_all<F: Future>(running: Vec<Pin<Box<F>>>) -> Vec<F::Output> {
    let wrapped = running
        .into_iter()
        .map(|future| Box::pin(async { Ok::<_, std::convert::Infallible>(future.await) }));
    match try_join_all(wrapped.collect()).await {
        Ok(all) => all,
        Err(never) => match never {},
    }
}

/// As `join_all`, up to the first error. The others are then dropped halfway, which stops
/// their jobs.
async fn try_join_all<T, E, F: Future<Output = Result<T, E>>>(
    mut running: Vec<Pin<Box<F>>>,
) -> Result<Vec<T>, E> {
    let mut done: Vec<Option<T>> = running.iter().map(|_| None).collect();
    std::future::poll_fn(move |context| {
        for (future, slot) in running.iter_mut().zip(&mut done) {
            if slot.is_none()
                && let Poll::Ready(result) = future.as_mut().poll(context)
            {
                match result {
                    Ok(value) => *slot = Some(value),
                    Err(error) => return Poll::Ready(Err(error)),
                }
            }
        }
        if done.iter().all(Option::is_some) {
            Poll::Ready(Ok(done.iter_mut().filter_map(Option::take).collect()))
        } else {
            Poll::Pending
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_space_limits_the_copies() {
        let mb = 1024 * 1024;
        assert_eq!(fitting_copies(2048 * mb, 500 * mb), 3);
        assert_eq!(fitting_copies(600 * mb, 500 * mb), 0);
        assert_eq!(fitting_copies(0, 1), 0);
        // Where the file system can copy without using space.
        assert_eq!(fitting_copies(0, 0), usize::MAX);
    }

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
