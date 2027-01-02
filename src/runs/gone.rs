//! Which files are not there any more. A network drive that no longer answers can hold whoever asks
//! for as long as it likes, so another thread asks.

use super::RunId;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// For all files together. What has not been answered by then counts as there.
const WAIT: Duration = Duration::from_millis(500);

/// A thread that got no answer in time. While it hangs there is no second one.
type Hanging = Mutex<Option<JoinHandle<()>>>;

pub(super) fn among(files: Vec<(RunId, PathBuf)>) -> HashSet<RunId> {
    static HANGING: Hanging = Mutex::new(None);
    ask(files, WAIT, &HANGING, is_gone)
}

fn is_gone(file: &Path) -> bool {
    fs::symlink_metadata(file).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn ask(
    files: Vec<(RunId, PathBuf)>,
    wait: Duration,
    hanging: &Hanging,
    is_gone: impl Fn(&Path) -> bool + Send + 'static,
) -> HashSet<RunId> {
    let mut gone = HashSet::new();
    let mut hanging = hanging.lock().unwrap_or_else(PoisonError::into_inner);
    if files.is_empty() || hanging.as_ref().is_some_and(|thread| !thread.is_finished()) {
        return gone;
    }
    let (answers, answered) = mpsc::channel();
    // Nobody waits for its end, and it ends with the process.
    let thread = thread::Builder::new().spawn(move || {
        for (id, file) in files {
            let answer = is_gone(&file).then_some(id);
            if answers.send(answer).is_err() {
                return;
            }
        }
    });
    let until = Instant::now() + wait;
    loop {
        match answered.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(id) => gone.extend(id),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                *hanging = thread.ok();
                break;
            }
        }
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_that_does_not_answer_holds_nobody_up() {
        let (answer, wait_for) = mpsc::channel::<()>();
        let look = move |file: &Path| {
            if file.starts_with("/net") {
                let _ = wait_for.recv();
            }
            true
        };
        let files = || {
            let files = [("aaaaaa", "/gone/a.py"), ("bbbbbb", "/net/b.py")];
            files.map(|(id, file)| (id.parse().unwrap(), file.into()))
        };
        let hanging = Hanging::default();
        let wait = Duration::from_secs(2);
        let gone = ask(files().into(), wait, &hanging, look);
        assert_eq!(gone, HashSet::from(["aaaaaa".parse().unwrap()]));
        // While that one still waits nobody else asks.
        let more = ask(files().into(), wait, &hanging, |_| panic!("asked"));
        assert!(more.is_empty());
        drop(answer);
        while !hanging.lock().unwrap().as_ref().unwrap().is_finished() {
            thread::sleep(Duration::from_millis(5));
        }
        let gone = ask(files().into(), wait, &hanging, |_| true);
        assert_eq!(gone.len(), 2);
    }
}
