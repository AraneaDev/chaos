//! One copy of the project with the session that is open in it. Runs jobs one after the other,
//! each with the files of the project as they were, and with a limit on all that can take long.

use super::Work;
use crate::limits::{Slot, Waiting};
use crate::process::Signal;
use crate::sandbox::{CopyStates, PutBackError, Sandbox};
use crate::schedule::Failure;
use crate::schedule::bounds::{Halt, Run};
use crate::schedule::signals::{Judge, Verdict, short_of};
use crate::typescript::instrument::Instrumented;
use crate::typescript::session::{
    EXTRA_TIME, FirstRun, JobEnd, Options, Session, SessionError, State, TestFiles, TestId,
    signal_of,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

/// A session has limits of its own, so this only keeps the sums finite.
const NO_LIMIT: Duration = Duration::from_secs(2 * 86_400);
/// How long Node may take to load the config, next to what it took before.
const START_TIME: Duration = Duration::from_secs(10);

pub struct Lane<'a> {
    work: &'a Work<'a>,
    sandbox: &'a Sandbox,
    open: Option<Opened>,
    /// A session that was started while another one ran tests.
    ahead: Option<(Session, Waiting)>,
    /// With a global setup the files are taken as they are after that: what it has made has to
    /// stay, since a session only makes it when it is not there. This is the number of the setup,
    /// and 0 when the copy is put back to how the project was copied.
    setup: u32,
    setups: u32,
    /// The longest it took to start a session.
    start_time: Duration,
    /// `lists` has opened the session, and the first run can go on in it.
    begun: Begun,
    /// A first run has put a program in the background, which another session only has after it
    /// has run the tests too.
    starts_late: bool,
}

struct Opened {
    session: Session,
    /// The mutant that it was started with, 0 for none.
    active: u32,
    waiting: Waiting,
    /// It has run tests.
    used: bool,
    /// The first thing it ran was without a mutant and with every test, so what the project puts
    /// in the background is there and stays.
    is_warm: bool,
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
    /// How often it can run again after a signal, for all jobs of its mutant together. Without
    /// a mutant that is once for each job.
    pub reruns_left: Option<&'a AtomicUsize>,
}

pub struct Ran {
    pub end: JobEnd,
    pub took: Duration,
    /// The signal that stopped it, when it could not run again. Then `end` says nothing about a
    /// mutant or about the tests.
    pub stopped_by: Option<Signal>,
    lost: Lost,
}

/// Whether a session that had its mutant on from the start ended or hung, and nothing said why.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lost {
    No,
    /// While it started.
    Start,
    /// In its first job, before a test had ended. jest runs the global setup there.
    Job,
}

impl Ran {
    fn new(end: JobEnd, took: Duration) -> Ran {
        Ran {
            end,
            took,
            stopped_by: None,
            lost: Lost::No,
        }
    }

    fn lost_start(end: JobEnd) -> Ran {
        Ran {
            lost: Lost::Start,
            ..Ran::new(end, Duration::ZERO)
        }
    }
}

/// How far the open session is with a first run that has not started.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Begun {
    No,
    /// It has the copy as the project was copied.
    Loaded,
    /// The global setup has run too.
    SetUp,
}

/// What came of starting a session.
enum Start {
    Ready,
    /// The project does not load.
    Broken(SessionError),
    TimedOut,
}

impl<'a> Lane<'a> {
    pub fn new(work: &'a Work<'a>, sandbox: &'a Sandbox) -> Lane<'a> {
        Lane {
            work,
            sandbox,
            open: None,
            ahead: None,
            setup: 0,
            setups: 0,
            start_time: Duration::ZERO,
            begun: Begun::No,
            starts_late: false,
        }
    }

    /// Opens a session for a first run, in the copy as the project was copied. The inner error is
    /// as in `first_run`.
    async fn begin(
        &mut self,
        source: &Instrumented,
        limit: Duration,
    ) -> Result<Result<(), Option<SessionError>>, Halt> {
        self.close().await;
        self.copy_states(CopyStates::put_back_copied).await?;
        self.setup = 0;
        match self.start(0, source, limit).await? {
            Start::Ready => {}
            Start::Broken(error) => return Ok(Err(Some(error))),
            Start::TimedOut => return Ok(Err(None)),
        }
        self.copy_states(CopyStates::note_loaded).await?;
        Ok(Ok(()))
    }

    /// Whether the config lists projects and `package`, a folder in the copy, is in one of them.
    /// When it is, the next first run goes on in the same session, so that has to be with the
    /// same `source`. The inner error is as in `first_run`.
    pub async fn lists(
        &mut self,
        package: &Path,
        source: &Instrumented,
        limit: Duration,
    ) -> Result<Result<bool, Option<SessionError>>, Halt> {
        let began = Instant::now();
        if let Err(why) = self.begin(source, limit).await? {
            return Ok(Err(why));
        }
        let Some(open) = &mut self.open else {
            return Ok(Err(None));
        };
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        let left = limit.saturating_sub(began.elapsed());
        let run = (self.work.bounds)
            .limited(left, waits, async |token, _| {
                open.session.lists(package, &token).await
            })
            .await?;
        if let Some(halt) = run.halt {
            self.close().await;
            return Err(halt);
        }
        match run.result {
            Ok(lists) => {
                if lists {
                    self.begun = Begun::Loaded;
                }
                Ok(Ok(lists))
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

    /// Opens a session for the next first run, with the same `source`, and does the global setup
    /// in it. The inner error is as in `first_run`. A setup that throws is none yet, since the run
    /// tells about that.
    pub async fn set_up(
        &mut self,
        source: &Instrumented,
        limit: Duration,
    ) -> Result<Result<(), Option<SessionError>>, Halt> {
        let began = Instant::now();
        if std::mem::replace(&mut self.begun, Begun::No) == Begun::No
            && let Err(why) = self.begin(source, limit).await?
        {
            return Ok(Err(why));
        }
        let Some(open) = &mut self.open else {
            return Ok(Err(None));
        };
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        let left = limit.saturating_sub(began.elapsed());
        let has_setup = (self.work.bounds)
            .limited(left, waits, async |token, _| {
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
        self.begun = Begun::SetUp;
        Ok(Ok(()))
    }

    /// Leaves a session open in which mutants can be on, after a first run of the file as it was.
    /// When that does not work out there is none, and the first job tries again.
    pub async fn open_again(&mut self, limit: Duration) -> Result<(), Failure> {
        let ready = self.set_up(self.work.ctx.instrumented, limit).await;
        // Only jobs come after this.
        self.begun = Begun::No;
        if let Some(open) = &mut self.open {
            open.used = self.setup != 0;
        }
        match ready {
            Ok(Ok(())) => Ok(()),
            Err(Halt::Failed(failure)) => Err(failure),
            Ok(Err(_)) | Err(Halt::Deadline | Halt::Memory) => {
                self.close().await;
                Ok(())
            }
        }
    }

    /// Runs the test files without a mutant, for at most `limit`. `None` for those that load
    /// the audited file, and `source` is what that file is. `list` keeps which these are, for when
    /// this runs again. The inner error is what the runner says is wrong, and `None` in there
    /// means that it took too long.
    pub async fn first_run(
        &mut self,
        files: Option<&[PathBuf]>,
        list: &OnceCell<TestFiles>,
        source: &Instrumented,
        limit: Duration,
    ) -> Result<Result<FirstRun, Option<SessionError>>, Halt> {
        let began = Instant::now();
        if self.begun != Begun::SetUp
            && let Err(why) = self.set_up(source, limit).await?
        {
            return Ok(Err(why));
        }
        self.begun = Begun::No;
        let Some(open) = &mut self.open else {
            return Ok(Err(None));
        };
        // Files of which only running them tells whether they matter may not use up the audit.
        open.session
            .limit_extra_files((self.work.bounds.left() / 4).min(EXTRA_TIME));
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        let limit = limit.saturating_sub(began.elapsed());
        let run = (self.work.bounds)
            .limited(limit, waits, async |token, slot| {
                let peak = || slot.take_most_used();
                let list = list
                    .get_or_try_init(|| open.session.list(files, &token))
                    .await?;
                open.session.first_run_of(list, &token, &peak).await
            })
            .await?;
        if let Some(halt) = run.halt {
            self.close().await;
            return Err(halt);
        }
        match run.result {
            Ok(mut first) => {
                // So that nothing depends on the switches of mutants that are not tested.
                first.keep_reached(&self.work.tested);
                open.is_warm = true;
                self.starts_late |= open.session.starts_late();
                open.compiled = first.files.iter().map(|f| f.file.clone()).collect();
                // A program that the config has started can come with the first file.
                open.waiting = look(&open.session).await;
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

    /// Runs every test that passed in `first` without the others, in the session that is open and
    /// without a mutant.
    pub async fn run_passed(&mut self, first: &FirstRun, limit: Duration) -> Result<JobEnd, Halt> {
        self.copy_states(CopyStates::put_back_loaded).await?;
        let passed = first
            .tests
            .iter()
            .filter(|test| test.state == State::Passed);
        let tests: Vec<TestId> = passed.map(|test| test.id.clone()).collect();
        let Some(open) = self.open.as_mut().filter(|_| !tests.is_empty()) else {
            let reason = "there is nothing to run".to_string();
            return Ok(JobEnd::Failed { reason });
        };
        open.session.know(first);
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        let run = (self.work.bounds)
            .limited(NO_LIMIT, waits, async |token, _| {
                open.session.run(None, &tests, limit, &token).await
            })
            .await?;
        open.used = true;
        match run.halt {
            Some(halt) => {
                self.close().await;
                Err(halt)
            }
            None => Ok(run.result),
        }
    }

    /// Tells the open session what the first run gave, which can be put together from two runs.
    pub fn know_first(&mut self) {
        if let Some(open) = &mut self.open {
            open.session.know(self.work.first());
        }
    }

    /// From now on the files go back to how they are now.
    async fn keep_setup(&mut self) -> Result<(), Halt> {
        self.copy_states(CopyStates::note_loaded).await?;
        self.setups += 1;
        self.setup = self.setups;
        Ok(())
    }

    /// Runs a job. The session it needs is started when it is not there.
    ///
    /// A signal that ends it, or the session while it starts, is judged as in `signals.rs`. What
    /// runs again does so in a new session. The end of a job counts as the work of the mutant
    /// only when that was reached, and without a mutant nothing is known when the tests are
    /// stopped twice: `Ran::stopped_by` says so.
    ///
    /// When its time is up before a test has ended and before the mutant was reached, something
    /// else can have kept the tests waiting, so that runs again once too. So does a session that
    /// ends or hangs while it starts with a mutant or before its first test has ended, and says nothing about it: only when one without
    /// the mutant starts right after it and the next one with it does the same, it is the mutant.
    pub async fn run(&mut self, mut job: Job<'_>) -> Result<Ran, Halt> {
        let mut judge = match job.reruns_left {
            Some(left) => Judge::of_a_mutant(left.load(Ordering::Relaxed)),
            None => Judge::of_one_step(),
        };
        let mut stops = Vec::new();
        let mut has_hung = job.mutant.is_none();
        let mut lost: Option<JobEnd> = None;
        let ran = loop {
            let mut ran = self.run_to_failure(job).await?;
            if let JobEnd::TimedOut {
                finished,
                met: false,
            } = &ran.end
                && finished.is_empty()
                && !has_hung
            {
                has_hung = true;
                self.in_new_session(&mut job);
                continue;
            }
            let signal = ran.end.signal();
            if ran.lost != Lost::No && signal.is_none() {
                match &lost {
                    None => {
                        let now = ran.lost;
                        lost = Some(ran.end);
                        if !self.works_without_mutant(job, now).await? {
                            break failed("no session works without the mutant either".to_string());
                        }
                        self.in_new_session(&mut job);
                        continue;
                    }
                    Some(first) if *first != ran.end => {
                        let text =
                            format!("a session went wrong in two ways: {first:?}, {:?}", ran.end);
                        break failed(text);
                    }
                    Some(_) => {}
                }
            }
            match judge.judge(signal) {
                Verdict::Stands => {
                    let is_met = matches!(ran.end, JobEnd::Died { met: true, .. });
                    if job.mutant.is_none() || !is_met {
                        ran.stopped_by = signal;
                    } else if signal.is_some() {
                        // The mutant did that, the time before this one too.
                        stops.pop();
                    }
                    break ran;
                }
                Verdict::NotMeasured { signal } => {
                    ran.stopped_by = Some(signal);
                    break ran;
                }
                Verdict::RunAgain => {
                    stops.extend(signal);
                    if ran.lost != Lost::No && !self.works_without_mutant(job, ran.lost).await? {
                        ran.stopped_by = signal;
                        break ran;
                    }
                    if let Some(left) = job.reruns_left {
                        left.store(*judge.reruns_left(), Ordering::Relaxed);
                    }
                    self.in_new_session(&mut job);
                }
            }
        };
        let mut all = self.work.stops.lock().unwrap();
        for signal in stops {
            match all.iter_mut().find(|(other, _)| *other == signal) {
                Some((_, count)) => *count += 1,
                None => all.push((signal, 1)),
            }
        }
        Ok(ran)
    }

    /// Whether a session without a mutant comes past the point where that of `job` was lost, now.
    async fn works_without_mutant(&mut self, job: Job<'_>, lost: Lost) -> Result<bool, Halt> {
        if lost == Lost::Start {
            return Ok(matches!(self.open_for(0, Where::New).await?, Start::Ready));
        }
        let mut job = Job {
            mutant: None,
            from_start: false,
            more: false,
            reruns_left: None,
            ..job
        };
        self.in_new_session(&mut job);
        let ran = self.run_to_failure(job).await?;
        Ok(matches!(ran.end, JobEnd::Done(_) | JobEnd::Undecided(_)))
    }

    /// There everything has to be compiled again, which takes longer.
    fn in_new_session(&self, job: &mut Job<'_>) {
        if job.place == Where::Open {
            job.place = Where::New;
            job.limit += self.work.first_took();
        }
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
            Start::Broken(SessionError::Ended { status, .. }) if signal_of(&status).is_some() => {
                // Only a mutant that was on from the start can have done that.
                let (finished, met) = (Vec::new(), active != 0);
                let end = JobEnd::Died {
                    status,
                    finished,
                    met,
                };
                return Ok(Ran {
                    lost: match active {
                        0 => Lost::No,
                        _ => Lost::Start,
                    },
                    ..Ran::new(end, Duration::ZERO)
                });
            }
            Start::Broken(SessionError::Ended { status, .. }) if active != 0 => {
                let (finished, met) = (Vec::new(), true);
                return Ok(Ran::lost_start(JobEnd::Died {
                    status,
                    finished,
                    met,
                }));
            }
            // With a mutant that the config loads this is what the mutant does, unless the machine
            // was short of something.
            Start::Broken(SessionError::Load(_, text) | SessionError::Run(_, text))
                if active != 0 =>
            {
                let status = "the config does not load".to_string();
                let (finished, met) = (Vec::new(), true);
                let end = JobEnd::Died {
                    status,
                    finished,
                    met,
                };
                return Ok(Ran {
                    lost: short_of(&text).map_or(Lost::No, |_| Lost::Start),
                    ..Ran::new(end, Duration::ZERO)
                });
            }
            Start::TimedOut if active != 0 => {
                let (finished, met) = (Vec::new(), true);
                return Ok(Ran::lost_start(JobEnd::TimedOut { finished, met }));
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
                start_session(self.work, self.sandbox, (0, self.setup), source, NO_LIMIT)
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
        let is_lost = match &run.result {
            JobEnd::Died { finished, met, .. } | JobEnd::TimedOut { finished, met } => {
                active != 0 && *met && finished.is_empty()
            }
            _ => false,
        };
        Ok(Ran {
            lost: if is_lost { Lost::Job } else { Lost::No },
            ..Ran::new(run.result, took)
        })
    }

    /// Makes sure that the right session is open, and the files are as they should be.
    async fn open_for(&mut self, active: u32, place: Where) -> Result<Start, Halt> {
        let start = self.open_cold(active, place).await?;
        let needs_all = place == Where::Open && active == 0 && self.starts_late;
        let is_warm = self.open.as_ref().is_none_or(|open| open.is_warm);
        if !needs_all || is_warm || !matches!(start, Start::Ready) {
            return Ok(start);
        }
        if self.warm_up().await? {
            self.copy_states(CopyStates::put_back_loaded).await?;
            return Ok(Start::Ready);
        }
        // Right for one job. The next one tries again.
        self.open_cold(active, Where::New).await
    }

    /// Runs all tests that pass, without a mutant, in the open session, which has run nothing. False
    /// when that did not work out, and then the session is closed.
    async fn warm_up(&mut self) -> Result<bool, Halt> {
        let Some(open) = &mut self.open else {
            return Ok(false);
        };
        let passed = (self.work.first().tests.iter()).filter(|test| test.state == State::Passed);
        let tests: Vec<TestId> = passed.map(|test| test.id.clone()).collect();
        let limit = START_TIME + 3 * self.work.first_took();
        let waits = open.session.node().map(|id| (id, open.waiting.clone()));
        open.used = true;
        let run = (self.work.bounds)
            .limited(NO_LIMIT, waits, async |token, _| {
                open.session.warm_up(&tests, limit, &token).await
            })
            .await?;
        if let Some(halt) = run.halt {
            self.close().await;
            return Err(halt);
        }
        if !matches!(run.result, JobEnd::Done(_) | JobEnd::Undecided(_)) {
            self.close_open().await;
            return Ok(false);
        }
        open.is_warm = true;
        open.compiled
            .extend(tests.into_iter().map(|test| test.file));
        self.work.bounds.watch.note_peak(run.used);
        Ok(true)
    }

    /// As `open_for`. What the project puts in the background while tests run can be missing.
    async fn open_cold(&mut self, active: u32, place: Where) -> Result<Start, Halt> {
        if let Some(open) = &self.open {
            let fits = match place {
                // One that has run a mutant can not find out any more what the project starts.
                Where::Open => open.is_warm || !open.used || !self.starts_late || active != 0,
                Where::New => !open.used,
                Where::Untouched => false,
            };
            if fits && open.active == active && open.session.node().is_some() {
                self.copy_states(CopyStates::put_back_loaded).await?;
                return Ok(Start::Ready);
            }
        }
        self.close_open().await;
        if place == Where::Untouched || self.setup == 0 {
            // Nothing may start while the files change.
            self.close().await;
            self.copy_states(CopyStates::put_back_copied).await?;
            self.setup = 0;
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
            if self.setup == 0 {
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
        let run =
            start_session(self.work, self.sandbox, (active, self.setup), source, limit).await?;
        self.work.bounds.check_left().map_err(Halt::Failed)?;
        match run.result {
            _ if run.halt.is_some() => Err(run.halt.unwrap_or(Halt::Deadline)),
            Ok((session, waiting)) => {
                self.start_time = self.start_time.max(began.elapsed());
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
        self.begun = Begun::No;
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
            is_warm: false,
            compiled: HashSet::new(),
        }
    }
}

fn failed(reason: String) -> Ran {
    Ran::new(JobEnd::Failed { reason }, Duration::ZERO)
}

async fn start_session(
    work: &Work<'_>,
    sandbox: &Sandbox,
    (active, state): (u32, u32),
    source: &Instrumented,
    limit: Duration,
) -> Result<Run<Result<(Session, Waiting), SessionError>>, Halt> {
    let options = Options {
        active_from_start: active,
        state,
        ..Options::default()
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
