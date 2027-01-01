//! All keys, which do the same on every screen, and the words of the app.

use super::super::canvas::{BOLD, Canvas, KEY, QUIET, TEXT};
use super::super::text::shown;
use super::{Hint, dialog, is_big};

const LEFT: &[(&str, &[Hint])] = &[
    (
        "MOVE",
        &[
            ("↑ ↓  j k", "one row"),
            ("pgup pgdn", "one page"),
            ("home end", "first and last"),
            ("← →", "each mistake of a row"),
            ("tab", "next part, or next folder"),
            ("enter", "open, or change"),
            ("esc", "back, or close"),
            ("/", "search by folder or name"),
            ("f", "only weak, or without audit"),
        ],
    ),
    (
        "APP",
        &[
            ("s", "settings"),
            ("m", "connect to Claude and others"),
            ("p", "progress of the audit"),
            ("r", "read the results again"),
            ("n", "which files are left out"),
            ("t", "dark or light"),
            ("?", "this help"),
            ("q", "quit"),
            ("ctrl+c", "quit at once"),
            ("ctrl+z", "back to the shell for now"),
        ],
    ),
];

const RIGHT: &[(&str, &[Hint])] = &[
    (
        "WORDS",
        &[
            ("mistake", "a small change in a copy"),
            ("caught", "a test failed because of it"),
            ("missed", "tests ran it and still passed"),
            ("not run", "no test gets to that code"),
            ("possible", "a broken test may see it"),
        ],
    ),
    (
        "TEST",
        &[
            ("a", "audit this file"),
            ("A", "audit all files in the list"),
            ("o", "audit with options"),
            ("v", "try what was missed again"),
            ("x", "stop what runs"),
        ],
    ),
    (
        "IGNORE",
        &[
            ("i", "ignore, with a reason"),
            ("u", "bring it back"),
            ("space", "choose more than one"),
        ],
    ),
    (
        "SETTINGS",
        &[
            ("d", "back to the default"),
            ("w", "write the file"),
            ("z", "undo what is not written"),
        ],
    ),
];

const LAST: &str = "With an audit running, q asks first. ctrl+c stops it, cleans up and quits.";

pub fn draw(c: &mut Canvas, scrolled: usize) {
    let is_wide = is_big(c.area());
    let columns: Vec<Vec<Line>> = match is_wide {
        true => vec![lines(LEFT), lines(RIGHT)],
        false => vec![[lines(LEFT), vec![Line::Blank], lines(RIGHT)].concat()],
    };
    let rows = columns.iter().map(Vec::len).max().unwrap_or(0);
    let width = if is_wide { 92 } else { 56 };
    let height = u16::try_from(rows + 7).unwrap_or(u16::MAX);
    let at = dialog(c, width, height, "KEYS".into(), "the same on every screen");
    let room = usize::from(at.height).saturating_sub(3);
    let from = scrolled.min(rows.saturating_sub(room));
    let each = at.width / columns.len() as u16;
    for (column, lines) in columns.iter().enumerate() {
        let x = at.x + each * column as u16;
        let end = x + each - 1;
        for (y, line) in lines.iter().skip(from).take(room).enumerate() {
            let y = at.y + y as u16;
            match line {
                Line::Blank => {}
                Line::Head(text) => {
                    c.put(x, y, end, *text, BOLD);
                }
                Line::Key((key, what)) => {
                    c.put(x, y, x + 10, *key, KEY);
                    c.put(x + 11, y, end, *what, TEXT);
                }
            }
        }
    }
    for (y, line) in shown(LAST).wrap(at.width).into_iter().enumerate().take(2) {
        c.put(at.x, at.bottom() - 2 + y as u16, at.right(), line, QUIET);
    }
}

#[derive(Clone)]
enum Line {
    Blank,
    Head(&'static str),
    Key(Hint),
}

fn lines(groups: &[(&'static str, &[Hint])]) -> Vec<Line> {
    let mut lines = Vec::new();
    for (title, hints) in groups {
        if !lines.is_empty() {
            lines.push(Line::Blank);
        }
        lines.push(Line::Head(title));
        lines.extend(hints.iter().copied().map(Line::Key));
    }
    lines
}
