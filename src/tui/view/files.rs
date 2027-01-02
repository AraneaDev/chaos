//! The files of the folder, the weakest first.

use super::super::canvas::{BOLD, Canvas, GOOD, Ink, KEY, LOOK, QUIET, TEXT, TITLE, WRONG, quiet};
use super::super::data::Row;
use super::super::look::Role;
use super::super::state::{Only, State};
use super::super::text::{Shown, ago, grouped, many, shown};
use super::next::{self, Next};
use super::score::{self, sign};
use super::{Hints, file::preview, is_big, top};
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
    let filter = is_big(c.area()).then_some(("f", "filter"));
    let mut hints: Hints = std::iter::once(first).chain(others).collect();
    hints.splice(hints.len() - 1..hints.len() - 1, filter);
    hints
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
    let below = below(state, is_big(area), sum.bare > 0);
    // A note right below a file looks like one.
    let gap = u16::from(is_big(area) && below.rows(false) > 0);
    // When not all files fit, the rows are for them and not for air. That does not go by what is
    // searched, or the list would jump with each letter.
    let high = 3 + score::HIGH + 2 + next::HIGH + 2;
    let room = c.bottom().saturating_sub(below.rows(true) + gap + high + 2);
    let has_air = is_big(area) && sum.listed <= usize::from(room);
    let y = 2 + u16::from(has_air);
    summary(state, c, y, has_air, &sum);
    let y = y + if has_air {
        score::HIGH + 2
    } else {
        score::LOW + 1
    };
    let next = next::of(state, &sum);
    let y = next::draw(c, y, has_air, &next) + if has_air { 2 } else { 1 };
    let last = c.bottom() - below.rows(has_air);
    let bottom = last - gap;
    let fits_twice = has_air && sum.listed * 2 <= usize::from(room) + 1;
    let mut form = Form {
        longest: sum.longest,
        has_air,
        step: if fits_twice { 2 } else { 1 },
    };
    let mut at = Rect::new(0, y, area.width, bottom.saturating_sub(y));
    // Where a panel below the list starts, with this many rows from one file to the next.
    let rows = |step: usize| 2 + (sum.listed * step).saturating_sub(step - 1) as u16;
    let under = |step: usize| y + rows(step) + 1 + below.rows(false) + gap;
    let has_rows = |step: usize, least: u16| under(step) + least <= c.bottom();
    // As long as there is no audit at all, there is nothing to tell of a file. Where the panel is
    // goes by all files, so that it stays there while searching.
    let mut is_low = false;
    let about = if sum.with == 0 {
        None
    } else if has_air && has_rows(1, LEAST_BELOW) {
        form.step = if has_rows(2, GOOD_BELOW) { 2 } else { 1 };
        let y = under(form.step);
        at.height = rows(form.step);
        is_low = true;
        Some(Rect::new(0, y, area.width, c.bottom() - y))
    } else if area.width >= WIDE && is_big(area) {
        let wide = (area.width * 21 / 50).clamp(78, 104);
        at.width = area.width - wide - 2;
        Some(Rect::new(at.width + 2, y, wide, c.bottom() - y))
    } else {
        None
    };
    let end = table(state, c, at, form);
    // With air above it, when there is room.
    let has_air = has_air && !is_low;
    let y = (end + if has_air { 2 } else { 1 }).min(last);
    below.draw(c, y.max(end), at.width - 3, has_air);
    if let Some(at) = about {
        preview::draw(state, c, at, is_low);
    }
    Some(next)
}

/// From this width of the page on, the selected file has a panel beside the list.
const WIDE: u16 = 174;
/// How many rows a panel below the list needs, and with how many the list gets more air first.
const LEAST_BELOW: u16 = 13;
const GOOD_BELOW: u16 = 24;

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
            grouped(sum.with),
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
    /// How many files there are with code to test.
    listed: usize,
    /// How many there are without.
    bare: usize,
    /// How many cells nine of ten names take at most.
    longest: u16,
}

impl Sum {
    pub fn of(state: &State) -> Sum {
        let mut sum = Sum {
            count: Count::default(),
            with: 0,
            without: 0,
            unread: 0,
            edited: 0,
            listed: 0,
            bare: 0,
            longest: 0,
        };
        let mut lengths = Vec::new();
        for row in state.listing.iter().flat_map(|listing| &listing.rows) {
            if row.is_bare {
                sum.bare += 1;
            } else {
                // Close enough, and quicker than counting cells.
                lengths.push(row.name.as_str().len());
            }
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
        sum.listed = lengths.len();
        if !lengths.is_empty() {
            let at = (lengths.len() - 1) * 9 / 10;
            let (_, longest, _) = lengths.select_nth_unstable(at);
            sum.longest = u16::try_from(*longest).unwrap_or(u16::MAX);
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
    /// There are such files, though maybe not among those that are searched for. Their line keeps its
    /// room, or the screen would jump with each letter.
    has_bare: bool,
    /// What there is to know about the list, and how much more there is.
    note: Option<(Shown, Ink)>,
}

fn below(state: &State, is_big: bool, has_bare: bool) -> Below {
    let bare = match state.bare() {
        0 => None,
        1 => Some("1 more file has no code to test".into()),
        count => Some(shown(format!(
            "{} more files have no code to test",
            grouped(count)
        ))),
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
                count if is_big => shown(format!(
                    "{} files are left out, such as tests",
                    grouped(count)
                )),
                count => shown(format!("{} files are left out", grouped(count))),
            };
            Some((text, QUIET))
        }),
    };
    Below {
        bare,
        has_bare,
        note,
    }
}

impl Below {
    fn rows(&self, is_big: bool) -> u16 {
        let lines = u16::from(self.has_bare) + u16::from(self.note.is_some());
        match (lines, is_big) {
            (0, _) => 0,
            (_, true) => 2 * lines - 1,
            (_, false) => 1,
        }
    }

    fn draw(self, c: &mut Canvas, mut y: u16, end: u16, is_big: bool) {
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

/// Where the columns of the table are: the cell after each, or the first one of `sign` and `bar`.
struct Columns {
    name: u16,
    sign: u16,
    score: u16,
    /// Where the bar starts and how wide it is, when there is room for it.
    bar: Option<(u16, u16)>,
    /// These three only show where the names keep enough room.
    mistakes: Option<u16>,
    caught: Option<u16>,
    missed: u16,
    not_run: u16,
    audited: Option<u16>,
}

impl Columns {
    /// `longest` is how many cells most names take.
    fn of(width: u16, longest: u16) -> Columns {
        if width < 94 {
            let not_run = width - 3;
            let missed = not_run - 10;
            let bar = (width >= 70).then(|| {
                let wide = (width / 8).clamp(8, 20);
                (missed - wide - 9, wide)
            });
            let score = bar.map_or(missed - 9, |(x, _)| x - 2);
            return Columns {
                name: score - 7,
                sign: score - 5,
                score,
                bar,
                mistakes: None,
                caught: None,
                missed,
                not_run,
                audited: None,
            };
        }
        const BAR: u16 = 14;
        // Without the fact that can stand behind a name, as few have one.
        let name = 3 + longest.clamp(28, 60) + 2;
        let score = 10;
        let mut left = (width - 3).saturating_sub(name + score + 2 + BAR + 10 + 10);
        let mut room_for = |wide: u16| {
            let fits = left >= wide;
            left -= if fits { wide } else { 0 };
            fits
        };
        let (has_audited, has_mistakes, has_caught) = (room_for(11), room_for(11), room_for(9));
        let extra = [has_audited, has_mistakes, has_caught];
        let columns = 2 + extra.into_iter().filter(|has| *has).count() as u16;
        // What is left goes to the numbers first, then to the bar and the names.
        let air = (left / (2 * columns)).min(5);
        left -= air * columns;
        let bar = BAR + (left / 2).min(46);
        let mut at = width - 3;
        let mut column = |has: bool, wide: u16| {
            let end = at;
            at -= if has { wide + air } else { 0 };
            has.then_some(end)
        };
        let audited = column(has_audited, 11);
        let not_run = column(true, 10).unwrap_or(width);
        let missed = column(true, 10).unwrap_or(width);
        let caught = column(has_caught, 9);
        let mistakes = column(has_mistakes, 11);
        let from = at - bar;
        Columns {
            name: from - 2 - score,
            sign: from - score,
            score: from - 2,
            bar: Some((from, bar)),
            mistakes,
            caught,
            missed,
            not_run,
            audited,
        }
    }
}

/// How the list is drawn.
#[derive(Clone, Copy)]
struct Form {
    /// The cells that most names take.
    longest: u16,
    /// A row between the title and the files.
    has_air: bool,
    /// Rows from one file to the next.
    step: usize,
}

/// Draws as many files as fit and says where the list ends.
fn table(state: &State, c: &mut Canvas, area: Rect, form: Form) -> u16 {
    let at = Columns::of(area.width, form.longest);
    let rows = state.rows();
    let first = area.y + 1 + u16::from(form.has_air);
    let step = form.step;
    let room = usize::from(area.bottom().saturating_sub(first)).div_ceil(step);
    state.files.page.set(room);
    let selected = state.files.row.min(rows.len().saturating_sub(1));
    let from = first_shown(state.files.from.get(), selected, rows.len(), room);
    state.files.from.set(from);
    title(state, c, area.y, &at, (from, room, rows.len()));
    if rows.is_empty() {
        // A panel below the list is not there now, so this can take more rows than the files did.
        let bottom = area.bottom().max(first + 3).min(c.bottom());
        let mut y = first;
        for line in nothing_here(state).wrap((area.width - 6).min(100)) {
            if y < bottom {
                c.put(3, y, area.width - 3, line, QUIET);
                y += 1;
            }
        }
        return y;
    }
    let mut y = first;
    for (index, row) in rows.iter().enumerate().skip(from).take(room) {
        y = first + ((index - from) * step) as u16;
        let is_selected = index == selected;
        if is_selected {
            c.select(Rect::new(0, y, area.width, 1), true);
        }
        file(state, c, row, y, &at, is_selected);
    }
    y + 1
}

/// Why the list is empty, and how to get out of that.
fn nothing_here(state: &State) -> Shown {
    let files = &state.files;
    let (is_search, has_folder) = (!files.search.is_empty(), files.folder.is_some());
    let kind = match files.only {
        Only::All => "",
        Only::Weak => " with weak spots",
        Only::Edited => " changed since its audit",
        Only::NoAudit => " without an audit",
    };
    let here = if has_folder { " in this folder" } else { "" };
    let lacks = match is_search {
        true => " has this in its name",
        false if kind.is_empty() => " has code to test",
        false => " is left",
    };
    // While typing, this key clears only what is typed.
    let way_out = match files.is_searching {
        true => " Press esc to clear the search.",
        false if is_search || has_folder || !kind.is_empty() => " Press esc to see all files.",
        false => "",
    };
    shown(format!("No file{kind}{here}{lacks}.{way_out}"))
}

/// The first file that shows. It stays where it was for as long as the selected one is in view, so
/// the list only moves when it has to.
fn first_shown(before: usize, selected: usize, rows: usize, room: usize) -> usize {
    let least = (selected + 1).saturating_sub(room);
    before
        .clamp(least.min(selected), selected)
        .min(rows.saturating_sub(room))
}

/// What the list has, and which part of it shows.
fn title(
    state: &State,
    c: &mut Canvas,
    y: u16,
    at: &Columns,
    (from, room, count): (usize, usize, usize),
) {
    let files = &state.files;
    let end = at.score - 7;
    let is_search = files.is_searching || !files.search.is_empty();
    let (long, short) = match files.only {
        Only::All => ("WEAKEST FILES FIRST", "WEAKEST"),
        Only::Weak => ("FILES WITH WEAK SPOTS", "WEAK SPOTS"),
        Only::Edited => ("FILES CHANGED SINCE THEIR AUDIT", "CHANGED"),
        Only::NoAudit => ("FILES WITHOUT AN AUDIT", "NO AUDIT"),
    };
    let part = match count > room {
        true => format!(
            "{} to {} of {}",
            grouped(from + 1),
            grouped(from + room),
            grouped(count)
        ),
        false if is_search || files.only != Only::All => many(count, "file"),
        false => String::new(),
    };
    let wide = part.len() as u16;
    let x = if is_search {
        // What is searched in, when that is not all of it.
        let x = match files.only {
            Only::All => 3,
            _ => c.put(3, y, end, short, TITLE) + 1,
        };
        let x = c.put(x, y, end, "/ ", KEY);
        c.parts(x, y, end, &files.search.parts(files.is_searching)) + 3
    } else if part.is_empty() || 3 + long.len() as u16 + 3 + wide <= end {
        c.put(3, y, end, long, TITLE) + 3
    } else if 3 + short.len() as u16 + 1 + wide <= end {
        c.put(3, y, end, short, TITLE) + 1
    } else {
        // Where you are is worth more than what you look at.
        3
    };
    if x + wide <= end || x == 3 {
        c.put(x, y, end, shown(part), QUIET);
    }
    c.right(end, y, at.score, "SCORE", QUIET);
    let mut column = |end: Option<u16>, name: &'static str| {
        if let Some(end) = end {
            c.right(end.saturating_sub(9), y, end, name, QUIET);
        }
    };
    column(at.mistakes, "MISTAKES");
    column(at.caught, "CAUGHT");
    column(Some(at.missed), "MISSED");
    column(Some(at.not_run), "NOT RUN");
    column(at.audited, "AUDITED");
}

fn file(state: &State, c: &mut Canvas, row: &Row, y: u16, at: &Columns, is_selected: bool) {
    let fact = match &row.known {
        Some(known) if known.is_part => "only a part",
        Some(known) if known.is_edited => "edited",
        _ => "",
    };
    let possible = row.known.as_ref().map_or(0, |known| known.count.possible);
    let fact: Shown = match (possible, fact) {
        (0, fact) => fact.into(),
        (_, "") => shown(format!("{possible} possible")),
        (_, fact) => shown(format!("{possible} possible, {fact}")),
    };
    let room = match fact.width() {
        0 => at.name,
        wide => at.name.saturating_sub(wide + 2),
    };
    let x = c.path_with(3, y, room, &row.name, (quiet(is_selected), BOLD));
    c.put(x + 2, y, at.name, fact, LOOK);
    if let (Some(end), Some(known)) = (at.audited, &row.known) {
        let ago = shown(ago(state.now.saturating_sub(known.saved_at)));
        c.right(at.not_run, y, end, ago, quiet(is_selected));
    }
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
        let ink = quiet(is_selected);
        return match (at.bar, at.audited) {
            (Some((x, _)), Some(_)) => _ = c.put(x, y, at.missed, what, ink),
            _ => c.right(at.sign, y, at.missed, what, ink),
        };
    };
    let number = |c: &mut Canvas, end: u16, number: usize, role: Role| match number {
        0 => c.right(0, y, end, "-", quiet(is_selected)),
        _ => c.right(0, y, end, shown(grouped(number)), Ink(role, true)),
    };
    match known.count.score() {
        Some(score) => {
            let (sign, ink) = sign(score, possible);
            c.put(at.sign, y, at.score, sign, ink);
            c.number(y, at.score, score.into(), BOLD);
            if let Some((x, width)) = at.bar {
                c.bar(x, y, width, score.into(), 100, ink);
            }
        }
        None => match at.bar {
            Some((x, _)) => _ = c.put(x, y, at.missed - 8, "no result", quiet(is_selected)),
            None => c.right(at.sign, y, at.missed - 8, "no result", quiet(is_selected)),
        },
    }
    if let Some(end) = at.mistakes {
        number(c, end, known.count.scored(), Role::Text);
    }
    if let Some(end) = at.caught {
        number(c, end, known.count.caught + known.count.timed_out, GOOD.0);
    }
    number(c, at.missed, known.count.survived, WRONG.0);
    number(c, at.not_run, known.count.not_reached, LOOK.0);
}
