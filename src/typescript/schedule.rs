//! Tests the mutants of a TypeScript file, in sessions that keep vitest loaded.
//!
//! - A run without a mutant tells which tests reach which mutant.
//! - Before tests decide about mutants together, they run once without one. That gives their
//!   time, and a test that fails there too never kills. When something does fail, that run is
//!   done again in a new session.
//! - Each mutant runs first what is likely to notice it soon, and then all that can. It has
//!   survived only when all of that has passed and has reached it.
//! - Each test that killed has to do so again with one or more of its mutants, see `repeat`.
//! - At the end the tests that killed run once more without a mutant. What went wrong since is
//!   the work of something outside of the project, and those mutants are tested again.

mod above;
mod alone;
mod first_run;
mod flaky;
mod lane;
mod plan;
mod repeat;

use crate::config::Settings;
use crate::limits::Machine;
use crate::listen::{Lent, Listen};
use crate::mutant::{Mutant, Outcome};
use crate::process::Signal;
use crate::project::Project;
use crate::sandbox::Sandbox;
use crate::schedule::bounds::{Bounds, Halt};
use crate::schedule::repeats::Repeats;
use crate::schedule::signals::MOST_RERUNS;
use crate::schedule::{Failure, Results, Tally, reason, stopped_later_note, why_one_worker};
use crate::skips::Skips;
use crate::typescript::instrument::Instrumented;
use crate::typescript::runner::Runner;
use crate::typescript::session::{FirstRun, JobEnd, Plan, State, TestId};
use first_run::{Seen, first_run};
use flaky::Odd;
use lane::{Job, Lane, Where};
use plan::{By, Checked, Known, Said, Selection, can_be_load, limit};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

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

/// What every part of the schedule needs.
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
    listen: impl Listen,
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
    let results = test_source(ctx, stop.clone(), Lent(&listen), notes).await;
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
    let again = test_source(&unchecked, stop, Lent(&listen), &mut other).await;
    *notes = other;
    marked(again)
}

async fn test_source(
    ctx: &Context<'_>,
    stop: CancellationToken,
    listen: impl Listen,
    notes: &mut Vec<String>,
) -> Result<Results, Failure> {
    // In this order, because what is made last is dropped first.
    let work = Work::new(ctx, stop);
    let tally = Mutex::new(Tally::new(ctx.mutants.len(), listen));
    let results = {
        let mut lane = Lane::new(&work, ctx.sandbox);
        let testing = async {
            let results = audit(&work, &mut lane, &tally, notes).await;
            lane.close().await;
            results
        };
        tokio::select! {
            biased;
            results = testing => results,
            () = work.bounds.watch.run() => unreachable!("it watches until it is dropped"),
        }
    };
    work.bounds.check_left()?;
    if work.bounds.stop.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    results
}

/// A mutant that has to be tested.
struct Task {
    id: u32,
    plan: Plan,
    /// How often its jobs can still run again after a signal.
    reruns_left: AtomicUsize,
}

async fn audit<'a, P: Listen>(
    work: &'a Work<'a>,
    lane: &mut Lane<'a>,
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

    let seen = first_run(work, lane, notes).await?;
    let seen = work.seen.get_or_init(|| seen);
    lane.know_first();
    let known = Known::new(&seen.first, seen.took);
    let reached = reached(&seen.first);
    tally.lock().unwrap().leave_out(&seen.left_out);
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
    let round = Round {
        work,
        known,
        tally,
        checks: Mutex::default(),
        kills: Mutex::default(),
        odd: Mutex::default(),
    };
    let mut repeats = Repeats::default();
    // Those with a session of their own come last, because each closes the one that is open.
    tasks.sort_by_key(|task| task.plan.from_start);
    let tested: BTreeSet<u32> = tasks.iter().map(|task| task.id).collect();
    let mut checked = round.test_all(lane, tasks).await?;
    let (settled, odd) = round.settle_odd(lane, &tested, &mut repeats).await?;
    checked &= settled;
    let mut unreliable = seen.unreliable.clone();
    unreliable.extend(odd);
    let usable = seen.first.tests.iter().filter(|t| t.state == State::Passed);
    Ok(finish(Results {
        tests_used: usable.count(),
        files_used: seen.first.files.len(),
        unreliable_tests: unreliable,
        failing_tests: seen.failing.clone(),
        skips: skips(&seen.first),
        no_test_loads_file: !seen.loaded && !seen.is_incomplete,
        partial: !checked,
        workers: 1,
        fewer_workers_reason: why_one_worker(ctx.settings),
        notes_of_file: Vec::from_iter(stopped_later_note(&work.stops.lock().unwrap())),
        ..Results::default()
    }))
}

/// The tests of the files that use the audited file.
fn skips(first: &FirstRun) -> Skips {
    let mut skips = Skips::default();
    for test in &first.tests {
        if test.state != State::Skipped || test.skip.is_some() {
            skips.add(test.id.to_string(), test.skip.clone());
        }
    }
    skips
}

/// Everything that came by, also in tests that cannot be used.
fn reached(first: &FirstRun) -> HashSet<u32> {
    let by_tests = first.tests.iter().flat_map(|test| &test.reached);
    let by_files = first.files.iter().flat_map(|file| &file.loading);
    (by_tests.chain(by_files).chain(&first.outside.ids))
        .copied()
        .collect()
}

/// A run of these tests without a mutant.
fn off<'a>(work: &Work<'_>, tests: &'a [TestId], place: Where) -> Job<'a> {
    Job {
        mutant: None,
        tests,
        each: &[],
        limit: limit(work.first_took()),
        place,
        from_start: false,
        more: place == Where::New,
        reruns_left: None,
    }
}

/// The state of testing the mutants.
struct Round<'a, P> {
    work: &'a Work<'a>,
    known: Known<'a>,
    tally: &'a Mutex<Tally<P>>,
    /// How each selection does without a mutant.
    checks: Mutex<HashMap<Selection, Checked>>,
    /// How many mutants each test file has noticed.
    kills: Mutex<BTreeMap<(String, PathBuf), usize>>,
    odd: Mutex<Odd>,
}

/// What came of a mutant.
enum Tested {
    Outcome(Outcome),
    Killed {
        by: By,
        tests: Selection,
    },
    /// The session, or what else kept the machine busy, can be the reason of what happened. It is
    /// tested again after the others.
    Unsure,
}

fn not_measured(reason: &'static str) -> Tested {
    Tested::Outcome(Outcome::NotMeasured { reason })
}

impl<'a, P: Listen> Round<'a, P> {
    /// Tests all mutants. False when there was no time for the last check.
    async fn test_all(&self, lane: &mut Lane<'a>, tasks: Vec<Task>) -> Result<bool, Failure> {
        let mut left = VecDeque::from(tasks);
        // The mutants that each selection has killed.
        let mut noticed: BTreeMap<Selection, Vec<Task>> = BTreeMap::new();
        let mut again = Vec::new();
        while let Some(task) = left.pop_front() {
            let more = left.front().is_some_and(|next| !next.plan.from_start);
            match self.test(lane, &task, more).await {
                Ok(Tested::Outcome(outcome)) => self.set(task.id, outcome),
                Ok(Tested::Killed { by, tests }) => {
                    self.set(task.id, killed(&by));
                    (self.odd.lock().unwrap()).is_caught(task.id, &tests, &by);
                    noticed.entry(tests).or_default().push(task);
                }
                Ok(Tested::Unsure) | Err(Halt::Memory) => again.push(task),
                Err(Halt::Deadline) => self.not_run(task.id, reason::TIME_UP),
                Err(Halt::Failed(failure)) => return Err(failure),
            }
        }
        let (checked, doubted) = self.check_again(lane, noticed).await?;
        again.extend(doubted);
        again.sort_by_key(|task| task.id);
        for task in again {
            let outcome = self.outcome_alone(lane, &task).await?;
            self.set(task.id, outcome);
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

    /// The same for a run in which no mutant is on from the start.
    fn place_of_all(&self) -> Where {
        self.place(&Plan::default())
    }

    /// Tests a mutant. `more` is set when the next one can use a session that starts meanwhile.
    async fn test(&self, lane: &mut Lane<'a>, task: &Task, more: bool) -> Result<Tested, Halt> {
        self.tally.lock().unwrap().trying(task.id);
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
            // Others run without a mutant only once they have noticed something.
            if self.known.is_quick(&tests) || self.was_checked(&tests) {
                let now = self.checked(lane, &tests, place).await?;
                if now.stopped_by.is_some() {
                    return Ok(Tested::Unsure);
                }
                checked = Some(now);
            }
            let mut job = Job {
                mutant: Some(task.id),
                tests: &tests,
                each: &[],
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
            let mut ran = lane.run(job).await?;
            if matches!(ran.end, JobEnd::Failed { .. }) && job.place == Where::Open {
                // The session can be broken in a way that another one is not.
                job.place = Where::New;
                job.limit += self.work.first_took();
                ran = lane.run(job).await?;
            }
            if ran.stopped_by.is_some() {
                // It gets one more chance after the others.
                return Ok(Tested::Unsure);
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
                    return Ok(Tested::Unsure);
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
                Said::OtherCause(_) => not_measured(reason::OTHER_CAUSE),
                Said::Nothing => Tested::Unsure,
                Said::Noticed(by) if !checked.confirms(&by) => {
                    self.odd.lock().unwrap().is_not_confirmed(task.id, &by);
                    not_measured(reason::NOT_CONFIRMED)
                }
                Said::Noticed(by) if self.can_be_load(&by, &ran.end) => Tested::Unsure,
                Said::Noticed(by) => {
                    self.count_kill(&by);
                    return Ok(Tested::Killed { by, tests });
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
                    ..
                },
                JobEnd::Done(result),
            ) => can_be_load(*after, self.known.millis(id), result.starved),
            _ => false,
        }
    }

    fn was_checked(&self, tests: &Selection) -> bool {
        self.checks.lock().unwrap().contains_key(tests)
    }

    /// How these tests do without a mutant, which runs once. When something
    /// fails, it counts only when it does so in a new session too.
    async fn checked(
        &self,
        lane: &mut Lane<'a>,
        tests: &Selection,
        place: Where,
    ) -> Result<Checked, Halt> {
        let known = self.checks.lock().unwrap().get(tests).cloned();
        if let Some(checked) = known {
            return Ok(checked);
        }
        let mut checked = self.run_off(lane, tests, place).await?;
        if !checked.clean && checked.stopped_by.is_none() {
            checked = self.run_off(lane, tests, Where::Untouched).await?;
            checked.only_untouched = true;
        }
        // One that was stopped from outside says nothing about the next mutant.
        if checked.stopped_by.is_none() {
            let mut checks = self.checks.lock().unwrap();
            checks.insert(Arc::clone(tests), checked.clone());
        }
        Ok(checked)
    }

    async fn run_off(
        &self,
        lane: &mut Lane<'a>,
        tests: &Selection,
        place: Where,
    ) -> Result<Checked, Halt> {
        let ran = lane.run(off(self.work, tests, place)).await?;
        self.odd.lock().unwrap().ran_off(tests, &ran.end);
        let mut checked = Checked::of(&ran.end, ran.took);
        checked.stopped_by = ran.stopped_by;
        Ok(checked)
    }

    /// Runs the tests that have killed mutants once more without one, all at
    /// once, and each selection by itself when that does not pass. Gives the mutants of those
    /// that fail now, and false when there was no time.
    async fn check_again(
        &self,
        lane: &mut Lane<'a>,
        killed: BTreeMap<Selection, Vec<Task>>,
    ) -> Result<(bool, Vec<Task>), Failure> {
        let place = self.place_of_all();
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
            let was_clean = (self.checks.lock().unwrap().get(&tests)).map(|checked| checked.clean);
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
    fn a_hang_is_no_kill() {
        assert_eq!(killed(&By::Hang), Outcome::TimedOut);
        let test = "the process of the tests ended".to_string();
        assert_eq!(killed(&By::Ended), Outcome::Killed { test });
    }
}
