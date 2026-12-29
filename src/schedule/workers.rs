//! Tests mutants in several lanes at once. The outcomes are the same as with one lane: what load
//! or another lane can change is done once more with nothing else running, see `beside.rs`.

use super::beside::{self, Costs, Disturbed, Parts, Share, is_disturbed};
use super::confirm::Noticed;
use super::first_run::{Measured, Seen, plain_job};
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
/// is no error. The first reason is there when the tests do not allow more than one, the second
/// tells why there are not more in any case. `share` is what is known of the changes so far.
pub async fn more_lanes<'a>(
    env: &'a Env<'a>,
    main: &mut Lane<'a>,
    seen: &Seen,
    (tasks, share): (&[Task], Share),
    first_run: Duration,
    copies: &'a Copies,
) -> Result<(Vec<Lane<'a>>, Option<&'static str>, Option<&'static str>), Failure> {
    let settings = env.ctx.settings;
    // Every lane has a session that waits and a job.
    let each = main.memory() + env.watch.peak();
    let machine = env.watch.machine();
    let fitting = worker_count(&machine, each, settings);
    let count = fitting.min(tasks.len());
    let limit = beside::limit_of(fitting, tasks.len());
    if count < 2 {
        return Ok((Vec::new(), None, Some(limit)));
    }
    if !main.has_shared_open() {
        return Ok((Vec::new(), None, Some(beside::NO_START)));
    }
    let made = env.ctx.sandbox.made();
    let is_worth_it = || costs(count, main, seen, tasks, made).are_less_with(count, share);
    if !settings.workers_at_any_cost && !is_worth_it() {
        return Ok((Vec::new(), None, Some(beside::NO_GAIN)));
    }
    if first_run > settings.time_limit / 10 {
        return Ok((Vec::new(), Some(FIRST_RUN_TOOK_LONG), None));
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
    let limit = match lanes.len() + 1 < count {
        true => beside::NO_START,
        false => limit,
    };
    if lanes.is_empty() {
        return Ok((lanes, None, Some(limit)));
    }
    let why_not = why_not_side_by_side(env, main, &mut lanes, seen).await?;
    if why_not.is_some() {
        close_all(&mut lanes).await;
        lanes.clear();
    }
    Ok((lanes, why_not, Some(limit)))
}

/// What tells whether more lanes save more time than it takes to make them.
fn costs(count: usize, main: &Lane<'_>, seen: &Seen, tasks: &[Task], made: Made) -> Costs {
    let all_tests = Duration::from_millis(seen.tests.iter().map(|m| m.test.millis).sum());
    let (alone, once_more) = times(tasks, &seen.tests, main.start_time());
    let others = u32::try_from(count - 1).unwrap_or(u32::MAX);
    // The copies are made one after the other, the rest is done side by side.
    let making = made.took * others + main.start_time() + all_tests;
    Costs {
        alone,
        once_more,
        making,
    }
}

/// What all these take with one worker, and what one test of each takes once more.
fn times(tasks: &[Task], tests: &[Measured], start: Duration) -> (Duration, Duration) {
    let (mut alone, mut once_more) = (Duration::ZERO, Duration::ZERO);
    for task in tasks {
        let reach = |m: &&Measured| task.while_loading || m.reached.contains(&task.id);
        let tests = tests.iter().filter(reach);
        let millis: Vec<u64> = tests.map(|m| m.test.millis).collect();
        let all = Duration::from_millis(millis.iter().sum());
        // As if each of its tests takes the same. Others say nothing about it.
        let one = all / u32::try_from(millis.len().max(1)).unwrap_or(u32::MAX);
        let session = if task.while_loading {
            start
        } else {
            Duration::ZERO
        };
        alone += session + all + PER_JOB;
        once_more += session + one + PER_JOB;
    }
    (alone, once_more)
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

/// Tests all mutants, in all lanes. The first one is never given up. Now and then all lanes wait,
/// and what was caught beside others is tested alone. When that shows that the tests disturb each
/// other, `others` is empty afterwards.
pub async fn test_all<'a, P: Fn(Progress)>(
    env: &Env<'_>,
    main: &mut Lane<'a>,
    others: &mut Vec<Lane<'a>>,
    seen: &Seen,
    board: &Board<P>,
    tasks: Vec<Task>,
    mut warm_check: Option<(usize, usize)>,
) -> Result<(), Failure> {
    let mut left = VecDeque::from(tasks);
    let mut again = Vec::new();
    // That was found at the end of the tasks before these.
    if others.is_empty() && !left.is_empty() && board.disturbed().is_too_much() {
        board.change_disturbed(|disturbed| disturbed.one_worker_after = true);
    }
    let mut parts = Parts::new(others.len() + 1);
    while !left.is_empty() {
        let size = parts.next(others.len() + 1, left.len());
        let part = left.drain(..size).collect();
        let mut later = side_by_side(env, main, others, (seen, board), part, warm_check).await?;
        warm_check = None;
        again.append(&mut later.again);
        if later.caught.is_empty() {
            continue;
        }
        // Their next mutant closes these anyway, and a mutant is still active in them.
        let own = others.iter_mut().filter(|lane| !lane.has_shared_open());
        join_all(own.map(|lane| Box::pin(lane.close_session())).collect()).await;
        main.trust_only_alone();
        later.caught.sort_by_key(|(task, _)| *task);
        for (task, beside) in later.caught {
            test_caught(env, main, seen, board, task, beside).await?;
        }
        if !others.is_empty() && board.disturbed().is_too_much() {
            close_all(others).await;
            others.clear();
            board.change_disturbed(|disturbed| disturbed.one_worker_after |= !left.is_empty());
        }
    }
    again.sort();
    if !others.is_empty() {
        main.trust_only_alone();
    }
    for task in again {
        // The last try: what it measures stands, so that no mutant goes missing.
        test(env, main, seen, board, task, Beside::Nothing).await?;
    }
    Ok(())
}

/// The mutants that need another run without other lanes.
#[derive(Default)]
struct Later {
    /// When all others are done.
    again: Vec<Task>,
    /// As soon as all lanes wait, with what noticed them.
    caught: Vec<(Task, Tested)>,
}

/// Tests these mutants in all lanes at the same time.
async fn side_by_side<'a, P: Fn(Progress)>(
    env: &Env<'_>,
    main: &mut Lane<'a>,
    others: &mut [Lane<'a>],
    (seen, board): (&Seen, &Board<P>),
    tasks: VecDeque<Task>,
    warm_check: Option<(usize, usize)>,
) -> Result<Later, Failure> {
    let queue = Mutex::new(tasks);
    let later = Mutex::new(Later::default());
    let lanes = others.len() + 1;
    let beside = if lanes > 1 {
        Beside::Lanes
    } else {
        Beside::NoLane
    };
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
            match test(env, lane, seen, board, task, beside).await? {
                Went::Done(_) => {}
                Went::Again(task) => later.lock().unwrap().again.push(task),
                Went::Caught(task, tested) => {
                    board.wait(task, tested.noticed.as_ref());
                    later.lock().unwrap().caught.push((task, tested));
                }
            }
        }
    };
    let all = std::iter::once(main).chain(others.iter_mut());
    try_join_all(all.map(|lane| Box::pin(work(lane))).collect()).await?;
    Ok(later.into_inner().unwrap())
}

/// Tests a mutant alone that was caught beside other lanes: first with the test that did so, and
/// when that one passes, as any other that has to run alone.
async fn test_caught<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &Seen,
    board: &Board<P>,
    mut task: Task,
    beside: Tested,
) -> Result<(), Failure> {
    board.waits_no_longer(task.id);
    let mut is_alone_enough = true;
    if let Some(Noticed::By(test)) = &beside.noticed {
        let mut trial = task.trial(seen);
        trial.keep_only(|id| id == test.id);
        match run(env, lane, board, &mut task, &mut trial).await {
            Ok(tested) if is_noticed(&tested.outcome) => {
                board.take(task.id, tested);
                return Ok(());
            }
            Ok(_) => is_alone_enough = false,
            Err(halt) => {
                board.take(task.id, not_run(halt)?);
                return Ok(());
            }
        }
    }
    let went = test(env, lane, seen, board, task, Beside::Nothing).await?;
    let Went::Done(now) = went else {
        return Ok(());
    };
    if now == beside.outcome {
        // It needs the tests before it to notice the mutant.
        if !is_alone_enough {
            board.change_disturbed(Disturbed::add_in_order);
        }
    } else if is_disturbed(&beside.outcome, &now) {
        let test = match beside.outcome {
            Outcome::Killed { test } => Some(test),
            _ => beside.failed_early,
        };
        // One that only did not come to the mutant has not failed.
        if let Some(test) = test {
            board.change_disturbed(|disturbed| disturbed.add(test));
        }
    }
    Ok(())
}

fn is_noticed(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Killed { .. } | Outcome::TimedOut)
}

/// The outcome of a mutant for which there was no memory or no time.
fn not_run(halt: Halt) -> Result<Tested, Failure> {
    let reason = match halt {
        Halt::Memory => reason::NO_MEMORY,
        Halt::Deadline => reason::TIME_UP,
        Halt::Failed(failure) => return Err(failure),
    };
    Ok(Tested {
        outcome: Outcome::NotRun { reason },
        noticed: None,
        failed_early: None,
    })
}

/// What can run at the same time as a mutant is tested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beside {
    /// Other lanes.
    Lanes,
    /// Only what this lane starts itself, since it is the only one.
    NoLane,
    /// The same, and this is the last try.
    Nothing,
}

/// What came of testing a mutant.
enum Went {
    /// The board has this outcome.
    Done(Outcome),
    /// It has to be tested again when all others are done.
    Again(Task),
    /// It was caught, and that has to happen again alone.
    Caught(Task, Tested),
}

/// Runs the tests of `trial` with its mutant.
async fn run<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &Board<P>,
    task: &mut Task,
    trial: &mut Trial,
) -> Result<Tested, Halt> {
    board.begin(env, lane, trial);
    lane.begin();
    let tested = if task.while_loading {
        in_own_session(lane, task.id, trial).await
    } else {
        in_shared_session(lane, task.id, trial).await
    };
    task.reruns_left = *trial.reruns_left();
    board.end(lane);
    tested
}

/// Tests one mutant. Gives the task back when the result can come from what else ran, but
/// never on the last try.
async fn test<P: Fn(Progress)>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    seen: &Seen,
    board: &Board<P>,
    mut task: Task,
    beside: Beside,
) -> Result<Went, Failure> {
    let mut trial = task.trial(seen);
    let tested = run(env, lane, board, &mut task, &mut trial).await;
    let load = lane.under_load();
    let is_last = beside == Beside::Nothing;
    let tested = match tested {
        Ok(tested) if !is_last && can_differ(&tested.outcome, lane.number(), load) => {
            return Ok(Went::Again(task));
        }
        Ok(tested) if beside == Beside::Lanes && is_only_seen_beside(&tested.outcome, load) => {
            return Ok(Went::Caught(task, tested));
        }
        Err(Halt::Memory) if !is_last && load.others_ran => return Ok(Went::Again(task)),
        Ok(tested) => tested,
        Err(halt) => not_run(halt)?,
    };
    let outcome = tested.outcome.clone();
    board.take(task.id, tested);
    Ok(Went::Done(outcome))
}

/// Whether the first lane can come to another outcome when it runs alone. For a test that failed
/// see `is_only_seen_beside`.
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

/// Whether a test failed while something ran beside it, which can be why it did. One that fails
/// before it comes to the mutant leaves it without a result.
fn is_only_seen_beside(outcome: &Outcome, load: UnderLoad) -> bool {
    let is_that = matches!(
        outcome,
        Outcome::Killed { .. }
            | Outcome::NotMeasured {
                reason: reason::NOT_REACHED_AGAIN | reason::NO_RESULT
            }
    );
    load.others_ran && is_that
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
    use super::super::trial::KnownTest;
    use super::*;

    #[test]
    fn a_slow_test_that_reaches_nothing_does_not_count() {
        let test = |id: &str, millis, reached: &[u32]| Measured {
            test: KnownTest {
                id: id.to_string(),
                millis,
            },
            reached: reached.to_vec(),
            loading: Vec::new(),
        };
        let tests = [
            test("a", 100, &[1]),
            test("b", 300, &[1]),
            test("slow", 9000, &[]),
        ];
        let task = |while_loading| Task {
            id: 1,
            while_loading,
            reruns_left: 0,
        };
        let millis = Duration::from_millis;
        let start = millis(1000);
        assert_eq!(
            times(&[task(false), task(false)], &tests, start),
            (2 * (millis(400) + PER_JOB), 2 * (millis(200) + PER_JOB))
        );
        let (alone, once_more) = times(&[task(true)], &tests, start);
        assert_eq!(alone, start + millis(9400) + PER_JOB);
        assert_eq!(once_more, start + millis(9400) / 3 + PER_JOB);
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
        let killed = Outcome::Killed { test };
        assert!(is_only_seen_beside(&killed, others_ran));
        assert!(!is_only_seen_beside(&killed, alone));
        assert!(!is_only_seen_beside(&Outcome::NotReached, others_ran));
        for reason in [reason::NOT_REACHED_AGAIN, reason::NO_RESULT] {
            assert!(is_only_seen_beside(&not_measured(reason), others_ran));
            assert!(!is_only_seen_beside(&not_measured(reason), alone));
        }
        assert!(!is_only_seen_beside(
            &not_measured(reason::OTHER_TESTS),
            others_ran
        ));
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
