//! One pytest process that has collected the tests and runs every job in a forked child.
//!
//! Starting Python, pytest and the project takes far longer than most tests, so it happens
//! once. `chaos_plugin.py` is the other side of the connection.

mod wire;

use crate::limits::{Process, Waiting, end_strays, end_tree};
use crate::project::{Project, SetupError};
use crate::python::instrument::Instrumented;
use crate::sandbox::{JobFolders, Sandbox};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::UnixListener;
use tokio::process::{Child, Command};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use wire::{Jobs, MainConnection, MainMessage, Orphans};

/// The files Python needs, under the names they get in the runtime folder.
const PYTHON_FILES: [(&str, &str); 5] = [
    ("chaos_runtime.py", include_str!("chaos_runtime.py")),
    ("chaos_imports.py", include_str!("chaos_imports.py")),
    ("chaos_plugin.py", include_str!("chaos_plugin.py")),
    ("chaos_starts.py", include_str!("chaos_starts.py")),
    ("sitecustomize.py", include_str!("chaos_sitecustomize.py")),
];
/// How much of pytest's output is kept for error messages.
const OUTPUT_LIMIT: usize = 64 * 1024;
/// How long the project gets to clean up at the end of a session.
const CLEAN_UP_TIME: Duration = Duration::from_secs(5);
/// The same when the user has cancelled, who should not have to wait.
const STOPPED_CLEAN_UP_TIME: Duration = Duration::from_millis(500);
/// How long pytest gets to stop everything once its connection is closed.
const END_TIME: Duration = Duration::from_secs(3);
/// The same when the user has cancelled.
const STOPPED_END_TIME: Duration = Duration::from_secs(1);
/// How long pytest gets to end a job that was cancelled. Longer than the 2 seconds that
/// `_end_group` in `chaos_plugin.py` may take, or what the job has reported gets lost.
const JOB_END_TIME: Duration = Duration::from_secs(3);

/// Several sessions can share one sandbox, and need different file names.
static NEXT_SESSION: AtomicU32 = AtomicU32::new(1);
/// Sessions can also start at the same moment. Held while one changes the sandbox.
static PREPARING: Mutex<()> = Mutex::new(());

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Setup(#[from] SetupError),
    #[error("Cannot prepare the pytest session: {0}")]
    Prepare(#[from] io::Error),
    #[error("Cannot start the interpreter {}: {source}", .python.display())]
    Start { python: PathBuf, source: io::Error },
    #[error("pytest could not load the tests:\n{text}")]
    Collect {
        text: String,
        /// What could not be loaded, as the start of a test id: `tests/test_a.py`, or a
        /// folder or class.
        places: Vec<String>,
    },
    #[error("Cannot read the first message of pytest: {source}. Its output:\n{output}")]
    Unreadable { source: io::Error, output: String },
    #[error("pytest ended before it had loaded the tests ({status}):\n{output}")]
    Ended { status: String, output: String },
    #[error("{}", still_running(.processes))]
    StillRunning { processes: Vec<Process> },
    #[error("Stopped before pytest had loaded the tests. Its output so far:\n{output}")]
    Stopped { output: String },
}

/// What to tell when processes cannot be ended.
pub fn still_running(processes: &[Process]) -> String {
    let ids: Vec<String> = processes.iter().map(|p| p.pid.to_string()).collect();
    format!(
        "Processes that the tests started cannot be ended: {}. They can change the next results",
        ids.join(", ")
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestResult {
    pub id: String,
    /// Also for skipped tests and expected failures, as pytest counts them.
    pub passed: bool,
    /// It was skipped or failed as expected. With another mutant active it may do neither.
    pub skipped: bool,
    /// The end of pytest's description of the failure, empty when it passed.
    pub message: String,
    pub millis: u64,
    /// Ids of the mutants the test reached, also through fixtures it shares with other
    /// tests and through processes it started.
    ///
    /// This depends on the tests that ran before it in the same job. When one of those has
    /// filled a cache, such as `functools.lru_cache`, this test no longer reaches what is
    /// behind it. Only a job with this test alone tells what it reaches by itself.
    pub reached: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct JobResult {
    pub tests: Vec<TestResult>,
    /// Ids reached while the audited file was being loaded, and everything reached before
    /// the first job, such as by the top of a test file or a list of parameters.
    pub loading: Vec<u32>,
    pub loaded: Vec<LoadedFile>,
    pub peak_bytes: u64,
    /// Something could not be measured: a process loaded the audited file without finding
    /// its job, or kept the mutant from the start of the session while this job has another.
    /// Also set when a Python was started that may have loaded the original project.
    pub lost_process: bool,
}

/// A file that was loaded as the audited module.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LoadedFile {
    pub path: PathBuf,
    /// The token of the instrumented file. `None` is another copy, without switches.
    pub token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub active: u32,
    /// Run in this order. Ids as in `Session::tests`.
    pub tests: Vec<String>,
    pub stop_at_first_failure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEnd {
    Done(JobResult),
    /// The process of the job ended by itself while a test was running.
    Died {
        status: String,
        at: Unfinished,
    },
    /// It was cancelled. `at` is `None` when its first test had not started yet.
    Stopped {
        at: Option<Unfinished>,
    },
    /// The job could not be run, which says nothing about its tests.
    Failed {
        reason: String,
    },
}

/// How far a job came. The test that was running is the one after `finished`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unfinished {
    pub finished: Vec<TestResult>,
    /// As in `JobResult`, for the finished tests.
    pub lost_process: bool,
}

pub struct Session {
    tests: Vec<String>,
    known: HashSet<String>,
    /// `<runtime>/s-<n>`.
    folders: JobFolders,
    /// As it was when it had loaded the project.
    waiting: Waiting,
    jobs: Arc<Jobs>,
    /// The connections. Dropping them makes pytest stop itself and everything it started.
    connections: JoinSet<()>,
    pytest: Pytest,
}

impl Session {
    /// Puts the instrumented file in the sandbox, starts pytest and waits until it has
    /// collected `test_files`, given as paths in the original project or relative to its
    /// root. An empty list leaves the choice to pytest. `active_from_start` is the mutant
    /// that is switched on while the project loads, 0 for none.
    ///
    /// A project can hang while it loads, so `stop` ends the wait. Must run in a tokio
    /// runtime with IO and time enabled.
    pub async fn start(
        p: &Project,
        s: &Sandbox,
        i: &Instrumented,
        test_files: &[PathBuf],
        active_from_start: u32,
        stop: CancellationToken,
    ) -> Result<Session, SessionError> {
        Session::start_and_tell(p, s, i, test_files, active_from_start, stop, |_| {}).await
    }

    /// As `start`, and tells the id of the pytest process as soon as there is one.
    pub async fn start_and_tell(
        p: &Project,
        s: &Sandbox,
        i: &Instrumented,
        test_files: &[PathBuf],
        active_from_start: u32,
        stop: CancellationToken,
        started: impl FnOnce(libc::pid_t),
    ) -> Result<Session, SessionError> {
        let name = format!("s-{}", NEXT_SESSION.fetch_add(1, Ordering::Relaxed));
        prepare(p, s, i, &name)?;
        let folder = s.runtime_dir().join(&name);
        let temporary = folder.join("t");
        private_folder(&folder)?;
        let folders = JobFolders::open(&folder)?;
        private_folder(&temporary)?;
        let listener = UnixListener::bind(s.socket_path(&format!("{name}.sock"))?)?;

        let mut command = Command::new(&p.python);
        command
            .args(pytest_arguments(p, s, test_files))
            .current_dir(s.root())
            .env("PWD", s.root())
            .env("PYTHONPATH", python_path(s.runtime_dir()))
            // An environment inside the project is used from there, and nothing may be
            // written to it.
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("TMPDIR", &temporary)
            .env("CHAOS_SESSION", &folder)
            .env("CHAOS_JOB", {
                let mut job = std::ffi::OsString::from(format!("{active_from_start}:"));
                job.push(folder.join("reached"));
                job
            });
        if std::env::var_os("PYTHONHASHSEED").is_none() {
            // The order of sets may decide names and order of tests, and those have to be
            // the same in every session of an audit.
            command.env("PYTHONHASHSEED", "0");
        }
        let mut pytest = Pytest::start(command, &folder).map_err(|source| SessionError::Start {
            python: p.python.clone(),
            source,
        })?;
        started(pytest.id);

        let answer = {
            let first = async {
                let (stream, _) = listener.accept().await?;
                let mut main = MainConnection::new(stream);
                let message = main.next().await?;
                io::Result::Ok((main, message))
            };
            tokio::pin!(first);
            tokio::select! {
                biased;
                answer = &mut first => Some(answer),
                _ = stop.cancelled() => None,
                // Its last words may still be on their way.
                _ = pytest.child.wait() => {
                    tokio::time::timeout(Duration::from_millis(200), &mut first).await.ok()
                }
            }
        };
        // The connection is closed here in every case but the first, which is what makes
        // pytest stop itself and what it started.
        let (main, tests) = match answer {
            Some(Ok((main, Some(MainMessage::Ready(tests))))) => (main, tests),
            Some(Ok((main, Some(MainMessage::CollectError { text, places })))) => {
                pytest.clean_up(&stop).await;
                drop(main);
                pytest.end(end_time(&stop)).await;
                pytest.end_rest().await?;
                return Err(SessionError::Collect { text, places });
            }
            Some(Err(source)) => {
                drop(listener);
                pytest.end(END_TIME).await;
                pytest.end_rest().await?;
                let output = pytest.output().await;
                return Err(SessionError::Unreadable { source, output });
            }
            _ => {
                // A plugin that only connects now must not wait for an answer.
                drop(listener);
                let status = pytest.end(end_time(&stop)).await;
                pytest.end_rest().await?;
                let output = pytest.output().await;
                return Err(if stop.is_cancelled() {
                    SessionError::Stopped { output }
                } else {
                    SessionError::Ended { status, output }
                });
            }
        };

        let id = pytest.id;
        let waiting = tokio::task::spawn_blocking(move || Waiting::look(id)).await;
        let mut connections = JoinSet::new();
        let jobs = Jobs::serve(main, listener, &mut connections);
        Ok(Session {
            known: tests.iter().cloned().collect(),
            tests,
            folders,
            waiting: waiting.unwrap_or_default(),
            jobs,
            connections,
            pytest,
        })
    }

    /// The ids of the collected tests, in pytest's order.
    pub fn tests(&self) -> &[String] {
        &self.tests
    }

    /// The id of the pytest process.
    pub fn pytest(&self) -> libc::pid_t {
        self.pytest.id
    }

    /// What pytest and everything it started were like when it had loaded the project.
    pub fn waiting(&self) -> &Waiting {
        &self.waiting
    }

    /// Runs one job. Calls may overlap, every job has its own process. When `stop` is
    /// cancelled, or this future is dropped, the job and everything it started are killed.
    pub async fn run(&self, job: Job, stop: CancellationToken) -> JobEnd {
        // In the waiting process an unknown id would be an error in the middle of a job.
        if let Some(unknown) = job.tests.iter().find(|id| !self.known.contains(*id)) {
            return JobEnd::Failed {
                reason: format!("this session has no test {unknown}"),
            };
        }
        if stop.is_cancelled() {
            return JobEnd::Stopped { at: None };
        }
        let mut running = self.jobs.start(&job);
        let end = tokio::select! {
            biased;
            end = running.end() => end,
            _ = stop.cancelled() => {
                running.cancel();
                // A pytest that no longer reacts must not keep Chaos waiting.
                match tokio::time::timeout(JOB_END_TIME, running.end()).await {
                    Ok(JobEnd::Died { at, .. }) => JobEnd::Stopped { at: Some(at) },
                    // It had just ended, so there is a result after all.
                    Ok(JobEnd::Done(result)) => JobEnd::Done(result),
                    Ok(_) => JobEnd::Stopped { at: None },
                    Err(_) => {
                        self.jobs.give_up();
                        JobEnd::Stopped { at: None }
                    }
                }
            }
        };
        // Tests can leave a lot of data.
        self.folders.remove(format!("j{}", running.number())).await;
        end
    }

    /// Whether pytest is gone or no longer reacts, so that no job can run any more.
    pub fn ended(&self) -> bool {
        self.jobs.ended()
    }

    /// Lets pytest end in the usual way, with at most 5 seconds for the project to clean up.
    /// Then stops what is left, and waits until it is gone. Dropping a session stops
    /// everything as well, and keeps the thread waiting for that.
    pub async fn close(self) {
        let _ = self.close_or_stop(&CancellationToken::new()).await;
    }

    /// As `close`, but once `stop` is cancelled the project gets no more than a moment.
    /// The error tells what could not be ended.
    pub async fn close_or_stop(mut self, stop: &CancellationToken) -> Result<(), SessionError> {
        if !self.jobs.ended() {
            self.jobs.close();
            self.pytest.clean_up(stop).await;
        }
        self.connections.shutdown().await;
        self.pytest.orphans = self.jobs.orphans();
        self.pytest.end(end_time(stop)).await;
        self.pytest.end_rest().await
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // For when it was not closed. `Pytest` ends them after itself.
        self.jobs.give_up();
        let Orphans { jobs, left } = self.jobs.orphans();
        self.pytest.orphans.jobs.extend(jobs);
        self.pytest.orphans.left.extend(left);
    }
}

/// The pytest process, started in a process group of its own.
struct Pytest {
    child: Child,
    /// Also that of its group. Another process can have it once this one was waited for.
    id: libc::pid_t,
    /// The folder of the session, which everything below it has in its environment.
    folder: PathBuf,
    /// What has to be ended after it.
    orphans: Orphans,
    /// `end_rest` has been there.
    rest_ended: bool,
    output: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

/// On Linux the waiting pytest is killed when Chaos dies without cleaning up, for example
/// by SIGKILL, before the plugin has its connection: from then on the plugin notices the
/// lost connection itself and ends what it started, so it clears this request. The signal
/// comes when the thread that started it ends; that is a thread of the runtime, which
/// lives as long as Chaos does.
#[cfg(target_os = "linux")]
fn end_with_parent(command: &mut Command) {
    let parent = libc::pid_t::try_from(std::process::id()).unwrap_or(0);
    // SAFETY: between fork and exec the closure only makes the async-signal-safe calls
    // prctl and getppid, and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            // Chaos may have died before the call above.
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn end_with_parent(_command: &mut Command) {}

impl Pytest {
    fn start(mut command: Command, folder: &Path) -> io::Result<Pytest> {
        // One pipe for both, so that the text stays in order. Chaos's own output can carry
        // MCP messages, so nothing may end up there.
        let (read, write) = io::pipe()?;
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(write.try_clone()?)
            .stderr(write);
        end_with_parent(&mut command);
        let child = command.spawn()?;
        // It holds the write end of the pipe, which would keep the reader waiting.
        drop(command);
        let id = child.id().map_or(0, |id| id as libc::pid_t);
        let pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(read.into())?;
        let output = Arc::new(Mutex::new(Vec::new()));
        let reader = tokio::spawn(keep_end(pipe, Arc::clone(&output)));
        Ok(Pytest {
            child,
            id,
            folder: folder.to_path_buf(),
            orphans: Orphans::default(),
            rest_ended: false,
            output,
            reader,
        })
    }

    /// Waits while the project cleans up, but not for long.
    async fn clean_up(&mut self, stop: &CancellationToken) {
        let cut_off = async {
            stop.cancelled().await;
            tokio::time::sleep(STOPPED_CLEAN_UP_TIME).await;
        };
        tokio::select! {
            _ = self.child.wait() => {}
            _ = tokio::time::sleep(CLEAN_UP_TIME) => {}
            _ = cut_off => {}
        }
    }

    /// Waits until it has ended, which it does by itself when its connection is closed.
    /// A project that keeps Python from reacting is killed. Returns how it ended.
    async fn end(&mut self, limit: Duration) -> String {
        if let Ok(Ok(status)) = tokio::time::timeout(limit, self.child.wait()).await {
            return status.to_string();
        }
        let id = self.id;
        let left = tokio::task::spawn_blocking(move || end_tree(id)).await;
        self.orphans.left.extend(left.unwrap_or_default());
        match self.child.wait().await {
            Ok(status) => status.to_string(),
            Err(error) => error.to_string(),
        }
    }

    /// Ends what can still run after `end`. pytest ends everything it has started as its
    /// last act, but a project can have kept it from getting there.
    async fn end_rest(&mut self) -> Result<(), SessionError> {
        let Orphans { jobs, left } = std::mem::take(&mut self.orphans);
        let folder = self.folder.clone();
        let end = move || end_strays(&left, &jobs, &folder);
        let processes = tokio::task::spawn_blocking(end).await.unwrap_or_default();
        self.rest_ended = true;
        if processes.is_empty() {
            Ok(())
        } else {
            Err(SessionError::StillRunning { processes })
        }
    }

    /// The end of what it printed. Call it when the process has ended.
    async fn output(&mut self) -> String {
        // A process that pytest left behind can keep the pipe open.
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await;
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }
}

impl Drop for Pytest {
    fn drop(&mut self) {
        // Without an id it was waited for, and another process can have it now.
        if self.child.id().is_some() {
            let left = end_tree(self.id);
            self.orphans.left.extend(left);
        }
        if !self.rest_ended {
            end_strays(&self.orphans.left, &self.orphans.jobs, &self.folder);
        }
    }
}

fn end_time(stop: &CancellationToken) -> Duration {
    if stop.is_cancelled() {
        STOPPED_END_TIME
    } else {
        END_TIME
    }
}

/// Reads to the end, so that pytest never blocks on a full pipe, and keeps the last part.
async fn keep_end(mut pipe: impl AsyncRead + Unpin, kept: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = vec![0; 8192];
    while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
        let mut kept = kept.lock().unwrap();
        kept.extend_from_slice(&chunk[..count]);
        let too_many = kept.len().saturating_sub(OUTPUT_LIMIT);
        kept.drain(..too_many);
    }
}

fn private_folder(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// What `chaos_imports.py` reads.
#[derive(Serialize)]
struct PythonConfig<'a> {
    original: &'a Path,
    copy: &'a Path,
    root: &'a Path,
    file: &'a Path,
    line_map: &'a [u32],
}

/// Puts the instrumented file and the Python files in place. A second session in the same
/// sandbox finds them there, and they are left alone while the first one may read them.
fn prepare(p: &Project, s: &Sandbox, i: &Instrumented, session: &str) -> Result<(), SessionError> {
    // Nothing is kept in the lock, so a panic elsewhere does not matter.
    let _preparing = PREPARING.lock().unwrap_or_else(|e| e.into_inner());
    let copy_root = p.copy_root.canonicalize()?;
    let file = s.path_of(&p.file);
    if std::fs::read(&file)? != i.source.as_bytes() {
        s.replace_file(&p.file, &i.source)?;
    }
    let runtime = s.runtime_dir();
    private_folder(&runtime.join("chaos-jobs"))?;
    let config = serde_json::to_string(&PythonConfig {
        original: &copy_root,
        copy: &s.path_of(&copy_root),
        root: s.root(),
        file: &file,
        line_map: &i.line_map,
    })
    .map_err(io::Error::from)?;
    let config = ("chaos-config.json", config.as_str());
    for (name, text) in PYTHON_FILES.into_iter().chain([config]) {
        let path = runtime.join(name);
        if std::fs::read(&path).is_ok_and(|old| old == text.as_bytes()) {
            continue;
        }
        // Renamed into place, so that a process that starts now never reads half a file.
        let unfinished = runtime.join(format!("{name}.{session}"));
        std::fs::write(&unfinished, text)?;
        std::fs::rename(&unfinished, &path)?;
    }
    Ok(())
}

fn pytest_arguments(p: &Project, s: &Sandbox, test_files: &[PathBuf]) -> Vec<std::ffi::OsString> {
    // Nothing about other plugins, see `_OPTIONS` in `chaos_plugin.py`.
    let mut arguments: Vec<std::ffi::OsString> = ["-m", "pytest", "-p", "chaos_plugin", "-q"]
        .map(Into::into)
        .into();
    // Without settings in the project, pytest would take the folder the test files have in
    // common, and the ids would depend on which files are given.
    let mut rootdir = std::ffi::OsString::from("--rootdir=");
    rootdir.push(s.root());
    arguments.push(rootdir);
    arguments.extend(
        test_files
            .iter()
            .map(|file| s.path_of(&p.root.join(file)).into_os_string()),
    );
    arguments
}

/// The runtime folder first, then what the user already had.
fn python_path(runtime: &Path) -> std::ffi::OsString {
    let mut path = runtime.as_os_str().to_os_string();
    if let Some(usual) = std::env::var_os("PYTHONPATH").filter(|value| !value.is_empty()) {
        path.push(":");
        path.push(usual);
    }
    path
}
