//! `chaos check` and `chaos setup` on a screen. Setup itself runs beside it, asks its own questions
//! here, and does a step only on a yes.

use super::input::Field;
use super::text::{Shown, shown};
use crate::setup::Outcome;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Default)]
pub struct ConnectView {
    /// What `chaos check` says of this machine. Nothing until it has been read.
    pub check: Option<Vec<Shown>>,
    /// What setup has said.
    pub lines: Vec<Shown>,
    pub phase: Phase,
    /// How many lines the text is moved up from its end.
    pub scrolled: usize,
    answers: Vec<Answered>,
}

#[derive(Debug)]
struct Answered {
    step: usize,
    is_yes: bool,
    /// How many lines setup had said by then. What it did comes after them.
    lines: usize,
}

#[derive(Debug, Default)]
pub enum Phase {
    #[default]
    Ready,
    /// A step runs, or the next question is on its way.
    Works,
    Asks(Question),
    Ended(Result<Outcome, Shown>),
}

#[derive(Debug)]
pub struct Question {
    pub text: Shown,
    /// For a line of text. Without it the answer is y or n.
    pub field: Option<Field>,
}

/// What setup says while it runs.
#[derive(Debug)]
pub enum Setup {
    Says(String),
    AsksYes(String),
    AsksLine(String),
    Ended(Result<Outcome, String>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Asks {
    Nothing,
    Close,
    Start,
    /// Nothing is no, or an empty line.
    Answer(Option<String>),
    Say(Shown),
}

/// The steps of setup in their order: the name on the screen, and how setup starts its text.
const STEPS: [(&str, &str); 4] = [
    ("Claude Code", "Claude Code:"),
    ("Claude Desktop", "Claude Desktop:"),
    ("Cursor", "Cursor:"),
    ("Folder with your code", "Settings:"),
];

/// How setup starts to say that a step is done, or that it was already.
const DONE: [&str; 3] = ["Added.", "Registered.", "Installed the plugin"];
const NOTHING_TO_DO: &str = "Nothing to do.";

/// How far a step of setup is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Waits,
    Now,
    Yes,
    /// It did not work out after a yes. What setup says tells why.
    NotDone,
    No,
    /// Setup had something to say, and nothing to ask.
    NoQuestion,
    /// Setup said nothing of it.
    Passed,
}

impl ConnectView {
    /// The step that setup was at last, by what it said.
    fn step(&self) -> Option<usize> {
        let of = |line: &Shown| {
            STEPS
                .iter()
                .position(|(_, start)| line.as_str().starts_with(start))
        };
        self.lines.iter().rev().find_map(of)
    }

    pub fn steps(&self) -> [(&'static str, Step); 4] {
        let last = self.step();
        let mut at = 0;
        STEPS.map(|(name, start)| {
            let index = at;
            at += 1;
            let was_named = (self.lines.iter()).any(|line| line.as_str().starts_with(start));
            let answer = self
                .answers
                .iter()
                .rev()
                .find(|answer| answer.step == index);
            let step = match (answer, last) {
                _ if self.is_busy() && last == Some(index) => Step::Now,
                (Some(answer), _) if answer.is_yes && self.is_done(answer) => Step::Yes,
                (Some(answer), _) if answer.is_yes => Step::NotDone,
                (Some(_), _) => Step::No,
                _ if was_named => Step::NoQuestion,
                (_, Some(last)) if index < last => Step::Passed,
                _ if matches!(self.phase, Phase::Ended(_)) => Step::Passed,
                _ => Step::Waits,
            };
            (name, step)
        })
    }

    fn is_done(&self, answer: &Answered) -> bool {
        // Up to the next answer or the next step: what comes then is not about this one.
        let after = self.answers.iter().map(|next| next.lines);
        let end = after.filter(|lines| *lines > answer.lines).min();
        let lines = &self.lines[answer.lines..end.unwrap_or(self.lines.len())];
        let is_other = |line: &&str| STEPS.iter().any(|(_, start)| line.starts_with(start));
        let lines = lines.iter().map(Shown::as_str);
        let mut lines = lines.take_while(|line| !is_other(line));
        lines.any(|line| {
            DONE.iter().any(|done| line.starts_with(done)) || line.ends_with(NOTHING_TO_DO)
        })
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.phase, Phase::Works | Phase::Asks(_))
    }

    pub fn hear(&mut self, setup: Setup) {
        self.scrolled = 0;
        self.phase = match setup {
            Setup::Says(text) => return self.lines.extend(text.lines().map(shown)),
            Setup::AsksYes(text) => Phase::Asks(self.question(&text, None)),
            Setup::AsksLine(text) => Phase::Asks(self.question(&text, Some(Field::default()))),
            Setup::Ended(result) => Phase::Ended(result.map_err(shown)),
        };
    }

    /// The last line is the question. What stands before it explains it.
    fn question(&mut self, text: &str, field: Option<Field>) -> Question {
        let mut lines: Vec<&str> = text.trim_end().lines().collect();
        let last = lines.pop().unwrap_or_default();
        self.lines.extend(lines.into_iter().map(shown));
        // The keys below say how to answer.
        let last = last.trim_end_matches("[y/N]").trim_end();
        Question {
            text: shown(last),
            field,
        }
    }

    pub fn insert(&mut self, text: &str) {
        if let Phase::Asks(Question {
            field: Some(field), ..
        }) = &mut self.phase
        {
            field.insert(text);
        }
    }

    pub fn is_typing(&self) -> bool {
        matches!(&self.phase, Phase::Asks(question) if question.field.is_some())
    }

    pub fn key(&mut self, key: KeyEvent, moved: Option<isize>) -> Asks {
        if let Phase::Asks(question) = &mut self.phase {
            let answer = match (&mut question.field, key.code) {
                (Some(field), KeyCode::Enter) => Some(field.text().to_string()),
                (Some(field), KeyCode::Esc) if !field.is_empty() => {
                    *field = Field::default();
                    return Asks::Nothing;
                }
                (Some(_), KeyCode::Esc) => None,
                (Some(field), _) => {
                    field.key(key);
                    return Asks::Nothing;
                }
                _ if key.modifiers.contains(KeyModifiers::CONTROL) => return Asks::Nothing,
                (None, KeyCode::Char('y')) => Some("yes".to_string()),
                (None, KeyCode::Char('n')) => None,
                (None, KeyCode::Esc) => {
                    return Asks::Say(
                        "Setup waits for an answer. Press n to skip this step.".into(),
                    );
                }
                _ => return self.scroll(moved),
            };
            let said = match (&question.field, &answer) {
                (Some(_), Some(text)) if !text.is_empty() => text.as_str(),
                (Some(_), _) => "(nothing)",
                (None, Some(_)) => "yes",
                (None, None) => "no",
            };
            self.lines
                .push(shown(format!("{}  {said}", question.text.as_str())));
            self.phase = Phase::Works;
            if let Some(step) = self.step() {
                let is_yes = answer.as_ref().is_some_and(|text| !text.is_empty());
                let lines = self.lines.len();
                self.answers.push(Answered {
                    step,
                    is_yes,
                    lines,
                });
            }
            return Asks::Answer(answer);
        }
        match key.code {
            KeyCode::Esc => Asks::Close,
            KeyCode::Enter if !self.is_busy() => {
                self.lines.clear();
                self.answers.clear();
                self.phase = Phase::Works;
                Asks::Start
            }
            _ => self.scroll(moved),
        }
    }

    fn scroll(&mut self, moved: Option<isize>) -> Asks {
        if let Some(by) = moved {
            self.scrolled = self
                .scrolled
                .saturating_add_signed(by.saturating_neg())
                .min(self.lines.len());
        }
        Asks::Nothing
    }
}
