//! Decides which tests run for which mutant, and what the results mean.

mod beside;
pub(crate) mod bounds;
mod confirm;
mod first_run;
mod flaky;
mod lane;
mod mutants;
pub(crate) mod queue;
mod rest;
pub(crate) mod signals;
mod tasks;
pub(crate) mod trial;
mod warm;

use crate::config::Settings;
use crate::left_out::LeftOutTests;
use crate::limits::{Machine, Process};
use crate::listen::Listen;
use crate::mutant::{Mutant, Outcome};
use crate::process::Signal;
use crate::project::Project;
use crate::python::instrument::Instrumented;
use crate::python::session::still_running;
use crate::sandbox::{PutBackError, Sandbox};
use crate::select::Selection;
use crate::skips::Skips;
use crate::switches::LeftOut;
use beside::ask_beside_others;
use confirm::{Noticed, ToConfirm, confirm};
use first_run::first_run;
use flaky::settle_flaky;
use lane::{Env, Lane};
use mutants::Tested;
use rest::try_rest;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tasks::{Task, test_all};
use tokio_util::sync::CancellationToken;
use trial::Trial;

/// Why there is one worker, for when the user allows more. A test can get its answer from what
/// another one has started, such as a server, and with two changes at the same time that hides
/// what the change does.
pub const ONE_AT_A_TIME: &str =
    "changes are tested one at a time, and more workers do not help with that";

/// The reason for the one worker of these settings, `None` when they allow no more.
pub(crate) fn why_one_worker(settings: &Settings) -> Option<&'static str> {
    (settings.workers != Some(1)).then_some(ONE_AT_A_TIME)
}

/// Everything that is known before the first test runs.
pub struct Context<'a> {
    pub project: &'a Project,
    pub sandbox: &'a Sandbox,
    /// The audited file as it is in the project.
    pub source: &'a str,
    pub instrumented: &'a Instrumented,
    /// The token that was given to `instrument`.
    pub token: &'a str,
    /// The mutants to test. `instrumented` can have more, about which nothing is said.
    pub mutants: &'a [Mutant],
    pub selection: &'a Selection,
    pub settings: &'a Settings,
    /// When the whole audit must be over, `settings.time_limit` after its start.
    pub deadline: Instant,
    /// Asked for often. `Machine::now`, except in tests.
    pub machine: &'a (dyn Fn() -> Machine + Sync),
    /// Gets all that was said when a start or a job went wrong by itself. Only for the tests of
    /// Chaos, because it can hold what may not be in a report.
    pub said_when_lost: Option<&'a Mutex<Vec<String>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
    /// from `Selection::rest`.
    pub other_files_not_tried: usize,
    /// Tests that fail alone and pass together with the others, so they depend on those.
    pub unreliable_tests: Vec<String>,
    /// Tests that fail without any change to the code, beside others too.
    pub failing_tests: Vec<String>,
    /// The tests of the run without a change, with those that were skipped in it.
    pub skips: Skips,
    pub no_test_loads_file: bool,
    /// The test that was running when there was no more time for the other test files.
    pub still_running: Option<String>,
    /// The time was up before every mutant was tested.
    pub partial: bool,
    /// It is partial for another reason than the time, which a note tells.
    pub has_other_reason: bool,
    /// How many mutants were tested at once, at the most.
    pub workers: usize,
    /// Why that was only one, when the tests were the reason.
    pub one_worker_reason: Option<&'static str>,
    /// Why there were not more, for when the user allows more.
    pub fewer_workers_reason: Option<&'static str>,
    /// What came by with the changes, and so is about their file. What is about the tests or the
    /// project goes to the `notes` of the audit.
    pub notes_of_file: Vec<String>,
    /// Jobs that the final checks of the killing tests needed.
    pub confirm_jobs: usize,
    /// Sessions for mutants that work while loading that were forked from a process that
    /// had imported the installed modules, and not started anew.
    pub warm_sessions: usize,
    /// Why the audit went on without such a process although it had planned to use one.
    pub warm_off: Option<&'static str>,
    /// Packages that such a process did not import, by name.
    pub warm_left_out: Vec<String>,
    /// A vitest config above the package lists it and was not used, because of the mutants
    /// that were tested. Another choice of mutants can run the tests of its other projects too.
    pub config_above_unused: bool,
    /// What only an audit of a Rust file has.
    pub of_rust: Option<OfRust>,
}

/// What only an audit of a Rust file tells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfRust {
    /// The test programs that were built and run, by the name of their target.
    pub programs: Vec<String>,
    /// The tests of the first run.
    pub tests_run: usize,
    /// The doc tests that were run, for the changes that no other test has noticed.
    pub doc_tests: usize,
    /// Some of them fail without a change too. The next time they can work, and notice something.
    pub do_doc_tests_fail: bool,
    /// The changes that are proven not to compile, so that no test can say anything about them.
    pub left_out: Vec<LeftOut>,
    /// Those that the build did not have in it, for whatever reason. Some are in `left_out` too.
    pub not_compiled: Vec<LeftOut>,
    /// How long each part took.
    pub building: Duration,
    pub first_run: Duration,
    pub changes: Duration,
    /// Why another audit of the same files can build something else, as the end of a sentence.
    pub not_seen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("These tests fail without any change to the code: {}", .names.join(", "))]
    TestsFail {
        names: Vec<String>,
        /// The end of pytest's description of each failure. Not in the message; it is
        /// searched for files the copy left out.
        output: String,
    },
    /// The same for Rust, where the copy can be why.
    #[error("{}", cargo_tests_fail(.names, .output, *.is_in_git))]
    CargoTestsFail {
        names: Vec<String>,
        output: String,
        /// The project has a `.git`, and the copy has none.
        is_in_git: bool,
    },
    #[error(
        "These tests pass on the original file and fail on the copy Chaos has prepared: {}. \
         A possible cause is that they look at the names in the module, because Chaos adds \
         two: `_chaos_sys` and `_chaos_rt`",
        .names.join(", ")
    )]
    BrokenByChaos { names: Vec<String> },
    /// As `BrokenByChaos`, for the switches in a TypeScript file.
    #[error(
        "These pass on the original file and fail on the copy Chaos has prepared: {}. A \
         possible cause is that they look at the text of the file or of its functions, or \
         build the file with a tool that does not take what Chaos has put in",
        .names.join(", ")
    )]
    BrokenBySwitches { names: Vec<String> },
    /// The process of the tests was stopped from outside, and nothing in the tests explains
    /// it: they pass on the original file.
    #[error("{}", stopped(*.signal, .test.as_deref()))]
    Stopped {
        signal: Signal,
        /// What ran then, `None` when the tests were being loaded or it is not known.
        test: Option<String>,
    },
    #[error("The tests load another copy of the file: {}", .path.display())]
    OtherCopyLoaded { path: PathBuf },
    #[error("pytest cannot load the tests:\n{text}")]
    CannotCollect { text: String },
    /// Half of the time limit was not enough to run the closest tests once. `total` is 0
    /// when pytest had not even loaded them.
    #[error("{}", too_slow(.running.as_deref(), *.finished, *.total))]
    TooSlow {
        running: Option<String>,
        finished: usize,
        total: usize,
    },
    /// The same for a runner that does not tell how far it was.
    #[error(
        "The tests take too long for the time limit: after half of it, {runner} was still \
         loading or running them"
    )]
    TooSlowFor { runner: &'static str },
    /// The runner could not load the project or run its tests, as it says itself.
    #[error("{text}")]
    Runner { text: String },
    /// A Rust project does not compile, also without a change. No other file of it can do better.
    #[error("{text}")]
    DoesNotBuild { text: String },
    #[error("{} has changed since the audit started. Start it again", .path.display())]
    ProjectChanged { path: PathBuf },
    /// The next result could be the work of the mutant before it.
    #[error("The copy of the project cannot be used any more: {text}")]
    CannotPutBack { text: String },
    /// Without any mutant.
    #[error("{}", no_memory(.running.as_deref()))]
    NotEnoughMemory { running: Option<String> },
    #[error("{}", still_running(.processes))]
    StillRunning { processes: Vec<Process> },
    #[error("The audit was cancelled")]
    Cancelled,
}

/// How much of the output of failed tests a message shows.
const LAST_LINES: usize = 20;

fn cargo_tests_fail(names: &[String], output: &str, is_in_git: bool) -> String {
    let mut text = format!(
        "These tests fail without any change to the code: {}",
        names.join(", ")
    );
    let lines: Vec<&str> = output.trim().lines().collect();
    let last = &lines[lines.len().saturating_sub(LAST_LINES)..];
    if !last.is_empty() {
        text.push_str(&format!(
            ". The last lines of their output:\n{}",
            last.join("\n")
        ));
    }
    if is_in_git {
        text.push_str(if last.is_empty() { ". " } else { "\n" });
        text.push_str(
            "They ran in a copy of the project that has no `.git`, so a test that needs it fails here",
        );
    }
    text
}

/// How a process ended. Only the two signals that a machine short of memory sends have a name.
fn end_by(signal: Signal) -> String {
    match signal {
        Signal::Number(libc::SIGTERM) => "was stopped by signal 15 (SIGTERM)".to_string(),
        Signal::Number(libc::SIGKILL) => "was stopped by signal 9 (SIGKILL)".to_string(),
        Signal::Number(number) => format!("was stopped by signal {number}"),
        Signal::Unknown => "ended, and it is not known how,".to_string(),
    }
}

fn stopped(signal: Signal, test: Option<&str>) -> String {
    let what = match test {
        Some(test) => format!("ran {test}"),
        None => "loaded or ran the tests".to_string(),
    };
    format!(
        "The test process {} while it {what}. Nothing in the tests \
         explains that, and they pass on the original file. This often means the machine was \
         short of memory. Running the audit again can help",
        end_by(signal)
    )
}

fn too_slow(running: Option<&str>, finished: usize, total: usize) -> String {
    let begin = "The tests take too long for the time limit: after half of it";
    match running {
        Some(test) => format!("{begin}, {finished} of {total} had run and {test} was running"),
        None => format!("{begin}, pytest was still loading them"),
    }
}

fn no_memory(running: Option<&str>) -> String {
    let begin = "There is not enough memory to run the tests";
    match running {
        Some(test) => format!("{begin}: {test} was stopped before the machine ran out"),
        None => begin.to_string(),
    }
}

impl From<PutBackError> for Failure {
    fn from(error: PutBackError) -> Failure {
        match error {
            PutBackError::Changed { path } => Failure::ProjectChanged { path },
            PutBackError::Failed { .. } => Failure::CannotPutBack {
                text: error.to_string(),
            },
        }
    }
}

/// How many of the mutants have an outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

/// Tests every mutant. No process and no copy of the project that it has made is left when
/// this returns, also when its future is dropped. That can then take a moment.
pub async fn test_mutants(
    ctx: &Context<'_>,
    stop: CancellationToken,
    listen: impl Listen,
) -> Result<Results, Failure> {
    let env = Env::new(ctx, stop);
    let board = Board::new(ctx.mutants.len(), listen);
    let results = {
        let mut lane = Lane::new(&env, ctx.sandbox, ctx.instrumented);
        let work = async {
            let results = audit(&env, &mut lane, &board).await;
            lane.close().await;
            results
        };
        tokio::select! {
            biased;
            results = work => results,
            () = env.watch.run() => unreachable!("it watches until it is dropped"),
        }
    };
    env.check_left()?;
    if env.stop.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    results
}

async fn audit<P: Listen>(
    env: &Env<'_>,
    lane: &mut Lane<'_>,
    board: &Board<P>,
) -> Result<Results, Failure> {
    let left_out = env.ctx.instrumented.left_out.iter();
    for left_out in left_out.filter(|l| env.tests(l.id)) {
        let reason = left_out.reason;
        board.set(left_out.id, Outcome::NotMeasured { reason });
    }
    let written: BTreeSet<u32> = env
        .ctx
        .mutants
        .iter()
        .map(|m| m.id)
        .filter(|id| board.outcome(*id).is_none())
        .collect();
    if env.left().is_zero() {
        let reason = reason::TIME_UP;
        for &id in &written {
            board.set(id, Outcome::NotRun { reason });
        }
        return Ok(Results {
            outcomes: board.take_outcomes(),
            tests_used: 0,
            files_used: 0,
            files_left_out: env.ctx.selection.total(),
            other_files_not_tried: env.ctx.selection.rest.len(),
            unreliable_tests: Vec::new(),
            failing_tests: Vec::new(),
            skips: Skips::default(),
            no_test_loads_file: false,
            still_running: None,
            partial: !written.is_empty(),
            has_other_reason: false,
            workers: 1,
            one_worker_reason: None,
            fewer_workers_reason: None,
            notes_of_file: Vec::new(),
            confirm_jobs: 0,
            warm_sessions: 0,
            warm_off: None,
            warm_left_out: Vec::new(),
            config_above_unused: false,
            of_rust: None,
        });
    }
    let mut seen = first_run(env, lane, &written).await?;
    if !seen.loaded
        && let Some(path) = seen.other_copy.take()
    {
        return Err(Failure::OtherCopyLoaded { path });
    }

    if let Some(failure) = seen.failure.take()
        && seen.tests.is_empty()
    {
        return Err(failure);
    }
    board.leave_out(&seen.left_out);

    let reached = seen.reached();
    let not_reached = written.difference(&reached).copied();
    board.unreached(not_reached.filter(|&id| seen.unreached(id) == Outcome::NotReached));
    let tasks: Vec<Task> = written
        .intersection(&reached)
        .map(|&id| Task {
            id,
            while_loading: seen.loading.contains(&id),
            reruns_left: signals::MOST_RERUNS,
        })
        .collect();
    // Those with a session of their own come last, because each closes the shared one.
    let (own, shared): (Vec<Task>, Vec<Task>) =
        tasks.into_iter().partition(|task| task.while_loading);
    // The waiting process starts in the background, so that it has imported by the time the
    // mutants that load come.
    if warm::want(lane, &seen, own.len()) {
        // When the shared session is not open yet, the lane starts it when it opens one.
        lane.spawn_warm();
    }
    test_all(env, lane, &seen, board, shared).await?;
    // While the session for it is still open.
    let shared_confirmed = confirm(env, lane, board).await?;
    if !own.is_empty() {
        warm::check(lane, &seen, own.len()).await?;
        test_all(env, lane, &seen, board, own).await?;
    }
    // The check covered the files of this lane only, not those of `rest`.
    env.warm.turn_off(None);
    lane.close_warm().await;
    let mut all_confirmed = confirm(env, lane, board).await? && shared_confirmed;
    all_confirmed &= settle_flaky(env, lane, board, &seen.used()).await?;

    let mut unreached: BTreeSet<u32> = written.difference(&reached).copied().collect();
    let told = ask_beside_others(env, lane, &mut seen, board, &unreached).await?;
    unreached.retain(|id| !told.contains(id));
    let rest = try_rest(env, lane, &mut seen, board, unreached).await?;
    // A file of the others that ran out of time, or that was stopped, may well reach these:
    // saying that no test does would claim more than was measured.
    for &id in &rest.unreached {
        let outcome = if rest.files_cut_short {
            Outcome::NotMeasured {
                reason: reason::RINGS_LEFT_OUT,
            }
        } else if let Some(reason) = rest.files_stopped {
            Outcome::NotMeasured { reason }
        } else {
            seen.unreached(id)
        };
        board.set(id, outcome);
    }
    board.leave_out(&seen.left_out);
    board.name_silent();
    for test in std::mem::take(&mut board.state.lock().unwrap().all_flaky) {
        if !seen.unreliable.contains(&test) {
            seen.unreliable.push(test);
        }
    }
    let all_tried = !rest.files_cut_short && rest.files_stopped.is_none();
    let no_test_loads_file =
        !seen.loaded && seen.knows_all() && all_tried && seen.why_broken.is_empty();
    let outcomes = board.take_outcomes();
    let partial = rest.out_of_time
        || (rest.files_cut_short && !rest.unreached.is_empty())
        || !all_confirmed
        || (outcomes.values()).any(|outcome| matches!(outcome, Outcome::NotRun { .. }));
    let mut notes_of_file = said_by_failing(&seen.why_broken);
    notes_of_file.extend(env.lost_notes());
    Ok(Results {
        outcomes,
        tests_used: seen.tests.len(),
        files_used: seen.files_used,
        files_left_out: (env.ctx.selection.total())
            .saturating_sub(seen.files_used + seen.files_skipped),
        other_files_not_tried: rest.files_not_tried,
        unreliable_tests: seen.unreliable,
        failing_tests: seen.failing,
        skips: seen.skips,
        no_test_loads_file,
        still_running: seen.still_running,
        partial,
        has_other_reason: false,
        workers: 1,
        one_worker_reason: None,
        fewer_workers_reason: why_one_worker(env.ctx.settings),
        notes_of_file,
        confirm_jobs: board.confirm_jobs(),
        warm_sessions: env.warm.sessions(),
        warm_off: env.warm.off_reason(),
        warm_left_out: env.warm.left_out_names(),
        config_above_unused: false,
        of_rust: None,
    })
}

/// What was found so far.
struct Board<P> {
    state: Mutex<State<P>>,
}

struct State<P> {
    tally: Tally<P>,
    to_confirm: ToConfirm,
    /// Jobs that the final checks have run.
    confirm_jobs: usize,
    /// The slowest test of the mutant that is being tested.
    running: Option<u64>,
    /// The test that noticed each mutant.
    noticed: BTreeMap<u32, String>,
    /// The tests that got to each mutant before it was active.
    reaching: BTreeMap<u32, BTreeSet<String>>,
    /// Those of them that gave no answer.
    silent: BTreeMap<u32, BTreeSet<String>>,
    /// Tests that passed alone and then failed without a mutant, until `take_flaky`.
    flaky: BTreeSet<String>,
    /// All of these.
    all_flaky: BTreeSet<String>,
}

/// How a note starts that tells that PHPUnit did not run all tests, by a setting of the project.
pub(crate) const STOPPED_BY_SETTING: &str = "PHPUnit stopped at";

/// What is known of why test files or tests fail without any change: each with the reason.
pub(crate) fn said_by_failing(described: &[String]) -> Vec<String> {
    let all = described.join(", ");
    let note = (!described.is_empty()).then(|| format!("{}{all}.", crate::report::SAID_BY_FAILING));
    note.into_iter().collect()
}

/// The outcomes so far. Tells who listens each new one, and how far it is after it.
pub(crate) struct Tally<P> {
    /// As the tests that work gave them. Who listens, and who takes them, gets them with `left_out`
    /// counted.
    outcomes: BTreeMap<u32, Outcome>,
    left_out: LeftOutTests,
    /// What was told last of those that `left_out` can change.
    told: BTreeMap<u32, Outcome>,
    /// Those that are not done yet, although they have an outcome.
    unsettled: BTreeSet<u32>,
    total: usize,
    listen: P,
}

impl<P: Listen> Tally<P> {
    pub fn new(total: usize, listen: P) -> Tally<P> {
        // What an earlier tally of this audit told is void.
        listen.start_over();
        listen.progress(Progress { done: 0, total });
        Tally {
            outcomes: BTreeMap::new(),
            left_out: LeftOutTests::default(),
            told: BTreeMap::new(),
            unsettled: BTreeSet::new(),
            total,
            listen,
        }
    }

    /// More tests that were left out. A change that one of them gets to is at most a possible weak
    /// spot from now on.
    pub fn leave_out(&mut self, tests: &LeftOutTests) {
        self.left_out.extend(tests);
        self.tell_again();
    }

    pub fn left_out(&self) -> &LeftOutTests {
        &self.left_out
    }

    /// These tests got to a change and do not tell whether they notice it. `has_others` says
    /// whether tests that do tell got to it too, and do not notice it.
    pub fn no_answer(&mut self, id: u32, tests: &BTreeSet<String>, has_others: bool) {
        for name in tests {
            self.left_out.add(name, [id], false);
        }
        let reason = match has_others {
            true => reason::ALSO_UNRELIABLE,
            false => reason::UNRELIABLE,
        };
        self.set(id, Outcome::NotMeasured { reason });
    }

    /// No test got to this change, and nobody knows whether these would.
    pub fn may_be_reached_by(&mut self, id: u32, tests: &BTreeSet<String>) {
        for name in tests {
            self.left_out.add(name, [id], false);
        }
        let reason = reason::UNFINISHED;
        self.set(id, Outcome::NotMeasured { reason });
    }

    /// As in `LeftOutTests`.
    pub fn has_answered(&mut self, name: &str, id: u32) {
        self.left_out.has_answered(name, id);
    }

    pub fn is_reached_by_left_out(&self, id: u32) -> bool {
        self.left_out.is_reached(id)
    }

    /// Tells those that are not what they were by what is known of the tests that were left out.
    fn tell_again(&mut self) {
        for (&id, outcome) in &self.outcomes {
            let now = self.left_out.judge(id, outcome);
            if self.told.get(&id).unwrap_or(outcome) != &now {
                self.listen.outcome(id, &now);
                self.told.insert(id, now);
            }
        }
    }

    fn tell_outcome(&mut self, id: u32, outcome: &Outcome) {
        let now = self.left_out.judge(id, outcome);
        self.listen.outcome(id, &now);
        if now == *outcome {
            self.told.remove(&id);
        } else {
            self.told.insert(id, now);
        }
    }

    /// More has to be done than was known before.
    pub fn grow(&mut self, total: usize) {
        if total != self.total {
            self.total = total;
            self.tell();
        }
    }

    pub fn get(&self, id: u32) -> Option<&Outcome> {
        self.outcomes.get(&id)
    }

    /// The tests start on this mutant.
    pub fn trying(&self, id: u32) {
        self.listen.trying(id);
    }

    /// The first run got to none of these. That is only for who listens.
    pub fn unreached(&self, ids: impl IntoIterator<Item = u32>) {
        let is_unreached = |id: &u32| {
            let judged = self.left_out.judge(*id, &Outcome::NotReached);
            judged == Outcome::NotReached
        };
        let ids: Vec<u32> = ids.into_iter().filter(is_unreached).collect();
        if !ids.is_empty() {
            self.listen.unreached(&ids);
        }
    }

    pub fn set(&mut self, id: u32, outcome: Outcome) {
        self.tell_outcome(id, &outcome);
        self.outcomes.insert(id, outcome);
        self.unsettled.remove(&id);
        self.tell();
    }

    /// An outcome that something still has to be done for. It counts as done after `settle`.
    pub fn set_for_now(&mut self, id: u32, outcome: Outcome) {
        self.tell_outcome(id, &outcome);
        self.outcomes.insert(id, outcome);
        self.unsettled.insert(id);
        self.tell();
    }

    pub fn settle(&mut self, id: u32) {
        if self.unsettled.remove(&id) {
            self.tell();
        }
    }

    pub fn settle_all(&mut self) {
        if !self.unsettled.is_empty() {
            self.unsettled.clear();
            self.tell();
        }
    }

    fn tell(&self) {
        self.listen.progress(Progress {
            done: self.outcomes.len() - self.unsettled.len(),
            total: self.total,
        });
    }

    pub fn take(&mut self) -> BTreeMap<u32, Outcome> {
        self.tell_again();
        let outcomes = std::mem::take(&mut self.outcomes);
        let judged = outcomes.into_iter().map(|(id, outcome)| {
            let judged = self.left_out.judge(id, &outcome);
            (id, judged)
        });
        judged.collect()
    }

    /// The outcomes as the tests that work gave them, for who puts them with those of others.
    pub fn take_raw(&mut self) -> BTreeMap<u32, Outcome> {
        std::mem::take(&mut self.outcomes)
    }
}

impl<P: Listen> Board<P> {
    fn new(total: usize, listen: P) -> Board<P> {
        Board {
            state: Mutex::new(State {
                tally: Tally::new(total, listen),
                to_confirm: ToConfirm::default(),
                confirm_jobs: 0,
                running: None,
                noticed: BTreeMap::new(),
                reaching: BTreeMap::new(),
                silent: BTreeMap::new(),
                flaky: BTreeSet::new(),
                all_flaky: BTreeSet::new(),
            }),
        }
    }

    /// As in `LeftOutTests`.
    fn has_answered(&self, name: &str, id: u32) {
        let mut state = self.state.lock().unwrap();
        state.tally.has_answered(name, id);
    }

    fn trying(&self, id: u32) {
        self.state.lock().unwrap().tally.trying(id);
    }

    fn leave_out(&self, tests: &LeftOutTests) {
        self.state.lock().unwrap().tally.leave_out(tests);
    }

    fn unreached(&self, ids: impl IntoIterator<Item = u32>) {
        self.state.lock().unwrap().tally.unreached(ids);
    }

    fn outcome(&self, id: u32) -> Option<Outcome> {
        self.state.lock().unwrap().tally.get(id).cloned()
    }

    fn take_outcomes(&self) -> BTreeMap<u32, Outcome> {
        self.state.lock().unwrap().tally.take()
    }

    fn count_confirm_job(&self) {
        self.state.lock().unwrap().confirm_jobs += 1;
    }

    fn confirm_jobs(&self) -> usize {
        self.state.lock().unwrap().confirm_jobs
    }

    fn take_to_confirm(&self) -> ToConfirm {
        let mut state = self.state.lock().unwrap();
        state.running = None;
        std::mem::take(&mut state.to_confirm)
    }

    fn set(&self, id: u32, outcome: Outcome) {
        self.state.lock().unwrap().tally.set(id, outcome);
    }

    fn take(&self, id: u32, tested: Tested) {
        let mut state = self.state.lock().unwrap();
        state.noticed.remove(&id);
        state.silent.insert(id, tested.silent);
        if let Some(noticed) = tested.noticed {
            if let Noticed::By(test) = &noticed {
                state.noticed.insert(id, test.id.clone());
            }
            state.to_confirm.add(id, noticed, tested.repeats);
        }
        state.tally.set(id, tested.outcome);
    }

    /// This test failed without a mutant, and it did not in the first run.
    fn is_flaky(&self, test: &str) {
        let mut state = self.state.lock().unwrap();
        state.flaky.insert(test.to_string());
        state.all_flaky.insert(test.to_string());
    }

    fn take_flaky(&self) -> BTreeSet<String> {
        std::mem::take(&mut self.state.lock().unwrap().flaky)
    }

    /// The mutants that one of these tests noticed, when that is not taken back.
    fn noticed_by(&self, tests: &BTreeSet<String>) -> Vec<(u32, String)> {
        let state = self.state.lock().unwrap();
        let noticed = state.noticed.iter().filter(|(_, by)| tests.contains(*by));
        noticed.map(|(&id, by)| (id, by.clone())).collect()
    }

    /// These tests got to a mutant and say nothing of it.
    fn no_answer(&self, id: u32, tests: &BTreeSet<String>) {
        let mut state = self.state.lock().unwrap();
        let reaching = state.reaching.get(&id);
        let has_others = reaching.is_some_and(|all| !all.is_subset(tests));
        state.noticed.remove(&id);
        state.tally.no_answer(id, tests, has_others);
    }

    /// Names the tests of each mutant that has no outcome because of them, so that it is a possible
    /// weak spot and not only a number.
    fn name_silent(&self) {
        let named: Vec<(u32, BTreeSet<String>)> = {
            let state = self.state.lock().unwrap();
            let is_silent = |id: &&u32| {
                let known = [reason::UNRELIABLE, reason::ALSO_UNRELIABLE];
                let known = [&known[..], &[reason::UNFINISHED, reason::ALL_UNRELIABLE]].concat();
                let outcome = state.tally.get(**id);
                matches!(outcome, Some(Outcome::NotMeasured { reason })
                    if reason::is_of_a_test(reason) && !known.contains(reason))
            };
            let ids = state.reaching.keys().filter(is_silent);
            let names = ids.map(|id| {
                let silent = state.silent.get(id).filter(|silent| !silent.is_empty());
                (*id, silent.unwrap_or(&state.reaching[id]).clone())
            });
            names.collect()
        };
        for (id, tests) in named {
            self.no_answer(id, &tests);
        }
    }

    /// The lane starts on the mutant of `trial`. Keeps the time free that `confirm` needs when
    /// this one is noticed as well.
    fn begin(&self, env: &Env<'_>, lane: &Lane<'_>, id: u32, trial: &Trial) {
        let mut state = self.state.lock().unwrap();
        state.running = Some(trial.slowest());
        let reaching = state.reaching.entry(id).or_default();
        reaching.extend(trial.reaching().map(str::to_string));
        state.tally.trying(id);
        let session_stays = !trial.is_while_loading() && lane.has_shared_open();
        let start = if session_stays && !state.to_confirm.needs_start() {
            Duration::ZERO
        } else {
            lane.start_time()
        };
        env.keep_free(state.to_confirm.time_needed(start, state.running));
    }

    fn end(&self) {
        self.state.lock().unwrap().running = None;
    }
}

/// The status of a process that this signal has stopped, as `signal_of` reads it.
pub(crate) fn stopped_by(signal: i32) -> String {
    let end = end_by(Signal::Number(signal));
    end.trim_start_matches("was ").to_string()
}

pub(crate) fn stopped_note(signal: Signal) -> String {
    format!(
        "In the first run the process of the tests {}, so that part ran again. This often \
         means the machine was short of memory.",
        end_by(signal).trim_end_matches(',')
    )
}

/// The same for what ran with the mutants, with how often each signal did that.
pub(crate) fn stopped_later_note(stops: &[(Signal, usize)]) -> Option<String> {
    let each = stops.iter().map(|(signal, count)| {
        let end = end_by(*signal);
        let times = if *count == 1 { "time" } else { "times" };
        format!("{} ({count} {times})", end.trim_end_matches(','))
    });
    let each: Vec<String> = each.collect();
    (!each.is_empty()).then(|| {
        format!(
            "While the mutants were tested, the process of the tests {}. What it was doing ran \
             again. This often means the machine was short of memory.",
            each.join(" and ")
        )
    })
}

/// Why a mutant has no outcome.
pub(crate) mod reason {
    use crate::process::Signal;

    pub const NO_TEST: &str = "no test that works by itself";
    pub const NO_RESULT: &str = "a test gave no result";
    pub const NO_JOB: &str = "its tests could not be started";
    pub const NOT_REACHED_AGAIN: &str =
        "its tests reached it in the first run, and no longer when it was active";
    pub const NOT_CONFIRMED: &str = "the test that noticed it now also fails without it";
    pub const NO_TIME_TO_CONFIRM: &str =
        "there was no time to see whether the test that noticed it still passes without it";
    pub const NO_SESSION: &str = "pytest could not be started";
    pub const NO_START_WITHOUT: &str =
        "pytest went wrong while it loaded the tests, with it and then without it too";
    pub const TWO_WAYS: &str = "its tests went wrong in a different way the second time";

    /// Whether a change has no result because nothing could be started for it.
    pub fn is_no_start(reason: &str) -> bool {
        [NO_JOB, NO_SESSION, NO_START_WITHOUT].contains(&reason)
    }
    pub const LOST_PROCESS: &str =
        "the tests start a process in which Chaos cannot switch mutants on";
    pub const OTHER_TESTS: &str = "it changes which tests there are";
    pub const UNRELIABLE: &str = "only reached by tests that could not be used";
    pub const ALSO_UNRELIABLE: &str = "also reached by tests that could not be used";
    pub const DOES_LESS: &str =
        "a test that reached it is skipped or does less when fewer tests run";
    pub const UNSTEADY: &str = "a test that reached it does not do the same in every run";
    pub const SKIPPED_ONCE: &str =
        "a test that reached it was skipped or incomplete, and nothing shows whether it always is";
    pub const FAILED_ONCE: &str = "its tests failed once with it and passed the next time";
    pub const ALL_UNRELIABLE: &str = "all tests depend on other tests";
    pub const RINGS_LEFT_OUT: &str =
        "not reached by the tests that were run, and there was no time for the others";
    pub const OTHER_CAUSE: &str = "its tests failed without reaching it";
    pub const BUSY: &str =
        "a test ran out of time while other programs kept the machine from running it";
    pub const UNFINISHED: &str =
        "not reached by the tests that work, and others failed before they could reach it";
    pub const NO_MEMORY: &str = "not enough memory";
    pub const OTHERS_NO_MEMORY: &str =
        "not reached by the tests that were run, and there was not enough memory for the others";
    pub const STOPPED_BY_TERM: &str = "its test process was stopped by signal 15 (SIGTERM), \
         which often means that the machine was short of memory";
    pub const STOPPED_BY_KILL: &str = "its test process was stopped by signal 9 (SIGKILL), \
         which often means that the machine was short of memory";

    pub const STOPPED_BY_UNKNOWN: &str = "its test process ended and it is not known how, which \
         can mean that the machine was short of memory";

    /// Whether it is about a test that gave no answer, and so about what a test would say of the
    /// change if it were better. Such a change is a possible weak spot.
    pub fn is_of_a_test(reason: &str) -> bool {
        [
            UNRELIABLE,
            ALSO_UNRELIABLE,
            ALL_UNRELIABLE,
            UNFINISHED,
            UNSTEADY,
            DOES_LESS,
            SKIPPED_ONCE,
            FAILED_ONCE,
            TWO_WAYS,
            NOT_CONFIRMED,
            NOT_REACHED_AGAIN,
            OTHER_CAUSE,
            NO_RESULT,
            NO_TEST,
        ]
        .contains(&reason)
    }

    /// For a mutant that has no outcome because of this signal, see `signals.rs`.
    pub fn stopped(signal: Signal) -> &'static str {
        match signal {
            Signal::Number(libc::SIGTERM) => STOPPED_BY_TERM,
            Signal::Number(_) => STOPPED_BY_KILL,
            Signal::Unknown => STOPPED_BY_UNKNOWN,
        }
    }

    /// The same for one that nothing has reached, when the other test files were stopped.
    pub fn others_stopped(signal: Signal) -> &'static str {
        match signal {
            Signal::Number(libc::SIGTERM) => {
                "not reached by the tests that were run, and the others were stopped by signal 15 \
                 (SIGTERM)"
            }
            Signal::Number(_) => {
                "not reached by the tests that were run, and the others were stopped by signal 9 \
                 (SIGKILL)"
            }
            Signal::Unknown => {
                "not reached by the tests that were run, and it is not known how the process of \
                 the others ended"
            }
        }
    }
    pub const TIME_UP: &str = "the time limit was reached";
}
