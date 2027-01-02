//! The connections with pytest and its children, and which job each message belongs to.

use super::{Job, JobEnd, JobResult, TestResult, Unfinished, signal_of};
use crate::limits::Process;
use crate::skips::SkippedGroup;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

/// What the waiting pytest process sends.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainMessage {
    Ready {
        tests: Vec<String>,
        /// Test files that skip themselves while they load. Their tests are not in `tests`.
        skipped_files: Vec<SkippedGroup>,
    },
    CollectError {
        text: String,
        places: Vec<String>,
    },
    /// The process of a job is gone.
    Exit {
        job: u32,
        status: String,
        /// What it started and that could not be ended, as process ids.
        left: Vec<libc::pid_t>,
    },
}

/// The first line of a child's connection.
#[derive(Deserialize)]
struct Hello {
    job: u32,
    pid: libc::pid_t,
}

/// The lines after that on a child's connection.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChildMessage {
    /// The next test starts. A child that ends halfway has told everything but the last.
    Test {
        /// The result of the test before it.
        previous: Option<TestResult>,
        lost_process: bool,
    },
    Result(JobResult),
    /// The plugin itself failed, with the traceback.
    Failed(String),
}

#[derive(Serialize)]
#[serde(untagged)]
enum Request<'a> {
    Run {
        job: u32,
        active: u32,
        tests: &'a [String],
        stop: bool,
    },
    Cancel {
        cancel: u32,
    },
    Close {
        close: bool,
    },
}

struct Connection {
    lines: Lines<BufReader<OwnedReadHalf>>,
    write: OwnedWriteHalf,
}

impl Connection {
    fn new(stream: UnixStream) -> Connection {
        let (read, write) = stream.into_split();
        Connection {
            lines: BufReader::new(read).lines(),
            write,
        }
    }

    /// The next message, `None` when the other side has closed the connection.
    async fn next<T: for<'a> Deserialize<'a>>(&mut self) -> io::Result<Option<T>> {
        match self.lines.next_line().await? {
            Some(line) => Ok(Some(serde_json::from_str(&line)?)),
            None => Ok(None),
        }
    }
}

/// The connection of the waiting pytest process.
pub struct MainConnection(Connection);

impl MainConnection {
    pub fn new(stream: UnixStream) -> MainConnection {
        MainConnection(Connection::new(stream))
    }

    pub async fn next(&mut self) -> io::Result<Option<MainMessage>> {
        self.0.next().await
    }
}

/// The jobs that have a process, and the way to reach pytest.
pub struct Jobs {
    requests: mpsc::UnboundedSender<String>,
    table: Mutex<Table>,
}

#[derive(Default)]
struct Table {
    last: u32,
    running: HashMap<u32, Entry>,
    /// pytest is gone, so no job can start any more.
    ended: bool,
    orphans: Orphans,
    /// What went wrong with the connections, for when a job fails.
    errors: Vec<String>,
}

impl Table {
    /// Why a job failed, with what went wrong before.
    fn failed(&self, reason: &str) -> JobEnd {
        let reason = std::iter::once(reason).chain(self.errors.iter().map(String::as_str));
        JobEnd::Failed {
            reason: reason.collect::<Vec<&str>>().join("\n"),
        }
    }

    fn note(&mut self, error: String) {
        self.errors.push(error);
        // The last ones are about the job that fails.
        let many = self.errors.len().saturating_sub(5);
        self.errors.drain(..many);
    }
}

/// What can still run when pytest is gone.
#[derive(Default)]
pub struct Orphans {
    /// The first processes of the jobs that were running.
    pub jobs: Vec<Process>,
    /// What pytest could not end.
    pub left: Vec<Process>,
}

struct Entry {
    process: Option<Process>,
    /// `None` before the first test.
    at: Option<Unfinished>,
    /// `Done` or `Failed`, when the child has said so.
    answer: Option<JobEnd>,
    end: oneshot::Sender<JobEnd>,
}

/// How long to wait after a connection that could not be accepted.
const AFTER_ERROR: std::time::Duration = std::time::Duration::from_millis(10);

const PYTEST_GONE: &str = "the pytest process that runs the jobs has ended";

impl Jobs {
    /// Starts the tasks that read and write, in `tasks`. They own the connections.
    pub fn serve(
        main: MainConnection,
        listener: UnixListener,
        tasks: &mut JoinSet<()>,
    ) -> Arc<Jobs> {
        let (requests, mut to_send) = mpsc::unbounded_channel::<String>();
        let jobs = Arc::new(Jobs {
            requests,
            table: Mutex::default(),
        });

        let Connection {
            mut lines,
            mut write,
        } = main.0;
        let table = Arc::clone(&jobs);
        tasks.spawn(async move {
            while let Some(line) = to_send.recv().await {
                // When this fails the reader below sees the end of the connection too.
                if let Err(error) = write.write_all(line.as_bytes()).await {
                    table.note(format!("writing to pytest: {error}"));
                    break;
                }
            }
        });
        let table = Arc::clone(&jobs);
        tasks.spawn(async move {
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        let message = serde_json::from_str(&line);
                        if let Ok(MainMessage::Exit { job, status, left }) = message {
                            table.finish(job, status, left);
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        table.note(format!("reading from pytest: {error}"));
                        break;
                    }
                }
            }
            table.pytest_gone();
        });
        let table = Arc::clone(&jobs);
        tasks.spawn(async move {
            // A set, so that the connections of the children close together with this task.
            let mut children = JoinSet::new();
            loop {
                let stream = match listener.accept().await {
                    Ok((stream, _)) => stream,
                    Err(error) => {
                        // About one connection that broke off, or a shortage of files that
                        // passes. The jobs after this one need the listener.
                        table.note(format!("accepting the connection of a job: {error}"));
                        tokio::time::sleep(AFTER_ERROR).await;
                        continue;
                    }
                };
                let table = Arc::clone(&table);
                children.spawn(async move {
                    // A child that breaks off has an exit status, which says more.
                    if let Err(error) = table.talk_to_child(Connection::new(stream)).await {
                        table.note(format!("the connection of a job: {error}"));
                    }
                });
                while children.try_join_next().is_some() {}
            }
        });
        jobs
    }

    /// Sends the job to pytest.
    pub fn start(&self, job: &Job) -> Running<'_> {
        let (sender, end) = oneshot::channel();
        let mut table = self.table.lock().unwrap();
        table.last += 1;
        let number = table.last;
        if table.ended {
            let _ = sender.send(table.failed(PYTEST_GONE));
        } else {
            table.running.insert(
                number,
                Entry {
                    process: None,
                    at: None,
                    answer: None,
                    end: sender,
                },
            );
            self.send(&Request::Run {
                job: number,
                active: job.active,
                tests: &job.tests,
                stop: job.stop_at_first_failure,
            });
        }
        drop(table);
        Running {
            jobs: self,
            number,
            end,
            ended: false,
        }
    }

    fn note(&self, error: String) {
        self.table.lock().unwrap().note(error);
    }

    /// Asks pytest to end in the usual way.
    pub fn close(&self) {
        self.send(&Request::Close { close: true });
    }

    fn send(&self, request: &Request) {
        let mut line = serde_json::to_string(request).expect("a request is plain data");
        line.push('\n');
        // Without a receiver pytest is gone, and `pytest_gone` ends the jobs.
        let _ = self.requests.send(line);
    }

    async fn talk_to_child(&self, mut child: Connection) -> io::Result<()> {
        let Some(hello) = child.next::<Hello>().await? else {
            return Ok(());
        };
        self.with_entry(hello.job, |entry| {
            entry.process = Process::with_id(hello.pid)
        });
        while let Some(message) = child.next::<ChildMessage>().await? {
            self.with_entry(hello.job, |entry| entry.note(message));
            // The child waits for this before it goes on, so what it has said is always
            // known when pytest reports its end.
            child.write.write_all(b"\n").await?;
        }
        Ok(())
    }

    /// What has to be ended after pytest. Gives it only once.
    pub fn orphans(&self) -> Orphans {
        std::mem::take(&mut self.table.lock().unwrap().orphans)
    }

    /// Whether no job can start any more.
    pub fn ended(&self) -> bool {
        self.table.lock().unwrap().ended
    }

    /// From now on every job fails, because pytest no longer reacts.
    pub fn give_up(&self) {
        self.pytest_gone();
    }

    fn with_entry(&self, job: u32, change: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self.table.lock().unwrap().running.get_mut(&job) {
            change(entry);
        }
    }

    /// A process that cannot be ended can still write to the project, so then this session
    /// ends as well. The result of the job was there before that and stays.
    fn finish(&self, job: u32, status: String, left: Vec<libc::pid_t>) {
        let entry = self.table.lock().unwrap().running.remove(&job);
        if !left.is_empty() {
            let left = left.into_iter().filter_map(Process::with_id);
            self.table.lock().unwrap().orphans.left.extend(left);
            // Before the answer, so that whoever gets that knows it.
            self.give_up();
        }
        if let Some(entry) = entry {
            let end = match (entry.answer, entry.at) {
                (Some(answer), _) => answer,
                (None, Some(mut at)) => {
                    at.signal = signal_of(&status);
                    JobEnd::Died { status, at }
                }
                // Before its first test, but it did not end by itself.
                (None, None) if signal_of(&status).is_some() => {
                    let at = Unfinished {
                        signal: signal_of(&status),
                        before_first: true,
                        ..Unfinished::default()
                    };
                    JobEnd::Died { status, at }
                }
                (None, None) => {
                    let table = self.table.lock().unwrap();
                    table.failed(&format!("the process of the job {status}"))
                }
            };
            // Nobody listens when the future of `Session::run` was dropped.
            let _ = entry.end.send(end);
        }
    }

    fn pytest_gone(&self) {
        let running = {
            let mut table = self.table.lock().unwrap();
            table.ended = true;
            std::mem::take(&mut table.running)
        };
        for entry in running.into_values() {
            if let Some(process) = entry.process {
                self.table.lock().unwrap().orphans.jobs.push(process);
            }
            let end = self.table.lock().unwrap().failed(PYTEST_GONE);
            let _ = entry.end.send(end);
        }
    }
}

impl Entry {
    fn note(&mut self, message: ChildMessage) {
        match message {
            ChildMessage::Test {
                previous,
                lost_process,
            } => {
                let at = self.at.get_or_insert_default();
                at.finished.extend(previous);
                at.lost_process = lost_process;
            }
            ChildMessage::Result(result) => self.answer = Some(JobEnd::Done(result)),
            ChildMessage::Failed(text) => {
                self.answer = Some(failed(&format!("the Chaos plugin failed: {text}")));
            }
        }
    }
}

fn failed(reason: &str) -> JobEnd {
    JobEnd::Failed {
        reason: reason.to_string(),
    }
}

/// A job that was sent to pytest. Dropping it before its end cancels it.
pub struct Running<'a> {
    jobs: &'a Jobs,
    number: u32,
    end: oneshot::Receiver<JobEnd>,
    ended: bool,
}

impl Running<'_> {
    pub fn number(&self) -> u32 {
        self.number
    }

    /// Waits until the job's process is gone. Can be called again after it was cancelled
    /// while waiting, not after it has returned.
    pub async fn end(&mut self) -> JobEnd {
        let end = (&mut self.end)
            .await
            .unwrap_or_else(|_| failed(PYTEST_GONE));
        self.ended = true;
        end
    }

    pub fn cancel(&self) {
        self.jobs.send(&Request::Cancel {
            cancel: self.number,
        });
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if !self.ended {
            self.cancel();
        }
    }
}
