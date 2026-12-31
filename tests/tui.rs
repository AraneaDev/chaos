//! `chaos tui` in a real pseudo terminal: that it works there, and that the terminal is as it was
//! afterwards, however the app ends.

mod common;

use common::project::Project;
use std::fs::File;
use std::io::{Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LEAVES: &str = "\x1b[?1049l";
const ENTERS: &str = "\x1b[?1049h";

struct App {
    child: Child,
    keys: File,
    /// Kept open, so that the mode can still be asked for when the app is gone.
    terminal: OwnedFd,
    before: libc::termios,
    seen: Arc<Mutex<Vec<u8>>>,
}

fn mode(terminal: &OwnedFd) -> libc::termios {
    let mut mode = MaybeUninit::uninit();
    // SAFETY: tcgetattr fills the struct when it returns 0, which is checked.
    unsafe {
        assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), mode.as_mut_ptr()), 0);
        mode.assume_init()
    }
}

impl App {
    fn start(project: &Project, vars: &[(&str, &str)]) -> App {
        let (mut ours, mut theirs) = (0, 0);
        let size = libc::winsize {
            ws_row: 36,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty gives two open descriptors when it returns 0, which nothing else owns.
        let (ours, terminal) = unsafe {
            let made = libc::openpty(
                &raw mut ours,
                &raw mut theirs,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                (&raw const size).cast_mut(),
            );
            assert_eq!(made, 0);
            (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
        };
        let before = mode(&terminal);
        let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
        project.env(&mut command);
        command
            .arg("tui")
            .env("TERM", "xterm-256color")
            .env("LANG", "C.UTF-8")
            .env_remove("LC_ALL")
            .envs(vars.iter().copied())
            .stdin(terminal.try_clone().unwrap())
            .stdout(terminal.try_clone().unwrap())
            .stderr(terminal.try_clone().unwrap());
        // SAFETY: both calls may be made between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (mut from, into) = (ours.try_clone().unwrap(), Arc::clone(&seen));
        std::thread::spawn(move || {
            let mut part = [0; 4096];
            while let Ok(length @ 1..) = from.read(&mut part) {
                into.lock().unwrap().extend(&part[..length]);
            }
        });
        App {
            child,
            keys: ours,
            terminal,
            before,
            seen,
        }
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.seen.lock().unwrap()).into_owned()
    }

    /// Waits for a text after the first `from` bytes, and says where the output ends then.
    #[track_caller]
    fn wait_for(&self, from: usize, text: &str) -> usize {
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let output = self.output();
            if output.get(from..).is_some_and(|new| new.contains(text)) {
                return output.len();
            }
            assert!(
                Instant::now() < until,
                "no {text:?} in {:?}",
                output.get(from..)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn press(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: the child has not been waited for, so its number is still its own.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    /// Waits for the end, and checks that the terminal is as it was.
    #[track_caller]
    fn end(mut self) -> (ExitStatus, String) {
        let status = self.child.wait().unwrap();
        self.is_given_back();
        (status, self.output())
    }

    #[track_caller]
    fn is_given_back(&self) {
        let now = mode(&self.terminal);
        let flags = |m: &libc::termios| (m.c_iflag, m.c_oflag, m.c_cflag, m.c_lflag, m.c_cc);
        assert_eq!(flags(&now), flags(&self.before));
        self.wait_for(0, LEAVES);
        let output = self.output();
        assert!(output.rfind(LEAVES) > output.rfind(ENTERS), "{output:?}");
        assert!(
            output.rfind("\x1b[?25h") > output.rfind("\x1b[?25l"),
            "{output:?}"
        );
        assert!(
            output.rfind("\x1b[?2004l") > output.rfind("\x1b[?2004h"),
            "{output:?}"
        );
    }
}

#[test]
fn the_app_opens_and_gives_the_terminal_back() {
    let project = Project::new();
    let mut app = App::start(&project, &[]);
    let seen = app.wait_for(0, "quit");
    assert_ne!(
        mode(&app.terminal).c_lflag,
        app.before.c_lflag,
        "no raw mode"
    );
    app.press("?");
    app.wait_for(seen, "KEYS");
    app.press("\x1b");
    std::thread::sleep(Duration::from_millis(300));
    app.press("q");
    let (status, _) = app.end();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn a_signal_ends_it_as_the_keys_do() {
    let project = Project::new();
    for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
        let app = App::start(&project, &[]);
        app.wait_for(0, "quit");
        app.signal(signal);
        let (status, _) = app.end();
        assert_eq!(status.code(), Some(1), "{signal}: {status}");
    }
}

#[test]
fn the_shell_has_the_terminal_while_the_app_sleeps() {
    let project = Project::new();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "quit");
    app.press("\x1a");
    let mut status = 0;
    // SAFETY: waits for our own child, and only to see it stop.
    let pid = unsafe { libc::waitpid(app.child.id() as i32, &raw mut status, libc::WUNTRACED) };
    assert_eq!(pid, app.child.id() as i32);
    assert!(libc::WIFSTOPPED(status), "{status}");
    app.is_given_back();
    let seen = app.output().len();
    app.signal(libc::SIGCONT);
    // All of it is drawn again.
    app.wait_for(seen, "quit");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// The round of a day: audit, look at a place, quit.
#[test]
fn an_audit_runs_and_its_places_open() {
    let project = Project::priced();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    let before = project.fingerprint();
    app.press("a");
    app.wait_for(0, "STARTING");
    app.wait_for(0, "SURVIVED");
    let seen = app.wait_for(0, "boundary");
    app.press("\x1b");
    app.wait_for(seen, "SCORE OF ALL FILES");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
    assert_eq!(project.fingerprint(), before);
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn leaving_during_an_audit_deletes_the_copy() {
    // Each run of the tests takes a while, so the audit is still busy.
    let slow = "import time\nfrom price import discount\n\n\ndef test_slow():\n    time.sleep(0.7)\n    assert discount(200) == 190\n";
    for by_key in [true, false] {
        let project = Project::priced();
        project.write("tests/test_price.py", slow);
        let mut app = App::start(&project, &[]);
        app.wait_for(0, "no audit yet");
        app.press("a");
        app.wait_for(0, "TESTING CHANGES");
        assert_eq!(project.sandboxes(), 1);
        let seen = app.output().len();
        let pressed = Instant::now();
        if by_key {
            app.press("\x03");
        } else {
            app.signal(libc::SIGTERM);
        }
        app.wait_for(seen, "STOPPING");
        assert!(
            pressed.elapsed() < Duration::from_millis(500),
            "{:?}",
            pressed.elapsed()
        );
        let (status, _) = app.end();
        assert_eq!(status.code(), Some(if by_key { 0 } else { 1 }));
        assert_eq!(project.sandboxes(), 0);
    }
}

/// Only a debug build has a way to make it panic.
#[cfg(debug_assertions)]
#[test]
fn a_panic_gives_the_terminal_back_before_it_prints() {
    let project = Project::new();
    let app = App::start(&project, &[("CHAOS_TEST_TUI_PANIC", "1")]);
    let (status, output) = app.end();
    assert_eq!(status.code(), Some(101), "{status}");
    let printed = output.find("a panic on purpose").expect("no message");
    assert!(output.find(LEAVES).unwrap() < printed, "{output:?}");
}

#[test]
fn an_abort_gives_the_terminal_back() {
    let project = Project::new();
    let app = App::start(&project, &[]);
    app.wait_for(0, "quit");
    app.signal(libc::SIGABRT);
    let (status, _) = app.end();
    assert_eq!(status.signal(), Some(libc::SIGABRT), "{status}");
}

#[test]
fn without_a_terminal_it_says_what_to_use() {
    let project = Project::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    project.env(&mut command);
    let output = command.arg("tui").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("needs a terminal") && text.contains("chaos triage --json"),
        "{text}"
    );
}
