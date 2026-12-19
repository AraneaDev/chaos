//! One copy of the project with the session that is open in it. Runs jobs one after the other,
//! each with the files of the project as they were, and with a limit on all that can take long.

use super::Work;
use crate::limits::{Slot, Waiting};
use crate::sandbox::{CopyStates, PutBackError, Sandbox};
use crate::schedule::Failure;
use crate::schedule::bounds::{Halt, Run};
use crate::typescript::instrument::Instrumented;
use crate::typescript::session::{
    FirstRun, JobEnd, Options, Session, SessionError, TestId, TestResult, signal_of,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// A session has limits of its own, so this only keeps the sums finite.
const NO_LIMIT: Duration = Duration::from_secs(2 * 86_400);
/// How long Node may take to load the config, next to what it took before.
const START_TIME: Duration = Duration::from_secs(10);
/// The most that one test file gets to show that it uses the audited file.
const EXTRA_TIME: Duration = Duration::from_secs(120);

pub struct Lane<'a> {
    /// 0 for the one that the audit begins with.
    number: usize,
    work: &'a Work<'a>,
    sandbox: &'a Sandbox,
    open: Option<Opened>,
    /// A session that was started while another one ran tests.
    ahead: Option<(Session, Waiting)>,
    /// With a global setup the files are taken as they are after the first run: what the setup
    /// has made has to stay, since a session only makes it when it is not there.
    keeps_setup: bool,
    /// The longest it took to start a session.
    start_time: Duration,
    /// What the waiting session uses.
    memory: u64,
    /// Others were busy at the same time.
    pub others_ran: bool,
}

struct Opened {
    session: Session,
    /// The mutant that it was started with, 0 for none.
    active: u32,
    waiting: Waiting,
    /// It has run tests.
    used: bool,
    /// Test files that it has run before, so that what they load is compiled.
    compiled: HashSet<PathBuf>,
}

/// In which session a job has to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Where {
    /// In the one that is open.
    Open,
    /// In one that has run nothing.
    New,
    /// The same, and nothing that anything has left in the copy is there.
    Untouched,
}

/// A run of chosen tests.
#[derive(Clone, Copy)]
pub struct Job<'a> {
    pub mutant: Option<u32>,
    pub tests: &'a [TestId],
    pub limit: Duration,
    pub place: Where,
    /// Whether the session has to be started with the mutant on.
    pub from_start: bool,
    /// Whether the next job needs a new session too, which can start meanwhile.
    pub more: bool,
}

pub struct Ran {
    pub end: JobEnd,
    pub took: Duration,
    /// The signal that stopped it, when that came from outside and did so twice. Then `end` says
    /// nothing about a mutant or about the tests.
    pub stopped_by: Option<i32>,
}

impl Ran {
    fn new(end: JobEnd, took: Duration) -> Ran {
        Ran {
            end,
            took,
            stopped_by: None,
        }
    }
}

/// What came of starting a session.
enum Start {
    Ready,
    /// The project does not load.
    Broken(SessionError),
    TimedOut,
}

impl<'a> Lane<'a> {
    pub fn new(work: &'a Work<'a>, number: usize, sandbox: &'a Sandbox) -> Lane<'a> {
        Lane {
            number,
            work,
            sandbox,
            open: None,
            ahead: None,
            keeps_setup: false,
            start_time: Duration::ZERO,
            memory: 0,
            others_ran: false,
        }
    }

    pub fn number(&self) -> usize {
        self.number
    }

    pub fn memory(&self) -> u64 {
        self.memory
    }

    /// Runs the test files without a mutant, for at most `limit`. `None` for those that load
    /// the audited file, and `source` is what that file is. `part` is as in
    /// `Session::first_part`. The inner error is what the runner
    /// says is wrong, and `None` in there means that it took too long.
    pub async fn first_run(
        &mut self,
        files: Option<&[PathBuf]>,
        part: (usize, usize),
        source: &Instrumented,
        limit: Duration,
    ) -> Result<Result<FirstRun, Option<SessionError>>, Halt> {
        let began = Instant::now();
        self.close().await;
        self.copy_states(CopyStates::put_back_copied).await?;
        self.keeps_setup = false;
        match self.start(0, source, limit).await? {
            Start::Ready => {}
            Start::Broken(error) => return Ok(Err(Some(error))),
            Start::TimedOut => return Ok(Err(None)),
        }
        self.copy_states(CopyStates::note_loaded).await?;
        let Some(open) = &mut self.open else {
            return Ok(Err(None));
        };
        // Files of which only running them tells whether they matter may not use up the audit.
        open.session
            .limit_extra_files((self.work.bounds.left() / 4).min(EXTRA_TIME));
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        let left = limit.saturating_sub(began.elapsed());
        let has_setup = (self.work.bounds)
            .limited(left, waits.clone(), async |token, _| {
                open.session.set_up(&token).await
            })
            .await?;
        open.used = true;
        if let Some(halt) = has_setup.halt {
            self.close().await;
            return Err(halt);
        }
        match has_setup.result {
            // What the tests make after this does not stay.
            Ok(true) => self.keep_setup().await?,
            Ok(false) => {}
            Err(error) => {
                self.close().await;
                return Ok(Err(match left_running(error)? {
                    SessionError::Stopped { .. } => None,
                    error => Some(error),
                }));
            }
        }
        let Some(open) = &mut self.open else {
            return Ok(Err(None));
        };
        let limit = limit.saturating_sub(began.elapsed());
        let run = (self.work.bounds)
            .limited(limit, waits, async |token, slot| {
                let peak = || slot.take_most_used();
                open.session
                    .first_part_with(files, part, &token, &peak)
                    .await
            })
            .await?;
        if let Some(halt) = run.halt {
            self.close().await;
            return Err(halt);
        }
        match run.result {
            Ok(first) => {
                open.compiled = first.files.iter().map(|f| f.file.clone()).collect();
                // A program that the config has started can come with the first file.
                open.waiting = look(&open.session).await;
                self.memory = open.waiting.memory();
                // Without what only the files needed that will not run again.
                self.work.bounds.watch.note_peak(first.peak);
                Ok(Ok(first))
            }
            Err(error) => {
                self.close().await;
                Ok(Err(match left_running(error)? {
                    SessionError::Stopped { .. } => None,
                    error => Some(error),
                }))
            }
        }
    }

    /// Tells the open session what the whole first run gave, when it has run a part of it.
    pub fn know_first(&mut self) {
        if let Some(open) = &mut self.open {
            open.session.know(self.work.first());
        }
    }

    /// From now on the files go back to how they are now.
    async fn keep_setup(&mut self) -> Result<(), Halt> {
        self.copy_states(CopyStates::note_loaded).await?;
        self.keeps_setup = true;
        Ok(())
    }

    /// Runs a job. The session it needs is started when it is not there.
    ///
    /// A mutant can stop its process with a signal, but so can a machine that is short of
    /// memory, and then that says nothing. The same job in a new session ends the same way if
    /// the mutant does it, and if not, only the second run counts. When that is stopped in
    /// another way, `Ran::stopped_by` says so.
    pub async fn run(&mut self, mut job: Job<'_>) -> Result<Ran, Halt> {
        let ran = self.run_to_failure(job).await?;
        if ran.end.signal().is_none() {
            return Ok(ran);
        }
        if job.place == Where::Open {
            job.place = Where::New;
            job.limit += self.work.first_took();
        }
        let mut again = self.run_to_failure(job).await?;
        let is_disturbed = &self.work.is_disturbed;
        // Once something is known to stop processes, also the same end twice can be its work.
        let by_mutant = job.mutant.is_some()
            && !is_disturbed.load(Ordering::Relaxed)
            && is_same_death(&ran.end, &again.end);
        if !by_mutant {
            is_disturbed.store(true, Ordering::Relaxed);
            again.stopped_by = again.end.signal();
        }
        Ok(again)
    }

    /// Runs a job up to its first failure, and as a whole when nobody knows what that was.
    async fn run_to_failure(&mut self, job: Job<'_>) -> Result<Ran, Halt> {
        let ran = self.run_once(job, true).await?;
        if ran.end == JobEnd::Cut {
            return self.run_once(job, false).await;
        }
        Ok(ran)
    }

    async fn run_once(&mut self, job: Job<'_>, stops_at_first: bool) -> Result<Ran, Halt> {
        let active = job.mutant.filter(|_| job.from_start).unwrap_or(0);
        let start = self.open_for(active, job.place).await?;
        match start {
            Start::Ready => {}
            // With a mutant that the config loads this is what the mutant does.
            Start::Broken(
                ref error @ (SessionError::Load(_)
                | SessionError::Ended { .. }
                | SessionError::Run(_)),
            ) if active != 0 => {
                let status = match error {
                    SessionError::Ended { status, .. } if signal_of(status).is_some() => {
                        status.clone()
                    }
                    _ => "the config does not load".to_string(),
                };
                // It was on from the start, so it can have done that.
                let (finished, met) = (Vec::new(), true);
                let end = JobEnd::Died {
                    status,
                    finished,
                    met,
                };
                return Ok(Ran::new(end, Duration::ZERO));
            }
            Start::TimedOut if active != 0 => {
                let finished = Vec::new();
                let end = JobEnd::TimedOut { finished };
                return Ok(Ran::new(end, Duration::ZERO));
            }
            Start::Broken(error) => return Ok(failed(error.to_string())),
            Start::TimedOut => return Ok(failed("Node took too long to start".to_string())),
        }
        let Some(open) = &mut self.open else {
            return Ok(failed("there is no session".to_string()));
        };
        open.session.stop_at_first(stops_at_first);
        if self.work.first().global_setup {
            open.session.only_one();
        }
        let files: HashSet<&PathBuf> = job.tests.iter().map(|id| &id.file).collect();
        let is_compiled = files.iter().all(|file| open.compiled.contains(*file));
        // In a new session everything has to be compiled each time, so the limit counts on it.
        let limit = if is_compiled || job.place != Where::Open {
            job.limit
        } else {
            // The first run had to read and compile everything too.
            job.limit + self.work.first_took()
        };
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        let running = async {
            let began = Instant::now();
            let run = (self.work.bounds)
                .limited(NO_LIMIT, waits, async |token, _| {
                    open.session.run(job.mutant, job.tests, limit, &token).await
                })
                .await;
            (run, began.elapsed())
        };
        let ahead = async {
            if job.more && job.place == Where::New && self.ahead.is_none() {
                let source = self.work.ctx.instrumented;
                start_session(self.work, self.sandbox, (self.number, 0), source, NO_LIMIT)
                    .await
                    .ok()
            } else {
                None
            }
        };
        let ((run, took), ahead) = tokio::join!(running, ahead);
        if let Some(Run {
            result: Ok(started),
            halt: None,
            ..
        }) = ahead
        {
            self.ahead = Some(started);
        }
        let run = run?;
        open.used = true;
        self.others_ran |= run.others_ran;
        if let Some(halt) = run.halt {
            self.close().await;
            return Err(halt);
        }
        match &run.result {
            JobEnd::Done(_) | JobEnd::Undecided(_) => {
                open.compiled.extend(files.into_iter().cloned());
                if job.mutant.is_none() {
                    self.work.bounds.watch.note_peak(run.used);
                }
            }
            JobEnd::Cut => {}
            _ => self.close_open().await,
        }
        Ok(Ran::new(run.result, took))
    }

    /// Makes sure that the right session is open, and the files are as they should be.
    async fn open_for(&mut self, active: u32, place: Where) -> Result<Start, Halt> {
        if let Some(open) = &self.open {
            let fits = match place {
                Where::Open => true,
                Where::New => !open.used,
                Where::Untouched => false,
            };
            if fits && open.active == active && open.session.node().is_some() {
                self.copy_states(CopyStates::put_back_loaded).await?;
                return Ok(Start::Ready);
            }
        }
        self.close_open().await;
        if place == Where::Untouched || !self.keeps_setup {
            // Nothing may start while the files change.
            self.close().await;
            self.copy_states(CopyStates::put_back_copied).await?;
        } else {
            self.copy_states(CopyStates::put_back_loaded).await?;
        }
        if let Some((mut session, waiting)) = self.ahead.take() {
            if active == 0 && session.node().is_some() {
                session.know(self.work.first());
                self.open = Some(Opened::new(session, waiting, 0));
                return Ok(Start::Ready);
            }
            end(self.work, session).await;
        }
        let limit = START_TIME + 3 * self.start_time;
        let start = self
            .start(active, self.work.ctx.instrumented, limit)
            .await?;
        if matches!(start, Start::Ready) {
            if let Some(open) = &mut self.open {
                open.session.know(self.work.first());
            }
            if !self.keeps_setup {
                self.copy_states(CopyStates::note_loaded).await?;
            } else if place == Where::Untouched {
                // The state after the first run is gone with what was put back.
                self.keeps_setup = false;
                self.copy_states(CopyStates::note_loaded).await?;
            }
        }
        Ok(start)
    }

    async fn start(
        &mut self,
        active: u32,
        source: &Instrumented,
        limit: Duration,
    ) -> Result<Start, Halt> {
        let began = Instant::now();
        let run = start_session(
            self.work,
            self.sandbox,
            (self.number, active),
            source,
            limit,
        )
        .await?;
        self.others_ran |= run.others_ran;
        self.work.bounds.check_left().map_err(Halt::Failed)?;
        match run.result {
            _ if run.halt.is_some() => Err(run.halt.unwrap_or(Halt::Deadline)),
            Ok((session, waiting)) => {
                self.start_time = self.start_time.max(began.elapsed());
                self.memory = waiting.memory();
                self.open = Some(Opened::new(session, waiting, active));
                Ok(Start::Ready)
            }
            Err(error) => Ok(match left_running(error)? {
                SessionError::Stopped { .. } => Start::TimedOut,
                error => Start::Broken(error),
            }),
        }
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

    async fn close_open(&mut self) {
        if let Some(open) = self.open.take() {
            end(self.work, open.session).await;
        }
    }

    /// Ends every session. The lane can be used again.
    pub async fn close(&mut self) {
        self.close_open().await;
        if let Some((session, _)) = self.ahead.take() {
            end(self.work, session).await;
        }
    }
}

impl Opened {
    fn new(session: Session, waiting: Waiting, active: u32) -> Opened {
        Opened {
            session,
            active,
            waiting,
            used: false,
            compiled: HashSet::new(),
        }
    }
}

fn failed(reason: String) -> Ran {
    Ran::new(JobEnd::Failed { reason }, Duration::ZERO)
}

/// Whether two runs with a mutant were stopped by the same signal at the same point, after the
/// mutant was reached. That is what it looks like when the mutant does it.
fn is_same_death(one: &JobEnd, other: &JobEnd) -> bool {
    let tests = |finished: &[TestResult]| -> Vec<_> {
        let tests = finished.iter();
        tests.map(|test| (test.id.clone(), test.state)).collect()
    };
    match (one, other) {
        (
            JobEnd::Died {
                finished,
                met: true,
                ..
            },
            JobEnd::Died {
                finished: others,
                met: true,
                ..
            },
        ) => one.signal() == other.signal() && tests(finished) == tests(others),
        _ => false,
    }
}

async fn start_session(
    work: &Work<'_>,
    sandbox: &Sandbox,
    (number, active): (usize, u32),
    source: &Instrumented,
    limit: Duration,
) -> Result<Run<Result<(Session, Waiting), SessionError>>, Halt> {
    let options = Options {
        worker: number,
        active_from_start: active,
    };
    let ctx = work.ctx;
    (work.bounds)
        .limited(limit, None, async |token, slot: &Slot<'_>| {
            let started = |id| slot.set_pytest(id);
            let (project, runner) = (ctx.project, ctx.runner);
            let session =
                Session::start_and_tell(project, runner, sandbox, source, options, &token, started)
                    .await?;
            let waiting = look(&session).await;
            Ok((session, waiting))
        })
        .await
}

/// What a session uses while it waits.
async fn look(session: &Session) -> Waiting {
    let Some(id) = session.node() else {
        return Waiting::default();
    };
    let look = tokio::task::spawn_blocking(move || Waiting::look(id));
    look.await.unwrap_or_default()
}

/// Ends a session. Only a project with a global setup has something to clean up, which is not
/// waited for when the audit is cancelled.
async fn end(work: &Work<'_>, session: Session) {
    if !work.bounds.stop.is_cancelled()
        && let Err(SessionError::StillRunning { processes }) = session.close().await
    {
        work.bounds.note_left(processes);
    }
}

/// A process that cannot be ended stops the audit.
fn left_running(error: SessionError) -> Result<SessionError, Halt> {
    match error {
        SessionError::StillRunning { processes } => {
            Err(Halt::Failed(Failure::StillRunning { processes }))
        }
        error => Ok(error),
    }
}
