//! How to audit one file, when that is not as the settings say.

use super::input::Field;
use super::job::Wishes;
use super::text::Shown;
use crate::audit::time_limit;
use crate::changed::checked_base;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Default)]
pub struct Options {
    pub row: usize,
    /// Audit only what changed since this commit. Empty for every line.
    pub since: Field,
    /// 0 as the settings say, 1 on, 2 off.
    pub strings: usize,
    /// Seconds. Empty as the settings say.
    pub time_limit: Field,
    pub fresh: bool,
    pub error: Option<Shown>,
}

pub const ROWS: usize = 4;

impl Options {
    pub fn insert(&mut self, text: &str) {
        self.error = None;
        match self.row {
            0 => self.since.insert(text),
            2 => self.time_limit.insert(text),
            _ => {}
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        self.error = None;
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.row = self.row.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => self.row = (self.row + 1).min(ROWS - 1),
            _ => match self.row {
                0 => _ = self.since.key(key),
                2 => _ = self.time_limit.key(key),
                _ if key.modifiers.contains(KeyModifiers::CONTROL) => {}
                at => {
                    let by = match key.code {
                        KeyCode::Left => 2,
                        KeyCode::Right | KeyCode::Char(' ') => 1,
                        _ => return,
                    };
                    match at {
                        1 => self.strings = (self.strings + by) % 3,
                        _ => self.fresh = !self.fresh,
                    }
                }
            },
        }
    }

    /// Nothing when one of the fields is wrong, and then `error` says which.
    pub fn wishes(&mut self) -> Option<Wishes> {
        let since = self.since.text().trim();
        let diff_base = (!since.is_empty()).then(|| since.to_string());
        if let Some(Err(error)) = diff_base.as_deref().map(checked_base) {
            self.row = 0;
            self.error = Some(super::text::shown(error.to_string()));
            return None;
        }
        let seconds = self.time_limit.text().trim();
        let seconds = match seconds.is_empty() {
            true => Ok(None),
            false => (seconds.parse::<u64>())
                .map_err(|_| format!("`{seconds}` is not a number of seconds"))
                .and_then(|seconds| time_limit(seconds).map(|limit| Some(limit.as_secs()))),
        };
        match seconds {
            Ok(time_limit) => Some(Wishes {
                diff_base,
                strings: [None, Some(true), Some(false)][self.strings],
                time_limit,
                fresh: self.fresh,
            }),
            Err(error) => {
                self.row = 2;
                self.error = Some(super::text::shown(error));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(options: &mut Options, codes: &[KeyCode]) {
        for code in codes {
            options.key(KeyEvent::new(*code, KeyModifiers::NONE));
        }
    }

    #[test]
    fn without_a_change_the_settings_decide() {
        assert_eq!(Options::default().wishes(), Some(Wishes::default()));
    }

    #[test]
    fn each_row_has_its_own_keys() {
        let mut options = Options::default();
        options.insert("HEAD~1");
        press(
            &mut options,
            &[KeyCode::Down, KeyCode::Char(' '), KeyCode::Tab],
        );
        options.insert("90");
        press(
            &mut options,
            &[KeyCode::Down, KeyCode::Down, KeyCode::Right],
        );
        let wishes = Wishes {
            diff_base: Some("HEAD~1".into()),
            strings: Some(true),
            time_limit: Some(90),
            fresh: true,
        };
        assert_eq!(options.wishes(), Some(wishes));
        press(
            &mut options,
            &[KeyCode::Up, KeyCode::Up, KeyCode::Left, KeyCode::Left],
        );
        assert_eq!(options.wishes().unwrap().strings, Some(false));
    }

    #[test]
    fn a_wrong_value_starts_nothing() {
        let mut options = Options::default();
        options.time_limit.insert("soon");
        assert_eq!(options.wishes(), None);
        assert!(options.error.is_some() && options.row == 2);
        let mut options = Options::default();
        options.insert("--output=/x");
        assert_eq!(options.wishes(), None);
        assert!(options.error.is_some() && options.row == 0);
    }
}
