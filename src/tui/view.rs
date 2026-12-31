//! Draws the state. The same state and size always give the same cells.

mod code;
mod connect;
mod dialogs;
mod file;
mod files;
mod help;
mod progress;
mod settings;

use super::canvas::{ACCENT, BOLD, Canvas, Ink, KEY, QUIET, TEXT, TITLE, WRONG};
use super::kit::colours::marks;
use super::look::Role;
use super::state::State;
use super::text::Shown;
use ratatui::Frame;
use ratatui::layout::Rect;

/// Below this nothing can be read any more.
const SMALLEST: (u16, u16) = (60, 16);

/// A key and what it does.
type Hint = (&'static str, &'static str);

pub fn draw(state: &State, frame: &mut Frame) {
    let mut canvas = Canvas::new(frame.buffer_mut(), state.look);
    screen(state, &mut canvas);
}

/// Whether an open file has its changes in a panel of their own.
pub fn has_changes_list((width, height): (u16, u16)) -> bool {
    width >= 100 && height >= 28
}

fn screen(state: &State, c: &mut Canvas) {
    let area = c.area();
    if area.width < SMALLEST.0 || area.height < SMALLEST.1 {
        return too_small(c);
    }
    let hints: &[Hint] = match &state.open {
        _ if state.settings.is_some() => settings::draw(state, c),
        _ if state.connect.is_some() => connect::draw(state, c),
        _ if state.shows_job => progress::draw(state, c),
        Some(view) => {
            file::draw(state, view, c);
            &[
                ("↑↓", "move"),
                ("esc", "back"),
                ("a", "audit"),
                ("v", "verify"),
                ("i", "ignore"),
                ("space", "choose"),
                ("tab", "next panel"),
            ]
        }
        None => {
            files::draw(state, c);
            match state.files.is_searching {
                true => &[("enter", "to the list"), ("esc", "clear")],
                false => &[
                    ("↑↓", "move"),
                    ("enter", "open"),
                    ("a", "audit"),
                    ("A", "audit all"),
                    ("v", "verify"),
                    ("/", "search"),
                    ("s", "settings"),
                    ("m", "connect"),
                ],
            }
        }
    };
    keys(c, &[("?", "help"), ("q", "quit")], hints);
    if let Some(said) = &state.said {
        let area = c.area();
        c.put(
            2,
            area.height - 2,
            area.width - 2,
            said.text.clone(),
            wrong_if(said.is_wrong),
        );
    } else if state.shows_files() {
        files::notes(state, c);
    }
    if let Some(dialog) = &state.dialog {
        let hints = dialogs::draw(dialog, c);
        keys(c, &[], hints);
    }
    if let Some(scrolled) = state.help {
        help::draw(c, scrolled);
        keys(c, &[], &[("↑↓", "move"), ("esc", "close")]);
    }
}

fn too_small(c: &mut Canvas) {
    let area = c.area();
    let text = super::text::shown(format!(
        "Too small: {}x{}. It needs {}x{}.",
        area.width, area.height, SMALLEST.0, SMALLEST.1
    ));
    for (y, line) in text.wrap(area.width).into_iter().enumerate() {
        c.put(0, y as u16, area.width, line, TEXT);
    }
}

/// What runs, for the first row of the other screens.
fn job_fact(state: &State) -> Option<(Shown, Ink)> {
    let job = state.job.as_ref().filter(|job| job.is_busy())?;
    let text = match &job.phase {
        super::job::Phase::Stopping => "stopping".to_string(),
        _ if job.total == 0 => "audit starts".to_string(),
        _ => format!("testing {}/{}", job.done, job.total),
    };
    Some((super::text::shown(format!("{text} (p)")), ACCENT))
}

/// The first row: the name of the app and where you are, and at the right what is true for all.
fn top(c: &mut Canvas, left: &[(Shown, Ink)], right: &[(Shown, Ink)]) {
    let end = c.area().width;
    let mut x = 0;
    if !c.look.ascii {
        x = c.put(x, 0, end, marks::CHAOS, Ink(Role::Accent, true)) + 1;
    }
    x = c.put(x, 0, end, "chaos", BOLD) + 3;
    x = c.put(x, 0, end, "▸", ACCENT) + 1;
    let taken: u16 = right.iter().map(|(text, _)| text.width()).sum();
    let from = end.saturating_sub(taken);
    // The place where you are is worth more than the rest.
    let wanted: u16 = left.iter().map(|(text, _)| text.width()).sum();
    if x + wanted + 2 <= from {
        c.parts(x, 0, end, left);
        c.parts(from, 0, end, right);
    } else {
        c.parts(x, 0, end, left);
    }
}

/// The last row. `right` always shows, and of `left` what there is room for.
fn keys(c: &mut Canvas, right: &[Hint], left: &[Hint]) {
    let area = c.area();
    let y = area.height - 1;
    c.clear(Rect::new(0, y, area.width, 1));
    let width = |(key, what): &Hint| Shown::from(*key).width() + 1 + Shown::from(*what).width();
    let taken: u16 = right.iter().map(|hint| width(hint) + 3).sum();
    let end = area.width.saturating_sub(taken);
    let mut put = |mut x: u16, end: u16, hints: &[Hint]| {
        for hint in hints {
            if x + width(hint) > end {
                return;
            }
            x = c.put(x, y, end, hint.0, KEY) + 1;
            x = c.put(x, y, end, hint.1, QUIET) + 3;
        }
    };
    put(0, end, left);
    put(end + 3, area.width, right);
}

/// A box on top of the rest, in the middle, with a title. Returns the part for its text.
fn dialog(c: &mut Canvas, width: u16, height: u16, title: Shown, right: &str) -> Rect {
    let area = c.area();
    let width = width.min(area.width - 2);
    let height = height.min(area.height - 2);
    let at = Rect::new(
        (area.width - width) / 2,
        (area.height - 1 - height) / 2,
        width,
        height,
    );
    // One cell around it stays empty, so that it does not touch what is under it.
    c.clear(Rect::new(at.x - 1, at.y, width + 2, height));
    c.panel(
        at,
        super::look::Ground::Raised,
        Some(Ink(Role::Second, false)),
    );
    let inner = Rect::new(at.x + 3, at.y + 1, width - 6, height - 2);
    let x = c.put(inner.x, inner.y, inner.right(), title, TITLE);
    c.right(
        x + 2,
        inner.y,
        inner.right(),
        super::text::shown(right),
        QUIET,
    );
    Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2)
}

/// The first row that shows, so that `selected` is in view: in the middle when there is more.
fn scroll(selected: usize, rows: usize, room: usize) -> usize {
    let last = rows.saturating_sub(room);
    selected.saturating_sub(room / 2).min(last)
}

fn wrong_if(is_wrong: bool) -> Ink {
    if is_wrong { WRONG } else { TEXT }
}

#[cfg(test)]
mod tests;
