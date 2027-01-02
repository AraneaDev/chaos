//! Runs jobs: one pytest session at a time, with a limit on everything that can take long.

pub use super::bounds::Halt;
use super::bounds::{Bounds, Run};
use super::signals::{Judge, Verdict, short_of};
use super::trial::{self, Ended, KnownTest};
use super::warm::{Plan, why};
use super::{Context, Failure};
use crate::limits::Slot;
use crate::process::Signal;
use crate::python::instrument::Instrumented;
use crate::python::session::{
    Job, JobEnd, LEFT_FILES, Pending, Session, SessionError, TestResult, Warm, WarmStart, unusable,
};
use crate::sandbox::{CopyStates, PutBackError, Sandbox};
use crate::skips::SkippedGroup;
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// What every part of the schedule needs.
pub struct Env<'a> {
    pub ctx: &'a Context<'a>,
    bounds: Bounds<'a>,
    /// The ids of `ctx.mutants`.
    tested: HashSet<u32>,
    /// Whether sessions for mutants that work while loading are forked.
    pub warm: Plan,
    /// What ended by itself with a mutant and proved nothing, each time.
    lost: Mutex<Vec<String>>,
}

impl<'a> Deref for Env<'a> {
    type Target = Bounds<'a>;

    fn deref(&self) -> &Bounds<'a> {
        &self.bounds
    }
}

fn reached_by(tests: &mut [TestResult]) -> impl Iterator<Item = &mut Vec<u32>> {
    tests.iter_mut().map(|test| &mut test.reached)
}

impl<'a> Env<'a> {
    pub fn new(ctx: &'a Context<'a>, stop: CancellationToken) -> Env<'a> {
        Env {
            ctx,
            bounds: Bounds::new(ctx.deadline, ctx.machine, stop),
            tested: ctx.mutants.iter().map(|m| m.id).collect(),
            warm: Plan::default(),
            lost: Mutex::default(),
        }
    }

    /// `what` happened while `mutant` was tested, and proves nothing about it. `status` is how the
    /// process ended, when that is known. Of `text`, what was said, only the type of the error is
    /// told: the rest can hold a password or a path, and the notes go into reports.
    pub fn note_lost(&self, mutant: u32, what: &str, status: Option<&str>, text: &str) {
        let found = self.ctx.mutants.iter().find(|m| m.id == mutant);
        let place = found.map_or(String::new(), |m| {
            format!(", with a change of line {}", m.line)
        });
        let mut known: Vec<String> = status.map(str::to_string).into_iter().collect();
        known.extend(type_of_error(text));
        known.dedup();
        let known = match known.is_empty() {
            true => String::new(),
            false => format!(" ({})", known.join(", ")),
        };
        let lost = format!("{what}{place}{known}. That says nothing about the change.");
        self.keep_said(|| format!("{lost}\n{text}"));
        if mutant != 0 {
            self.lost.lock().unwrap().push(lost);
        }
    }

    fn keep_said(&self, text: impl FnOnce() -> String) {
        if let Some(said) = self.ctx.said_when_lost {
            said.lock().unwrap().push(text());
        }
    }

    /// A note for each of the first of them.
    pub fn lost_notes(&self) -> Vec<String> {
        let lost = self.lost.lock().unwrap();
        let different: BTreeSet<&String> = lost.iter().collect();
        let first = different.into_iter().take(MOST_LOST_NOTES);
        let mut notes: Vec<String> = first.cloned().collect();
        if lost.len() > notes.len() {
            notes.push(format!("That happened {} times in all.", lost.len()));
        }
        notes
    }

    /// Whether this mutant is one to test. The others have a switch too.
    pub fn tests(&self, mutant: u32) -> bool {
        self.tested.contains(&mutant)
    }

    /// Takes out what was reached of the other mutants, so that nothing depends on them, and
    /// tells whether there was any.
    fn only_tested<'t>(&self, reached: impl Iterator<Item = &'t mut Vec<u32>>) -> bool {
        let mut others = false;
        for ids in reached {
            let all = ids.len();
            ids.retain(|id| self.tests(*id));
            others |= ids.len() < all;
        }
        others
    }

    /// As `Bounds::limited`. `session` is the one it runs in, if there is one.
    async fn limited<T>(
        &self,
        limit: Duration,
        session: Option<&Session>,
        work: impl AsyncFnOnce(CancellationToken, &Slot<'_>) -> T,
    ) -> Result<Run<T>, Halt> {
        let waits = session.map(|s| (s.pytest(), s.waiting().clone()));
        self.bounds.limited(limit, waits, work).await
    }
}

/// How many of `Env::lost` are told.
const MOST_LOST_NOTES: usize = 3;

/// The type of the last error in what a process said, without its message, or its number.
fn type_of_error(text: &str) -> Option<String> {
    let number = |line: &str| {
        let (_, rest) = line.split_once("(os error ")?;
        let number: u32 = rest.split_once(')')?.0.parse().ok()?;
        Some(format!("os error {number}"))
    };
    text.lines().rev().find_map(|line| {
        let line = line.strip_prefix("INTERNALERROR>").unwrap_or(line);
        let line = line.strip_prefix("E ").unwrap_or(line).trim();
        let name = line.split(':').next()?.rsplit('.').next()?;
        let is_type = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && ["Error", "Exception", "Exit", "Interrupt"]
                .iter()
                .any(|end| name.ends_with(end));
        is_type.then(|| name.to_string()).or_else(|| number(line))
    })
}

/// How pytest ended when it did not say what is broken. It does say so of a `conftest.py`, in its
/// output only, because it ends before the plugin can tell.
fn how_it_ended(error: &SessionError) -> Option<String> {
    let SessionError::Ended { status, output, .. } = error else {
        return None;
    };
    match folder_of_broken_conftest(output) {
        Some(_) => short_of(output).map(str::to_string),
        None => Some(status.clone()),
    }
}

/// How starting a session went.
pub enum Start {
    Ready,
    /// The project could not be loaded, or ended the process, with `signal` if that was one.
    /// `places` as in `SessionError`, empty when pytest did not say. `unexplained` is how that looked
    /// when nothing tells that the project itself is broken: how pytest ended, or what the
    /// machine was short of.
    Broken {
        text: String,
        places: Vec<String>,
        signal: Option<Signal>,
        unexplained: Option<String>,
    },
    /// As `Ended::Stopped`.
    Stopped(Signal),
    TimedOut,
    /// Not the fault of the project.
    Failed(String),
}

/// How opening a session for a group of files went.
pub enum Open {
    /// With the files that were skipped because they cannot be loaded, and what was said of each.
    Ready {
        skipped: Vec<(PathBuf, String)>,
    },
    /// `places` and `signal` as in `Start`.
    Broken {
        text: String,
        places: Vec<String>,
        signal: Option<Signal>,
    },
    /// As `Ended::Stopped`.
    Stopped(Signal),
    TimedOut,
}

/// A sandbox and the one session that is open in it. Jobs run one after the other, and each
/// finds the project as it was when the session had loaded it. A second session at the same
/// time would see files change under it, and takes the memory of the whole project again.
pub struct Lane<'a> {
    env: &'a Env<'a>,
    sandbox: &'a Sandbox,
    /// What the audited file is in the sandbox: with switches, or as it was.
    source: &'a Instrumented,
    session: Option<Opened>,
    /// The process that forks sessions for mutants that work while loading, see `warm.rs`.
    warm: Option<Box<Warm>>,
    /// The same while it still imports, started as soon as a shared session was ready, and
    /// watched for memory like everything else that runs.
    pending: Option<(Pending, Slot<'a>)>,
    /// Whether this lane has started one; it gets one chance.
    warm_started: bool,
    /// The longest it took to close a session.
    close_time: Duration,
    /// The files that `open` was given, without those it skipped.
    files: Vec<PathBuf>,
    /// The tests pytest collected from `files`, in its order.
    tests: Vec<String>,
    /// Those of `files` that skipped themselves, so that none of their tests is in `tests`.
    skipped_files: Vec<SkippedGroup>,
    /// How long it took to load `files` with nothing active.
    start_time: Duration,
    /// For lists of tests that ran in this order with nothing active, how many passed
    /// before the first that did not.
    orders: Vec<(Vec<String>, usize)>,
    under_load: UnderLoad,
}

/// What happened in a lane while its waiting process still imported, since `Lane::begin`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnderLoad {
    /// Something else ran at the same time.
    pub others_ran: bool,
    /// And tests took too long without a mutant, which may not happen when they run alone.
    pub too_slow: bool,
}

struct Opened {
    /// The mutant that was active from the start, 0 for none.
    active: u32,
    session: Box<Session>,
}

impl<'a> Lane<'a> {
    /// Nothing else may have a session open in the same sandbox.
    pub fn new(env: &'a Env<'a>, sandbox: &'a Sandbox, source: &'a Instrumented) -> Lane<'a> {
        Lane {
            env,
            sandbox,
            source,
            session: None,
            warm: None,
            pending: None,
            warm_started: false,
            close_time: Duration::ZERO,
            files: Vec::new(),
            tests: Vec::new(),
            skipped_files: Vec::new(),
            start_time: Duration::ZERO,
            orders: Vec::new(),
            under_load: UnderLoad::default(),
        }
    }

    /// A mutant is tested from here on.
    pub fn begin(&mut self) {
        self.under_load = UnderLoad::default();
    }

    pub fn under_load(&self) -> UnderLoad {
        self.under_load
    }

    pub fn env(&self) -> &'a Env<'a> {
        self.env
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn tests(&self) -> &[String] {
        &self.tests
    }

    pub fn skipped_files(&self) -> &[SkippedGroup] {
        &self.skipped_files
    }

    pub fn start_time(&self) -> Duration {
        self.start_time
    }

    /// How long loading the files of this lane may take.
    pub fn start_limit(&self) -> Duration {
        trial::limit(0) + 3 * self.start_time
    }

    pub fn in_sandbox(&self, file: &Path) -> PathBuf {
        self.sandbox.path_of(&self.env.ctx.project.root.join(file))
    }

    /// The file of a test id or of a place in `Start::Broken`, in the sandbox.
    pub fn file_of(&self, id: &str) -> PathBuf {
        let file = id.split("::").next().unwrap_or(id);
        self.sandbox.root().join(file)
    }

    /// Starts a session in the project as it was copied, in place of the one that is open.
    /// With `forked`, the waiting process of this lane forks it; when it cannot, the audit
    /// goes on without waiting processes and this one is started anew. A start that a signal
    /// ended is judged as `signals.rs` says, and each try may take `limit`. Another try takes
    /// one of `reruns_left`.
    async fn start(
        &mut self,
        files: &[PathBuf],
        active: u32,
        limit: Duration,
        forked: bool,
        reruns_left: &mut usize,
    ) -> Result<(Start, Duration), Halt> {
        let mut judge = Judge::of_a_start(*reruns_left);
        loop {
            let (start, took) = self.start_once(files, active, limit, forked).await?;
            let Start::Broken { signal, .. } = &start else {
                return Ok((start, took));
            };
            match judge.judge(*signal) {
                Verdict::Stands => return Ok((start, took)),
                Verdict::RunAgain => *reruns_left -= 1,
                Verdict::NotMeasured { signal } => return Ok((Start::Stopped(signal), took)),
            }
        }
    }

    async fn start_once(
        &mut self,
        files: &[PathBuf],
        active: u32,
        limit: Duration,
        forked: bool,
    ) -> Result<(Start, Duration), Halt> {
        self.close_session().await;
        self.env.check_left().map_err(Halt::Failed)?;
        self.copy_states(CopyStates::put_back_copied).await?;
        let (project, sandbox, source) = (self.env.ctx.project, self.sandbox, self.source);
        let warm = self.warm.as_deref().filter(|_| forked);
        let began = Instant::now();
        let run = self
            .env
            .limited(limit, None, async |token, slot| {
                let started = |pytest| slot.set_pytest(pytest);
                match warm {
                    Some(warm) => {
                        let start = (files, active);
                        Session::fork_and_tell(
                            warm, project, sandbox, source, start, token, started,
                        )
                        .await
                    }
                    None => {
                        Session::start_and_tell(
                            project, sandbox, source, files, active, token, started,
                        )
                        .await
                    }
                }
            })
            .await?;
        self.under_load.others_ran |= run.others_ran;
        let (result, halt) = (run.result, run.halt);
        let took = began.elapsed();
        let was_forked = warm.is_some();
        if let Err(error) = &result {
            let way = if was_forked { "forked" } else { "started anew" };
            self.env.keep_said(|| {
                format!(
                    "a session with {active} on, {way}, did not start after {took:?} of {limit:?}: \
                     {error}"
                )
            });
        }
        if let Err(SessionError::NotForked(text)) = &result {
            let reason = if text == LEFT_FILES {
                unusable::FILES
            } else {
                why::NOT_FORKED
            };
            self.env.warm.turn_off(Some(reason));
            self.close_warm().await;
            return Box::pin(self.start_once(files, active, limit, false)).await;
        }
        if was_forked && active != 0 && result.is_ok() {
            self.env.warm.count_session();
        }
        let start = match result {
            Err(SessionError::StillRunning { processes }) => {
                return Err(Halt::Failed(Failure::StillRunning { processes }));
            }
            // Also when it seems to have ended in another way, because it was killed.
            _ if halt == Some(Halt::Memory) => return Err(Halt::Memory),
            Ok(session) => {
                let session = Box::new(session);
                self.session = Some(Opened { active, session });
                self.copy_states(CopyStates::note_loaded).await?;
                Start::Ready
            }
            Err(SessionError::Stopped { .. }) => match halt {
                Some(halt) => return Err(halt),
                None => Start::TimedOut,
            },
            Err(SessionError::Collect { text, places }) => Start::Broken {
                unexplained: short_of(&text).map(str::to_string),
                text,
                places,
                signal: None,
            },
            Err(error @ SessionError::Ended { signal, .. }) => Start::Broken {
                unexplained: how_it_ended(&error),
                text: error.to_string(),
                places: Vec::new(),
                signal,
            },
            Err(error) => Start::Failed(error.to_string()),
        };
        Ok((start, took))
    }

    async fn copy_states(
        &self,
        change: fn(&CopyStates) -> Result<(), PutBackError>,
    ) -> Result<(), Halt> {
        let states = self.sandbox.states();
        match tokio::task::spawn_blocking(move || change(&states)).await {
            Ok(result) => result.map_err(|error| Halt::Failed(error.into())),
            Err(error) => std::panic::resume_unwind(error.into_panic()),
        }
    }

    /// Starts a session with nothing active, all attempts together within `limit`. With
    /// `skip_broken` it tries again without the files that are broken: those that pytest names, or
    /// those that it cannot load alone when it ends before it says anything. Unless it is
    /// `Ready`, the lane keeps the files it had.
    pub async fn open(
        &mut self,
        files: &[PathBuf],
        limit: Duration,
        skip_broken: bool,
    ) -> Result<Open, Halt> {
        let (began, limit_of_all) = (Instant::now(), limit);
        let mut kept = files.to_vec();
        let mut skipped = Vec::new();
        loop {
            let limit = limit.saturating_sub(began.elapsed());
            let (start, took) = self.start(&kept, 0, limit, false, &mut 1).await?;
            let (text, places, signal) = match start {
                Start::Ready => {
                    if let Some(opened) = &self.session {
                        self.tests = opened.session.tests().to_vec();
                        self.skipped_files = opened.session.skipped_files().to_vec();
                    }
                    // Starts of the same files differ, and the longest is the safest limit.
                    let same_files = self.files == kept;
                    self.start_time = if same_files {
                        self.start_time.max(took)
                    } else {
                        took
                    };
                    self.files = kept;
                    self.spawn_warm();
                    return Ok(Open::Ready { skipped });
                }
                Start::TimedOut => return Ok(Open::TimedOut),
                Start::Stopped(signal) => return Ok(Open::Stopped(signal)),
                Start::Failed(text) => (text, Vec::new(), None),
                Start::Broken {
                    text,
                    places,
                    signal,
                    ..
                } => (text, places, signal),
            };
            let is_broken = |file: &PathBuf| {
                let path = self.in_sandbox(file);
                places.iter().any(|at| path.starts_with(self.file_of(at)))
            };
            let (mut broken, mut rest): (Vec<_>, Vec<_>) =
                kept.iter().cloned().partition(is_broken);
            if skip_broken && places.is_empty() && signal.is_none() && kept.len() > 1 {
                let halved = match folder_of_broken_conftest(&text) {
                    Some(folder) => {
                        let is_below = |file: &PathBuf| self.in_sandbox(file).starts_with(folder);
                        Some(kept.iter().cloned().partition(is_below))
                    }
                    None => self.halve(&kept, began + limit_of_all).await?,
                };
                (broken, rest) = halved.unwrap_or_default();
            }
            // Without any file pytest would choose for itself.
            if !skip_broken || broken.is_empty() || rest.is_empty() {
                return Ok(Open::Broken {
                    text,
                    places,
                    signal,
                });
            }
            let why = |file: PathBuf| {
                let shown = self.in_sandbox(&file);
                let place = places.iter().find(|at| shown.starts_with(self.file_of(at)));
                let why = why_broken(&text, place.map(String::as_str));
                (file, why)
            };
            skipped.extend(broken.into_iter().map(why));
            kept = rest;
        }
    }

    /// Those of `files` that end pytest while it loads them, and the others. Both in the order that
    /// they have here. `None` when there is no time until `end`, and when it looks like the project
    /// itself cannot be loaded, because the first `MOST_BROKEN` are all broken.
    async fn halve(
        &mut self,
        files: &[PathBuf],
        end: Instant,
    ) -> Result<Option<(Vec<PathBuf>, Vec<PathBuf>)>, Halt> {
        let (one, other) = files.split_at(files.len() / 2);
        let mut groups = VecDeque::from([one.to_vec(), other.to_vec()]);
        let (mut broken, mut works) = (Vec::new(), Vec::new());
        while let Some(group) = groups.pop_front() {
            let left = end.saturating_duration_since(Instant::now());
            if let (Start::Ready, _) = self.start(&group, 0, left, false, &mut 1).await? {
                works.extend(group);
            } else if left.is_zero() || (works.is_empty() && broken.len() == MOST_BROKEN) {
                return Ok(None);
            } else if group.len() == 1 {
                broken.extend(group);
            } else {
                let (one, other) = group.split_at(group.len() / 2);
                groups.push_front(other.to_vec());
                groups.push_front(one.to_vec());
            }
        }
        Ok(Some((broken, works)))
    }

    /// Runs a job in the session with nothing active from the start, which is started again
    /// when it is not open. The caller judges a signal, see `signals.rs`.
    pub async fn run(&mut self, job: Job, limit: Duration) -> Result<Ended, Halt> {
        if !self.has_shared_open() {
            let files = self.files.clone();
            match self.open(&files, self.env.left(), false).await? {
                Open::Ready { .. } => {}
                Open::Stopped(signal) => return Ok(Ended::Stopped(signal)),
                // The start was judged already, also when a signal ended it.
                Open::Broken { .. } | Open::TimedOut => {
                    return Ok(Ended::Failed { signal: None });
                }
            }
        }
        self.run_open(job, limit).await
    }

    /// As `run`, for a job without a mutant, whose end is judged here when a signal stopped it.
    pub async fn run_plain(&mut self, job: Job, limit: Duration) -> Result<Ended, Halt> {
        let mut judge = Judge::of_one_step();
        loop {
            let end = self.run(job.clone(), limit).await?;
            match judge.judge(end.signal()) {
                Verdict::Stands => return Ok(end),
                Verdict::RunAgain => {}
                Verdict::NotMeasured { signal } => return Ok(Ended::Stopped(signal)),
            }
        }
    }

    /// Starts a session of its own for a mutant, on the files of this lane. These have
    /// loaded with nothing active.
    pub async fn start_own(
        &mut self,
        mutant: u32,
        limit: Duration,
        reruns_left: &mut usize,
    ) -> Result<Start, Halt> {
        let files = self.files.clone();
        let forked = self.has_warm().await;
        Ok(self
            .start(&files, mutant, limit, forked, reruns_left)
            .await?
            .0)
    }

    /// Whether a session with nothing active starts, in the same way as one of a mutant.
    pub async fn starts_without_mutant(&mut self) -> Result<bool, Halt> {
        let files = self.files.clone();
        let (limit, forked) = (self.start_limit(), self.has_warm().await);
        let (start, _) = self.start(&files, 0, limit, forked, &mut 0).await?;
        // The tests without a mutant run in one that is started anew.
        self.close_session().await;
        Ok(matches!(start, Start::Ready))
    }

    /// As `start_own`, forked from the waiting process of this lane, which must be there.
    pub async fn start_forked(&mut self, mutant: u32) -> Result<Start, Halt> {
        let files = self.files.clone();
        let limit = self.start_limit();
        Ok(self.start(&files, mutant, limit, true, &mut 1).await?.0)
    }

    /// Whether this lane has a waiting process to fork from, which is only so once the check has
    /// passed.
    async fn has_warm(&mut self) -> bool {
        if !self.env.warm.is_wanted() {
            self.close_warm().await;
        }
        self.env.warm.is_on() && self.warm.is_some()
    }

    /// Starts the waiting process of this lane in the background, from what the shared
    /// session that is open imported. Only while the audit wants them, and once.
    pub fn spawn_warm(&mut self) {
        if !self.env.warm.is_wanted() || self.warm_started {
            return;
        }
        let Some(modules) = self.imported_modules() else {
            return;
        };
        self.warm_started = true;
        let (project, sandbox, source) = (self.env.ctx.project, self.sandbox, self.source);
        let Ok(pending) = Warm::spawn(project, sandbox, source, &modules) else {
            return;
        };
        // Its own token: the watch cancels it when it stops the import, and `ready` sees that.
        let token = self.env.stop.child_token();
        let slot = self.env.watch.enter_for_memory(token, pending.importing());
        slot.set_pytest(pending.pid());
        self.pending = Some((pending, slot));
    }

    /// Waits for the imports of the waiting process, and tells whether it can be used. When it
    /// cannot, the audit goes on without it.
    pub async fn ready_warm(&mut self) -> Result<bool, Halt> {
        if self.warm.is_some() {
            return Ok(true);
        }
        let Some((pending, slot)) = self.pending.take() else {
            return Ok(false);
        };
        if slot.stopped() {
            // Stopped for its memory while it imported in the background.
            drop(slot);
            let closed = pending.close_or_stop(&self.env.stop).await;
            if let Err(SessionError::StillRunning { processes }) = closed {
                return Err(Halt::Failed(Failure::StillRunning { processes }));
            }
            self.env.warm.turn_off(Some(why::NO_MEMORY));
            return Ok(false);
        }
        // From here on the slot of `limited` watches it.
        drop(slot);
        let pid = pending.pid();
        let run = self
            .env
            .limited(self.start_limit(), None, async move |token, slot| {
                slot.set_pytest(pid);
                pending.ready(token).await
            })
            .await;
        let (result, halt) = match run {
            Ok(run) => (run.result, run.halt),
            Err(Halt::Memory) => {
                self.env.warm.turn_off(Some(why::NO_MEMORY));
                return Ok(false);
            }
            Err(halt) => return Err(halt),
        };
        match (result, halt) {
            (Err(SessionError::StillRunning { processes }), _) => {
                Err(Halt::Failed(Failure::StillRunning { processes }))
            }
            (Ok(WarmStart::Ready(warm)), None) => {
                self.env.warm.add_left_out(&warm.left_out);
                self.warm = Some(warm);
                Ok(true)
            }
            (Ok(WarmStart::Ready(warm)), Some(halt)) => {
                let _ = warm.close_or_stop(&self.env.stop).await;
                self.halted_warm(halt)
            }
            (Ok(WarmStart::Unusable(why)), _) => {
                self.env.warm.turn_off(Some(why));
                Ok(false)
            }
            (_, Some(halt)) => self.halted_warm(halt),
            (Ok(WarmStart::Failed(_) | WarmStart::Stopped) | Err(_), None) => {
                self.env.warm.turn_off(Some(why::NOT_STARTED));
                Ok(false)
            }
        }
    }

    fn halted_warm(&self, halt: Halt) -> Result<bool, Halt> {
        match halt {
            Halt::Memory => {
                self.env.warm.turn_off(Some(why::NO_MEMORY));
                Ok(false)
            }
            halt => Err(halt),
        }
    }

    /// How long the waiting process of this lane took to import, which each session forked
    /// from it saves, and how long a first pass took that it started anew after.
    pub fn warm_import_time(&self) -> Option<(Duration, Duration)> {
        self.warm
            .as_ref()
            .map(|warm| (warm.import_time, warm.first_pass))
    }

    /// What the open session with nothing active had imported from outside the project.
    fn imported_modules(&self) -> Option<Vec<u8>> {
        let opened = self.session.as_ref().filter(|_| self.has_shared_open())?;
        opened.session.imported_modules()
    }

    /// The tests in the session that is open, which a mutant can change.
    pub fn own_tests(&self) -> &[String] {
        self.session
            .as_ref()
            .map_or(&[], |opened| opened.session.tests())
    }

    /// Runs a job in the own session of its mutant, which is started again when it is not
    /// open.
    pub async fn run_in_own(
        &mut self,
        job: Job,
        limit: Duration,
        reruns_left: &mut usize,
    ) -> Result<Ended, Halt> {
        if !self.has_open(job.active) {
            match self
                .start_own(job.active, self.start_limit(), reruns_left)
                .await?
            {
                Start::Ready => {}
                Start::Stopped(signal) => return Ok(Ended::Stopped(signal)),
                // As in `run`.
                Start::Broken { .. } | Start::TimedOut | Start::Failed(_) => {
                    return Ok(Ended::Failed { signal: None });
                }
            }
        }
        self.run_open(job, limit).await
    }

    /// Whether the session with nothing active is open.
    pub fn has_shared_open(&self) -> bool {
        self.has_open(0)
    }

    fn has_open(&self, active: u32) -> bool {
        self.session
            .as_ref()
            .is_some_and(|opened| opened.active == active && !opened.session.ended())
    }

    /// Runs a job in the session that is open, whichever it is.
    pub async fn run_open(&mut self, job: Job, limit: Duration) -> Result<Ended, Halt> {
        // The session has ended everything that the job before this one had started.
        self.copy_states(CopyStates::put_back_loaded).await?;
        let active = job.active;
        let Some(opened) = &self.session else {
            self.env
                .keep_said(|| format!("a job with {active} on had no session"));
            return Ok(Ended::Failed { signal: None });
        };
        let began = Instant::now();
        let run = self
            .env
            .limited(limit, Some(&opened.session), async |token, _| {
                opened.session.run(job, token).await
            })
            .await?;
        self.under_load.others_ran |= run.others_ran;
        if !matches!(run.result, JobEnd::Done(_)) {
            let (took, halt) = (began.elapsed(), &run.halt);
            self.env.keep_said(|| {
                let end = format!("{:?}", run.result);
                let end: String = end.chars().take(3000).collect();
                format!("a job with {active} on ended after {took:?} of {limit:?}, {halt:?}: {end}")
            });
        }
        if run.halt == Some(Halt::Memory) {
            // The job was killed, and any other result comes from that.
            return Err(Halt::Memory);
        }
        Ok(match run.result {
            JobEnd::Done(mut result) => {
                let reached = reached_by(&mut result.tests).chain([&mut result.loading]);
                result.reached_others = self.env.only_tested(reached);
                if active == 0 {
                    self.env.watch.note_peak(result.peak_bytes);
                }
                Ended::Done(result)
            }
            JobEnd::Died { mut at, status } => {
                self.env.only_tested(reached_by(&mut at.finished));
                if at.before_first {
                    let what = "A job ended before its first test";
                    self.env.note_lost(active, what, Some(&status), "");
                }
                Ended::Died(at)
            }
            JobEnd::Failed { reason } => {
                let signal = match &mut self.session {
                    Some(opened) if opened.session.ended() => opened.session.stopped_by().await,
                    _ => None,
                };
                if signal == Some(Signal::Unknown) {
                    // The waiting process is gone or does not react.
                    self.env.warm.turn_off(Some(why::NOT_FORKED));
                    self.close_warm().await;
                }
                {
                    let (status, output) = match &mut self.session {
                        Some(opened) if opened.session.ended() => opened.session.last_words().await,
                        _ => (None, String::new()),
                    };
                    let text = format!("{reason}\n{output}");
                    let what = "A job could not be run";
                    self.env.note_lost(active, what, status.as_deref(), &text);
                }
                Ended::Failed { signal }
            }
            JobEnd::Stopped { mut at } => match run.halt {
                Some(halt) => return Err(halt),
                None => {
                    if let Some(at) = &mut at {
                        self.env.only_tested(reached_by(&mut at.finished));
                    }
                    Ended::TimedOut(at)
                }
            },
        })
    }

    /// Whether the first `upto` of `tests` pass in this order with nothing active, each in
    /// the time that these normally take. With `run_all` it runs all of `tests` when it does
    /// not know yet, which also answers the question for every other `upto`.
    pub async fn pass_in_order(
        &mut self,
        tests: &[KnownTest],
        upto: usize,
        run_all: bool,
    ) -> Result<bool, Halt> {
        let ids: Vec<String> = tests.iter().map(|test| test.id.clone()).collect();
        if let Some(answer) = known_order(&self.orders, &ids[..upto]) {
            return Ok(answer);
        }
        let count = if run_all { ids.len() } else { upto };
        let (tests, ids) = (&tests[..count], &ids[..count]);
        let job = Job {
            active: 0,
            tests: ids.to_vec(),
            stop_at_first_failure: true,
        };
        let usual = tests.iter().map(|test| test.millis).sum();
        // Of this run alone, or a slow start of the session would count too.
        let before = std::mem::take(&mut self.under_load);
        let end = self.run_plain(job, trial::limit(usual)).await;
        let others_ran = self.under_load.others_ran;
        self.under_load.others_ran |= before.others_ran;
        self.under_load.too_slow |= before.too_slow;
        let end = end?;
        if matches!(end, Ended::TimedOut(_)) && others_ran {
            self.under_load.too_slow = true;
            return Ok(false);
        }
        if matches!(
            end,
            Ended::Failed { .. } | Ended::Stopped(_) | Ended::TimedOut(None)
        ) {
            return Ok(false);
        }
        // That can have a cause of its own, and the answer is for the mutants after this one too.
        let is_odd = matches!(end, Ended::Died(_) | Ended::TimedOut(_));
        let (mut usual, mut took, mut good) = (0, 0, 0);
        for (test, result) in tests.iter().zip(end.results()) {
            usual += test.millis;
            took += result.millis;
            let slow = Duration::from_millis(took) > trial::limit(usual);
            if slow && others_ran {
                self.under_load.too_slow = true;
                return Ok(false);
            }
            if !result.passed || slow {
                break;
            }
            good += 1;
        }
        let known = if is_odd { &ids[..good] } else { ids };
        self.orders.push((known.to_vec(), good));
        Ok(good >= upto)
    }

    /// Closes the session and the waiting process. The lane can be used again.
    pub async fn close(&mut self) {
        self.close_session().await;
        self.close_warm().await;
    }

    pub async fn close_session(&mut self) {
        if let Some(opened) = self.session.take() {
            let began = Instant::now();
            let closed = opened.session.close_or_stop(&self.env.stop).await;
            self.close_time = self.close_time.max(began.elapsed());
            if let Err(SessionError::StillRunning { processes }) = closed {
                self.env.note_left(processes);
            }
        }
    }

    /// The longest it took to close a session of this lane.
    pub fn close_time(&self) -> Duration {
        self.close_time
    }

    pub async fn close_warm(&mut self) {
        let mut closed = Ok(());
        if let Some(warm) = self.warm.take() {
            closed = warm.close_or_stop(&self.env.stop).await;
        }
        if let Some((pending, slot)) = self.pending.take() {
            drop(slot);
            closed = closed.and(pending.close_or_stop(&self.env.stop).await);
        }
        if let Err(SessionError::StillRunning { processes }) = closed {
            self.env.note_left(processes);
        }
    }
}

/// When this many files are broken and no other works, the project is.
pub const MOST_BROKEN: usize = 20;

/// The folder of the `conftest.py` that pytest could not load. It names no test file then, and none
/// below that folder works.
fn folder_of_broken_conftest(text: &str) -> Option<&Path> {
    let (_, rest) = text.split_once("while loading conftest '")?;
    Path::new(rest.split_once('\'')?.0).parent()
}

/// How many characters of why a file cannot be loaded are told.
const MOST_OF_A_REASON: usize = 200;

/// The line that tells why a file cannot be loaded, of what pytest said about all of them. The part
/// about `place` starts with a line that is only that.
pub fn why_broken(text: &str, place: Option<&str>) -> String {
    let all = text.lines();
    let mut of_file = all.clone().skip_while(|line| Some(*line) != place);
    let lines: Vec<&str> = match of_file.next() {
        Some(_) => of_file.take_while(|line| !line.is_empty()).collect(),
        None => all.collect(),
    };
    let says = lines.iter().rev().find_map(|line| line.strip_prefix("E "));
    let first = || lines.iter().find(|line| !line.trim().is_empty()).copied();
    let why = says.or_else(first).unwrap_or("no reason was given");
    why.trim().chars().take(MOST_OF_A_REASON).collect()
}

/// What earlier runs say about whether `tests` pass in this order.
fn known_order(orders: &[(Vec<String>, usize)], tests: &[String]) -> Option<bool> {
    orders.iter().find_map(|(ids, good)| {
        if tests.len() <= *good {
            ids.starts_with(tests).then_some(true)
        } else {
            // The same tests up to and including the one that went wrong.
            let wrong = ids.get(..=*good)?;
            tests.starts_with(wrong).then_some(false)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_what_a_process_said_only_the_type_of_the_error_is_told() {
        for (text, expected) in [
            (
                "E   shop.NoPrice: a\nE   ValueError: SECRET=abc /home/me",
                Some("ValueError"),
            ),
            (
                "INTERNALERROR> OSError: [Errno 24] /home/me\n",
                Some("OSError"),
            ),
            ("E   shop.errors.PriceError: SECRET", Some("PriceError")),
            (
                "Cannot start /home/me/python: no (os error 11)",
                Some("os error 11"),
            ),
            ("SECRET Error\n/home/me", None),
            ("", None),
        ] {
            assert_eq!(type_of_error(text).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn one_run_answers_for_every_shorter_list() {
        let ids = |text: &str| -> Vec<String> { text.chars().map(String::from).collect() };
        let orders = [(ids("abcd"), 2), (ids("xy"), 2)];
        for (tests, answer) in [
            ("a", Some(true)),
            ("ab", Some(true)),
            ("abc", Some(false)),
            ("abcd", Some(false)),
            ("abcz", Some(false)),
            ("abd", None),
            ("b", None),
            ("ac", None),
            ("xy", Some(true)),
            ("xyz", None),
        ] {
            assert_eq!(known_order(&orders, &ids(tests)), answer, "{tests}");
        }
    }
}
