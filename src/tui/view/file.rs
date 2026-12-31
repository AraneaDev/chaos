//! One file with the places that its run has found, and the code around the chosen one.

use super::super::canvas::{
    BOLD, Canvas, GOOD, Ink, KEY, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet,
};
use super::super::data::{Detail, Kind, Place};
use super::super::job::Checked;
use super::super::look::Ground;
use super::super::state::{FilePanel, FileView, State};
use super::super::text::{Shown, ago, many, shown};
use super::{code, files, scroll, top};
use ratatui::layout::Rect;

pub fn draw(state: &State, view: &FileView, c: &mut Canvas) {
    let area = c.area();
    let row = state.row_of(&view.file);
    let known = row.and_then(|row| row.known.as_ref());
    let name = row.map_or_else(
        || shown(view.file.to_string_lossy()),
        |row| row.name.clone(),
    );
    let mut facts = Vec::new();
    if let Some(fact) = super::job_fact(state) {
        facts.extend([fact, (" · ".into(), QUIET)]);
    }
    if let Some(known) = known {
        if known.is_edited {
            facts.push(("edited since · ".into(), LOOK));
        }
        let run = format!(
            "run {} · {}",
            known.run,
            ago(state.now.saturating_sub(known.saved_at))
        );
        facts.push((shown(run), QUIET));
    }
    let taken: u16 = facts.iter().map(|(text, _)| text.width()).sum();
    top(
        c,
        &[(name.cut_path(area.width.saturating_sub(taken + 16)), BOLD)],
        &facts,
    );
    let detail = match known.map(|known| state.detail(&known.run)) {
        None => return say(c, "NO AUDIT YET", "Press a to audit this file.".into()),
        Some(None) => return say(c, "READING THE RUN", Shown::default()),
        Some(Some(Err(error))) => return say(c, "THIS RUN CANNOT BE SHOWN", error.clone()),
        Some(Some(Ok(detail))) => detail,
    };
    if let Some(problem) = known.and_then(|known| known.problem.as_ref()) {
        return say(c, "NO SCORE", problem.clone());
    }
    let is_big = super::has_changes_list((area.width, area.height));
    let y = if is_big { 2 } else { 1 };
    summary(c, detail, y, is_big);
    if detail.places.is_empty() {
        let text = match detail.score {
            None => "There is nothing in this file to change.",
            Some(_) => "Every change was caught. Nothing survived.",
        };
        c.put(2, y + 2, area.width, text, TEXT);
        return;
    }
    let place = &detail.places[view.place.min(detail.places.len() - 1)];
    let change = view.change.min(place.changes.len().saturating_sub(1));
    let bottom = area.height - 2;
    if is_big {
        let y = y + 2;
        let split = (area.width / 3 - 1).clamp(36, 64);
        let panel = (bottom - y) / 3;
        let panel = panel.clamp(8, 14);
        places(
            state,
            view,
            c,
            detail,
            Rect::new(0, y, split - 1, bottom - y),
            2,
        );
        let code_area = Rect::new(split, y, area.width - split, bottom - y - panel - 1);
        code_part(state, c, detail, place, change, code_area, 2);
        let at = Rect::new(split, bottom - panel, area.width - split, panel);
        about(state, view, c, place, change, at);
    } else {
        let y = y + 2;
        let words = words_of(place, change, area.width - 4);
        let words: Vec<Shown> = words.into_iter().take(2).collect();
        let words_y = bottom - words.len() as u16;
        let list = (words_y - y) / 2;
        places(state, view, c, detail, Rect::new(0, y, area.width, list), 1);
        let y = y + list + 1;
        let code_area = Rect::new(0, y, area.width, words_y - 1 - y);
        code_part(state, c, detail, place, change, code_area, 1);
        for (y, line) in (words_y..).zip(words) {
            c.put(2, y, area.width - 2, line, LOOK);
        }
    }
}

fn say(c: &mut Canvas, title: &'static str, text: Shown) {
    let end = c.area().width - 2;
    c.put(2, 2, end, title, TITLE);
    for (y, line) in (4..c.area().height - 2).zip(text.wrap(end - 2)) {
        c.put(2, y, end, line, TEXT);
    }
}

fn summary(c: &mut Canvas, detail: &Detail, y: u16, is_big: bool) {
    let end = c.area().width - 2;
    let count = &detail.count;
    let mut x = 0;
    match detail.score {
        Some(score) => {
            let (sign, ink) = files::sign(score);
            x = c.put(x, y, end, sign, ink) + 1;
            x = c.put(x, y, end, shown(format!("score {score}")), BOLD) + 2;
            if is_big {
                c.bar(x, y, 20, score.into(), 100, ink);
                x += 22;
            }
        }
        None => x = c.put(x + 2, y, end, "no score", QUIET) + 2,
    }
    let mut last = end;
    if let Some(limit) = &detail.limit {
        let limit = limit.cut(30);
        c.right(x, y, end, limit.clone(), LOOK);
        last = end - limit.width() - 2;
    }
    let numbers = [
        (count.scored(), "scored", true, TEXT),
        (count.caught, "caught", true, GOOD),
        (count.timed_out, "timed out", false, GOOD),
        (count.survived, "survived", true, WRONG),
        (count.not_reached, "not reached", true, LOOK),
        (count.ignored, "ignored", false, QUIET),
        (count.no_result, "without a result", false, QUIET),
    ];
    for (number, what, is_always, ink) in numbers {
        let ink = if number == 0 { QUIET } else { ink };
        let number = number.to_string();
        let wide = (number.len() + 1 + what.len()) as u16;
        if number == "0" && !is_always || x + 1 + wide > last {
            continue;
        }
        x = c.put(x + 1, y, last, shown(number), ink) + 1;
        x = c.put(x, y, last, what, QUIET) + 2;
    }
}

/// What a check said about the changes of one place, when it has said something of each.
fn together<'a>(changes: impl Iterator<Item = Option<&'a Checked>>) -> Option<(&'static str, Ink)> {
    let changes: Vec<&Checked> = changes.collect::<Option<_>>()?;
    let has = |what: fn(&Checked) -> bool| changes.iter().any(|checked| what(checked));
    Some(if has(|c| *c == Checked::Missed) {
        ("missed", LOOK)
    } else if has(|c| matches!(c, Checked::Unknown(_))) {
        ("unknown", QUIET)
    } else if has(|c| *c == Checked::Caught) {
        ("caught", GOOD)
    } else {
        ("gone", QUIET)
    })
}

fn checked_text(checked: &Checked) -> (Shown, Ink) {
    match checked {
        Checked::Caught => ("now caught".into(), GOOD),
        Checked::Missed => ("still missed".into(), LOOK),
        Checked::Gone => ("gone".into(), QUIET),
        Checked::Unknown(_) => ("unknown".into(), QUIET),
    }
}

/// The rows of the list: titles, blank rows and places.
enum Line {
    Blank,
    Title(&'static str, usize),
    Place(usize),
}

fn lines(places: &[Place], gap: u16) -> Vec<Line> {
    let mut lines = Vec::new();
    for (at, place) in places.iter().enumerate() {
        if at == 0 || places[at - 1].kind != place.kind {
            if at > 0 {
                lines.push(Line::Blank);
            }
            let title = match place.kind {
                Kind::Survived => "SURVIVED",
                Kind::NotReached => "NOT REACHED BY ANY TEST",
                Kind::Ignored => "IGNORED",
                Kind::Unknown => "UNKNOWN SINCE THE AUDIT",
                Kind::Gone => "GONE SINCE THE AUDIT",
                Kind::Note => "NOTES",
            };
            let of_kind = places.iter().filter(|p| p.kind == place.kind);
            let count = of_kind.map(|p| p.changes.len().max(1)).sum();
            lines.push(Line::Title(title, count));
            // The first title stands above the list.
            if at > 0 && gap > 1 {
                lines.push(Line::Blank);
            }
        }
        lines.push(Line::Place(at));
    }
    lines
}

/// `gap` is how much further down than the title the first row is.
fn places(state: &State, view: &FileView, c: &mut Canvas, detail: &Detail, area: Rect, gap: u16) {
    let end = area.right() - 2;
    let lines = lines(&detail.places, gap);
    let selected = view.place.min(detail.places.len() - 1);
    let selected_line = lines
        .iter()
        .position(|l| matches!(l, Line::Place(at) if *at == selected));
    let selected_line = selected_line.unwrap_or(0);
    // The title of the first kind stays, with its blank row.
    let has_focus = state.panel() == FilePanel::Places;
    c.panel(area, Ground::Panel, None);
    let area = inside(area, gap);
    let y = area.y + gap;
    let Some(Line::Title(title, count)) = lines.first() else {
        return;
    };
    let title_of = lines[..selected_line]
        .iter()
        .rev()
        .find_map(|line| match line {
            Line::Title(title, count) => Some((*title, *count)),
            _ => None,
        });
    let room = usize::from(area.bottom().saturating_sub(y));
    let from = scroll(selected_line, lines.len(), room).max(1);
    // Once the list has moved, the title above it is that of the selected place.
    let (title, count) = match from {
        1 => (*title, *count),
        _ => title_of.unwrap_or((title, *count)),
    };
    c.put(area.x + 2, area.y, end - 5, title, TITLE);
    c.number(area.y, end, count, QUIET);
    for (y, line) in (y..area.bottom()).zip(lines.iter().skip(from)) {
        match line {
            Line::Blank => {}
            Line::Title(title, count) => {
                c.put(area.x + 2, y, end - 5, *title, TITLE);
                c.number(y, end, *count, QUIET);
            }
            Line::Place(at) => {
                let place = &detail.places[*at];
                let is_selected = *at == selected;
                if is_selected {
                    c.select(Rect::new(area.x, y, area.width, 1), has_focus);
                }
                self::place(state, c, place, y, (area.x, end), is_selected);
            }
        }
    }
}

fn place(
    state: &State,
    c: &mut Canvas,
    place: &Place,
    y: u16,
    (x, end): (u16, u16),
    is_selected: bool,
) {
    if place.kind == Kind::Note {
        let text = place.words[0].clone();
        c.put(x + 2, y, end, text, bold_if(is_selected));
        return;
    }
    c.number(y, x + 6, place.line as usize, quiet(is_selected));
    let picked = state.open.as_ref().map(|open| &open.picked);
    if picked.is_some_and(|picked| place.changes.iter().any(|c| picked.contains(&c.number))) {
        c.put(x + 1, y, end, "▸", super::ACCENT);
    }
    let is_open = matches!(place.kind, Kind::Survived | Kind::NotReached);
    let ink = if is_open {
        bold_if(is_selected)
    } else {
        quiet(is_selected)
    };
    c.put(x + 8, y, x + 19, place.mutator.clone(), ink);
    // The class is above the code. Here there is no room for it.
    let function = place
        .function
        .as_str()
        .rsplit('.')
        .next()
        .unwrap_or_default();
    let function = shown(code::called(function));
    let run = state
        .open
        .as_ref()
        .and_then(|open| state.row_of(&open.file));
    let run = run
        .and_then(|row| row.known.as_ref())
        .map(|known| &known.run);
    let said = |number| run.and_then(|run| state.checked(run, number));
    let Some((text, ink)) = together(place.changes.iter().map(|change| said(change.number))) else {
        c.put(x + 20, y, end - 4, function, quiet(is_selected));
        return c.number(y, end, place.changes.len(), quiet(is_selected));
    };
    c.put(x + 20, y, end - 9, function, quiet(is_selected));
    c.right(x + 20, y, end, text, ink);
}

fn code_part(
    state: &State,
    c: &mut Canvas,
    detail: &Detail,
    place: &Place,
    change: usize,
    area: Rect,
    gap: u16,
) {
    let edge = (state.panel() == FilePanel::Code).then_some(super::ACCENT);
    c.panel(area, Ground::Panel, edge);
    let area = inside(area, gap);
    let (x, end) = (area.x + 2, area.right() - 2);
    if place.kind == Kind::Note {
        c.put(x, area.y, end, "NOTE", TITLE);
        let lines = place.words.iter().flat_map(|line| line.wrap(end - x));
        for (y, line) in (area.y + gap..area.bottom()).zip(lines) {
            c.put(x, y, end, line, TEXT);
        }
        return;
    }
    let after = c.put(x, area.y, end, "CODE", TITLE) + 2;
    c.right(after, area.y, end, code::where_is(place), QUIET);
    let lines = Rect::new(x, area.y + gap, end - x, area.height.saturating_sub(gap));
    let scrolled = state.open.as_ref().map_or(0, |open| open.scrolled);
    code::draw(c, detail, place, change, scrolled, lines);
}

/// The rows of a panel for its text: with a blank row below the title it also has one above it
/// and at its end.
fn inside(area: Rect, gap: u16) -> Rect {
    let pad = gap - 1;
    Rect::new(
        area.x,
        area.y + pad,
        area.width,
        area.height.saturating_sub(2 * pad),
    )
}

/// What there is to know of a change next to its code.
fn words_of(place: &Place, change: usize, room: u16) -> Vec<Shown> {
    if place.kind == Kind::Note {
        return Vec::new();
    }
    let words = code::words(place, change).into_iter();
    words.flat_map(|word| word.wrap(room)).collect()
}

fn about(state: &State, view: &FileView, c: &mut Canvas, place: &Place, change: usize, area: Rect) {
    if place.kind == Kind::Note {
        return;
    }
    let has_focus = state.panel() == FilePanel::Changes;
    let left = Rect::new(area.x, area.y, area.width / 2, area.height);
    let right = Rect::new(
        left.right() + 1,
        area.y,
        area.width - left.width - 1,
        area.height,
    );
    c.panel(left, Ground::Panel, Some(LOOK));
    c.panel(right, Ground::Panel, has_focus.then_some(super::ACCENT));
    let (x, end) = (area.x + 2, area.right() - 2);
    let half = left.right() - 2;
    let title = match place.kind {
        Kind::Ignored => "WHY IT IS IGNORED",
        Kind::Unknown => "UNKNOWN",
        Kind::Gone => "GONE",
        _ => "WHAT THE TESTS MISS",
    };
    let (top, bottom) = (area.y + 1, area.bottom() - 1);
    c.put(x, top, half, title, TITLE);
    let mut lines = words_of(place, change, half - x);
    let said = place.changes.get(change).and_then(|change| {
        state.checked(
            &state.row_of(&view.file)?.known.as_ref()?.run,
            change.number,
        )
    });
    let next: Shown = match place.kind {
        Kind::Ignored => "Press u to bring it back.".into(),
        Kind::Unknown | Kind::Gone => Shown::default(),
        _ if said == Some(&Checked::Caught) => "Press a to audit again, for the new score.".into(),
        _ => "Add a test, then press v to verify.".into(),
    };
    if let Some(Checked::Unknown(reason)) = said {
        lines.extend(shown(format!("Unknown: {}", reason.as_str())).wrap(half - x));
    }
    lines.push(Shown::default());
    let lines = lines.into_iter().map(|line| (line, TEXT));
    let next = next.wrap(half - x).into_iter().map(|line| (line, QUIET));
    for (y, (line, ink)) in (top + 2..bottom).zip(lines.chain(next)) {
        c.put(x, y, half, line, ink);
    }
    let x = right.x + 2;
    c.put(x, top, end - 4, "CHANGES HERE", TITLE);
    c.number(top, end, place.changes.len(), QUIET);
    let tests = place
        .changes
        .get(change)
        .and_then(|change| change.tests_run);
    let y = top + 2;
    let rows = bottom.saturating_sub(y + if tests.is_some() { 3 } else { 0 });
    let from = scroll(change, place.changes.len(), rows.into());
    for (index, row) in place
        .changes
        .iter()
        .enumerate()
        .skip(from)
        .take(rows.into())
    {
        let y = y + (index - from) as u16;
        let is_selected = index == change;
        if is_selected && place.changes.len() > 1 {
            c.select(Rect::new(x - 2, y, area.right() - x + 2, 1), has_focus);
        }
        let sign = if view.picked.contains(&row.number) {
            "▸"
        } else {
            ""
        };
        let number = shown(format!("{sign}#{}", row.number));
        let at = c.put(x, y, end, number, if is_selected { KEY } else { QUIET }) + 2;
        let mut room = end;
        if let Some(checked) = state
            .row_of(&view.file)
            .and_then(|file| state.checked(&file.known.as_ref()?.run, row.number))
        {
            let (text, ink) = checked_text(checked);
            room = end - text.width() - 2;
            c.right(at, y, end, text, ink);
        }
        c.put(
            at,
            y,
            room,
            change_text(row, room - at),
            bold_if(is_selected),
        );
    }
    if let Some(tests) = tests {
        let text = match tests {
            0 => "No test ran with this change.".to_string(),
            1 => "1 test ran with this change, and it passed.".to_string(),
            _ => format!(
                "{} ran with this change, and all passed.",
                many(tests, "test")
            ),
        };
        for (y, line) in (bottom - 2..bottom).zip(shown(text).wrap(end - x)) {
            c.put(x, y, end, line, QUIET);
        }
    }
}

/// `a > b  ->  a >= b`, with room for both sides.
pub fn change_text(change: &super::super::data::ChangeRow, room: u16) -> Shown {
    const ARROW: &str = "  ->  ";
    let (from, to) = (&change.original, &change.replacement);
    let room = room.saturating_sub(ARROW.len() as u16);
    let from = from.cut(room.saturating_sub(to.width()).max(room / 2));
    let to = to.cut(room.saturating_sub(from.width()));
    shown(format!("{}{ARROW}{}", from.as_str(), to.as_str()))
}
