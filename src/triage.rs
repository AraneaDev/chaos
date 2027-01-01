//! Several files of a project in one go, so that a person or an agent sees where the tests are
//! weakest. Each file gets the same `audit` as on its own, one after another, and its own saved
//! run. What is here: which files, in which order, how the time is shared, and the table.

use crate::audit::{AuditError, AuditRequest, FROM_RUN, audit_with, blocking, list, remove_builds};
use crate::changed::{ChangedError, changed_files, checked_base};
use crate::config::{Settings, UserSettings, load_settings};
use crate::ignored::{FILE, load_ignored};
use crate::limits::Machine;
use crate::listen::{Begun, Listen};
use crate::mutant::Outcome;
use crate::project::{Language, Locator, SetupError, allowed_folder, git, language_off};
use crate::report::{
    PossibleWeakSpot, ProgressText, Report, Shown, Survivor, copy_is_left, failing, name,
    next_step, score_of, score_text,
};
use crate::rust::build::BuildFolders;
use crate::rust::is_never_audited;
use crate::sandbox::Rules;
use crate::schedule::{Failure, ONE_AT_A_TIME, Progress};
use crate::skips::SkippedTests;
use schemars::JsonSchema;
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// At most this many files, unless the request says otherwise.
pub const MAX_FILES: usize = 25;
/// The time for the whole triage, unless the request says otherwise: an hour.
pub const TIME_LIMIT: Duration = Duration::from_secs(3600);

/// What to triage. `paths` are files and folders; with `diff_base` only the files below them
/// that changed since then, each audited on its changed lines. Without paths, the folder Chaos
/// runs in.
#[derive(Debug, Clone)]
pub struct TriageRequest {
    pub paths: Vec<PathBuf>,
    pub diff_base: Option<String>,
    pub max_files: usize,
    /// For the whole triage, from its start.
    pub time_limit: Duration,
    pub strings: Option<bool>,
    /// Test everything again, also what an earlier audit of the same code and tests measured.
    pub fresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TriageReport {
    /// One for each file that was audited, weakest first: lowest score with the possible weak spots as
    /// missed, then most missed, then most possible weak spots. Those without a score come last, unless they have such spots.
    pub files: Vec<TriageRow>,
    /// The files that could not be audited, each reason once with its files.
    pub failed: Vec<FailedFile>,
    /// Files that were chosen and not audited, because the time was up or the triage was
    /// stopped.
    pub not_run: Vec<String>,
    /// Files that were not chosen because there were more than `max_files`. Those with the most
    /// mutants were chosen.
    pub left_out: Vec<String>,
    pub max_files: usize,
    /// Files without any change to test.
    pub nothing_to_change: usize,
    /// The whole triage, from the start.
    pub seconds: u64,
    /// Some file was not audited, or not to its end.
    pub partial: bool,
    /// Set when only what changed since this commit was audited, as it was given.
    pub diff_base: Option<String>,
    /// Why the files in `not_run` were not run.
    pub not_run_reason: Option<String>,
    /// An error that concerns the whole project and stopped the triage after the files above.
    /// The command then ends with exit code 1, and the tool answers with an error.
    pub error: Option<String>,
    /// What you should know, such as what was skipped, or entries of `.chaos/ignored.json` for
    /// files that are gone.
    pub notes: Vec<String>,
}

impl Shown for TriageReport {
    fn notes(&self) -> &[String] {
        &self.notes
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn text(&self) -> String {
        TriageReport::text(self)
    }
}

impl TriageReport {
    /// The table for a person or an agent. Every number in it is in the structured output too.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Triage, weakest first: {} audited in {}s",
            files(self.files.len()),
            self.seconds
        );
        self.table(&mut out);
        if !self.failed.is_empty() {
            out.push_str("\nCould not be audited:\n");
            for failed in &self.failed {
                let reason = failed.reason.replace('\n', "\n    ");
                let _ = writeln!(out, "  {}: {reason}", failed.files.join(", "));
            }
        }
        let mut after = String::new();
        if let Some(base) = &self.diff_base {
            let _ = writeln!(
                after,
                "Only the files and lines changed since {base} were audited."
            );
        }
        if self.nothing_to_change > 0 {
            let (have, file) = if self.nothing_to_change == 1 {
                ("has", "file")
            } else {
                ("have", "files")
            };
            let _ = writeln!(
                after,
                "{} {file} {have} nothing to test.",
                self.nothing_to_change
            );
        }
        if !self.left_out.is_empty() {
            let more = self.left_out.len();
            let file = if more == 1 { "file" } else { "files" };
            let _ = writeln!(
                after,
                "{more} more {file} not audited: at most {} are, those with the most mutants. Raise it with --max-files or, over MCP, maxFiles, or name a narrower folder.",
                self.max_files
            );
        }
        if !self.not_run.is_empty() {
            let why = self.not_run_reason.as_deref().unwrap_or(STOPPED);
            let _ = write!(
                after,
                "Partial: not audited, as {why}: {}.",
                self.not_run.join(", ")
            );
            if why == TIME_UP {
                after.push_str(" Each file needs at least 10 seconds. Raise the limit with --time-limit or, over MCP, timeLimit.");
            }
            after.push('\n');
        } else if self.partial {
            after.push_str(
                "Partial: an audit stopped before all its results were in, as its row says.\n",
            );
        }
        for note in &self.notes {
            let _ = writeln!(after, "{note}");
        }
        if let Some(error) = &self.error {
            let _ = writeln!(
                after,
                "Stopped by an error that concerns the whole project: {error}"
            );
        }
        if self.files.is_empty() && self.failed.is_empty() && self.not_run.is_empty() {
            match &self.diff_base {
                Some(base) => {
                    let _ = writeln!(after, "No source file with changes to test since {base}.");
                }
                None => after.push_str("No source file with changes to test.\n"),
            }
        }
        if !after.is_empty() {
            out.push('\n');
            out.push_str(&after);
        }
        let first = (self.files.iter())
            .find(|row| row.survived + row.not_reached + row.possible.unwrap_or(0) > 0)
            .and_then(|row| row.run.as_ref().map(|run| (row, run)));
        if let Some((row, run)) = first {
            let _ = writeln!(
                out,
                "\nEverything about {}: chaos audit {}. After {}: verify {run}",
                row.file,
                row.file,
                next_step(row.possible.unwrap_or(0))
            );
        }
        out
    }

    fn table(&self, out: &mut String) {
        if self.files.is_empty() {
            return;
        }
        let scores: Vec<String> = (self.files.iter())
            .map(|row| score_text(row.score, row.possible.unwrap_or(0)))
            .collect();
        let width = |f: &dyn Fn(&TriageRow) -> usize| self.files.iter().map(f).max().unwrap_or(0);
        let w_file = width(&|row| row.file.chars().count());
        let w_score = scores.iter().map(String::len).max().unwrap_or(0);
        let digits = |n: usize| n.to_string().len();
        let w_mutants = width(&|row| digits(row.mutants));
        let w_survived = width(&|row| digits(row.survived));
        let w_unreached = width(&|row| digits(row.not_reached));
        for (row, score) in self.files.iter().zip(&scores) {
            let _ = write!(
                out,
                "{:<w_file$}   {score:<w_score$}   {:>w_mutants$} mutants   {:>w_survived$} survived   {:>w_unreached$} not reached",
                row.file, row.mutants, row.survived, row.not_reached
            );
            if row.ignored > 0 {
                let _ = write!(out, "   {} ignored", row.ignored);
            }
            if row.not_measured > 0 {
                let _ = write!(out, "   {} not measured", row.not_measured);
            }
            if row.reused > 0 {
                let _ = write!(out, "   {} reused", row.reused);
            }
            if let Some(run) = &row.run {
                let _ = write!(out, "   run {run}");
            }
            if row.partial {
                out.push_str("   partial");
            }
            out.push('\n');
            if let Some(worst) = &row.worst {
                let first = worst.replacements.first();
                let first = first.map_or_else(String::new, |first| worst.shown_change(first));
                let _ = writeln!(
                    out,
                    "{:w_file$}   worst: line {}  {}   {}   {}  ->  {first}",
                    "",
                    worst.line,
                    worst.function,
                    name(worst.mutator),
                    worst.shown()
                );
                if let Some(unused) = worst.unused_line(row.run.is_some()) {
                    let _ = writeln!(out, "{:w_file$}          {unused}", "");
                }
            }
            if let Some(worst) = &row.worst_possible {
                let _ = writeln!(
                    out,
                    "{:w_file$}   worst possible: line {}  {}   {}   {}  ->  {}\n{:w_file$}          {}",
                    "",
                    worst.line,
                    worst.function,
                    name(worst.mutator),
                    worst.original,
                    worst.replacement,
                    "",
                    worst.why
                );
            }
        }
    }
}

/// `1 file` or `3 files`.
fn files(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

/// One audited file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TriageRow {
    /// Relative to the folder Chaos runs in, when it lies below it.
    pub file: String,
    /// The run of its audit, for `verify` and `ignore`. Absent when it could not be saved, and
    /// then a note says why.
    pub run: Option<String>,
    /// Absent when nothing could be scored.
    pub score: Option<u8>,
    /// The score when all possible weak spots are missed, for the order.
    #[serde(skip)]
    pub lowest_score: Option<u8>,
    /// Only there with possible weak spots: the score says nothing about those, so the work on this
    /// file is not finished, whatever the score is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_note: Option<String>,
    /// Possible weak spots: changes that no test that works notices, while a test that was left out
    /// could. They do not count in the score. Absent when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub possible: Option<usize>,
    /// The worst of them, with the tests to repair. An audit of the file gives them all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_possible: Option<PossibleWeakSpot>,
    pub mutants: usize,
    pub survived: usize,
    pub not_reached: usize,
    pub ignored: usize,
    /// Changes about which the tests could not say anything. They do not count for the score.
    pub not_measured: usize,
    /// Results that an earlier audit of the same code and tests measured.
    pub reused: usize,
    /// The audit stopped before every result was in.
    pub partial: bool,
    /// How many tests were skipped that can have cost this file something, as one of the notes says
    /// for all files together. Absent when that is not so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_tests: Option<usize>,
    /// The worst place with survivors.
    pub worst: Option<Survivor>,
}

/// Files that could not be audited for the same reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct FailedFile {
    pub reason: String,
    pub files: Vec<String>,
}

/// How far the whole triage is. `done` and `total` count the mutants of every chosen file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriageProgress {
    /// Counts from 1.
    pub file: usize,
    pub files: usize,
    pub done: usize,
    pub total: usize,
}

impl ProgressText for TriageProgress {
    fn done(&self) -> usize {
        self.done
    }

    fn total(&self) -> usize {
        self.total
    }

    fn text(&self) -> String {
        format!(
            "file {} of {}, {} of {} mutants done",
            self.file, self.files, self.done, self.total
        )
    }

    /// One more for each file started, so that the start of the next file is a step too.
    fn value(&self) -> usize {
        self.done + self.file.saturating_sub(1)
    }

    fn limit(&self) -> usize {
        self.total + self.files.saturating_sub(1)
    }
}

/// The most files to audit, as the command line and the MCP tool both take it.
pub fn max_files(count: usize) -> Result<usize, String> {
    if count == 0 {
        return Err("the number of files must be 1 or more, not 0".to_string());
    }
    Ok(count)
}

/// What a triage tells while it runs, next to its progress. Files are named as in the report.
#[derive(Debug)]
pub enum TriageEvent<'a> {
    /// The files that will be audited, in this order, each with its number of mutants.
    Chosen(&'a [(String, usize)]),
    Started(&'a str),
    /// What the audit of the started file finds, as it goes. The same calls as `Listen` has.
    Begun(&'a Begun<'a>),
    StartsOver,
    Outcome(u32, &'a Outcome),
    Unreached(&'a [u32]),
    Trying(u32),
    Audited(&'a TriageRow),
    NothingToChange(&'a str),
    /// Also for a file that is not among the chosen ones, as its code could not be read.
    Failed {
        file: &'a str,
        reason: &'a str,
    },
}

pub async fn triage(
    request: TriageRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(TriageProgress) + Sync,
) -> Result<TriageReport, AuditError> {
    triage_told(request, user, stop, progress, |_| {}).await
}

/// `triage` for who wants to know of each file when it is done.
pub async fn triage_told(
    request: TriageRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(TriageProgress) + Sync,
    tell: impl Fn(TriageEvent<'_>) + Sync,
) -> Result<TriageReport, AuditError> {
    let builds = Arc::new(BuildFolders::default());
    let report = triage_with(request, user, stop, progress, tell, &builds).await;
    remove_builds(builds).await?;
    report
}

async fn triage_with(
    request: TriageRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(TriageProgress) + Sync,
    tell: impl Fn(TriageEvent<'_>) + Sync,
    builds: &Arc<BuildFolders>,
) -> Result<TriageReport, AuditError> {
    let began = Instant::now();
    if request.paths.is_empty() && request.diff_base.is_none() {
        return Err(AuditError::Triage(
            "give the files and folders to triage, a diff base, or both (`paths` and `diffBase` over MCP)".to_string(),
        ));
    }
    max_files(request.max_files).map_err(AuditError::Triage)?;
    if let Some(base) = &request.diff_base {
        checked_base(base)?;
    }
    let paths = if request.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        request.paths.clone()
    };
    let here = std::env::current_dir()
        .ok()
        .and_then(|d| d.canonicalize().ok());
    let shown = move |file: &Path| match here.as_deref().and_then(|h| file.strip_prefix(h).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => file.display().to_string(),
    };

    let found = blocking({
        let (paths, base, user) = (paths.clone(), request.diff_base.clone(), user.clone());
        let stop = stop.clone();
        move || sources(&paths, base.as_deref(), &user, &stop)
    })
    .await??;
    let Found {
        planned,
        failed,
        whole,
        notes: found_notes,
        left_out: _,
        stopped: found_stopped,
        not_reached,
    } = found;
    let mut failures: Vec<Failed> = (failed.iter())
        .map(|(error, file)| Failed::new(error, shown(file), None))
        .collect();

    // Counted the way an audit finds them, with nothing copied or run.
    let mut counted = Vec::new();
    let mut nothing_to_change = 0;
    let mut by_name = HashMap::new();
    let mut not_counted: Vec<String> = not_reached.iter().map(|file| shown(file)).collect();
    for planned in planned {
        if stop.is_cancelled() {
            not_counted.push(shown(&planned.file));
            continue;
        }
        let ask = file_request(&request, &planned.file, None);
        let owned = user.clone();
        let name = shown(&planned.file);
        match blocking(move || list(&ask, &owned)).await? {
            Ok(listing) if listing.mutants.is_empty() => nothing_to_change += 1,
            Ok(listing) => {
                counted.push((name.clone(), listing.mutants.len()));
                by_name.insert(name, planned);
            }
            Err(error) if is_about_the_project(&error) => return Err(error),
            Err(error) => failures.push(Failed::new(&error, name, None)),
        }
    }
    let counts: HashMap<String, usize> = counted.iter().cloned().collect();
    let (chosen, left_out) = most_mutants_first(counted, request.max_files);
    let planned_counts: Vec<usize> = chosen.iter().map(|name| counts[name]).collect();
    let with_counts: Vec<(String, usize)> = chosen
        .iter()
        .cloned()
        .zip(planned_counts.iter().copied())
        .collect();
    tell(TriageEvent::Chosen(&with_counts));
    for Failed { file, reason, .. } in &failures {
        tell(TriageEvent::Failed { file, reason });
    }
    let tell_failed = |file: &str, error: &AuditError| {
        tell(TriageEvent::Failed {
            file,
            reason: &reason_of(error),
        });
    };
    let tracker = Tracker::new(&planned_counts, &progress);

    // One at a time: one copy of a project and its tests at once is what the machine carries.
    let mut rows = Vec::new();
    let mut not_run = not_counted;
    let mut notes = found_notes;
    let mut stopped = found_stopped || stop.is_cancelled();
    let mut not_run_reason = stopped.then(|| STOPPED.to_string());
    let mut error = None;
    let mut repeated = Repeated::new();
    let mut skipped = Vec::new();
    // The Rust packages that do not build, also without a change, with what cargo said.
    let mut not_built: HashMap<PathBuf, AuditError> = HashMap::new();
    for (index, name) in chosen.iter().enumerate() {
        let package = package_of(&by_name[name].file);
        if !stop.is_cancelled()
            && let Some(fault) = package.as_ref().and_then(|package| not_built.get(package))
        {
            // Another file of it would only wait for the same errors.
            tracker.start(index);
            failures.push(Failed::new(fault, name.clone(), None));
            tell_failed(name, fault);
            continue;
        }
        let left = request.time_limit.saturating_sub(began.elapsed());
        let planned = &by_name[name];
        let shares = shares(&planned.file, chosen.len() - index, builds);
        let limit = share(left, shares, planned.limit);
        let why = match limit {
            _ if stop.is_cancelled() => Some(STOPPED),
            None => Some(TIME_UP),
            Some(_) => None,
        };
        if let Some(why) = why {
            stopped |= stop.is_cancelled();
            not_run_reason = Some(why.to_string());
            not_run.extend(chosen[index..].iter().cloned());
            break;
        }
        let limit = limit.unwrap_or(left);
        tracker.start(index);
        tell(TriageEvent::Started(name));
        let ask = file_request(&request, &planned.file, Some(limit));
        let listen = OneFile {
            tracker: &tracker,
            tell: &tell,
        };
        match audit_with(ask, user, stop.clone(), listen, builds, &Machine::now).await {
            Ok(report) if report.mutants == 0 => {
                nothing_to_change += 1;
                tell(TriageEvent::NothingToChange(name));
            }
            Ok(report) => {
                take_notes(&mut notes, &mut repeated, &report, name);
                skipped.extend((report.skipped.clone()).map(|tests| (name.clone(), tests)));
                let row = row_of(name, &report);
                tell(TriageEvent::Audited(&row));
                rows.push(row);
            }
            Err(error) if stop.is_cancelled() => {
                if let Some(folder) = copy_left(&error) {
                    notes.push(copy_is_left(&folder.display().to_string()));
                }
                stopped = true;
                not_run_reason = Some(STOPPED.to_string());
                not_run.extend(chosen[index..].iter().cloned());
                break;
            }
            // Before any file there is nothing to show, so it is the error alone.
            Err(fault) if is_about_the_project(&fault) && index == 0 => return Err(fault),
            Err(fault) if is_about_the_project(&fault) => {
                error = Some(fault.to_string());
                not_run_reason = Some(FAULT.to_string());
                not_run.extend(chosen[index..].iter().cloned());
                break;
            }
            Err(fault) => {
                tell_failed(name, &fault);
                failures.push(Failed::new(&fault, name.clone(), package.as_deref()));
                if does_not_build(&fault)
                    && let Some(package) = package
                {
                    not_built.insert(package, fault);
                }
            }
        }
    }
    if not_run.is_empty() {
        tracker.finish();
    }

    // Only a triage of a whole project, with every file of it, says that a file is gone.
    if request.diff_base.is_none() && left_out.is_empty() && !stopped && error.is_none() {
        for root in whole {
            let shown_root = shown(&root);
            let ignored = blocking(move || load_ignored(&root).map(|i| (root, i))).await?;
            let (root, ignored) = ignored?;
            let mut gone: BTreeMap<&str, usize> = BTreeMap::new();
            for entry in ignored.entries() {
                if fs::symlink_metadata(root.join(&entry.file)).is_err() {
                    *gone.entry(entry.file.as_str()).or_default() += 1;
                }
            }
            for (file, count) in gone {
                let (entries, are, they) = if count == 1 {
                    ("entry", "is", "It stays")
                } else {
                    ("entries", "are", "They stay")
                };
                notes.push(format!(
                    "{count} {entries} in {FILE} of {shown_root} {are} for {file}, which no longer exists. {they} there until you remove {}.",
                    if count == 1 { "it" } else { "them" }
                ));
            }
        }
    }

    notes.extend(told_by_runs(repeated));
    notes.extend(SkippedTests::told_of_files(skipped));
    let failed = told_once(failures);
    let all_failed = rows.is_empty() && not_run.is_empty() && nothing_to_change == 0;
    if all_failed && !failed.is_empty() && error.is_none() {
        let each: Vec<String> = (failed.iter())
            .map(|f| format!("{}: {}", f.files.join(", "), f.reason))
            .collect();
        return Err(AuditError::Triage(format!(
            "No file could be audited.\n{}",
            each.join("\n")
        )));
    }
    weakest_first(&mut rows);
    not_run.sort();
    let partial =
        stopped || error.is_some() || !not_run.is_empty() || rows.iter().any(|row| row.partial);
    Ok(TriageReport {
        files: rows,
        failed,
        not_run,
        left_out,
        max_files: request.max_files,
        nothing_to_change,
        seconds: began.elapsed().as_secs(),
        partial,
        diff_base: request.diff_base,
        not_run_reason,
        error,
        notes,
    })
}

/// Why files were not run.
const STOPPED: &str = "the triage was stopped";
const TIME_UP: &str = "the time was up";
const FAULT: &str = "an error that concerns the whole project stopped the triage";

fn row_of(name: &str, report: &Report) -> TriageRow {
    TriageRow {
        file: name.to_string(),
        run: report.run.clone(),
        score: report.score,
        lowest_score: score_of(
            (report.killed + report.timed_out) as u64,
            (report.survived + report.not_reached + report.possible) as u64,
        ),
        score_note: report.score_note.clone(),
        possible: (report.possible > 0).then_some(report.possible),
        worst_possible: report.possible_weak_spots.first().cloned(),
        mutants: report.mutants,
        survived: report.survived,
        not_reached: report.not_reached,
        ignored: report.not_scored.ignored,
        not_measured: report.not_scored.not_measured,
        reused: report.reused,
        partial: report.partial,
        skipped_tests: report.skipped.as_ref().map(SkippedTests::count),
        worst: report.survivors.first().cloned(),
    }
}

/// What the audit of a file had to say that the row does not. What is about this file alone begins
/// with its name. The same note about the project from several files is told once. What an earlier run
/// has said goes to `repeated`. What was skipped is told of all files together, so not here.
fn take_notes(notes: &mut Vec<String>, repeated: &mut Repeated, report: &Report, name: &str) {
    let mut add = |note: String| {
        if !notes.contains(&note) {
            notes.push(note);
        }
    };
    let of_skipped = report.skipped.as_ref().map(|skipped| &skipped.note);
    for note in &report.notes {
        if Some(note) == of_skipped {
            continue;
        }
        if let Some((run, said)) = said_by_a_run(note) {
            let (files, runs) = repeated.entry(said.to_string()).or_default();
            files.insert(name.to_string());
            runs.insert(run.to_string());
            continue;
        }
        add(match report.notes_of_file.contains(note) {
            true => format!("{name}: {note}"),
            false => note.clone(),
        });
    }
    if !report.failing_tests.is_empty() {
        add(failing(&report.failing_tests));
    }
    // No row shows it, and it is the same for every file but those of Rust.
    if report.fewer_workers_reason.as_deref() == Some(ONE_AT_A_TIME) {
        add(format!(
            "`workers` is only used for Rust files. In the others, {ONE_AT_A_TIME}."
        ));
    }
    if let Some(path) = &report.sandbox_left_behind {
        add(copy_is_left(path));
    }
    let outdated = report.outdated_ignored.len();
    if outdated > 0 {
        let (entries, match_) = if outdated == 1 {
            ("entry", "matches")
        } else {
            ("entries", "match")
        };
        add(format!(
            "{outdated} {entries} in {FILE} for {name} {match_} nothing in it any more."
        ));
    }
}

/// What earlier runs have said, with the files that use their results and the runs.
type Repeated = BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)>;

/// The run and its words, of a note that an audit repeats from an earlier run.
fn said_by_a_run(note: &str) -> Option<(&str, &str)> {
    note.strip_prefix(FROM_RUN)?.split_once(": ")
}

/// The same words from several runs once, with all of the files and the runs.
fn told_by_runs(repeated: Repeated) -> impl Iterator<Item = String> {
    let list = |all: BTreeSet<String>| Vec::from_iter(all).join(", ");
    repeated.into_iter().map(move |(said, (files, runs))| {
        let from = match runs.len() {
            1 => FROM_RUN,
            _ => "From runs ",
        };
        format!("{}: {from}{}: {said}", list(files), list(runs))
    })
}

/// The copy that could not be deleted, when that is what went wrong as well.
fn copy_left(error: &AuditError) -> Option<&Path> {
    match error {
        AuditError::CopyLeft { folder, .. } => Some(folder),
        AuditError::Noted { error, .. } => copy_left(error),
        _ => None,
    }
}

/// The request for one file, the same as `chaos audit` would make of it.
fn file_request(request: &TriageRequest, file: &Path, limit: Option<Duration>) -> AuditRequest {
    AuditRequest {
        file: file.to_path_buf(),
        lines: None,
        diff_base: request.diff_base.clone(),
        strings: request.strings,
        max_survivors: None,
        time_limit: limit,
        fresh: request.fresh,
    }
}

/// An error that concerns the whole project, or the copy that any audit makes, so that no other
/// file can do better: triage stops.
fn is_about_the_project(error: &AuditError) -> bool {
    match error {
        AuditError::Noted { error, .. } => is_about_the_project(error),
        // A file that is gone since it was found, or that lies outside the repository of the
        // base, concerns that file only.
        AuditError::Changed(error) => !matches!(
            error,
            ChangedError::Missing { .. } | ChangedError::Outside { .. }
        ),
        AuditError::Ignored(_) | AuditError::Triage(_) => true,
        AuditError::Setup(error) => matches!(
            error,
            SetupError::NoAllowedFolder { .. }
                | SetupError::OutsideAllowed { .. }
                | SetupError::BadAllowedFolder { .. }
                | SetupError::BadFile { .. }
                | SetupError::UserOnlyKey { .. }
                | SetupError::InvalidValue { .. }
                | SetupError::CopyFailed { .. }
                | SetupError::SandboxProblem(_)
        ),
        _ => false,
    }
}

/// Whether the package of a Rust file does not build, also without a change.
fn does_not_build(error: &AuditError) -> bool {
    match error {
        AuditError::Noted { error, .. } => does_not_build(error),
        AuditError::Failed(failure) => matches!(failure, Failure::DoesNotBuild { .. }),
        _ => false,
    }
}

/// The folder of the package that a Rust file is in.
fn package_of(file: &Path) -> Option<PathBuf> {
    if Language::of(file) != Some(Language::Rust) {
        return None;
    }
    let mut folders = file.ancestors().skip(1);
    let package = folders.find(|folder| folder.join("Cargo.toml").is_file())?;
    Some(package.to_path_buf())
}

/// Why a file could not be audited, without its name where the message starts with it, so that
/// files that failed alike are told once.
fn reason_of(error: &AuditError) -> String {
    match error {
        AuditError::Decode { error, .. } => error.to_string(),
        AuditError::Find { error, .. } => error.to_string(),
        AuditError::Read { source, .. } => format!("cannot read it: {source}"),
        AuditError::Setup(SetupError::LanguageOff { language, why, .. }) => {
            language_off(*language, why)
        }
        other => other.to_string(),
    }
}

/// A file to audit, with what its project says about it.
struct Planned {
    file: PathBuf,
    root: PathBuf,
    /// The longest one audit of this project may take.
    limit: Duration,
}

struct Found {
    planned: Vec<Planned>,
    /// Files named or found that cannot be audited, with the error.
    failed: Vec<(AuditError, PathBuf)>,
    /// The project folders that one of the paths holds whole.
    whole: BTreeSet<PathBuf>,
    /// What was skipped, and what could not be listed.
    notes: Vec<String>,
    /// How many files were skipped, without those in folders that were not entered.
    left_out: usize,
    /// The search was stopped: these files were found and not looked at.
    stopped: bool,
    not_reached: Vec<PathBuf>,
}

/// What the search left out, counted by kind, so that no file goes without a word.
#[derive(Default)]
struct Skipped {
    /// Tests, fixtures, configuration and generated code, by their names.
    by_name: usize,
    links: usize,
    hidden: usize,
    /// Left out as the copy of the project leaves them out, or as `tests` names them.
    by_project: usize,
    /// Hidden folders, packages and environments, which are not looked into.
    folders: usize,
    /// Folders that could not be listed, with the reason.
    unlisted: Vec<String>,
    /// The folders that were skipped whole, or by their names.
    names: BTreeSet<PathBuf>,
}

impl Skipped {
    fn files(&self) -> usize {
        self.by_name + self.links + self.hidden + self.by_project
    }

    /// `folders` are those that were searched, so that a skipped one is named below them.
    fn notes(&self, folders: &[PathBuf]) -> Vec<String> {
        let count = |n: usize, one: &str, more: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            n => Some(format!("{n} {more}")),
        };
        let parts: Vec<String> = [
            count(
                self.by_name,
                "file skipped as a test, fixture, configuration or generated code",
                "files skipped as tests, fixtures, configuration or generated code",
            ),
            count(self.links, "link", "links"),
            count(self.hidden, "hidden file", "hidden files"),
            count(
                self.by_project,
                "file the project leaves out",
                "files the project leaves out",
            ),
            count(
                self.folders,
                "folder not entered (hidden, packages or environments)",
                "folders not entered (hidden, packages or environments)",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut notes = self.unlisted.clone();
        if !parts.is_empty() {
            let mut note = format!("Not audited: {}.", parts.join("; "));
            if !self.names.is_empty() {
                let shown = |name: &PathBuf| {
                    let below = folders.iter().find_map(|f| name.strip_prefix(f).ok());
                    below.unwrap_or(name).display().to_string()
                };
                let named: Vec<String> = self.names.iter().take(5).map(shown).collect();
                let _ = write!(note, " Skipped folders: {}", named.join(", "));
                let more = self.names.len().saturating_sub(5);
                if more > 0 {
                    let _ = write!(note, " and {more} more");
                }
                note.push('.');
            }
            note.push_str(" To audit a skipped fixture, configuration, generated or hidden file anyway, name it or its folder. Tests, packages, environments and what the project leaves out stay out.");
            notes.insert(0, note);
        }
        notes
    }
}

/// What a triage of a folder would look at, with nothing counted, copied or run.
#[derive(Debug, Default)]
pub struct FilesBelow {
    /// Real paths, each with that of its project.
    pub files: Vec<(PathBuf, PathBuf)>,
    /// Those that cannot be audited, with the reason.
    pub failed: Vec<(PathBuf, String)>,
    /// What was skipped, and what could not be listed.
    pub notes: Vec<String>,
    /// How many files were skipped, which the notes tell more of.
    pub left_out: usize,
}

/// The files that a triage of `folder` would choose from.
pub fn files_in(
    folder: &Path,
    user: &UserSettings,
    stop: &CancellationToken,
) -> Result<FilesBelow, AuditError> {
    let found = sources(&[folder.to_path_buf()], None, user, stop)?;
    let failed = found.failed.into_iter();
    Ok(FilesBelow {
        files: found
            .planned
            .into_iter()
            .map(|p| (p.file, p.root))
            .collect(),
        failed: failed.map(|(e, file)| (file, reason_of(&e))).collect(),
        notes: found.notes,
        left_out: found.left_out,
    })
}

/// The source files below `paths`, or the changed ones with `diff_base`. A file that is named
/// is taken as it is. A folder gives its source files, not the tests, `.d.ts` files, hidden
/// folders, `node_modules`, environments, what `exclude` names or what git ignores, also in a
/// repository inside it.
fn sources(
    paths: &[PathBuf],
    diff_base: Option<&str>,
    user: &UserSettings,
    stop: &CancellationToken,
) -> Result<Found, AuditError> {
    let mut named = BTreeSet::new();
    let mut walked = BTreeSet::new();
    let mut folders = Vec::new();
    let mut skipped = Skipped::default();
    for path in paths {
        if stop.is_cancelled() {
            break;
        }
        let (real, boundary) = allowed_folder(path, user)?;
        if real.is_dir() {
            let files = match diff_base {
                Some(base) => changed_files(&real, base)?,
                None => files_below(&real, &boundary, &mut skipped, stop),
            };
            for file in files {
                let kind = kind_of(&file, &real);
                if matches!(kind, Kind::ByName | Kind::Hidden) {
                    skipped.names.extend(skipping_folder(&file, &real));
                }
                match kind {
                    Kind::Source => {
                        walked.insert(file);
                    }
                    Kind::NoSource => {}
                    Kind::ByName => skipped.by_name += 1,
                    Kind::Link => skipped.links += 1,
                    Kind::Hidden => skipped.hidden += 1,
                }
            }
            folders.push(real);
        } else {
            match diff_base {
                Some(base) => {
                    let parent = real.parent().unwrap_or(&real);
                    if changed_files(parent, base)?.contains(&real) {
                        named.insert(real);
                    }
                }
                None => {
                    named.insert(real);
                }
            }
        }
    }
    let mut found = Found {
        planned: Vec::new(),
        failed: Vec::new(),
        whole: BTreeSet::new(),
        notes: Vec::new(),
        left_out: 0,
        stopped: false,
        not_reached: Vec::new(),
    };
    let mut settings: BTreeMap<PathBuf, Settings> = BTreeMap::new();
    let mut locator = Locator::new();
    for file in named.iter().chain(walked.difference(&named)) {
        if stop.is_cancelled() {
            found.not_reached.push(file.clone());
            continue;
        }
        let location = match locator.locate(file, user) {
            Ok(location) => location,
            Err(error) => {
                let error = AuditError::Setup(error);
                if is_about_the_project(&error) {
                    return Err(error);
                }
                found.failed.push((error, file.clone()));
                continue;
            }
        };
        if !settings.contains_key(&location.root) {
            settings.insert(location.root.clone(), load_settings(&location.root)?);
        }
        let of_project = &settings[&location.root];
        if !named.contains(file)
            && is_left_out(file, &location.root, &location.copy_root, of_project)
        {
            skipped.by_project += 1;
            continue;
        }
        if folders
            .iter()
            .any(|folder| location.root.starts_with(folder))
        {
            found.whole.insert(location.root.clone());
        }
        found.planned.push(Planned {
            file: file.clone(),
            root: location.root.clone(),
            limit: of_project.time_limit,
        });
    }
    found.notes = skipped.notes(&folders);
    found.left_out = skipped.files();
    if stop.is_cancelled() {
        found.stopped = true;
        found.notes.push(
            "The triage was stopped while it looked for files, so the files it had not found yet are not named."
                .to_string(),
        );
    }
    Ok(found)
}

/// The files below `folder`: as git keeps them in a repository, every file outside one. A
/// repository inside, untracked or a submodule, is listed from its own top the same way.
fn files_below(
    folder: &Path,
    boundary: &Path,
    skipped: &mut Skipped,
    stop: &CancellationToken,
) -> Vec<PathBuf> {
    let top = git::toplevel(folder, boundary.parent()).filter(|top| top.starts_with(boundary));
    let mut files = Vec::new();
    match top {
        Some(top) => listed(&top, folder, &mut files, skipped, stop),
        None => walk(folder, &mut files, skipped, stop),
    }
    files
}

/// The files of the repository at `top` below `folder`, as git keeps them, and those of the
/// repositories inside it.
fn listed(
    top: &Path,
    folder: &Path,
    files: &mut Vec<PathBuf>,
    skipped: &mut Skipped,
    stop: &CancellationToken,
) {
    let kept = match git::kept(top) {
        Ok(kept) => kept,
        Err(git::GitFailed(why)) => {
            skipped.unlisted.push(format!(
                "{} was not looked through, because git cannot list its files: {why}",
                top.display()
            ));
            return;
        }
    };
    for rel in kept {
        if stop.is_cancelled() {
            return;
        }
        let path = top.join(rel);
        if !path.starts_with(folder) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            // Tracked, and deleted since.
            continue;
        };
        if !meta.is_dir() {
            files.push(path);
        } else if fs::symlink_metadata(path.join(".git")).is_ok() {
            listed(&path, &path, files, skipped, stop);
        } else {
            skipped.unlisted.push(format!(
                "{} was not looked through: it is a submodule that is not checked out",
                path.display()
            ));
        }
    }
}

/// Whether Composer keeps the installed packages here: `vendor`, or another folder by a setting.
fn holds_php_packages(folder: &Path) -> bool {
    folder.join("composer/installed.json").is_file()
}

/// Whether `cargo vendor` has put a package here.
fn is_vendored_crate(folder: &Path) -> bool {
    folder.join(".cargo-checksum.json").is_file()
}

/// Every file below `folder`, without entering links, hidden folders, packages or environments.
/// A folder that holds `.git` is listed as git keeps it, so what that repository ignores, such
/// as its build output, stays out.
fn walk(folder: &Path, files: &mut Vec<PathBuf>, skipped: &mut Skipped, stop: &CancellationToken) {
    let Ok(entries) = fs::read_dir(folder) else {
        skipped.unlisted.push(format!(
            "{} was not looked through, because it cannot be read",
            folder.display()
        ));
        return;
    };
    let rules = Rules::new(&[]);
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if stop.is_cancelled() {
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let hidden = name.as_encoded_bytes().starts_with(b".");
        if kind.is_dir() {
            if hidden || rules.skips(Path::new(&name), &path, true) {
                skipped.folders += 1;
                skipped.names.insert(path.clone());
                continue;
            }
            let before = files.len();
            if fs::symlink_metadata(path.join(".git")).is_ok() {
                listed(&path, &path, files, skipped, stop);
            } else {
                walk(&path, files, skipped, stop);
            }
            if holds_php_packages(&path) {
                // Only the PHP in it is of packages.
                let all = files.len();
                let mut inside = files.split_off(before);
                inside.retain(|file| Language::of(file) != Some(Language::Php));
                files.append(&mut inside);
                if files.len() < all {
                    skipped.folders += 1;
                    skipped.names.insert(path);
                }
            }
        } else {
            // Files, and links, which the filters count.
            files.push(path);
        }
    }
}

/// Folders whose files are tests, test doubles, fixtures or generated, by the custom of pytest,
/// vitest, jest, cargo and Django.
const NOT_SOURCE_FOLDERS: [&str; 7] = [
    "tests",
    "test",
    "__tests__",
    "__mocks__",
    "__fixtures__",
    "fixtures",
    "migrations",
];

/// What a file found below a folder is, by its path alone.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Source,
    /// Not of a language Chaos reads, or types only.
    NoSource,
    /// A test, a fixture, the configuration of a tool or generated code.
    ByName,
    Link,
    Hidden,
}

/// The same, by the custom of PHP.
const PHP_NOT_SOURCE_FOLDERS: [&str; 4] = ["Tests", "Fixtures", "Migrations", "stubs"];

fn is_not_source_folder(name: &std::ffi::OsStr, language: Option<Language>) -> bool {
    NOT_SOURCE_FOLDERS.iter().any(|folder| name == *folder)
        || (language == Some(Language::Php)
            && PHP_NOT_SOURCE_FOLDERS.iter().any(|folder| name == *folder))
}

/// The first folder below `folder` that a filter skips by its name, on the way to `file`.
fn skipping_folder(file: &Path, folder: &Path) -> Option<PathBuf> {
    let rel = file.strip_prefix(folder).ok()?;
    let mut place = folder.to_path_buf();
    for part in rel.parent()?.iter() {
        place.push(part);
        let hidden = part.as_encoded_bytes().starts_with(b".");
        if hidden || is_not_source_folder(part, Language::of(file)) {
            return Some(place);
        }
    }
    None
}

/// Whether a file found below `folder` can be source code: a regular file of a language Chaos
/// reads, no test, test double or fixture, nothing hidden, not the configuration of a tool and not
/// generated.
fn kind_of(file: &Path, folder: &Path) -> Kind {
    let (Ok(rel), Some(language)) = (file.strip_prefix(folder), Language::of(file)) else {
        return Kind::NoSource;
    };
    if fs::symlink_metadata(file).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Kind::Link;
    }
    if !fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file()) {
        return Kind::NoSource;
    }
    if rel
        .iter()
        .any(|part| part.as_encoded_bytes().starts_with(b"."))
    {
        return Kind::Hidden;
    }
    let in_folder = (rel.parent().into_iter())
        .flat_map(Path::iter)
        .any(|part| is_not_source_folder(part, Some(language)));
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let in_docs = rel
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|p| p == "docs");
    let by_name = match language {
        Language::Python => {
            ["setup.py", "noxfile.py"].contains(&name)
                || name.ends_with("_pb2.py")
                || (in_docs && name == "conf.py")
        }
        Language::TypeScript => {
            [".config", ".stories", ".cy", ".min"]
                .iter()
                .any(|end| stem.ends_with(end))
                || stem.starts_with("vitest.setup")
                || stem.starts_with("jest.setup")
                || stem == "setupTests"
        }
        // Templates, what a tool reads as its settings, and what helps an editor.
        Language::Php => {
            name.ends_with(".blade.php")
                || name.ends_with(".tpl.php")
                || name.starts_with("_ide_helper")
                || ["rector.php", "ecs.php", "scoper.inc.php"].contains(&name)
        }
        // By the place in the package, and by the `mod` that names the file.
        Language::Rust => is_never_audited(file),
    };
    if in_folder || by_name || language.is_test_file(rel) {
        Kind::ByName
    } else {
        Kind::Source
    }
}

/// Whether the project leaves the file out: the copy does not have it, or `tests` names it. For Rust
/// `tests` names packages, with their code, and test programs, which `is_never_audited` knows.
fn is_left_out(file: &Path, root: &Path, copy_root: &Path, settings: &Settings) -> bool {
    let Ok(rel) = file.strip_prefix(copy_root) else {
        return true;
    };
    if Rules::new(&settings.exclude).excludes_path(copy_root, rel) {
        return true;
    }
    let mut folders = file
        .ancestors()
        .skip(1)
        .take_while(|f| f.starts_with(copy_root));
    let is_of_package = match Language::of(file) {
        Some(Language::Php) => folders.any(holds_php_packages),
        Some(Language::Rust) => folders.any(is_vendored_crate),
        _ => false,
    };
    if is_of_package {
        return true;
    }
    if Language::of(file) == Some(Language::Rust) {
        return false;
    }
    let tests = settings.tests.iter().flatten();
    tests
        .map(|entry| root.join(entry.trim_end_matches('/')))
        .any(|tests| file.starts_with(tests))
}

/// Lowest score first, then most missed. Possible weak spots count as missed here, or a file would
/// move down when one of its tests breaks. A file where no test comes scores 0, so it is among the
/// first. Files without a score come last.
fn weakest_first(rows: &mut [TriageRow]) {
    rows.sort_by_key(|row| {
        (
            row.score.is_none() && row.possible.is_none(),
            row.lowest_score,
            Reverse(row.survived + row.not_reached),
            Reverse(row.possible),
            row.file.clone(),
        )
    });
}

/// With more than `max` files, those with the most mutants. The chosen ones in the order they are
/// audited, most mutants first and then by name, so that a cut by the time keeps the same
/// priority. Those left out by name.
fn most_mutants_first(mut counted: Vec<(String, usize)>, max: usize) -> (Vec<String>, Vec<String>) {
    counted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let left_out = counted.split_off(max.min(counted.len()));
    let chosen = counted.into_iter().map(|(name, _)| name).collect();
    let mut left_out: Vec<String> = left_out.into_iter().map(|(name, _)| name).collect();
    left_out.sort();
    (chosen, left_out)
}

/// Why a file could not be audited.
struct Failed {
    /// The same for files that failed for the same reason.
    cause: String,
    reason: String,
    file: String,
}

impl Failed {
    /// `package` is that of a Rust file.
    fn new(error: &AuditError, file: String, package: Option<&Path>) -> Failed {
        let reason = reason_of(error);
        let cause = match (tests_that_fail(error), package) {
            // Two packages can have tests with the same names.
            (Some(names), Some(package)) => format!("{}: {}", package.display(), names.join(", ")),
            _ => reason.clone(),
        };
        Failed {
            cause,
            reason,
            file,
        }
    }
}

/// The tests that fail without a change, when their output is in the message. That has a time and the
/// number of a thread in it, so it is another one for each file.
fn tests_that_fail(error: &AuditError) -> Option<&[String]> {
    match error {
        AuditError::Noted { error, .. } => tests_that_fail(error),
        AuditError::Failed(Failure::CargoTestsFail { names, .. }) => Some(names),
        _ => None,
    }
}

/// Each reason once, with its files in order.
fn told_once(failures: Vec<Failed>) -> Vec<FailedFile> {
    let mut by_cause: BTreeMap<String, FailedFile> = BTreeMap::new();
    for Failed {
        cause,
        reason,
        file,
    } in failures
    {
        let files = Vec::new();
        let failed = by_cause.entry(cause);
        let failed = failed.or_insert_with(|| FailedFile { reason, files });
        failed.files.push(file);
    }
    let mut all: Vec<FailedFile> = by_cause.into_values().collect();
    for failed in &mut all {
        failed.files.sort();
        failed.files.dedup();
    }
    all.sort_by(|a, b| a.reason.cmp(&b.reason));
    all
}

/// Over how many files to divide the time that is left. The first Rust file of a workspace waits for
/// the build of all dependencies, which the next ones have, so it gets up to half.
fn shares(file: &Path, files_left: usize, builds: &BuildFolders) -> usize {
    if Language::of(file) == Some(Language::Rust) && !builds.has_built_for(file) {
        files_left.min(2)
    } else {
        files_left
    }
}

/// The time for the next file: an equal share of what is left, at most what its project allows
/// one audit.
fn share(left: Duration, files_left: usize, project_limit: Duration) -> Option<Duration> {
    let files = u32::try_from(files_left.max(1)).unwrap_or(u32::MAX);
    let even = (left / files).max(MIN_SHARE);
    (left >= MIN_SHARE).then(|| even.min(project_limit))
}

/// Each file gets at least this, while it is left: less, and an audit is mostly its setup. With
/// less left, the rest is not run.
const MIN_SHARE: Duration = Duration::from_secs(10);

/// Passes on what the audit of one file tells.
struct OneFile<'a, T> {
    tracker: &'a Tracker<'a>,
    tell: &'a T,
}

impl<T: Fn(TriageEvent<'_>) + Sync> Listen for OneFile<'_, T> {
    fn progress(&self, progress: Progress) {
        self.tracker.audit(progress);
    }

    fn begin(&self, begun: &Begun<'_>) {
        (self.tell)(TriageEvent::Begun(begun));
    }

    fn start_over(&self) {
        (self.tell)(TriageEvent::StartsOver);
    }

    fn outcome(&self, id: u32, outcome: &Outcome) {
        (self.tell)(TriageEvent::Outcome(id, outcome));
    }

    fn unreached(&self, ids: &[u32]) {
        (self.tell)(TriageEvent::Unreached(ids));
    }

    fn trying(&self, id: u32) {
        (self.tell)(TriageEvent::Trying(id));
    }
}

/// Turns the progress of each audit into that of the whole triage. `done` never goes back:
/// each file counts for as many mutants as its list had, and an audit that tests fewer, as it
/// reuses results, jumps to that number at its end.
struct Tracker<'a> {
    planned: Vec<usize>,
    total: usize,
    on: &'a (dyn Fn(TriageProgress) + Sync),
    /// The file being audited, and the mutants done before it.
    state: Mutex<(usize, usize, usize)>,
}

impl<'a> Tracker<'a> {
    fn new(planned: &[usize], on: &'a (dyn Fn(TriageProgress) + Sync)) -> Tracker<'a> {
        Tracker {
            planned: planned.to_vec(),
            total: planned.iter().sum(),
            on,
            state: Mutex::new((0, 0, 0)),
        }
    }

    fn tell(&self, file: usize, done: usize) {
        (self.on)(TriageProgress {
            file: file + 1,
            files: self.planned.len(),
            done,
            total: self.total,
        });
    }

    /// The audit of file `index` starts. Whatever the one before did not count is counted now.
    fn start(&self, index: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let before: usize = self.planned[..index].iter().sum();
        *state = (index, before, before.max(state.2));
        let done = state.2;
        drop(state);
        self.tell(index, done);
    }

    fn audit(&self, progress: Progress) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (index, before, last) = *state;
        let done = (before + progress.done.min(self.planned[index])).max(last);
        if done == last {
            return;
        }
        state.2 = done;
        drop(state);
        self.tell(index, done);
    }

    /// Every chosen file is done.
    fn finish(&self) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let index = state.0;
        let last = state.2;
        drop(state);
        if self.total > last {
            self.tell(index, self.total);
        }
    }
}

#[cfg(test)]
mod tests;
