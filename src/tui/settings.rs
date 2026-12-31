//! The settings of the project and those of the user, and what is changed but not written.

use super::input::Field;
use super::text::{Shown, shown};
use crate::config::edit::{Draft, Form, Key, Scope};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A file, or why it cannot be changed here.
pub type Read = Result<Draft, Shown>;

#[derive(Debug, Default)]
pub struct SettingsView {
    /// Of the project and of the user. Nothing until they have been read.
    pub files: Option<[Read; 2]>,
    pub file: usize,
    pub row: usize,
    pub typing: Option<Field>,
    pub error: Option<Shown>,
    /// A file is being written.
    pub is_sent: bool,
}

/// What a key asks of the rest of the app.
#[derive(Debug, PartialEq, Eq)]
pub enum Asks {
    Nothing,
    Close,
    /// Write this file, after a yes.
    Write(Box<Draft>),
    Say(Shown),
}

/// They decide what Chaos may copy and run.
const GUARDED: [&str; 2] = ["allowed_folders", "allow_project_commands"];

/// Whether it changes that.
pub fn is_guarded(draft: &Draft) -> bool {
    draft.scope == Scope::User && GUARDED.iter().any(|key| draft.is_changed(key))
}

impl SettingsView {
    pub fn draft(&self) -> Option<&Draft> {
        self.files.as_ref()?[self.file].as_ref().ok()
    }

    fn draft_mut(&mut self) -> Option<&mut Draft> {
        self.files.as_mut()?[self.file].as_mut().ok()
    }

    pub fn key_here(&self) -> Option<&'static Key> {
        self.draft()?.keys().get(self.row)
    }

    pub fn has_changes(&self) -> bool {
        let files = self.files.iter().flatten().flatten();
        files.into_iter().any(Draft::has_changes)
    }

    /// After it has been written, or could not be.
    pub fn written(&mut self, scope: Scope, result: Result<Draft, Shown>) {
        self.is_sent = false;
        match (&mut self.files, result) {
            (Some(files), Ok(draft)) => files[usize::from(scope == Scope::User)] = Ok(draft),
            (_, Err(error)) => self.error = Some(error),
            _ => {}
        }
    }

    pub fn insert(&mut self, text: &str) {
        if let Some(field) = &mut self.typing {
            field.insert(text);
        }
    }

    fn set(&mut self, typed: Option<&str>) {
        let Some(key) = self.key_here() else {
            return;
        };
        let Some(draft) = self.draft_mut() else {
            return;
        };
        match draft.set(key, typed) {
            Ok(()) => {
                self.typing = None;
                self.error = None;
            }
            Err(error) => self.error = Some(shown(error)),
        }
    }

    pub fn key(&mut self, key: KeyEvent, moved: Option<isize>) -> Asks {
        if self.is_sent {
            return Asks::Nothing;
        }
        if let Some(field) = &mut self.typing {
            match key.code {
                KeyCode::Esc => {
                    self.typing = None;
                    self.error = None;
                }
                KeyCode::Enter => {
                    let typed = field.text().to_string();
                    self.set(Some(&typed));
                }
                _ => {
                    self.error = None;
                    field.key(key);
                }
            }
            return Asks::Nothing;
        }
        self.error = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return Asks::Nothing;
        }
        if let Some(by) = moved {
            let last = self.draft().map_or(0, |draft| draft.keys().len() - 1);
            self.row = self.row.saturating_add_signed(by).min(last);
            return Asks::Nothing;
        }
        match key.code {
            KeyCode::Esc => return Asks::Close,
            KeyCode::Tab | KeyCode::BackTab => {
                self.file = 1 - self.file;
                self.row = 0;
            }
            KeyCode::Enter => self.change(),
            KeyCode::Char('d') => self.set(None),
            KeyCode::Char('z') => {
                if let Some(draft) = self.draft_mut() {
                    draft.undo();
                }
                return Asks::Say("Nothing is changed any more in this file.".into());
            }
            KeyCode::Char('w') => return self.write(),
            KeyCode::Char(c) => {
                let text = format!("{c} does nothing here. Press ? to see all keys.");
                return Asks::Say(shown(text));
            }
            _ => {}
        }
        Asks::Nothing
    }

    /// Turns a yes into a no, and opens a field for the rest.
    fn change(&mut self) {
        let (Some(key), Some(draft)) = (self.key_here(), self.draft()) else {
            return;
        };
        let value = draft.value(key.name);
        if key.form == Form::YesNo {
            let is_on = value.as_deref() == Some("true");
            return self.set(Some(if is_on { "no" } else { "yes" }));
        }
        self.typing = Some(Field::of(&value.unwrap_or_default()));
    }

    fn write(&mut self) -> Asks {
        let Some(draft) = self.draft() else {
            return Asks::Nothing;
        };
        if !draft.has_changes() {
            return Asks::Say("Nothing is changed in this file.".into());
        }
        Asks::Write(Box::new(draft.clone()))
    }
}
