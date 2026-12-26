//! A Python process that has imported the modules from outside the project once, and forks
//! the pytest sessions for mutants that work while the project loads.
//!
//! `chaos_warm.py` is the other side. It never loads anything of the project itself, so
//! each forked session loads the project, with its mutant, as a new one would.

use super::{
    Forked, MODULES, NEXT_SESSION, Pytest, STOPPED_END_TIME, SessionError, end_time, environment,
    prepare,
};
use crate::limits::{Process, Waiting};
use crate::process::private_folder;
use crate::project::Project;
use crate::python::instrument::Instrumented;
use crate::sandbox::Sandbox;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Interest, Lines};
use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::Command;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Why a waiting process that did start cannot be used. For the report.
pub mod unusable {
    pub const THREADS: &str =
        "a module the tests import starts a thread, and such a process cannot be forked safely";
    pub const PROCESSES: &str = "a module the tests import starts a process";
    pub const AUDITED: &str = "the audited file is loaded together with the installed modules";
    pub const FILES: &str = "a session left files in the temporary folder of the process that \
         had imported the installed modules";
    pub const AGAIN: &str = "a module the tests import did something else when it was imported \
         again";
}

/// What a fork gets back when a session before it left files where the next would see them.
pub const LEFT_FILES: &str = "files";

/// How starting it went.
pub enum WarmStart {
    Ready(Box<Warm>),
    /// It works, but forking it would not give the sessions Chaos needs.
    Unusable(&'static str),
    /// It ended, or did not answer in time. The text is for a person who looks into it.
    Failed(String),
    Stopped,
}

/// What the waiting process sends.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Message {
    Ready(Ready),
    Unusable(String),
    Started(libc::pid_t),
    Failed(String),
    Ended { pid: libc::pid_t, status: String },
}

#[derive(Debug, Deserialize)]
struct Ready {
    /// Wall time of the imports.
    seconds: f64,
    /// The same of a first pass, when it started anew to leave packages out.
    #[serde(default)]
    first_pass: f64,
    #[serde(default)]
    modules: usize,
    /// Packages left out, with the reason.
    #[serde(default)]
    left_out: BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Request<'a> {
    start: Start<'a>,
}

/// Bytes and not text: paths need not be UTF-8.
#[derive(Serialize)]
struct Start<'a> {
    arguments: Vec<&'a [u8]>,
    environment: Vec<(&'a str, &'a [u8])>,
    folder: &'a [u8],
}

type Reply = Result<(libc::pid_t, watch::Receiver<Option<String>>), String>;

/// What the reader of the connection hands on.
#[derive(Default)]
struct Replies {
    /// For the one fork that may be asked at a time.
    pending: Mutex<Option<oneshot::Sender<Reply>>>,
    /// How each forked process ended, once the waiting process has told.
    ended: Mutex<HashMap<libc::pid_t, watch::Sender<Option<String>>>>,
}

pub struct Warm {
    /// Wall time of the imports, which each forked session saves.
    pub import_time: Duration,
    /// Wall time of the imports before it started anew without packages to leave out.
    pub first_pass: Duration,
    /// Packages it has not imported: they start a thread, keep a file open or load native
    /// code where threads cannot be seen, or need such a package. With the reason.
    pub left_out: BTreeMap<String, String>,
    /// How many modules it imported.
    pub modules: usize,
    /// Resident memory once it was ready, which it keeps while it waits.
    pub memory: u64,
    process: Pytest,
    write: tokio::sync::Mutex<OwnedWriteHalf>,
    replies: Arc<Replies>,
    reader: JoinHandle<()>,
}

type Answer = io::Result<(
    Lines<BufReader<OwnedReadHalf>>,
    OwnedWriteHalf,
    Option<Message>,
)>;

/// A waiting process that has been started and imports, before it has said that it is ready.
pub struct Pending {
    process: Pytest,
    answer: oneshot::Receiver<Answer>,
    got: Option<Answer>,
    accepting: JoinHandle<()>,
    /// Until it has said how its imports went, or has ended.
    importing: Arc<AtomicBool>,
}

impl Warm {
    /// Starts the process, which imports the modules of `modules` (written by a session
    /// with nothing active, see `Session::imported_modules`) and then waits. It leaves out
    /// the packages of `left_out` from the start, which another one found.
    pub async fn start(
        p: &Project,
        s: &Sandbox,
        i: &Instrumented,
        wanted: (&[u8], &BTreeMap<String, String>),
        stop: CancellationToken,
        started: impl FnOnce(libc::pid_t),
    ) -> Result<WarmStart, SessionError> {
        let pending = Warm::spawn(p, s, i, wanted)?;
        started(pending.pid());
        pending.ready(stop).await
    }

    /// As `start`, without waiting: it imports while Chaos goes on.
    pub fn spawn(
        p: &Project,
        s: &Sandbox,
        i: &Instrumented,
        (modules, left_out): (&[u8], &BTreeMap<String, String>),
    ) -> Result<Pending, SessionError> {
        let name = format!("w-{}", NEXT_SESSION.fetch_add(1, Ordering::Relaxed));
        prepare(p, s, i, &name)?;
        let folder = s.runtime_dir().join(&name);
        let temporary = folder.join("t");
        private_folder(&folder)?;
        private_folder(&temporary)?;
        let listing = folder.join(MODULES);
        std::fs::write(&listing, modules)?;
        let socket = s.socket_path(&format!("{name}.sock"))?;
        let listener = UnixListener::bind(&socket)?;

        let mut command = Command::new(&p.python);
        command
            .args(["-m".as_ref(), "chaos_warm".as_ref(), socket.as_os_str()])
            .arg(&listing)
            .args(
                (!left_out.is_empty())
                    .then(|| serde_json::json!({"left_out": left_out, "last": false}).to_string()),
            )
            .current_dir(s.root())
            // No job, and the folder of no session: nothing here may count for one.
            .envs(environment(s, &temporary, &folder, 0));
        let process = Pytest::start(command, &folder).map_err(|source| SessionError::Start {
            python: p.python.clone(),
            source,
        })?;
        let (tell, answer) = oneshot::channel();
        let importing = Arc::new(AtomicBool::new(true));
        let imported = importing.clone();
        let accepting = tokio::spawn(async move {
            let first = async {
                let (stream, _) = listener.accept().await?;
                let (read, write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                let line = lines.next_line().await?.unwrap_or_default();
                io::Result::Ok((lines, write, serde_json::from_str::<Message>(&line).ok()))
            };
            let first = first.await;
            imported.store(false, Ordering::Relaxed);
            let _ = tell.send(first);
        });
        Ok(Pending {
            process,
            answer,
            got: None,
            accepting,
            importing,
        })
    }

    /// The process id of the waiting process.
    pub fn pid(&self) -> libc::pid_t {
        self.process.id
    }

    /// What the processes forked from it have in their environment, and itself.
    pub(super) fn leftovers(&self) -> (PathBuf, Process) {
        let process = Process::with_id(self.process.id).unwrap_or(Process {
            pid: self.process.id,
            start: 0,
        });
        (self.process.folder.clone(), process)
    }

    /// Forks a process that turns into `python -m pytest arguments`, in `folder`, with
    /// these environment variables set. Gives its handle and the end of the pipe that it
    /// writes its output to.
    pub(super) async fn fork(
        &self,
        arguments: &[OsString],
        variables: &[(&'static str, OsString)],
        folder: &Path,
    ) -> Result<(Forked, io::PipeReader), String> {
        let request = Request {
            start: Start {
                arguments: arguments.iter().map(|a| a.as_bytes()).collect(),
                environment: (variables.iter())
                    .map(|(name, value)| (*name, value.as_bytes()))
                    .collect(),
                folder: folder.as_os_str().as_bytes(),
            },
        };
        let mut line = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let (read, write) = io::pipe().map_err(|e| e.to_string())?;
        let mut connection = self.write.lock().await;
        let (tell, told) = oneshot::channel();
        *self.replies.pending.lock().unwrap() = Some(tell);
        send_with(&mut connection, &line, OwnedFd::from(write))
            .await
            .map_err(|e| e.to_string())?;
        let (pid, ended) = told
            .await
            .map_err(|_| "the waiting process has ended".to_string())??;
        Ok((Forked::new(pid, ended), read))
    }

    /// Ends it, and what is left of the sessions forked from it, which should be closed by
    /// now. Once `stop` is cancelled it gets no more than a moment.
    pub async fn close_or_stop(self, stop: &CancellationToken) -> Result<(), SessionError> {
        let Warm {
            mut process,
            write,
            reader,
            ..
        } = self;
        // Without its connection it ends by itself.
        drop(write);
        process.end(end_time(stop)).await;
        reader.abort();
        process.end_rest().await
    }
}

impl Pending {
    /// True until it has said how its imports went: then it only waits.
    pub fn importing(&self) -> Arc<AtomicBool> {
        self.importing.clone()
    }

    pub fn pid(&self) -> libc::pid_t {
        self.process.id
    }

    /// Whether it has said how its imports went, so that `ready` does not wait for them.
    pub fn has_answered(&mut self) -> bool {
        if self.got.is_none() {
            match self.answer.try_recv() {
                Ok(answer) => self.got = Some(answer),
                Err(oneshot::error::TryRecvError::Empty) => return false,
                Err(oneshot::error::TryRecvError::Closed) => return true,
            }
        }
        true
    }

    /// Waits until it is ready, or has ended, or `stop` is cancelled.
    pub async fn ready(mut self, stop: CancellationToken) -> Result<WarmStart, SessionError> {
        let answer = match self.got.take() {
            Some(answer) => Some(answer),
            None => {
                let answer = &mut self.answer;
                tokio::select! {
                    biased;
                    answer = &mut *answer => answer.ok(),
                    _ = stop.cancelled() => None,
                    _ = self.process.handle.wait() => {
                        let late = tokio::time::timeout(Duration::from_millis(200), answer).await;
                        late.ok().and_then(Result::ok)
                    }
                }
            }
        };
        self.accepting.abort();
        let mut process = self.process;
        let failed = match answer {
            Some(Ok((lines, write, Some(Message::Ready(ready))))) => {
                let id = process.id;
                let waiting = tokio::task::spawn_blocking(move || Waiting::look(id)).await;
                let waiting = waiting.unwrap_or_default();
                if waiting.helpers() == 0 {
                    let replies = Arc::new(Replies::default());
                    let reader = tokio::spawn(read(lines, Arc::clone(&replies)));
                    let time =
                        |seconds: f64| Duration::try_from_secs_f64(seconds).unwrap_or_default();
                    return Ok(WarmStart::Ready(Box::new(Warm {
                        import_time: time(ready.seconds),
                        first_pass: time(ready.first_pass),
                        left_out: ready.left_out,
                        modules: ready.modules,
                        memory: waiting.memory(),
                        process,
                        write: tokio::sync::Mutex::new(write),
                        replies,
                        reader,
                    })));
                }
                WarmStart::Unusable(unusable::PROCESSES)
            }
            Some(Ok((_, _, Some(Message::Unusable(why))))) => WarmStart::Unusable(match &*why {
                "threads" => unusable::THREADS,
                "again" => unusable::AGAIN,
                _ => unusable::AUDITED,
            }),
            _ if stop.is_cancelled() => WarmStart::Stopped,
            Some(Ok(_)) => WarmStart::Failed("it did not say that it was ready".to_string()),
            Some(Err(error)) => WarmStart::Failed(error.to_string()),
            None => WarmStart::Failed(format!("it ended: {}", process.output().await)),
        };
        process.end(end_time(&stop)).await;
        process.end_rest().await?;
        Ok(failed)
    }

    /// Ends it before it was ready.
    pub async fn close_or_stop(self, stop: &CancellationToken) -> Result<(), SessionError> {
        self.accepting.abort();
        let mut process = self.process;
        process.end(STOPPED_END_TIME.min(end_time(stop))).await;
        process.end_rest().await
    }
}

/// Sends `data` with `handle` attached, which the other side gets as a file of its own.
async fn send_with(
    connection: &mut OwnedWriteHalf,
    data: &[u8],
    handle: OwnedFd,
) -> io::Result<()> {
    let stream = connection.as_ref();
    let sent = stream
        .async_io(Interest::WRITABLE, || {
            send_message(stream.as_raw_fd(), data, handle.as_raw_fd())
        })
        .await?;
    // A socket takes a short line at once, but the rest would not need the handle again.
    connection.write_all(&data[sent..]).await
}

#[cfg(target_os = "linux")]
const SEND_FLAGS: libc::c_int = libc::MSG_NOSIGNAL;
#[cfg(not(target_os = "linux"))]
const SEND_FLAGS: libc::c_int = 0;

fn send_message(socket: RawFd, data: &[u8], handle: RawFd) -> io::Result<usize> {
    // Room for one control message with one handle, aligned as the system wants it.
    let mut control = [0u64; 8];
    let handle_size = std::mem::size_of::<RawFd>() as u32;
    // SAFETY: `message` points at `data` and at `control`, which live until `sendmsg`
    // returns. `control` is large and aligned enough for one header with one handle, which
    // `CMSG_SPACE` confirms, so the header that `CMSG_FIRSTHDR` gives lies inside it.
    unsafe {
        let space = libc::CMSG_SPACE(handle_size) as usize;
        if space > std::mem::size_of_val(&control) {
            return Err(io::Error::other("no room for the control message"));
        }
        let mut part = libc::iovec {
            iov_base: data.as_ptr() as *mut libc::c_void,
            iov_len: data.len(),
        };
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(handle_size) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), handle);
        let sent = libc::sendmsg(socket, &message, SEND_FLAGS);
        if sent < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(sent as usize)
        }
    }
}

/// Hands on what the waiting process tells, until its connection is gone.
async fn read(mut lines: Lines<BufReader<OwnedReadHalf>>, replies: Arc<Replies>) {
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Message>(&line) else {
            continue;
        };
        let reply = |reply: Reply| {
            if let Some(waiting) = replies.pending.lock().unwrap().take() {
                let _ = waiting.send(reply);
            }
        };
        match message {
            Message::Started(pid) => {
                // Before any later line, which can be the end of this one.
                let (tell, told) = watch::channel(None);
                replies.ended.lock().unwrap().insert(pid, tell);
                reply(Ok((pid, told)));
            }
            Message::Failed(text) => reply(Err(text)),
            Message::Ended { pid, status } => {
                if let Some(tell) = replies.ended.lock().unwrap().remove(&pid) {
                    tell.send_replace(Some(status));
                }
            }
            // Asked for a fork, after a session left files behind.
            Message::Unusable(why) if why == LEFT_FILES => reply(Err(why)),
            Message::Ready(_) | Message::Unusable(_) => {}
        }
    }
    // Nobody will tell any more. Those who wait find out by themselves.
    replies.ended.lock().unwrap().clear();
    replies.pending.lock().unwrap().take();
}
