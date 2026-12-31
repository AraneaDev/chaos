//! The files of the folder, the weakest first.

use super::super::canvas::{
    BOLD, Canvas, GOOD, Ink, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet,
};
use super::super::data::{Detail, Kind, Row};
use super::super::kit::colours::signs;
use super::super::look::Ground;
use super::super::state::{FilesPanel, State};
use super::super::text::{Shown, age, ago, many, shown};
use super::{code, scroll, top};
use crate::reopen::Count;
use ratatui::layout::Rect;

/// Under this a file needs a test badly, and from `FINE` on it is fine.
const WEAK: u8 = 60;
const FINE: u8 = 80;

pub fn sign(score: u8) -> (&'static str, Ink) {
    match score {
        0..WEAK => (signs::WRONG, WRONG),
        WEAK..FINE => (signs::LOOK, LOOK),
        _ => (signs::FINE, GOOD),
    }
}

pub fn draw(state: &State, c: &mut Canvas) {
    let area = c.area();
    let Some(listing) = &state.listing else {
        search(state, c, &[]);
        c.put(2, 3, area.width, "Looking for source files.", QUIET);
        return;
    };
    let files = shown(many(listing.rows.len(), "file"));
    let last = listing
        .rows
        .iter()
        .filter_map(|row| Some(row.known.as_ref()?.saved_at));
    let last = match last.max() {
        Some(at) => shown(format!(
            " · last audit {}",
            ago(state.now.saturating_sub(at))
        )),
        None if listing.is_early => " · reading the runs".into(),
        None => " · no audit yet".into(),
    };
    search(state, c, &[(files, QUIET), (last, QUIET)]);
    if let Some(error) = &listing.error {
        if listing.is_refused {
            let next = "Nothing is read or tested until they can. Repair the file and press r.";
            let lines = [error.clone(), next.into()];
            return text(c, 3, "Your settings cannot be read", &lines);
        }
        return text(
            c,
            3,
            "This folder cannot be read",
            std::slice::from_ref(error),
        );
    }
    if listing.rows.is_empty() {
        let mut lines = vec![shown(
            "There is no Python, TypeScript, JavaScript, PHP or Rust file here that can be audited.",
        )];
        lines.extend(listing.notes.iter().cloned());
        return text(c, 3, "No files", &lines);
    }
    let has_tiles = area.width >= 100 && area.height >= 32;
    let y = if has_tiles {
        tiles(state, c);
        9
    } else {
        line(state, c);
        3
    };
    // Panels have an empty row above and below their text when there is room.
    let pad = u16::from(has_tiles);
    let has_folders = area.width >= 110;
    let x = if has_folders {
        let width = (area.width / 6).clamp(23, 40);
        let top = y - pad;
        folders(
            state,
            c,
            Rect::new(0, top, width - 1, area.height - 2 - top),
            pad,
        );
        width
    } else {
        0
    };
    let gap = if has_tiles { 2 } else { 1 };
    let rows = state.rows();
    let end = area.height - 2;
    // The panels below get what the table does not need.
    let least = match area.height {
        ..20 => 0,
        20..32 => 8,
        _ => 12,
    };
    let needed = u16::try_from(rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(gap + 1);
    let below = (end - y)
        .saturating_sub(needed)
        .clamp(least, (area.height / 2).max(least));
    let table_end = if below == 0 { end } else { end - below - 1 };
    table(
        state,
        c,
        &rows,
        Rect::new(x, y, area.width - x, table_end - y),
        gap,
    );
    if below > 0 {
        let area = Rect::new(x, end - below, area.width - x, below);
        if let Some(row) = state.row() {
            selected(state, c, row, area, pad);
        }
    }
}

/// A title and lines below it, for a screen that has nothing else.
fn text(c: &mut Canvas, y: u16, title: &'static str, lines: &[Shown]) {
    let end = c.area().width - 2;
    c.put(2, y, end, title, TITLE);
    let lines = lines.iter().flat_map(|line| line.wrap(end - 2));
    for (at, line) in (y + 2..c.area().height - 2).zip(lines) {
        c.put(2, at, end, line, TEXT);
    }
}

fn search(state: &State, c: &mut Canvas, facts: &[(Shown, Ink)]) {
    let files = &state.files;
    let mut left = Vec::new();
    if files.is_searching || !files.search.is_empty() {
        left.push(("/".into(), QUIET));
        left.extend(files.search.parts(files.is_searching));
    } else {
        left.push(("/ to search".into(), QUIET));
    }
    if let Some(folder) = &files.folder
        && c.area().width < 110
    {
        let name = if folder.is_empty() {
            "."
        } else {
            folder.as_str()
        };
        left.push((shown(format!("  in {name}")), BOLD));
    }
    let mut right = vec![(state.place.clone(), BOLD), (" · ".into(), QUIET)];
    if let Some(fact) = super::job_fact(state) {
        right.splice(..0, [fact, (" · ".into(), QUIET)]);
    }
    match facts.is_empty() {
        true => _ = right.pop(),
        false => right.extend(facts.iter().cloned()),
    }
    if c.area().width < 100 {
        right.truncate(if state.is_busy() { 4 } else { 3 });
        if state.is_busy() {
            // What runs, without how old the last audit is.
            right.truncate(3);
        }
    }
    top(c, &left, &right);
}

/// What there is to know about the list, on the row above the keys.
pub fn notes(state: &State, c: &mut Canvas) {
    let Some(listing) = &state.listing else {
        return;
    };
    if listing.rows.is_empty() {
        return;
    }
    let (y, end) = (c.area().height - 2, c.area().width - 2);
    let mut notes = listing.problems.iter().chain(&listing.notes);
    let Some(first) = notes.next() else {
        return;
    };
    let ink = match listing.problems.is_empty() {
        true => QUIET,
        false => LOOK,
    };
    let count = 1 + notes.count();
    let more = shown(format!("n shows {}", many(count, "note")));
    let from = end - more.width();
    c.put(2, y, from - 2, first.cut(from - 4), ink);
    c.put(from, y, end, more, QUIET);
}

/// All files together.
struct Sum {
    count: Count,
    with: usize,
    without: usize,
    /// With an audit that cannot be counted.
    unread: usize,
}

fn sum(state: &State) -> Sum {
    let rows = state.listing.iter().flat_map(|listing| &listing.rows);
    let (mut count, mut with, mut without, mut unread) = (Count::default(), 0, 0, 0);
    for row in rows {
        match row.whole() {
            Some(known) => {
                count.add(&known.count);
                with += 1;
            }
            None if row.is_bare || row.off.is_some() => {}
            None if (row.known.as_ref()).is_some_and(|known| known.problem.is_some()) => {
                unread += 1;
            }
            None => without += 1,
        }
    }
    Sum {
        count,
        with,
        without,
        unread,
    }
}

fn tiles(state: &State, c: &mut Canvas) {
    let Sum {
        count,
        with,
        without,
        unread,
    } = sum(state);
    let width = c.area().width;
    let score = count.score();
    let none = with == 0;
    let is_early = state.listing.as_ref().is_some_and(|l| l.is_early);
    let dash = |number: usize| {
        if none {
            "-".to_string()
        } else {
            number.to_string()
        }
    };
    let ignored = (
        "IGNORED",
        dash(count.ignored),
        "changes, each with a reason".into(),
    );
    let fourth = match state.job.as_ref().filter(|job| job.is_busy()) {
        None => ignored,
        Some(job) if job.total == 0 => ("RUNNING", "starting".into(), job.name.clone()),
        Some(job) => (
            "RUNNING",
            format!("{} of {}", job.done, job.total),
            job.name.clone(),
        ),
    };
    let (title, number, below) = fourth;
    let tiles: [(&str, String, Ink, Shown); 4] = [
        (
            "SCORE OF ALL FILES",
            score.map_or("-".into(), |score| score.to_string()),
            GOOD,
            match none {
                true if is_early => "reading the runs".into(),
                true if unread > 0 => "cannot be read, n says why".into(),
                true => "comes with the first audit".into(),
                false => shown(format!(
                    "{} in {}",
                    many(count.scored(), "change"),
                    many(with, "file")
                )),
            },
        ),
        (
            "SURVIVED",
            dash(count.survived),
            WRONG,
            match none {
                true => "nothing is known yet".into(),
                false => shown(format!("and {} not reached", count.not_reached)),
            },
        ),
        (
            "WITHOUT AN AUDIT",
            match is_early {
                true => "-".into(),
                false => without.to_string(),
            },
            LOOK,
            match without {
                _ if is_early => "reading the runs".into(),
                0 => "none is left to audit".into(),
                _ => "press A for all of them".into(),
            },
        ),
        (title, number, Ink(super::Role::Second, false), below),
    ];
    for (at, (title, number, edge, below)) in tiles.into_iter().enumerate() {
        let left = |at: usize| (usize::from(width + 1) * at / 4) as u16;
        let (x, end) = (left(at), left(at + 1) - 1);
        c.panel(Rect::new(x, 2, end - x, 5), Ground::Panel, Some(edge));
        c.put(x + 2, 3, end - 1, shown(title), QUIET);
        let after = c.put(x + 2, 4, end - 1, shown(number), BOLD) + 2;
        if let (0, Some(score)) = (at, score) {
            c.bar(after, 4, end - 2 - after, score.into(), 100, sign(score).1);
        }
        c.put(x + 2, 5, end - 1, below.cut_path(end - 1 - x - 2), QUIET);
    }
}

/// What the tiles say, on one row.
fn line(state: &State, c: &mut Canvas) {
    let Sum {
        count,
        with,
        without,
        unread: _,
    } = sum(state);
    let mut parts = Vec::new();
    let mut add = |number: String, ink: Ink, what: &'static str| {
        parts.extend([(shown(number), ink), (shown(format!(" {what}   ")), QUIET)]);
    };
    if with > 0 {
        add(
            count.score().map_or("-".into(), |s| s.to_string()),
            count.score().map_or(BOLD, |score| sign(score).1),
            "score of all files",
        );
        add(count.survived.to_string(), WRONG, "survived");
        add(count.not_reached.to_string(), LOOK, "not reached");
    }
    if without > 0 {
        add(without.to_string(), LOOK, "without an audit");
    }
    c.parts(2, 1, c.area().width, &parts);
}

fn folders(state: &State, c: &mut Canvas, area: Rect, pad: u16) {
    let end = area.right() - 2;
    c.panel(area, Ground::Panel, None);
    c.put(area.x + 2, area.y + pad, end, "FOLDERS", TITLE);
    let folders = state.folders();
    let selected = folders
        .iter()
        .position(|(folder, _)| *folder == state.files.folder);
    let selected = selected.unwrap_or(0);
    let first = area.y + pad + 2;
    let room = usize::from((area.bottom() - pad).saturating_sub(first));
    let from = scroll(selected, folders.len(), room);
    for (at, (folder, count)) in folders.iter().enumerate().skip(from).take(room) {
        let y = first + (at - from) as u16;
        let is_selected = at == selected;
        if is_selected {
            let has_focus = state.files.focus == FilesPanel::Folders;
            c.select(Rect::new(area.x, y, area.width, 1), has_focus);
        }
        let name = match folder {
            None => "all".into(),
            Some(folder) if folder.is_empty() => ".".into(),
            Some(folder) => folder.clone(),
        };
        let digits = count.to_string().len() as u16;
        c.put(
            area.x + 2,
            y,
            end - digits - 1,
            name.cut_path(end - digits - 1 - area.x - 2),
            bold_if(is_selected),
        );
        c.number(y, end, *count, quiet(is_selected));
    }
}

/// Where the columns of the table end.
struct Columns {
    name: u16,
    score: u16,
    /// From here to the next, when there is room for it.
    bar: Option<(u16, u16)>,
    survived: u16,
    not_reached: Option<u16>,
    scored: Option<u16>,
    age: u16,
}

impl Columns {
    fn of(area: Rect, screen: u16) -> Columns {
        let age = area.right() - 2;
        let scored = (screen >= 110).then_some(age - 9);
        let not_reached = (screen >= 76).then(|| scored.map_or(age - 9, |x| x - 8));
        let survived = not_reached.map_or(age - 9, |x| x - 13);
        let width = (area.width / 9).clamp(8, 20);
        let bar_end = survived - 10;
        let bar = (screen >= 76).then(|| (bar_end - width, bar_end));
        let score = bar.map_or(survived - 10, |(from, _)| from - 1);
        Columns {
            name: score - 7,
            score,
            bar,
            survived,
            not_reached,
            scored,
            age,
        }
    }
}

fn table(state: &State, c: &mut Canvas, rows: &[&Row], area: Rect, gap: u16) {
    let at = Columns::of(area, c.area().width);
    let (x, y) = (area.x + 2, area.y);
    c.put(x, y, at.name, "FILE", TITLE);
    c.right(
        x,
        y,
        at.bar.map_or(at.score, |(from, _)| from + 4),
        "SCORE",
        TITLE,
    );
    let missed = if at.not_reached.is_some() {
        "SURVIVED"
    } else {
        "MISSED"
    };
    c.right(x, y, at.survived, missed, TITLE);
    if let Some(end) = at.not_reached {
        c.right(x, y, end, "NOT REACHED", TITLE);
    }
    if let Some(end) = at.scored {
        c.right(x, y, end, "SCORED", TITLE);
    }
    c.right(x, y, at.age, "AGE", TITLE);
    let first = y + gap;
    if rows.is_empty() {
        c.put(
            x,
            first,
            area.right(),
            "No file has this in its name. Press esc to see all.",
            QUIET,
        );
        return;
    }
    let selected = state.files.row.min(rows.len() - 1);
    let room = usize::from(area.bottom().saturating_sub(first));
    let from = scroll(selected, rows.len(), room);
    for (index, row) in rows.iter().enumerate().skip(from).take(room) {
        let y = first + (index - from) as u16;
        let is_selected = index == selected;
        if is_selected {
            let has_focus = state.files.focus == FilesPanel::Table;
            c.select(Rect::new(area.x, y, area.width, 1), has_focus);
        } else if (index - from) % 2 == 1 {
            c.fill(Rect::new(area.x, y, area.width, 1), Ground::Stripe);
        }
        c.path(x, y, at.name, &row.name, is_selected);
        c.right(x, y, at.age, age_of(state, row), age_ink(row, is_selected));
        let Some(known) = row.whole() else {
            let what = match row {
                Row { off: Some(_), .. } => "off",
                Row { is_bare: true, .. } => "nothing to test",
                Row {
                    known: Some(known), ..
                } if known.problem.is_some() => "no score",
                Row { known: Some(_), .. } => "only a part",
                Row { is_older: true, .. } => "older run",
                _ if state.listing.as_ref().is_some_and(|l| l.is_early) => "",
                _ => "no audit yet",
            };
            c.right(at.name, y, at.survived, what, quiet(is_selected));
            continue;
        };
        if let Some(score) = known.count.score() {
            let (sign, ink) = sign(score);
            c.put(at.score - 5, y, at.score, sign, ink);
            c.number(y, at.score, score.into(), bold_if(is_selected));
            if let Some((from, to)) = at.bar {
                c.bar(from, y, to - from, score.into(), 100, ink);
            }
        } else {
            c.right(x, y, at.score, "-", quiet(is_selected));
        }
        let count = &known.count;
        let ink = |number| {
            if number == 0 {
                quiet(is_selected)
            } else {
                bold_if(is_selected)
            }
        };
        match at.not_reached {
            Some(end) => {
                c.number(y, at.survived, count.survived, ink(count.survived));
                c.number(y, end, count.not_reached, ink(count.not_reached));
            }
            None => c.number(y, at.survived, count.missed(), ink(count.missed())),
        }
        if let Some(end) = at.scored {
            c.number(y, end, count.scored(), quiet(is_selected));
        }
    }
}

fn age_of(state: &State, row: &Row) -> Shown {
    match &row.known {
        Some(known) if known.is_part => "part".into(),
        Some(known) if known.is_edited => "edited".into(),
        Some(known) => shown(age(state.now.saturating_sub(known.saved_at))),
        None => "-".into(),
    }
}

fn age_ink(row: &Row, is_selected: bool) -> Ink {
    match &row.known {
        Some(known) if known.is_edited && !known.is_part => LOOK,
        _ => quiet(is_selected),
    }
}

/// The worst place of the selected file, and what its run counted.
fn selected(state: &State, c: &mut Canvas, row: &Row, all: Rect, pad: u16) {
    let has_numbers = (row.known.as_ref()).is_some_and(|known| known.problem.is_none());
    let is_wide = all.width >= 90 && has_numbers;
    let facts = Rect::new(all.right() - 34, all.y, 34, all.height);
    let first = Rect::new(
        all.x,
        all.y,
        all.width - if is_wide { 35 } else { 0 },
        all.height,
    );
    c.panel(first, Ground::Panel, None);
    if is_wide {
        c.panel(facts, Ground::Panel, None);
    }
    // Without the empty rows.
    let area = Rect::new(first.x, first.y + pad, first.width, first.height - 2 * pad);
    let (x, end) = (area.x + 2, area.right() - 2);
    let gap = pad + 1;
    let Some(known) = &row.known else {
        let (title, lines): (&'static str, Vec<Shown>) = match &row.off {
            Some(reason) => ("CANNOT BE AUDITED", vec![reason.clone()]),
            None if row.is_bare => (
                "NOTHING TO TEST",
                vec!["There is nothing in this file to change, so it needs no audit.".into()],
            ),
            None if row.is_older => (
                "NO AUDIT YET",
                vec![
                    "Another version of Chaos has audited this file. Press a to audit it again."
                        .into(),
                ],
            ),
            None if state.listing.as_ref().is_some_and(|l| l.is_early) => {
                ("THIS FILE", vec!["Reading its runs.".into()])
            }
            None => (
                "NO AUDIT YET",
                vec![
                    "Press a to change this file in small ways and see whether the tests notice."
                        .into(),
                ],
            ),
        };
        c.put(x, area.y, end, title, TITLE);
        let lines = lines.iter().flat_map(|line| line.wrap(end - x));
        for (y, line) in (area.y + gap..area.bottom()).zip(lines) {
            c.put(x, y, end, line, TEXT);
        }
        return;
    };
    if let Some(problem) = &known.problem {
        c.put(x, area.y, end, "NO SCORE", TITLE);
        for (y, line) in (area.y + gap..area.bottom()).zip(problem.wrap(end - x)) {
            c.put(x, y, end, line, TEXT);
        }
        return;
    }
    match state.detail(&known.run) {
        None => _ = c.put(x, area.y, end, "Reading the run.", QUIET),
        Some(Err(error)) => {
            c.put(x, area.y, end, "THIS RUN CANNOT BE SHOWN", TITLE);
            let lines = error.wrap(end - x);
            for (y, line) in (area.y + gap..area.bottom()).zip(lines) {
                c.put(x, y, end, line, TEXT);
            }
        }
        Some(Ok(detail)) => worst(c, detail, Rect::new(x, area.y, end - x, area.height), gap),
    }
    if is_wide {
        let (x, end) = (facts.x + 2, facts.right() - 2);
        c.put(x, area.y, end, "THIS FILE", TITLE);
        c.right(
            x + 10,
            area.y,
            end,
            shown(format!("run {}", known.run)),
            QUIET,
        );
        let count = &known.count;
        let lines = [
            ("caught", count.caught, GOOD),
            ("timed out", count.timed_out, GOOD),
            ("survived", count.survived, WRONG),
            ("not reached by any test", count.not_reached, LOOK),
            ("ignored", count.ignored, QUIET),
            ("without a result", count.no_result, QUIET),
        ];
        // The first four are what the score is made of.
        let lines = lines.into_iter().enumerate();
        let lines = lines.filter(|(at, (_, count, _))| *at < 4 && *at != 1 || *count > 0);
        let mut y = area.y + gap;
        for (_, (what, count, ink)) in lines {
            c.put(x, y, end, what, QUIET);
            c.number(y, end, count, if count == 0 { QUIET } else { ink });
            y += 1;
        }
        let next: Shown = match count.missed() {
            0 => "Every change that ran to its end was caught.".into(),
            _ => "Add a test, then press v to verify only what was missed.".into(),
        };
        for (y, line) in (y + 1..area.bottom()).zip(next.wrap(end - x)) {
            c.put(x, y, end, line, QUIET);
        }
    }
}

fn worst(c: &mut Canvas, detail: &Detail, area: Rect, gap: u16) {
    let end = area.right();
    let place = detail.places.first().filter(|p| p.kind <= Kind::NotReached);
    let Some(place) = place else {
        c.put(area.x, area.y, end, "NOTHING SURVIVED", TITLE);
        let notes = detail.places.iter().filter(|p| p.kind == Kind::Note);
        let lines = notes
            .flat_map(|p| &p.words)
            .flat_map(|line| line.wrap(area.width));
        for (y, line) in (area.y + gap..area.bottom()).zip(lines) {
            c.put(area.x, y, end, line, TEXT);
        }
        return;
    };
    let x = c.put(area.x, area.y, end, "WORST PLACE", TITLE);
    c.right(x + 2, area.y, end, code::where_is(place), QUIET);
    let words = code::words(place, 0)
        .into_iter()
        .flat_map(|word| word.wrap(area.width));
    let words: Vec<Shown> = words.take(2).collect();
    let words_y = area.bottom() - words.len() as u16;
    let code_area = Rect::new(area.x, area.y + gap, area.width, words_y - 1 - area.y - gap);
    code::draw(c, detail, place, 0, 0, code_area);
    for (y, line) in (words_y..).zip(words) {
        c.put(area.x, y, end, line, LOOK);
    }
}
