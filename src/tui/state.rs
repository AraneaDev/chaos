//! What the app knows, and what a key or a message changes. Nothing here touches the terminal or a
//! file: what has to happen outside comes back as an `Action`.

use super::data::{ChangeRow, Detail, Kind, Listing, Place, Row};
use super::input::Field;
use super::job::{Checked, Ended, Job, News, Part, Phase, Task, Wishes, checked, verified};
use super::look::Look;
use super::options::Options;
use super::settings::{Asks, Read, SettingsView};
use super::text::Shown;
use super::work::Order;
use crate::config::edit::{Draft, Scope};
use crate::runs::RunId;
use crate::triage::MAX_FILES;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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
    /// The files of the folder have been read.
    Listed(Listing),
    /// A run has been read.
    Opened(RunId, Result<Detail, Shown>),
    /// Something has saved a run since the last look.
    NewRuns,
    Progress {
        done: usize,
        total: usize,
    },
    /// The settings of the project and of the user.
    Settings(Box<[Read; 2]>),
    /// Where the copy of the old file is, when there is one, or why nothing was written.
    Written(Scope, Result<(Box<Draft>, Option<PathBuf>), Shown>),
    /// Of one of several files.
    News(News),
    /// What was asked with `Order::Ignore`: what to say of it, or why it did not work.
    Ignored(Result<Shown, Shown>),
    /// The job has ended, and its copy of the project is gone.
    Ended(Ended),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesPanel {
    Folders,
    Table,
}

/// Where the reader is in the list of files.
#[derive(Debug)]
pub struct FilesView {
    /// Only the files in this one.
    pub folder: Option<Shown>,
    /// In the rows that show.
    pub row: usize,
    pub focus: FilesPanel,
    pub search: Field,
    pub is_searching: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePanel {
    Places,
    Changes,
    Code,
}

/// An open file, and where the reader is in it.
#[derive(Debug)]
pub struct FileView {
    pub file: PathBuf,
    pub place: usize,
    /// In the changes of that place.
    pub change: usize,
    pub panel: FilePanel,
    /// How many lines the code is moved from where the place is.
    pub scrolled: isize,
    /// The numbers of the changes that `i` and `u` are about, when more than the one here.
    pub picked: BTreeSet<u32>,
}

impl FileView {
    fn new(file: PathBuf) -> FileView {
        FileView {
            file,
            place: 0,
            change: 0,
            panel: FilePanel::Places,
            scrolled: 0,
            picked: BTreeSet::new(),
        }
    }
}

/// What waits for an answer, on top of everything else.
#[derive(Debug)]
pub enum Dialog {
    StopAndQuit,
    Ignore(Asking),
    BringBack(Asking),
    /// Audit these, and leave this many out because there are too many at once.
    AuditAll(Vec<PathBuf>, usize),
    /// How to audit this file.
    Options(Shown, Options),
    /// Leave the settings, or the app, with changes that are not written.
    Unwritten {
        quits: bool,
    },
    /// Write settings that decide what may run.
    Write(Box<Draft>),
}

/// The changes of a run that are about to be ignored or brought back.
#[derive(Debug)]
pub struct Asking {
    pub run: RunId,
    pub changes: Vec<ChangeRow>,
    /// The reason that is being typed.
    pub reason: Field,
    /// The reasons they are ignored for.
    pub reasons: Vec<Shown>,
    /// Why it did not work.
    pub error: Option<Shown>,
    /// The file is being written.
    pub is_sent: bool,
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
    /// Nothing until it has been read.
    pub listing: Option<Listing>,
    pub files: FilesView,
    pub open: Option<FileView>,
    /// When they are open, they have the screen.
    pub settings: Option<SettingsView>,
    /// The one that runs, or the last one.
    pub job: Option<Job>,
    /// Whether the job has the screen.
    pub shows_job: bool,
    pub dialog: Option<Dialog>,
    /// The app ends with this code as soon as the job has cleaned up.
    pub leaving: Option<u8>,
    /// What the checks of this session said, by run and number.
    checked: BTreeMap<String, BTreeMap<u32, Checked>>,
    /// The runs that have been read, by id.
    details: BTreeMap<String, Result<Detail, Shown>>,
    /// The run that is being read. One at a time, so that moving fast skips the ones between.
    asked: Option<RunId>,
    /// Whether to select the first row that shows, and not the same file, in the next list.
    is_reading: bool,
}

impl State {
    pub fn new(look: Look, place: Shown, now: u64) -> State {
        State {
            look,
            place,
            now,
            said: None,
            help: None,
            listing: None,
            files: FilesView {
                folder: None,
                row: 0,
                focus: FilesPanel::Table,
                search: Field::default(),
                is_searching: false,
            },
            open: None,
            settings: None,
            job: None,
            shows_job: false,
            dialog: None,
            leaving: None,
            checked: BTreeMap::new(),
            details: BTreeMap::new(),
            asked: None,
            is_reading: false,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.job.as_ref().is_some_and(Job::is_busy)
    }

    /// What the last check said about a change of a run.
    pub fn checked(&self, run: &RunId, number: u32) -> Option<&Checked> {
        self.checked.get(&run.to_string())?.get(&number)
    }

    /// The files that show: those of the chosen folder with the searched text in their name.
    pub fn rows(&self) -> Vec<&Row> {
        let search = self.files.search.text().to_lowercase();
        let rows = self.listing.iter().flat_map(|listing| &listing.rows);
        rows.filter(|row| {
            let is_here = (self.files.folder.as_ref()).is_none_or(|folder| *folder == row.folder);
            is_here && row.name.as_str().to_lowercase().contains(&search)
        })
        .collect()
    }

    /// The selected file.
    pub fn row(&self) -> Option<&Row> {
        self.rows().get(self.files.row).copied()
    }

    pub fn row_of(&self, file: &Path) -> Option<&Row> {
        let mut rows = self.listing.iter().flat_map(|listing| &listing.rows);
        rows.find(|row| row.file == file)
    }

    /// All files, and then each folder that has some, with how many.
    pub fn folders(&self) -> Vec<(Option<Shown>, usize)> {
        let mut folders: BTreeMap<&str, (&Shown, usize)> = BTreeMap::new();
        let rows = self.listing.iter().flat_map(|listing| &listing.rows);
        let mut all = 0;
        for row in rows {
            folders
                .entry(row.folder.as_str())
                .or_insert((&row.folder, 0))
                .1 += 1;
            all += 1;
        }
        let each = folders
            .into_values()
            .map(|(name, count)| (Some(name.clone()), count));
        std::iter::once((None, all)).chain(each).collect()
    }

    pub fn detail(&self, run: &RunId) -> Option<&Result<Detail, Shown>> {
        self.details.get(&run.to_string())
    }

    /// The run of the open file as it was read.
    fn open_detail(&self) -> Option<&Detail> {
        let known = self.row_of(&self.open.as_ref()?.file)?.known.as_ref()?;
        self.detail(&known.run)?.as_ref().ok()
    }

    /// The chosen place in the open file.
    fn place(&self) -> Option<&Place> {
        self.open_detail()?.places.get(self.open.as_ref()?.place)
    }

    /// What to do before the first key.
    pub fn start(&mut self) -> Vec<Action> {
        self.read_again()
    }

    fn read_again(&mut self) -> Vec<Action> {
        if self.is_reading {
            return Vec::new();
        }
        self.is_reading = true;
        vec![Action::Order(Order::Read)]
    }

    /// The run that the screen is about and that has not been read.
    fn missing(&mut self) -> Option<Action> {
        let row = match &self.open {
            Some(open) => self.row_of(&open.file),
            None => self.row(),
        };
        let run = row?.known.as_ref()?.run.clone();
        if self.asked.is_some() || self.detail(&run).is_some() {
            return None;
        }
        self.asked = Some(run.clone());
        Some(Action::Order(Order::Open(run.clone())))
    }

    /// Whether the time changes something that is on the screen.
    pub fn tick(&mut self, now: u64) -> bool {
        let is_new = self.now / 60 != now / 60 || self.is_busy() && self.now != now;
        self.now = now;
        is_new
    }

    pub fn update(&mut self, event: Event) -> Vec<Action> {
        let mut actions = self.changed_by(event);
        actions.extend(self.missing());
        actions
    }

    fn changed_by(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Key(key) => {
                self.said = None;
                self.key(key)
            }
            Event::Paste(text) => {
                if let Some(Dialog::Ignore(asking)) = &mut self.dialog {
                    asking.reason.insert(&text);
                }
                if let (Some(settings), None) = (&mut self.settings, &self.dialog) {
                    settings.insert(&text);
                }
                if let Some(Dialog::Options(_, options)) = &mut self.dialog {
                    options.insert(&text);
                }
                let is_open = self.open.is_some()
                    || self.settings.is_some()
                    || self.shows_job
                    || self.help.is_some();
                if self.files.is_searching && !is_open && self.dialog.is_none() {
                    self.files.search.insert(&text);
                    self.files.row = 0;
                }
                Vec::new()
            }
            Event::Redraw => Vec::new(),
            Event::NewRuns => self.read_again(),
            Event::Listed(listing) => {
                self.take(listing);
                Vec::new()
            }
            Event::Opened(run, detail) => {
                self.asked = None;
                self.details.insert(run.to_string(), detail);
                Vec::new()
            }
            Event::Leave => self.leave(1),
            Event::Sleep => self.sleep(),
            Event::Progress { done, total } => {
                let now = self.now;
                if let Some(job) = &mut self.job {
                    job.progress(done, total, now);
                }
                Vec::new()
            }
            Event::Settings(files) => {
                if let Some(settings) = &mut self.settings {
                    settings.files = Some(*files);
                }
                Vec::new()
            }
            Event::Written(scope, result) => self.written(scope, result),
            Event::Ended(ended) => self.ended(ended),
            Event::News(news) => {
                let now = self.now;
                if let Some(job) = &mut self.job {
                    job.hear(news, now);
                }
                Vec::new()
            }
            Event::Ignored(result) => self.ignored(result),
        }
    }

    /// Now, or as soon as the job has cleaned up. Asking again changes nothing.
    fn leave(&mut self, code: u8) -> Vec<Action> {
        if !self.is_busy() {
            return vec![Action::Leave(code)];
        }
        self.leaving.get_or_insert(code);
        self.help = None;
        self.dialog = None;
        self.shows_job = true;
        self.stop()
    }

    fn stop(&mut self) -> Vec<Action> {
        match &mut self.job {
            Some(job) if job.is_busy() => {
                job.phase = Phase::Stopping;
                vec![Action::Order(Order::Stop)]
            }
            _ => {
                self.say("Nothing runs now.");
                Vec::new()
            }
        }
    }

    fn sleep(&mut self) -> Vec<Action> {
        if self.is_busy() {
            self.say(
                "Not while an audit runs: its tests would count as timed out. Press x to stop it.",
            );
            return Vec::new();
        }
        vec![Action::Sleep]
    }

    /// The file that the screen is about, when a job can start on it.
    fn target(&mut self) -> Option<Row> {
        if self.is_busy() {
            self.say("An audit runs already. Press p to see it, or x to stop it.");
            return None;
        }
        let row = match (&self.job, self.shows_job, &self.open) {
            (Some(job), true, _) if job.task != Task::Several => self.row_of(&job.file),
            (_, _, Some(open)) => self.row_of(&open.file),
            _ => self.row(),
        };
        let row = row.cloned();
        if let Some(reason) = row.as_ref().and_then(|row| row.off.clone()) {
            self.say_wrong(reason);
            return None;
        }
        row
    }

    fn audit(&mut self, wishes: Wishes) -> Vec<Action> {
        let Some(row) = self.target() else {
            return Vec::new();
        };
        if row.is_bare {
            self.say("There is nothing in this file to change.");
            return Vec::new();
        }
        self.job = Some(Job::new(Task::Audit, row.file.clone(), row.name, self.now));
        self.shows_job = true;
        vec![Action::Order(Order::Audit(row.file, wishes))]
    }

    /// All files that show, as many as fit in one go.
    fn ask_for_all(&mut self) {
        if self.is_busy() {
            return self.say("An audit runs already. Press p to see it, or x to stop it.");
        }
        let rows = self.rows();
        let rows = rows.iter().filter(|row| row.off.is_none() && !row.is_bare);
        let mut files: Vec<PathBuf> = rows.map(|row| row.file.clone()).collect();
        let left_out = files.len().saturating_sub(MAX_FILES);
        // Those without an audit are last in the list, and are what is known least of.
        let without = |file: &PathBuf| self.row_of(file).is_some_and(|row| row.whole().is_some());
        files.sort_by_key(without);
        files.truncate(MAX_FILES);
        match files.is_empty() {
            true => self.say("There is no file in the list that can be audited."),
            false => self.dialog = Some(Dialog::AuditAll(files, left_out)),
        }
    }

    /// Moves in the files of a job and opens one of them. Says whether the key did something.
    fn job_key(&mut self, code: KeyCode) -> bool {
        let Some(job) = self.job.as_mut().filter(|job| !job.parts.is_empty()) else {
            return false;
        };
        if let Some(by) = moved(code) {
            job.row = stepped(job.row, by, job.parts.len());
            return true;
        }
        if code != KeyCode::Enter {
            return false;
        }
        let part = &job.parts[job.row];
        if !matches!(part.part, Part::Done { .. }) {
            self.say("This file has no result of this audit yet.");
            return true;
        }
        let name = part.name.clone();
        let mut rows = self.listing.iter().flat_map(|listing| &listing.rows);
        if let Some(file) = rows
            .find(|row| row.name == name)
            .map(|row| row.file.clone())
        {
            self.open = Some(FileView::new(file));
            self.shows_job = false;
        }
        true
    }

    fn verify(&mut self) -> Vec<Action> {
        let Some(row) = self.target() else {
            return Vec::new();
        };
        let Some(known) = &row.known else {
            if row.is_bare {
                self.say("There is nothing in this file to change.");
                return Vec::new();
            }
            self.say("This file has no audit yet, so there is nothing to verify. Press a.");
            return Vec::new();
        };
        if known.count.missed() == 0 {
            self.say("Nothing was missed in this file, so there is nothing to verify.");
            return Vec::new();
        }
        let run = known.run.clone();
        self.job = Some(Job::new(Task::Verify, row.file, row.name, self.now));
        self.shows_job = true;
        vec![Action::Order(Order::Verify(run))]
    }

    fn ended(&mut self, ended: Ended) -> Vec<Action> {
        let now = self.now;
        let Some(job) = &mut self.job else {
            return Vec::new();
        };
        let file = job.file.clone();
        let mut opens = false;
        match ended {
            Ended::Stopped => job.end(Phase::Stopped, now),
            Ended::Failed(lines) => job.end(Phase::Failed(lines), now),
            Ended::Audited { run, says } => {
                opens = run.is_some();
                job.end(Phase::Done(says), now);
            }
            Ended::Triaged(says) => job.end(Phase::Done(says), now),
            Ended::Verified(report) => {
                opens = true;
                job.end(Phase::Done(verified(&report)), now);
                self.checked.insert(report.run.clone(), checked(&report));
            }
        }
        if let Some(code) = self.leaving {
            return vec![Action::Leave(code)];
        }
        if self.shows_job && opens && self.settings.is_none() {
            // The result is worth more than a full bar.
            self.shows_job = false;
            let is_open = self.open.as_ref().is_some_and(|open| open.file == file);
            if !is_open {
                self.open = Some(FileView::new(file));
            }
        }
        let said = match self.job.as_ref().map(|job| (&job.phase, job.name.as_str())) {
            Some((Phase::Done(says), _)) => Some((says.clone(), false)),
            Some((Phase::Failed(_), name)) if !self.shows_job => {
                let text = format!("The audit of {name} failed. Press p to see why.");
                Some((super::text::shown(text), true))
            }
            _ => None,
        };
        self.said = said.map(|(text, is_wrong)| Said { text, is_wrong });
        self.read_again()
    }

    /// The same file stays selected when it is still there.
    fn take(&mut self, listing: Listing) {
        let file = self.row().map(|row| row.file.clone());
        self.is_reading = false;
        self.listing = Some(listing);
        // The code and what is ignored can have changed, not only the runs.
        self.details.clear();
        if !self
            .folders()
            .iter()
            .any(|(folder, _)| *folder == self.files.folder)
        {
            self.files.folder = None;
        }
        let rows = self.rows();
        let same = file.and_then(|file| rows.iter().position(|row| row.file == file));
        self.files.row = same
            .unwrap_or(self.files.row)
            .min(rows.len().saturating_sub(1));
    }

    fn key(&mut self, key: KeyEvent) -> Vec<Action> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => self.leave(0),
                KeyCode::Char('z') => self.sleep(),
                _ if self.dialog.is_some() => self.dialog_key(key),
                _ => Vec::new(),
            };
        }
        if self.leaving.is_some() {
            return Vec::new();
        }
        if self.dialog.is_some() {
            return self.dialog_key(key);
        }
        if let Some(scrolled) = &mut self.help {
            match moved(key.code) {
                Some(by) => *scrolled = scrolled.saturating_add_signed(by),
                None => self.help = None,
            }
            return Vec::new();
        }
        if self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.typing.is_some())
        {
            return self.settings_key(key);
        }
        let is_list = self.open.is_none() && !self.shows_job && self.settings.is_none();
        if is_list && self.files.is_searching {
            self.search_key(key);
            return Vec::new();
        }
        match key.code {
            KeyCode::Char('q') => return self.quit(),
            KeyCode::Char('r') if self.settings.is_some() => {
                if self
                    .settings
                    .as_ref()
                    .is_some_and(SettingsView::has_changes)
                {
                    self.say("There are changes that are not written. Press z first to undo them.");
                } else {
                    self.say("The settings are read again.");
                    return vec![Action::Order(Order::ReadSettings)];
                }
            }
            _ if self.settings.is_some() => return self.settings_key(key),
            KeyCode::Char('s') => {
                self.settings = Some(SettingsView::default());
                self.shows_job = false;
                return vec![Action::Order(Order::ReadSettings)];
            }
            KeyCode::Char('a') => return self.audit(Wishes::default()),
            KeyCode::Char('v') => return self.verify(),
            KeyCode::Char('A') => self.ask_for_all(),
            KeyCode::Char('o') => {
                if let Some(row) = self.target() {
                    self.dialog = Some(Dialog::Options(row.name, Options::default()));
                }
            }
            KeyCode::Char('x') => return self.stop(),
            KeyCode::Char('p') if self.job.is_some() => self.shows_job = !self.shows_job,
            KeyCode::Char('p') => self.say("Nothing has run yet. Press a to audit a file."),
            KeyCode::Char('?') => self.help = Some(0),
            KeyCode::Char('t') => self.look = self.look.other_mode(),
            KeyCode::Char('r') => {
                self.say("Reading the files and their runs again.");
                return self.read_again();
            }
            _ if self.shows_job && self.job_key(key.code) => {}
            KeyCode::Esc | KeyCode::Enter if self.shows_job => self.shows_job = false,
            _ if self.shows_job => self.say_nothing_here(key),
            _ if self.open.is_some() => self.file_key(key),
            _ => self.files_key(key),
        }
        Vec::new()
    }

    fn dialog_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let Some(dialog) = &mut self.dialog else {
            return Vec::new();
        };
        let is_control = key.modifiers.contains(KeyModifiers::CONTROL);
        match dialog {
            Dialog::Ignore(asking) | Dialog::BringBack(asking) if asking.is_sent => Vec::new(),
            Dialog::Ignore(asking) => match key.code {
                KeyCode::Esc => {
                    self.dialog = None;
                    Vec::new()
                }
                KeyCode::Enter => {
                    let reason = asking.reason.text().trim().to_string();
                    if reason.is_empty() {
                        asking.error =
                            Some("It needs a reason, for whoever reads this later.".into());
                        return Vec::new();
                    }
                    vec![asking.send(Some(reason))]
                }
                _ => {
                    asking.error = None;
                    asking.reason.key(key);
                    Vec::new()
                }
            },
            Dialog::Options(_, options) => match key.code {
                KeyCode::Esc => {
                    self.dialog = None;
                    Vec::new()
                }
                KeyCode::Enter => match options.wishes() {
                    Some(wishes) => {
                        self.dialog = None;
                        self.audit(wishes)
                    }
                    None => Vec::new(),
                },
                _ => {
                    options.key(key);
                    Vec::new()
                }
            },
            _ if is_control => Vec::new(),
            Dialog::Unwritten { quits } if key.code == KeyCode::Char('y') => {
                let quits = *quits;
                self.dialog = None;
                self.settings = None;
                match quits {
                    true => self.quit(),
                    false => Vec::new(),
                }
            }
            Dialog::Write(draft) if key.code == KeyCode::Char('y') => {
                let draft = draft.clone();
                self.dialog = None;
                self.write(draft)
            }
            Dialog::BringBack(asking) if key.code == KeyCode::Char('y') => vec![asking.send(None)],
            Dialog::StopAndQuit if key.code == KeyCode::Char('y') => self.leave(0),
            Dialog::AuditAll(files, _) if key.code == KeyCode::Char('y') => {
                let files = std::mem::take(files);
                self.dialog = None;
                let name = super::text::shown(super::text::many(files.len(), "file"));
                self.job = Some(Job::new(Task::Several, PathBuf::new(), name, self.now));
                self.shows_job = true;
                vec![Action::Order(Order::AuditAll(files))]
            }
            _ => {
                if matches!(key.code, KeyCode::Char('n' | 'q') | KeyCode::Esc) {
                    self.dialog = None;
                }
                Vec::new()
            }
        }
    }

    /// Asks first when something would be lost.
    fn quit(&mut self) -> Vec<Action> {
        if self
            .settings
            .as_ref()
            .is_some_and(SettingsView::has_changes)
        {
            self.dialog = Some(Dialog::Unwritten { quits: true });
        } else if self.is_busy() {
            self.dialog = Some(Dialog::StopAndQuit);
        } else {
            return vec![Action::Leave(0)];
        }
        Vec::new()
    }

    fn write(&mut self, draft: Box<Draft>) -> Vec<Action> {
        if let Some(settings) = &mut self.settings {
            settings.is_sent = true;
        }
        vec![Action::Order(Order::Write(draft))]
    }

    fn written(
        &mut self,
        scope: Scope,
        result: Result<(Box<Draft>, Option<PathBuf>), Shown>,
    ) -> Vec<Action> {
        let result = result.map(|(draft, copy)| {
            let mut says = format!("{} is written.", draft.file.display());
            if let Some(copy) = copy {
                says += &format!(" The old one is kept as {}.", copy.display());
            }
            self.say(super::text::shown(says));
            *draft
        });
        let is_written = result.is_ok();
        match (&mut self.settings, result) {
            (Some(settings), result) => settings.written(scope, result),
            (None, Err(error)) => self.say_wrong(error),
            _ => {}
        }
        match is_written && scope == Scope::User {
            // What may run has changed for all that follows, and so may the list.
            true => {
                self.is_reading = true;
                vec![Action::Order(Order::Reload)]
            }
            false => Vec::new(),
        }
    }

    fn settings_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let Some(settings) = &mut self.settings else {
            return Vec::new();
        };
        match settings.key(key, moved(key.code)) {
            Asks::Nothing => {}
            Asks::Say(text) => self.say(text),
            Asks::Close if settings.has_changes() => {
                self.dialog = Some(Dialog::Unwritten { quits: false });
            }
            Asks::Close => self.settings = None,
            Asks::Write(draft) => self.dialog = Some(Dialog::Write(draft)),
        }
        Vec::new()
    }

    /// The changes that `i` or `u` is about: those that are chosen, or else the one here.
    fn chosen(&self, is_wanted: impl Fn(Kind) -> bool) -> Option<Asking> {
        let open = self.open.as_ref()?;
        let detail = self.open_detail()?;
        let run = self.row_of(&open.file)?.known.as_ref()?.run.clone();
        let mut changes: Vec<ChangeRow> = Vec::new();
        let mut reasons: Vec<Shown> = Vec::new();
        for (at, place) in detail
            .places
            .iter()
            .enumerate()
            .filter(|(_, p)| is_wanted(p.kind))
        {
            for (index, change) in place.changes.iter().enumerate() {
                let is_one = index == open.change || open.panel != FilePanel::Changes;
                let is_here = at == open.place && is_one;
                let is_chosen = match open.picked.is_empty() {
                    true => is_here,
                    false => open.picked.contains(&change.number),
                };
                if is_chosen {
                    changes.push(change.clone());
                    if place.kind == Kind::Ignored && !reasons.contains(&place.words[0]) {
                        reasons.push(place.words[0].clone());
                    }
                }
            }
        }
        (!changes.is_empty()).then(|| Asking {
            run,
            changes,
            reason: Field::default(),
            reasons,
            error: None,
            is_sent: false,
        })
    }

    fn pick(&mut self) {
        let numbers: Vec<u32> = match (self.place(), &self.open) {
            (Some(place), Some(open)) if place.kind <= Kind::Ignored => {
                let changes = place.changes.iter().enumerate();
                let here = changes
                    .filter(|(at, _)| open.panel != FilePanel::Changes || *at == open.change);
                here.map(|(_, change)| change.number).collect()
            }
            _ => return self.say("This cannot be chosen: there is no change here."),
        };
        let Some(open) = &mut self.open else {
            return;
        };
        if numbers.iter().all(|number| open.picked.contains(number)) {
            open.picked.retain(|number| !numbers.contains(number));
        } else {
            open.picked.extend(numbers);
        }
        let text = match open.picked.len() {
            0 => "No change is chosen.".to_string(),
            count => format!(
                "{} chosen. i ignores them, u brings them back, esc chooses none.",
                super::text::many(count, "change")
            ),
        };
        self.say(super::text::shown(text));
    }

    fn ignored(&mut self, result: Result<Shown, Shown>) -> Vec<Action> {
        match result {
            Ok(says) => {
                self.dialog = None;
                if let Some(open) = &mut self.open {
                    open.picked.clear();
                    open.change = 0;
                }
                self.say(says);
                // Its counts have changed, also when a list is being read just now.
                self.is_reading = false;
                self.read_again()
            }
            Err(error) => {
                match &mut self.dialog {
                    Some(Dialog::Ignore(asking) | Dialog::BringBack(asking)) => {
                        asking.is_sent = false;
                        asking.error = Some(error);
                    }
                    _ => self.say_wrong(error),
                }
                Vec::new()
            }
        }
    }

    fn search_key(&mut self, key: KeyEvent) {
        let files = &mut self.files;
        match key.code {
            KeyCode::Esc => {
                files.search = Field::default();
                files.is_searching = false;
            }
            KeyCode::Enter | KeyCode::Tab => files.is_searching = false,
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                return self.move_file(moved(key.code).unwrap_or(0));
            }
            _ => _ = files.search.key(key),
        }
        self.files.row = 0;
    }

    fn move_file(&mut self, by: isize) {
        self.files.row = stepped(self.files.row, by, self.rows().len());
    }

    fn move_folder(&mut self, by: isize) {
        let folders = self.folders();
        let at = folders
            .iter()
            .position(|(folder, _)| *folder == self.files.folder);
        let to = stepped(at.unwrap_or(0), by, folders.len());
        if let Some((folder, _)) = folders.into_iter().nth(to) {
            self.files.folder = folder;
            self.files.row = 0;
        }
    }

    fn files_key(&mut self, key: KeyEvent) {
        if let Some(by) = moved(key.code) {
            return match self.files.focus {
                FilesPanel::Folders => self.move_folder(by),
                FilesPanel::Table => self.move_file(by),
            };
        }
        match key.code {
            KeyCode::Char('/') => {
                self.files.is_searching = true;
                self.files.focus = FilesPanel::Table;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.files.focus = match self.files.focus {
                    FilesPanel::Folders => FilesPanel::Table,
                    FilesPanel::Table => FilesPanel::Folders,
                };
            }
            KeyCode::Esc => {
                self.files.search = Field::default();
                self.files.folder = None;
                self.files.row = 0;
            }
            KeyCode::Enter if self.files.focus == FilesPanel::Folders => {
                self.files.focus = FilesPanel::Table;
            }
            KeyCode::Enter => {
                self.open = self.row().map(|row| FileView::new(row.file.clone()));
            }
            _ => self.say_nothing_here(key),
        }
    }

    fn file_key(&mut self, key: KeyEvent) {
        let places = self.open_detail().map_or(0, |detail| detail.places.len());
        let changes = self.place().map_or(0, |place| place.changes.len());
        let Some(open) = &mut self.open else {
            return;
        };
        if let Some(by) = moved(key.code) {
            match open.panel {
                FilePanel::Places => {
                    open.place = stepped(open.place, by, places);
                    open.change = 0;
                    open.scrolled = 0;
                }
                FilePanel::Changes => {
                    open.change = stepped(open.change, by, changes);
                    open.scrolled = 0;
                }
                FilePanel::Code => {
                    open.scrolled = open.scrolled.saturating_add(by).clamp(-FAR, FAR)
                }
            }
            return;
        }
        match key.code {
            KeyCode::Esc if !open.picked.is_empty() => {
                open.picked.clear();
                self.say("No change is chosen.");
            }
            KeyCode::Esc => self.open = None,
            KeyCode::Char(' ') => self.pick(),
            KeyCode::Char('i') => match self.chosen(|kind| kind <= Kind::NotReached) {
                Some(asking) => self.dialog = Some(Dialog::Ignore(asking)),
                None => self.say("Only a change that survived or was not reached can be ignored."),
            },
            KeyCode::Char('u') => match self.chosen(|kind| kind == Kind::Ignored) {
                Some(asking) => self.dialog = Some(Dialog::BringBack(asking)),
                None => self.say("This is not ignored, so there is nothing to bring back."),
            },
            KeyCode::Tab | KeyCode::Enter => {
                open.panel = match open.panel {
                    FilePanel::Places => FilePanel::Changes,
                    FilePanel::Changes => FilePanel::Code,
                    FilePanel::Code => FilePanel::Places,
                };
            }
            KeyCode::BackTab => {
                open.panel = match open.panel {
                    FilePanel::Places => FilePanel::Code,
                    FilePanel::Changes => FilePanel::Places,
                    FilePanel::Code => FilePanel::Changes,
                };
            }
            _ => self.say_nothing_here(key),
        }
    }

    fn say_nothing_here(&mut self, key: KeyEvent) {
        if let KeyCode::Char(c) = key.code {
            let text = format!("{c} does nothing here. Press ? to see all keys.");
            self.say(super::text::shown(text));
        }
    }

    pub fn say(&mut self, text: impl Into<Shown>) {
        self.said = Some(Said {
            text: text.into(),
            is_wrong: false,
        });
    }
}

impl Asking {
    fn send(&mut self, reason: Option<String>) -> Action {
        self.is_sent = true;
        self.error = None;
        Action::Order(Order::Ignore {
            run: self.run.clone(),
            numbers: self.changes.iter().map(|change| change.number).collect(),
            reason,
        })
    }
}

impl State {
    fn say_wrong(&mut self, text: Shown) {
        self.said = Some(Said {
            text,
            is_wrong: true,
        });
    }
}

/// `at` moved in a list of this length, without leaving it.
fn stepped(at: usize, by: isize, length: usize) -> usize {
    at.saturating_add_signed(by).min(length.saturating_sub(1))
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
