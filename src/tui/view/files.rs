//! The files of the folder, the weakest first.

use super::super::canvas::{
    BOLD, Canvas, Ink, KEY, LOOK, QUIET, TEXT, TITLE, WRONG, bold_if, quiet,
};
use super::super::data::Row;
use super::super::look::Role;
use super::super::state::State;
use super::super::text::{Shown, ago, many, shown};
use super::next::{self, Next};
use super::score::{self, sign};
use super::{Hints, is_big, scroll, top};
use crate::reopen::Count;
use ratatui::layout::Rect;

pub fn draw(state: &State, c: &mut Canvas) -> Hints {
    let next = show(state, c);
    if state.files.is_searching {
        return vec![("enter", "to the list"), ("esc", "clear")];
    }
    let Some(first) = next.and_then(|next| next.hint) else {
        return vec![("r", "read again"), ("s", "settings"), ("q", "quit")];
    };
    // What the block says already does not need saying again.
    let others = [("a", "audit"), ("/", "search"), ("q", "quit")];
    let others = others.into_iter().filter(|(key, _)| *key != first.0);
    std::iter::once(first).chain(others).collect()
}

/// Draws the screen, and says what there is to do next.
fn show(state: &State, c: &mut Canvas) -> Option<Next> {
    let area = c.area();
    let sum = Sum::of(state);
    let places: Vec<Shown> = match &state.files.folder {
        Some(folder) if folder.is_empty() => vec![".".into()],
        folder => folder.iter().cloned().collect(),
    };
    top(state, c, &places, &[(about(state, &sum), QUIET)]);
    let Some(listing) = &state.listing else {
        c.put(3, 2, area.width, "Looking for source files.", QUIET);
        return None;
    };
    if let Some(error) = &listing.error {
        if listing.is_refused {
            let next = "Nothing is read or tested until they can. Repair the file and press r.";
            text(
                c,
                "Your settings cannot be read",
                &[error.clone(), next.into()],
            );
        } else {
            text(c, "This folder cannot be read", std::slice::from_ref(error));
        }
        return None;
    }
    if listing.rows.is_empty() {
        let mut lines = vec![shown(
            "There is no Python, TypeScript, JavaScript, PHP or Rust file here that can be audited.",
        )];
        lines.extend(listing.notes.iter().cloned());
        text(c, "No files", &lines);
        return None;
    }
    let is_big = is_big(area);
    let y = 2 + u16::from(is_big);
    summary(state, c, y, is_big, &sum);
    let y = y + if is_big {
        score::HIGH + 2
    } else {
        score::LOW + 1
    };
    let next = next::of(state, &sum);
    let y = next::draw(c, y, is_big, &next) + if is_big { 2 } else { 1 };
    let below = below(state, is_big);
    let bottom = c.bottom() - below.rows(is_big);
    let end = table(
        state,
        c,
        Rect::new(0, y, area.width, bottom.saturating_sub(y)),
        is_big,
    );
    // With air above it, when there is room.
    let y = (end + if is_big { 2 } else { 1 }).min(c.bottom() - below.rows(is_big));
    below.draw(c, y.max(end), is_big);
    Some(next)
}

/// `5 of 9 files audited · just now`
fn about(state: &State, sum: &Sum) -> Shown {
    let Some(listing) = state.listing.as_ref().filter(|l| !l.rows.is_empty()) else {
        return Shown::default();
    };
    let files = many(listing.rows.len(), "file");
    let saved = listing.rows.iter().filter_map(|row| row.known.as_ref());
    match saved.map(|known| known.saved_at).max() {
        Some(at) => shown(format!(
            "{} of {files} audited · {}",
            sum.with,
            ago(state.now.saturating_sub(at))
        )),
        None if listing.is_early => shown(format!("{files} · reading their results")),
        None => shown(format!("{files} · no audit yet")),
    }
}

/// A title and lines below it, for a screen that has nothing else.
fn text(c: &mut Canvas, title: &'static str, lines: &[Shown]) {
    let end = c.area().width - 3;
    c.put(3, 2, end, title, TITLE);
    let lines = lines.iter().flat_map(|line| line.wrap((end - 3).min(100)));
    for (at, line) in (4..c.bottom()).zip(lines) {
        c.put(3, at, end, line, TEXT);
    }
}

/// All files together.
pub struct Sum {
    pub count: Count,
    pub with: usize,
    pub without: usize,
    /// With an audit that cannot be counted.
    unread: usize,
    /// With code that is not what was audited.
    pub edited: usize,
}

impl Sum {
    pub fn of(state: &State) -> Sum {
        let mut sum = Sum {
            count: Count::default(),
            with: 0,
            without: 0,
            unread: 0,
            edited: 0,
        };
        for row in state.listing.iter().flat_map(|listing| &listing.rows) {
            sum.edited += usize::from(row.known.as_ref().is_some_and(|known| known.is_edited));
            match row.whole() {
                Some(known) => {
                    sum.count.add(&known.count);
                    sum.with += 1;
                }
                None if row.is_bare || row.off.is_some() => {}
                None if (row.known.as_ref()).is_some_and(|known| known.problem.is_some()) => {
                    sum.unread += 1;
                }
                None => sum.without += 1,
            }
        }
        sum
    }
}

fn summary(state: &State, c: &mut Canvas, y: u16, is_big: bool, sum: &Sum) {
    let is_early = state.listing.as_ref().is_some_and(|l| l.is_early);
    if sum.with == 0 {
        let lines: [&'static str; 2] = match sum.unread {
            _ if is_early => ["Reading what earlier audits have found.", ""],
            0 => [
                "How well do your tests notice mistakes?",
                "Chaos makes small ones in a copy of your code, and looks whether a test fails.",
            ],
            _ => [
                "The results of the audits cannot be read.",
                "Press n to see why.",
            ],
        };
        let end = c.area().width;
        c.put(0, y, end, lines[0], BOLD);
        c.put(0, y + 1, end, lines[1], QUIET);
        return;
    }
    let sentence = match sum.count.scored() {
        0 => vec![("No mistake has a result yet".into(), TEXT)],
        _ => score::sentence(
            "Your tests notice ",
            &sum.count,
            " small mistakes in this project",
        ),
    };
    let more = [(sum.count.ignored, "ignored", QUIET)];
    score::summary(c, y, is_big, &sum.count, &sentence, &more);
}

/// The lines below the list.
struct Below {
    /// Files that are not in the list, because there is nothing to audit in them.
    bare: Option<Shown>,
    /// What there is to know about the list, and how much more there is.
    note: Option<(Shown, Ink)>,
}

fn below(state: &State, is_big: bool) -> Below {
    let bare = match state.bare() {
        0 => None,
        1 => Some("1 more file has no code to test".into()),
        count => Some(shown(format!("{count} more files have no code to test"))),
    };
    let listing = state.listing.as_ref();
    let problem = listing.and_then(|l| l.problems.first());
    let note = match problem {
        Some(problem) => Some((problem.clone(), LOOK)),
        None => listing.and_then(|l| {
            let text = match l.left_out {
                _ if l.notes.is_empty() => return None,
                0 => "Some of this folder is left out".into(),
                1 => "1 file is left out".into(),
                count if is_big => shown(format!("{count} files are left out, such as tests")),
                count => shown(format!("{count} files are left out")),
            };
            Some((text, QUIET))
        }),
    };
    Below { bare, note }
}

impl Below {
    fn rows(&self, is_big: bool) -> u16 {
        let lines = u16::from(self.bare.is_some()) + u16::from(self.note.is_some());
        match (lines, is_big) {
            (0, _) => 0,
            (_, true) => 2 * lines,
            (_, false) => 1,
        }
    }

    fn draw(self, c: &mut Canvas, mut y: u16, is_big: bool) {
        let end = c.area().width - 3;
        let mut x = 3;
        if let Some(bare) = self.bare {
            let after = c.put(x, y, end, bare, QUIET);
            match is_big {
                true => y += 2,
                false => x = after + 3,
            }
        }
        if let Some((text, ink)) = self.note {
            let x = c.put(x, y, end - 7, text.cut((end - 7).saturating_sub(x)), ink) + 2;
            let x = c.put(x, y, end, "n", KEY) + 1;
            c.put(x, y, end, "why", QUIET);
        }
    }
}

/// Where the columns of the table are.
struct Columns {
    name: u16,
    sign: u16,
    score: u16,
    /// Where the bar starts and how wide it is, when there is room for it.
    bar: Option<(u16, u16)>,
    missed: u16,
    not_run: u16,
}

impl Columns {
    fn of(width: u16) -> Columns {
        let is_wide = width >= 94;
        let not_run = width - if is_wide { 7 } else { 3 };
        let missed = not_run - if is_wide { 18 } else { 10 };
        let bar = (width >= 70).then(|| {
            let wide = (width / 8).clamp(8, 20);
            (missed - wide - if is_wide { 10 } else { 9 }, wide)
        });
        let score = bar.map_or(missed - 9, |(x, _)| x - 2);
        let sign = score - if is_wide { 8 } else { 5 };
        Columns {
            name: sign - 2,
            sign,
            score,
            bar,
            missed,
            not_run,
        }
    }
}

/// Draws as many files as fit and says where the list ends.
fn table(state: &State, c: &mut Canvas, area: Rect, is_big: bool) -> u16 {
    let at = Columns::of(area.width);
    let rows = state.rows();
    let first = area.y + 1 + u16::from(is_big);
    let room = usize::from(area.bottom().saturating_sub(first));
    // A row of air after each file, when all of them then still show.
    let step = if is_big && rows.len() * 2 <= room + 1 {
        2
    } else {
        1
    };
    let selected = state.files.row.min(rows.len().saturating_sub(1));
    let from = scroll(selected, rows.len(), room / step);
    title(state, c, area.y, &at, (from, room / step, rows.len()));
    if rows.is_empty() {
        let text = match state.files.search.is_empty() {
            true => "No file here has code to test.",
            false => "No file has this in its name. Press esc to see all.",
        };
        c.put(3, first, area.width - 3, text, QUIET);
        return first + 1;
    }
    let mut y = first;
    for (index, row) in rows.iter().enumerate().skip(from).take(room / step) {
        y = first + ((index - from) * step) as u16;
        let is_selected = index == selected;
        if is_selected {
            c.select(Rect::new(0, y, area.width, 1), true);
        }
        file(state, c, row, y, &at, is_selected);
    }
    y + 1
}

fn title(
    state: &State,
    c: &mut Canvas,
    y: u16,
    at: &Columns,
    (from, room, count): (usize, usize, usize),
) {
    let files = &state.files;
    if files.is_searching || !files.search.is_empty() {
        let x = c.put(3, y, at.name, "/ ", KEY);
        c.parts(x, y, at.name, &files.search.parts(files.is_searching));
    } else {
        let x = c.put(3, y, at.name, "WEAKEST FILES FIRST", TITLE) + 3;
        if count > room {
            let part = format!("{} to {} of {count}", from + 1, from + room);
            if x + (part.len() as u16) < at.name {
                c.put(x, y, at.name, shown(part), QUIET);
            }
        }
    }
    c.right(at.name, y, at.score, "SCORE", QUIET);
    c.right(at.score, y, at.missed, "MISSED", QUIET);
    c.right(at.missed, y, at.not_run, "NOT RUN", QUIET);
}

fn file(state: &State, c: &mut Canvas, row: &Row, y: u16, at: &Columns, is_selected: bool) {
    let fact: Shown = match &row.known {
        Some(known) if known.is_part => "only a part".into(),
        Some(known) if known.is_edited => "edited".into(),
        _ => Shown::default(),
    };
    let room = match fact.width() {
        0 => at.name,
        wide => at.name - wide - 2,
    };
    let x = path(c, 3, y, room, &row.name, is_selected);
    c.put(x + 2, y, at.name, fact, LOOK);
    let Some(known) = row.whole() else {
        let what = match row {
            Row { off: Some(_), .. } => "cannot be audited",
            Row {
                known: Some(known), ..
            } if known.problem.is_some() => "no score",
            Row { known: Some(_), .. } => "",
            Row { is_older: true, .. } => "older audit",
            _ if state.listing.as_ref().is_some_and(|l| l.is_early) => "",
            _ => "no audit yet",
        };
        return c.right(at.sign, y, at.missed, what, quiet(is_selected));
    };
    let number = |c: &mut Canvas, end: u16, number: usize, role: Role| match number {
        0 => c.right(0, y, end, "-", quiet(is_selected)),
        _ => c.number(y, end, number, Ink(role, true)),
    };
    match known.count.score() {
        Some(score) => {
            let (sign, ink) = sign(score);
            c.put(at.sign, y, at.score, sign, ink);
            c.number(y, at.score, score.into(), BOLD);
            if let Some((x, width)) = at.bar {
                c.bar(x, y, width, score.into(), 100, ink);
            }
        }
        None => c.right(at.sign, y, at.missed - 8, "no result", quiet(is_selected)),
    }
    number(c, at.missed, known.count.survived, WRONG.0);
    number(c, at.not_run, known.count.not_reached, LOOK.0);
}

/// The name of a file, with its folder less bright. Returns the cell after it.
fn path(c: &mut Canvas, x: u16, y: u16, end: u16, path: &Shown, is_selected: bool) -> u16 {
    let path = path.cut_path(end.saturating_sub(x));
    let (folder, name) = path
        .as_str()
        .split_at(path.as_str().rfind('/').map_or(0, |at| at + 1));
    let parts = [
        (shown(folder), quiet(is_selected)),
        (shown(name), bold_if(true)),
    ];
    c.parts(x, y, end, &parts)
}
