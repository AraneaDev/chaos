//! What the app knows, and what a key or a message changes. Nothing here touches the terminal or a
//! file: what has to happen outside comes back as an `Action`.

use super::connect::{self, ConnectView, Setup};
use super::data::{ChangeRow, Detail, Fresh, Kind, Listing, Place, Row, weakest_first};
use super::input::Field;
use super::job::{
    Checked, Ended, FilePart, Job, News, Part, Phase, Task, Wishes, checked, verified,
};
use super::live::Heard;
use super::look::Look;
use super::options::Options;
use super::settings::{Asks, Read, SettingsView};
use super::text::Shown;
use super::work::Order;
use crate::config::edit::{Draft, Scope};
use crate::runs::RunId;
use crate::triage::MAX_FILES;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::cell::Cell;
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
    /// The files that have nothing to change.
    Bare(Vec<PathBuf>),
    /// Some files have been read again.
    Fresh(Fresh),
    /// A run has been read.
    Opened(RunId, Result<Detail, Shown>),
    /// Something has saved a run of a file that is not in the list.
    NewRuns,
    Progress {
        done: usize,
        total: usize,
    },
    /// The settings of the project and of the user.
    Settings(Box<[Read; 2]>),
    /// Where the copy of the old file is, when there is one, or why nothing was written.
    Written(Scope, Result<(Box<Draft>, Option<PathBuf>), Shown>),
    /// What `chaos check` says.
    Checked(Vec<Shown>),
    Setup(Setup),
    /// Of one of several files.
    News(News),
    /// Of the file that is audited now.
    Heard(Heard),
    /// What was asked with `Order::Ignore`: what to say of it and what to know besides, or why it
    /// did not work.
    Ignored(Result<(Shown, Vec<Shown>), Shown>),
    /// Nothing was written: these changes have reasons that were not on the screen.
    OtherReasons(Vec<(u32, Shown)>),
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

/// Which files show, by what is known of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Only {
    All,
    /// With a mistake that is missed or that no test runs, or a possible weak spot.
    Weak,
    /// Changed since its audit.
    Edited,
    NoAudit,
}

impl Only {
    const EACH: [Only; 4] = [Only::All, Only::Weak, Only::Edited, Only::NoAudit];

    fn has(self, row: &Row) -> bool {
        let known = row.known.as_ref();
        match self {
            Only::All => true,
            Only::Weak => known.is_some_and(|known| known.count.open() > 0),
            Only::Edited => known.is_some_and(|known| known.is_edited),
            Only::NoAudit => known.is_none() && row.off.is_none(),
        }
    }
}

/// Where the reader is in the list of files.
#[derive(Debug)]
pub struct FilesView {
    /// Only the files in this one.
    pub folder: Option<Shown>,
    pub only: Only,
    /// How many files showed when they were last drawn, which is how far a page goes.
    pub page: Cell<usize>,
    /// The first file that showed then.
    pub from: Cell<usize>,
    /// In the rows that show.
    pub row: usize,
    pub search: Field,
    pub is_searching: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilePanel {
    Places,
    Code,
    /// Only in a small terminal, where the panels take turns.
    Test,
}

/// An open file, and where the reader is in it.
#[derive(Debug)]
pub struct FileView {
    pub file: PathBuf,
    pub place: usize,
    /// In the changes of that place, when the keys are about one of them and not about all.
    pub change: Option<usize>,
    pub panel: FilePanel,
    /// How many lines the code is moved from where the place is.
    pub scrolled: isize,
    /// The numbers of the changes that `i` and `u` are about, when more than the one here. They
    /// are those of `run`.
    pub picked: BTreeSet<u32>,
    /// The run that was read last.
    run: Option<RunId>,
    /// The change to go to when the run has been read again.
    goal: Option<Goal>,
}

/// A change by what it is, because its number and its place in the list belong to one run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Goal {
    kind: Kind,
    line: u32,
    says: Shown,
    function: Shown,
    original: Shown,
    replacement: Shown,
}

impl Goal {
    fn of(place: &Place, change: &ChangeRow) -> Goal {
        Goal {
            kind: place.kind,
            line: place.line,
            says: place.says.clone(),
            function: place.function.clone(),
            original: change.original.clone(),
            replacement: change.replacement.clone(),
        }
    }

    /// The place and the change in it that are this one, or as near to it as there is.
    fn find(&self, places: &[Place]) -> Option<(usize, usize)> {
        let places = places.iter().enumerate();
        let changes = places.flat_map(|(at, place)| {
            let changes = place.changes.iter().enumerate();
            changes.map(move |(index, change)| (at, index, Goal::of(place, change)))
        });
        let same = changes.filter(|(_, _, goal)| {
            (
                &goal.says,
                &goal.function,
                &goal.original,
                &goal.replacement,
            ) == (
                &self.says,
                &self.function,
                &self.original,
                &self.replacement,
            )
        });
        same.min_by_key(|(_, _, goal)| (goal.line.abs_diff(self.line), goal.kind != self.kind))
            .map(|(at, index, _)| (at, index))
    }
}

impl FileView {
    fn new(file: PathBuf) -> FileView {
        FileView {
            file,
            place: 0,
            change: None,
            panel: FilePanel::Places,
            scrolled: 0,
            picked: BTreeSet::new(),
            run: None,
            goal: None,
        }
    }
}

/// What waits for an answer, on top of everything else.
#[derive(Debug)]
pub enum Dialog {
    /// Text to read, moved up by so many lines.
    Notes(&'static str, Vec<Shown>, usize),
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
    /// The reasons they are ignored for, by number.
    pub reasons: BTreeMap<u32, Shown>,
    /// The reasons that something else has written for some of them, by number.
    pub others: BTreeMap<u32, Shown>,
    /// Why it did not work.
    pub error: Option<Shown>,
    /// The file is being written.
    pub is_sent: bool,
    /// How many of the changes are above the first one that shows.
    pub scrolled: usize,
}

#[derive(Debug)]
pub struct State {
    pub look: Look,
    /// How wide and high the terminal is.
    pub size: (u16, u16),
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
    /// The same for connecting to clients.
    pub connect: Option<ConnectView>,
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
    /// What is being read then is older than what is known by now.
    is_stale: bool,
    /// The list is being read.
    is_reading: bool,
    /// It has to be read once more after that.
    reads_again: bool,
}

impl State {
    pub fn new(look: Look, place: Shown, now: u64) -> State {
        State {
            look,
            size: (120, 36),
            place,
            now,
            said: None,
            help: None,
            listing: None,
            files: FilesView {
                folder: None,
                only: Only::All,
                page: Cell::new(10),
                from: Cell::new(0),
                row: 0,
                search: Field::default(),
                is_searching: false,
            },
            open: None,
            settings: None,
            connect: None,
            job: None,
            shows_job: false,
            dialog: None,
            leaving: None,
            checked: BTreeMap::new(),
            details: BTreeMap::new(),
            asked: None,
            is_stale: false,
            is_reading: false,
            reads_again: false,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.job.as_ref().is_some_and(Job::is_busy)
    }

    /// Whether letters are text now, and no keys.
    pub fn is_typing(&self) -> bool {
        let settings = self.settings.as_ref();
        let connect = self.connect.as_ref();
        settings.is_some_and(|settings| settings.typing.is_some())
            || connect.is_some_and(ConnectView::is_typing)
            || self.files.is_searching && self.shows_files()
    }

    #[cfg(debug_assertions)]
    pub fn is_testing(&self) -> bool {
        let phase = self.job.as_ref().map(|job| &job.phase);
        matches!(phase, Some(Phase::Testing(_)))
    }

    /// What the last check said about a change of a run.
    pub fn checked(&self, run: &RunId, number: u32) -> Option<&Checked> {
        self.checked.get(&run.to_string())?.get(&number)
    }

    /// The files that show: those of the chosen folder and kind with the searched words in their
    /// name. The ones without code to test are only counted.
    pub fn rows(&self) -> Vec<&Row> {
        self.shown_rows().collect()
    }

    fn shown_rows(&self) -> impl Iterator<Item = &Row> {
        self.asked_for(self.files.only).filter(|row| !row.is_bare)
    }

    /// How many files would show if there were code to test in them.
    pub fn bare(&self) -> usize {
        let only = self.files.only;
        self.asked_for(only).filter(|row| row.is_bare).count()
    }

    fn asked_for(&self, only: Only) -> impl Iterator<Item = &Row> {
        let search = self.files.search.text().to_lowercase();
        let words: Vec<String> = search.split_whitespace().map(str::to_string).collect();
        let rows = self.listing.iter().flat_map(|listing| &listing.rows);
        rows.filter(move |row| {
            let is_here = (self.files.folder.as_ref()).is_none_or(|folder| *folder == row.folder);
            if !is_here || !only.has(row) {
                return false;
            }
            if words.is_empty() {
                return true;
            }
            let name = row.name.as_str().to_lowercase();
            words.iter().all(|word| name.contains(word))
        })
    }

    /// The selected file.
    pub fn row(&self) -> Option<&Row> {
        self.shown_rows().nth(self.files.row)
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
        for row in rows.filter(|row| !row.is_bare) {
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
            self.reads_again = true;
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
                if let (Some(connect), None) = (&mut self.connect, &self.dialog) {
                    connect.insert(&text);
                }
                if let Some(Dialog::Options(_, options)) = &mut self.dialog {
                    options.insert(&text);
                }
                let is_open = self.open.is_some()
                    || self.settings.is_some()
                    || self.connect.is_some()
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
                let is_early = listing.is_early;
                self.take(listing);
                if is_early {
                    return Vec::new();
                }
                self.is_reading = false;
                if (self.said.as_ref()).is_some_and(|said| said.text.as_str() == READING) {
                    self.said = None;
                }
                match std::mem::take(&mut self.reads_again) {
                    true => self.read_again(),
                    false => Vec::new(),
                }
            }
            Event::Bare(files) => {
                // The app has just started, and the first file is where to begin.
                let is_at_top = self.files.row == 0 && self.open.is_none();
                self.sorted_after(|rows| {
                    let files: BTreeSet<&PathBuf> = files.iter().collect();
                    for row in rows {
                        row.is_bare = row.known.is_none() && files.contains(&row.file);
                    }
                });
                if is_at_top {
                    self.files.row = 0;
                }
                Vec::new()
            }
            Event::Fresh(fresh) => {
                self.freshen(fresh);
                Vec::new()
            }
            Event::Opened(run, detail) => {
                self.asked = None;
                if !std::mem::take(&mut self.is_stale) {
                    self.opened(&run, detail);
                }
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
            Event::Checked(lines) => {
                if let Some(connect) = &mut self.connect {
                    connect.check = Some(lines);
                }
                Vec::new()
            }
            Event::Setup(setup) => {
                let is_end = matches!(setup, Setup::Ended(_));
                if let Some(connect) = &mut self.connect {
                    connect.hear(setup);
                }
                // It can have changed which folders may run.
                match is_end {
                    true => {
                        self.is_reading = true;
                        vec![Action::Order(Order::Reload)]
                    }
                    false => Vec::new(),
                }
            }
            Event::Ended(ended) => self.ended(ended),
            Event::News(news) => {
                let now = self.now;
                if let Some(job) = &mut self.job {
                    job.hear(news, now);
                }
                Vec::new()
            }
            Event::Heard(heard) => {
                if let Some(job) = &mut self.job {
                    job.listen(heard);
                }
                Vec::new()
            }
            Event::Ignored(result) => self.ignored(result),
            Event::OtherReasons(others) => {
                self.has_other_reasons(others);
                Vec::new()
            }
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
        let mut job = Job::new(Task::Audit, row.file.clone(), row.name.clone(), self.now);
        job.before = row.whole().and_then(|known| known.count.score());
        self.job = Some(job);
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
        let Some(job) = &mut self.job else {
            return false;
        };
        if job.parts.is_empty() {
            if let Some(live) = job.live.as_ref().filter(|_| job.is_busy()) {
                let by = moved(code);
                job.row = stepped(job.row, by.unwrap_or(0), live.found().len());
                return by.is_some();
            }
            // How far it can go is known where it is drawn.
            let by = moved(code).filter(|_| !job.is_busy());
            job.row = job.row.saturating_add_signed(by.unwrap_or(0));
            return by.is_some();
        }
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
            self.say("This file has no audit yet, so there is nothing to try again. Press a.");
            return Vec::new();
        };
        if known.count.open() == 0 {
            self.say("Every mistake in this file is caught, so there is nothing to try again.");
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
        let files = match job.parts.is_empty() {
            true => vec![file.clone()],
            false => self.files_named(self.job.iter().flat_map(|job| &job.parts)),
        };
        let Some(job) = &mut self.job else {
            return Vec::new();
        };
        let mut opens = false;
        match ended {
            Ended::Stopped => job.end(Phase::Stopped, now),
            Ended::Failed(lines) => job.end(Phase::Failed(lines), now),
            Ended::Audited { run, says, notes } => {
                opens = run.is_some();
                job.notes = notes;
                job.end(Phase::Done(says), now);
            }
            Ended::Triaged(says) => job.end(Phase::Done(says), now),
            Ended::Verified(report) => {
                opens = true;
                job.notes = report.notes.iter().map(super::text::shown).collect();
                job.end(Phase::Done(verified(&report)), now);
                self.checked.insert(report.run.clone(), checked(&report));
            }
        }
        if let Some(code) = self.leaving {
            return vec![Action::Leave(code)];
        }
        if self.shows_job && opens && self.settings.is_none() && self.connect.is_none() {
            // The result is worth more than a full bar.
            self.shows_job = false;
            let is_open = self.open.as_ref().is_some_and(|open| open.file == file);
            if !is_open {
                self.open = Some(FileView::new(file));
            }
        }
        let said = match self.job.as_ref().map(|job| (&job.phase, job.name.as_str())) {
            Some((Phase::Done(says), _)) => {
                let notes = self.job.as_ref().map_or(0, |job| job.notes.len());
                let more = match notes {
                    _ if self.shows_job => String::new(),
                    0 => String::new(),
                    _ => format!(" p shows {}.", super::text::many(notes, "note")),
                };
                Some((super::text::shown(says.as_str().to_string() + &more), false))
            }
            Some((Phase::Failed(_), name)) if !self.shows_job => {
                let text = format!("The audit of {name} failed. Press p to see why.");
                Some((super::text::shown(text), true))
            }
            _ => None,
        };
        self.said = said.map(|(text, is_wrong)| Said { text, is_wrong });
        vec![Action::Order(Order::Refresh(files))]
    }

    fn files_named<'a>(&self, parts: impl Iterator<Item = &'a FilePart>) -> Vec<PathBuf> {
        let rows = self.listing.iter().flat_map(|listing| &listing.rows);
        let by_name: BTreeMap<&str, &PathBuf> =
            rows.map(|row| (row.name.as_str(), &row.file)).collect();
        let files = parts.filter_map(|part| by_name.get(part.name.as_str()));
        files.map(|file| (*file).clone()).collect()
    }

    /// The runs that the list shows are about to change.
    fn before_new_runs(&mut self) {
        let goal = self.place().and_then(|place| {
            let at = self.open.as_ref()?.change.unwrap_or(0);
            let change = place.changes.get(at)?;
            Some(Goal::of(place, change))
        });
        let run = self.open_run();
        if let Some(open) = &mut self.open {
            open.goal = open.goal.take().or(goal);
            open.run = run.or(open.run.take());
        }
    }

    fn open_run(&self) -> Option<RunId> {
        let known = self.row_of(&self.open.as_ref()?.file)?.known.as_ref()?;
        Some(known.run.clone())
    }

    /// The numbers that were chosen mean something else in another run.
    fn after_new_runs(&mut self) {
        let run = self.open_run();
        let Some(open) = &mut self.open else {
            return;
        };
        if run.is_none() || open.run == run {
            return;
        }
        open.run = run;
        let count = open.picked.len();
        open.picked.clear();
        let still = match &self.dialog {
            Some(Dialog::Ignore(_)) => Some("enter still ignores"),
            Some(Dialog::BringBack(_)) => Some("y still brings back"),
            _ => None,
        };
        if let Some(still) = still {
            self.say_wrong(super::text::shown(format!(
                "This file has a new audit. {still} what the question names. Nothing else is chosen."
            )));
        } else if count > 0 {
            let mistakes = super::text::many(count, "mistake");
            self.say_wrong(super::text::shown(format!(
                "This file has a new audit. The {mistakes} you chose are not chosen any more."
            )));
        }
    }

    fn opened(&mut self, run: &RunId, detail: Result<Detail, Shown>) {
        let is_open = self.open_run().as_ref() == Some(run);
        if let (true, Some(open), Ok(detail)) = (is_open, &mut self.open, &detail)
            && let Some(goal) = open.goal.take()
        {
            let (place, change) = goal.find(&detail.places).unwrap_or_default();
            open.place = place;
            open.change = (change > 0).then_some(change);
            open.scrolled = 0;
        }
        // The code of each is kept, so not of all runs that were ever looked at.
        if self.details.len() >= KEPT {
            self.details.clear();
        }
        self.details.insert(run.to_string(), detail);
    }

    fn forget_details(&mut self) {
        self.is_stale = self.asked.is_some();
        self.details.clear();
    }

    /// Changes the rows, puts them in order, and stays on the same file.
    fn sorted_after(&mut self, change: impl FnOnce(&mut Vec<Row>)) {
        let file = self.row().map(|row| row.file.clone());
        if let Some(listing) = &mut self.listing {
            change(&mut listing.rows);
            weakest_first(&mut listing.rows);
        }
        self.select(file.as_deref());
    }

    fn select(&mut self, file: Option<&Path>) {
        let rows = self.rows();
        let same = file.and_then(|file| rows.iter().position(|row| row.file == file));
        self.files.row = same
            .unwrap_or(self.files.row)
            .min(rows.len().saturating_sub(1));
    }

    fn freshen(&mut self, fresh: Fresh) {
        self.before_new_runs();
        self.forget_details();
        let Fresh { rows, problems } = fresh;
        let mut rows: BTreeMap<PathBuf, _> = (rows.into_iter())
            .map(|(file, known, is_older)| (file, (known, is_older)))
            .collect();
        self.sorted_after(|old| {
            for row in old {
                if let Some((known, is_older)) = rows.remove(&row.file) {
                    row.is_bare &= known.is_none();
                    (row.known, row.is_older) = (known, is_older);
                }
            }
        });
        if let Some(listing) = &mut self.listing {
            // One that no file has any more is solved.
            let known = listing.rows.iter().filter_map(|row| row.known.as_ref());
            let still: Vec<&Shown> = known.filter_map(|known| known.problem.as_ref()).collect();
            listing.problems.retain(|problem| still.contains(&problem));
            for problem in problems {
                if !listing.problems.contains(&problem) {
                    listing.problems.push(problem);
                }
            }
        }
        self.after_new_runs();
    }

    /// The same file stays selected when it is still there.
    fn take(&mut self, listing: Listing) {
        self.before_new_runs();
        let was_early = self
            .listing
            .as_ref()
            .is_some_and(|listing| listing.is_early);
        // The first list is by name. The weakest file is where to start, not the first by name.
        let stays = !was_early || self.files.row > 0;
        let file = self.row().filter(|_| stays).map(|row| row.file.clone());
        self.listing = Some(listing);
        // The code and what is ignored can have changed, not only the runs.
        self.forget_details();
        if !self
            .folders()
            .iter()
            .any(|(folder, _)| *folder == self.files.folder)
        {
            self.files.folder = None;
        }
        self.select(file.as_deref());
        self.after_new_runs();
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
        if self.connect.as_ref().is_some_and(ConnectView::is_typing) {
            return self.connect_key(key);
        }
        let is_list = self.open.is_none()
            && !self.shows_job
            && self.settings.is_none()
            && self.connect.is_none();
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
            _ if self.connect.is_some() => return self.connect_key(key),
            KeyCode::Char('m') => {
                self.connect = Some(ConnectView::default());
                self.shows_job = false;
                return vec![Action::Order(Order::Check)];
            }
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
                self.say(READING);
                // The code or the tests can be others since those checks.
                self.checked.clear();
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
                KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                    asking.scroll(key.code);
                    Vec::new()
                }
                _ => {
                    asking.error = None;
                    asking.reason.key(key);
                    Vec::new()
                }
            },
            Dialog::BringBack(asking) if moved(key.code).is_some() => {
                asking.scroll(key.code);
                Vec::new()
            }
            Dialog::Notes(_, lines, scrolled) => {
                match moved(key.code) {
                    Some(by) => *scrolled = stepped(*scrolled, by, lines.len()),
                    None => self.dialog = None,
                }
                Vec::new()
            }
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
        } else if self.connect.as_ref().is_some_and(ConnectView::is_busy) {
            self.say("Setup is not done yet. Answer n to what is left, or press ctrl+c.");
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

    fn connect_key(&mut self, key: KeyEvent) -> Vec<Action> {
        let Some(connect) = &mut self.connect else {
            return Vec::new();
        };
        match connect.key(key, moved(key.code)) {
            connect::Asks::Nothing => {}
            connect::Asks::Say(text) => self.say(text),
            connect::Asks::Close if connect.is_busy() => {
                self.say("A step of setup runs. Wait for its end.")
            }
            connect::Asks::Close => self.connect = None,
            connect::Asks::Start => return vec![Action::Order(Order::Setup)],
            connect::Asks::Answer(answer) => return vec![Action::Order(Order::Answer(answer))],
        }
        Vec::new()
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
        let mut reasons: BTreeMap<u32, Shown> = BTreeMap::new();
        for (at, place) in detail
            .places
            .iter()
            .enumerate()
            .filter(|(_, p)| is_wanted(p.kind))
        {
            for (index, change) in place.changes.iter().enumerate() {
                let is_one = open.change.is_none_or(|change| change == index);
                let is_here = at == open.place && is_one;
                let is_chosen = match open.picked.is_empty() {
                    true => is_here,
                    false => open.picked.contains(&change.number),
                };
                if is_chosen {
                    changes.push(change.clone());
                    if place.kind == Kind::Ignored {
                        reasons.insert(change.number, place.words[0].clone());
                    }
                }
            }
        }
        (!changes.is_empty()).then(|| Asking {
            run,
            changes,
            reason: Field::default(),
            reasons,
            others: BTreeMap::new(),
            error: None,
            is_sent: false,
            scrolled: 0,
        })
    }

    /// The list of files is the whole screen.
    pub fn shows_files(&self) -> bool {
        let has_other = self.settings.is_some() || self.connect.is_some();
        self.open.is_none() && !self.shows_job && !has_other
    }

    /// The part of an open file that the keys are for. In a large terminal the test always shows.
    pub fn panel(&self) -> FilePanel {
        let panel = (self.open.as_ref()).map_or(FilePanel::Places, |open| open.panel);
        match panel == FilePanel::Test && super::view::has_room(self.size) {
            true => FilePanel::Places,
            false => panel,
        }
    }

    fn pick(&mut self) {
        let run = self.open_run();
        let numbers: Vec<u32> = match (self.place(), &self.open) {
            (Some(place), Some(open)) if place.kind <= Kind::Ignored => {
                let changes = place.changes.iter().enumerate();
                let here = changes.filter(|(at, _)| open.change.is_none_or(|change| change == *at));
                here.map(|(_, change)| change.number).collect()
            }
            _ => return self.say("This cannot be chosen: there is no mistake here."),
        };
        let Some(open) = &mut self.open else {
            return;
        };
        open.run = run;
        if numbers.iter().all(|number| open.picked.contains(number)) {
            open.picked.retain(|number| !numbers.contains(number));
        } else {
            open.picked.extend(numbers);
        }
        let text = match open.picked.len() {
            0 => "No mistake is chosen.".to_string(),
            count => format!(
                "{} chosen. i ignores them, u brings them back, esc chooses none.",
                super::text::many(count, "mistake")
            ),
        };
        self.say(super::text::shown(text));
    }

    fn ignored(&mut self, result: Result<(Shown, Vec<Shown>), Shown>) -> Vec<Action> {
        match result {
            Ok((says, notes)) => {
                let asking = match self.dialog.take() {
                    Some(Dialog::Ignore(asking) | Dialog::BringBack(asking)) => Some(asking),
                    _ => None,
                };
                // The numbers are those of the run it was asked for.
                let is_same = |asking: &Asking| Some(&asking.run) == self.open_run().as_ref();
                let next = asking
                    .filter(is_same)
                    .and_then(|asking| self.next_after(&asking));
                self.say(says);
                if !notes.is_empty() {
                    self.dialog = Some(Dialog::Notes("NOTES", notes, 0));
                }
                let Some(open) = &mut self.open else {
                    return Vec::new();
                };
                open.picked.clear();
                open.goal = next;
                // Its counts have changed.
                vec![Action::Order(Order::Refresh(vec![open.file.clone()]))]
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

    /// A reason that somebody wrote is shown before it goes.
    fn has_other_reasons(&mut self, others: Vec<(u32, Shown)>) {
        let text = match &self.dialog {
            Some(Dialog::BringBack(_)) => {
                "Another reason was written by now, see above. y brings it back and takes that reason away, n keeps it."
            }
            _ => {
                "This is ignored already, for the reason above. enter puts yours in its place, esc keeps that one."
            }
        };
        if let Some(Dialog::Ignore(asking) | Dialog::BringBack(asking)) = &mut self.dialog {
            asking.is_sent = false;
            asking.error = Some(text.into());
            asking.others.extend(others);
            let has_other = |change: &ChangeRow| asking.others.contains_key(&change.number);
            asking.scrolled = asking.changes.iter().position(has_other).unwrap_or(0);
        }
    }

    /// Where the reader goes on once these have gone to another list: the first change after the
    /// cursor that stays, or else the last one before it, or any other.
    fn next_after(&self, asking: &Asking) -> Option<Goal> {
        let open = self.open.as_ref()?;
        let places = &self.open_detail()?.places;
        let goes = |change: &ChangeRow| asking.changes.iter().any(|c| c.number == change.number);
        let is_missed = |place: &Place| place.kind <= Kind::NotReached;
        let here = places.get(open.place)?;
        let is_like =
            |place: &Place| place.kind == here.kind || is_missed(place) && is_missed(here);
        let stays = |place: &&Place| is_like(place) && !place.changes.iter().all(goes);
        let after = places[open.place..].iter().find(stays);
        let before = || places[..open.place].iter().rev().find(stays);
        let other = || {
            let mut places = places.iter();
            places.find(|place| !place.changes.is_empty() && !place.changes.iter().all(goes))
        };
        let place = after.or_else(before).or_else(other)?;
        let change = place.changes.iter().find(|change| !goes(change))?;
        Some(Goal::of(place, change))
    }

    fn search_key(&mut self, key: KeyEvent) {
        let files = &mut self.files;
        match key.code {
            KeyCode::Esc => {
                files.search = Field::default();
                files.is_searching = false;
            }
            KeyCode::Enter | KeyCode::Tab => {
                // To the list, and to the file that is selected there.
                files.is_searching = false;
                return;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                return self.move_file(key.code);
            }
            _ => _ = files.search.key(key),
        }
        self.files.row = 0;
    }

    /// A page is what shows.
    fn move_file(&mut self, code: KeyCode) {
        let page = isize::try_from(self.files.page.get().max(1)).unwrap_or(1);
        let by = match code {
            KeyCode::PageUp => -page,
            KeyCode::PageDown => page,
            _ => moved(code).unwrap_or(0),
        };
        if matches!(code, KeyCode::PageUp | KeyCode::PageDown) {
            // The whole list moves, and the cursor stays on its row of the screen.
            let from = &self.files.from;
            from.set(from.get().saturating_add_signed(by));
        }
        self.files.row = stepped(self.files.row, by, self.shown_rows().count());
    }

    /// Shows only the files of the next kind that has some here, and after the last one all.
    fn next_kind(&mut self) {
        let at = Only::EACH.iter().position(|only| *only == self.files.only);
        let after = Only::EACH.iter().cycle().skip(at.unwrap_or(0) + 1);
        let has_some =
            |only: &&Only| **only == Only::All || self.asked_for(**only).any(|row| !row.is_bare);
        let next = *after
            .take(Only::EACH.len())
            .find(has_some)
            .unwrap_or(&Only::All);
        if next == self.files.only {
            return self.say("There is nothing to filter here.");
        }
        self.files.only = next;
        self.files.row = 0;
    }

    /// Shows only the files of the next folder, and after the last one all of them.
    fn next_folder(&mut self, by: isize) {
        let folders = self.folders();
        let at = folders
            .iter()
            .position(|(folder, _)| *folder == self.files.folder);
        let to = (at.unwrap_or(0) + folders.len()).saturating_add_signed(by) % folders.len();
        if let Some((folder, _)) = folders.into_iter().nth(to) {
            self.files.folder = folder;
            self.files.row = 0;
        }
    }

    fn files_key(&mut self, key: KeyEvent) {
        if moved(key.code).is_some() {
            return self.move_file(key.code);
        }
        match key.code {
            KeyCode::Char('n') => {
                let listing = self.listing.iter();
                let notes = listing.flat_map(|l| l.problems.iter().chain(&l.notes));
                let notes: Vec<Shown> = notes.cloned().collect();
                match notes.is_empty() {
                    true => self.say("There are no notes about these files."),
                    false => self.dialog = Some(Dialog::Notes("NOTES", notes, 0)),
                }
            }
            KeyCode::Char('/') => {
                self.files.is_searching = true;
            }
            KeyCode::Char('f') => self.next_kind(),
            KeyCode::Tab => self.next_folder(1),
            KeyCode::BackTab => self.next_folder(-1),
            KeyCode::Esc => {
                self.files.search = Field::default();
                self.files.folder = None;
                self.files.only = Only::All;
                self.files.row = 0;
            }
            KeyCode::Enter => {
                self.open = self.row().map(|row| FileView::new(row.file.clone()));
            }
            _ => self.say_nothing_here(key),
        }
    }

    /// Whether the open file has a run that is read at this moment, as after something else has
    /// changed what is ignored.
    fn is_being_read(&self) -> bool {
        let run = self.open_run();
        run.is_some_and(|run| self.detail(&run).is_none())
    }

    fn file_key(&mut self, key: KeyEvent) {
        // There is nothing to move in or to choose from, and the cursor has to stay where it was.
        let needs_places = moved(key.code).is_some()
            || matches!(
                key.code,
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ' | 'i' | 'u')
            );
        if needs_places && self.is_being_read() {
            self.say(STILL_READING);
            return;
        }
        let places = self.open_detail().map_or(0, |detail| detail.places.len());
        let changes = self.place().map_or(0, |place| place.changes.len());
        let panel = self.panel();
        let has_room = super::view::has_room(self.size);
        let Some(open) = &mut self.open else {
            return;
        };
        // Whatever the reader does now is newer than where the cursor had to go.
        if let Some(by) = moved(key.code) {
            open.goal = None;
            match panel {
                FilePanel::Places => {
                    open.place = stepped(open.place, by, places);
                    open.change = None;
                    open.scrolled = 0;
                }
                FilePanel::Code | FilePanel::Test => {
                    open.scrolled = open.scrolled.saturating_add(by).clamp(-FAR, FAR)
                }
            }
            return;
        }
        match key.code {
            KeyCode::Left | KeyCode::Right if changes > 1 => {
                let by = if key.code == KeyCode::Left { -1 } else { 1 };
                open.goal = None;
                open.change = Some(stepped(open.change.unwrap_or(0), by, changes));
                open.scrolled = 0;
            }
            KeyCode::Left | KeyCode::Right => self.say("There is only one mistake here."),
            KeyCode::Esc if !open.picked.is_empty() => {
                open.picked.clear();
                self.say("No mistake is chosen.");
            }
            KeyCode::Esc if open.change.is_some() => open.change = None,
            KeyCode::Esc if panel != FilePanel::Places => open.panel = FilePanel::Places,
            KeyCode::Esc => self.open = None,
            KeyCode::Char(' ') => self.pick(),
            KeyCode::Char('i') => match self.chosen(|kind| kind <= Kind::NotReached) {
                Some(asking) => self.dialog = Some(Dialog::Ignore(asking)),
                None => self.say("Only a mistake that was missed or not run can be ignored."),
            },
            KeyCode::Char('u') => match self.chosen(|kind| kind == Kind::Ignored) {
                Some(asking) => self.dialog = Some(Dialog::BringBack(asking)),
                None => self.say("This is not ignored, so there is nothing to bring back."),
            },
            KeyCode::Tab | KeyCode::Enter | KeyCode::BackTab => {
                let is_back = key.code == KeyCode::BackTab;
                open.scrolled = 0;
                open.panel = match (panel, is_back) {
                    (FilePanel::Places, false) | (FilePanel::Test, true) => FilePanel::Code,
                    (FilePanel::Places, true) | (FilePanel::Code, false) if !has_room => {
                        FilePanel::Test
                    }
                    (FilePanel::Places, true) => FilePanel::Code,
                    _ => FilePanel::Places,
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
    fn scroll(&mut self, code: KeyCode) {
        let by = moved(code).unwrap_or(0);
        // The reasons take rows too. How many is known where they are drawn.
        let reasons = self.reasons.values().chain(self.others.values());
        let rows = reasons.map(|reason| 1 + reason.width() / 20);
        let rows = self.changes.len() + usize::from(rows.sum::<u16>());
        self.scrolled = stepped(self.scrolled, by, rows);
    }

    fn send(&mut self, reason: Option<String>) -> Action {
        self.is_sent = true;
        self.error = None;
        Action::Order(Order::Ignore {
            run: self.run.clone(),
            numbers: self.changes.iter().map(|change| change.number).collect(),
            reason,
            seen: (self.reasons.iter().chain(&self.others))
                .map(|(number, reason)| (*number, reason.clone()))
                .collect(),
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
/// How many runs are kept as they were read.
const KEPT: usize = 16;
const STILL_READING: &str = "This audit is still being read. Press it again in a moment.";
const READING: &str = "Reading the files and their runs again.";

#[cfg(test)]
mod tests;
