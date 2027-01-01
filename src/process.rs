//! What the processes that run the tests have in common, in every language: how they are started
//! and ended, what they print, and the files that Chaos gives them.

use crate::limits::{Process, end_strays, end_tree, tree, without_dumps};
use crate::project::has_exited;
use std::io::{self, PipeReader, PipeWriter};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How much of the output of a process is kept for error messages.
const OUTPUT_LIMIT: usize = 64 * 1024;

/// The signal that ended a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Signal {
    Number(i32),
    /// It has ended, and what waits for it has not told how. So it can have been any signal.
    Unknown,
}

/// The last of what comes out of a pipe.
struct Printed {
    kept: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl Printed {
    fn read(pipe: PipeReader, most: usize) -> io::Result<Printed> {
        let pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(pipe.into())?;
        let kept = Arc::new(Mutex::new(Vec::new()));
        let reader = tokio::spawn(keep_last(pipe, Arc::clone(&kept), most));
        Ok(Printed { kept, reader })
    }

    async fn text(&mut self) -> Text {
        let wait = tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await;
        let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        Text {
            text: String::from_utf8_lossy(&kept).into_owned(),
            is_whole: matches!(wait, Ok(Ok(()))),
        }
    }
}

/// What a process has printed.
pub(crate) struct Text {
    pub text: String,
    /// It was read to its end. Otherwise something still had the pipe open after a second, so there
    /// can be more. What was cut off at the beginning does not count here.
    pub is_whole: bool,
}

/// A process that runs tests, and everything it starts.
pub(crate) struct Started {
    child: Child,
    /// Also that of its group.
    id: libc::pid_t,
    /// The process with this id, to tell its group from a later one with the same number.
    leader: Vec<Process>,
    /// What everything below it has in its environment, unless a test took it out.
    folder: PathBuf,
    /// What it prints to both, or with `start_apart` to stdout.
    output: Printed,
    errors: Option<Printed>,
    /// Nothing of it runs any more, as far as it could be ended.
    ended: bool,
}

impl Started {
    /// `folder` is that of the run. Must be called on a thread that stays, see `end_with_parent`.
    pub fn start(command: Command, folder: &Path) -> io::Result<Started> {
        // One pipe for both, so that the text stays in order.
        let (read, write) = io::pipe()?;
        let output = Printed::read(read, OUTPUT_LIMIT)?;
        Started::start_with(command, folder, (write.try_clone()?, write), output, None)
    }

    /// As `start`, with stdout and stderr apart, for when the text on stdout has to be read. Of
    /// stdout the last `most` bytes are kept.
    pub fn start_apart(command: Command, folder: &Path, most: usize) -> io::Result<Started> {
        let ((read, write), (read_errors, write_errors)) = (io::pipe()?, io::pipe()?);
        let output = Printed::read(read, most)?;
        let errors = Printed::read(read_errors, OUTPUT_LIMIT)?;
        Started::start_with(command, folder, (write, write_errors), output, Some(errors))
    }

    /// As `start`, for a program whose standard output is to be read, line by line. The lines end
    /// when everything that can write there has ended. `output` gives what it says besides.
    pub fn start_and_read(
        command: Command,
        folder: &Path,
    ) -> io::Result<(Started, mpsc::Receiver<Vec<u8>>)> {
        let ((read_lines, write_lines), (read, write)) = (io::pipe()?, io::pipe()?);
        let pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(read_lines.into())?;
        let (sender, lines) = mpsc::channel(64);
        tokio::spawn(send_lines(pipe, sender));
        let output = Printed::read(read, OUTPUT_LIMIT)?;
        let started = Started::start_with(command, folder, (write_lines, write), output, None)?;
        Ok((started, lines))
    }

    fn start_with(
        mut command: Command,
        folder: &Path,
        (stdout, stderr): (PipeWriter, PipeWriter),
        output: Printed,
        errors: Option<Printed>,
    ) -> io::Result<Started> {
        // Chaos's own output can carry MCP messages, so nothing may end up there.
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        end_with_parent(&mut command);
        without_dumps(&mut command);
        let child = command.spawn()?;
        // It holds the write ends of the pipes, which would keep the readers waiting.
        drop(command);
        let id = child.id().map_or(0, |id| id as libc::pid_t);
        Ok(Started {
            leader: Process::with_id(id).into_iter().collect(),
            child,
            id,
            folder: folder.to_path_buf(),
            output,
            errors,
            ended: false,
        })
    }

    pub fn id(&self) -> libc::pid_t {
        self.id
    }

    pub fn pids(&self) -> Vec<libc::pid_t> {
        tree(self.id)
    }

    /// Waits until it has ended by itself, and leaves it there, so that the system still tells of it.
    /// `wait` comes after this, never before.
    pub async fn leave_until_ended(&self) -> io::Result<()> {
        let pid = self.id.unsigned_abs();
        // Before the first look, so that no end comes in between.
        let mut children = signal(SignalKind::child())?;
        while !has_exited(pid)? {
            children.recv().await;
        }
        Ok(())
    }

    /// Waits until it has ended by itself.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// Ends it when it still runs, and what the tests have started. Returns what is still there.
    pub async fn end(&mut self) -> Vec<Process> {
        // Until it was waited for, its id is its own.
        let runs = self.child.id().is_some();
        let (id, folder, leader) = (self.id, self.folder.clone(), self.leader.clone());
        let end = move || end_all(runs.then_some(id), &leader, &folder);
        let left = tokio::task::spawn_blocking(end).await.unwrap_or_default();
        self.ended = true;
        if runs {
            let _ = self.child.wait().await;
        }
        left
    }

    /// The end of what it printed. Call it when it has ended.
    pub async fn output(&mut self) -> String {
        self.whole_output().await.text
    }

    /// As `output`, and whether that was read to its end.
    pub async fn whole_output(&mut self) -> Text {
        self.output.text().await
    }

    /// As `output`, of what came on stderr. Empty without `start_apart`.
    pub async fn errors(&mut self) -> String {
        match &mut self.errors {
            Some(errors) => errors.text().await.text,
            None => String::new(),
        }
    }
}

fn end_all(running: Option<libc::pid_t>, leader: &[Process], folder: &Path) -> Vec<Process> {
    let left = running.map(end_tree).unwrap_or_default();
    end_strays(&left, leader, folder, None)
}

impl Drop for Started {
    fn drop(&mut self) {
        if !self.ended {
            let running = self.child.id().map(|_| self.id);
            end_all(running, &self.leader, &self.folder);
        }
    }
}

/// On Linux the process is killed when Chaos dies without cleaning up, for example by SIGKILL.
/// pytest only needs that before the plugin has its connection: from then on the plugin notices
/// the lost connection itself and ends what it started, so it clears this request. The signal
/// comes when the thread that started it ends; that is a thread of the runtime, which
/// lives as long as Chaos does.
#[cfg(target_os = "linux")]
pub(crate) fn end_with_parent(command: &mut Command) {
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
pub(crate) fn end_with_parent(_command: &mut Command) {}

/// Reads to the end, so that the process never blocks on a full pipe, and keeps the last part.
pub(crate) async fn keep_end(pipe: impl AsyncRead + Unpin, kept: Arc<Mutex<Vec<u8>>>) {
    keep_last(pipe, kept, OUTPUT_LIMIT).await;
}

async fn keep_last(mut pipe: impl AsyncRead + Unpin, kept: Arc<Mutex<Vec<u8>>>, most: usize) {
    let mut chunk = vec![0; 8192];
    while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
        let mut kept = kept.lock().unwrap();
        kept.extend_from_slice(&chunk[..count]);
        let too_many = kept.len().saturating_sub(most);
        kept.drain(..too_many);
    }
}

/// Until the end, or until nobody takes the lines any more.
async fn send_lines(pipe: impl AsyncRead + Unpin, lines: mpsc::Sender<Vec<u8>>) {
    let mut pipe = BufReader::new(pipe);
    loop {
        let mut line = Vec::new();
        let read = pipe.read_until(b'\n', &mut line).await;
        if !matches!(read, Ok(1..)) || lines.send(line).await.is_err() {
            return;
        }
    }
}

pub(crate) fn private_folder(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// Writes a file that other sessions can be reading, unless it is there already.
pub(crate) fn put_file(runtime: &Path, name: &str, text: &str, session: &str) -> io::Result<()> {
    let path = runtime.join(name);
    if std::fs::read(&path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    // Renamed into place, so that a process that starts now never reads half a file.
    let unfinished = runtime.join(format!("{name}.{session}"));
    std::fs::write(&unfinished, text)?;
    std::fs::rename(&unfinished, &path)
}
