//! What this machine can run, and setup with its questions.

use super::super::canvas::{
    ACCENT, BOLD, Canvas, GOOD, Ink, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet,
};
use super::super::connect::{ConnectView, Phase, Step};
use super::super::look::Ground;
use super::super::state::State;
use super::super::text::{Shown, many, shown};
use super::{Hints, is_big, top};
use crate::setup::{LEFT, Outcome};
use ratatui::layout::Rect;

pub fn draw(state: &State, c: &mut Canvas) -> Hints {
    let Some(view) = &state.connect else {
        return Vec::new();
    };
    top(
        state,
        c,
        &["connect".into()],
        &[("nothing is done without your yes".into(), QUIET)],
    );
    let area = c.area();
    let bottom = c.bottom();
    if is_big(area) {
        let left = area.width * 7 / 20;
        let half = (bottom - 2) / 2;
        machine(view, c, Rect::new(0, 2, left, half));
        steps(view, c, Rect::new(0, 3 + half, left, bottom - 3 - half));
        set_up(
            view,
            c,
            Rect::new(left + 1, 2, area.width - left - 1, bottom - 2),
        );
    } else if let Phase::Ready = view.phase {
        let half = (bottom - 2) / 2;
        machine(view, c, Rect::new(0, 2, area.width, half));
        set_up(
            view,
            c,
            Rect::new(0, 3 + half, area.width, bottom - 3 - half),
        );
    } else {
        // Once setup runs it needs the room.
        set_up(view, c, Rect::new(0, 2, area.width, bottom - 2));
    }
    match &view.phase {
        Phase::Ready => vec![("enter", "start setup"), ("esc", "back")],
        Phase::Works => Vec::new(),
        Phase::Asks(question) if question.field.is_some() => {
            vec![("enter", "answer"), ("esc", "skip")]
        }
        Phase::Asks(_) => vec![("y", "yes, do this"), ("n", "no"), ("↑↓", "read back")],
        Phase::Ended(_) => vec![
            ("esc", "back"),
            ("↑↓", "read back"),
            ("enter", "start again"),
        ],
    }
}

/// A language as `chaos check` names it: its name, whether it is on, and the rest.
fn language(line: &Shown) -> Option<(&str, bool, &str)> {
    let (name, rest) = line.as_str().split_once(": ")?;
    match rest.strip_prefix("on, ") {
        Some(tool) => Some((name, true, tool)),
        None => rest.strip_prefix("off. ").map(|why| (name, false, why)),
    }
}

fn machine(view: &ConnectView, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + 3, area.right() - 3);
    c.put(x, area.y + 1, end, "THIS MACHINE", TITLE);
    let bottom = area.bottom() - 1;
    let mut y = area.y + 3;
    let Some(lines) = &view.check else {
        c.put(x, y, end, "Looks which languages it can run.", QUIET);
        return;
    };
    let mut below: Vec<Shown> = Vec::new();
    for line in lines {
        if y >= bottom {
            return;
        }
        let Some((name, is_on, rest)) = language(line) else {
            below.push(line.clone());
            continue;
        };
        let (sign, ink, says) = match is_on {
            true => ("●", GOOD, "on"),
            false => ("✕", WRONG, "off"),
        };
        c.put(x, y, x + 2, sign, ink);
        let short = name.split(" and ").next().unwrap_or(name);
        c.put(x + 2, y, x + 14, shown(short), BOLD);
        if is_on {
            let version = rest.split(" at ").next().unwrap_or(rest);
            c.put(x + 15, y, end - 4, shown(version), QUIET);
        } else {
            below.push(shown(format!("{name} is off. {rest}")));
        }
        c.right(end - 4, y, end, says, if is_on { TEXT } else { QUIET });
        y += 1;
    }
    let below = below.iter().flat_map(|line| line.wrap(end - x));
    for (y, line) in (y + 1..bottom).zip(below) {
        c.put(x, y, end, line, QUIET);
    }
}

fn steps(view: &ConnectView, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + 3, area.right() - 3);
    c.put(x, area.y + 1, end, "STEPS OF SETUP", TITLE);
    for (y, (name, step)) in (area.y + 3..area.bottom() - 1).zip(view.steps()) {
        let is_now = step == Step::Now;
        let (sign, ink, says) = match step {
            Step::Waits => ("·", QUIET, ""),
            Step::Now if matches!(view.phase, Phase::Asks(_)) => ("▸", ACCENT, "your answer"),
            Step::Now => ("▸", ACCENT, "working"),
            Step::Yes => ("●", GOOD, "you said yes"),
            Step::NotDone => ("✕", WRONG, "not done"),
            Step::No => ("-", QUIET, "you said no"),
            Step::NoQuestion => ("●", QUIET, "nothing to ask"),
            Step::Passed => ("-", QUIET, "not asked"),
        };
        if is_now {
            c.select(Rect::new(area.x, y, area.width, 1), true);
        }
        c.put(x, y, x + 2, sign, ink);
        let name_ink = match step {
            Step::Passed => QUIET,
            _ => bold_if(is_now),
        };
        // The words beside it are at most 14 cells.
        let room = if says.is_empty() { end } else { end - 15 };
        c.put(x + 2, y, room, name, name_ink);
        c.right(end - 15, y, end, says, quiet(is_now));
    }
}

fn set_up(view: &ConnectView, c: &mut Canvas, area: Rect) {
    let (x, end) = (area.x + 3, area.right() - 3);
    if area.height < 8 {
        return;
    }
    if let Phase::Ready = view.phase {
        c.panel(area, Ground::Panel, None);
        c.put(x, area.y + 1, end, "SETUP", TITLE);
        let lines = [
            "Press enter to connect Chaos to Claude Code, Claude Desktop and Cursor. It can also name the folder with your code in your own settings.",
            "It shows each file and what it adds first, and does it only when you press y. A file that it changes keeps a copy beside it.",
            "Undoing it is a command: chaos uninstall.",
        ];
        let lines = lines
            .into_iter()
            .flat_map(|line| shown(line).wrap((end - x).min(100)));
        for (y, line) in (area.y + 3..area.bottom() - 1).zip(lines) {
            c.put(x, y, end, line, TEXT);
        }
        return;
    }
    let below = answer(view, c, area);
    let said = Rect::new(area.x, area.y, area.width, area.height - below - 1);
    transcript(view, c, said);
}

/// What setup waits for, or how it ended, at the bottom of `area`. Returns how high it is.
fn answer(view: &ConnectView, c: &mut Canvas, area: Rect) -> u16 {
    let (x, end) = (area.x + 3, area.right() - 3);
    let (title, edge, text, ink): (&'static str, Ink, Shown, Ink) = match &view.phase {
        Phase::Ready | Phase::Works => ("SETUP", ACCENT, "Working.".into(), QUIET),
        Phase::Asks(question) => ("YOUR ANSWER", LOOK, question.text.clone(), BOLD),
        Phase::Ended(Ok(Outcome::Done)) => ("SETUP", GOOD, "Setup is done.".into(), GOOD),
        Phase::Ended(Ok(Outcome::Left)) => ("SETUP", LOOK, LEFT.into(), LOOK),
        Phase::Ended(Err(error)) => ("SETUP", WRONG, error.clone(), WRONG),
    };
    let field = match &view.phase {
        Phase::Asks(question) => question.field.as_ref(),
        _ => None,
    };
    let most = usize::from(area.height / 3);
    let text: Vec<Shown> = text.wrap(end - x).into_iter().take(most).collect();
    let height = text.len() as u16 + 4 + u16::from(field.is_some());
    let at = Rect::new(area.x, area.bottom() - height, area.width, height);
    c.panel(at, Ground::Panel, Some(edge));
    c.put(x, at.y + 1, end, title, TITLE);
    for (y, line) in (at.y + 3..).zip(text) {
        c.put(x, y, end, line, ink);
    }
    if let Some(field) = field {
        let line = Rect::new(x, at.bottom() - 2, end - x, 1);
        c.fill(line, Ground::Sunken);
        c.parts(line.x, line.y, line.right(), &field.parts_in(line.width));
    }
    height
}

/// The end of what setup has said, unless the reader looks back.
fn transcript(view: &ConnectView, c: &mut Canvas, area: Rect) {
    c.panel(area, Ground::Panel, None);
    let (x, end) = (area.x + 3, area.right() - 3);
    c.put(x, area.y + 1, end, "WHAT SETUP SAYS", TITLE);
    if view.lines.is_empty() && matches!(view.phase, Phase::Works) {
        let text = "Looks which clients are here. Claude Code can take a while to answer.";
        for (y, line) in (area.y + 3..area.bottom() - 1).zip(shown(text).wrap(end - x)) {
            c.put(x, y, end, line, QUIET);
        }
    }
    // What is moved in is text for a file, or a command.
    let lines: Vec<(bool, Shown)> = view
        .lines
        .iter()
        .flat_map(|line| {
            let is_exact = line.as_str().starts_with("  ");
            // `wrap` is for words. The spaces before text for a file belong to it.
            let text = line.as_str().trim_start();
            let before = " ".repeat((line.as_str().len() - text.len()).min(20));
            let rows = shown(text).wrap(end - x - before.len() as u16).into_iter();
            rows.map(move |row| (is_exact, shown(before.clone() + row.as_str())))
        })
        .collect();
    let room = usize::from(area.height.saturating_sub(4));
    let last = lines.len().saturating_sub(room);
    let from = last.saturating_sub(view.scrolled);
    if from > 0 {
        let above = shown(format!("↑ {} above", many(from, "line")));
        c.right(x + 16, area.y + 1, end, above, QUIET);
    }
    for (y, (is_exact, line)) in (area.y + 3..area.bottom() - 1).zip(lines.into_iter().skip(from)) {
        if is_exact {
            c.fill(Rect::new(x - 1, y, end - x + 2, 1), Ground::Sunken);
        }
        c.put(x, y, end, line, if is_exact { BOLD } else { TEXT });
    }
}
