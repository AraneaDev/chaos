//! The code of a file with one change in it.

use super::super::canvas::{Canvas, GOOD, Ink, QUIET, WRONG, quiet};
use super::super::data::{Detail, Place};
use super::super::look::{Ground, Role};
use super::super::paint::{Line, Tone};
use super::super::text::{Shown, shown};
use ratatui::layout::Rect;

/// How many cells of a change have to show, or its line starts further on.
const LEAST_OF_CHANGE: u16 = 16;

/// `line 25, in discount()`
pub fn where_is(line: usize, place: &Place) -> Shown {
    match place.function.as_str() {
        TOP => shown(format!("line {line}")),
        _ => shown(format!(
            "line {line}, in {}",
            called(place.function.as_str()).as_str()
        )),
    }
}

/// What stands for a function outside all of them.
const TOP: &str = "<module>";

/// A function as `name()`.
pub fn called(function: &str) -> Shown {
    match function {
        TOP => "top of the file".into(),
        _ if function.starts_with('<') => shown(function),
        _ => shown(format!("{function}()")),
    }
}

/// The lines around the place, with the change in it. The ground of a changed line is three cells
/// wider at both sides, as wide as the panel. `moved` is how far the reader has scrolled. Returns
/// how many rows it took.
pub fn draw(
    c: &mut Canvas,
    detail: &Detail,
    place: &Place,
    change: usize,
    moved: isize,
    area: Rect,
) -> u16 {
    let edit = place
        .changes
        .get(change)
        .and_then(|change| change.edit.as_ref());
    let after = edit.map_or_else(Vec::new, |edit| edit.after(&detail.source, &detail.tones));
    // By how a line is made: the number of the file, a sign, and the text.
    let mut lines: Vec<(usize, char, &Line)> = Vec::new();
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
    let mut from = from.saturating_add_signed(moved).min(last);
    // Empty lines at the end of it say less than what is above.
    let is_empty = |at: usize| lines[at].1 == ' ' && lines[at].2.is_blank();
    while moved == 0 && from > 0 && is_empty((from + room).min(lines.len()) - 1) {
        from -= 1;
    }
    let digits = detail.code.len().max(1).ilog10() as u16 + 1;
    let wide = area.width.saturating_sub(digits + 4);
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
    let (mut used, mut has_yours, mut has_mistake) = (0, false, false);
    for (y, (number, sign, text)) in (area.top()..area.bottom()).zip(lines.into_iter().skip(from)) {
        let (ground, plain, of_sign) = match sign {
            '-' => (Some(Ground::Removed), Role::RemovedText, WRONG),
            '+' => (Some(Ground::Added), Role::AddedText, GOOD),
            _ => (None, Role::Text, QUIET),
        };
        if let Some(ground) = ground {
            c.fill(Rect::new(area.x - 3, y, area.width + 6, 1), ground);
        }
        if number > 0 {
            let ink = quiet(ground.is_some());
            c.number(y, area.x + digits, number, ink);
        }
        if sign != ' ' {
            let sign = shown(sign.to_string());
            c.put(area.x + digits + 2, y, area.right(), sign, of_sign);
        }
        let text = match sign {
            ' ' => text.clone(),
            _ => text.without_start(skipped),
        };
        // Without a ground, only the colour of the text says that a line is changed.
        let has_tones = ground.is_none() || c.look.has_grounds();
        let parts = text.parts().iter().map(|(text, tone)| {
            let role = match tone {
                Tone::Keyword if has_tones => Role::Second,
                Tone::Constant if has_tones => Role::Look,
                Tone::Text if has_tones => Role::Good,
                Tone::Quiet if has_tones => quiet(ground.is_some()).0,
                _ => plain,
            };
            (text.clone(), Ink(role, false))
        });
        let parts: Vec<_> = parts.collect();
        let after = c.parts(area.x + digits + 4, y, area.right(), &parts);
        used += 1;
        // Said once for each side, and only where the code leaves room.
        let (says, is_said) = match sign {
            '-' => ("your code", &mut has_yours),
            '+' => ("the mistake", &mut has_mistake),
            _ => continue,
        };
        if !std::mem::replace(is_said, true) && after + 2 + says.len() as u16 <= area.right() {
            c.right(after, y, area.right(), says, quiet(true));
        }
    }
    used
}
