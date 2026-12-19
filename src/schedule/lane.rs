//! Runs jobs: one pytest session at a time, with a limit on everything that can take long.

use super::signals::{Judge, Verdict};
use super::trial::{self, Ended, KnownTest};
use super::warm::{Plan, why};
use super::{Context, Failure};
use crate::limits::{Process, Slot, Starved, Waiting, Watch};
use crate::python::instrument::Instrumented;
use crate::python::session::{
    Job, JobEnd, LEFT_FILES, Pending, Session, SessionError, Signal, Warm, WarmStart, unusable,
};
use crate::sandbox::{CopyStates, PutBackError, Sandbox};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Why something was stopped before its own limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Halt {
    /// The time of the whole audit is up.
    Deadline,
    /// There was not enough memory for it.
    Memory,
    /// The audit cannot go on.
    Failed(Failure),
}

/// What every part of the schedule needs.
pub struct Env<'a> {
    pub ctx: &'a Context<'a>,
    pub stop: CancellationToken,
    /// Milliseconds at the end that are kept for `confirm`.
    kept_free: AtomicU64,
    pub watch: Watch<'a>,
    /// What could not be ended when a session was closed.
    left: Mutex<Vec<Process>>,
    /// Whether sessions for mutants that work while loading are forked.
    pub warm: Plan,
}

impl<'a> Env<'a> {
    pub fn new(ctx: &'a Context<'a>, stop: CancellationToken) -> Env<'a> {
        Env {
            ctx,
            stop,
            kept_free: AtomicU64::new(0),
            watch: Watch::new(ctx.machine),
            left: Mutex::default(),
            warm: Plan::default(),
        }
    }

    /// From now on the time is up this long before the deadline.
    pub fn keep_free(&self, time: Duration) {
        let millis = u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        self.kept_free.store(millis, Ordering::Relaxed);
    }

    /// The time until the deadline, without what is kept free.
    pub fn left(&self) -> Duration {
        self.ctx
            .deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(Duration::from_millis(
                self.kept_free.load(Ordering::Relaxed),
            ))
    }

    /// The failure when a process of the tests could not be ended.
    pub fn check_left(&self) -> Result<(), Failure> {
        let processes = self.left.lock().unwrap().clone();
        if processes.is_empty() {
            Ok(())
        } else {
            Err(Failure::StillRunning { processes })
        }
    }

    /// Runs `work`, which must end soon after its token is cancelled. `Run::halt` tells when
    /// that was not at its own limit. `session` is the one it runs in, if there is one.
    async fn limited<T>(
        &self,
        limit: Duration,
        session: Option<&Session>,
        work: impl AsyncFnOnce(CancellationToken, &Slot<'_>) -> T,
    ) -> Result<Run<T>, Halt> {
        let cancelled = || Halt::Failed(Failure::Cancelled);
        if self.stop.is_cancelled() {
            return Err(cancelled());
        }
        if self.left().is_zero() {
            return Err(Halt::Deadline);
        }
        let token = self.stop.child_token();
        let pytest = session.map(Session::pytest);
        let waiting = session.map_or_else(Waiting::default, |s| s.waiting().clone());
        let slot = self.watch.enter(pytest, waiting, token.clone());
        let mut halt = None;
        let result = {
            let work = work(token.clone(), &slot);
            tokio::pin!(work);
            tokio::select! {
                biased;
                result = &mut work => result,
                at_end = self.time_up(limit, &slot) => {
                    halt = at_end;
                    token.cancel();
                    work.await
                }
            }
        };
        if self.stop.is_cancelled() {
            halt = Some(cancelled());
        } else if slot.stopped() {
            halt = Some(Halt::Memory);
        }
        Ok(Run {
            result,
            halt,
            others_ran: slot.others_ran(),
        })
    }

    /// Waits for `limit` or the deadline. What is kept free can grow while other workers go
    /// on, so it looks again now and then. Time in which other programs kept the work from
    /// running does not count for `limit`: a mutant that is slow only because of them would be
    /// taken for one that never ends, and so a weak spot for one that the tests notice.
    async fn time_up(&self, limit: Duration, slot: &Slot<'_>) -> Option<Halt> {
        let began = Instant::now();
        let mut starved = Starved::new(&slot.pids());
        loop {
            let limit = limit + starved.so_far(&slot.pids());
            let (rest, left) = (limit.saturating_sub(began.elapsed()), self.left());
            if left.is_zero() {
                return Some(Halt::Deadline);
            }
            if rest.is_zero() {
                return None;
            }
            tokio::time::sleep(rest.min(left).min(Duration::from_millis(250))).await;
        }
    }
}

/// What came of `Env::limited`.
struct Run<T> {
    result: T,
    /// Why it was stopped, `None` also when that was at its own limit.
    halt: Option<Halt>,
    others_ran: bool,
}

/// How starting a session went.
pub enum Start {
    Ready,
    /// The project could not be loaded, or ended the process, with `signal` if that was one.
    /// `places` as in `SessionError`, empty when pytest did not say.
    Broken {
        text: String,
        places: Vec<String>,
        signal: Option<Signal>,
    },
    /// As `Ended::Stopped`.
    Stopped(Signal),
    TimedOut,
    /// Not the fault of the project.
    Failed(String),
}

/// How opening a session for a group of files went.
pub enum Open {
    /// With the files that were skipped because they cannot be loaded.
    Ready {
        skipped: Vec<PathBuf>,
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
    /// 0 for the one that the audit begins with.
    number: usize,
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
    /// How long it took to load `files` with nothing active.
    start_time: Duration,
    /// For lists of tests that ran in this order with nothing active, how many passed
    /// before the first that did not.
    orders: Vec<(Vec<String>, usize)>,
    under_load: UnderLoad,
}

/// What happened in a lane while others were busy as well, since `Lane::begin`.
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
    /// No other lane may have a session open in the same sandbox.
    pub fn new(env: &'a Env<'a>, sandbox: &'a Sandbox, source: &'a Instrumented) -> Lane<'a> {
        Lane {
            number: 0,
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
            start_time: Duration::ZERO,
            orders: Vec::new(),
            under_load: UnderLoad::default(),
        }
    }

    /// A lane for the same tests in another sandbox. `source` was made for that one.
    pub fn another(
        &self,
        number: usize,
        sandbox: &'a Sandbox,
        source: &'a Instrumented,
    ) -> Lane<'a> {
        Lane {
            number,
            files: self.files.clone(),
            tests: self.tests.clone(),
            start_time: self.start_time,
            orders: self.orders.clone(),
            ..Lane::new(self.env, sandbox, source)
        }
    }

    /// A mutant is tested from here on.
    pub fn begin(&mut self) {
        self.under_load = UnderLoad::default();
    }

    pub fn under_load(&self) -> UnderLoad {
        self.under_load
    }

    /// What the open session and the waiting process use while they wait.
    pub fn memory(&self) -> u64 {
        let session = (self.session.as_ref()).map_or(0, |opened| opened.session.waiting().memory());
        session + self.warm.as_ref().map_or(0, |warm| warm.memory)
    }

    pub fn number(&self) -> usize {
        self.number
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
            self.env.warm.count_session(self.number);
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
                text,
                places,
                signal: None,
            },
            Err(error @ SessionError::Ended { signal, .. }) => Start::Broken {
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
    /// `skip_broken` it tries again without the files pytest names as broken. Unless it is
    /// `Ready`, the lane keeps the files it had.
    pub async fn open(
        &mut self,
        files: &[PathBuf],
        limit: Duration,
        skip_broken: bool,
    ) -> Result<Open, Halt> {
        let began = Instant::now();
        let mut kept = files.to_vec();
        let mut skipped = Vec::new();
        loop {
            let limit = limit.saturating_sub(began.elapsed());
            let (start, took) = self.start(&kept, 0, limit, false, &mut 1).await?;
            let (text, places, signal) = match start {
                Start::Ready => {
                    if let Some(opened) = &self.session {
                        self.tests = opened.session.tests().to_vec();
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
                } => (text, places, signal),
            };
            let is_broken = |file: &PathBuf| {
                let path = self.in_sandbox(file);
                places.iter().any(|at| path.starts_with(self.file_of(at)))
            };
            let (broken, rest): (Vec<_>, Vec<_>) = kept.into_iter().partition(is_broken);
            // Without any file pytest would choose for itself.
            if !skip_broken || broken.is_empty() || rest.is_empty() {
                return Ok(Open::Broken {
                    text,
                    places,
                    signal,
                });
            }
            skipped.extend(broken);
            kept = rest;
        }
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
        let forked = self.has_warm().await?;
        Ok(self
            .start(&files, mutant, limit, forked, reruns_left)
            .await?
            .0)
    }

    /// As `start_own`, forked from the waiting process of this lane, which must be there.
    pub async fn start_forked(&mut self, mutant: u32) -> Result<Start, Halt> {
        let files = self.files.clone();
        let limit = self.start_limit();
        Ok(self.start(&files, mutant, limit, true, &mut 1).await?.0)
    }

    /// Whether this lane has a waiting process to fork from. Only once the check has
    /// passed, and without waiting for one that still imports: then this session starts anew.
    async fn has_warm(&mut self) -> Result<bool, Halt> {
        if self.env.warm.is_on() {
            return self.ready_warm(false).await;
        }
        if !self.env.warm.is_wanted() {
            self.close_warm().await;
        }
        Ok(false)
    }

    /// Starts the waiting process of this lane in the background, from what the shared
    /// session that is open imported: the files of each lane are in a sandbox of its own.
    /// Only while the audit wants them, and once.
    pub fn spawn_warm(&mut self) {
        if !self.env.warm.is_wanted() || self.warm_started {
            return;
        }
        let Some(modules) = self.imported_modules() else {
            return;
        };
        self.warm_started = true;
        let left_out = self.env.warm.left_out();
        let (project, sandbox, source) = (self.env.ctx.project, self.sandbox, self.source);
        let Ok(pending) = Warm::spawn(project, sandbox, source, (&modules, &left_out)) else {
            return;
        };
        // Its own token: the watch cancels it when it stops the import, and `ready` sees that.
        let token = self.env.stop.child_token();
        let slot = self.env.watch.enter_for_memory(token, pending.importing());
        slot.set_pytest(pending.pid());
        self.pending = Some((pending, slot));
    }

    /// Whether the waiting process of this lane can be used, once it has said so. With
    /// `wait`, waits for its imports; without, only takes an answer that is there. When it
    /// cannot be used, the audit goes on without them.
    pub async fn ready_warm(&mut self, wait: bool) -> Result<bool, Halt> {
        if self.warm.is_some() {
            return Ok(true);
        }
        let Some((pending, slot)) = self.pending.as_mut() else {
            return Ok(false);
        };
        let stopped = slot.stopped();
        if !wait && !stopped && !pending.has_answered() {
            return Ok(false);
        }
        let Some((pending, slot)) = self.pending.take() else {
            return Ok(false);
        };
        if stopped {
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
                let same = (self.env.warm).note_ready(&self.files, warm.modules, &warm.left_out);
                self.warm = Some(warm);
                if !same {
                    self.env.warm.turn_off(Some(why::OTHER_LANE));
                    self.close_warm().await;
                }
                Ok(same)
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
        let Some(opened) = &self.session else {
            return Ok(Ended::Failed { signal: None });
        };
        let active = job.active;
        let run = self
            .env
            .limited(limit, Some(&opened.session), async |token, _| {
                opened.session.run(job, token).await
            })
            .await?;
        self.under_load.others_ran |= run.others_ran;
        if run.halt == Some(Halt::Memory) {
            // The job was killed, and any other result comes from that.
            return Err(Halt::Memory);
        }
        Ok(match run.result {
            JobEnd::Done(result) => {
                if active == 0 {
                    self.env.watch.note_peak(result.peak_bytes);
                }
                Ended::Done(result)
            }
            JobEnd::Died { at, .. } => Ended::Died(at),
            JobEnd::Failed { .. } => {
                let signal = match &mut self.session {
                    Some(opened) if opened.session.ended() => opened.session.stopped_by().await,
                    _ => None,
                };
                if signal == Some(Signal::Unknown) {
                    // The waiting process is gone or does not react.
                    self.env.warm.turn_off(Some(why::NOT_FORKED));
                    self.close_warm().await;
                }
                Ended::Failed { signal }
            }
            JobEnd::Stopped { at } => match run.halt {
                Some(halt) => return Err(halt),
                None => Ended::TimedOut(at),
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
        self.orders.push((ids.to_vec(), good));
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
                self.env.left.lock().unwrap().extend(processes);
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
            self.env.left.lock().unwrap().extend(processes);
        }
    }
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
