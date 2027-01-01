//! One file with what its tests miss, by function, and the mistake and the test of the chosen row.

use super::super::canvas::{
    ACCENT, BOLD, Canvas, GOOD, Ink, KEY, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet,
};
use super::super::data::{ChangeRow, Detail, Kind, Known, Place};
use super::super::job::Checked;
use super::super::look::Ground;
use super::super::state::{FilePanel, FileView, State};
use super::super::text::{Shown, ago, grouped, many, shown};
use super::score::{self, MISSED, NOT_RUN, POSSIBLE};
use super::{Hints, code, is_big, scroll, short_says, top};
use crate::runs::RunId;
use ratatui::layout::Rect;
use std::collections::BTreeSet;

pub mod preview;

const VERIFY: (&str, &str) = ("v", "verify with a new test");
const AGAIN: (&str, &str) = ("a", "audit again");
const BACK: (&str, &str) = ("esc", "back");

pub fn draw(state: &State, view: &FileView, c: &mut Canvas) -> Hints {
    let area = c.area();
    let known = (state.row_of(&view.file)).and_then(|row| row.known.as_ref());
    header(state, view, c);
    let detail = match known.map(|known| state.detail(&known.run)) {
        None => {
            say(
                c,
                "NO AUDIT YET",
                "Press a to find out what the tests of this file miss.".into(),
            );
            return vec![("a", "audit this file"), BACK];
        }
        Some(None) => {
            say(c, "READING THE AUDIT", Shown::default());
            return vec![BACK];
        }
        Some(Some(Err(error))) => {
            say(c, "THIS AUDIT CANNOT BE SHOWN", error.clone());
            return vec![AGAIN, BACK];
        }
        Some(Some(Ok(detail))) => detail,
    };
    if let Some(problem) = known.and_then(|known| known.problem.as_ref()) {
        say(c, "NO SCORE", problem.clone());
        return vec![("r", "read again"), AGAIN, BACK];
    }
    let is_big = is_big(area);
    summary(c, detail, is_big);
    let y = 2 + if is_big {
        score::HIGH + 2
    } else {
        score::LOW + 1
    };
    let Some(place) = detail
        .places
        .get(view.place.min(detail.places.len().max(1) - 1))
    else {
        let (_, text) = nothing_open(known, detail);
        for (y, line) in (y..c.bottom()).zip(shown(text).wrap(area.width.min(100))) {
            c.put(0, y, area.width, line, TEXT);
        }
        return vec![AGAIN, BACK];
    };
    let chosen = Chosen {
        place,
        change: view.change.unwrap_or(0).min(place.changes.len().max(1) - 1),
        checked: |change| state.checked(&known?.run, change.number),
    };
    let room = Rect::new(0, y, area.width, c.bottom().saturating_sub(y));
    if is_big {
        let wide = (area.width * 47 / 114).clamp(40, 84);
        list(
            state,
            view,
            c,
            detail,
            Rect {
                width: wide,
                ..room
            },
        );
        let right = Rect::new(wide + 2, y, area.width - wide - 2, room.height);
        if place.kind == Kind::Note {
            note(c, place, right);
        } else {
            let low = (room.height * 11 / 26).clamp(9, 13);
            let high = room.height - low - 1;
            the_mistake(
                state,
                view,
                c,
                detail,
                &chosen,
                Rect {
                    height: high,
                    ..right
                },
            );
            let below = Rect::new(right.x, right.y + high + 1, right.width, low);
            the_test(c, detail, &chosen, below);
        }
        return match place.kind {
            Kind::Survived | Kind::NotReached => vec![VERIFY, AGAIN, ("i", "ignore"), BACK],
            Kind::Possible => vec![VERIFY, AGAIN, BACK],
            Kind::Ignored => vec![("u", "bring it back"), AGAIN, BACK],
            _ => vec![AGAIN, ("↑↓", "move"), BACK],
        };
    }
    // One at a time, and `tab` goes to the next.
    match state.panel() {
        FilePanel::Places => {
            list(state, view, c, detail, room);
            vec![("enter", "see the mistake"), VERIFY, BACK]
        }
        _ if place.kind == Kind::Note => {
            note(c, place, room);
            vec![("tab", "to the list"), BACK]
        }
        FilePanel::Code => {
            the_mistake(state, view, c, detail, &chosen, room);
            match place.kind {
                Kind::Possible => vec![("tab", "what to repair"), BACK],
                _ => vec![("tab", "what to test"), ("i", "ignore"), BACK],
            }
        }
        FilePanel::Test => {
            the_test(c, detail, &chosen, room);
            vec![VERIFY, ("tab", "to the list"), BACK]
        }
    }
}

/// A title and a text for an audit in which nothing is open. That does not always mean that the tests
/// catch everything: the code can be another one by now, and only a part can have been audited.
fn nothing_open(known: Option<&Known>, detail: &Detail) -> (&'static str, &'static str) {
    let has = |kind: Kind| detail.places.iter().any(|place| place.kind == kind);
    if known.is_some_and(|known| known.is_edited) {
        return (
            "THIS RESULT IS OLD",
            "The file has changed since its audit. Press a to audit it again.",
        );
    }
    if has(Kind::Gone) {
        return (
            "THIS RESULT IS OLD",
            "Some of it does not fit the code any more. Press a to audit it again.",
        );
    }
    // The code can be the same: these are mistakes that are not made any more.
    if has(Kind::Unknown) {
        return (
            "NOT ALL OF IT IS KNOWN",
            "Some of it cannot be compared any more. Press a to audit it again.",
        );
    }
    let is_part = known.is_some_and(|known| known.is_part);
    match detail.score {
        None if is_part => (
            "NO SCORE",
            "No mistake in the audited part has a result. Press a to audit the whole file.",
        ),
        None if detail.places.is_empty() => ("NO SCORE", "This file has no code to test."),
        None => ("NO SCORE", "No mistake in this file has a result."),
        Some(_) if is_part => (
            "NOTHING IS MISSED IN THIS PART",
            "Only a part of this file was audited. Press a to audit the whole file.",
        ),
        Some(_) if detail.places.is_empty() => (
            "NOTHING IS MISSED",
            "Your tests catch every mistake here. There is nothing to do.",
        ),
        Some(_) => (
            "NOTHING IS MISSED",
            "What is left is ignored, or a note. Press enter to see it.",
        ),
    }
}

/// The row where the reader is, and which of its changes.
struct Chosen<'a, C: Fn(&ChangeRow) -> Option<&'a Checked>> {
    place: &'a Place,
    change: usize,
    /// What a second try said of a change.
    checked: C,
}

fn header(state: &State, view: &FileView, c: &mut Canvas) {
    let row = state.row_of(&view.file);
    let name = row.map_or_else(
        || shown(view.file.to_string_lossy()),
        |row| row.name.clone(),
    );
    let mut facts = Vec::new();
    if let Some(known) = row.and_then(|row| row.known.as_ref()) {
        let detail = state
            .detail(&known.run)
            .and_then(|detail| detail.as_ref().ok());
        if let Some(limit) = detail.and_then(|detail| detail.limit.as_ref()) {
            facts.push((limit.cut(30), LOOK));
            facts.push((" · ".into(), QUIET));
        }
        if known.is_edited {
            facts.push(("edited since".into(), LOOK));
            facts.push((" · ".into(), QUIET));
        }
        let ago = ago(state.now.saturating_sub(known.saved_at));
        facts.push((shown(format!("audited {ago}")), QUIET));
    }
    top(state, c, &[name], &facts);
}

fn say(c: &mut Canvas, title: &'static str, text: Shown) {
    let end = c.area().width - 3;
    c.put(3, 2, end, title, TITLE);
    for (y, line) in (4..c.bottom()).zip(text.wrap((end - 3).min(100))) {
        c.put(3, y, end, line, TEXT);
    }
}

fn summary(c: &mut Canvas, detail: &Detail, is_big: bool) {
    let count = &detail.count;
    let sentence = match count.scored() {
        0 => vec![("No mistake in this file has a result".into(), TEXT)],
        _ => score::sentence("The tests of this file notice ", count, " small mistakes"),
    };
    // They are not in the numbers any more.
    let gone = detail.places.iter().filter(|p| p.kind == Kind::Gone);
    let more = [
        (count.ignored, "ignored", QUIET),
        (count.no_result, "without a result", QUIET),
        (gone.count(), "gone", QUIET),
    ];
    score::summary(c, 2, is_big, count, &sentence, &more);
}

/// What a second try said about the changes of one row, when it has said something of each.
fn together<'a>(changes: impl Iterator<Item = Option<&'a Checked>>) -> Option<(&'static str, Ink)> {
    let changes: Vec<&Checked> = changes.collect::<Option<_>>()?;
    let has = |what: fn(&Checked) -> bool| changes.iter().any(|checked| what(checked));
    Some(if has(|c| *c == Checked::Missed) {
        ("still missed", LOOK)
    } else if has(|c| *c == Checked::Possible) {
        ("still possible", LOOK)
    } else if has(|c| matches!(c, Checked::Unknown(_))) {
        ("unknown", QUIET)
    } else if has(|c| *c == Checked::Caught) {
        ("caught now", GOOD)
    } else {
        ("gone", QUIET)
    })
}

/// The rows of the list.
enum Line {
    Blank,
    /// A function with how much is missed in it, or one of the other lists.
    Title(Shown, usize, Ink),
    Place(usize),
}

fn is_missed(place: &Place) -> bool {
    place.kind <= Kind::NotReached
}

/// There is something to do about it.
fn is_open(place: &Place) -> bool {
    place.kind <= Kind::Possible
}

fn lines(places: &[Place], has_air: bool) -> Vec<Line> {
    let is_same = |a: &Place, b: &Place| match is_missed(a) && is_missed(b) {
        true => a.function == b.function,
        false => a.kind == b.kind,
    };
    let mut lines = Vec::new();
    for (at, place) in places.iter().enumerate() {
        if at == 0 || !is_same(&places[at - 1], place) {
            if at > 0 && has_air {
                lines.push(Line::Blank);
            }
            let here = places.iter().filter(|other| is_same(other, place));
            let count = here.map(|place| place.changes.len().max(1)).sum();
            let title = match place.kind {
                Kind::Survived | Kind::NotReached => code::called(place.function.as_str()),
                Kind::Possible => "POSSIBLE WEAK SPOTS".into(),
                Kind::Ignored => "IGNORED".into(),
                Kind::Unknown => "NOT KNOWN ANY MORE".into(),
                Kind::Gone => "GONE SINCE THE AUDIT".into(),
                Kind::Note => "NOTES".into(),
            };
            let ink = if is_missed(place) { BOLD } else { TITLE };
            lines.push(Line::Title(title, count, ink));
        }
        lines.push(Line::Place(at));
    }
    lines
}

fn list(state: &State, view: &FileView, c: &mut Canvas, detail: &Detail, area: Rect) {
    let is_big = is_big(c.area());
    let inside = panel(c, area, is_big, None);
    let title = match detail.places.first() {
        Some(first) if is_missed(first) => "WHAT THE TESTS MISS",
        Some(first) if is_open(first) => "WHAT THE TESTS MAY MISS",
        _ => {
            let known = state.row_of(&view.file).and_then(|row| row.known.as_ref());
            nothing_open(known, detail).0
        }
    };
    c.put(inside.x, inside.y, inside.right(), title, TITLE);
    let lines = lines(&detail.places, is_big);
    let selected = view.place.min(detail.places.len() - 1);
    let is_selected = |line: &Line| matches!(line, Line::Place(at) if *at == selected);
    let selected_line = lines.iter().position(is_selected).unwrap_or(0);
    let y = inside.y + if is_big { 2 } else { 1 };
    let room = usize::from(inside.bottom().saturating_sub(y));
    let mut from = scroll(selected_line, lines.len(), room);
    // The title of what is in the first row stays with it.
    if from > 0 && from == selected_line {
        from -= 1;
    }
    let title_of = |at: usize| {
        lines[..=at]
            .iter()
            .rposition(|line| matches!(line, Line::Title(..)))
    };
    let first = match lines.get(from) {
        Some(Line::Place(_)) => title_of(from),
        _ => None,
    };
    for (row, y) in (y..inside.bottom()).enumerate() {
        let at = match (row, first) {
            (0, Some(title)) => title,
            _ => from + row,
        };
        match lines.get(at) {
            None => return,
            Some(Line::Blank) => {}
            Some(Line::Title(title, count, ink)) => {
                c.put(inside.x, y, inside.right() - 5, title.clone(), *ink);
                c.number(y, inside.right(), *count, QUIET);
            }
            Some(Line::Place(at)) => {
                if *at == selected {
                    let has_focus = state.panel() == FilePanel::Places;
                    c.select(Rect::new(area.x, y, area.width, 1), has_focus);
                }
                let run = (state.row_of(&view.file)).and_then(|row| Some(&row.known.as_ref()?.run));
                place(
                    state,
                    (run, &view.picked),
                    c,
                    &detail.places[*at],
                    Rect { y, ..inside },
                    *at == selected,
                );
            }
        }
    }
}

/// One row of the list. `picked` are the changes of this run that the reader has chosen.
fn place(
    state: &State,
    (run, picked): (Option<&RunId>, &BTreeSet<u32>),
    c: &mut Canvas,
    place: &Place,
    at: Rect,
    is_selected: bool,
) {
    let (x, y, end) = (at.x, at.y, at.right());
    if place.kind == Kind::Note {
        c.put(x, y, end, place.words[0].clone(), bold_if(is_selected));
        return;
    }
    let is_picked = |change: &ChangeRow| picked.contains(&change.number);
    if place.changes.iter().any(is_picked) {
        c.put(x - 2, y, end, "▸", ACCENT);
    }
    let said = |change: &ChangeRow| state.checked(run?, change.number);
    let said = together(place.changes.iter().map(said));
    let (sign, ink) = match place.kind {
        _ if said.is_some_and(|(_, ink)| ink == GOOD) => ("●", GOOD),
        Kind::Survived => (MISSED, WRONG),
        Kind::NotReached => (NOT_RUN, LOOK),
        Kind::Possible => (POSSIBLE, LOOK),
        _ => ("·", quiet(is_selected)),
    };
    c.put(x, y, end, sign, ink);
    c.number(y, x + 6, place.line as usize, quiet(is_selected));
    let mut end = end;
    if let Some((text, ink)) = said {
        c.right(x, y, end, text, ink);
        end -= text.len() as u16 + 2;
    }
    let ink = if is_open(place) {
        bold_if(is_selected)
    } else {
        quiet(is_selected)
    };
    c.put(x + 8, y, end, short_says(&place.says, end - x - 8), ink);
}

/// Draws the ground of a panel and returns the room for its text.
fn panel(c: &mut Canvas, area: Rect, is_big: bool, edge: Option<Ink>) -> Rect {
    c.panel(area, Ground::Panel, edge);
    let pad = u16::from(is_big);
    let height = area.height.saturating_sub(2 * pad);
    Rect::new(area.x + 3, area.y + pad, area.width - 6, height)
}

fn note(c: &mut Canvas, place: &Place, area: Rect) {
    let is_big = is_big(c.area());
    let inside = panel(c, area, is_big, None);
    c.put(inside.x, inside.y, inside.right(), "NOTE", TITLE);
    let lines = place.words.iter().flat_map(|line| line.wrap(inside.width));
    for (y, line) in (inside.y + 1 + u16::from(is_big)..inside.bottom()).zip(lines) {
        c.put(inside.x, y, inside.right(), line, TEXT);
    }
}

fn the_mistake<'a>(
    state: &State,
    view: &FileView,
    c: &mut Canvas,
    detail: &Detail,
    chosen: &Chosen<'a, impl Fn(&ChangeRow) -> Option<&'a Checked>>,
    area: Rect,
) {
    let is_big = is_big(c.area());
    let place = chosen.place;
    let edge = (is_big && state.panel() == FilePanel::Code).then_some(ACCENT);
    let inside = panel(c, area, is_big, edge);
    let (x, end) = (inside.x, inside.right());
    let after = c.put(x, inside.y, end, "THE MISTAKE", TITLE) + 2;
    let line = place
        .changes
        .get(chosen.change)
        .and_then(|change| change.edit.as_ref());
    let line = line.map_or(place.line as usize, |edit| edit.from);
    c.right(after, inside.y, end, code::where_is(line, place), QUIET);
    let count = place.changes.len();
    let mut below = Vec::new();
    if count > 1 {
        let which = format!("Mistake {} of {count} here. ", chosen.change + 1);
        below.push(vec![
            (shown(which), QUIET),
            ("← →".into(), KEY),
            (" shows the others.".into(), QUIET),
        ]);
    }
    if let Some(text) = ran(place, place.changes.get(chosen.change)) {
        below.extend(
            text.wrap(inside.width)
                .into_iter()
                .map(|line| vec![(line, QUIET)]),
        );
    }
    let gap = u16::from(is_big);
    let below_y = inside.bottom().saturating_sub(below.len() as u16);
    let y = inside.y + 1 + gap;
    let height = below_y.saturating_sub(y + gap);
    let lines = Rect::new(x, y, inside.width, height);
    let used = code::draw(c, detail, place, chosen.change, view.scrolled, lines);
    // Right below the code when that is short.
    for (y, line) in (y + used + gap..inside.bottom()).zip(below) {
        c.parts(x, y, end, &line);
    }
}

/// What the tests did with this mistake.
fn ran(place: &Place, change: Option<&ChangeRow>) -> Option<Shown> {
    let text = match (place.kind, change?.tests_run) {
        (Kind::Possible, _) => return place.words.first().cloned(),
        (Kind::NotReached, _) => {
            "No test runs this code, so none can notice a mistake in it.".to_string()
        }
        (Kind::Survived, Some(0)) => "No test ran with this mistake.".to_string(),
        (Kind::Survived, Some(tests)) => format!(
            "With this mistake, {} ran here and still passed.",
            many(tests, "test")
        ),
        _ => return None,
    };
    Some(shown(text))
}

/// What to do about it.
fn the_test<'a>(
    c: &mut Canvas,
    detail: &Detail,
    chosen: &Chosen<'a, impl Fn(&ChangeRow) -> Option<&'a Checked>>,
    area: Rect,
) {
    let is_big = is_big(c.area());
    let place = chosen.place;
    let change = place.changes.get(chosen.change);
    let checked = change.and_then(&chosen.checked);
    let is_open = is_open(place) && checked != Some(&Checked::Caught);
    let inside = panel(c, area, is_big, Some(if is_open { ACCENT } else { QUIET }));
    let title = match place.kind {
        Kind::Ignored => "WHY IT IS IGNORED",
        Kind::Unknown => "NOT KNOWN ANY MORE",
        Kind::Gone => "GONE",
        _ if !is_open => "CAUGHT NOW",
        Kind::Possible => "REPAIR THE TEST THAT WAS LEFT OUT",
        _ => "WRITE THIS TEST",
    };
    c.put(
        inside.x,
        inside.y,
        inside.right(),
        title,
        if is_open { KEY } else { TITLE },
    );
    let mut y = inside.y + 1 + u16::from(is_big);
    let mut write = |number: &'static str, parts: Vec<(Shown, Ink)>| {
        let x = inside.x + if number.is_empty() { 0 } else { 3 };
        for (at, line) in wrapped(parts, (inside.right() - x).min(90))
            .into_iter()
            .enumerate()
        {
            if y >= inside.bottom() {
                return;
            }
            if at == 0 {
                c.put(inside.x, y, x, number, KEY);
            }
            c.parts(x, y, inside.right(), &line);
            y += 1;
        }
        y += u16::from(is_big);
    };
    let press = |key: &'static str, after: &'static str| {
        vec![
            ("Press ".into(), TEXT),
            (key.into(), KEY),
            (after.into(), TEXT),
        ]
    };
    if !is_open {
        for word in place.words.iter().filter(|_| place.kind != Kind::Possible) {
            write("", vec![(word.clone(), TEXT)]);
        }
        match place.kind {
            Kind::Ignored => write("", press("u", " to bring it back.")),
            Kind::Survived | Kind::NotReached | Kind::Possible => {
                write("", vec![("A test notices this mistake now.".into(), TEXT)]);
                write("", press("a", " to audit again, for the new score."));
            }
            _ => write("", press("a", " to audit again.")),
        }
        return;
    }
    if let Some(change) = change {
        write("1", vec![(change.test.clone(), TEXT)]);
    }
    let missed = detail.count.open();
    let after = match missed {
        1 => " here. Only the mistake that is not caught is tried again.".to_string(),
        _ => format!(" here. Only the {missed} mistakes that are not caught are tried again."),
    };
    let mut second = press("v", "");
    second.push((shown(after), TEXT));
    write("2", second);
    match checked {
        Some(Checked::Missed) => write("", vec![("Tried again: still missed.".into(), LOOK)]),
        Some(Checked::Possible) => {
            let says = "Tried again: still a possible weak spot.";
            write("", vec![(says.into(), LOOK)]);
        }
        Some(Checked::Unknown(reason)) => {
            write(
                "",
                vec![(shown(format!("Tried again: {}", reason.as_str())), LOOK)],
            );
        }
        Some(Checked::Gone) => write("", vec![("This code is gone by now.".into(), QUIET)]),
        _ => {}
    }
}

/// Parts of a sentence in lines, broken between words.
fn wrapped(parts: Vec<(Shown, Ink)>, room: u16) -> Vec<Vec<(Shown, Ink)>> {
    let whole: String = parts.iter().map(|(text, _)| text.as_str()).collect();
    // Where each part ends in all characters but the spaces, which can go at the end of a line.
    let solid = |text: &str| text.chars().filter(|c| *c != ' ').count();
    let mut ends = Vec::new();
    let mut end = 0;
    for (text, ink) in &parts {
        end += solid(text.as_str());
        ends.push((end, *ink));
    }
    let mut at = 0;
    let lines = shown(whole).wrap(room).into_iter().map(|line| {
        let mut pieces: Vec<(String, Ink)> = Vec::new();
        for c in line.as_str().chars() {
            let ink = ends
                .iter()
                .find(|(end, _)| at < *end)
                .map_or(TEXT, |(_, ink)| *ink);
            at += usize::from(c != ' ');
            match pieces
                .last_mut()
                .filter(|(_, last)| *last == ink || c == ' ')
            {
                Some((text, _)) => text.push(c),
                None => pieces.push((c.to_string(), ink)),
            }
        }
        pieces
            .into_iter()
            .map(|(text, ink)| (shown(text), ink))
            .collect()
    });
    lines.collect()
}

/// `a > b  ->  a >= b`, with room for both sides.
pub fn change_text(change: &ChangeRow, room: u16) -> Shown {
    const ARROW: &str = "  ->  ";
    let (from, to) = (&change.original, &change.replacement);
    let room = room.saturating_sub(ARROW.len() as u16);
    let from = from.cut(room.saturating_sub(to.width()).max(room / 2));
    let to = to.cut(room.saturating_sub(from.width()));
    shown(format!("{}{ARROW}{}", from.as_str(), to.as_str()))
}
