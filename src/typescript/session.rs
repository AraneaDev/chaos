//! One Node process that keeps vitest or jest loaded and runs chosen tests with a chosen mutant.
//!
//! `js/vitest_driver.mjs` or `js/jest_driver.mjs` is the other side. Both send one JSON value per line over a socket,
//! since the project writes to the usual output. The driver says first
//!
//! - `{"ready": {"setup", "own"}}`, or `{"error": text}` when the runner cannot load the project.
//!   `own` has the temporary folders of the runner, and `setup` tells of a global setup.
//!
//! Then it gets one request at a time:
//!
//! - `{"list": {"files": [..] or null}}` gives the test files there are, all or those in here,
//!   with what their source tells about the audited file.
//! - `{"lists": folder}` tells whether that package is in one of the projects of the config. Only
//!   the driver of vitest has this.
//! - `{"first": {"files": [..], "skips"}}` runs every test of those of them that load it. The
//!   answer has in `rest` the files that may load it, or may not.
//! - `{"extra": {"project", "file"}}` runs one of those.
//! - `{"run": {"active", "loading", "bail", "specs": [{"project", "file", "only", "each", "skip"}]}}`
//!   runs tests with a mutant. `only` has ids of the runner and `skip` names. `each` has a mutant
//!   for each of `only`, and then there is no other.
//! - `{"close": true}` lets the runner end.
//!
//! The answer is `{"result": ..}`, or `{"failed": text}` when nothing could be run. When that is
//! because there is no test file it is `{"no_tests": text}`. Before that
//! comes `{"test": ..}` for each test that has ended.

mod files;
mod node;
mod results;
mod wire;

pub use files::TestFiles;
pub use results::{
    Failure, FileId, FirstRun, JobResult, Outside, Plan, SetupFile, State, TestFile, TestId,
    TestResult,
};

use crate::limits::Process;
use crate::process::{Signal, private_folder, put_file};
use crate::project::{Project, SetupError};
use crate::python::session::{self, still_running};
use crate::sandbox::{Runtime, Sandbox};
use crate::schedule::signals::sent_by_machines;
use crate::schedule::{stopped_by, stopped_note};
use crate::typescript::instrument::Instrumented;
use crate::typescript::own_cache;
use crate::typescript::runner::{Runner, RunnerKind, ScriptStart};
use node::Node;
use results::{LastErrors, short};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::net::UnixListener;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use wire::{Answer, Extra, Live, Message, Named, Request, Run, Spec};

/// The folder in that of the session where everything writes down what it reaches in a job.
const REACHED: &str = "reached";
const FILES: [(&str, &str); 12] = [
    ("chaos_runtime.js", include_str!("js/chaos_runtime.js")),
    ("chaos_copy.mjs", include_str!("js/chaos_copy.mjs")),
    ("chaos_compiled.mjs", include_str!("js/chaos_compiled.mjs")),
    ("chaos_modules.mjs", include_str!("js/chaos_modules.mjs")),
    ("chaos_tests.mjs", include_str!("js/chaos_tests.mjs")),
    ("chaos_driver.mjs", include_str!("js/chaos_driver.mjs")),
    ("vitest_runner.mjs", include_str!("js/vitest_runner.mjs")),
    ("vitest_driver.mjs", include_str!("js/vitest_driver.mjs")),
    ("chaos_patterns.cjs", include_str!("js/chaos_patterns.cjs")),
    ("jest_transform.cjs", include_str!("js/jest_transform.cjs")),
    ("jest_worker.cjs", include_str!("js/jest_worker.cjs")),
    ("jest_driver.mjs", include_str!("js/jest_driver.mjs")),
];

/// The one of `FILES` that Node starts with.
fn driver(kind: RunnerKind) -> &'static str {
    match kind {
        RunnerKind::Vitest => "vitest_driver.mjs",
        RunnerKind::Jest => "jest_driver.mjs",
    }
}

/// How long the project gets to clean up at the end of a session.
const CLEAN_UP_TIME: Duration = Duration::from_secs(5);
/// How long the driver gets to end once its connection is closed. That takes no work, but a busy
/// machine can make it wait, and one that has ended must not look like one that went on.
const END_TIME: Duration = Duration::from_secs(3);
/// The most that one test file gets to show that it uses the audited file. See
/// `Session::limit_extra_files`.
pub const EXTRA_TIME: Duration = Duration::from_secs(120);

/// Several sessions can share one sandbox, and need different file names.
static NEXT_SESSION: AtomicU32 = AtomicU32::new(1);
/// Held while one changes the sandbox.
static PREPARING: Mutex<()> = Mutex::new(());

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Setup(#[from] SetupError),
    #[error("Cannot prepare the session of the tests: {0}")]
    Prepare(#[from] io::Error),
    #[error("Cannot start Node {}: {source}", .node.display())]
    Start { node: PathBuf, source: io::Error },
    #[error("{0} could not load the project:\n{1}")]
    Load(RunnerKind, String),
    #[error("{0} could not run the tests:\n{1}")]
    Run(RunnerKind, String),
    /// No test file can run. Where nobody needs one, that is no error.
    #[error("{0} could not run the tests:\n{1}")]
    NoTests(RunnerKind, String),
    /// The global setup fails in the first run. vitest 5 does not call this an error but gives a
    /// run without tests.
    #[error("{0} could not run the tests:\n{1}")]
    NoSetup(RunnerKind, String),
    #[error("The test runner did not run the test files that it should, so nothing is known: {0}.")]
    Files(String),
    #[error("Node ended before the test runner had answered ({status}):\n{output}")]
    Ended { status: String, output: String },
    #[error("{}", still_running(.processes))]
    StillRunning { processes: Vec<Process> },
    #[error("Stopped while the test runner was busy. Its output so far:\n{output}")]
    Stopped { output: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEnd {
    /// Something failed, or every test that can notice the mutant has passed.
    Done(JobResult),
    /// All that was asked for has passed, but `Plan::whole` has more. This is not a survivor.
    Undecided(JobResult),
    /// What ran the tests ended before they did, and nothing had failed. `met` tells whether
    /// the mutant was reached by then, because else it cannot have done it.
    Died {
        status: String,
        finished: Vec<TestResult>,
        met: bool,
    },
    /// The first failure has ended the run before the runner told which one it was. Without
    /// stopping at the first one it does.
    Cut,
    /// It took longer than its limit, with the time that others took added. `met` is as above.
    TimedOut {
        finished: Vec<TestResult>,
        met: bool,
    },
    /// It was cancelled.
    Stopped { finished: Vec<TestResult> },
    /// The job could not be run, which says nothing about its tests.
    Failed { reason: String },
}

impl JobEnd {
    /// See `signal_of`.
    pub fn signal(&self) -> Option<Signal> {
        match self {
            JobEnd::Died { status, .. } => signal_of(status),
            _ => None,
        }
    }
}

/// The signal in how a process ended, when it can be one that a program which guards the memory
/// has sent, as the kernel does.
pub fn signal_of(status: &str) -> Option<Signal> {
    session::signal_of(status).filter(|signal| sent_by_machines(*signal))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// From 0, different for sessions that run at the same time. Tests see it in
    /// `VITEST_POOL_ID` or `JEST_WORKER_ID`.
    /// An audit leaves it 0. It stays because vitest gives tests other numbers of its own.
    pub worker: usize,
    /// The mutant that is on from before the config of the project loads, 0 for none.
    pub active_from_start: u32,
    /// What the copy has been put back to: 0 for how it was copied, and another number for each
    /// other state. Sessions share what they have compiled only in the same one.
    pub state: u32,
}

pub struct Session {
    launch: Launch,
    /// `None` after a job that had to be killed. The next one starts another.
    live: Option<Live>,
    /// `Options::active_from_start`
    active_from_start: u32,
    first: Option<FirstRun>,
    /// The failures of the first run, as `Failure::key`.
    usual: HashSet<(Option<PathBuf>, String, String)>,
    extra_time: Duration,
    /// See the function with this name.
    starts_late: bool,
    /// See `stop_at_first` and `only_one`.
    stops_at_first: bool,
    only_one: bool,
}

/// What it takes to start the process again.
struct Launch {
    kind: RunnerKind,
    node: PathBuf,
    /// How the project starts Node for its tests.
    script: ScriptStart,
    /// Where the tests run, in the copy.
    root: PathBuf,
    runtime: Runtime,
    runtime_path: PathBuf,
    /// The name of the folder of the session in there, and its path.
    name: String,
    folder: PathBuf,
    socket: PathBuf,
    /// The copy and the project, to give paths back as the project has them.
    copy: PathBuf,
    project_root: PathBuf,
    sandbox_root: PathBuf,
    start: String,
}

/// What the driver reads when it starts.
#[derive(Serialize)]
struct Start<'a> {
    socket: &'a Path,
    folder: &'a Path,
    /// Where the runner keeps what it has compiled, for every session in this copy.
    modules: &'a Path,
    /// The same for Node itself. Not when the project works with that itself.
    compiled: Option<&'a Path>,
    /// The copy of everything that can change during an audit.
    copy: &'a Path,
    /// What that is the copy of. A runner can match a pattern against a whole path.
    original: &'a Path,
    /// Folders in `original` that are not in the copy and can have test files.
    left_out: &'a [PathBuf],
    root: &'a Path,
    config: Option<PathBuf>,
    /// What the `test` script of the project gives to the runner.
    arguments: &'a [String],
    audited: &'a Path,
    worker: usize,
    active: u32,
    /// `Options::state`
    state: u32,
}

impl Session {
    /// Puts the instrumented file in the sandbox, starts Node and waits until the runner has read
    /// the config of the project. That can hang, so `stop` ends the wait. Must run in a tokio
    /// runtime with IO and time enabled.
    pub async fn start(
        p: &Project,
        runner: &Runner,
        s: &Sandbox,
        i: &Instrumented,
        options: Options,
        stop: &CancellationToken,
    ) -> Result<Session, SessionError> {
        Session::start_and_tell(p, runner, s, i, options, stop, |_| {}).await
    }

    /// As `start`. `started` gets the id of the process as soon as there is one.
    pub async fn start_and_tell(
        p: &Project,
        runner: &Runner,
        s: &Sandbox,
        i: &Instrumented,
        options: Options,
        stop: &CancellationToken,
        started: impl FnOnce(libc::pid_t),
    ) -> Result<Session, SessionError> {
        let name = format!("n-{}", NEXT_SESSION.fetch_add(1, Ordering::Relaxed));
        s.runtime().check()?;
        prepare(p, s, i, &name)?;
        let copy_root = p.copy_root.canonicalize()?;
        let folder = s.runtime_dir().join(&name);
        // As Node sees it, which resolves every link.
        let root = s.path_of(&runner.package_root).canonicalize()?;
        let socket = s.socket_path(&format!("{name}.sock"))?;
        let modules = s.runtime_dir().join("modules");
        private_folder(&modules)?;
        let compiled = s.runtime_dir().join("compiled");
        private_folder(&compiled)?;
        // Only the driver of vitest has a use for it.
        let keeps_compiled = runner.kind == RunnerKind::Vitest && !own_cache::is_used_in(s);
        let copy = s.path_of(&copy_root).canonicalize()?;
        let start = Start {
            socket: &socket,
            folder: &folder,
            modules: &modules,
            compiled: keeps_compiled.then_some(&compiled),
            copy: &copy,
            original: &copy_root,
            left_out: s.left_out(),
            root: &root,
            config: runner.config.as_ref().map(|config| s.path_of(config)),
            arguments: &runner.script.arguments,
            audited: &s.path_of(&p.file).canonicalize()?,
            worker: options.worker,
            active: options.active_from_start,
            state: options.state,
        };
        let launch = Launch {
            kind: runner.kind,
            node: runner.node.clone(),
            script: runner.script.clone(),
            start: serde_json::to_string(&start).map_err(io::Error::from)?,
            root,
            runtime: s.runtime().clone(),
            runtime_path: s.runtime_dir().to_path_buf(),
            name,
            folder,
            socket,
            copy,
            project_root: p.root.clone(),
            sandbox_root: s.path_of(&p.root).canonicalize()?,
        };
        let live = Some(launch.start(stop, started).await?);
        Ok(Session {
            launch,
            live,
            active_from_start: options.active_from_start,
            first: None,
            usual: HashSet::new(),
            extra_time: EXTRA_TIME,
            stops_at_first: true,
            only_one: false,
            starts_late: false,
        })
    }

    /// Whether a run with a mutant stops at the first failure, as it does unless this says
    /// something else.
    pub fn stop_at_first(&mut self, stops: bool) {
        self.stops_at_first = stops;
    }

    /// From now on nothing runs in this session after its first run of chosen tests. The global
    /// setup of the project ends with that run, and when that fails, the run does, as far as
    /// `vitest run` or `jest` fails by it.
    pub fn only_one(&mut self) {
        self.only_one = true;
    }

    /// Whether the config lists projects and `folder`, a package in the copy, is in one of them.
    pub async fn lists(
        &mut self,
        folder: &Path,
        stop: &CancellationToken,
    ) -> Result<bool, SessionError> {
        let request = Request::Lists(folder.canonicalize()?);
        Ok(self.ask_now(&request, stop).await?["lists"] == true)
    }

    /// Does the global setup of the project now, which the first run would begin with. Tells
    /// whether there is one.
    pub async fn set_up(&mut self, stop: &CancellationToken) -> Result<bool, SessionError> {
        let value = self.ask_now(&Request::SetUp(true), stop).await?;
        Ok(value["setup"] == true)
    }

    /// The process of this session, without what the job before has left. Starts one when there is
    /// none.
    async fn clean_live(&mut self, stop: &CancellationToken) -> Result<&mut Live, SessionError> {
        let live = match self.live.take() {
            Some(live) if live.clear().await => live,
            Some(mut live) => {
                live.node.end(Duration::ZERO).await?;
                self.launch.start(stop, |_| {}).await?
            }
            None => self.launch.start(stop, |_| {}).await?,
        };
        Ok(self.live.insert(live))
    }

    /// For what is no run of chosen tests.
    async fn ask_now(
        &mut self,
        request: &Request<'_>,
        stop: &CancellationToken,
    ) -> Result<serde_json::Value, SessionError> {
        let folder = self.launch.folder.clone();
        let live = self.clean_live(stop).await?;
        // What the global setup starts is there in every session.
        if !matches!(request, Request::SetUp(_)) {
            live.note_helpers(&folder).await;
        }
        match live.ask(request, None, stop, &mut Vec::new()).await.0 {
            Answer::Result(value) => Ok(value),
            Answer::Failed(text) => Err(SessionError::Run(self.launch.kind, text)),
            Answer::NoTests(mut text) => {
                self.launch.name_in(&mut text);
                Err(SessionError::NoTests(self.launch.kind, text))
            }
            Answer::NoSetup(text) => Err(SessionError::NoSetup(self.launch.kind, text)),
            Answer::Signal(signal) => Err(self.stopped_by(signal).await),
            Answer::Ended | Answer::TimedOut | Answer::Stopped => Err(self.gone(stop).await),
        }
    }

    /// Ends a session of which a worker was stopped by a signal.
    async fn stopped_by(&mut self, signal: i32) -> SessionError {
        let mut output = String::new();
        if let Some(mut live) = self.live.take() {
            if let Err(error) = live.node.end(Duration::ZERO).await {
                return error;
            }
            output = live.node.output().await;
        }
        let status = stopped_by(signal);
        SessionError::Ended { status, output }
    }

    /// Runs `test_files`, given as paths in the original project or relative to its root. A
    /// folder stands for the test files in it. Without them every test file that loads the
    /// audited file runs. Nothing is switched on, and the notes say what was left out. The
    /// session remembers the outcome as `know` does.
    ///
    /// When the source does not tell whether a file loads it, that file runs too, and so do all
    /// others when there are not many. One that did not load it is left out of the answer. So is
    /// one that fails, hangs or breaks the runner without having loaded it, and a note has their
    /// number.
    ///
    /// This has no limit of its own, since nobody knows yet how long the tests take. Cancel
    /// `stop` when it has taken too long.
    pub async fn first_run(
        &mut self,
        test_files: Option<&[PathBuf]>,
        stop: &CancellationToken,
    ) -> Result<FirstRun, SessionError> {
        let list = self.list(test_files, stop).await?;
        let mut first = self.first_run_of(&list, stop, &|| 0).await?;
        first.note_unused();
        Ok(first)
    }

    /// The test files that a first run is about. `test_files` is as in `first_run`.
    pub async fn list(
        &mut self,
        test_files: Option<&[PathBuf]>,
        stop: &CancellationToken,
    ) -> Result<TestFiles, SessionError> {
        let files = test_files.map(|files| files.iter().map(|f| self.launch.in_copy(f)).collect());
        let value = self.ask_now(&Request::List { files }, stop).await?;
        let mut list: TestFiles = serde_json::from_value(value).map_err(io::Error::from)?;
        for one in &mut list.files {
            self.launch.name_file(&mut one.id.file);
        }
        let notes = list.notes.iter_mut().chain(&mut list.skips);
        notes.for_each(|note| self.launch.name_in(note));
        Ok(list)
    }

    /// The first run of the files in `list`, without the note of `FirstRun::note_unused`.
    /// `peak` gives the most memory that the session has used since it was last called. Files
    /// that turn out not to use the audited file do not run again, so theirs does not count for
    /// `FirstRun::peak`. It is an error when not every file of the list has run.
    pub async fn first_run_of(
        &mut self,
        list: &TestFiles,
        stop: &CancellationToken,
        peak: &(dyn Fn() -> u64 + Sync),
    ) -> Result<FirstRun, SessionError> {
        let request = Request::First(list.asked(|file| self.launch.copy.join(file)));
        let mut value = self.ask_now(&request, stop).await?;
        let rest = value["rest"].take();
        let mut first: FirstRun = serde_json::from_value(value).map_err(io::Error::from)?;
        let rest: Vec<Extra> = serde_json::from_value(rest).map_err(io::Error::from)?;
        first.peak = peak();
        first.notes.splice(0..0, list.notes.iter().cloned());
        first
            .notes
            .extend(list.skips.iter().filter(|_| first.skipped).cloned());
        self.run_extra(&mut first, rest, stop, peak).await?;
        if first.global_setup {
            let value = self.ask_now(&Request::TearDown(true), stop).await?;
            let last: LastErrors = serde_json::from_value(value).map_err(io::Error::from)?;
            first.ended(last);
        }
        if let Some(live) = &mut self.live {
            let all = live.orphans(&self.launch.folder).await;
            let before = live.helpers.replace(all.clone()).unwrap_or_default();
            self.starts_late = !all.is_subset(&before);
        }
        let launch = &self.launch;
        launch.name_files(&mut first.tests, &mut first.files);
        launch.name_failures(&mut first.errors);
        let ids = first.ran.iter_mut().chain(&mut first.lost);
        ids.for_each(|id| launch.name_file(&mut id.file));
        for path in (first.others.iter_mut())
            .chain(first.failed_files.iter_mut().map(|(file, _)| file))
            .chain(&mut first.late_files)
            .chain(first.checks.setups.iter_mut().map(|setup| &mut setup.file))
        {
            launch.name_file(path);
        }
        let why = first.failed_files.iter_mut().map(|(_, why)| why);
        for note in first.notes.iter_mut().chain(why) {
            launch.name_in(note);
        }
        list.check(&first).map_err(SessionError::Files)?;
        self.know(&first);
        Ok(first)
    }

    /// Whether a program was put in the background during the first run, as a plugin does that
    /// starts a server for the first file that it gets. In another session it is only there after
    /// `warm_up`.
    pub fn starts_late(&self) -> bool {
        self.starts_late
    }

    /// Runs `tests` without a mutant. What they and the project have then put in the background
    /// stays, as after a first run. Only for a session that has run nothing: after a job it could
    /// be the work of a mutant.
    pub async fn warm_up(
        &mut self,
        tests: &[TestId],
        limit: Duration,
        stop: &CancellationToken,
    ) -> JobEnd {
        self.run_and_keep(None, tests, &[], limit, stop, true).await
    }

    /// How much time test files get in the first run when only running them tells whether they
    /// use the audited file: one gets all of this time when its source has something that could,
    /// and else a quarter, with all of it for all of those together. Two minutes unless this
    /// says something else. This limits what a file that hangs can cost.
    pub fn limit_extra_files(&mut self, time: Duration) {
        self.extra_time = time;
    }

    /// Runs these one by one, and adds those that use the audited file.
    async fn run_extra(
        &mut self,
        first: &mut FirstRun,
        rest: Vec<Extra>,
        stop: &CancellationToken,
        peak: &(dyn Fn() -> u64 + Sync),
    ) -> Result<(), SessionError> {
        let mut left = self.extra_time;
        let (mut unused, mut late) = (Vec::new(), Vec::new());
        let name = |extra: &Extra| extra.file.clone();
        // With the signal that has stopped it, when this is its second and last run.
        let mut rest: VecDeque<(&Extra, Option<Signal>)> =
            rest.iter().map(|extra| (extra, None)).collect();
        while let Some((extra, earlier)) = rest.pop_front() {
            if earlier.is_none() {
                first.ran.push(FileId {
                    project: extra.project.clone(),
                    file: extra.file.clone(),
                });
            }
            // One that hangs must leave time for the ones after it.
            let limit = if extra.likely {
                self.extra_time
            } else {
                left.min(self.extra_time / 4)
            };
            if limit.is_zero() {
                late.push(name(extra));
                continue;
            }
            let folder = self.launch.folder.clone();
            let live = self.clean_live(stop).await?;
            live.note_helpers(&folder).await;
            let began = Instant::now();
            let request = Request::Extra(extra);
            peak();
            let (answer, waited) = live.ask(&request, Some(limit), stop, &mut Vec::new()).await;
            if !extra.likely {
                left = left.saturating_sub(began.elapsed().saturating_sub(waited));
            }
            let value = match answer {
                Answer::Result(value) => value,
                Answer::Failed(why) | Answer::NoTests(why) | Answer::NoSetup(why) => {
                    unused.push((name(extra), short(&why)));
                    continue;
                }
                Answer::Stopped => return Err(self.gone(stop).await),
                end @ (Answer::Ended | Answer::Signal(_) | Answer::TimedOut) => {
                    let mut signal = None;
                    if let Some(mut live) = self.live.take() {
                        let is_over = matches!(end, Answer::Ended);
                        let limit = if is_over { END_TIME } else { Duration::ZERO };
                        let status = live.node.end(limit).await?;
                        signal = match end {
                            Answer::Signal(signal) => signal_of(&stopped_by(signal)),
                            Answer::Ended => signal_of(&status),
                            _ => None,
                        };
                    }
                    match (signal, earlier) {
                        (Some(signal), None) => rest.push_front((extra, Some(signal))),
                        (Some(_), Some(_)) => late.push(name(extra)),
                        _ if matches!(end, Answer::TimedOut) => late.push(name(extra)),
                        _ => unused.push((name(extra), "its process ended".to_string())),
                    }
                    continue;
                }
            };
            let result: JobResult = serde_json::from_value(value).map_err(io::Error::from)?;
            if let Some(signal) = result.signal.map(Signal::Number) {
                match earlier {
                    None => rest.push_front((extra, Some(signal))),
                    Some(_) => late.push(name(extra)),
                }
                continue;
            }
            // One that is stopped every time does that itself, and says nothing of the machine.
            if let Some(signal) = earlier {
                first.notes.push(stopped_note(signal));
            }
            let used = peak();
            let before = first.files.len();
            let why = result.why_unused();
            if !first.add(result) {
                unused.push((name(extra), why));
            } else if first.files.len() > before {
                first.peak = first.peak.max(used);
            }
        }
        // Those that share a process have failed already.
        for (_, why) in &mut first.failed_files {
            *why = short(why);
        }
        first.failed_files.extend(unused);
        first.late_files = late;
        Ok(())
    }

    /// Tells this session what the first run of another one gave: which tests there are, and
    /// what fails without a mutant.
    pub fn know(&mut self, first: &FirstRun) {
        let failures = first.errors.iter().chain(&first.unhandled);
        self.usual = failures.map(Failure::key).collect();
        self.first = Some(first.clone());
    }

    /// Runs `tests` with `mutant` switched on, and nothing more once something has failed.
    /// They run in the order of the first run, which this session must know. What to run is in
    /// `FirstRun::plan`.
    ///
    /// The mutant is on from before the test files load when those reach it then, and else from
    /// the first test on, until their process ends. A file that loads with a mutant can have
    /// other tests than before. So then all its tests run but those of the first run that are
    /// not in `tests`.
    ///
    /// When it takes longer than `limit`, or `stop` is cancelled, or this future is dropped,
    /// Node and everything it started are killed, and the next call starts them again. That
    /// time does not count for its limit, nor does time in which other programs had all
    /// processors.
    pub async fn run(
        &mut self,
        mutant: Option<u32>,
        tests: &[TestId],
        limit: Duration,
        stop: &CancellationToken,
    ) -> JobEnd {
        self.run_and_keep(mutant, tests, &[], limit, stop, false)
            .await
    }

    /// Runs `tests`, each with the mutant at the same place in `mutants` switched on, and 0 is none.
    /// They all run, also when some fail. A mutant that is reached while the file loads is on too
    /// late.
    pub async fn run_each(
        &mut self,
        tests: &[TestId],
        mutants: &[u32],
        limit: Duration,
        stop: &CancellationToken,
    ) -> JobEnd {
        self.run_and_keep(None, tests, mutants, limit, stop, false)
            .await
    }

    /// `each` is for `run_each`, and `keeps` for `warm_up`.
    async fn run_and_keep(
        &mut self,
        mutant: Option<u32>,
        tests: &[TestId],
        each: &[u32],
        limit: Duration,
        stop: &CancellationToken,
        keeps: bool,
    ) -> JobEnd {
        let Some(first) = &self.first else {
            return failed("the session does not know the first run".to_string());
        };
        let plan = mutant.map(|id| first.plan(id)).unwrap_or_default();
        let teardown_fails = first.teardown_fails;
        match self.active_from_start {
            0 if plan.from_start => {
                return failed("this mutant needs a session that starts with it".to_string());
            }
            id if id != 0 && mutant != Some(id) => {
                return failed(format!("this session has started with mutant {id}"));
            }
            _ => {}
        }
        if self.live.as_ref().is_some_and(|live| live.busy) {
            // The future of the job before was dropped.
            self.live = None;
        }
        match self.clean_live(stop).await {
            Ok(_) => {}
            Err(SessionError::Stopped { .. }) => return stopped(Vec::new()),
            Err(error) => return failed(error.to_string()),
        }
        let Some(mut live) = self.live.take() else {
            return failed("there is no process".to_string());
        };
        live.note_helpers(&self.launch.folder).await;
        let request = Request::Run(Run {
            active: mutant.unwrap_or(0),
            loading: plan.loading,
            bail: u32::from(mutant.is_some() && self.stops_at_first),
            last: self.only_one && !teardown_fails,
            specs: self.specs(tests, each, plan.loading),
        });
        let mut finished = Vec::new();
        let (answer, starved) = live.ask(&request, Some(limit), stop, &mut finished).await;
        self.launch.name_files(&mut finished, &mut []);
        let value = match answer {
            Answer::Result(value) => value,
            Answer::Failed(reason) | Answer::NoTests(reason) | Answer::NoSetup(reason) => {
                self.live = Some(live);
                return failed(reason);
            }
            Answer::Ended => {
                let met = self.launch.was_met();
                return match live.node.end(END_TIME).await {
                    Ok(status) => JobEnd::Died {
                        status,
                        finished,
                        met,
                    },
                    Err(error) => failed(error.to_string()),
                };
            }
            Answer::Signal(signal) => {
                let met = self.launch.was_met();
                return match live.node.end(Duration::ZERO).await {
                    Ok(_) => JobEnd::Died {
                        status: stopped_by(signal),
                        finished,
                        met,
                    },
                    Err(error) => failed(error.to_string()),
                };
            }
            end @ (Answer::TimedOut | Answer::Stopped) => {
                let met = self.launch.was_met();
                return match live.node.end(Duration::ZERO).await {
                    Ok(_) if matches!(end, Answer::TimedOut) => JobEnd::TimedOut { finished, met },
                    Ok(_) => stopped(finished),
                    Err(error) => failed(error.to_string()),
                };
            }
        };
        if keeps {
            live.helpers = None;
            live.note_helpers(&self.launch.folder).await;
        }
        // What a test has left running could keep the port that the next one needs.
        let left = live.end_orphans(&self.launch.folder).await;
        if left.is_empty() {
            self.live = Some(live);
        }
        match serde_json::from_value(value) {
            Ok(result) => self.judge(result, tests, &plan, starved),
            Err(error) => failed(format!("the answer of the driver cannot be read: {error}")),
        }
    }

    fn judge(
        &self,
        mut result: JobResult,
        tests: &[TestId],
        plan: &Plan,
        starved: Duration,
    ) -> JobEnd {
        self.launch.name_files(&mut result.tests, &mut result.files);
        self.launch.name_failures(&mut result.errors);
        for lost in &mut result.lost {
            self.launch.name_file(&mut lost.file);
        }
        result.starved = starved;
        for failures in [&mut result.errors, &mut result.unhandled] {
            failures.retain(|failure| !self.usual.contains(&failure.key()));
        }
        if result.cut && self.stops_at_first && result.signal.is_none() {
            return JobEnd::Cut;
        }
        let has_failed = result.tests.iter().any(|test| test.state == State::Failed);
        if let Some(signal) = result.signal
            && !has_failed
        {
            let finished = result.tests.into_iter();
            return JobEnd::Died {
                status: stopped_by(signal),
                finished: finished.filter(|t| t.state != State::Unfinished).collect(),
                met: result.reached,
            };
        }
        if result.failure().is_some() {
            result.tests.retain(|test| test.state != State::Unfinished);
            return JobEnd::Done(result);
        }
        let unfinished = result.tests.iter().find(|t| t.state == State::Unfinished);
        let left = (unfinished.map(|test| test.id.to_string()))
            .or_else(|| Some(result.lost.first()?.file.display().to_string()));
        if let Some(left) = left {
            let status = format!("{} did not end {left}", self.launch.kind);
            let finished = result.tests.into_iter();
            return JobEnd::Died {
                status,
                finished: finished.filter(|t| t.state != State::Unfinished).collect(),
                met: result.reached,
            };
        }
        let loading = plan.loading;
        // Names say which test it is when the file loads another way, and places when not.
        let key = |id: &TestId| {
            let names = loading.then(|| (id.names.clone(), id.nth));
            let task = (!loading).then(|| id.task.clone());
            (id.project.clone(), id.file.clone(), names, task)
        };
        let there: HashSet<_> = result.tests.iter().map(|test| key(&test.id)).collect();
        let missing = tests.iter().filter(|id| !there.contains(&key(id)));
        result.missing = missing.cloned().collect();
        if let Some(id) = result.missing.first()
            && !loading
        {
            return failed(format!("{} has not run {id}", self.launch.kind));
        }
        let asked: HashSet<&TestId> = tests.iter().collect();
        if plan.whole.iter().all(|id| asked.contains(id)) {
            JobEnd::Done(result)
        } else {
            JobEnd::Undecided(result)
        }
    }

    /// The test files in the order of the first run, with which of their tests to run.
    fn specs<'a>(&'a self, tests: &[TestId], each: &[u32], loading: bool) -> Vec<Spec<'a>> {
        let mutants: HashMap<&TestId, u32> = tests.iter().zip(each.iter().copied()).collect();
        let asked: HashSet<&TestId> = tests.iter().collect();
        let known = || {
            self.first
                .iter()
                .flat_map(|first| &first.tests)
                .map(|t| &t.id)
        };
        let mut specs: Vec<Spec<'a>> = Vec::new();
        let mut places: HashMap<(&str, &Path), usize> = HashMap::new();
        for id in known().filter(|id| asked.contains(id)) {
            let place = *places.entry((&id.project, &id.file)).or_insert_with(|| {
                specs.push(Spec {
                    project: &id.project,
                    file: self.launch.copy.join(&id.file),
                    only: (!loading).then(Vec::new),
                    each: (!each.is_empty()).then(Vec::new),
                    skip: loading.then(Vec::new),
                });
                specs.len() - 1
            });
            if let Some(only) = &mut specs[place].only {
                only.push(&id.task);
            }
            if let Some(each) = &mut specs[place].each {
                each.push(mutants.get(id).copied().unwrap_or(0));
            }
        }
        if loading {
            for id in known().filter(|id| !asked.contains(id)) {
                if let Some(&place) = places.get(&(id.project.as_str(), id.file.as_path()))
                    && let Some(skip) = &mut specs[place].skip
                {
                    skip.push(Named {
                        names: &id.names,
                        nth: id.nth,
                    });
                }
            }
        }
        specs
    }

    /// The id of the Node process, which also is that of its group. `None` after a job that
    /// was killed.
    pub fn node(&self) -> Option<libc::pid_t> {
        self.live.as_ref().map(|live| live.node.id())
    }

    /// Lets the global setup of the project clean up, for at most 5 seconds, and ends
    /// everything. Dropping a session ends everything at once, and keeps the thread waiting.
    pub async fn close(mut self) -> Result<(), SessionError> {
        let Some(mut live) = self.live.take() else {
            return Ok(());
        };
        let time = if !live.busy && live.send(&Request::Close(true)).await.is_ok() {
            CLEAN_UP_TIME
        } else {
            Duration::ZERO
        };
        live.node.end(time).await.map(|_| ())
    }

    /// Ends a process that has not answered, and says why.
    async fn gone(&mut self, stop: &CancellationToken) -> SessionError {
        match self.live.take() {
            Some(live) => live.gone(stop).await,
            None => SessionError::Run(self.launch.kind, "there is no process".to_string()),
        }
    }
}

impl Launch {
    async fn start(
        &self,
        stop: &CancellationToken,
        started: impl FnOnce(libc::pid_t),
    ) -> Result<Live, SessionError> {
        self.runtime.remove(&format!("{}.sock", self.name))?;
        let folder = self.runtime.session_folder(&self.name)?;
        let start = self.folder.join("start.json");
        std::fs::write(&start, &self.start)?;
        let listener = UnixListener::bind(&self.socket)?;
        let mut command = Command::new(&self.node);
        command
            .args(&self.script.node_flags)
            .arg(self.runtime_path.join(driver(self.kind)))
            .arg(&start)
            .current_dir(&self.root)
            .envs(self.script.environment.iter().cloned())
            .env("PWD", &self.root)
            .env("TMPDIR", folder.temporary())
            .env("CHAOS_SESSION", &self.folder);
        let mut node = Node::start(command, &self.folder).map_err(|source| {
            let node = self.node.clone();
            SessionError::Start { node, source }
        })?;
        started(node.id());
        let stream = tokio::select! {
            biased;
            accepted = listener.accept() => Some(accepted?.0),
            _ = stop.cancelled() => None,
            _ = node.wait() => None,
        };
        let Some(stream) = stream else {
            let status = node.end(Duration::ZERO).await?;
            let output = node.output().await;
            return Err(if stop.is_cancelled() {
                SessionError::Stopped { output }
            } else {
                SessionError::Ended { status, output }
            });
        };
        let mut live = Live::new(node, stream, folder);
        let first = tokio::select! {
            biased;
            first = live.next() => first,
            _ = stop.cancelled() => None,
        };
        match first {
            Some(Message::Ready(ready)) => {
                // What a global setup is using has to stay, and then each mutant has a session of
                // its own.
                if !ready.setup {
                    let mut folder = live.folder.lock().unwrap_or_else(PoisonError::into_inner);
                    folder.note_temporary(&ready.own)?;
                }
                live.busy = false;
                Ok(live)
            }
            Some(Message::Error(text)) => {
                live.node.end(Duration::ZERO).await?;
                Err(SessionError::Load(self.kind, text))
            }
            _ => Err(live.gone(stop).await),
        }
    }

    /// Whether a mutant has been reached in the job that runs, as far as was written down. What
    /// runs the tests does so before anything else, so this holds when it has been killed.
    fn was_met(&self) -> bool {
        let Ok(entries) = std::fs::read_dir(self.folder.join(REACHED)) else {
            return false;
        };
        let text = |entry: io::Result<std::fs::DirEntry>| std::fs::read(entry.ok()?.path()).ok();
        (entries.filter_map(text)).any(|bytes| bytes.split(|b| *b == b'\n').any(|l| l == b"met"))
    }

    /// Where a path of the original project, or one relative to its root, lies in the copy.
    fn in_copy(&self, file: &Path) -> PathBuf {
        let inside = file.strip_prefix(&self.project_root).unwrap_or(file);
        let path = self.sandbox_root.join(inside);
        path.canonicalize().unwrap_or(path)
    }

    fn name_files(&self, tests: &mut [TestResult], files: &mut [TestFile]) {
        for test in tests {
            self.name_file(&mut test.id.file);
        }
        for file in files {
            self.name_file(&mut file.file);
            file.others.iter_mut().for_each(|path| self.name_file(path));
        }
    }

    fn name_failures(&self, failures: &mut [Failure]) {
        for failure in failures {
            failure
                .file
                .iter_mut()
                .for_each(|path| self.name_file(path));
        }
    }

    /// The same in a text.
    fn name_in(&self, text: &mut String) {
        *text = text.replace(&*self.copy.join("").to_string_lossy(), "");
    }

    /// Makes a path in the copy relative to its root.
    fn name_file(&self, path: &mut PathBuf) {
        if let Ok(inside) = path.strip_prefix(&self.copy) {
            *path = inside.to_path_buf();
        }
    }
}

fn failed(reason: String) -> JobEnd {
    JobEnd::Failed { reason }
}

fn stopped(finished: Vec<TestResult>) -> JobEnd {
    JobEnd::Stopped { finished }
}

/// Puts the instrumented file and the files of the driver in place. A second session in the
/// same sandbox finds them there, and they are left alone while the first one may read them.
fn prepare(p: &Project, s: &Sandbox, i: &Instrumented, session: &str) -> Result<(), SessionError> {
    // Nothing is kept in the lock, so a panic elsewhere does not matter.
    let _preparing = PREPARING.lock().unwrap_or_else(|e| e.into_inner());
    if std::fs::read(s.path_of(&p.file))? != i.source.as_bytes() {
        s.replace_file(&p.file, &i.source)?;
    }
    for (name, text) in FILES {
        put_file(s.runtime_dir(), name, text, session)?;
    }
    Ok(())
}
