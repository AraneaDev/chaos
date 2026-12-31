//! The code of a file with one change in it.

use super::super::canvas::{Canvas, GOOD, Ink, QUIET, WRONG};
use super::super::data::{Detail, Kind, Place};
use super::super::look::{Ground, Role};
use super::super::text::{Shown, shown};
use ratatui::layout::Rect;

/// How many cells of a change have to show, or its line starts further on.
const LEAST_OF_CHANGE: u16 = 16;

/// `line 25 · boundary · discount()`
pub fn where_is(place: &Place) -> Shown {
    if place.kind == Kind::Note {
        return Shown::default();
    }
    let (mutator, function) = (place.mutator.as_str(), place.function.as_str());
    shown(format!(
        "line {} · {mutator} · {}",
        place.line,
        called(function)
    ))
}

/// A function as `name()`. The top of a file is `<module>` and stays as it is.
pub fn called(function: &str) -> String {
    match function.starts_with('<') {
        true => function.to_string(),
        false => format!("{function}()"),
    }
}

/// What there is to say about this change.
pub fn words(place: &Place, change: usize) -> Vec<Shown> {
    // One hint for each change, or one for all of them.
    match place.words.len() == place.changes.len() {
        true => place.words.get(change).cloned().into_iter().collect(),
        false => place.words.clone(),
    }
}

/// The lines around the place, with the change in it. The ground of a changed line is two cells
/// wider at both sides, as wide as the panel. `moved` is how far the reader has scrolled.
pub fn draw(
    c: &mut Canvas,
    detail: &Detail,
    place: &Place,
    change: usize,
    moved: isize,
    area: Rect,
) {
    let edit = place
        .changes
        .get(change)
        .and_then(|change| change.edit.as_ref());
    let after = edit.map_or_else(Vec::new, |edit| edit.after(&detail.source));
    // By how a line is made: the number of the file, a sign, and the text.
    let mut lines: Vec<(usize, char, &Shown)> = Vec::new();
    let mut first = usize::try_from(place.line).unwrap_or(1).saturating_sub(1);
    for (at, line) in (1..).zip(&detail.code) {
        match edit {
            Some(edit) if (edit.from..=edit.to).contains(&at) => {
                if at == edit.from {
                    first = lines.len();
                }
                lines.push((at, '-', line));
                if at == edit.to {
                    lines.extend(after.iter().map(|line| (0, '+', line)));
                }
            }
            _ => lines.push((at, ' ', line)),
        }
    }
    let room = usize::from(area.height);
    let last = lines.len().saturating_sub(room);
    // A few lines before it tell what it is in.
    let from = first.saturating_sub((room / 3).min(8)).min(last);
    let from = from.saturating_add_signed(moved).min(last);
    let digits = detail.code.len().max(1).ilog10() as u16 + 1;
    let wide = area.width.saturating_sub(digits + 3);
    // Where a changed line starts, so that a change far on it can be seen.
    let skipped = edit.map_or(0, |edit| {
        let was = detail.code.get(edit.from - 1);
        let same = was.zip(after.first()).map(|(was, is)| was.same_start(is));
        let same = same.unwrap_or(0);
        match same + LEAST_OF_CHANGE > wide {
            true => same.saturating_sub(wide / 3),
            false => 0,
        }
    });
    for (y, (number, sign, text)) in (area.top()..area.bottom()).zip(lines.into_iter().skip(from)) {
        let (ground, ink, of_sign) = match sign {
            '-' => (Some(Ground::Removed), Ink(Role::RemovedText, false), WRONG),
            '+' => (Some(Ground::Added), Ink(Role::AddedText, false), GOOD),
            _ => (None, QUIET, QUIET),
        };
        if let Some(ground) = ground {
            c.fill(Rect::new(area.x - 2, y, area.width + 4, 1), ground);
        }
        if number > 0 {
            c.number(y, area.x + digits, number, QUIET);
        }
        if sign != ' ' {
            c.put(
                area.x + digits + 1,
                y,
                area.right(),
                shown(sign.to_string()),
                of_sign,
            );
        }
        let text = match sign {
            ' ' => text.clone(),
            _ => text.without_start(skipped),
        };
        c.put(area.x + digits + 3, y, area.right(), text, ink);
    }
}
