//! Questions on top of the screen.

use super::super::canvas::{Canvas, QUIET, TEXT};
use super::super::state::Dialog;
use super::super::text::{Shown, shown};
use super::{Hint, dialog};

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
