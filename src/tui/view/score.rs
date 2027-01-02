//! What an audit has counted: a score, a sentence, a bar and the numbers.

use super::super::canvas::{BOLD, Canvas, GOOD, Ink, LOOK, QUIET, TEXT, WRONG};
use super::super::kit::colours::signs;
use super::super::look::Role;
use super::super::text::{Shown, grouped, shown};
use crate::reopen::Count;

/// Under this a file needs a test badly, and from `FINE` on it is fine.
const WEAK: u8 = 60;
const FINE: u8 = 80;

/// The marks of a missed mistake and of one in code that no test runs.
pub const MISSED: &str = "×";
pub const NOT_RUN: &str = "○";
/// Of one that only a test that was left out could notice.
pub const POSSIBLE: &str = "?";

/// The digits, three rows high.
const DIGITS: [[&str; 3]; 10] = [
    ["█▀█", "█ █", "▀▀▀"],
    ["▀█ ", " █ ", "▀▀▀"],
    ["▀▀█", "█▀▀", "▀▀▀"],
    ["▀▀█", " ▀█", "▀▀▀"],
    ["█ █", "▀▀█", "  ▀"],
    ["█▀▀", "▀▀█", "▀▀▀"],
    ["█▀▀", "█▀█", "▀▀▀"],
    ["▀▀█", "  █", "  ▀"],
    ["█▀█", "█▀█", "▀▀▀"],
    ["█▀█", "▀▀█", "▀▀▀"],
];
/// How many rows a summary has with large digits, and without them.
pub const HIGH: u16 = 3;
pub const LOW: u16 = 2;

/// Nothing is fine as long as there are possible weak spots.
pub fn sign(score: u8, possible: usize) -> (&'static str, Ink) {
    match score {
        0..WEAK => (MISSED, WRONG),
        WEAK..FINE => (signs::LOOK, LOOK),
        _ if possible > 0 => (POSSIBLE, LOOK),
        _ => (signs::FINE, GOOD),
    }
}

/// The score in large digits. Returns the cell after it.
pub fn large(c: &mut Canvas, mut x: u16, y: u16, score: u8, possible: usize) -> u16 {
    let ink = Ink(sign(score, possible).1.0, true);
    let end = c.area().width;
    if c.look.ascii {
        // Digits of blocks cannot be read when the blocks are other characters.
        return c.put(x, y + 1, end, shown(score.to_string()), ink) + 1;
    }
    for digit in score.to_string().bytes() {
        for (y, row) in (y..).zip(DIGITS[usize::from(digit - b'0')]) {
            c.put(x, y, end, row, ink);
        }
        x += 4;
    }
    x
}

/// One bar of the caught, the missed and the not run ones, with `rest` for what is not known yet.
pub fn bar(c: &mut Canvas, x: u16, y: u16, width: u16, count: &Count, rest: usize) {
    let parts = [
        (count.caught + count.timed_out, "━", GOOD),
        (count.survived, MISSED, WRONG),
        (count.not_reached, NOT_RUN, LOOK),
        (count.possible, POSSIBLE, LOOK),
        (rest, "─", Ink(Role::Line, false)),
    ];
    // Without colours each part has a sign of its own.
    let is_plain = c.look.style(Role::Good, false).fg.is_none() || c.look.ascii;
    let widths = shares(parts.map(|(number, ..)| number), width);
    let mut x = x;
    for ((_, sign, ink), wide) in parts.into_iter().zip(widths) {
        let sign = if is_plain { sign } else { "━" };
        x = c.put(x, y, x + wide, shown(sign.repeat(wide.into())), ink);
    }
}

/// How many of `width` cells each number gets. What is there has at least one.
fn shares<const N: usize>(numbers: [usize; N], width: u16) -> [u16; N] {
    let all: usize = numbers.iter().sum();
    let mut cells = [0; N];
    if all == 0 {
        cells[N - 1] = width;
        return cells;
    }
    let (mut before, mut used) = (0, 0);
    for (at, number) in numbers.into_iter().enumerate() {
        before += number;
        let to = (before * usize::from(width) + all / 2) / all;
        let to = u16::try_from(to).unwrap_or(width);
        cells[at] = to.saturating_sub(used).max(u16::from(number > 0));
        used += cells[at];
    }
    while cells.iter().sum::<u16>() > width {
        // The widest one can miss a cell best.
        if let Some(most) = cells.iter_mut().max() {
            *most -= 1;
        }
    }
    cells
}

/// `39 caught   14 missed by the tests   25 in code that no test runs`, as far as it fits.
pub fn numbers(c: &mut Canvas, x: u16, y: u16, count: &Count, more: &[(usize, &'static str, Ink)]) {
    let end = c.area().width;
    let mut parts = vec![
        (count.caught + count.timed_out, "caught", GOOD),
        (count.survived, "missed by the tests", WRONG),
        (count.not_reached, "in code that no test runs", LOOK),
    ];
    let possible = (count.possible, "possible weak spots", LOOK);
    parts.extend(Some(possible).filter(|(number, ..)| *number > 0));
    parts.extend(more.iter().filter(|(number, ..)| *number > 0));
    let width =
        |(number, what, _): &(usize, &str, Ink)| (grouped(*number).len() + 1 + what.len()) as u16;
    let shorter = [(1, "missed"), (2, "not run"), (3, "possible")];
    for (at, short) in { shorter }
        .into_iter()
        .take(2 + usize::from(count.possible > 0))
    {
        let wide: u16 = parts.iter().map(|part| width(part) + 4).sum();
        if x + wide > end + 4 {
            parts[at].1 = short;
        }
    }
    let mut x = x;
    for part in &parts {
        if x + width(part) > end {
            return;
        }
        let (number, what, ink) = *part;
        let ink = if number == 0 { QUIET } else { Ink(ink.0, true) };
        x = c.put(x, y, end, shown(grouped(number)), ink) + 1;
        x = c.put(x, y, end, what, QUIET) + 4;
    }
}

/// `before 39 of 78 after`, for the row above the bar.
pub fn sentence(before: &'static str, count: &Count, after: &'static str) -> Vec<(Shown, Ink)> {
    let caught = count.caught + count.timed_out;
    // The possible ones are not in the score, which goes up by that when a test breaks.
    let after: Shown = match count.possible {
        0 => after.into(),
        more => shown(format!(
            ", or of {} with the possible ones",
            grouped(count.scored() + more)
        )),
    };
    vec![
        (before.into(), TEXT),
        (
            shown(format!(
                "{} of {}",
                grouped(caught),
                grouped(count.scored())
            )),
            BOLD,
        ),
        (after, TEXT),
    ]
}

/// The score with what it is made of, on `HIGH` or `LOW` rows.
pub fn summary(
    c: &mut Canvas,
    y: u16,
    is_high: bool,
    count: &Count,
    sentence: &[(Shown, Ink)],
    more: &[(usize, &'static str, Ink)],
) {
    let end = c.area().width;
    let Some(score) = count.score() else {
        c.parts(0, y, end, sentence);
        return numbers(c, 0, y + 1, count, more);
    };
    if !is_high {
        let (sign, ink) = sign(score, count.possible);
        let x = c.put(0, y, end, sign, ink) + 1;
        let x = c.put(x, y, end, shown(score.to_string()), Ink(ink.0, true)) + 2;
        c.parts(x, y, end, sentence);
        return numbers(c, x, y + 1, count, more);
    }
    let x = large(c, 0, y, score, count.possible) + 2;
    c.parts(x, y, end, sentence);
    bar(c, x, y + 1, end - x, count, 0);
    numbers(c, x, y + 2, count, more);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_there_has_a_cell_and_together_they_fill_the_bar() {
        assert_eq!(shares([179, 48, 49], 60), [39, 10, 11]);
        assert_eq!(shares([1000, 1, 1, 0], 10), [8, 1, 1, 0]);
        assert_eq!(shares([0, 0, 0, 0], 10), [0, 0, 0, 10]);
        assert_eq!(shares([0, 0, 5, 0], 10), [0, 0, 10, 0]);
        for width in 4..80 {
            for numbers in [
                [1, 1, 1, 1],
                [997, 1, 1, 1],
                [1, 0, 3, 700],
                [24, 9, 13, 32],
            ] {
                let cells = shares(numbers, width);
                assert_eq!(cells.iter().sum::<u16>(), width, "{numbers:?} in {width}");
                let has = |at: usize| (numbers[at] > 0) == (cells[at] > 0);
                assert!((0..4).all(has), "{numbers:?} in {width}: {cells:?}");
            }
        }
    }
}
