//! Tests the mutants of a TypeScript file, in sessions that keep vitest loaded.
//!
//! - A run without a mutant tells which tests reach which mutant.
//! - Before tests decide about mutants together, they run once without one. That gives their
//!   time, and a test that fails there too never kills. When something does fail, that run is
//!   done again in a new session.
//! - Each mutant runs first what is likely to notice it soon, and then all that can. It has
//!   survived only when all of that has passed and has reached it.
//! - At the end the tests that killed run once more without a mutant. What went wrong since is
//!   the work of something outside of the project, and those mutants are tested again.

mod first_run;
mod lane;
mod plan;

use crate::config::Settings;
use crate::limits::{Machine, worker_count};
use crate::mutant::{Mutant, Outcome};
use crate::project::Project;
use crate::sandbox::Sandbox;
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::together::{TESTS_CLASH, copies, fitting_copies, join_all, try_join_all};
use crate::schedule::{Failure, Progress, Results, Tally, reason};
use crate::typescript::instrument::Instrumented;
use crate::typescript::runner::Runner;
use crate::typescript::session::{FirstRun, JobEnd, Plan, State, TestId};
use first_run::{Seen, first_runs};
use lane::{Job, Lane, Where};
use plan::{By, Checked, Known, Said, Selection, can_be_load, limit};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

/// What a lane needs, about, until that is measured: Node with vitest, and the process of a test
/// file.
const USUAL_MEMORY: u64 = 500 * 1024 * 1024;
/// From how many mutants on another lane saves more than it takes to start it.
const PER_LANE: usize = 8;
/// A selection that takes no longer runs without a mutant before it decides about one, which
/// tells how long it takes. For others that is only done once they have noticed something.
const QUICK: Duration = Duration::from_millis(1500);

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
    seen: OnceLock<Seen>,
}

impl Work<'_> {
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
    let before = notes.len();
    let results = test_source(ctx, stop.clone(), &progress, notes).await;
    if !matches!(results, Err(Failure::BrokenBySwitches { .. }))
        || !ctx.instrumented.is_type_checked()
    {
        return results;
    }
    // Tests or a setup can build the project with a compiler that checks types. Its lines move
    // when that is turned off, so this is only done when it has to be.
    let unchecked = Context {
        instrumented: &ctx.instrumented.unchecked(),
        ..*ctx
    };
    let mut other = notes[..before].to_vec();
    let again = test_source(&unchecked, stop, &progress, &mut other).await;
    if matches!(again, Err(Failure::BrokenBySwitches { .. })) {
        return results;
    }
    *notes = other;
    again
}

async fn test_source(
    ctx: &Context<'_>,
    stop: CancellationToken,
    progress: impl Fn(Progress),
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    // In this order, because what is made last is dropped first.
    let work = Work {
        ctx,
        bounds: Bounds::new(ctx.deadline, ctx.machine, stop),
        seen: OnceLock::new(),
    };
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
    for left_out in &ctx.instrumented.left_out {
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
    more_lanes(work, lanes, switched.len(), more).await?;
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
            tasks.push(Task { id, plan });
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
    fewer_lanes(work, lanes, &before, tasks.len()).await;
    if lanes.len() > 1 && !side_by_side(work, lanes, &tasks).await? {
        close_all(&mut lanes[1..]).await;
        lanes.truncate(1);
        one_worker_reason = Some(TESTS_CLASH);
    }
    let workers = lanes.len();
    let round = Round {
        work,
        known,
        tally,
        checks: Mutex::default(),
        kills: Mutex::default(),
    };
    // Those with a session of their own come last, because each closes the one that is open.
    let (own, shared): (Vec<Task>, Vec<Task>) =
        (tasks.into_iter()).partition(|t| t.plan.from_start);
    let checked = round
        .test_all(lanes, shared.into_iter().chain(own).collect())
        .await?;
    let usable = seen.first.tests.iter().filter(|t| t.state == State::Passed);
    Ok(finish(Results {
        tests_used: usable.count(),
        files_used: seen.first.files.len(),
        unreliable_tests: seen.unreliable.clone(),
        no_test_loads_file: !seen.loaded && !seen.is_incomplete,
        partial: !checked,
        workers,
        one_worker_reason,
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
/// is no error. How much memory they need is only known after the first run.
async fn more_lanes<'a>(
    work: &'a Work<'a>,
    lanes: &mut Vec<Lane<'a>>,
    mutants: usize,
    more: &'a OnceLock<Vec<Sandbox>>,
) -> Result<(), Failure> {
    let (ctx, settings) = (work.ctx, work.ctx.settings);
    let worth = match settings.workers {
        Some(_) => mutants,
        None => 1 + mutants / PER_LANE,
    };
    let count = worker_count(&work.bounds.watch.machine(), USUAL_MEMORY, settings).min(worth);
    if count < 2 {
        return Ok(());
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
    Ok(())
}

/// Leaves as many lanes as there is memory for, now that it is known what each needs.
async fn fewer_lanes(work: &Work<'_>, lanes: &mut Vec<Lane<'_>>, before: &Machine, tasks: usize) {
    // With a global setup the next session starts while the one before it still runs.
    let sessions = if work.first().global_setup { 2 } else { 1 };
    let each = lanes[0].memory() * sessions + work.bounds.watch.peak();
    let count = worker_count(before, each, work.ctx.settings).min(tasks.max(1));
    if count < lanes.len() {
        close_all(&mut lanes[count..]).await;
        lanes.truncate(count);
    }
}

/// Whether the tests that decide about mutants pass when all lanes run them at the same time.
/// Those that use the same port or the same file outside of the project do not, and would kill
/// mutants. After this each session has also compiled what it needs.
async fn side_by_side(
    work: &Work<'_>,
    lanes: &mut [Lane<'_>],
    tasks: &[Task],
) -> Result<bool, Failure> {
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
        Ok(ran) => Ok(Checked::of(&ran.end, ran.took).clean),
        Err(Halt::Failed(failure)) => Err(failure),
        Err(Halt::Deadline | Halt::Memory) => Ok(false),
    };
    let all = lanes
        .iter_mut()
        .map(|lane| Box::pin(passes(lane)))
        .collect();
    let all = try_join_all(all).await?;
    if all.iter().all(|passed| *passed) {
        return Ok(true);
    }
    close_all(&mut lanes[1..]).await;
    // When they do not pass on their own either, it is not because they clash.
    let alone = passes(&mut lanes[0]).await?;
    Ok(!alone && !all.contains(&true))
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
}

/// What came of a mutant.
enum Tested {
    Outcome(Outcome),
    Killed {
        outcome: Outcome,
        tests: Selection,
    },
    /// What else ran, or the session, can be the reason of what happened. It is tested again
    /// when nothing else runs.
    Unsure,
}

fn not_measured(reason: &'static str) -> Tested {
    Tested::Outcome(Outcome::NotMeasured { reason })
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    /// Tests all mutants, in all lanes. False when there was no time for the last check.
    async fn test_all(&self, lanes: &mut [Lane<'a>], tasks: Vec<Task>) -> Result<bool, Failure> {
        let queue = Mutex::new(VecDeque::from(tasks));
        let again = Mutex::new(Vec::new());
        let count = lanes.len();
        let test = async |lane: &mut Lane<'a>| -> Result<bool, Failure> {
            // The mutants that each selection has killed in this lane.
            let mut killed: BTreeMap<Selection, Vec<Task>> = BTreeMap::new();
            loop {
                // Every time there were too many for the memory one worker less goes on.
                let number = lane.number();
                if number > 0 && number + self.work.bounds.watch.too_many() >= count {
                    break;
                }
                let (task, more) = {
                    let mut queue = queue.lock().unwrap();
                    let task = queue.pop_front();
                    let more = queue.front().is_some_and(|next| !next.plan.from_start);
                    (task, more)
                };
                let Some(task) = task else { break };
                lane.others_ran = false;
                match self.test(lane, &task, more).await {
                    Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
                    Ok(Tested::Killed { outcome, tests }) => {
                        self.set(task.id, outcome);
                        killed.entry(tests).or_default().push(task);
                    }
                    Ok(Tested::Unsure) | Err(Halt::Memory) => again.lock().unwrap().push(task),
                    Err(Halt::Deadline) => self.not_run(task.id, reason::TIME_UP),
                    Err(Halt::Failed(failure)) => return Err(failure),
                }
            }
            let (checked, doubted) = self.check_again(lane, killed).await?;
            again.lock().unwrap().extend(doubted);
            lane.close().await;
            Ok(checked)
        };
        let all = lanes.iter_mut().map(|lane| Box::pin(test(lane))).collect();
        let checked = try_join_all(all).await?.into_iter().all(|checked| checked);
        let mut again = again.into_inner().unwrap();
        again.sort_by_key(|task| task.id);
        for task in again {
            match self.test_alone(&mut lanes[0], &task).await {
                Ok(outcome) => self.set(task.id, outcome),
                Err(Halt::Memory) => self.not_run(task.id, reason::NO_MEMORY),
                Err(Halt::Deadline) => self.not_run(task.id, reason::TIME_UP),
                Err(Halt::Failed(failure)) => return Err(failure),
            }
        }
        Ok(checked)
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

    async fn test(&self, lane: &mut Lane<'a>, task: &Task, more: bool) -> Result<Tested, Halt> {
        let place = self.place(&task.plan);
        let selections = {
            let kills = self.kills.lock().unwrap();
            self.known
                .selections(&task.plan, &kills, place == Where::New)
        };
        let mut last = not_measured(reason::NO_RESULT);
        for tests in selections {
            let cost = self.known.cost(&tests);
            let mut checked = None;
            if cost <= QUICK {
                checked = Some(self.checked(lane, &tests, place).await?);
            }
            let mut job = Job {
                mutant: Some(task.id),
                tests: &tests,
                limit: checked.as_ref().map_or(limit(cost), Checked::limit),
                place,
                from_start: task.plan.from_start,
                more,
            };
            if checked
                .as_ref()
                .is_some_and(|checked| checked.only_untouched)
            {
                job.place = Where::Untouched;
            }
            let mut ran = lane.run(job).await?;
            if matches!(ran.end, JobEnd::Failed { .. }) && job.place == Where::Open {
                // The session can be broken in a way that another one is not.
                job.place = Where::New;
                job.limit += self.work.first_took();
                ran = lane.run(job).await?;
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
                checked = Some(now);
            }
            let checked = checked.unwrap_or_default();
            last = match Said::of(&ran.end) {
                Said::Survived(tests_run) => {
                    return Ok(Tested::Outcome(Outcome::Survived { tests_run }));
                }
                Said::Passed { reached: true } => continue,
                Said::Passed { reached: false } => not_measured(reason::NOT_REACHED_AGAIN),
                Said::OtherCause => not_measured(reason::OTHER_CAUSE),
                Said::Nothing => Tested::Unsure,
                Said::Noticed(by) if !checked.confirms(&by) => not_measured(reason::NOT_CONFIRMED),
                Said::Noticed(by) if self.can_be_load(&by, &ran.end) => Tested::Unsure,
                Said::Noticed(by) => {
                    self.count_kill(&by);
                    let outcome = killed(&by);
                    return Ok(Tested::Killed { outcome, tests });
                }
            };
        }
        Ok(match last {
            // Their session can be the reason. A new one tells.
            Tested::Outcome(Outcome::NotMeasured { reason })
                if reason == reason::OTHER_CAUSE || reason == reason::NOT_REACHED_AGAIN =>
            {
                Tested::Unsure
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
        let check = async || {
            let checked = self.run_off(lane, tests, place).await?;
            if checked.clean {
                return Ok(checked);
            }
            let mut checked = self.run_off(lane, tests, Where::Untouched).await?;
            checked.only_untouched = true;
            Ok(checked)
        };
        cell.get_or_try_init(check).await.cloned()
    }

    async fn run_off(
        &self,
        lane: &mut Lane<'a>,
        tests: &Selection,
        place: Where,
    ) -> Result<Checked, Halt> {
        let ran = lane.run(off(self.work, tests, place)).await?;
        Ok(Checked::of(&ran.end, ran.took))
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
            let was_clean = (self.checks.lock().unwrap().get(&tests))
                .and_then(|cell| cell.get().map(|checked| checked.clean));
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

    /// The last try, while nothing else runs: all tests that can notice the mutant, in a new
    /// session, and the same without it when they do.
    async fn test_alone(&self, lane: &mut Lane<'a>, task: &Task) -> Result<Outcome, Halt> {
        let tests: Selection = Arc::new(task.plan.whole.clone());
        let checked = self.run_off(lane, &tests, Where::Untouched).await?;
        let job = Job {
            mutant: Some(task.id),
            tests: &tests,
            limit: checked.limit(),
            place: Where::Untouched,
            from_start: task.plan.from_start,
            more: false,
        };
        let ran = lane.run(job).await?;
        let not_measured = |reason| Outcome::NotMeasured { reason };
        Ok(match Said::of(&ran.end) {
            Said::Survived(tests_run) => Outcome::Survived { tests_run },
            Said::Passed { .. } => not_measured(reason::NOT_REACHED_AGAIN),
            Said::OtherCause => not_measured(reason::OTHER_CAUSE),
            Said::Nothing => not_measured(reason::NO_JOB),
            Said::Noticed(by) => {
                let starved = match (&by, &ran.end) {
                    (
                        By::Test {
                            timed_out: Some(after),
                            ..
                        },
                        JobEnd::Done(result),
                    ) => can_be_load(*after, 0, result.starved),
                    _ => false,
                };
                if starved {
                    not_measured(reason::BUSY)
                } else if !checked.confirms(&by) {
                    not_measured(reason::NOT_CONFIRMED)
                } else {
                    killed(&by)
                }
            }
        })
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
    fn a_hang_is_no_kill() {
        assert_eq!(killed(&By::Hang), Outcome::TimedOut);
        let test = "the process of the tests ended".to_string();
        assert_eq!(killed(&By::Ended), Outcome::Killed { test });
    }
}
