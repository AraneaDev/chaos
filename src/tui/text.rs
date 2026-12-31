//! Text on its way to the screen. A file name, code, a test name or an error can hold anything,
//! also what a terminal takes as a command, so only what went through here can be drawn.

use unicode_width::UnicodeWidthChar;

/// Stands for a character that cannot be shown.
pub(crate) const HIDDEN: char = '·';
const TAB: &str = "    ";
/// Accents after one letter. More of them would draw over the rows around it.
const MOST_MARKS: usize = 3;

/// One line of text that is safe to draw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shown(String);

impl From<&'static str> for Shown {
    fn from(text: &'static str) -> Shown {
        shown(text)
    }
}

/// Makes text safe to draw, as one line.
pub fn shown(text: impl AsRef<str>) -> Shown {
    let mut out = String::new();
    let mut marks = MOST_MARKS;
    for c in text.as_ref().chars() {
        if c == '\t' {
            out.push_str(TAB);
        } else if is_hidden(c) {
            out.push(HIDDEN);
        } else if c.width() == Some(0) {
            // An accent belongs to the letter before it.
            if marks < MOST_MARKS {
                marks += 1;
                out.push(c);
            }
            continue;
        } else {
            out.push(c);
        }
        marks = 0;
    }
    Shown(out)
}

/// Control characters, what turns the direction of the text around, and what takes no room.
pub(crate) fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

impl Shown {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// In cells.
    pub fn width(&self) -> u16 {
        let cells: usize = self.0.chars().map(cells).sum();
        u16::try_from(cells).unwrap_or(u16::MAX)
    }

    /// The first part when it does not fit, with a sign that there is more.
    pub fn cut(&self, room: u16) -> Shown {
        if self.width() <= room {
            return self.clone();
        }
        let (head, _) = self.split(room.saturating_sub(1));
        Shown(if room == 0 {
            String::new()
        } else {
            head + "…"
        })
    }

    /// For a path: the file name stays, and what does not fit goes out of the middle.
    pub fn cut_path(&self, room: u16) -> Shown {
        let name = self.0.rfind('/').map_or(0, |at| at + 1);
        let tail = Shown(self.0[name..].to_string());
        if self.width() <= room {
            return self.clone();
        }
        let left = room.saturating_sub(tail.width());
        if left < 3 {
            return tail.cut(room);
        }
        let (head, _) = Shown(self.0[..name].to_string()).split(left - 2);
        Shown(format!("{head}…/{}", tail.0))
    }

    /// What stands from this cell on.
    pub fn after(&self, cell: u16) -> Shown {
        Shown(self.split(cell).1)
    }

    /// How many cells are the same at the start of both.
    pub fn same_start(&self, other: &Shown) -> u16 {
        let both = self.0.chars().zip(other.0.chars());
        let same: usize = both
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| cells(a))
            .sum();
        u16::try_from(same).unwrap_or(u16::MAX)
    }

    /// Without what stands before this cell, and with a sign for it.
    pub fn without_start(&self, cell: u16) -> Shown {
        match cell {
            0 => self.clone(),
            _ => Shown(format!("…{}", self.split(cell).1)),
        }
    }

    /// The part that fits in `room` cells, and the rest.
    fn split(&self, room: u16) -> (String, String) {
        let mut used = 0;
        let fits = |(_, c): &(usize, char)| {
            used += cells(*c);
            used > usize::from(room)
        };
        let at = (self.0.char_indices().find(fits)).map_or(self.0.len(), |(at, _)| at);
        (self.0[..at].to_string(), self.0[at..].to_string())
    }

    /// In lines of at most `room` cells, broken between words where that can.
    pub fn wrap(&self, room: u16) -> Vec<Shown> {
        let room = room.max(2);
        let mut lines = vec![Shown::default()];
        for word in self.0.split(' ') {
            let mut word = Shown(word.to_string());
            let line = lines.last_mut().expect("there is always one");
            let space = u16::from(!line.is_empty());
            if line.width() + space + word.width() <= room {
                if space > 0 {
                    line.0.push(' ');
                }
                line.0.push_str(&word.0);
                continue;
            }
            if line.is_empty() {
                lines.pop();
            }
            while word.width() > room {
                let (head, rest) = word.split(room);
                lines.push(Shown(head));
                word = Shown(rest);
            }
            lines.push(word);
        }
        lines
    }
}

/// How many cells a character takes. After `shown` only an accent takes none.
pub fn cells(c: char) -> usize {
    c.width().unwrap_or(0)
}

/// `1 file`, `3 files`.
pub fn many(count: usize, one: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {one}{s}")
}

/// Seconds as `48s`, `3m 40s` or `2h 5m`.
pub fn took(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

/// How long ago, in one unit.
pub fn age(seconds: u64) -> String {
    match seconds {
        0..60 => "now".to_string(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// The same in a sentence.
pub fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "just now".to_string(),
        _ => format!("{} ago", age(seconds)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_a_terminal_obeys_stays() {
        let bad = "a\x1b[31mb\x07\r\nc\u{9b}2Jd\u{202e}e\u{200b}f\u{7f}\u{fe0f}";
        assert_eq!(shown(bad).as_str(), "a·[31mb···c·2Jd·e·f··");
        assert_eq!(shown("\tx").as_str(), "    x");
    }

    #[test]
    fn accents_stay_with_their_letter_and_do_not_pile_up() {
        assert_eq!(shown("e\u{301}t").width(), 2);
        assert_eq!(shown("e\u{301}t").as_str(), "e\u{301}t");
        let pile = format!("e{}", "\u{301}".repeat(90));
        assert_eq!(shown(pile).as_str().chars().count(), 1 + MOST_MARKS);
        // Without a letter before it there is nothing to stand on.
        assert_eq!(shown("\u{301}a").as_str(), "a");
    }

    #[test]
    fn what_does_not_fit_is_cut_on_a_cell() {
        assert_eq!(shown("abcdef").cut(6).as_str(), "abcdef");
        assert_eq!(shown("abcdef").cut(4).as_str(), "abc…");
        assert_eq!(shown("乱乱乱").cut(4).as_str(), "乱…");
        assert_eq!(shown("abc").cut(0).as_str(), "");
        let path = shown("src/cart/long/discount.php");
        assert_eq!(path.cut_path(20).as_str(), "src/ca…/discount.php");
        assert_eq!(path.cut_path(9).as_str(), "discount…");
    }

    #[test]
    fn lines_break_between_words() {
        let lines = |text: &str, room| {
            let lines = shown(text).wrap(room).into_iter();
            lines.map(|line| line.0).collect::<Vec<_>>()
        };
        assert_eq!(
            lines("No test notices this", 8),
            ["No test", "notices", "this"]
        );
        assert_eq!(lines("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
        assert_eq!(lines("", 8), [""]);
    }

    #[test]
    fn times_are_short() {
        assert_eq!(
            [took(48), took(220), took(7500)],
            ["48s", "3m 40s", "2h 5m"]
        );
        assert_eq!(
            [age(5), age(120), age(7200), age(200_000)],
            ["now", "2m", "2h", "2d"]
        );
    }
}
