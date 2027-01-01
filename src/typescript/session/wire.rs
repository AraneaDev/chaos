//! The messages between Chaos and the driver, and the process that answers them.

use super::files::Asked;
use super::node::Node;
use super::results::TestResult;
use super::{END_TIME, REACHED, SessionError};
use crate::limits::{Process, Starved, end_orphans, orphans, started_by};
use crate::sandbox::SessionFolder;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio_util::sync::CancellationToken;

/// How often the time that other programs took is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// How long vitest gets to tell what it knows of a worker that was stopped by a signal. One that
/// had not begun it does not notice at all.
const TELL_TIME: Duration = Duration::from_secs(1);

pub(super) struct Live {
    pub(super) node: Node,
    lines: Lines<BufReader<OwnedReadHalf>>,
    write: OwnedWriteHalf,
    /// A request was sent and not answered yet. It stays set when its future is dropped.
    pub(super) busy: bool,
    /// What the project has left running on its own, such as a server that its config or its global
    /// setup starts. `None` until a first run or a job has begun in this process: a later job can
    /// leave programs of a mutant.
    pub(super) helpers: Option<HashSet<Process>>,
    pub(super) folder: Arc<Mutex<SessionFolder>>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request<'a> {
    /// The test files there are, all of them or those of these files and folders.
    List {
        files: Option<Vec<PathBuf>>,
    },
    First(Asked),
    /// Whether the config lists projects, and this folder is in one of them.
    Lists(PathBuf),
    Extra(&'a Extra),
    /// The global setup, before a first run. The answer tells whether there is one.
    SetUp(bool),
    /// What the global setup does at the end, after a first run.
    TearDown(bool),
    Run(Run<'a>),
    Close(bool),
}

/// A test file of which only running it tells whether it uses the audited file.
#[derive(Serialize, Deserialize)]
pub(super) struct Extra {
    pub(super) project: String,
    pub(super) file: PathBuf,
    /// Its source has something that could load the audited file.
    #[serde(skip_serializing)]
    pub(super) likely: bool,
}

#[derive(Serialize)]
pub(super) struct Run<'a> {
    pub(super) active: u32,
    pub(super) loading: bool,
    pub(super) bail: u32,
    /// Nothing runs after this, so the global setup ends with it and counts as vitest counts it.
    pub(super) last: bool,
    pub(super) specs: Vec<Spec<'a>>,
}

#[derive(Serialize)]
pub(super) struct Spec<'a> {
    pub(super) project: &'a str,
    pub(super) file: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) only: Option<Vec<&'a str>>,
    /// For each of `only` the mutant that is on while it runs, when that is not the same for all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) each: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) skip: Option<Vec<Named<'a>>>,
}

#[derive(Serialize)]
pub(super) struct Named<'a> {
    pub(super) names: &'a [String],
    pub(super) nth: u32,
}

#[derive(Deserialize)]
pub(super) struct Ready {
    /// The project has a global setup.
    pub(super) setup: bool,
    /// The temporary folders of vitest itself, which it writes once.
    pub(super) own: Vec<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Message {
    Ready(Ready),
    Error(String),
    Test(TestResult),
    /// A worker was stopped by this signal, which vitest did not send.
    Signal(i32),
    Result(serde_json::Value),
    Failed(String),
    NoTests(String),
    NoSetup(String),
}

/// How a request ended.
pub(super) enum Answer {
    Result(serde_json::Value),
    Failed(String),
    /// The runner has no test file among those that were asked for, or none at all.
    NoTests(String),
    /// The global setup of the project fails.
    NoSetup(String),
    Ended,
    /// A worker was stopped by a signal, and vitest does not go on.
    Signal(i32),
    TimedOut,
    Stopped,
}

impl Live {
    pub(super) fn new(node: Node, stream: UnixStream, folder: SessionFolder) -> Live {
        let (read, write) = stream.into_split();
        Live {
            node,
            lines: BufReader::new(read).lines(),
            write,
            busy: true,
            helpers: None,
            folder: Arc::new(Mutex::new(folder)),
        }
    }

    /// Deletes what the job before has left, on a thread that may block. False when a test has put
    /// something else in the place of the folder of this session, which then is of no use.
    pub(super) async fn clear(&self) -> bool {
        let folder = Arc::clone(&self.folder);
        let clearing = tokio::task::spawn_blocking(move || {
            let mut folder = folder.lock().unwrap_or_else(PoisonError::into_inner);
            folder.clear(REACHED);
            folder.is_in_place()
        });
        clearing.await.unwrap_or(false)
    }

    pub(super) async fn send(&mut self, request: &Request<'_>) -> io::Result<()> {
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        self.write.write_all(line.as_bytes()).await
    }

    /// The next message, `None` when the driver is gone.
    pub(super) async fn next(&mut self) -> Option<Message> {
        let line = self.lines.next_line().await.ok()??;
        let message = serde_json::from_str(&line);
        Some(message.unwrap_or_else(|error| {
            Message::Failed(format!("a message of the driver cannot be read: {error}"))
        }))
    }

    /// Sends a request and waits for its answer. Also gives how long others kept it waiting.
    pub(super) async fn ask(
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
        let mut signal: Option<(i32, Instant)> = None;
        // A driver that hangs does not read, and a long request then does not fit.
        tokio::select! {
            biased;
            // An error here means that it is gone, which the reading notices too.
            _ = self.send(request) => {}
            _ = stop.cancelled() => return (Answer::Stopped, waited),
            _ = tokio::time::sleep(limit.unwrap_or(Duration::MAX)) => {
                return (Answer::TimedOut, waited);
            }
        }
        loop {
            let left = limit.map(|limit| (limit + waited).saturating_sub(began.elapsed()));
            let look = LOOK_EVERY.min(left.unwrap_or(LOOK_EVERY));
            let message = tokio::select! {
                biased;
                message = self.next() => message,
                _ = stop.cancelled() => return (Answer::Stopped, waited),
                _ = tokio::time::sleep(look) => {
                    if let Some((signal, at)) = signal
                        && at.elapsed() >= TELL_TIME
                    {
                        return (Answer::Signal(signal), waited);
                    }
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
                Some(Message::Signal(number)) => {
                    signal.get_or_insert((number, Instant::now()));
                    continue;
                }
                Some(Message::Result(value)) => Answer::Result(value),
                Some(Message::Failed(text) | Message::Error(text)) => Answer::Failed(text),
                Some(Message::NoTests(text)) => Answer::NoTests(text),
                Some(Message::NoSetup(text)) => Answer::NoSetup(text),
                Some(Message::Ready(_)) => continue,
                None => {
                    return (
                        signal.map_or(Answer::Ended, |(s, _)| Answer::Signal(s)),
                        waited,
                    );
                }
            };
            self.busy = false;
            return (answer, waited);
        }
    }

    pub(super) async fn orphans(&self, folder: &Path) -> HashSet<Process> {
        let (id, folder) = (self.node.id(), folder.to_path_buf());
        let look = tokio::task::spawn_blocking(move || orphans(id, &folder));
        look.await.unwrap_or_default()
    }

    /// Call this right before a job. Without a first run in this process, all that it has started
    /// by then is of the project. When it has started with a mutant on, that can be the work of the
    /// mutant, and then no other one ever runs in here.
    pub(super) async fn note_helpers(&mut self, folder: &Path) {
        if self.helpers.is_none() {
            let (id, folder) = (self.node.id(), folder.to_path_buf());
            let look = tokio::task::spawn_blocking(move || started_by(id, &folder));
            self.helpers = Some(look.await.unwrap_or_default());
        }
    }

    pub(super) async fn end_orphans(&self, folder: &Path) -> Vec<Process> {
        let (id, folder) = (self.node.id(), folder.to_path_buf());
        let keep = self.helpers.clone().unwrap_or_default();
        let end = tokio::task::spawn_blocking(move || end_orphans(id, &folder, &keep));
        end.await.unwrap_or_default()
    }

    pub(super) async fn gone(mut self, stop: &CancellationToken) -> SessionError {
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
