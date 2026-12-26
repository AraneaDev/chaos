//! The PHPUnit process of a run, and everything it starts.

use crate::limits::{Process, end_strays, end_tree, tree, without_dumps};
use crate::python::session::{end_with_parent, keep_end};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

pub(super) struct Phpunit {
    child: Child,
    /// Also that of its group.
    id: libc::pid_t,
    /// The process with this id, to tell its group from a later one with the same number.
    leader: Vec<Process>,
    /// What everything below it has in its environment, unless a test took it out.
    folder: PathBuf,
    output: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
    /// Nothing of it runs any more, as far as it could be ended.
    ended: bool,
}

impl Phpunit {
    /// `folder` is that of the run. Must be called on a thread that stays, see `end_with_parent`.
    pub fn start(mut command: Command, folder: &Path) -> io::Result<Phpunit> {
        // One pipe for both, so that the text stays in order. Chaos's own output can carry
        // MCP messages, so nothing may end up there.
        let (read, write) = io::pipe()?;
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(write.try_clone()?)
            .stderr(write);
        end_with_parent(&mut command);
        without_dumps(&mut command);
        let child = command.spawn()?;
        // It holds the write end of the pipe, which would keep the reader waiting.
        drop(command);
        let id = child.id().map_or(0, |id| id as libc::pid_t);
        let output = Arc::new(Mutex::new(Vec::new()));
        let pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(read.into());
        let kept = Arc::clone(&output);
        let mut phpunit = Phpunit {
            leader: Process::with_id(id).into_iter().collect(),
            child,
            id,
            folder: folder.to_path_buf(),
            output,
            reader: tokio::spawn(async {}),
            ended: false,
        };
        // Only now, since dropping `phpunit` ends the process when this fails.
        phpunit.reader = tokio::spawn(keep_end(pipe?, kept));
        Ok(phpunit)
    }

    pub fn id(&self) -> libc::pid_t {
        self.id
    }

    pub fn pids(&self) -> Vec<libc::pid_t> {
        tree(self.id)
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
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await;
        let output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&output).into_owned()
    }
}

fn end_all(running: Option<libc::pid_t>, leader: &[Process], folder: &Path) -> Vec<Process> {
    let left = running.map(end_tree).unwrap_or_default();
    end_strays(&left, leader, folder, None)
}

impl Drop for Phpunit {
    fn drop(&mut self) {
        if !self.ended {
            let running = self.child.id().map(|_| self.id);
            end_all(running, &self.leader, &self.folder);
        }
    }
}
