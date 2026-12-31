//! Takes the terminal for the app and always gives it back: at the end, on an error, on a panic,
//! before the shell gets it with ctrl+z, and when the process is aborted.

use crossterm::cursor::{Hide, Show};
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::cell::UnsafeCell;
use std::io::{self, IsTerminal, Stdout, stdout};
use std::mem::ManuallyDrop;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

pub type Screen = Terminal<CrosstermBackend<Stdout>>;

/// Paste mode off, colours off, cursor on, back to the first screen: `give_back` for a handler
/// that may not allocate or lock.
const RESTORE: &[u8] = b"\x1b[?2004l\x1b[0m\x1b[?25h\x1b[?1049l";

/// Whether the app has the terminal now.
static TAKEN: AtomicBool = AtomicBool::new(false);
static BEFORE: Before = Before(UnsafeCell::new(None));

/// The mode of the terminal before the app took it.
struct Before(UnsafeCell<Option<libc::termios>>);

// SAFETY: written once, before `TAKEN` is set and the handler is in place, and only read after.
unsafe impl Sync for Before {}

pub fn is_there() -> bool {
    let is_dumb = std::env::var("TERM").is_ok_and(|term| term == "dumb");
    io::stdin().is_terminal() && stdout().is_terminal() && !is_dumb
}

/// Waits until there is something to read, at most this long. A terminal that is gone is an error.
/// This has to be asked before crossterm reads: at the end of its input it would read for ever.
pub fn wait(time: Duration) -> io::Result<bool> {
    let mut input = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let time = i32::try_from(time.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: it gets one valid entry, and says that it is one.
    if unsafe { libc::poll(&raw mut input, 1, time) } < 0 {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::Interrupted => Ok(false),
            _ => Err(error),
        };
    }
    match input.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) {
        0 => Ok(input.revents != 0),
        _ => Err(io::Error::new(io::ErrorKind::BrokenPipe, "it is gone")),
    }
}

/// Gives the terminal back when it is dropped.
pub struct Guard {
    /// Never dropped: ratatui would then show the cursor, which `give_back` does as well, and tell
    /// with `eprintln!` that it could not, which panics when the terminal is gone.
    pub screen: ManuallyDrop<Screen>,
}

impl Guard {
    /// What was switched on is switched off again when a later step fails.
    pub fn new() -> io::Result<Guard> {
        watch_for_the_worst();
        take()?;
        match Terminal::new(CrosstermBackend::new(stdout())) {
            Ok(screen) => Ok(Guard {
                screen: ManuallyDrop::new(screen),
            }),
            Err(error) => {
                give_back();
                Err(error)
            }
        }
    }

    /// Stops the process as ctrl+z does, and takes the terminal again when it goes on.
    pub fn sleep(&mut self) -> io::Result<()> {
        give_back();
        // SAFETY: raise has no conditions. SIGSTOP and not SIGTSTP, which has a handler here.
        // The whole group stops, or a shell that started a wrapper would keep waiting.
        unsafe { libc::kill(0, libc::SIGSTOP) };
        take()?;
        // A new one draws every cell again. `clear` of the old one would ask the terminal where its
        // cursor is, and fail when that gives no answer.
        execute!(stdout(), Clear(ClearType::All))?;
        self.screen = ManuallyDrop::new(Terminal::new(CrosstermBackend::new(stdout()))?);
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        give_back();
    }
}

fn take() -> io::Result<()> {
    enable_raw_mode()?;
    TAKEN.store(true, Ordering::SeqCst);
    let done = execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste, Hide);
    if done.is_err() {
        give_back();
    }
    done
}

/// Every step is tried, also when another one fails. A second time changes nothing.
fn give_back() {
    if !TAKEN.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = execute!(stdout(), DisableBracketedPaste);
    let _ = execute!(stdout(), LeaveAlternateScreen);
    let _ = execute!(stdout(), Show);
    let _ = disable_raw_mode();
}

/// A panic of the screen gives the terminal back before it prints. One of the work prints nothing,
/// because the app shows it. An abort, such as a stack that is too deep, gives it back too.
fn watch_for_the_worst() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let screen: ThreadId = std::thread::current().id();
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == screen {
                give_back();
                print(info);
            } else if !TAKEN.load(Ordering::SeqCst) {
                print(info);
            }
        }));
        // SAFETY: tcgetattr fills the struct it gets, and is only trusted when it says so. The
        // handler only calls what may be called in one.
        unsafe {
            let mut mode: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &raw mut mode) == 0 {
                *BEFORE.0.get() = Some(mode);
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_abort as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND | libc::SA_ONSTACK;
            libc::sigaction(libc::SIGABRT, &raw const action, std::ptr::null_mut());
        }
    });
}

extern "C" fn on_abort(_: libc::c_int) {
    if TAKEN.swap(false, Ordering::SeqCst) {
        // SAFETY: write and tcsetattr may be called in a handler, and `BEFORE` does not change
        // any more.
        unsafe {
            libc::write(libc::STDOUT_FILENO, RESTORE.as_ptr().cast(), RESTORE.len());
            if let Some(mode) = &*BEFORE.0.get() {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, mode);
            }
        }
    }
    // SAFETY: raise may be called in a handler. This one is there only once, so the abort goes on
    // as it would have, as soon as this returns.
    unsafe { libc::raise(libc::SIGABRT) };
}
