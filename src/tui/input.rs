//! One line of text that is being typed.

use super::canvas::{BOLD, Ink, TEXT};
use super::look::Role;
use super::text::{Shown, cells, shown};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Default)]
pub struct Field {
    text: String,
    /// The characters before the cursor.
    at: usize,
}

impl Field {
    #[allow(dead_code)]
    pub fn of(text: &str) -> Field {
        Field {
            text: text.to_string(),
            at: text.chars().count(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn byte(&self, at: usize) -> usize {
        let mut places = self.text.char_indices().map(|(byte, _)| byte);
        places.nth(at).unwrap_or(self.text.len())
    }

    /// Text at the cursor. Line ends become spaces, and nothing that cannot be seen goes in.
    pub fn insert(&mut self, text: &str) {
        for c in text.chars() {
            let c = if c.is_whitespace() { ' ' } else { c };
            if c.is_control() {
                continue;
            }
            let at = self.byte(self.at);
            self.text.insert(at, c);
            self.at += 1;
        }
    }

    /// Whether the key was one of a text field.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let is_control = key.modifiers.contains(KeyModifiers::CONTROL);
        let length = self.text.chars().count();
        match key.code {
            KeyCode::Char('u') if is_control => {
                let at = self.byte(self.at);
                self.text.drain(..at);
                self.at = 0;
            }
            KeyCode::Char('w') if is_control => {
                let before = &self.text[..self.byte(self.at)];
                let kept = before.trim_end().rfind(' ').map_or(0, |at| at + 1);
                let (from, to) = (kept, before.len());
                self.at = self.text[..kept].chars().count();
                self.text.drain(from..to);
            }
            KeyCode::Char(c) if !is_control => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace if self.at > 0 => {
                self.at -= 1;
                let at = self.byte(self.at);
                self.text.remove(at);
            }
            KeyCode::Delete if self.at < length => {
                let at = self.byte(self.at);
                self.text.remove(at);
            }
            KeyCode::Backspace | KeyCode::Delete => {}
            KeyCode::Left => self.at = self.at.saturating_sub(1),
            KeyCode::Right => self.at = (self.at + 1).min(length),
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = length,
            _ => return false,
        }
        true
    }

    /// The text with a cursor in it when it is being typed.
    pub fn parts(&self, is_typing: bool) -> Vec<(Shown, Ink)> {
        if !is_typing {
            return vec![(shown(&self.text), BOLD)];
        }
        let (before, after) = self.text.split_at(self.byte(self.at));
        vec![
            (shown(before), TEXT),
            ("▌".into(), Ink(Role::Accent, false)),
            (shown(after), TEXT),
        ]
    }

    /// The same for a box of this many cells: the part with the cursor.
    #[allow(dead_code)]
    pub fn parts_in(&self, room: u16) -> Vec<(Shown, Ink)> {
        let before = &self.text[..self.byte(self.at)];
        let mut left = usize::from(room.saturating_sub(2));
        let fits = before.chars().rev().take_while(|c| {
            let wide = cells(*c);
            let does = wide <= left;
            left = left.saturating_sub(wide);
            does
        });
        let skipped = before.chars().count() - fits.count();
        let mut parts = self.parts(true);
        parts[0].0 = shown(before.chars().skip(skipped).collect::<String>());
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(field: &mut Field, code: KeyCode) {
        assert!(field.key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    #[test]
    fn text_is_changed_at_the_cursor() {
        let mut field = Field::of("één twee");
        press(&mut field, KeyCode::Home);
        press(&mut field, KeyCode::Delete);
        press(&mut field, KeyCode::Char('e'));
        press(&mut field, KeyCode::End);
        press(&mut field, KeyCode::Backspace);
        press(&mut field, KeyCode::Left);
        field.insert("a\nb\x1b");
        assert_eq!(field.text(), "eén twa be");
        field.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(field.text(), "eén twa e");
        field.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(field.text(), "e");
        press(&mut field, KeyCode::Backspace);
        assert_eq!(field.text(), "e", "nothing is before the cursor");
    }

    #[test]
    fn the_part_with_the_cursor_shows() {
        let field = Field::of("abcdefghij");
        let shown: Vec<String> = (field.parts_in(6).into_iter())
            .map(|(text, _)| text.as_str().to_string())
            .collect();
        assert_eq!(shown, ["ghij", "▌", ""]);
    }
}
