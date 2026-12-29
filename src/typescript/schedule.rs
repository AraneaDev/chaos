//! Tests the mutants of a TypeScript file, in sessions that keep vitest loaded.
//!
//! - A run without a mutant tells which tests reach which mutant.
//! - Before tests decide about mutants together, they run once without one. That gives their
//!   time, and a test that fails there too never kills. When something does fail, that run is
//!   done again in a new session.
//! - Each mutant runs first what is likely to notice it soon, and then all that can. It has
//!   survived only when all of that has passed and has reached it.
//! - What notices a mutant while other lanes are busy has to do so again when nothing else runs, see
//!   `schedule::beside`. All lanes wait for that now and then.
//! - At the end the tests that killed run once more without a mutant. What went wrong since is
//!   the work of something outside of the project, and those mutants are tested again.

mod above;
mod alone;
mod first_run;
mod lane;
mod plan;

use crate::config::Settings;
use crate::limits::{Machine, worker_count};
use crate::mutant::{Mutant, Outcome};
use crate::process::Signal;
use crate::project::Project;
use crate::sandbox::Sandbox;
use crate::schedule::beside::{self, Costs, Disturbed, Parts, SAMPLE, Share};
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::signals::MOST_RERUNS;
use crate::schedule::together::{
    NO_MEMORY_BESIDE, NO_TIME_BESIDE, TESTS_CLASH, copies, fitting_copies, join_all,
    stopped_beside, try_join_all,
};
use crate::schedule::{Failure, Progress, Results, Tally, reason, stopped_later_note};
use crate::typescript::instrument::Instrumented;
use crate::typescript::runner::Runner;
use crate::typescript::session::{FirstRun, JobEnd, Plan, State, TestId};
use first_run::{Seen, first_runs};
use lane::{Job, Lane, Ran, Where};
use plan::{By, Checked, Known, Said, Selection, can_be_load, limit, what_failed};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

/// What a lane needs, about, until that is measured: Node with vitest, and the process of a test
/// file.
const USUAL_MEMORY: u64 = 500 * 1024 * 1024;
/// From how many mutants on another lane saves more than it takes to start it.
const PER_LANE: usize = 8;
/// Everything that is known before the first test runs.
pub struct Context<'a> {
    pub project: &'a Project,
    pub runner: &'a Runner,
    pub sandbox: &'a Sandbox,
    /// The audited file as it is in the project.
    pub source: &'a str,
    pub instrumented: &'a Instrumented,
    /// The token that was given to `instrument`.
    pub token: &'a str,
    /// The mutants to test. `instrumented` can have more, about which nothing is said.
    pub mutants: &'a [Mutant],
    pub settings: &'a Settings,
    /// When the whole audit must be over.
    pub deadline: Instant,
    /// Asked for often. `Machine::now`, except in tests.
    pub machine: &'a (dyn Fn() -> Machine + Sync),
}

/// What every lane needs.
struct Work<'a> {
    ctx: &'a Context<'a>,
    bounds: Bounds<'a>,
    /// The ids of `ctx.mutants`.
    tested: HashSet<u32>,
    seen: OnceLock<Seen>,
    /// The signals that have stopped a step which then ran again, and how often each did. Not
    /// those that a mutant has sent to its own process.
    stops: Mutex<Vec<(Signal, usize)>>,
}

impl<'a> Work<'a> {
    fn new(ctx: &'a Context<'a>, stop: CancellationToken) -> Work<'a> {
        Work {
            ctx,
            bounds: Bounds::new(ctx.deadline, ctx.machine, stop),
            tested: ctx.mutants.iter().map(|m| m.id).collect(),
            seen: OnceLock::new(),
            stops: Mutex::default(),
        }
    }

    /// What the first run gave. Nothing else runs before that is known.
    fn first(&self) -> &FirstRun {
        &self.seen.get().expect("the first run comes first").first
    }

    fn first_took(&self) -> Duration {
        self.seen.get().map_or(Duration::ZERO, |seen| seen.took)
    }
}

/// Tests every mutant. What a person should know about the tests is added to `notes`. No
/// process and no copy of the project that it has made is left when this returns, also when
/// its future is dropped. That can then take a moment.
pub async fn test_mutants(
    ctx: &Context<'_>,
    stop: CancellationToken,
    progress: impl Fn(Progress),
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    let (runner, above_unused) = above::choose(ctx, &stop, notes).await?;
    let ctx = &Context {
        runner: &runner,
        ..*ctx
    };
    let marked = |results: Result<Results, Failure>| {
        results.map(|results| Results {
            config_above_unused: above_unused,
            ..results
        })
    };
    let before = notes.len();
    let results = test_source(ctx, stop.clone(), &progress, notes).await;
    if !matches!(results, Err(Failure::BrokenBySwitches { .. }))
        || !ctx.instrumented.is_type_checked()
    {
        return marked(results);
    }
    // Tests or a setup can build the project with a compiler that checks types. Its lines move
    // when that is turned off, so this is only done when it has to be.
    let unchecked = Context {
        instrumented: &ctx.instrumented.unchecked(),
        ..*ctx
    };
    let mut other = notes[..before].to_vec();
    let again = test_source(&unchecked, stop, &progress, &mut other).await;
    *notes = other;
    marked(again)
}

async fn test_source(
    ctx: &Context<'_>,
    stop: CancellationToken,
    progress: impl Fn(Progress),
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    // In this order, because what is made last is dropped first.
    let work = Work::new(ctx, stop);
    let more: OnceLock<Vec<Sandbox>> = OnceLock::new();
    let tally = Mutex::new(Tally::new(ctx.mutants.len(), progress));
    let results = {
        let mut lanes = vec![Lane::new(&work, 0, ctx.sandbox)];
        let testing = async {
            let results = audit(&work, &mut lanes, &more, &tally, notes).await;
            close_all(&mut lanes).await;
            results
        };
        tokio::select! {
            biased;
            results = testing => results,
            () = work.bounds.watch.run() => unreachable!("it watches until it is dropped"),
        }
    };
    // Deleting many files takes a while.
    let _ = tokio::task::spawn_blocking(move || drop(more)).await;
    work.bounds.check_left()?;
    if work.bounds.stop.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    results
}

async fn close_all(lanes: &mut [Lane<'_>]) {
    join_all(
        lanes
            .iter_mut()
            .map(|lane| Box::pin(lane.close()))
            .collect(),
    )
    .await;
}

/// A mutant that has to be tested.
struct Task {
    id: u32,
    plan: Plan,
    /// How often its jobs can still run again after a signal, in all lanes together.
    reruns_left: AtomicUsize,
}

async fn audit<'a, P: Fn(Progress)>(
    work: &'a Work<'a>,
    lanes: &mut Vec<Lane<'a>>,
    more: &'a OnceLock<Vec<Sandbox>>,
    tally: &'a Mutex<Tally<P>>,
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    let ctx = work.ctx;
    let set = |id, outcome| tally.lock().unwrap().set(id, outcome);
    let left_out = ctx.instrumented.left_out.iter();
    for left_out in left_out.filter(|l| work.tested.contains(&l.id)) {
        let reason = left_out.reason;
        set(left_out.id, Outcome::NotMeasured { reason });
    }
    let switched: Vec<u32> = (ctx.mutants.iter().map(|m| m.id))
        .filter(|id| tally.lock().unwrap().get(*id).is_none())
        .collect();
    let finish = |results: Results| {
        let outcomes = tally.lock().unwrap().take();
        let not_run = |outcome: &Outcome| matches!(outcome, Outcome::NotRun { .. });
        Results {
            partial: results.partial || outcomes.values().any(not_run),
            outcomes,
            ..results
        }
    };
    if switched.is_empty() || work.bounds.left().is_zero() {
        for id in switched {
            let reason = reason::TIME_UP;
            set(id, Outcome::NotRun { reason });
        }
        return Ok(finish(Results {
            workers: 1,
            ..Results::default()
        }));
    }

    let before = work.bounds.watch.machine();
    let limit = more_lanes(work, lanes, switched.len(), more).await?;
    let (seen, mut one_worker_reason) = first_runs(work, lanes, notes).await?;
    let seen = work.seen.get_or_init(|| seen);
    for lane in lanes.iter_mut() {
        lane.know_first();
    }
    let known = Known::new(&seen.first, seen.took);
    let reached = reached(&seen.first);
    let mut tasks = Vec::new();
    for id in switched {
        let plan = seen.first.plan(id);
        if !plan.reaching.is_empty() {
            let reruns_left = AtomicUsize::new(MOST_RERUNS);
            tasks.push(Task {
                id,
                plan,
                reruns_left,
            });
            continue;
        }
        let reason = match reached.contains(&id) {
            true => Some(reason::UNRELIABLE),
            false => seen.is_incomplete.then_some(reason::UNFINISHED),
        };
        set(
            id,
            reason.map_or(Outcome::NotReached, |reason| Outcome::NotMeasured {
                reason,
            }),
        );
    }
    let mut fewer = fewer_lanes(work, lanes, &before, tasks.len()).await;
    let round = Round {
        work,
        known,
        tally,
        checks: Mutex::default(),
        kills: Mutex::default(),
        alone: Mutex::default(),
        disturbed: Mutex::default(),
        kept_free: Mutex::default(),
    };
    // Those with a session of their own come last, because each closes the one that is open.
    tasks.sort_by_key(|task| task.plan.from_start);
    let mut checked = true;
    let count = lanes.len();
    let is_worth_it = |tasks: &[Task], share, making| {
        let costs = costs(&round.known, tasks, making);
        ctx.settings.workers_at_any_cost || costs.are_less_with(count, share)
    };
    // The sessions of the other lanes are open already.
    if count > 1 && !is_worth_it(&tasks, Share::ALL, Duration::ZERO) {
        // A setup of theirs could hold on to something that this lane needs.
        close_all(&mut lanes[1..]).await;
        let rest = tasks.split_off(SAMPLE.min(tasks.len()));
        let ids: Vec<u32> = tasks.iter().map(|task| task.id).collect();
        checked = round.test_all(&mut lanes[..1], tasks).await?;
        let share = Share::of(ids.iter().map(|&id| tally.lock().unwrap().get(id).cloned()));
        if !is_worth_it(&rest, share, work.first_took()) {
            lanes.truncate(1);
            fewer = Some(beside::NO_GAIN);
        }
        tasks = rest;
    }
    if lanes.len() > 1
        && let Some(why_not) = side_by_side(work, lanes, &tasks).await?
    {
        close_all(&mut lanes[1..]).await;
        lanes.truncate(1);
        one_worker_reason = Some(why_not);
    }
    let workers = lanes.len();
    checked &= round.test_all(lanes, tasks).await?;
    let usable = seen.first.tests.iter().filter(|t| t.state == State::Passed);
    Ok(finish(Results {
        tests_used: usable.count(),
        files_used: seen.first.files.len(),
        unreliable_tests: seen.unreliable.clone(),
        no_test_loads_file: !seen.loaded && !seen.is_incomplete,
        partial: !checked,
        workers,
        one_worker_reason,
        fewer_workers_reason: Some(fewer.unwrap_or(limit)),
        disturbed: round.disturbed.into_inner().unwrap(),
        notes_of_file: Vec::from_iter(stopped_later_note(&work.stops.lock().unwrap())),
        ..Results::default()
    }))
}

/// Everything that came by, also in tests that cannot be used.
fn reached(first: &FirstRun) -> HashSet<u32> {
    let by_tests = first.tests.iter().flat_map(|test| &test.reached);
    let by_files = first.files.iter().flat_map(|file| &file.loading);
    (by_tests.chain(by_files).chain(&first.outside.ids))
        .copied()
        .collect()
}

/// Adds lanes next to the first one, as many as seem worth it and fit. One that cannot be made
/// is no error. How much memory they need is only known after the first run. Gives the reason why
/// there are not more.
async fn more_lanes<'a>(
    work: &'a Work<'a>,
    lanes: &mut Vec<Lane<'a>>,
    mutants: usize,
    more: &'a OnceLock<Vec<Sandbox>>,
) -> Result<&'static str, Failure> {
    let (ctx, settings) = (work.ctx, work.ctx.settings);
    // What the user allows is weighed after the first run, when it is known what the tests take.
    let worth = match settings.workers {
        Some(_) => mutants,
        None => 1 + mutants / PER_LANE,
    };
    let fitting = worker_count(&work.bounds.watch.machine(), USUAL_MEMORY, settings);
    let count = fitting.min(worth);
    let limit = beside::limit_of(fitting, mutants);
    if count < 2 {
        return Ok(limit);
    }
    let extra = fitting_copies(ctx.sandbox).min(count - 1);
    let made = copies(
        &work.bounds,
        ctx.project,
        &settings.exclude,
        ctx.sandbox,
        extra,
    )
    .await?;
    for (number, sandbox) in more.get_or_init(|| made).iter().enumerate() {
        lanes.push(Lane::new(work, number + 1, sandbox));
    }
    Ok(match lanes.len() < count {
        true => beside::NO_START,
        false => limit,
    })
}

/// Leaves as many lanes as there is memory for, now that it is known what each needs. With the reason
/// when there were more before.
async fn fewer_lanes(
    work: &Work<'_>,
    lanes: &mut Vec<Lane<'_>>,
    before: &Machine,
    mutants: usize,
) -> Option<&'static str> {
    // With a global setup the next session starts while the one before it still runs.
    let sessions = if work.first().global_setup { 2 } else { 1 };
    let each = lanes[0].memory() * sessions + work.bounds.watch.peak();
    let fitting = worker_count(before, each, work.ctx.settings);
    let count = fitting.min(mutants.max(1));
    if count >= lanes.len() {
        return None;
    }
    close_all(&mut lanes[count..]).await;
    lanes.truncate(count);
    Some(beside::limit_of(fitting, mutants))
}

/// What tells whether more lanes save time.
fn costs(known: &Known<'_>, tasks: &[Task], making: Duration) -> Costs {
    let whole = tasks.iter().map(|task| known.cost(&task.plan.whole));
    let once_more = tasks.iter().map(|task| known.usual_cost(&task.plan.whole));
    Costs {
        alone: whole.sum(),
        once_more: once_more.sum(),
        making,
    }
}

/// How the tests do in one lane without a mutant, while others may run them too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beside {
    Passes,
    Fails,
    /// Nobody knows, for this reason.
    Unknown(&'static str),
}

/// Why the tests that decide about mutants cannot run in all lanes at the same time, `None` when
/// they can. Those that use the same port or the same file outside of the project cannot, and
/// would kill mutants. After this each session has also compiled what it needs.
async fn side_by_side(
    work: &Work<'_>,
    lanes: &mut [Lane<'_>],
    tasks: &[Task],
) -> Result<Option<&'static str>, Failure> {
    let ids: HashSet<_> = tasks.iter().flat_map(|task| &task.plan.whole).collect();
    let tests = work.first().tests.iter().map(|test| &test.id);
    let tests: Vec<_> = tests.filter(|id| ids.contains(id)).cloned().collect();
    let place = if work.first().global_setup {
        Where::New
    } else {
        Where::Open
    };
    let job = off(work, &tests, place);
    let passes = async |lane: &mut Lane<'_>| match lane.run(job).await {
        Ok(Ran {
            stopped_by: Some(signal),
            ..
        }) => Ok(Beside::Unknown(stopped_beside(signal))),
        Ok(ran) if Checked::of(&ran.end, ran.took).clean => Ok(Beside::Passes),
        Ok(_) => Ok(Beside::Fails),
        Err(Halt::Failed(failure)) => Err(failure),
        Err(Halt::Deadline) => Ok(Beside::Unknown(NO_TIME_BESIDE)),
        Err(Halt::Memory) => Ok(Beside::Unknown(NO_MEMORY_BESIDE)),
    };
    let all = lanes
        .iter_mut()
        .map(|lane| Box::pin(passes(lane)))
        .collect();
    let all = try_join_all(all).await?;
    if let Some(known) = why_not(&all, None) {
        return Ok(known);
    }
    close_all(&mut lanes[1..]).await;
    let alone = passes(&mut lanes[0]).await?;
    Ok(why_not(&all, Some(alone)).unwrap_or(Some(TESTS_CLASH)))
}

/// What `side_by_side` says, and `None` when that depends on how the tests do `alone`.
fn why_not(all: &[Beside], alone: Option<Beside>) -> Option<Option<&'static str>> {
    if all.iter().all(|one| *one == Beside::Passes) {
        return Some(None);
    }
    let unknown = all.iter().find_map(|one| match one {
        Beside::Unknown(why) => Some(*why),
        _ => None,
    });
    if unknown.is_some() {
        return Some(unknown);
    }
    match alone? {
        // When they do not pass on their own either, it is not because they clash.
        Beside::Fails if !all.contains(&Beside::Passes) => Some(None),
        Beside::Unknown(why) => Some(Some(why)),
        _ => Some(Some(TESTS_CLASH)),
    }
}

/// A run of these tests without a mutant.
fn off<'a>(work: &Work<'_>, tests: &'a [TestId], place: Where) -> Job<'a> {
    Job {
        mutant: None,
        tests,
        limit: limit(work.first_took()),
        place,
        from_start: false,
        more: place == Where::New,
        reruns_left: None,
    }
}

/// The state of testing the mutants, for all lanes.
struct Round<'a, P> {
    work: &'a Work<'a>,
    known: Known<'a>,
    tally: &'a Mutex<Tally<P>>,
    /// How each selection does without a mutant.
    checks: Mutex<HashMap<Selection, Arc<OnceCell<Checked>>>>,
    /// How many mutants each test file has noticed.
    kills: Mutex<BTreeMap<(String, PathBuf), usize>>,
    /// As `checks`, for runs with nothing beside them.
    alone: Mutex<HashMap<Selection, Checked>>,
    disturbed: Mutex<Disturbed>,
    /// The time that is kept free to test alone what was noticed beside others.
    kept_free: Mutex<Duration>,
}

/// A mutant that was noticed while other lanes were busy, with what did so.
struct Caught {
    task: Task,
    by: By,
    tests: Selection,
    took: Duration,
}

/// What came of the mutants of one lane.
#[derive(Default)]
struct Found {
    /// The mutants that each selection has killed.
    killed: BTreeMap<Selection, Vec<Task>>,
    caught: Vec<Caught>,
    /// Those with which a test failed, while other lanes were busy, that said nothing about them.
    failed: Vec<(Task, String)>,
    /// Those that are tested again when all others are done.
    again: Vec<Task>,
}

/// What came of a mutant.
enum Tested {
    Outcome(Outcome),
    Killed {
        by: By,
        tests: Selection,
        /// How long the run was in which that happened, with the start of its session.
        took: Duration,
    },
    /// What else ran, or the session, can be the reason of what happened. It is tested again
    /// when nothing else runs. With what failed, if that is known.
    Unsure(Option<String>),
}

fn not_measured(reason: &'static str) -> Tested {
    Tested::Outcome(Outcome::NotMeasured { reason })
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    /// Tests all mutants, in all lanes. False when there was no time for the last check. Now and
    /// then all lanes wait, and what was noticed beside others is tested alone.
    async fn test_all(&self, lanes: &mut [Lane<'a>], tasks: Vec<Task>) -> Result<bool, Failure> {
        let mut left = VecDeque::from(tasks);
        let mut all = Found::default();
        let mut count = lanes.len();
        let mut parts = Parts::new(count);
        while !left.is_empty() {
            let size = parts.next(count, left.len());
            let queue = Mutex::new(left.drain(..size).collect::<VecDeque<_>>());
            let testing = lanes[..count].iter_mut();
            let testing = testing.map(|lane| Box::pin(self.test_some(lane, &queue, count)));
            for found in try_join_all(testing.collect()).await? {
                for (tests, tasks) in found.killed {
                    all.killed.entry(tests).or_default().extend(tasks);
                }
                all.caught.extend(found.caught);
                all.failed.extend(found.failed);
                all.again.extend(found.again);
            }
            all.caught.sort_by_key(|caught| caught.task.id);
            while !all.caught.is_empty() {
                let caught = all.caught.remove(0);
                self.keep_free(all.caught.iter().map(|caught| caught.took).sum());
                self.test_caught(&mut lanes[0], caught, &mut all.killed)
                    .await?;
            }
            all.failed.sort_by_key(|(task, _)| task.id);
            for (task, name) in all.failed.drain(..) {
                self.test_failed(&mut lanes[0], &task, name).await?;
            }
            if count > 1 && self.disturbed.lock().unwrap().is_too_much() {
                self.go_on_alone(!left.is_empty());
                close_all(&mut lanes[1..]).await;
                count = 1;
            }
        }
        close_all(&mut lanes[1..]).await;
        let lane = &mut lanes[0];
        let (checked, doubted) = self.check_again(lane, all.killed).await?;
        let mut again = all.again;
        again.extend(doubted);
        again.sort_by_key(|task| task.id);
        for task in again {
            let outcome = self.outcome_alone(lane, &task).await?;
            self.set(task.id, outcome);
        }
        Ok(checked)
    }

    /// From now on one lane does the rest, if there is more to do.
    fn go_on_alone(&self, has_more: bool) {
        self.disturbed.lock().unwrap().one_worker_after = has_more;
        // What failed beside others is no longer looked at again alone.
        let is_sure = |checked: &Checked| checked.clean && !checked.only_untouched;
        let mut checks = self.checks.lock().unwrap();
        checks.retain(|_, cell| cell.get().is_some_and(is_sure));
    }

    fn keep_free(&self, time: Duration) {
        *self.kept_free.lock().unwrap() = time;
        self.work.bounds.keep_free(time);
    }

    /// Tests mutants from the queue in one of `count` lanes, until it is empty.
    async fn test_some(
        &self,
        lane: &mut Lane<'a>,
        queue: &Mutex<VecDeque<Task>>,
        count: usize,
    ) -> Result<Found, Failure> {
        let mut found = Found::default();
        loop {
            // Every time there were too many for the memory one worker less goes on.
            let number = lane.number();
            if number > 0 && number + self.work.bounds.watch.too_many() >= count {
                lane.close().await;
                return Ok(found);
            }
            let (task, more) = {
                let mut queue = queue.lock().unwrap();
                let task = queue.pop_front();
                let more = queue.front().is_some_and(|next| !next.plan.from_start);
                (task, more)
            };
            let Some(task) = task else {
                return Ok(found);
            };
            lane.others_ran = false;
            match self.test(lane, &task, more, count > 1).await {
                Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
                // With one lane it is only the next session that starts beside it.
                Ok(Tested::Killed { by, tests, took }) if count > 1 && lane.others_ran => {
                    let kept_free = *self.kept_free.lock().unwrap();
                    self.keep_free(kept_free + took);
                    found.caught.push(Caught {
                        task,
                        by,
                        tests,
                        took,
                    });
                }
                Ok(Tested::Killed { by, tests, .. }) => {
                    self.set(task.id, killed(&by));
                    found.killed.entry(tests).or_default().push(task);
                }
                Ok(Tested::Unsure(Some(name))) if count > 1 && lane.others_ran => {
                    found.failed.push((task, name));
                }
                Ok(Tested::Unsure(_)) | Err(Halt::Memory) => found.again.push(task),
                Err(Halt::Deadline) => self.not_run(task.id, reason::TIME_UP),
                Err(Halt::Failed(failure)) => return Err(failure),
            }
        }
    }

    fn set(&self, id: u32, outcome: Outcome) {
        self.tally.lock().unwrap().set(id, outcome);
    }

    fn not_run(&self, id: u32, reason: &'static str) {
        self.set(id, Outcome::NotRun { reason });
    }

    /// Where the jobs of this mutant run. What a global setup has made stays as long as its
    /// session, so one mutant could leave something there for the next.
    fn place(&self, plan: &Plan) -> Where {
        if self.known.first.global_setup || plan.from_start {
            Where::New
        } else {
            Where::Open
        }
    }

    /// Tests a mutant in one lane. `is_one_of_more` is set when others are busy too.
    async fn test(
        &self,
        lane: &mut Lane<'a>,
        task: &Task,
        more: bool,
        is_one_of_more: bool,
    ) -> Result<Tested, Halt> {
        let place = self.place(&task.plan);
        let selections = {
            let kills = self.kills.lock().unwrap();
            self.known
                .selections(&task.plan, &kills, place == Where::New)
        };
        let mut last = not_measured(reason::NO_RESULT);
        let mut failed = None;
        for tests in selections {
            let cost = self.known.cost(&tests);
            let mut checked = None;
            // Others run without a mutant only once they have noticed something.
            if self.known.is_quick(&tests) || self.was_checked(&tests) {
                let now = self.checked(lane, &tests, place).await?;
                if now.stopped_by.is_some() {
                    return Ok(Tested::Unsure(None));
                }
                checked = Some(now);
            }
            let mut job = Job {
                mutant: Some(task.id),
                tests: &tests,
                limit: checked.as_ref().map_or(limit(cost), Checked::limit),
                place,
                from_start: task.plan.from_start,
                more,
                reruns_left: Some(&task.reruns_left),
            };
            if checked
                .as_ref()
                .is_some_and(|checked| checked.only_untouched)
            {
                job.place = Where::Untouched;
            }
            let began = Instant::now();
            let mut ran = lane.run(job).await?;
            let took = began.elapsed();
            if matches!(ran.end, JobEnd::Failed { .. }) && job.place == Where::Open {
                // The session can be broken in a way that another one is not.
                job.place = Where::New;
                job.limit += self.work.first_took();
                ran = lane.run(job).await?;
            }
            if ran.stopped_by.is_some() {
                // It gets one more chance when nothing else runs.
                return Ok(Tested::Unsure(None));
            }
            if matches!(Said::of(&ran.end), Said::Noticed(_)) {
                let now = match checked {
                    Some(checked) => checked,
                    None => self.checked(lane, &tests, place).await?,
                };
                let is_dirty = now.only_untouched && job.place != Where::Untouched;
                let is_short =
                    matches!(ran.end, JobEnd::TimedOut { .. }) && now.limit() > job.limit;
                if is_dirty || is_short {
                    // What failed can be the work of an earlier mutant, or these take longer
                    // than it seemed.
                    job.limit = now.limit();
                    if is_dirty {
                        job.place = Where::Untouched;
                    }
                    ran = lane.run(job).await?;
                }
                if now.stopped_by.is_some() || ran.stopped_by.is_some() {
                    return Ok(Tested::Unsure(None));
                }
                checked = Some(now);
            }
            let checked = checked.unwrap_or_default();
            last = match Said::of(&ran.end) {
                Said::Survived(tests_run) => {
                    return Ok(Tested::Outcome(Outcome::Survived { tests_run }));
                }
                Said::Passed { reached: true } => continue,
                Said::Passed { reached: false } => not_measured(reason::NOT_REACHED_AGAIN),
                Said::OtherCause => {
                    failed = what_failed(&ran.end);
                    not_measured(reason::OTHER_CAUSE)
                }
                Said::Nothing => Tested::Unsure(None),
                // The run without the mutant can have failed because of another lane.
                Said::Noticed(by) if !checked.confirms(&by) => match is_one_of_more {
                    true => Tested::Unsure(Some(by.name())),
                    false => not_measured(reason::NOT_CONFIRMED),
                },
                Said::Noticed(by) if self.can_be_load(&by, &ran.end) => Tested::Unsure(None),
                Said::Noticed(by) => {
                    self.count_kill(&by);
                    return Ok(Tested::Killed { by, tests, took });
                }
            };
        }
        Ok(match last {
            // Their session can be the reason. A new one tells.
            Tested::Outcome(Outcome::NotMeasured { reason })
                if reason == reason::OTHER_CAUSE || reason == reason::NOT_REACHED_AGAIN =>
            {
                Tested::Unsure(failed)
            }
            last => last,
        })
    }

    fn count_kill(&self, by: &By) {
        if let By::Test { id, .. } = by {
            let mut kills = self.kills.lock().unwrap();
            *(kills
                .entry((id.project.clone(), id.file.clone()))
                .or_default()) += 1;
        }
    }

    fn can_be_load(&self, by: &By, end: &JobEnd) -> bool {
        match (by, end) {
            (
                By::Test {
                    id,
                    timed_out: Some(after),
                },
                JobEnd::Done(result),
            ) => can_be_load(*after, self.known.millis(id), result.starved),
            _ => false,
        }
    }

    fn was_checked(&self, tests: &Selection) -> bool {
        let checks = self.checks.lock().unwrap();
        checks.get(tests).is_some_and(|cell| cell.initialized())
    }

    /// How these tests do without a mutant, which runs once for all lanes. When something
    /// fails, it counts only when it does so in a new session too.
    async fn checked(
        &self,
        lane: &mut Lane<'a>,
        tests: &Selection,
        place: Where,
    ) -> Result<Checked, Halt> {
        let cell = {
            let mut checks = self.checks.lock().unwrap();
            Arc::clone(checks.entry(Arc::clone(tests)).or_default())
        };
        // One that was stopped from outside says nothing about the next mutant, so it is an
        // error here, and those are not kept.
        let keep = |checked: Checked| match checked.stopped_by {
            Some(_) => Err(Ok(checked)),
            None => Ok(checked),
        };
        let check = async || {
            let checked = self.run_off(lane, tests, place).await.map_err(Err)?;
            if checked.clean || checked.stopped_by.is_some() {
                return keep(checked);
            }
            let checked = self.run_off(lane, tests, Where::Untouched).await;
            let mut checked = checked.map_err(Err)?;
            checked.only_untouched = true;
            keep(checked)
        };
        cell.get_or_try_init(check)
            .await
            .cloned()
            .or_else(|not_kept| not_kept)
    }

    async fn run_off(
        &self,
        lane: &mut Lane<'a>,
        tests: &Selection,
        place: Where,
    ) -> Result<Checked, Halt> {
        let ran = lane.run(off(self.work, tests, place)).await?;
        let mut checked = Checked::of(&ran.end, ran.took);
        checked.stopped_by = ran.stopped_by;
        Ok(checked)
    }

    /// Runs the tests that have killed mutants in this lane once more without one, all at
    /// once, and each selection by itself when that does not pass. Gives the mutants of those
    /// that fail now, and false when there was no time.
    async fn check_again(
        &self,
        lane: &mut Lane<'a>,
        killed: BTreeMap<Selection, Vec<Task>>,
    ) -> Result<(bool, Vec<Task>), Failure> {
        let place = if self.known.first.global_setup {
            Where::New
        } else {
            Where::Open
        };
        let ids: HashSet<_> = killed.keys().flat_map(|tests| tests.iter()).collect();
        let union = self.known.first.tests.iter().map(|test| &test.id);
        let union: Selection = Arc::new(union.filter(|id| ids.contains(id)).cloned().collect());
        let mut doubted = Vec::new();
        if union.is_empty() {
            return Ok((true, doubted));
        }
        let in_time = |passes: Result<Checked, Halt>| match passes {
            Ok(checked) => Ok(Some(checked.clean)),
            Err(Halt::Memory) => Ok(Some(false)),
            Err(Halt::Deadline) => Ok(None),
            Err(Halt::Failed(failure)) => Err(failure),
        };
        match in_time(self.run_off(lane, &union, place).await)? {
            Some(true) => return Ok((true, doubted)),
            None => return Ok((false, doubted)),
            Some(false) => {}
        }
        for (tests, tasks) in killed {
            let alone = self.alone.lock().unwrap().get(&tests).map(|c| c.clean);
            let was_clean = alone.or_else(|| {
                let checks = self.checks.lock().unwrap();
                checks.get(&tests)?.get().map(|checked| checked.clean)
            });
            if was_clean != Some(true) {
                // It had a failing test all along, which the kills took into account.
                continue;
            }
            match in_time(self.run_off(lane, &tests, place).await)? {
                Some(true) => {}
                None => return Ok((false, doubted)),
                Some(false) => doubted.extend(tasks),
            }
        }
        Ok((true, doubted))
    }
}

fn killed(by: &By) -> Outcome {
    match by {
        By::Hang => Outcome::TimedOut,
        by => Outcome::Killed { test: by.name() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_worker_has_the_reason_that_is_true() {
        use Beside::{Fails, Passes, Unknown};
        let said = |all: &[Beside], alone| why_not(all, alone);
        assert_eq!(said(&[Passes, Passes], None), Some(None));
        assert_eq!(said(&[Passes, Fails], None), None, "that depends");
        assert_eq!(
            said(&[Passes, Fails], Some(Passes)),
            Some(Some(TESTS_CLASH))
        );
        assert_eq!(said(&[Passes, Fails], Some(Fails)), Some(Some(TESTS_CLASH)));
        assert_eq!(said(&[Fails, Fails], Some(Passes)), Some(Some(TESTS_CLASH)));
        // They fail anyway, so more workers do no harm.
        assert_eq!(said(&[Fails, Fails], Some(Fails)), Some(None));
        let stopped = stopped_beside(Signal::Number(libc::SIGKILL));
        for why in [NO_MEMORY_BESIDE, NO_TIME_BESIDE, stopped] {
            assert_eq!(said(&[Fails, Unknown(why)], None), Some(Some(why)));
            assert_eq!(said(&[Fails, Passes], Some(Unknown(why))), Some(Some(why)));
        }
    }

    #[test]
    fn a_hang_is_no_kill() {
        assert_eq!(killed(&By::Hang), Outcome::TimedOut);
        let test = "the process of the tests ended".to_string();
        assert_eq!(killed(&By::Ended), Outcome::Killed { test });
    }
}
