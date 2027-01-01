//! The work beside the screen. One thread with one runtime for as long as the app lives, because
//! on Linux the tests end with the thread that started them.

use super::connect::Setup;
use super::data::{Bare, Listing, Memory, read_detail, read_fresh, read_listing};
use super::job::{Ended, News, Wishes};
use super::live::Heard;
use super::state::Event;
use super::text::{Shown, many, shown};
use crate::audit::{AuditError, AuditRequest, audit_told};
use crate::cli::user_with_host;
use crate::config::UserSettings;
use crate::config::edit::{Draft, Scope};
use crate::host::HostCheck;
use crate::ignored::{IgnoreReport, IgnoredError, ignore_seen};
use crate::listen::{self, Listen};
use crate::mcp::panic_message;
use crate::mutant::Outcome;
use crate::project::Language;
use crate::report::Report;
use crate::runs::{self, RunId};
use crate::schedule::{Failure, Progress};
use crate::setup::{self, Answers, Ask, SetupOptions};
use crate::triage::{
    MAX_FILES, TIME_LIMIT, TriageEvent, TriageProgress, TriageReport, TriageRequest, triage_told,
};
use crate::verify::verify;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

/// What the screen asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Order {
    /// The files of the folder with their newest runs.
    Read,
    /// What the runs say of these files, after something was done with them.
    Refresh(Vec<PathBuf>),
    Open(RunId),
    Audit(PathBuf, Wishes),
    AuditAll(Vec<PathBuf>),
    Verify(RunId),
    /// Ignores changes of a run for this reason. Without one it brings them back.
    Ignore {
        run: RunId,
        numbers: Vec<u32>,
        reason: Option<String>,
        /// The reasons that were on the screen, each with its change. Another one is not taken away.
        seen: Vec<(u32, Shown)>,
    },
    ReadSettings,
    Write(Box<Draft>),
    /// The settings of the user, and then the files.
    Reload,
    /// What `chaos check` says of this machine.
    Check,
    /// What `chaos setup` does.
    Setup,
    /// To the question that setup asks now. Nothing is a no.
    Answer(Option<String>),
    /// The job, which cleans up before it says that it has ended.
    Stop,
}

pub struct Work {
    /// Both are there until the end.
    orders: Option<UnboundedSender<Order>>,
    thread: Option<JoinHandle<()>>,
}

/// How often to look whether something else, such as an agent, has saved a run.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// What every order needs.
struct Shop {
    folder: PathBuf,
    user: Arc<UserSettings>,
    /// Why the settings of the user cannot be read. Until they can, nothing is read or tested.
    refused: Option<String>,
    events: Sender<Event>,
    /// Ends the reading that is still going on when the app ends.
    end: CancellationToken,
    /// Held while the list is read and told, so that what is told last was read last.
    memory: Arc<Mutex<Memory>>,
    bare: Arc<Mutex<Bare>>,
}

/// What a panic leaves is only read again.
fn hold<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Passes on what an audit tells. The channel has no limit, so a slow or stuck screen never holds up
/// the audit.
struct Teller(Sender<Event>);

impl Teller {
    fn tell(&self, event: Event) {
        // Without a screen there is nobody to tell.
        let _ = self.0.send(event);
    }

    fn heard(&self, heard: Heard) {
        self.tell(Event::Heard(heard));
    }
}

impl Listen for Teller {
    fn progress(&self, Progress { done, total }: Progress) {
        self.tell(Event::Progress { done, total });
    }

    fn begin(&self, begun: &listen::Begun<'_>) {
        self.heard(Heard::Begins(Box::new(begun.into())));
    }

    fn start_over(&self) {
        self.heard(Heard::StartsOver);
    }

    fn outcome(&self, id: u32, outcome: &Outcome) {
        self.heard(Heard::Outcome(id, outcome.into()));
    }

    fn unreached(&self, ids: &[u32]) {
        self.heard(Heard::Unreached(ids.to_vec()));
    }

    fn trying(&self, id: u32) {
        self.heard(Heard::Trying(id));
    }
}

/// The job of this moment, or the last one.
struct Running {
    stop: CancellationToken,
    end: tokio::task::JoinHandle<()>,
}

/// A setup that runs, and where its answers go.
struct Connecting {
    answers: Sender<Option<String>>,
    end: tokio::task::JoinHandle<()>,
}

/// Asks what setup asks on the screen, and waits for the answer.
struct FromScreen {
    events: Sender<Event>,
    answers: std::sync::mpsc::Receiver<Option<String>>,
}

impl Ask for FromScreen {
    fn yes(&mut self, question: &str) -> bool {
        let asked = self
            .events
            .send(Event::Setup(Setup::AsksYes(question.to_string())));
        asked.is_ok() && self.answers.recv().is_ok_and(|answer| answer.is_some())
    }

    fn line(&mut self, prompt: &str) -> Option<String> {
        self.events
            .send(Event::Setup(Setup::AsksLine(prompt.to_string())))
            .ok()?;
        self.answers.recv().ok()?
    }
}

/// Sends what setup prints to the screen, a line at a time.
struct ToScreen {
    events: Sender<Event>,
    line: Vec<u8>,
}

impl Write for ToScreen {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.line.extend(bytes);
        if let Some(end) = self.line.iter().rposition(|byte| *byte == b'\n') {
            let lines: Vec<u8> = self.line.drain(..=end).collect();
            let text = String::from_utf8_lossy(&lines).into_owned();
            let _ = self.events.send(Event::Setup(Setup::Says(text)));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.line.is_empty() {
            let text = String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned();
            let _ = self.events.send(Event::Setup(Setup::Says(text)));
        }
        Ok(())
    }
}

/// For as long as the settings of the user cannot be read.
fn nothing_allowed() -> UserSettings {
    UserSettings {
        allowed_folders: Vec::new(),
        allow_project_commands: false,
        languages_off: vec![
            Language::Python,
            Language::TypeScript,
            Language::Php,
            Language::Rust,
        ],
        host: HostCheck::default(),
    }
}

/// An error that says no more than that it was stopped, as was asked.
fn is_only_stopped(error: &AuditError) -> bool {
    match error {
        AuditError::Failed(Failure::Cancelled) => true,
        AuditError::Noted { error, .. } => is_only_stopped(error),
        _ => false,
    }
}

fn lines(text: &str) -> Vec<Shown> {
    text.lines().map(shown).collect()
}

fn audited(report: &Report) -> Ended {
    let mut says = match report.score {
        _ if report.mutants == 0 => "This file has no code to test.".to_string(),
        None => "Audited, but nothing has a result. The notes say why.".to_string(),
        Some(score) => format!(
            "Audited: score {score}, {} missed, {} in code that no test runs.",
            report.survived, report.not_reached
        ),
    };
    if report.possible > 0 {
        let spots = many(report.possible, "possible weak spot");
        says += &format!(" Not finished: {spots}, with tests to repair first.");
    }
    if report.stopped_at_time_limit {
        says += " The time was up before all mistakes were tried.";
    }
    let has_run = report.run.is_some();
    if !has_run && report.mutants > 0 {
        says += " It is not saved, so the list keeps what it had.";
    }
    if let Some(folder) = &report.sandbox_left_behind {
        says =
            format!("The copy could not be deleted and is still at {folder}. Delete it by hand.");
    }
    Ended::Audited {
        run: report.run.as_ref().and_then(|run| run.parse().ok()),
        says: shown(says),
        // The run has them too, and shows them with its places.
        notes: match has_run {
            true => Vec::new(),
            false => report.notes.iter().map(shown).collect(),
        },
    }
}

fn tell_of_several(teller: &Teller, event: &TriageEvent<'_>) {
    let news = match event {
        TriageEvent::Begun(begun) => return teller.begin(begun),
        TriageEvent::StartsOver => return teller.start_over(),
        TriageEvent::Outcome(id, outcome) => return teller.outcome(*id, outcome),
        TriageEvent::Unreached(ids) => return teller.unreached(ids),
        TriageEvent::Trying(id) => return teller.trying(*id),
        TriageEvent::Chosen(files) => News::Chosen(
            files
                .iter()
                .map(|(name, count)| (shown(name), *count))
                .collect(),
        ),
        TriageEvent::Started(name) => News::Started(shown(name)),
        TriageEvent::Audited(row) => News::Audited {
            name: shown(&row.file),
            score: row.score,
            missed: row.survived + row.not_reached + row.possible.unwrap_or(0),
            possible: row.possible.unwrap_or(0),
            worst: row.worst.as_ref().map(|worst| {
                let to = worst.replacements.first().cloned();
                (worst.line, worst.mutator, to.unwrap_or_default())
            }),
        },
        TriageEvent::NothingToChange(name) => News::Nothing(shown(name)),
        TriageEvent::Failed { file, reason } => News::Failed(shown(file), shown(reason)),
    };
    teller.tell(Event::News(news));
}

fn triaged(report: &TriageReport) -> Shown {
    let mut says = format!("Audited {}.", many(report.files.len(), "file"));
    let failed: usize = report.failed.iter().map(|failed| failed.files.len()).sum();
    if failed > 0 {
        says += &format!(" {} could not be audited.", many(failed, "file"));
    }
    if !report.not_run.is_empty() {
        let why = report
            .not_run_reason
            .as_deref()
            .unwrap_or("it stopped early");
        says += &format!(" {} not run: {why}.", many(report.not_run.len(), "file"));
    }
    if let Some(error) = &report.error {
        says += &format!(" {error}");
    }
    shown(says)
}

fn ignored(report: &IgnoreReport) -> (Shown, Vec<Shown>) {
    let mistakes = many(report.changes.len(), "mistake");
    let what = match report.removed {
        true => format!("Brought back {mistakes}. .chaos/ignored.json is written."),
        false => format!("Ignored {mistakes}, in .chaos/ignored.json."),
    };
    (shown(what), report.notes.iter().map(shown).collect())
}

impl Work {
    pub fn start(
        folder: PathBuf,
        user: Result<UserSettings, String>,
        events: Sender<Event>,
    ) -> Result<Work, String> {
        let (orders, inbox) = unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("cannot start the runtime: {error}"))?;
        let (user, refused) = match user {
            Ok(user) => (user, None),
            Err(error) => (nothing_allowed(), Some(error)),
        };
        let shop = Shop {
            folder,
            user: Arc::new(user),
            refused,
            events,
            end: CancellationToken::new(),
            memory: Arc::default(),
            bare: Arc::default(),
        };
        let (ready, is_ready) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("work".into())
            .spawn(move || {
                runtime.block_on(shop.run(inbox, ready));
                // Reading that still goes on must not hold up the end.
                runtime.shutdown_background();
            })
            .map_err(|error| format!("cannot start the work: {error}"))?;
        // From here on a signal ends the app in order, so only now it can take the terminal.
        let _ = is_ready.recv();
        Ok(Work {
            orders: Some(orders),
            thread: Some(thread),
        })
    }

    pub fn send(&self, order: Order) {
        // Only without the thread, and then the app is about to end.
        let _ = self.orders.as_ref().map(|orders| orders.send(order));
    }
}

/// Waits until everything has ended, also when the screen panics.
impl Drop for Work {
    fn drop(&mut self) {
        self.orders = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shop {
    /// Until the screen drops its end.
    async fn run(mut self, mut inbox: UnboundedReceiver<Order>, ready: Sender<()>) {
        self.listen();
        drop(ready);
        let mut job: Option<Running> = None;
        let mut connecting: Option<Connecting> = None;
        let mut look = tokio::time::interval(LOOK_EVERY);
        let mut seen = runs::changed_at();
        let (mut was_gone, mut is_stuck) = (false, false);
        loop {
            let order = tokio::select! {
                order = inbox.recv() => order,
                _ = look.tick() => {
                    // The screen leaves at once when its terminal goes. When it is still here the
                    // next time, it hangs in a read, and everything has to end without it.
                    let is_gone = super::term::wait(Duration::ZERO).is_err();
                    if is_gone && was_gone {
                        is_stuck = true;
                        break;
                    }
                    was_gone = is_gone;
                    let now = runs::changed_at();
                    let is_new = now != std::mem::replace(&mut seen, now);
                    self.look(is_new);
                    continue;
                }
            };
            match order {
                None => break,
                Some(Order::Ignore {
                    run,
                    numbers,
                    reason,
                    seen,
                }) => {
                    let lost =
                        Err("This stopped unexpectedly. Press r to see what was written.".into());
                    self.read(Event::Ignored(lost), move |user| {
                        let is_seen = |at: u32, reason: &str| seen.contains(&(at, shown(reason)));
                        match ignore_seen(&run, &numbers, reason.as_deref(), &is_seen, user) {
                            Ok(report) => Event::Ignored(Ok(ignored(&report))),
                            Err(AuditError::Ignored(IgnoredError::OtherReasons(others))) => {
                                let others = others.iter();
                                let others = others.map(|(at, reason)| (*at, shown(reason)));
                                Event::OtherReasons(others.collect())
                            }
                            Err(error) => Event::Ignored(Err(shown(error.to_string()))),
                        }
                    });
                }
                Some(Order::ReadSettings) => {
                    let folder = self.folder.clone();
                    let lost = || Err("Reading this file stopped unexpectedly.".into());
                    self.read(Event::Settings(Box::new([lost(), lost()])), move |_| {
                        let read = |scope| Draft::read(scope, &folder).map_err(shown);
                        Event::Settings(Box::new([read(Scope::Project), read(Scope::User)]))
                    });
                }
                Some(Order::Write(mut draft)) => {
                    let bare = Arc::clone(&self.bare);
                    let scope = draft.scope;
                    let lost = Err("Writing this file stopped unexpectedly.".into());
                    self.read(Event::Written(scope, lost), move |_| {
                        let result = draft.write().map_err(shown);
                        hold(&bare).forget();
                        Event::Written(scope, result.map(|copy| (draft, copy)))
                    });
                }
                Some(Order::Read) if self.refused.is_none() => self.list(),
                Some(Order::Read | Order::Reload) => {
                    // An audit that runs keeps the settings it began with.
                    match tokio::task::spawn_blocking(user_with_host).await {
                        Ok(Ok(user)) => (self.user, self.refused) = (Arc::new(user), None),
                        Ok(Err(error)) if self.refused.is_some() => self.refused = Some(error),
                        _ => {}
                    }
                    match &self.refused {
                        None => self.list(),
                        Some(error) => {
                            let _ = self.events.send(Event::Listed(Listing {
                                error: Some(shown(error)),
                                is_refused: true,
                                ..Listing::default()
                            }));
                        }
                    }
                }
                Some(Order::Check) => {
                    let lost = vec!["The check stopped unexpectedly.".into()];
                    // As it is now, and not as it was at the start.
                    self.read(Event::Checked(lost), move |_| {
                        Event::Checked(match user_with_host() {
                            Ok(user) => lines(&user.host.text()),
                            Err(error) => lines(&error),
                        })
                    });
                }
                Some(Order::Setup) if connecting.as_ref().is_some_and(|c| !c.end.is_finished()) => {
                }
                Some(Order::Setup) => connecting = Some(self.set_up()),
                Some(Order::Answer(answer)) => {
                    if let Some(connecting) = &connecting {
                        let _ = connecting.answers.send(answer);
                    }
                }
                Some(Order::Stop) => {
                    if let Some(job) = &job {
                        job.stop.cancel();
                    }
                }
                Some(Order::Audit(file, wishes)) => {
                    let request = AuditRequest {
                        file,
                        lines: None,
                        diff_base: wishes.diff_base,
                        strings: wishes.strings,
                        // The list of the app has them all.
                        max_survivors: None,
                        time_limit: wishes.time_limit.map(Duration::from_secs),
                        fresh: wishes.fresh,
                    };
                    self.work(&mut job, |user, stop, teller| async move {
                        audit_told(request, &user, stop, teller)
                            .await
                            .map(|report| audited(&report))
                    });
                }
                Some(Order::AuditAll(files)) => {
                    let request = TriageRequest {
                        paths: files,
                        diff_base: None,
                        max_files: MAX_FILES,
                        time_limit: TIME_LIMIT,
                        strings: None,
                        fresh: false,
                    };
                    self.work(&mut job, |user, stop, teller| async move {
                        let progress = |at: TriageProgress| {
                            let (done, total) = (at.done, at.total);
                            teller.progress(Progress { done, total });
                        };
                        let tell = |event: TriageEvent<'_>| tell_of_several(&teller, &event);
                        let cancelled = stop.clone();
                        let report = triage_told(request, &user, stop, progress, tell).await?;
                        Ok(match cancelled.is_cancelled() {
                            true => Ended::Stopped,
                            false => Ended::Triaged(triaged(&report)),
                        })
                    });
                }
                Some(Order::Verify(run)) => self.work(&mut job, |user, stop, teller| async move {
                    let progress = |at: Progress| teller.progress(at);
                    let report = verify(&run, None, &user, stop, progress).await?;
                    Ok(Ended::Verified(Box::new(report)))
                }),
                Some(Order::Refresh(files)) => self.refresh(Some(files)),
                Some(Order::Open(run)) => {
                    let lost = Err("Reading this run stopped unexpectedly.".into());
                    self.read(Event::Opened(run.clone(), lost), move |user| {
                        let detail = read_detail(&run, user);
                        Event::Opened(run, detail)
                    });
                }
            }
        }
        self.end.cancel();
        // Without answers all that is left is a no, so this only waits for the step that runs.
        if let Some(Connecting { answers, end }) = connecting {
            drop(answers);
            let _ = end.await;
        }
        // The tests stop and the copy goes before the app does.
        if let Some(job) = job {
            job.stop.cancel();
            let _ = job.end.await;
        }
        if is_stuck {
            std::process::exit(1);
        }
    }

    /// Starts a job. It runs in a task of its own, so a panic ends the job and not the app. There
    /// is one at a time: the screen does not ask for a second one, and here it would wait.
    fn work<F>(
        &self,
        job: &mut Option<Running>,
        start: impl FnOnce(Arc<UserSettings>, CancellationToken, Teller) -> F,
    ) where
        F: Future<Output = Result<Ended, AuditError>> + Send + 'static,
    {
        let stop = CancellationToken::new();
        let teller = Teller(self.events.clone());
        let task = start(Arc::clone(&self.user), stop.clone(), teller);
        let before = job.take().map(|job| job.end);
        let (events, stopped) = (self.events.clone(), stop.clone());
        let end = tokio::spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            let ended = match tokio::spawn(task).await {
                Ok(Ok(ended)) => ended,
                Ok(Err(error)) if stopped.is_cancelled() && is_only_stopped(&error) => {
                    Ended::Stopped
                }
                Ok(Err(error)) => Ended::Failed(lines(&error.to_string())),
                Err(error) => {
                    let error = panic_message(error);
                    Ended::Failed(lines(&format!("The audit stopped unexpectedly: {error}")))
                }
            };
            let _ = events.send(Event::Ended(ended));
        });
        *job = Some(Running { stop, end });
    }

    /// Setup, which asks its questions on the screen.
    fn set_up(&self) -> Connecting {
        let (answers, inbox) = std::sync::mpsc::channel();
        let events = self.events.clone();
        let mut ask = FromScreen {
            events: events.clone(),
            answers: inbox,
        };
        let mut out = ToScreen {
            events: events.clone(),
            line: Vec::new(),
        };
        let setting_up = tokio::task::spawn_blocking(move || {
            let context = setup::Context::of_this_process()?;
            let options = SetupOptions { code_folder: None };
            let result = setup::setup(&context, &options, &mut Answers::Ask(&mut ask), &mut out);
            let _ = out.flush();
            // What was left is in the text.
            result.map(|_| ())
        });
        let end = tokio::spawn(async move {
            let result = setting_up.await.unwrap_or_else(|error| {
                Err(format!(
                    "Setup stopped unexpectedly: {}",
                    panic_message(error)
                ))
            });
            let _ = events.send(Event::Setup(Setup::Ended(result)));
        });
        Connecting { answers, end }
    }

    /// The files first, then what their runs say, and at last which have nothing to change.
    fn list(&self) {
        let (folder, end) = (self.folder.clone(), self.end.clone());
        let (memory, events) = (Arc::clone(&self.memory), self.events.clone());
        let bare = Arc::clone(&self.bare);
        let lost = Listing {
            error: Some("Reading this folder stopped unexpectedly.".into()),
            ..Listing::default()
        };
        self.read(Event::Listed(lost), move |user| {
            let mut memory = hold(&memory);
            let early = |listing| _ = events.send(Event::Listed(listing));
            let listing = read_listing(&folder, user, &end, &mut memory, early);
            let _ = events.send(Event::Listed(listing));
            let files = memory.without_a_run();
            drop(memory);
            Event::Bare(hold(&bare).among(files.into_iter(), &end))
        });
    }

    /// Reads the runs of these files again, or without files those of every file that has a new one.
    fn refresh(&self, files: Option<Vec<PathBuf>>) {
        self.read_fresh_if(files, |_| true);
    }

    /// Reads what something else has saved or ignored since the last look.
    fn look(&self, has_new_runs: bool) {
        self.read_fresh_if(None, move |memory| {
            has_new_runs || memory.has_other_ignored()
        });
    }

    fn read_fresh_if(
        &self,
        files: Option<Vec<PathBuf>>,
        is_wanted: impl FnOnce(&Memory) -> bool + Send + 'static,
    ) {
        let folder = self.folder.clone();
        let (memory, events) = (Arc::clone(&self.memory), self.events.clone());
        tokio::task::spawn_blocking(move || {
            let mut memory = hold(&memory);
            if !is_wanted(&memory) {
                return;
            }
            let event = match read_fresh(&folder, files.as_deref(), &mut memory) {
                Some(fresh) if fresh.rows.is_empty() => return,
                Some(fresh) => Event::Fresh(fresh),
                None => Event::NewRuns,
            };
            let _ = events.send(event);
        });
    }

    /// Reads beside everything else, and always gives an answer: `lost` after a panic.
    fn read(&self, lost: Event, work: impl FnOnce(&UserSettings) -> Event + Send + 'static) {
        let (user, events) = (Arc::clone(&self.user), self.events.clone());
        let reading = tokio::task::spawn_blocking(move || work(&user));
        tokio::spawn(async move {
            // Without the screen nobody waits for it.
            let _ = events.send(reading.await.unwrap_or(lost));
        });
    }

    /// Signals end or stop the app the same way as the keys do. A listener that cannot be made
    /// leaves the signal as it was.
    fn listen(&self) {
        let leave = [
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::hangup(),
        ];
        let sleep = SignalKind::from_raw(libc::SIGTSTP);
        for kind in leave.into_iter().chain([sleep]) {
            let Ok(mut signals) = signal(kind) else {
                continue;
            };
            let events = self.events.clone();
            tokio::spawn(async move {
                while signals.recv().await.is_some() {
                    let event = if kind == sleep {
                        Event::Sleep
                    } else {
                        Event::Leave
                    };
                    if events.send(event).is_err() {
                        return;
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_that_is_stuck_or_gone_never_holds_up_the_audit() {
        let (events, inbox) = std::sync::mpsc::channel();
        let teller = Teller(events);
        for id in 0..50_000 {
            teller.trying(id);
            teller.outcome(id, &Outcome::NotReached);
        }
        assert_eq!(inbox.try_iter().count(), 100_000);
        drop(inbox);
        teller.outcome(1, &Outcome::TimedOut);
        teller.progress(Progress { done: 1, total: 1 });
    }
}
