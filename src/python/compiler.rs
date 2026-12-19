//! Asks the interpreter of a project whether it can compile a text, without running it.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

/// Reads a length and that many bytes, answers with a line, and starts over.
const SCRIPT: &str = "\
import sys
while line := sys.stdin.buffer.readline():
    text = sys.stdin.buffer.read(int(line))
    try:
        compile(text, 'audited', 'exec', dont_inherit=True)
        answer = 'yes'
    except (SyntaxError, ValueError, OverflowError, RecursionError, MemoryError):
        answer = 'no'
    print(answer, flush=True)
";

/// One process that compiles text after text.
pub struct Compiler {
    child: Child,
    /// None once it has ended.
    pipes: Option<(ChildStdin, BufReader<ChildStdout>)>,
    deadline: Instant,
}

impl Compiler {
    /// `None` when it cannot be started. It loads nothing of the project: `-I` ignores the
    /// environment and the current folder, and `-S` the installed packages.
    pub fn start(python: &Path, deadline: Instant) -> Option<Compiler> {
        let mut child = Command::new(python)
            .args(["-I", "-S", "-B", "-W", "ignore", "-c", SCRIPT])
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        Some(Compiler {
            child,
            pipes: pipes.map(|(to, from)| (to, BufReader::new(from))),
            deadline,
        })
    }

    /// Whether `text` compiles. Without an answer, or when the time is up, it says yes: the
    /// tests of the project then tell.
    pub fn accepts(&mut self, text: &str) -> bool {
        if Instant::now() >= self.deadline {
            return true;
        }
        let Some((to, from)) = &mut self.pipes else {
            return true;
        };
        let mut answer = String::new();
        let asked = writeln!(to, "{}", text.len())
            .and_then(|()| to.write_all(text.as_bytes()))
            .and_then(|()| to.flush())
            .and_then(|()| from.read_line(&mut answer));
        if asked.is_err() || answer.is_empty() {
            self.pipes = None;
        }
        answer.trim() != "no"
    }
}

impl Drop for Compiler {
    fn drop(&mut self) {
        // It ends by itself when its input does, and a kill also ends one that hangs.
        self.pipes = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
