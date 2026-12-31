//! Questions on top of the screen.

use super::super::canvas::{BOLD, Canvas, QUIET, TEXT, WRONG};
use super::super::look::Ground;
use super::super::state::{Asking, Dialog};
use super::super::text::{Shown, shown};
use super::file::change_text;
use super::{Hint, dialog};
use ratatui::layout::Rect;

/// Draws it and says which keys answer it.
pub fn draw(asked: &Dialog, c: &mut Canvas) -> &'static [Hint] {
    match asked {
        Dialog::StopAndQuit => question(
            c,
            "STOP THE AUDIT AND QUIT?",
            &[
                shown("An audit is running. Nothing of it is saved when it stops now."),
                shown("Files that were done before keep their result."),
            ],
        ),
        Dialog::Ignore(asking) => {
            let at = changes(c, asking, "IGNORE", 5);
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
                true => &[],
                false => &[("enter", "ignore"), ("esc", "cancel")],
            }
        }
        Dialog::BringBack(asking) => {
            let at = changes(c, asking, "BRING BACK", 5);
            let reasons = asking
                .reasons
                .iter()
                .flat_map(|reason| reason.wrap(at.width));
            for (y, line) in (at.y..at.y + 2).zip(reasons) {
                c.put(at.x, y, at.right(), line, TEXT);
            }
            let below: Shown =
                "It counts as missed again. Bring it back?   y  yes     n  no".into();
            answer(c, asking, below, at.x, at.y + 3, at.right());
            match asking.is_sent {
                true => &[],
                false => &[("y", "yes"), ("n", "no")],
            }
        }
    }
}

/// How many of the chosen changes are written out.
const MOST: usize = 5;

/// The box with the changes it is about, and below them `rows` for the rest.
fn changes(c: &mut Canvas, asking: &Asking, what: &str, rows: u16) -> Rect {
    let count = asking.changes.len();
    let title = match asking.changes.first() {
        Some(change) if count == 1 => format!("{what} CHANGE #{}", change.number),
        _ => format!("{what} {count} CHANGES"),
    };
    let listed = count.min(MOST) as u16 + u16::from(count > MOST);
    let at = dialog(c, 76, listed + rows + 4, shown(title), "");
    for (y, change) in (at.y..).zip(asking.changes.iter().take(MOST)) {
        let number = shown(format!("#{}", change.number));
        let x = c.put(at.x, y, at.right(), number, QUIET) + 2;
        c.put(x, y, at.right(), change_text(change, at.right() - x), BOLD);
    }
    if count > MOST {
        let more = shown(format!("and {} more", count - MOST));
        c.put(at.x, at.y + listed - 1, at.right(), more, QUIET);
    }
    Rect::new(at.x, at.y + listed + 1, at.width, rows)
}

/// What went wrong, or else what will happen.
fn answer(c: &mut Canvas, asking: &Asking, below: Shown, x: u16, y: u16, end: u16) {
    let (text, ink) = match &asking.error {
        _ if asking.is_sent => ("Writing it.".into(), QUIET),
        Some(error) => (error.clone(), WRONG),
        None => (below, QUIET),
    };
    for (y, line) in (y..y + 2).zip(text.wrap(end - x)) {
        c.put(x, y, end, line, ink);
    }
}

fn question(c: &mut Canvas, title: &'static str, lines: &[Shown]) -> &'static [Hint] {
    let width = 64;
    let lines: Vec<Shown> = lines.iter().flat_map(|line| line.wrap(width - 6)).collect();
    let at = dialog(c, width, lines.len() as u16 + 6, title.into(), "");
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
    &[("y", "yes"), ("n", "no")]
}
