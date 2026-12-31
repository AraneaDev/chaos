//! Draws the state. The same state and size always give the same cells.

mod code;
mod connect;
mod dialogs;
mod file;
mod files;
mod help;
mod live;
mod next;
mod progress;
mod score;
mod settings;

use super::canvas::{ACCENT, BOLD, Canvas, Ink, KEY, QUIET, TEXT, TITLE, WRONG};
use super::kit::colours::marks;
use super::look::{Ground, Role};
use super::state::State;
use super::text::{Shown, shown};
use ratatui::Frame;
use ratatui::layout::Rect;

/// Below this nothing can be read any more.
const SMALLEST: (u16, u16) = (60, 16);

/// A key and what it does.
type Hint = (&'static str, &'static str);

/// The keys of a screen: first the one that is most useful now, and then a few others.
type Hints = Vec<Hint>;

/// More than these are in the help.
const MOST_HINTS: usize = 4;

pub fn draw(state: &State, frame: &mut Frame) {
    let buffer = frame.buffer_mut();
    if buffer.area.width < SMALLEST.0 || buffer.area.height < SMALLEST.1 {
        return too_small(&mut Canvas::new(buffer, state.look));
    }
    screen(state, &mut Canvas::with_edges(buffer, state.look));
}

/// Whether the panels of a file stand next to one another in a terminal of this size.
pub fn has_room((width, height): (u16, u16)) -> bool {
    is_big(super::canvas::page(Rect::new(0, 0, width, height)))
}

/// Whether there is room for more than one panel, on a page of this size.
fn is_big(area: Rect) -> bool {
    area.width >= 94 && area.height >= 27
}

fn screen(state: &State, c: &mut Canvas) {
    let hints = match &state.open {
        _ if state.settings.is_some() => settings::draw(state, c),
        _ if state.connect.is_some() => connect::draw(state, c),
        _ if state.shows_job => progress::draw(state, c),
        Some(view) => file::draw(state, view, c),
        None => files::draw(state, c),
    };
    keys(c, &hints, !state.is_typing());
    let area = c.area();
    if let Some(said) = &state.said {
        c.put(
            3,
            area.height - 2,
            area.width - 3,
            said.text.clone(),
            wrong_if(said.is_wrong),
        );
    }
    if let Some(dialog) = &state.dialog {
        let hints = dialogs::draw(dialog, c);
        keys(c, &hints, false);
    }
    if let Some(scrolled) = state.help {
        help::draw(c, scrolled);
        keys(c, &[("esc", "close"), ("↑↓", "move")], false);
    }
}

fn too_small(c: &mut Canvas) {
    let area = c.area();
    let text = shown(format!(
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
        super::job::Phase::Stopping => "the audit stops".to_string(),
        _ if job.total == 0 => "an audit starts".to_string(),
        _ => format!("{} of {} mistakes tried", job.done, job.total),
    };
    Some((shown(format!("{text} (p)")), ACCENT))
}

/// The first row: the project and where you are in it, and at the right what is good to know there.
fn top(state: &State, c: &mut Canvas, places: &[Shown], right: &[(Shown, Ink)]) {
    let end = c.area().width;
    let mut x = 0;
    if !c.look.ascii {
        x = c.put(x, 0, end, marks::CHAOS, Ink(Role::Accent, true)) + 1;
    }
    x = c.put(x, 0, end, "chaos", BOLD);
    let mut right: Vec<_> = right.iter().filter(|(text, _)| !text.is_empty()).collect();
    let fact = job_fact(state).filter(|_| !state.shows_job);
    if let Some(fact) = &fact {
        right = vec![fact];
    }
    let taken: u16 = right.iter().map(|(text, _)| text.width()).sum();
    let places: Vec<&Shown> = std::iter::once(&state.place).chain(places).collect();
    let wanted: u16 = places.iter().map(|place| place.width() + 5).sum();
    // The place where you are is worth more than the rest, but what runs always shows.
    let has_right = fact.is_some() || x + wanted + 2 <= end.saturating_sub(taken);
    let from = if has_right {
        end.saturating_sub(taken)
    } else {
        end
    };
    for (at, place) in places.iter().enumerate() {
        let is_last = at + 1 == places.len();
        // What comes after it still has to fit.
        let after: u16 = places[at + 1..].iter().map(|p| p.width().min(24) + 5).sum();
        let last = from.saturating_sub(2 + after);
        if x + 6 > last {
            continue;
        }
        x = c.put(x + 2, 0, last, "›", QUIET) + 2;
        let ink = if is_last { TEXT } else { QUIET };
        x = c.put(x, 0, last, place.cut_path(last - x), ink);
    }
    if has_right {
        let mut x = from;
        for (text, ink) in right {
            x = c.put(x, 0, end, text.clone(), *ink);
        }
    }
}

/// The last row. The first key is a block, for it is what to do now.
fn keys(c: &mut Canvas, hints: &[Hint], has_help: bool) {
    const HELP: Hint = ("?", "all keys");
    let area = c.area();
    let y = area.height - 1;
    c.clear(Rect::new(0, y, area.width, 1));
    let width = |(key, what): &Hint| Shown::from(*key).width() + 1 + Shown::from(*what).width();
    let mut end = area.width;
    if has_help {
        let x = end - width(&HELP);
        let after = c.put(x, y, end, HELP.0, KEY) + 1;
        c.put(after, y, end, HELP.1, QUIET);
        end = x - 2;
    }
    let mut x = 0;
    for (at, hint) in hints.iter().take(MOST_HINTS).enumerate() {
        let (key, what) = *hint;
        if at == 0 {
            block(c, y, end.min(width(hint) + 4), *hint);
            x = width(hint) + 7;
            continue;
        }
        if x + width(hint) > end {
            return;
        }
        x = c.put(x, y, end, key, KEY) + 1;
        x = c.put(x, y, end, what, QUIET) + 3;
    }
}

/// The block of the first key. Without grounds it stands between brackets.
fn block(c: &mut Canvas, y: u16, end: u16, (key, what): Hint) {
    c.fill(Rect::new(0, y, end, 1), Ground::Selected);
    if !c.look.has_grounds() {
        c.put(0, y, end, "[", KEY);
        c.right(0, y, end, "]", KEY);
    }
    let x = c.put(2, y, end - 1, key, KEY) + 1;
    c.put(x, y, end - 1, what, BOLD);
}

/// A box on top of the rest, in the middle, with a title. Returns the part for its text.
fn dialog(c: &mut Canvas, width: u16, height: u16, title: Shown, right: &str) -> Rect {
    let area = c.area();
    let width = width.min(area.width);
    let height = height.min(area.height - 2);
    let at = Rect::new(
        (area.width - width) / 2,
        (area.height - 1 - height) / 2,
        width,
        height,
    );
    // One cell around it stays empty, so that it does not touch what is under it.
    let beside = at.x.min(1);
    c.clear(Rect::new(at.x - beside, at.y, width + 2 * beside, height));
    c.panel(at, Ground::Raised, Some(Ink(Role::Second, false)));
    let inner = Rect::new(at.x + 3, at.y + 1, width - 6, height - 2);
    let x = c.put(inner.x, inner.y, inner.right(), title, TITLE);
    c.right(x + 2, inner.y, inner.right(), shown(right), QUIET);
    Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2)
}

/// `a long condition can be true` in a short row: what goes is a part of the code, as the end says
/// what is wrong.
fn short_says(says: &Shown, room: u16) -> Shown {
    if says.width() <= room {
        return says.clone();
    }
    let text = says.as_str();
    let end = [" can be ", " can ", " goes unnoticed"];
    let at = end.iter().find_map(|end| text.rfind(end));
    let Some((code, end)) = at.map(|at| text.split_at(at)) else {
        return says.cut(room);
    };
    let end = shown(end);
    match room.checked_sub(end.width()) {
        Some(left) if left >= 8 => shown(format!(
            "{}{}",
            shown(code).cut(left).as_str(),
            end.as_str()
        )),
        _ => says.cut(room),
    }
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
