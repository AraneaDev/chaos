//! Draws on exact cells. Nothing else writes to the buffer, and it only takes `Shown`.

use super::look::{Ground, Look, Role};
use super::text::{Shown, cells, shown};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Offset, Positions, Rect};

/// How a text looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ink(pub Role, pub bool);

pub const TEXT: Ink = Ink(Role::Text, false);
pub const BOLD: Ink = Ink(Role::Text, true);
pub const QUIET: Ink = Ink(Role::Quiet, false);
pub const ACCENT: Ink = Ink(Role::Accent, false);
pub const KEY: Ink = Ink(Role::Accent, true);
pub const TITLE: Ink = Ink(Role::Second, true);
pub const GOOD: Ink = Ink(Role::Good, false);
pub const LOOK: Ink = Ink(Role::Look, false);
pub const WRONG: Ink = Ink(Role::Wrong, false);

/// Quiet text on a row that can be the selected one.
pub fn quiet(is_selected: bool) -> Ink {
    match is_selected {
        true => Ink(Role::QuietSelected, false),
        false => QUIET,
    }
}

pub fn bold_if(is_bold: bool) -> Ink {
    Ink(Role::Text, is_bold)
}

pub struct Canvas<'a> {
    buffer: &'a mut Buffer,
    pub look: Look,
    /// The part of the terminal that is drawn on. Everything counts from its first cell.
    page: Rect,
}

/// Wider than this a row of text and its number are too far apart.
const WIDEST: u16 = 160;
/// Empty cells at the left and the right.
const MARGIN: u16 = 3;

/// The page in a terminal of this size: not against its edges when there is room.
pub fn page(all: Rect) -> Rect {
    let width = (all.width.saturating_sub(2 * MARGIN)).clamp(1, WIDEST);
    let above = u16::from(all.height >= 20);
    let below = u16::from(is_high(all.height));
    Rect::new(
        all.width.saturating_sub(width) / 2,
        above,
        width.min(all.width),
        all.height.saturating_sub(above + below),
    )
}

/// Whether a terminal of this height has rows to spare.
fn is_high(height: u16) -> bool {
    height >= 30
}

impl<'a> Canvas<'a> {
    /// On all of it.
    pub fn new(buffer: &'a mut Buffer, look: Look) -> Canvas<'a> {
        let page = buffer.area;
        Canvas { buffer, look, page }
    }

    /// On its page.
    pub fn with_edges(buffer: &'a mut Buffer, look: Look) -> Canvas<'a> {
        let page = page(buffer.area);
        Canvas { buffer, look, page }
    }

    pub fn area(&self) -> Rect {
        Rect::new(0, 0, self.page.width, self.page.height)
    }

    /// The row after the last one for the content of a screen. Below it come the message and the
    /// keys.
    pub fn bottom(&self) -> u16 {
        let is_high = is_high(self.buffer.area.height);
        self.page.height - 2 - u16::from(is_high)
    }

    fn cell(&mut self, x: u16, y: u16) -> &mut Cell {
        &mut self.buffer[(self.page.x + x, self.page.y + y)]
    }

    /// The cells of an area that are on the page, as positions of the terminal.
    fn positions(&self, area: Rect) -> Positions {
        let area = area.intersection(self.area());
        area.offset(Offset::new(self.page.x.into(), self.page.y.into()))
            .positions()
    }

    /// Text from `x`. Cells from `end` on stay as they are: longer text is cut. Returns the cell
    /// after it.
    pub fn put(&mut self, x: u16, y: u16, end: u16, text: impl Into<Shown>, ink: Ink) -> u16 {
        let text: Shown = text.into();
        let end = end.min(self.page.width);
        if x >= end || y >= self.page.height {
            return x;
        }
        let style = self.look.style(ink.0, ink.1);
        let text = text.cut(end - x);
        let mut at = x;
        for c in text.as_str().chars() {
            let c = self.look.character(c);
            let wide = cells(c) as u16;
            if wide == 0 {
                let cell = self.cell(at.saturating_sub(1).max(x), y);
                let symbol = format!("{}{c}", cell.symbol());
                cell.set_symbol(&symbol);
                continue;
            }
            #[cfg(test)]
            assert!(
                c == ' ' || self.cell(at, y).symbol() == " ",
                "{:?} at {x},{y} runs over other text",
                text.as_str()
            );
            self.cell(at, y).set_char(c).set_style(style);
            if wide == 2 {
                self.cell(at + 1, y).set_char(' ').set_style(style);
            }
            at += wide;
        }
        at
    }

    /// Text whose last cell is the one before `end`. It never starts before `x`.
    pub fn right(&mut self, x: u16, y: u16, end: u16, text: impl Into<Shown>, ink: Ink) {
        let text = text.into().cut(end.saturating_sub(x));
        self.put(end.saturating_sub(text.width()), y, end, text, ink);
    }

    /// The name of a file, with its folder less bright.
    pub fn path(&mut self, x: u16, y: u16, end: u16, path: &Shown, is_selected: bool) {
        let inks = (quiet(is_selected), bold_if(is_selected));
        self.path_with(x, y, end, path, inks);
    }

    /// With the inks of the folder and of the name. Returns the cell after it.
    pub fn path_with(
        &mut self,
        x: u16,
        y: u16,
        end: u16,
        path: &Shown,
        (folder_ink, name_ink): (Ink, Ink),
    ) -> u16 {
        let path = path.cut_path(end.saturating_sub(x));
        let (folder, name) = match path.as_str().rfind('/') {
            Some(at) => path.as_str().split_at(at + 1),
            None => ("", path.as_str()),
        };
        let parts = [(shown(folder), folder_ink), (shown(name), name_ink)];
        self.parts(x, y, end, &parts)
    }

    pub fn number(&mut self, y: u16, end: u16, number: usize, ink: Ink) {
        self.right(0, y, end, shown(number.to_string()), ink);
    }

    /// Several texts behind each other.
    pub fn parts(&mut self, mut x: u16, y: u16, end: u16, parts: &[(Shown, Ink)]) -> u16 {
        for (text, ink) in parts {
            x = self.put(x, y, end, text.clone(), *ink);
        }
        x
    }

    pub fn fill(&mut self, area: Rect, ground: Ground) {
        let colour = self.look.ground(ground);
        for at in self.positions(area) {
            self.buffer[at].set_bg(colour);
        }
    }

    /// Empties the cells, for what comes on top.
    pub fn clear(&mut self, area: Rect) {
        for at in self.positions(area) {
            self.buffer[at].reset();
        }
    }

    /// Where the cursor of a list is: a ground and a mark at the edge.
    pub fn select(&mut self, area: Rect, has_focus: bool) {
        // It can lie on the edge of a panel.
        self.clear(Rect::new(area.x, area.y, 1, 1));
        self.fill(area, Ground::Selected);
        let ink = if has_focus { ACCENT } else { QUIET };
        self.put(area.x, area.y, area.right(), "▌", ink);
    }

    /// A part of the screen with its own ground, or with a line at its left without grounds.
    pub fn panel(&mut self, area: Rect, ground: Ground, edge: Option<Ink>) {
        self.fill(area, ground);
        let edge = match edge {
            Some(ink) => Some(("▌", ink)),
            None if !self.look.has_grounds() => Some(("│", Ink(Role::Line, false))),
            None => None,
        };
        if let Some((mark, ink)) = edge {
            for y in area.top()..area.bottom() {
                self.put(area.x, y, area.right(), mark, ink);
            }
        }
    }

    /// How much of something there is, in `width` cells.
    pub fn bar(&mut self, x: u16, y: u16, width: u16, done: usize, of: usize, ink: Ink) {
        let share = if of == 0 {
            0.0
        } else {
            done as f64 / of as f64
        };
        let mut full = (f64::from(width) * share).round() as u16;
        // Neither looks done before it is, nor empty when there is something.
        if done < of {
            full = full.min(width.saturating_sub(1));
        }
        if done > 0 {
            full = full.max(1);
        }
        let full = full.min(width);
        self.put(x, y, x + full, shown("━".repeat(full.into())), ink);
        // In one colour only another line shows where it ends.
        let is_plain = self.look.ascii || self.look.style(Role::Line, false).fg.is_none();
        let rest = if is_plain { "─" } else { "━" };
        let rest = shown(rest.repeat((width - full).into()));
        self.put(x + full, y, x + width, rest, Ink(Role::Line, false));
    }
}

#[cfg(test)]
mod tests {
    use super::super::look::{Depth, Mode};
    use super::*;

    const FULL: Look = Look {
        mode: Mode::Dark,
        depth: Depth::Full,
        ascii: false,
    };

    fn row(look: Look, draw: impl Fn(&mut Canvas)) -> String {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 12, 1));
        draw(&mut Canvas::new(&mut buffer, look));
        buffer.content.iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn text_stays_in_its_cells() {
        assert_eq!(
            row(FULL, |c| {
                c.put(2, 0, 7, "discount", TEXT);
            }),
            "  disc…     "
        );
        assert_eq!(
            row(FULL, |c| {
                c.put(9, 0, 99, "discount", TEXT);
            }),
            "         di…"
        );
        assert_eq!(
            row(FULL, |c| {
                c.put(9, 0, 5, "x", TEXT);
            }),
            " ".repeat(12)
        );
        assert_eq!(
            row(FULL, |c| {
                c.put(0, 7, 12, "x", TEXT);
            }),
            " ".repeat(12)
        );
        assert_eq!(row(FULL, |c| c.right(0, 0, 10, "42", TEXT)), "        42  ");
        assert_eq!(
            row(FULL, |c| c.right(7, 0, 10, "12345", TEXT)),
            "       12…  "
        );
    }

    #[test]
    fn a_wide_character_takes_two_cells() {
        let after = std::cell::Cell::new(0);
        let line = row(FULL, |c| after.set(c.put(0, 0, 12, "乱a", TEXT)));
        assert_eq!((after.get(), line.as_str()), (3, "乱 a         "));
    }

    #[test]
    fn a_bar_is_only_full_when_all_is_done() {
        let bar = |done, of| {
            row(
                Look {
                    depth: Depth::None,
                    ..FULL
                },
                |c| c.bar(0, 0, 4, done, of, GOOD),
            )
        };
        assert_eq!(bar(0, 9), "────        ");
        assert_eq!(bar(1, 99), "━───        ");
        assert_eq!(bar(98, 99), "━━━─        ");
        assert_eq!(bar(99, 99), "━━━━        ");
        assert_eq!(bar(0, 0), "────        ");
    }
}
