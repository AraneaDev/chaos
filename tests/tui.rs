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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a test waits for anything before it fails.
const PATIENCE: Duration = Duration::from_secs(30);

/// Held from the making of a terminal until the app has started in it: an app that another test
/// starts in between would keep our side open, and then its end would never be seen.
static STARTS: Mutex<()> = Mutex::new(());

/// Each run of these tests takes a while, so an audit is still busy.
const SLOW: &str = "import time\nfrom price import discount\n\n\ndef test_slow():\n    time.sleep(0.7)\n    assert discount(200) == 190\n";

const LEAVES: &str = "\x1b[?1049l";
const ENTERS: &str = "\x1b[?1049h";

struct App {
    child: Child,
    /// Our side of the terminal. Nothing once the app has lost it.
    keys: Option<File>,
    reader: Option<JoinHandle<()>>,
    is_lost: Arc<AtomicBool>,
    /// The side of the app. Kept open, so that on Linux what it wrote last stays there to read.
    terminal: Option<OwnedFd>,
    before: libc::termios,
    seen: Arc<Mutex<Vec<u8>>>,
}

/// Asked through our side, which both share the mode with. When the app ends, macOS takes its side
/// away from everybody who has it open, since the app leads the session.
fn mode(ours: &File) -> libc::termios {
    let mut mode = MaybeUninit::uninit();
    // SAFETY: tcgetattr fills the struct when it returns 0, which is checked.
    unsafe {
        assert_eq!(libc::tcgetattr(ours.as_raw_fd(), mode.as_mut_ptr()), 0);
        mode.assume_init()
    }
}

type Flags = (
    libc::tcflag_t,
    libc::tcflag_t,
    libc::tcflag_t,
    libc::tcflag_t,
    [libc::cc_t; libc::NCCS],
);

fn flags(m: &libc::termios) -> Flags {
    (m.c_iflag, m.c_oflag, m.c_cflag, m.c_lflag, m.c_cc)
}

impl App {
    fn start(project: &Project, vars: &[(&str, &str)]) -> App {
        App::start_by(project, vars, &[env!("CARGO_BIN_EXE_chaos"), "tui"])
    }

    /// With a shell, which has the path of the binary in `CHAOS`.
    fn start_by(project: &Project, vars: &[(&str, &str)], program: &[&str]) -> App {
        let one_at_a_time = STARTS.lock().unwrap_or_else(|lock| lock.into_inner());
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
            for end in [ours, theirs] {
                assert_eq!(libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC), 0);
            }
            (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
        };
        let before = mode(&ours);
        let mut command = Command::new(program[0]);
        command.args(&program[1..]);
        project.env(&mut command);
        command
            .env("TERM", "xterm-256color")
            .env("LANG", "C.UTF-8")
            .env("CHAOS", env!("CARGO_BIN_EXE_chaos"))
            .env_remove("LC_ALL")
            .envs(vars.iter().copied())
            .stdin(terminal.try_clone().unwrap())
            .stdout(terminal.try_clone().unwrap())
            .stderr(terminal.try_clone().unwrap());
        // SAFETY: both calls may be made between fork and exec.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(one_at_a_time);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (mut from, into) = (ours.try_clone().unwrap(), Arc::clone(&seen));
        let is_lost = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&is_lost);
        let reader = std::thread::spawn(move || {
            let mut part = [0; 4096];
            while !stop.load(Ordering::SeqCst) {
                let mut input = libc::pollfd {
                    fd: from.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: it gets one valid entry, and says that it is one.
                if unsafe { libc::poll(&raw mut input, 1, 20) } <= 0 {
                    continue;
                }
                let Ok(length @ 1..) = from.read(&mut part) else {
                    return;
                };
                into.lock().unwrap().extend(&part[..length]);
            }
        });
        App {
            child,
            keys: Some(ours),
            reader: Some(reader),
            is_lost,
            terminal: Some(terminal),
            before,
            seen,
        }
    }

    fn output(&self) -> String {
        let seen = self.seen.lock().unwrap();
        // Without the first bytes of a letter that is still coming, or the length would change.
        let end = match std::str::from_utf8(&seen) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            _ => seen.len(),
        };
        String::from_utf8_lossy(&seen[..end]).into_owned()
    }

    /// Waits for a text after the first `from` bytes, and says where it ends. What was drawn right
    /// after it can have come at the same time, and a next wait must still find that.
    #[track_caller]
    fn wait_for(&self, from: usize, text: &str) -> usize {
        // No closure: a failure has to name the line of the test.
        match self.comes(from, text, PATIENCE) {
            Some(end) => end,
            None => self.misses(from, text),
        }
    }

    /// Fails, and tells where it went wrong: whether the app is still there, whether it has read the
    /// keys, and whether this test still hears what the app writes.
    #[track_caller]
    fn misses(&self, from: usize, text: &str) -> ! {
        let id = self.child.id().to_string();
        let mut ps = Command::new("ps");
        ps.args(["-o", "stat=,time=", "-p", &id]);
        let app = ps.output().unwrap().stdout;
        let unread = self.terminal.as_ref().map(|terminal| {
            let mut count: libc::c_int = -1;
            // SAFETY: the descriptor is open, and the call writes one number.
            unsafe { libc::ioctl(terminal.as_raw_fd(), libc::FIONREAD as _, &raw mut count) };
            count
        });
        // SAFETY: zeroes are valid for it, and the call only looks: the child stays to be waited for.
        let end = unsafe {
            let mut end = std::mem::zeroed::<libc::siginfo_t>();
            let how = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            libc::waitid(libc::P_PID, self.child.id(), &raw mut end, how);
            (end.si_pid() != 0).then(|| (end.si_code, end.si_status()))
        };
        let hears = self
            .reader
            .as_ref()
            .is_some_and(|reader| !reader.is_finished());
        let output = self.output();
        let before: Vec<char> = output.chars().rev().take(300).collect();
        panic!(
            "no {text:?} in {:?}\nthe app in ps: {:?}, its end: {end:?}, keys that it has not read: {unread:?}, \
             its output is read: {hears}, the last it wrote: {:?}",
            output.get(from..),
            String::from_utf8_lossy(&app).trim(),
            before.iter().rev().collect::<String>()
        );
    }

    /// As `wait_for`, and nothing when it does not come in time.
    fn comes(&self, from: usize, text: &str, time: Duration) -> Option<usize> {
        let until = Instant::now() + time;
        loop {
            let output = self.output();
            if let Some(at) = output.get(from..).and_then(|new| new.find(text)) {
                return Some(from + at + text.len());
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Presses these keys until the text comes, as a person does. An open audit can be read again
    /// at any moment, and then it takes no keys. So a second time has to do the same as one.
    #[track_caller]
    fn press_until(&mut self, keys: &str, from: usize, text: &str) -> usize {
        for _ in 0..PATIENCE.as_secs() {
            self.press(keys);
            if let Some(end) = self.comes(from, text, Duration::from_secs(1)) {
                return end;
            }
        }
        self.misses(from, text);
    }

    /// Opens the question to ignore a mistake, and gives its title. When the
    /// audit is read again between two keys, the first is refused and the second is not. Then the
    /// question is about the mistake where the cursor was: no to that one, and once more.
    #[track_caller]
    fn ask_to_ignore(&mut self, keys: &str, from: usize, title: &str) -> String {
        let mut from = from;
        for _ in 0..PATIENCE.as_secs() {
            let start = self.press_until(keys, from, "IGNORE MISTAKE #");
            let end = self.wait_for(start, "\x1b");
            let output = self.output();
            let number = output[start..end].trim_end_matches('\x1b').trim();
            let asked = format!("IGNORE MISTAKE #{number}");
            if title.is_empty() || asked == title {
                return asked;
            }
            self.press("\x1b");
            // Two keys that come at once would be one with alt.
            from = self.wait_for(end, "audit again");
        }
        self.misses(from, title);
    }

    /// Types it in the question, without what a second press has left there.
    fn answer(&mut self, reason: &str) {
        self.press(&format!("\x15{reason}\r"));
    }

    fn press(&mut self, keys: &str) {
        let ours = self.keys.as_mut().unwrap();
        ours.write_all(keys.as_bytes()).unwrap();
    }

    /// The shell and what it has started: the ids, the group that has the terminal, and the state.
    fn processes(&self) -> Vec<(i32, String)> {
        let mut ps = Command::new("ps");
        ps.args(["-A", "-o", "pid=,ppid=,pgid=,tpgid=,stat=,wchan=,command="]);
        let text = String::from_utf8_lossy(&ps.output().unwrap().stdout).into_owned();
        let mut found: Vec<(i32, String)> = Vec::new();
        let shell = self.child.id() as i32;
        // More than once, since a child can be listed before its parent.
        for _ in 0..3 {
            for line in text.lines() {
                let mut ids = line.split_whitespace().map_while(|id| id.parse().ok());
                let (Some(pid), Some(parent)) = (ids.next(), ids.next()) else {
                    continue;
                };
                let is_known = |id| found.iter().any(|(known, _)| *known == id);
                if !is_known(pid) && (pid == shell || is_known(parent)) {
                    found.push((pid, line.trim().to_string()));
                }
            }
        }
        found
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: the child has not been waited for, so its number is still its own.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    /// Closes our side everywhere, as a terminal does that is closed.
    fn hang_up(&mut self) {
        self.is_lost.store(true, Ordering::SeqCst);
        self.reader.take().unwrap().join().unwrap();
        self.keys = None;
    }

    /// Nothing when it takes too long.
    fn wait(&mut self) -> Option<ExitStatus> {
        let until = Instant::now() + PATIENCE;
        while Instant::now() < until {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    /// Waits for the end, and checks that the terminal is as it was.
    #[track_caller]
    fn end(mut self) -> (ExitStatus, String) {
        let status = self.wait();
        let status = status.expect("the app did not end by itself");
        self.is_given_back();
        // With nobody left on that side the reader gets to the end of what was written.
        self.terminal = None;
        let reader = self.reader.take().unwrap();
        let until = Instant::now() + PATIENCE;
        while !reader.is_finished() {
            assert!(Instant::now() < until, "something still has the terminal");
            std::thread::sleep(Duration::from_millis(5));
        }
        reader.join().unwrap();
        (status, self.output())
    }

    #[track_caller]
    fn is_given_back(&self) {
        assert_eq!(flags(&self.mode()), flags(&self.before));
        self.screen_is_given_back();
    }

    fn mode(&self) -> libc::termios {
        mode(self.keys.as_ref().unwrap())
    }

    /// A shell that somebody types in has a mode of its own at its prompt, and may still be at it.
    #[track_caller]
    fn has_mode(&self, wanted: &libc::termios) {
        // The system sets this one itself, when there is input from before a change of the mode.
        let flags = |mode: &libc::termios| {
            let mut mode = *mode;
            mode.c_lflag &= !libc::PENDIN;
            flags(&mode)
        };
        let until = Instant::now() + PATIENCE;
        while flags(&self.mode()) != flags(wanted) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(flags(&self.mode()), flags(wanted));
    }

    #[track_caller]
    fn screen_is_given_back(&self) {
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

/// No app outlives its test, also when the test fails. It gets the chance to stop its audit.
impl Drop for App {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return;
        }
        for signal in [libc::SIGCONT, libc::SIGTERM] {
            // SAFETY: the child has not been waited for, so its number is still its own.
            unsafe { libc::kill(self.child.id() as i32, signal) };
        }
        if self.wait().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn the_app_opens_and_gives_the_terminal_back() {
    let project = Project::new();
    let mut app = App::start(&project, &[]);
    let seen = app.wait_for(0, "quit");
    assert_ne!(app.mode().c_lflag, app.before.c_lflag, "no raw mode");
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

/// Not on macOS: a shell there that runs a script does not see that a job has stopped, also when
/// that is a small program without Chaos. The next test has the shells that people type in.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_script_has_the_terminal_while_the_app_sleeps() {
    let project = Project::new();
    let script = "set -m; \"$CHAOS\" tui; echo AWAY; sleep 1; echo AGAIN; fg";
    let mut app = App::start_by(&project, &[], &["sh", "-c", script]);
    app.wait_for(0, "quit");
    app.press("\x1a");
    app.wait_for(0, "AWAY");
    app.is_given_back();
    app.wait_for(0, "AGAIN");
    let seen = app.output().find("AGAIN").unwrap();
    // All of it is drawn again.
    app.wait_for(seen, "quit");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// The shells that people type in, without their own settings, and what gives each a prompt that
/// is known. What is typed is never the prompt itself. They must not turn on the paste mode, or it
/// would hide whether the app has turned it off.
const SHELLS: &[(&[&str], &str)] = &[
    #[cfg(target_os = "macos")]
    (
        &["/bin/zsh", "-f", "-i"],
        "unset zle_bracketed_paste; PS1='REA''DY> '\r",
    ),
    (
        &["/bin/bash", "--norc", "--noprofile", "-i"],
        "unset HISTFILE; bind 'set enable-bracketed-paste off'; PS1='REA''DY> '\r",
    ),
];
const PROMPT: &str = "READY> ";

#[test]
fn the_shell_has_the_terminal_while_the_app_sleeps() {
    for (shell, setup) in SHELLS {
        let project = Project::new();
        let mut app = App::start_by(&project, &[], shell);
        app.press(setup);
        app.wait_for(0, PROMPT);
        let at_prompt = app.mode();
        let seen = app.output().len();
        app.press("\"$CHAOS\" tui\r");
        let seen = app.wait_for(seen, "quit");
        app.press("\x1a");
        if app.comes(seen, PROMPT, PATIENCE).is_none() {
            let (said, processes) = (app.output(), app.processes());
            // Without Chaos, to see whether it is the shell and this terminal.
            let mut other = App::start_by(&project, &[], shell);
            other.press(setup);
            let seen = other.wait_for(0, PROMPT);
            other.press("sh -c 'kill -TSTP 0'\r");
            let comes = other.comes(seen, PROMPT, Duration::from_secs(5)).is_some();
            panic!(
                "{shell:?}: no prompt in {said:?}\n\
                 pid ppid pgid tpgid stat wchan command: {processes:#?}\n\
                 a small program that stops gives the prompt: {comes}, {:#?}",
                other.processes()
            );
        }
        app.has_mode(&at_prompt);
        app.screen_is_given_back();
        let seen = app.output().len();
        app.press("echo AW\"\"AY\r");
        let seen = app.wait_for(seen, "AWAY");
        app.press("fg\r");
        // All of it is drawn again.
        let seen = app.wait_for(seen, "quit");
        app.press("q");
        app.wait_for(seen, PROMPT);
        app.has_mode(&at_prompt);
        app.screen_is_given_back();
        // It ends with the code of the app.
        app.press("exit\r");
        let status = app.wait().expect("the shell did not end");
        assert_eq!(status.code(), Some(0), "{shell:?}: {status}");
    }
}

/// Without a shell nothing could wake it, as when a terminal window starts it itself.
#[test]
fn it_does_not_sleep_when_nothing_can_wake_it() {
    let project = Project::new();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "quit");
    app.press("\x1a");
    app.wait_for(0, "wake");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

#[test]
fn a_file_that_changes_during_its_audit_is_edited() {
    let project = Project::priced();
    project.write("tests/test_price.py", SLOW);
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("a");
    app.wait_for(0, "Trying mistakes");
    let code = std::fs::read_to_string(project.repo.join("price.py")).unwrap();
    project.write("price.py", &format!("{code}\n# More.\n"));
    app.wait_for(0, "Audited: score");
    app.wait_for(0, "edited since");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

#[test]
fn an_audit_that_cannot_be_saved_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::priced();
    let runs = project.base().join(".cache/chaos/runs");
    std::fs::create_dir_all(&runs).unwrap();
    std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("a");
    app.wait_for(0, "not saved");
    app.wait_for(0, "cannot write");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// The reason of a colleague, or of another window, is not taken away without a word.
#[test]
fn a_reason_from_elsewhere_is_shown_before_it_is_replaced() {
    let project = Project::priced();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("a");
    app.wait_for(0, "WHAT THE TESTS MISS");
    let title = app.ask_to_ignore("i", 0, "");
    app.answer("Mine.");
    app.wait_for(0, "Ignored 1 mistake");
    let file = project.repo.join(".chaos/ignored.json");
    let mine = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, "{\"version\": 1, \"ignored\": []}").unwrap();
    let seen = app.output().len();
    app.press("r");
    app.wait_for(seen, "WHAT THE TESTS MISS");
    // The question is open when the other one is written.
    let seen = app.output().len();
    // The cursor went on, and the same change is the first again.
    app.ask_to_ignore("\x1b[Hi", seen, &title);
    std::fs::write(&file, mine.replace("Mine.", "Theirs.")).unwrap();
    app.answer("Mine.");
    // The list behind the question can show the other reason too, and that is not the answer.
    app.wait_for(seen, "This is ignored already");
    app.wait_for(seen, "Theirs.");
    assert!(std::fs::read_to_string(&file).unwrap().contains("Theirs."));
    // Now it is known, so another enter replaces it.
    let seen = app.output().len();
    app.press("\r");
    app.wait_for(seen, "Ignored");
    assert!(std::fs::read_to_string(&file).unwrap().contains("Mine."));
    // And what is written elsewhere shows without a key. Below the ignored one is a note.
    let seen = app.wait_for(seen, "READING THE AUDIT");
    let seen = app.wait_for(seen, "WHAT THE TESTS MISS");
    app.press_until("\x1b[F\x1b[A", seen, "Mine.");
    let seen = app.output().len();
    std::fs::write(&file, mine.replace("Mine.", "Somebody else.")).unwrap();
    app.wait_for(seen, "Somebody else.");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// What it finds shows before the audit is over.
#[test]
fn a_running_audit_shows_what_it_finds() {
    let project = Project::priced();
    project.write("tests/test_price.py", SLOW);
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("a");
    app.wait_for(0, "FOUND SO FAR");
    app.wait_for(0, "to go");
    // The sign of a missed one. Only the letters that change are drawn, so a sentence can be in parts.
    app.wait_for(0, "×");
    assert!(!app.output().contains("Audited: score"));
    app.wait_for(0, "Audited: score");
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
    app.wait_for(0, "Starting");
    app.wait_for(0, "WHAT THE TESTS MISS");
    let seen = app.wait_for(0, "goes unnoticed");
    app.press("\x1b");
    app.wait_for(seen, "mistakes in this project");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
    assert_eq!(project.fingerprint(), before);
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn a_change_is_ignored_and_comes_back() {
    let project = Project::priced();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("a");
    // Its places are there once the run has been read.
    app.wait_for(0, "WHAT THE TESTS MISS");
    app.ask_to_ignore("i", 0, "");
    app.answer("Nobody orders for exactly 100.");
    let seen = app.wait_for(0, "Ignored 1 mistake");
    let file = project.repo.join(".chaos/ignored.json");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("Nobody orders for exactly 100."), "{text}");
    app.wait_for(seen, "IGNORED");
    // Below the ignored one is a note about the changes that were left out.
    app.press_until("\x1b[F\x1b[Au", seen, "BRING BACK");
    app.press("y");
    app.wait_for(seen, "Brought back 1 mistake");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(!text.contains("Nobody orders"), "{text}");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// An app without a terminal must not stay, whatever it was doing.
#[test]
fn the_app_ends_when_its_terminal_is_gone() {
    // The last one leaves it in the middle of a key.
    for (keys, seen) in [("", ""), ("a", "Trying mistakes"), ("\x1b[", "")] {
        let project = Project::priced();
        project.write("tests/test_price.py", SLOW);
        let mut app = App::start(&project, &[]);
        app.wait_for(0, "no audit yet");
        app.press(keys);
        app.wait_for(0, seen);
        app.hang_up();
        let status = app.wait().expect("the app stays without its terminal");
        assert_eq!(status.code(), Some(1), "{keys:?}: {status}");
        assert_eq!(project.sandboxes(), 0, "{keys:?}");
    }
}

#[test]
fn a_setting_is_written_only_after_a_yes() {
    let project = Project::priced();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("s");
    app.wait_for(0, "mutations_off");
    app.press("jj\r");
    app.wait_for(0, "not written yet");
    let file = project.repo.join("chaos.toml");
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(!before.contains("strings"), "{before}");
    app.press("w");
    app.wait_for(0, "WRITE THIS FILE?");
    let still = std::fs::read_to_string(&file).unwrap_or_default();
    assert_eq!(still, before);
    app.press("y");
    app.wait_for(0, "is written.");
    let after = std::fs::read_to_string(&file).unwrap();
    assert_eq!(after, before + "strings = true\n");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// In an empty home folder, so that nothing of the person who runs this is touched.
#[test]
fn setup_changes_nothing_on_a_no() {
    let project = Project::new();
    let home = project.base().join("home");
    std::fs::create_dir_all(home.join(".cursor")).unwrap();
    let home = home.to_str().unwrap();
    let mut app = App::start(&project, &[("HOME", home), ("PATH", "/usr/bin:/bin")]);
    app.wait_for(0, "quit");
    app.press("m");
    app.wait_for(0, "THIS MACHINE");
    app.press("\r");
    // One question for Cursor, and one for the folder with code.
    app.wait_for(0, "Add it?");
    app.press("n");
    app.wait_for(0, "Enter to skip");
    app.press("\x03");
    assert_eq!(app.end().0.code(), Some(0));
    let left = std::fs::read_dir(std::path::Path::new(home).join(".cursor")).unwrap();
    assert_eq!(left.count(), 0);
}

#[test]
fn leaving_during_an_audit_deletes_the_copy() {
    for by_key in [true, false] {
        let project = Project::priced();
        project.write("tests/test_price.py", SLOW);
        let mut app = App::start(&project, &[]);
        app.wait_for(0, "no audit yet");
        app.press("a");
        app.wait_for(0, "Trying mistakes");
        assert_eq!(project.sandboxes(), 1);
        let seen = app.output().len();
        let pressed = Instant::now();
        if by_key {
            app.press("\x03");
        } else {
            app.signal(libc::SIGTERM);
        }
        app.wait_for(seen, "Stopping");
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

#[cfg(debug_assertions)]
#[test]
fn a_panic_during_an_audit_deletes_the_copy() {
    let project = Project::priced();
    project.write("tests/test_price.py", SLOW);
    let mut app = App::start(&project, &[("CHAOS_TEST_TUI_PANIC", "testing")]);
    app.wait_for(0, "no audit yet");
    app.press("a");
    let (status, output) = app.end();
    assert!(output.contains("a panic on purpose"), "{output:?}");
    assert_eq!(status.code(), Some(101), "{status}");
    assert_eq!(project.sandboxes(), 0);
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

/// It is not among the files that are audited, and still named.
#[test]
fn a_file_that_cannot_be_read_as_code_is_named_with_its_reason() {
    let project = Project::priced();
    project.write("broken.py", "def total(:\n");
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "no audit yet");
    app.press("A");
    app.wait_for(0, "AUDIT 2 FILES?");
    app.press("y");
    let seen = app.wait_for(0, "could not be audited");
    // The files can still get another order after the first press.
    app.press_until("\x1b[F", seen, "WHY IT FAILED");
    app.wait_for(seen, "broken.py");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}

/// The app can wait until it is repaired.
#[test]
fn a_broken_settings_file_is_on_the_screen() {
    let project = Project::priced();
    let file = project.base().join("cfg/chaos/config.toml");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{good}\nnode = \n")).unwrap();
    let mut app = App::start(&project, &[]);
    app.wait_for(0, "config.toml");
    app.wait_for(0, "press r");
    app.press("r");
    // The first one can still read it, and then the second one has nothing new to draw.
    let seen = app.output().len();
    std::fs::write(&file, good).unwrap();
    app.press("r");
    app.wait_for(seen, "price.py");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}
