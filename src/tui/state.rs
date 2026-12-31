//! What the app knows, and what a key or a message changes. Nothing here touches the terminal or a
//! file: what has to happen outside comes back as an `Action`.

use super::look::Look;
use super::text::Shown;
use super::work::Order;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug)]
pub enum Event {
    Key(KeyEvent),
    /// Pasted text, which never presses keys.
    Paste(String),
    Redraw,
    /// A signal asks to end.
    Leave,
    /// A signal asks to stop for a while, as ctrl+z does.
    Sleep,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// With this exit code.
    Leave(u8),
    Sleep,
    Order(Order),
}

/// One line above the keys, until the next key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    pub text: Shown,
    pub is_wrong: bool,
}

#[derive(Debug)]
pub struct State {
    pub look: Look,
    /// The folder of the app.
    pub place: Shown,
    /// In seconds since 1970.
    pub now: u64,
    pub said: Option<Said>,
    /// How far the help is scrolled, when it is open.
    pub help: Option<usize>,
}

impl State {
    pub fn new(look: Look, place: Shown, now: u64) -> State {
        State {
            look,
            place,
            now,
            said: None,
            help: None,
        }
    }

    /// What to do before the first key.
    pub fn start(&mut self) -> Vec<Action> {
        Vec::new()
    }

    /// Whether the time changes something that is on the screen.
    pub fn tick(&mut self, now: u64) -> bool {
        let is_new = self.now / 60 != now / 60;
        self.now = now;
        is_new
    }

    pub fn update(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Key(key) => {
                self.said = None;
                self.key(key)
            }
            Event::Paste(_) | Event::Redraw => Vec::new(),
            Event::Leave => vec![Action::Leave(1)],
            Event::Sleep => vec![Action::Sleep],
        }
    }

    fn key(&mut self, key: KeyEvent) -> Vec<Action> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => vec![Action::Leave(0)],
                KeyCode::Char('z') => vec![Action::Sleep],
                _ => Vec::new(),
            };
        }
        if let Some(scrolled) = &mut self.help {
            match moved(key.code) {
                Some(by) => *scrolled = scrolled.saturating_add_signed(by),
                None => self.help = None,
            }
            return Vec::new();
        }
        match key.code {
            KeyCode::Char('q') => return vec![Action::Leave(0)],
            KeyCode::Char('?') => self.help = Some(0),
            KeyCode::Char('t') => self.look = self.look.other_mode(),
            _ => {}
        }
        Vec::new()
    }

    pub fn say(&mut self, text: impl Into<Shown>) {
        self.said = Some(Said {
            text: text.into(),
            is_wrong: false,
        });
    }
}

/// A key that moves, as a number of rows. The first and the last row are further than any list.
fn moved(code: KeyCode) -> Option<isize> {
    const PAGE: isize = 10;
    Some(match code {
        KeyCode::Up | KeyCode::Char('k') => -1,
        KeyCode::Down | KeyCode::Char('j') => 1,
        KeyCode::PageUp => -PAGE,
        KeyCode::PageDown => PAGE,
        KeyCode::Home => -FAR,
        KeyCode::End => FAR,
        _ => return None,
    })
}

const FAR: isize = 1 << 40;

#[cfg(test)]
mod tests;
