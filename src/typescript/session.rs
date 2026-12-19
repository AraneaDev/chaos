//! One Node process that keeps vitest loaded and runs chosen tests with a chosen mutant.
//!
//! `js/vitest_driver.mjs` is the other side. Both send one JSON value per line over a socket,
//! since the project writes to the usual output. The driver says first
//!
//! - `{"ready": ..}`, or `{"error": text}` when vitest cannot load the project.
//!
//! Then it gets one request at a time:
//!
//! - `{"first": {"files": [..] or null}}` runs every test of these files, or of the ones that
//!   load the audited file.
//! - `{"run": {"active", "loading", "bail", "specs": [{"project", "file", "only", "skip"}]}}`
//!   runs tests with a mutant. `only` has ids of vitest and `skip` names.
//! - `{"close": true}` lets vitest end.
//!
//! The answer is `{"result": ..}`, or `{"failed": text}` when nothing could be run. Before that
//! comes `{"test": ..}` for each test that has ended.

mod node;

use crate::limits::{Process, Starved, end_orphans, orphans};
use crate::project::{Project, SetupError};
use crate::python::session::{private_folder, put_file, still_running};
use crate::sandbox::Sandbox;
use crate::typescript::instrument::Instrumented;
use crate::typescript::runner::Runner;
use node::Node;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const DRIVER: &str = "vitest_driver.mjs";
const FILES: [(&str, &str); 4] = [
    ("chaos_runtime.js", include_str!("js/chaos_runtime.js")),
    ("chaos_tests.mjs", include_str!("js/chaos_tests.mjs")),
    ("vitest_runner.mjs", include_str!("js/vitest_runner.mjs")),
    (DRIVER, include_str!("js/vitest_driver.mjs")),
];
/// How long the project gets to clean up at the end of a session.
const CLEAN_UP_TIME: Duration = Duration::from_secs(5);
/// How long the driver gets to end once its connection is closed, which takes no work.
const END_TIME: Duration = Duration::from_millis(500);
/// How often the time that other programs took is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// Several sessions can share one sandbox, and need different file names.
static NEXT_SESSION: AtomicU32 = AtomicU32::new(1);
/// Held while one changes the sandbox.
static PREPARING: Mutex<()> = Mutex::new(());

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Setup(#[from] SetupError),
    #[error("Cannot prepare the vitest session: {0}")]
    Prepare(#[from] io::Error),
    #[error("Cannot start Node {}: {source}", .node.display())]
    Start { node: PathBuf, source: io::Error },
    #[error("vitest could not load the project:\n{0}")]
    Load(String),
    #[error("vitest could not run the tests:\n{0}")]
    Run(String),
    #[error("Node ended before vitest had answered ({status}):\n{output}")]
    Ended { status: String, output: String },
    #[error("{}", still_running(.processes))]
    StillRunning { processes: Vec<Process> },
    #[error("Stopped while vitest was busy. Its output so far:\n{output}")]
    Stopped { output: String },
}

/// Which test. The same in every session of the same copy.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TestId {
    /// The vitest project, empty when there is only one without a name.
    pub project: String,
    /// Relative to `Project::copy_root`.
    pub file: PathBuf,
    /// Those of the groups around it and its own.
    pub names: Vec<String>,
    /// Which one it is of those with the same names, from 0.
    pub nth: u32,
    /// The id vitest gives it, from its place in the file. A name can have the time in it, so
    /// this is what it is chosen by when its file loads as it did before.
    pub task: String,
}

impl fmt::Display for TestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.project.is_empty() {
            write!(f, "[{}] ", self.project)?;
        }
        write!(f, "{}", self.file.display())?;
        for name in &self.names {
            write!(f, " > {name}")?;
        }
        if self.nth > 0 {
            write!(f, " ({})", self.nth + 1)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// As vitest counts it, so also a test that is expected to fail and did.
    Passed,
    Failed,
    /// Skipped by the project or marked as todo. It says nothing about a mutant.
    Skipped,
    /// Its process ended before it did.
    Unfinished,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestResult {
    pub id: TestId,
    pub state: State,
    pub millis: u64,
    /// What vitest says about the failure, else empty.
    pub message: String,
    /// Ids of the mutants the test reached, also in its `beforeEach` and the like. Tests that
    /// ran at the same time share theirs. The ids in `TestFile::loading` come on top of these.
    #[serde(default)]
    pub reached: Vec<u32>,
}

/// What was measured for a test file as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestFile {
    pub project: String,
    /// As in `TestId`.
    pub file: PathBuf,
    /// Ids reached outside of a test: while modules load and in hooks around a group. Every
    /// test of the file counts as reaching them.
    pub loading: Vec<u32>,
    /// Of the instrumented files that were loaded. Empty when the audited file was not.
    pub tokens: Vec<String>,
    /// Loaded files with the name of the audited file, when that itself was not loaded.
    pub others: Vec<PathBuf>,
}

/// A failure that belongs to no test.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Failure {
    pub name: String,
    pub message: String,
    /// The test file that did not load, or where a hook around a group failed. `None` for an
    /// error that nothing caught.
    #[serde(default)]
    pub file: Option<PathBuf>,
}

impl Failure {
    /// Without the numbers, which can be a time or a port.
    fn key(&self) -> (Option<&Path>, &str, String) {
        let text = self.message.chars().filter(|c| !c.is_ascii_digit());
        (self.file.as_deref(), &self.name, text.collect())
    }
}

/// What the Node process of the session itself has loaded, for the config or a global setup of
/// the project. That happens once and comes before any test.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Outside {
    /// A mutant in here needs a session of its own, with `Options::active_from_start`.
    pub ids: Vec<u32>,
    pub tokens: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FirstRun {
    pub tests: Vec<TestResult>,
    pub files: Vec<TestFile>,
    /// Files and groups that fail, whatever their tests do.
    pub errors: Vec<Failure>,
    /// Errors that nothing caught.
    pub unhandled: Vec<Failure>,
    pub outside: Outside,
    /// What was left out, one sentence each.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct JobResult {
    /// With a mutant, nothing after the first failure.
    pub tests: Vec<TestResult>,
    pub files: Vec<TestFile>,
    /// Without those of the first run, as for `unhandled`.
    pub errors: Vec<Failure>,
    pub unhandled: Vec<Failure>,
    pub outside: Outside,
    /// How long other programs kept it from running. A test that ran out of time may have done
    /// so for that.
    #[serde(skip)]
    pub starved: Duration,
    /// Tests that were asked for and are gone. Only a mutant that is on while the file loads
    /// can do that, and a run of the whole project would not notice.
    #[serde(skip)]
    pub missing: Vec<TestId>,
}

impl JobResult {
    /// Why a run of these tests fails, `None` when it passes.
    pub fn failure(&self) -> Option<String> {
        let test = self.tests.iter().find(|test| test.state == State::Failed);
        test.map(|test| format!("{}: {}", test.id, test.message))
            .or_else(|| {
                let error = self.errors.iter().chain(&self.unhandled).next()?;
                Some(match &error.file {
                    Some(file) => format!("{}: {}", file.display(), error.message),
                    None => format!("{}: {}", error.name, error.message),
                })
            })
    }

    /// Whether this run came by the mutant at all.
    pub fn reached(&self, id: u32) -> bool {
        self.tests.iter().any(|test| test.reached.contains(&id))
            || self.files.iter().any(|file| file.loading.contains(&id))
            || self.outside.ids.contains(&id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEnd {
    Done(JobResult),
    /// What ran the tests ended before they did, and nothing had failed.
    Died {
        status: String,
        finished: Vec<TestResult>,
    },
    /// It took longer than its limit, with the time that others took added.
    TimedOut {
        finished: Vec<TestResult>,
    },
    /// It was cancelled.
    Stopped {
        finished: Vec<TestResult>,
    },
    /// The job could not be run, which says nothing about its tests.
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// From 0, different for sessions that run at the same time. Tests see it in
    /// `VITEST_POOL_ID`.
    pub worker: usize,
    /// The mutant that is on from before the config of the project loads, 0 for none.
    pub active_from_start: u32,
}

pub struct Session {
    launch: Launch,
    /// `None` after a job that had to be killed. The next one starts another.
    live: Option<Live>,
    /// The tests of the first run.
    known: Vec<TestId>,
    /// The failures of the first run, as `Failure::key`.
    usual: HashSet<(Option<PathBuf>, String, String)>,
}

/// What it takes to start the process again.
struct Launch {
    node: PathBuf,
    /// Where the tests run, in the copy.
    root: PathBuf,
    runtime: PathBuf,
    folder: PathBuf,
    socket: PathBuf,
    /// The copy and the project, to give paths back as the project has them.
    copy: PathBuf,
    project_root: PathBuf,
    sandbox_root: PathBuf,
    start: String,
}

struct Live {
    node: Node,
    lines: Lines<BufReader<OwnedReadHalf>>,
    write: OwnedWriteHalf,
    /// A request was sent and not answered yet. It stays set when its future is dropped.
    busy: bool,
    /// What the global setup has left running on its own.
    helpers: HashSet<Process>,
}

/// What `vitest_driver.mjs` reads when it starts.
#[derive(Serialize)]
struct Start<'a> {
    socket: &'a Path,
    folder: &'a Path,
    root: &'a Path,
    config: Option<PathBuf>,
    audited: &'a Path,
    worker: usize,
    active: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Request<'a> {
    First { files: Option<Vec<PathBuf>> },
    Run(Run<'a>),
    Close(bool),
}

#[derive(Serialize)]
struct Run<'a> {
    active: u32,
    loading: bool,
    bail: u32,
    specs: Vec<Spec<'a>>,
}

#[derive(Serialize)]
struct Spec<'a> {
    project: &'a str,
    file: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    only: Option<Vec<&'a str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skip: Option<Vec<Named<'a>>>,
}

#[derive(Serialize)]
struct Named<'a> {
    names: &'a [String],
    nth: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Message {
    Ready(IgnoredAny),
    Error(String),
    Test(TestResult),
    Result(serde_json::Value),
    Failed(String),
}

/// How a request ended.
enum Answer {
    Result(serde_json::Value),
    Failed(String),
    Ended,
    TimedOut,
    Stopped,
}

impl Session {
    /// Puts the instrumented file in the sandbox, starts Node and waits until vitest has read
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
        let name = format!("n-{}", NEXT_SESSION.fetch_add(1, Ordering::Relaxed));
        prepare(p, s, i, &name)?;
        let copy_root = p.copy_root.canonicalize()?;
        let folder = s.runtime_dir().join(&name);
        // As Node sees it, which resolves every link.
        let root = s.path_of(&runner.package_root).canonicalize()?;
        let socket = s.socket_path(&format!("{name}.sock"))?;
        let start = Start {
            socket: &socket,
            folder: &folder,
            root: &root,
            config: runner.config.as_ref().map(|config| s.path_of(config)),
            audited: &s.path_of(&p.file).canonicalize()?,
            worker: options.worker,
            active: options.active_from_start,
        };
        let launch = Launch {
            node: runner.node.clone(),
            start: serde_json::to_string(&start).map_err(io::Error::from)?,
            root,
            runtime: s.runtime_dir().to_path_buf(),
            folder,
            socket,
            copy: s.path_of(&copy_root).canonicalize()?,
            project_root: p.root.clone(),
            sandbox_root: s.path_of(&p.root),
        };
        let live = Some(launch.start(stop).await?);
        Ok(Session {
            launch,
            live,
            known: Vec::new(),
            usual: HashSet::new(),
        })
    }

    /// Runs `test_files`, given as paths in the original project or relative to its root, or
    /// without them every test file that loads the audited file. Nothing is switched on, and
    /// the notes say what was left out. The session remembers the outcome as `know` does.
    pub async fn first_run(
        &mut self,
        test_files: Option<&[PathBuf]>,
        stop: &CancellationToken,
    ) -> Result<FirstRun, SessionError> {
        let files = test_files.map(|files| files.iter().map(|f| self.launch.in_copy(f)).collect());
        let live = match self.live.take() {
            Some(live) => live,
            None => self.launch.start(stop).await?,
        };
        let live = self.live.insert(live);
        let mut finished = Vec::new();
        let request = Request::First { files };
        let (answer, _) = live.ask(&request, None, stop, &mut finished).await;
        let value = match answer {
            Answer::Result(value) => value,
            Answer::Failed(text) => return Err(SessionError::Run(text)),
            Answer::Ended | Answer::TimedOut | Answer::Stopped => {
                return Err(self.gone(stop).await);
            }
        };
        live.helpers = live.orphans(&self.launch.folder).await;
        let mut first: FirstRun = serde_json::from_value(value).map_err(io::Error::from)?;
        let launch = &self.launch;
        launch.name_files(&mut first.tests, &mut first.files);
        launch.name_failures(&mut first.errors);
        for note in &mut first.notes {
            *note = note.replace(&*launch.copy.join("").to_string_lossy(), "");
        }
        self.know(&first);
        Ok(first)
    }

    /// Tells this session what the first run of another one gave: which tests there are, and
    /// what fails without a mutant.
    pub fn know(&mut self, first: &FirstRun) {
        self.known = first.tests.iter().map(|test| test.id.clone()).collect();
        self.usual = (first.errors.iter().chain(&first.unhandled))
            .map(|failure| {
                let (file, name, text) = failure.key();
                (file.map(Path::to_path_buf), name.to_string(), text)
            })
            .collect();
    }

    /// Runs `tests` with `mutant` switched on, and nothing more once something has failed.
    ///
    /// With `loading` the mutant is on from before the test files load, and else only while a
    /// test runs. A file that loads with a mutant can have other tests than before. So then all
    /// its tests run but those of the first run that are not in `tests`.
    ///
    /// When it takes longer than `limit`, or `stop` is cancelled, or this future is dropped,
    /// Node and everything it started are killed, and the next call starts them again. That
    /// time does not count for its limit, nor does time in which other programs had all
    /// processors.
    pub async fn run(
        &mut self,
        mutant: Option<u32>,
        tests: &[TestId],
        loading: bool,
        limit: Duration,
        stop: &CancellationToken,
    ) -> JobEnd {
        if self.live.as_ref().is_some_and(|live| live.busy) {
            // The future of the job before was dropped.
            self.live = None;
        }
        let mut live = match self.live.take() {
            Some(live) => live,
            None => match self.launch.start(stop).await {
                Ok(live) => live,
                Err(SessionError::Stopped { .. }) => return stopped(Vec::new()),
                Err(error) => return failed(error.to_string()),
            },
        };
        let request = Request::Run(Run {
            active: mutant.unwrap_or(0),
            loading,
            bail: u32::from(mutant.is_some()),
            specs: self.specs(tests, loading),
        });
        let mut finished = Vec::new();
        let (answer, starved) = live.ask(&request, Some(limit), stop, &mut finished).await;
        self.launch.name_files(&mut finished, &mut []);
        let value = match answer {
            Answer::Result(value) => value,
            Answer::Failed(reason) => {
                self.live = Some(live);
                return failed(reason);
            }
            Answer::Ended => {
                return match live.node.end(END_TIME).await {
                    Ok(status) => JobEnd::Died { status, finished },
                    Err(error) => failed(error.to_string()),
                };
            }
            end @ (Answer::TimedOut | Answer::Stopped) => {
                return match live.node.end(Duration::ZERO).await {
                    Ok(_) if matches!(end, Answer::TimedOut) => JobEnd::TimedOut { finished },
                    Ok(_) => stopped(finished),
                    Err(error) => failed(error.to_string()),
                };
            }
        };
        // What a test has left running could keep the port that the next one needs.
        let left = live.end_orphans(&self.launch.folder).await;
        if left.is_empty() {
            self.live = Some(live);
        }
        match serde_json::from_value(value) {
            Ok(result) => self.judge(result, tests, loading, starved),
            Err(error) => failed(format!("the answer of the driver cannot be read: {error}")),
        }
    }

    fn judge(
        &self,
        mut result: JobResult,
        tests: &[TestId],
        loading: bool,
        starved: Duration,
    ) -> JobEnd {
        self.launch.name_files(&mut result.tests, &mut result.files);
        self.launch.name_failures(&mut result.errors);
        result.starved = starved;
        for failures in [&mut result.errors, &mut result.unhandled] {
            failures.retain(|failure| {
                let (file, name, text) = failure.key();
                !(self.usual).contains(&(file.map(Path::to_path_buf), name.to_string(), text))
            });
        }
        if result.failure().is_some() {
            result.tests.retain(|test| test.state != State::Unfinished);
            return JobEnd::Done(result);
        }
        if let Some(test) = (result.tests.iter()).find(|test| test.state == State::Unfinished) {
            let status = format!("vitest did not end {}", test.id);
            let finished = result.tests.into_iter();
            return JobEnd::Died {
                status,
                finished: finished.filter(|t| t.state != State::Unfinished).collect(),
            };
        }
        // Names say which test it is when the file loads another way, and places when not.
        let key = |id: &TestId| {
            let names = loading.then(|| (id.names.clone(), id.nth));
            let task = (!loading).then(|| id.task.clone());
            (id.project.clone(), id.file.clone(), names, task)
        };
        let there: HashSet<_> = result.tests.iter().map(|test| key(&test.id)).collect();
        let missing = tests.iter().filter(|id| !there.contains(&key(id)));
        result.missing = missing.cloned().collect();
        match result.missing.first() {
            Some(id) if !loading => failed(format!("vitest has not run {id}")),
            _ => JobEnd::Done(result),
        }
    }

    /// The test files in the order of `tests`, with which of their tests to run.
    fn specs<'a>(&'a self, tests: &'a [TestId], loading: bool) -> Vec<Spec<'a>> {
        let mut specs: Vec<Spec<'a>> = Vec::new();
        let mut places: HashMap<(&str, &Path), usize> = HashMap::new();
        for id in tests {
            let place = *places.entry((&id.project, &id.file)).or_insert_with(|| {
                specs.push(Spec {
                    project: &id.project,
                    file: self.launch.copy.join(&id.file),
                    only: (!loading).then(Vec::new),
                    skip: loading.then(Vec::new),
                });
                specs.len() - 1
            });
            if let Some(only) = &mut specs[place].only {
                only.push(&id.task);
            }
        }
        if loading {
            let asked: HashSet<&TestId> = tests.iter().collect();
            for id in self.known.iter().filter(|id| !asked.contains(id)) {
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
            None => SessionError::Run("there is no process".to_string()),
        }
    }
}

impl Launch {
    async fn start(&self, stop: &CancellationToken) -> Result<Live, SessionError> {
        for path in [&self.folder, &self.socket] {
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            match removed {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
        let temporary = self.folder.join("t");
        private_folder(&temporary)?;
        let start = self.folder.join("start.json");
        std::fs::write(&start, &self.start)?;
        let listener = UnixListener::bind(&self.socket)?;
        let mut command = Command::new(&self.node);
        command
            .arg(self.runtime.join(DRIVER))
            .arg(&start)
            .current_dir(&self.root)
            .env("PWD", &self.root)
            .env("TMPDIR", &temporary)
            .env("CHAOS_SESSION", &self.folder);
        let mut node = Node::start(command, &self.folder).map_err(|source| {
            let node = self.node.clone();
            SessionError::Start { node, source }
        })?;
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
        let (read, write) = stream.into_split();
        let mut live = Live {
            node,
            lines: BufReader::new(read).lines(),
            write,
            busy: true,
            helpers: HashSet::new(),
        };
        let first = tokio::select! {
            biased;
            first = live.next() => first,
            _ = stop.cancelled() => None,
        };
        match first {
            Some(Message::Ready(_)) => {
                live.busy = false;
                Ok(live)
            }
            Some(Message::Error(text)) => {
                live.node.end(Duration::ZERO).await?;
                Err(SessionError::Load(text))
            }
            _ => Err(live.gone(stop).await),
        }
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

    /// Makes a path in the copy relative to its root.
    fn name_file(&self, path: &mut PathBuf) {
        if let Ok(inside) = path.strip_prefix(&self.copy) {
            *path = inside.to_path_buf();
        }
    }
}

impl Live {
    async fn send(&mut self, request: &Request<'_>) -> io::Result<()> {
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        self.write.write_all(line.as_bytes()).await
    }

    /// The next message, `None` when the driver is gone.
    async fn next(&mut self) -> Option<Message> {
        let line = self.lines.next_line().await.ok()??;
        let message = serde_json::from_str(&line);
        Some(message.unwrap_or_else(|error| {
            Message::Failed(format!("a message of the driver cannot be read: {error}"))
        }))
    }

    /// Sends a request and waits for its answer. Also gives how long others kept it waiting.
    async fn ask(
        &mut self,
        request: &Request<'_>,
        limit: Option<Duration>,
        stop: &CancellationToken,
        finished: &mut Vec<TestResult>,
    ) -> (Answer, Duration) {
        self.busy = true;
        let began = Instant::now();
        let mut starved = Starved::new(&self.node.pids());
        let mut waited = Duration::ZERO;
        // An error here means that it is gone, which the reading notices too.
        let _ = self.send(request).await;
        loop {
            let left = limit.map(|limit| (limit + waited).saturating_sub(began.elapsed()));
            let look = LOOK_EVERY.min(left.unwrap_or(LOOK_EVERY));
            let message = tokio::select! {
                biased;
                message = self.next() => message,
                _ = stop.cancelled() => return (Answer::Stopped, waited),
                _ = tokio::time::sleep(look) => {
                    waited = starved.so_far(&self.node.pids());
                    if limit.is_some_and(|limit| began.elapsed() >= limit + waited) {
                        return (Answer::TimedOut, waited);
                    }
                    continue;
                }
            };
            let answer = match message {
                Some(Message::Test(test)) => {
                    finished.push(test);
                    continue;
                }
                Some(Message::Result(value)) => Answer::Result(value),
                Some(Message::Failed(text) | Message::Error(text)) => Answer::Failed(text),
                Some(Message::Ready(_)) => continue,
                None => return (Answer::Ended, waited),
            };
            self.busy = false;
            return (answer, waited);
        }
    }

    async fn orphans(&self, folder: &Path) -> HashSet<Process> {
        let (id, folder) = (self.node.id(), folder.to_path_buf());
        let look = tokio::task::spawn_blocking(move || orphans(id, &folder));
        look.await.unwrap_or_default()
    }

    async fn end_orphans(&self, folder: &Path) -> Vec<Process> {
        let (id, folder) = (self.node.id(), folder.to_path_buf());
        let keep = self.helpers.clone();
        let end = tokio::task::spawn_blocking(move || end_orphans(id, &folder, &keep));
        end.await.unwrap_or_default()
    }

    async fn gone(mut self, stop: &CancellationToken) -> SessionError {
        let time = if stop.is_cancelled() {
            Duration::ZERO
        } else {
            END_TIME
        };
        let status = match self.node.end(time).await {
            Ok(status) => status,
            Err(error) => return error,
        };
        let output = self.node.output().await;
        if stop.is_cancelled() {
            SessionError::Stopped { output }
        } else {
            SessionError::Ended { status, output }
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
