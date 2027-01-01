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

impl App {
    fn start(project: &Project, vars: &[(&str, &str)]) -> App {
        App::start_by(project, vars, None)
    }

    /// With a script, a shell with job control runs that, and `$0` in it is the binary.
    fn start_by(project: &Project, vars: &[(&str, &str)], script: Option<&str>) -> App {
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
        if let Some(script) = script {
            command = Command::new("sh");
            // As an option of the shell itself, bash 3.2 forgets it, which is `sh` on macOS.
            let script = format!("set -m; {script}");
            command.args(["-c", &script, env!("CARGO_BIN_EXE_chaos")]);
        } else {
            command.arg("tui");
        }
        project.env(&mut command);
        command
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
        String::from_utf8_lossy(&self.seen.lock().unwrap()).into_owned()
    }

    /// Waits for a text after the first `from` bytes, and says where the output ends then.
    #[track_caller]
    fn wait_for(&self, from: usize, text: &str) -> usize {
        let end = self.comes(from, text, PATIENCE);
        end.unwrap_or_else(|| panic!("no {text:?} in {:?}", self.output().get(from..)))
    }

    /// As `wait_for`, and nothing when it does not come in time.
    fn comes(&self, from: usize, text: &str, time: Duration) -> Option<usize> {
        let until = Instant::now() + time;
        loop {
            let output = self.output();
            if output.get(from..).is_some_and(|new| new.contains(text)) {
                return Some(output.len());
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
        panic!("no {text:?} in {:?}", self.output().get(from..));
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

    /// For when an app that went to sleep does not give its shell the turn. Tells whether the app
    /// has stopped, and whether it or the shell goes on when it is woken.
    fn why_the_shell_waits(&self) -> String {
        let mut told = format!("no AWAY in {:?}", self.output());
        let before = self.processes();
        told += &format!("\npid ppid pgid tpgid stat wchan command: {before:#?}");
        let shell = self.child.id() as i32;
        let app = before.iter().map(|(pid, _)| *pid).find(|pid| *pid != shell);
        if let (true, Some(app)) = (cfg!(target_os = "macos"), app) {
            let sample = Command::new("sample")
                .args([&app.to_string(), "1", "-mayDie"])
                .output();
            let sample = sample.map(|it| String::from_utf8_lossy(&it.stdout).into_owned());
            let start = |text: String| text.chars().take(12_000).collect::<String>();
            told += &format!(
                "\nthe stacks of the app: {}",
                sample.map_or_else(|error| error.to_string(), start)
            );
        }
        for (what, pid, signal) in [
            ("SIGCHLD to the shell", Some(shell), libc::SIGCHLD),
            ("SIGCONT to the shell", Some(shell), libc::SIGCONT),
            ("SIGCONT to the app", app, libc::SIGCONT),
        ] {
            let Some(pid) = pid else { continue };
            let seen = self.output().len();
            // SAFETY: a plain system call. The shell has not been waited for, and it has the app.
            let sent = unsafe { libc::kill(pid, signal) };
            std::thread::sleep(Duration::from_secs(2));
            let output = self.output();
            let after = self.processes();
            told += &format!(
                "\nafter {what} ({sent}): {:?}, {after:#?}",
                output.get(seen..)
            );
        }
        told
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
        let now = mode(self.keys.as_ref().unwrap());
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
    assert_ne!(
        mode(app.keys.as_ref().unwrap()).c_lflag,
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
    let script = "\"$0\" tui; echo AWAY; sleep 1; echo AGAIN; fg";
    let mut app = App::start_by(&project, &[], Some(script));
    app.wait_for(0, "quit");
    app.press("\x1a");
    if app.comes(0, "AWAY", PATIENCE).is_none() {
        let why = app.why_the_shell_waits();
        // Without Chaos, to see whether it is the shell and this terminal.
        let script = "sh -c 'kill -TSTP 0'; echo AWAY";
        let other = App::start_by(&project, &[], Some(script));
        let comes = other.comes(0, "AWAY", Duration::from_secs(5)).is_some();
        panic!(
            "{why}\na shell that stops gives AWAY: {comes}, {:#?}",
            other.processes()
        );
    }
    app.is_given_back();
    app.wait_for(0, "AGAIN");
    let seen = app.output().find("AGAIN").unwrap();
    // All of it is drawn again.
    app.wait_for(seen, "quit");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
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
    app.press("i");
    app.wait_for(0, "IGNORE MISTAKE");
    app.press("Mine.\r");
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
    app.press_until("\x1b[Hi", seen, ".chaos/ignored.json");
    std::fs::write(&file, mine.replace("Mine.", "Theirs.")).unwrap();
    app.press("Mine.\r");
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
    app.press("i");
    app.wait_for(0, "IGNORE MISTAKE");
    app.press("Nobody orders for exactly 100.\r");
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
    app.press("\x1b[F");
    app.wait_for(seen, "WHY IT FAILED");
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
    std::fs::write(&file, good).unwrap();
    let seen = app.output().len();
    app.press("r");
    app.wait_for(seen, "price.py");
    app.press("q");
    assert_eq!(app.end().0.code(), Some(0));
}
