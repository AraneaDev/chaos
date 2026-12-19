//! The Node process of a session, and everything it starts.

use super::SessionError;
use crate::limits::{end_strays, end_tree, tree, without_dumps};
use crate::python::session::keep_end;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

/// For a process that went on after its connection was gone. A signal from outside ends it, so this
/// is the work of the code in it, such as a test that closes every file it can.
const STILL_RAN: &str = "it went on without its connection";

pub(super) struct Node {
    child: Child,
    /// Also that of its group, which the workers of vitest are in.
    id: libc::pid_t,
    /// What everything below it has in its environment.
    folder: PathBuf,
    output: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
    /// Nothing of it runs any more, as far as it could be ended.
    ended: bool,
}

impl Node {
    /// `folder` is that of the session. No request to the system to end it together with
    /// Chaos: it ends its whole group when the connection closes, and its workers would stay
    /// if the system was first.
    pub fn start(mut command: Command, folder: &Path) -> io::Result<Node> {
        // One pipe for both, so that the text stays in order. Chaos's own output can carry
        // MCP messages, so nothing may end up there.
        let (read, write) = io::pipe()?;
        command
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(write.try_clone()?)
            .stderr(write);
        without_dumps(&mut command);
        let child = command.spawn()?;
        // It holds the write end of the pipe, which would keep the reader waiting.
        drop(command);
        let pipe = tokio::net::unix::pipe::Receiver::from_owned_fd(read.into())?;
        let output = Arc::new(Mutex::new(Vec::new()));
        let reader = tokio::spawn(keep_end(pipe, Arc::clone(&output)));
        Ok(Node {
            id: child.id().map_or(0, |id| id as libc::pid_t),
            child,
            folder: folder.to_path_buf(),
            output,
            reader,
            ended: false,
        })
    }

    pub fn id(&self) -> libc::pid_t {
        self.id
    }

    pub fn pids(&self) -> Vec<libc::pid_t> {
        tree(self.id)
    }

    /// Waits until it has ended, and gives how.
    pub async fn wait(&mut self) -> String {
        match self.child.wait().await {
            Ok(status) => status.to_string(),
            Err(error) => error.to_string(),
        }
    }

    /// Gives it this long to end by itself, and then ends everything that is left. When it
    /// still runs by then, the answer is `STILL_RAN`, and not the signal that ended it here.
    pub async fn end(&mut self, limit: Duration) -> Result<String, SessionError> {
        let by_itself = tokio::time::timeout(limit, self.wait()).await.ok();
        let (id, folder) = (self.id, self.folder.clone());
        let killed = by_itself.is_none();
        let end = move || {
            // Until it was waited for, its id is its own.
            let left = if killed { end_tree(id) } else { Vec::new() };
            end_strays(&left, &[], &folder, None)
        };
        let processes = tokio::task::spawn_blocking(end).await.unwrap_or_default();
        self.ended = true;
        if !processes.is_empty() {
            return Err(SessionError::StillRunning { processes });
        }
        Ok(match by_itself {
            Some(status) => status,
            None => {
                self.wait().await;
                STILL_RAN.to_string()
            }
        })
    }

    /// The end of what it printed. Call it when it has ended.
    pub async fn output(&mut self) -> String {
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.reader).await;
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let left = if self.child.id().is_some() {
            end_tree(self.id)
        } else {
            Vec::new()
        };
        end_strays(&left, &[], &self.folder, None);
    }
}
