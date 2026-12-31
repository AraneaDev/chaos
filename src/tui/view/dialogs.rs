//! Questions on top of the screen.

use super::super::canvas::{BOLD, Canvas, Ink, KEY, LOOK, QUIET, TEXT, WRONG, quiet};
use super::super::data::ChangeRow;
use super::super::input::Field;
use super::super::look::{Ground, Role};
use super::super::options::{Options, ROWS};
use super::super::settings::is_guarded;
use super::super::state::{Asking, Dialog};
use super::super::text::{Shown, many, shown};
use super::file::change_text;
use super::{Hints, dialog};
use crate::config::edit::Draft;
use ratatui::layout::Rect;

/// Draws it and says which keys answer it.
pub fn draw(asked: &Dialog, c: &mut Canvas) -> Hints {
    match asked {
        Dialog::StopAndQuit => question(
            c,
            "STOP THE AUDIT AND QUIT?".into(),
            &[
                shown("An audit is running. Nothing of it is saved when it stops now."),
                shown("Files that were done before keep their result."),
            ],
            "yes, stop and quit",
        ),
        Dialog::AuditAll(files, left_out) => {
            let mut lines = vec![shown(
                "They run one after another, those with the most code to test first. This can take a while, and an hour at most.",
            )];
            if *left_out > 0 {
                lines.push(shown(format!(
                    "{} more in the list. Search, or choose a folder with tab, to audit those.",
                    many(*left_out, "file")
                )));
            }
            let title = format!("AUDIT {}?", many(files.len(), "file").to_uppercase());
            question(c, shown(title), &lines, "yes, audit them")
        }
        Dialog::Unwritten { .. } => question(
            c,
            "LEAVE WITHOUT WRITING?".into(),
            &["The changes you made to the settings are lost then. Press n, and then w to write them.".into()],
            "yes, lose them",
        ),
        Dialog::Write(draft) => write_box(c, draft),
        Dialog::Options(name, options) => options_box(c, name, options),
        Dialog::Notes(title, lines, scrolled) => {
            let width = 76.min(c.area().width);
            let lines = lines.iter().flat_map(|line| line.wrap(width - 6));
            let lines: Vec<Shown> = lines.collect();
            let room = usize::from(c.area().height.saturating_sub(8)).max(1);
            let listed = lines.len().min(room);
            let at = dialog(c, width, listed as u16 + 4, (*title).into(), "");
            let from = (*scrolled).min(lines.len() - listed);
            for (y, line) in (at.y..).zip(lines.into_iter().skip(from).take(listed)) {
                c.put(at.x, y, at.right(), line, TEXT);
            }
            vec![("esc", "close"), ("↑↓", "move")]
        }
        Dialog::Ignore(asking) => {
            let at = changes(c, asking, "IGNORE", 3 + ANSWER);
            c.put(
                at.x,
                at.y,
                at.right(),
                "Why does no test need to notice this?",
                TEXT,
            );
            let line = Rect::new(at.x, at.y + 1, at.width, 1);
            c.fill(line, Ground::Sunken);
            c.parts(
                at.x,
                line.y,
                line.right(),
                &asking.reason.parts_in(at.width),
            );
            let below: Shown = "This goes into .chaos/ignored.json of the project.".into();
            answer(c, asking, below, at.x, at.y + 3, at.right());
            match asking.is_sent {
                true => Vec::new(),
                false => vec![("enter", "ignore for this reason"), ("esc", "cancel")],
            }
        }
        Dialog::BringBack(asking) => {
            let at = changes(c, asking, "BRING BACK", 1 + ANSWER);
            let below: Shown =
                "Bring it back? It counts again. Without a result in this run it waits for the next audit.   y  yes     n  no".into();
            answer(c, asking, below, at.x, at.y + 1, at.right());
            match asking.is_sent {
                true => Vec::new(),
                false => vec![("y", "yes, bring it back"), ("n", "no")],
            }
        }
    }
}

/// How many of the chosen changes are written out.
const MOST: usize = 10;
/// The rows for what waits for an answer, or why it did not work.
const ANSWER: u16 = 3;

/// A box with every change that this is about, and `rows` below them. They move when there are more
/// than fit.
fn changes(c: &mut Canvas, asking: &Asking, what: &str, rows: u16) -> Rect {
    let width = 76.min(c.area().width) - 6;
    // The change, and below it the reason it has, or the one that something else has written.
    let mut lines: Vec<(Option<&ChangeRow>, Shown, Ink)> = Vec::new();
    for (at, change) in asking.changes.iter().enumerate() {
        lines.push((Some(change), Shown::default(), BOLD));
        let reason = |change: &ChangeRow| {
            let other = asking.others.get(&change.number).map(|text| (text, LOOK));
            other.or_else(|| Some((asking.reasons.get(&change.number)?, TEXT)))
        };
        let next = asking.changes.get(at + 1).and_then(reason);
        let next = next.map(|(text, _)| text);
        // Changes with the same reason have it once, below the last of them.
        if let Some((text, ink)) = reason(change).filter(|(text, _)| Some(*text) != next) {
            lines.extend(text.wrap(width).into_iter().map(|line| (None, line, ink)));
        }
    }
    let count = lines.len();
    let title = match asking.changes.first() {
        Some(change) if asking.changes.len() == 1 => format!("{what} MISTAKE #{}", change.number),
        _ => format!("{what} {} MISTAKES", asking.changes.len()),
    };
    let room = usize::from(c.area().height.saturating_sub(rows + 8)).clamp(1, MOST);
    let is_long = count > room;
    let listed = count.min(room);
    let height = listed as u16 + u16::from(is_long) + rows + 4;
    let at = dialog(c, 76, height, shown(title), "");
    let from = asking.scrolled.min(count - listed);
    let shows = lines.into_iter().skip(from).take(listed);
    for (y, (change, reason, ink)) in (at.y..).zip(shows) {
        let Some(change) = change else {
            c.put(at.x, y, at.right(), reason, ink);
            continue;
        };
        let number = shown(format!("#{}", change.number));
        let x = c.put(at.x, y, at.right(), number, QUIET) + 2;
        c.put(x, y, at.right(), change_text(change, at.right() - x), BOLD);
    }
    if is_long {
        let more = format!(
            "{} to {} of {count}   ↑↓ shows the rest",
            from + 1,
            from + listed
        );
        c.put(at.x, at.y + listed as u16, at.right(), shown(more), LOOK);
    }
    Rect::new(at.x, at.bottom() - rows, at.width, rows)
}

/// What went wrong, or else what will happen.
fn answer(c: &mut Canvas, asking: &Asking, below: Shown, x: u16, y: u16, end: u16) {
    let (text, ink) = match &asking.error {
        _ if asking.is_sent => ("Writing it.".into(), QUIET),
        Some(error) => (error.clone(), WRONG),
        None => (below, QUIET),
    };
    for (y, line) in (y..y + ANSWER).zip(text.wrap(end - x)) {
        c.put(x, y, end, line, ink);
    }
}

/// The parts of a value, and whether it is typed.
type Value = (Vec<(Shown, Ink)>, bool);

fn options_box(c: &mut Canvas, name: &Shown, options: &Options) -> Hints {
    let at = dialog(c, 76, ROWS as u16 + 10, "AUDIT WITH OPTIONS".into(), "");
    c.put(at.x, at.y, at.right(), name.cut_path(at.width), BOLD);
    let what = "Choose what this audit does otherwise than the settings say.";
    c.put(at.x, at.y + 1, at.right(), what, QUIET);
    let choice = |text: &'static str| (vec![(Shown::from(text), TEXT)], false);
    let field = |field: &Field, at: usize, none: &'static str| {
        let is_here = options.row == at;
        match field.is_empty() && !is_here {
            true => (vec![(Shown::from(none), QUIET)], true),
            false if is_here => (field.parts_in(30), true),
            false => (field.parts(false), true),
        }
    };
    let rows: [(&'static str, Value); ROWS] = [
        (
            "only changed since commit",
            field(&options.since, 0, "audit every line"),
        ),
        (
            "text in quotes",
            choice(["as the settings say", "change it too", "leave it out"][options.strings]),
        ),
        (
            "time limit in seconds",
            field(&options.time_limit, 2, "as the settings say"),
        ),
        (
            "earlier results",
            choice(if options.fresh {
                "test everything again"
            } else {
                "use what is still true"
            }),
        ),
    ];
    for (index, (what, (parts, is_field))) in rows.into_iter().enumerate() {
        let y = at.y + 3 + index as u16;
        let is_here = index == options.row;
        if is_here {
            c.select(Rect::new(at.x - 1, y, at.width + 2, 1), true);
        }
        c.put(at.x + 1, y, at.x + 29, what, quiet(is_here));
        let x = c.parts(at.x + 30, y, at.right() - 8, &parts);
        if is_here && !is_field {
            c.put(x + 2, y, at.right(), "space", KEY);
        }
    }
    let below: Shown = match options.row {
        0 => "A commit, branch or tag. The rest of the file is left out.".into(),
        _ => Shown::default(),
    };
    let (text, ink) = match &options.error {
        Some(error) => (error.clone(), WRONG),
        None => (below, QUIET),
    };
    for (y, line) in (at.y + 4 + ROWS as u16..at.bottom()).zip(text.wrap(at.width)) {
        c.put(at.x, y, at.right(), line, ink);
    }
    vec![
        ("enter", "start this audit"),
        ("↑↓", "move"),
        ("esc", "cancel"),
    ]
}

/// The file and the lines that will change in it.
fn write_box(c: &mut Canvas, draft: &Draft) -> Hints {
    const MOST: usize = 6;
    let lines = draft.lines();
    let changed: Vec<_> = lines.iter().filter(|(sign, _)| *sign != ' ').collect();
    let listed = changed.len().min(MOST) as u16 + u16::from(changed.len() > MOST);
    let warning: &[&str] = match is_guarded(draft) {
        true => &["This changes what Chaos may copy and run here, for every project."],
        false => &[],
    };
    let rows = listed + warning.len() as u16;
    let at = dialog(c, 76, rows + 9, "WRITE THIS FILE?".into(), "");
    let file = shown(draft.file.to_string_lossy());
    c.put(at.x, at.y, at.right(), file.cut_path(at.width), BOLD);
    let mut y = at.y + 2;
    for (sign, line) in changed.iter().take(MOST) {
        let (ground, ink) = changed_line(*sign);
        c.fill(Rect::new(at.x, y, at.width, 1), ground);
        let line = shown(format!("{sign} {line}"));
        c.put(at.x, y, at.right(), line, ink);
        y += 1;
    }
    if changed.len() > MOST {
        let more = shown(format!("and {} more", many(changed.len() - MOST, "line")));
        c.put(at.x, y, at.right(), more, QUIET);
        y += 1;
    }
    for line in warning {
        c.put(at.x, y, at.right(), *line, LOOK);
        y += 1;
    }
    c.put(
        at.x,
        y + 1,
        at.right(),
        "The rest of the file stays as it is.",
        QUIET,
    );
    c.put(at.x, y + 2, at.right(), "y  yes     n  no", QUIET);
    vec![("y", "yes, write it"), ("n", "no")]
}

fn changed_line(sign: char) -> (Ground, Ink) {
    match sign {
        '-' => (Ground::Removed, Ink(Role::RemovedText, false)),
        _ => (Ground::Added, Ink(Role::AddedText, false)),
    }
}

fn question(c: &mut Canvas, title: Shown, lines: &[Shown], yes: &'static str) -> Hints {
    let width = 64;
    let lines: Vec<Shown> = lines.iter().flat_map(|line| line.wrap(width - 6)).collect();
    let at = dialog(c, width, lines.len() as u16 + 6, title, "");
    for (y, line) in (at.y..).zip(&lines) {
        c.put(at.x, y, at.right(), line.clone(), TEXT);
    }
    c.put(
        at.x,
        at.y + lines.len() as u16 + 1,
        at.right(),
        "y  yes     n  no",
        QUIET,
    );
    vec![("y", yes), ("n", "no")]
}
