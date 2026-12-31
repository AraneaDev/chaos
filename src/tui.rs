//! `chaos tui`: the terminal app. The screen has the main thread and only draws and reads keys.
//! `state` decides what a key or a message does, without a terminal or a file. The work has a
//! thread of its own.

mod canvas;
mod connect;
mod data;
mod input;
mod job;
mod kit;
mod look;
mod options;
#[cfg(test)]
mod samples;
mod settings;
mod state;
mod term;
mod text;
mod view;
mod work;

pub use look::Asked;

use crate::cli::{fail, user_with_host};
use crossterm::event::{Event as Input, KeyEventKind, poll, read};
use look::Look;
use state::{Action, Event, State};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use term::Guard;
use text::shown;
use work::Work;

/// How long the screen waits for a key before it looks at what the work has to say.
const WAIT: Duration = Duration::from_millis(50);

/// `folder` is where the app works, as if it was started there.
pub fn run(folder: Option<&Path>, asked: Asked) -> ExitCode {
    if !term::is_there() {
        return fail("chaos tui needs a terminal. For a script, use `chaos triage --json`.");
    }
    if let Some(folder) = folder
        && let Err(error) = std::env::set_current_dir(folder)
    {
        return fail(&format!(
            "cannot open the folder {}: {error}",
            folder.display()
        ));
    }
    let user = match user_with_host() {
        Ok(user) => user,
        Err(error) => return fail(&error),
    };
    let folder = match std::env::current_dir().and_then(|folder| folder.canonicalize()) {
        Ok(folder) => folder,
        Err(error) => return fail(&format!("cannot find the current folder: {error}")),
    };
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    let look = Look::of(asked, |name| std::env::var(name).ok());
    let mut state = State::new(look, shown(name.to_string_lossy()), now());
    let (send, events) = mpsc::channel();
    let work = match Work::start(folder, user, send) {
        Ok(work) => work,
        Err(error) => return fail(&error),
    };
    let mut guard = match Guard::new() {
        Ok(guard) => guard,
        Err(error) => {
            drop(work);
            return fail(&format!("cannot use this terminal: {error}"));
        }
    };
    let code = turn(&mut guard, &mut state, &work, &events);
    if code.is_err() {
        // Nobody can see the screen any more, and what runs has to end.
        drop(guard);
        drop(work);
    } else {
        drop(work);
        drop(guard);
    }
    match code {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            // There can be nobody to tell it, which `eprintln!` would panic on.
            let _ = writeln!(
                std::io::stderr(),
                "chaos: cannot use this terminal any more: {error}"
            );
            ExitCode::from(1)
        }
    }
}

/// Draws and waits, until something asks to leave.
fn turn(
    guard: &mut Guard,
    state: &mut State,
    work: &Work,
    events: &mpsc::Receiver<Event>,
) -> std::io::Result<u8> {
    let mut actions = state.start();
    let mut is_old = true;
    let mut has_more = false;
    loop {
        for action in std::mem::take(&mut actions) {
            match action {
                Action::Leave(code) => return Ok(code),
                Action::Sleep => {
                    if !guard.sleep()? {
                        state.say("Nothing here could wake the app again. Press q to leave it.");
                    }
                }
                Action::Order(order) => work.send(order),
            }
            is_old = true;
        }
        if is_old {
            let size = guard.screen.size()?;
            state.size = (size.width, size.height);
            guard.screen.draw(|frame| view::draw(state, frame))?;
            is_old = false;
        }
        // Of what was read at once, the rest is with crossterm and not in the terminal any more.
        term::wait(if has_more { Duration::ZERO } else { WAIT })?;
        has_more = poll(Duration::ZERO)?;
        if has_more {
            let event = match read()? {
                Input::Key(key) if key.kind != KeyEventKind::Release => Event::Key(key),
                Input::Paste(text) => Event::Paste(text),
                Input::Resize(..) => Event::Redraw,
                _ => continue,
            };
            actions.extend(state.update(event));
            is_old = true;
        }
        while let Ok(event) = events.try_recv() {
            actions.extend(state.update(event));
            is_old = true;
        }
        is_old |= state.tick(now());
        #[cfg(debug_assertions)]
        if std::env::var("CHAOS_TEST_TUI_PANIC")
            .is_ok_and(|when| when != "testing" || state.is_testing())
        {
            panic!("a panic on purpose");
        }
    }
}

#[cfg(test)]
pub(crate) fn detail_for_tests(again: &crate::reopen::Reopened) -> data::Detail {
    data::detail_of(again)
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}
