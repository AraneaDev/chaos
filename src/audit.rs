//! Runs the steps of an audit in order: locate, settings, project, find, sandbox,
//! instrument, select, test, report. It prints nothing, so a command and a tool can both
//! use it.

use crate::changed::{ChangedError, ChangedLines, changed_lines, checked_base};
use crate::config::{Settings, UserSettings, load_settings};
use crate::covered::covered;
use crate::find::{FindError, FindOptions, Found};
use crate::fingerprint::{
    Earlier, fingerprint, fingerprint_php, fingerprint_rust, reason, reusable,
};
use crate::identity::{MutantKey, Split, Subset, keys};
use crate::ignored::{Entry, IgnoredChange, IgnoredError, load_ignored};
use crate::limits::Machine;
use crate::listen::{Begun, Lent, Listen};
use crate::mutant::{Mutant, Mutator, Outcome, Skipped};
use crate::project::{Language, Location, Project, SetupError, locate, open_project};
use crate::python::compiler::Compiler;
use crate::python::instrument::{DecodeError, decode_source, instrument, instrument_for};
use crate::python::parse::NoStack;
use crate::python::select::select_tests;
use crate::report::{Facts, LineRange, Report, Reused};
use crate::runs::{self, Limit, RunError, RunId, SavedMutant, SavedResult, SavedRun};
use crate::rust::build::BuildFolders;
use crate::rust::cargo::{Workspace, find_workspace};
use crate::rust::lock::Lock;
use crate::rust::scripts;
use crate::sandbox::Sandbox;
use crate::schedule::{Context, Failure, OfRust, Progress, Results, test_mutants};
use crate::skips::SkippedTests;
use crate::switches::LeftOut;
use crate::typescript::runner::{Runner, find_runner};
use crate::{php, python, rust, typescript};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

mod reuse;

pub(crate) use reuse::FROM_RUN;
use reuse::{Carried, earlier_results, fingerprint_of, no_test_loads_in, repeat_notes, skipped_in};

/// Whether a number that is the default value of a parameter is marked as one, for its own
/// hint in the report. The number is mutated either way. Not a setting.
const NUMBER_DEFAULTS: bool = true;

/// What to audit. Anything that is `None` comes from `chaos.toml`, else the defaults.
#[derive(Debug, Clone)]
pub struct AuditRequest {
    pub file: PathBuf,
    pub lines: Option<RangeInclusive<u32>>,
    /// Only the lines that changed since this commit, with `lines` as well when both are given.
    pub diff_base: Option<String>,
    pub strings: Option<bool>,
    pub max_survivors: Option<usize>,
    /// For the whole audit, from its start.
    pub time_limit: Option<Duration>,
    /// Test everything again, also what an earlier audit of the same code and tests measured.
    pub fresh: bool,
}

impl AuditRequest {
    /// Before anything else, so that a base git could read as an option never gets near it.
    fn check_base(&self) -> Result<(), AuditError> {
        (self.diff_base.as_deref()).map_or(Ok(()), checked_base)?;
        Ok(())
    }

    /// Which lines are audited: those of `lines` by the line a mutant starts on, and those
    /// that changed since `diff_base` by any line of a mutant. A file that is new since the base
    /// has all of its lines changed.
    fn chosen_lines(&self, file: &Path) -> Result<Chosen, AuditError> {
        let changed = match &self.diff_base {
            None => None,
            Some(base) => match changed_lines(file, base)? {
                ChangedLines::WholeFile => None,
                ChangedLines::Lines(lines) => Some(lines),
            },
        };
        Ok(Chosen {
            lines: self.lines.clone().map(|range| vec![range]),
            changed,
        })
    }

    /// Whether every line of the file is audited.
    fn is_whole(&self) -> bool {
        self.lines.is_none() && self.diff_base.is_none()
    }
}

/// The lines an audit chooses its mutants by, as `Subset` has them.
#[derive(Debug, Clone)]
struct Chosen {
    lines: Option<Vec<RangeInclusive<u32>>>,
    changed: Option<Vec<RangeInclusive<u32>>>,
}

impl Chosen {
    fn subset(&self) -> Subset {
        Subset {
            lines: self.lines.clone(),
            changed: self.changed.clone(),
            ..Default::default()
        }
    }

    /// Nothing changed since the base, so no mutant can be chosen.
    fn is_empty(&self) -> bool {
        self.changed.as_ref().is_some_and(Vec::is_empty)
    }

    /// For the report: the lines asked for, and the lines that changed, each on its own.
    fn shown(&self) -> (Option<Vec<LineRange>>, Option<Vec<LineRange>>) {
        let shown = |lines: &Option<Vec<RangeInclusive<u32>>>| {
            (lines.as_ref()).map(|lines| lines.iter().map(LineRange::of).collect())
        };
        (shown(&self.lines), shown(&self.changed))
    }
}

/// The longest time limit, in seconds: a day.
pub const MAX_TIME_LIMIT: u64 = 86_400;

/// The lines to audit, as the command line and the MCP tool both take them. Lines count
/// from 1, and the range must not run backwards.
pub fn line_range(from: u32, to: u32) -> Result<RangeInclusive<u32>, String> {
    for n in [from, to] {
        if n < 1 {
            return Err(format!("`{n}` is not a line number of 1 or more"));
        }
    }
    if from > to {
        return Err(format!("{from} is after {to}"));
    }
    Ok(from..=to)
}

/// The time limit in seconds, which both entry points bound the same way.
pub fn time_limit(seconds: u64) -> Result<Duration, String> {
    if !(1..=MAX_TIME_LIMIT).contains(&seconds) {
        return Err(format!(
            "the time limit must be between 1 and {MAX_TIME_LIMIT} seconds, not {seconds}"
        ));
    }
    Ok(Duration::from_secs(seconds))
}

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error("{0}")]
    Setup(#[from] SetupError),
    #[error("cannot read {}: {source}", .file.display())]
    Read {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {error}", .file.display())]
    Decode { file: PathBuf, error: DecodeError },
    #[error("{}: {error}", .file.display())]
    Find { file: PathBuf, error: FindError },
    #[error("{0}")]
    NoStack(#[from] NoStack),
    #[error("{0}")]
    Failed(#[from] Failure),
    #[error("{0}")]
    Run(#[from] RunError),
    #[error("{0}")]
    Ignored(#[from] IgnoredError),
    #[error("{0}")]
    Changed(#[from] ChangedError),
    /// A triage that could not do what it was asked, such as when every file failed.
    #[error("{0}")]
    Triage(String),
    #[error("a step of the audit stopped unexpectedly: {0}")]
    Internal(String),
    #[error("{error}. The copy of your project could not be deleted and is still at {}. Delete it by hand.", .folder.display())]
    CopyLeft {
        error: Box<AuditError>,
        folder: PathBuf,
    },
    /// A failure after the copy was decided, with the notes about that copy: a narrower
    /// copy is often why the tests failed.
    #[error("{error}\n\n{}", .notes.join("\n"))]
    Noted {
        error: Box<AuditError>,
        notes: Vec<String>,
    },
}

impl AuditError {
    pub(crate) fn noted(self, notes: &[String]) -> AuditError {
        if notes.is_empty() {
            return self;
        }
        AuditError::Noted {
            error: Box::new(self),
            notes: notes.to_vec(),
        }
    }
}

/// The mutants an audit of a file would make, found the same way, with nothing copied or run.
#[derive(Debug)]
pub struct Listing {
    /// The file as the report names it, relative to the project.
    pub file: String,
    pub language: Language,
    /// The text of the file.
    pub source: String,
    pub mutants: Vec<Mutant>,
    pub skipped: Vec<Skipped>,
    /// Found but impossible to switch, so an audit would not test them, with the reason.
    pub left_out: Vec<(Mutant, &'static str)>,
    /// Set aside in `.chaos/ignored.json`, so an audit would not test them, with the reason.
    pub ignored: Vec<(Mutant, String)>,
    /// Not tested, because another change on the same line covers them, with that change.
    pub covered: Vec<(Mutant, Mutant)>,
}

/// The changes that an audit would leave out because they cannot be switched.
fn without_switch(
    source: &str,
    file: &Path,
    language: Language,
    found: &Found,
) -> Result<Vec<LeftOut>, AuditError> {
    // Whether a mutant can be switched depends on the source alone, so writing the switches
    // in memory tells which ones an audit would leave out, without running anything.
    Ok(match language {
        Language::Python => instrument(source, &found.mutants, "list", Path::new("/"))?.left_out,
        Language::TypeScript => switch_in(source, file, found, "list").left_out,
        Language::Php => {
            php::instrument::instrument(source, found, "list", Path::new("/")).left_out
        }
        // Which ones it leaves out is the same for every edition.
        Language::Rust => {
            let without = rust::instrument::Without::default();
            let edition = rust::cargo::Edition::E2024;
            rust::instrument::instrument(source, found, &without, 1, edition).left_out
        }
    })
}

/// Whether an audit of the file would have something to test, whatever is ignored.
pub(crate) fn has_changes(
    file: &Path,
    language: Language,
    settings: &Settings,
) -> Result<bool, AuditError> {
    let Read { source, found, .. } =
        read_and_find(file, language, settings, &Subset::default(), &|| false)?;
    if found.mutants.is_empty() {
        return Ok(false);
    }
    let left_out = without_switch(&source, file, language, &found)?;
    Ok(left_out.len() < found.mutants.len())
}

/// What `chaos audit --list` shows. Settings come from `chaos.toml` like for an audit, but
/// no interpreter is looked for, because nothing runs.
pub fn list(request: &AuditRequest, user: &UserSettings) -> Result<Listing, AuditError> {
    request.check_base()?;
    let location = locate(&request.file, user)?;
    let mut settings = load_settings(&location.root)?;
    if let Some(strings) = request.strings {
        settings.strings = strings;
    }
    let language = location.language;
    let file = shown_name(&location.file, &location.root);
    let chosen = request.chosen_lines(&location.file)?;
    if language == Language::Rust && !chosen.is_empty() {
        rust::check_unasked(&location.file, &location.root)?;
    }
    // As for an audit: a file that cannot be read stops the list.
    let ignored = load_ignored(&location.root)?;
    let of_file = ignored.of_file(&file);
    let mut subset = chosen.subset();
    subset.ignored = of_file.keys().cloned().collect();
    let read = read_and_find(&location.file, language, &settings, &subset, &|| false)?;
    let found = read.switched();
    let Read {
        source,
        chosen,
        ignored,
        covered,
        ..
    } = read;
    let covers: HashMap<u32, Mutant> = (found.mutants.iter()).map(|m| (m.id, m.clone())).collect();
    let covered = (covered.into_iter())
        .map(|(mutant, by)| (mutant, covers[&by].clone()))
        .collect();
    let ignored = (ignored.into_iter())
        .map(|(mutant, key)| (mutant, of_file[&key].reason.clone()))
        .collect();
    let left_out = without_switch(&source, &location.file, language, &found)?;
    let reasons: HashMap<u32, &'static str> = left_out.iter().map(|l| (l.id, l.reason)).collect();
    let (mut mutants, mut left_out) = (Vec::new(), Vec::new());
    for mutant in chosen {
        match reasons.get(&mutant.id) {
            Some(reason) => left_out.push((mutant, *reason)),
            None => mutants.push(mutant),
        }
    }
    Ok(Listing {
        file,
        language,
        source,
        mutants,
        skipped: found.skipped,
        left_out,
        ignored,
        covered,
    })
}

/// Writes the switches of a TypeScript file. When it can have none, every mutant is left out.
fn switch_in(
    source: &str,
    file: &Path,
    found: &Found,
    token: &str,
) -> typescript::instrument::Instrumented {
    typescript::instrument::instrument(source, file, found, token).unwrap_or_else(|skipped| {
        let mut unchanged = typescript::instrument::Instrumented::unchanged(source);
        let mutants = found.mutants.iter().zip(skipped);
        unchanged.left_out = mutants
            .map(|(m, skipped)| LeftOut {
                id: m.id,
                reason: skipped.reason,
            })
            .collect();
        unchanged
    })
}

pub(crate) fn shown_name(file: &Path, root: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .display()
        .to_string()
}

/// The file to audit and what can be changed in it.
pub(crate) struct Read {
    pub source: String,
    /// Every mutant there can be, also those that are covered. Skipped is only what the
    /// selection has.
    pub found: Found,
    /// The mutants to test.
    pub chosen: Vec<Mutant>,
    /// Those that would be tested, but are ignored, with their keys.
    pub ignored: Vec<(Mutant, MutantKey)>,
    /// Those that would be tested, but are covered, each with the number of the one that covers it.
    pub covered: Vec<(Mutant, u32)>,
    /// All that are covered, also outside the selection.
    not_made: BTreeSet<u32>,
}

impl Read {
    /// The mutants that get a switch: all but those that are covered. A selection only takes the
    /// tests of some away. One that leaves out what covers a change gives that change a switch, which
    /// an audit of the whole file does not.
    pub fn switched(&self) -> Found {
        let mut found = self.found.clone();
        found.mutants.retain(|m| !self.not_made.contains(&m.id));
        found
    }

    /// Nothing is known of a covered change when what covers it got no answer from the tests. Then
    /// it has the same outcome, so that the report counts it. One that was tested after all, or was
    /// before, has its own.
    fn put_back(&mut self, outcomes: &mut BTreeMap<u32, Outcome>) {
        let covered = std::mem::take(&mut self.covered);
        for (mutant, by) in covered {
            if outcomes.contains_key(&mutant.id) {
                self.chosen.push(mutant);
                continue;
            }
            let none = match outcomes.get(&by) {
                Some(none @ (Outcome::NotMeasured { .. } | Outcome::NotRun { .. })) => none.clone(),
                Some(_) => {
                    self.covered.push((mutant, by));
                    continue;
                }
                None => Outcome::NotMeasured {
                    reason: "the change that covers it has no result",
                },
            };
            outcomes.insert(mutant.id, none);
            self.chosen.push(mutant);
        }
        self.chosen.sort_by_key(|m| m.id);
    }
}

/// The covered changes among all that were found, each with the one that covers it. What covers
/// another one has to be tested itself.
fn covered_in(
    source: &str,
    file: &Path,
    language: Language,
    found: &Found,
    split: &Split,
) -> Result<BTreeMap<u32, u32>, AuditError> {
    let mut never: HashSet<u32> = split.ignored.iter().map(|(m, _)| m.id).collect();
    let mut all = covered(found, &|id| !never.contains(&id));
    if all.is_empty() {
        return Ok(all);
    }
    // With fewer switches in the file none is left out that was not left out with all of them.
    let left_out = match language {
        Language::TypeScript => switch_in(source, file, found, "list").left_out,
        Language::Php => {
            php::instrument::instrument(source, found, "list", Path::new("/")).left_out
        }
        Language::Python => instrument(source, &found.mutants, "list", Path::new("/"))?.left_out,
        // Only a pattern in a `while let` asks for the edition, and that covers nothing. What does
        // not compile is known after the build.
        Language::Rust => {
            let without = rust::instrument::Without::default();
            let edition = rust::cargo::Edition::E2021;
            rust::instrument::instrument(source, found, &without, 1, edition).left_out
        }
    };
    let left_out: HashSet<u32> = left_out.iter().map(|l| l.id).collect();
    if all.values().any(|by| left_out.contains(by)) {
        never.extend(left_out);
        all = covered(found, &|id| !never.contains(&id));
    }
    // Of a change over more lines than the one that covers it, only the other lines can be asked
    // for.
    let chosen: HashSet<u32> = split.chosen.iter().map(|m| m.id).collect();
    all.retain(|id, by| !chosen.contains(id) || chosen.contains(by));
    Ok(all)
}

/// Reads the file and finds its mutants, the one way both an audit and a list do it. For
/// `time_is_up` see `find_mutants_until`.
pub(crate) fn read_and_find(
    file: &Path,
    language: Language,
    settings: &Settings,
    subset: &Subset,
    time_is_up: &(dyn Fn() -> bool + Sync),
) -> Result<Read, AuditError> {
    let bytes = std::fs::read(file).map_err(|source| AuditError::Read {
        file: file.to_path_buf(),
        source,
    })?;
    let decoded = match language {
        Language::Python => decode_source(&bytes),
        Language::TypeScript | Language::Php | Language::Rust => {
            String::from_utf8(bytes).map_err(|_| DecodeError::Invalid)
        }
    };
    let source = decoded.map_err(|error| AuditError::Decode {
        file: file.to_path_buf(),
        error,
    })?;
    let mut found = find_in(&source, file, language, settings, time_is_up)?;
    found
        .skipped
        .retain(|skipped| subset.has_place(&source, skipped.line, &skipped.span));
    let split = subset.split(&source, file, language, &found.mutants)?;
    // Who asks for changes by their keys wants to know about those and no other.
    let covers = match subset.only {
        Some(_) => BTreeMap::new(),
        None => covered_in(&source, file, language, &found, &split)?,
    };
    let Split { chosen, ignored } = split;
    let (chosen, covered): (Vec<_>, Vec<_>) = (chosen.into_iter())
        .map(|mutant| (covers.get(&mutant.id).copied(), mutant))
        .partition(|(by, _)| by.is_none());
    Ok(Read {
        source,
        found,
        chosen: chosen.into_iter().map(|(_, mutant)| mutant).collect(),
        ignored,
        covered: (covered.into_iter())
            .filter_map(|(by, mutant)| Some((mutant, by?)))
            .collect(),
        not_made: covers.into_keys().collect(),
    })
}

/// The keys of every change the file has now, made with these settings.
pub(crate) fn keys_now(
    file: &Path,
    language: Language,
    strings: bool,
    mutations_off: &[Mutator],
) -> Result<HashSet<MutantKey>, AuditError> {
    let settings = Settings {
        strings,
        mutations_off: mutations_off.to_vec(),
        ..Settings::default()
    };
    let read = read_and_find(file, language, &settings, &Subset::default(), &|| false)?;
    let made = keys(&read.source, file, language, &read.found.mutants)?;
    Ok(made.into_iter().collect())
}

pub(crate) fn find_in(
    source: &str,
    file: &Path,
    language: Language,
    settings: &Settings,
    time_is_up: &(dyn Fn() -> bool + Sync),
) -> Result<Found, AuditError> {
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        number_defaults: NUMBER_DEFAULTS,
    };
    match language {
        Language::Python => python::find::find_mutants_until(source, &options, time_is_up),
        Language::TypeScript => typescript::find::find_mutants(source, file, &options),
        Language::Php => php::find::find_mutants(source, file, &options),
        Language::Rust => rust::find::find_mutants(source, &options),
    }
    .map_err(|error| {
        let file = file.to_path_buf();
        AuditError::Find { file, error }
    })
}

pub async fn audit(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<Report, AuditError> {
    audit_on(request, user, stop, progress, &Machine::now).await
}

/// `audit` on a machine that is told: how many workers there are depends on it.
pub async fn audit_on(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(Progress) + Send + Sync,
    machine: &(dyn Fn() -> Machine + Sync),
) -> Result<Report, AuditError> {
    let builds = Arc::new(BuildFolders::default());
    let report = audit_with(request, user, stop, progress, &builds, machine).await;
    remove_builds(builds).await?;
    report
}

/// `audit` for who wants to know of each outcome when it is there.
pub async fn audit_told(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    listen: impl Listen + Send + Sync,
) -> Result<Report, AuditError> {
    let builds = Arc::new(BuildFolders::default());
    let report = audit_with(request, user, stop, listen, &builds, &Machine::now).await;
    remove_builds(builds).await?;
    report
}

/// Deleting many files takes a while.
pub(crate) async fn remove_builds(builds: Arc<BuildFolders>) -> Result<(), AuditError> {
    blocking(move || builds.remove()).await
}

/// One audit of several, which share `builds`. Whoever made that removes it.
pub(crate) async fn audit_with(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    listen: impl Listen + Send + Sync,
    builds: &Arc<BuildFolders>,
    machine: &(dyn Fn() -> Machine + Sync),
) -> Result<Report, AuditError> {
    // The limit covers everything, so the clock starts here.
    let began = Instant::now();
    request.check_base()?;
    let location = locate(&request.file, user)?;
    let mut notes = location.notes.clone();
    let located = Located {
        location,
        began,
        builds,
        machine,
    };
    audit_located(request, user, stop, listen, located, &mut notes)
        .await
        .map_err(|error| error.noted(&notes))
}

struct Located<'a> {
    location: Location,
    began: Instant,
    builds: &'a Arc<BuildFolders>,
    machine: &'a (dyn Fn() -> Machine + Sync),
}

/// The audit once the file is located. `notes` holds the notes about the copy so far, so
/// that a failure can carry them.
async fn audit_located(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    listen: impl Listen + Send + Sync,
    located: Located<'_>,
    notes: &mut Vec<String>,
) -> Result<Report, AuditError> {
    let Located {
        location,
        began,
        builds,
        machine,
    } = located;
    let mut settings = load_settings(&location.root)?;
    if let Some(strings) = request.strings {
        settings.strings = strings;
    }
    if let Some(max) = request.max_survivors {
        settings.max_survivors = max;
    }
    if let Some(limit) = request.time_limit {
        settings.time_limit = limit;
    }
    let chosen = blocking({
        let (request, file) = (request.clone(), location.file.clone());
        move || request.chosen_lines(&file)
    })
    .await??;
    if chosen.is_empty() {
        // Nothing changed, so there is nothing to find, copy or run.
        let mut report = Report::build(&Facts {
            file: shown_name(&location.file, &location.root),
            source: "",
            seconds: began.elapsed().as_secs(),
            strings: settings.strings,
            lines: chosen.shown().0,
            changed_lines: Some(Vec::new()),
            diff_base: request.diff_base.clone(),
            max_survivors: settings.max_survivors,
            workers_allowed: settings.workers,
            mutants: &[],
            skipped: &[],
            left_out: &[],
            ignored: Vec::new(),
            covered: 0,
            results: None,
        });
        report.notes = notes.clone();
        return Ok(report);
    }
    // A file that cannot be read stops the audit: one that ignores nothing would score more.
    let ignored = blocking({
        let root = location.root.clone();
        move || load_ignored(&root)
    })
    .await??;
    let of_file = ignored.of_file(&shown_name(&location.file, &location.root));
    let mut subset = chosen.subset();
    subset.ignored = of_file.keys().cloned().collect();
    let job = Job {
        user,
        subset,
        settings: settings.clone(),
        began,
        reuse: if request.fresh {
            Reuse::Fresh
        } else {
            Reuse::Yes
        },
        builds,
        machine,
    };
    let language = location.language;
    let Tested {
        project,
        mut read,
        all_looked_at,
        mut results,
        left_out,
        left_behind,
        fingerprint,
        reused,
        mut notes_of_file,
        skipped,
    } = job.run(location, stop, any(&listen), notes).await?;
    if let Some(results) = &mut results {
        read.put_back(&mut results.outcomes);
    }

    let ignored_mutants: Vec<IgnoredChange> = (read.ignored.iter())
        .map(|(mutant, key)| IgnoredChange {
            number: mutant.id,
            line: mutant.line,
            function: mutant.function.clone(),
            mutator: mutant.mutator,
            original: mutant.original.clone(),
            replacement: mutant.replacement.clone(),
            reason: of_file[key].reason.clone(),
        })
        .collect();
    let (shown_lines, changed_lines) = chosen.shown();
    let mut report = Report::build(&Facts {
        file: shown_name(&project.file, &project.root),
        source: &read.source,
        seconds: began.elapsed().as_secs(),
        strings: settings.strings,
        lines: shown_lines,
        changed_lines,
        diff_base: request.diff_base.clone(),
        max_survivors: settings.max_survivors,
        workers_allowed: settings.workers,
        mutants: &read.chosen,
        skipped: &read.found.skipped,
        left_out: &left_out,
        ignored: ignored_mutants,
        covered: read.covered.len(),
        results: results.as_ref(),
    });
    report.sandbox_left_behind = left_behind.map(|folder| folder.display().to_string());
    report.notes = notes.clone();
    report.reused = reused.len();
    report.reused_from = (reused.iter())
        .map(|(number, run)| Reused {
            number: *number,
            run: run.to_string(),
        })
        .collect();
    // Only what the whole file has tells that an entry matches nothing. A run of the changed
    // lines is never complete, also when the file is new.
    let is_whole = request.is_whole();
    if is_whole && all_looked_at && !report.partial && !of_file.is_empty() {
        let (source, file) = (read.source.clone(), project.file.clone());
        let mutants = read.found.mutants.clone();
        let made = blocking(move || keys(&source, &file, language, &mutants)).await??;
        report.outdated_ignored = outdated(&of_file, &made.into_iter().collect(), &settings);
    }
    if results.is_none() && report.ignored_mutants.is_empty() {
        // Nothing was tested, so there is nothing to save.
        return Ok(report);
    }
    if !all_looked_at {
        let note = not_saved(&STILL_LOOKING);
        notes_of_file.push(note.clone());
        report.notes.push(note);
    }
    report.notes_of_file = notes_of_file;
    report.skipped = skipped.clone();
    if !all_looked_at {
        return Ok(report);
    }
    // Also when all are ignored, so that `ignore --remove` can name them by their numbers.
    let mut saved = (results.as_ref())
        .map(|results| runs::results_of(&read.chosen, results, &left_out))
        .unwrap_or_default();
    for change in &report.ignored_mutants {
        let reason = change.reason.clone();
        saved.insert(change.number, SavedResult::Ignored { reason });
    }
    let of_rust = results.as_ref().and_then(|r| r.of_rust.as_ref());
    let has_possible = |saved: &SavedResult| matches!(saved, SavedResult::Possible { .. });
    let has_possible = saved.values().any(has_possible);
    let run = NewRun {
        strings: settings.strings,
        mutations_off: settings.mutations_off,
        partial: report.partial,
        // A config above that went unused for these mutants can run more tests for others.
        left_tests_out: report.test_files_left_out > 0
            || report.test_files_not_tried > 0
            || report.still_running.is_some()
            || !report.unreliable_tests.is_empty()
            // What makes a test fail can be outside of the project, where no fingerprint sees that
            // it is repaired. After that the test can notice what was missed without it.
            || !report.failing_tests.is_empty()
            || has_possible
            || results.as_ref().is_some_and(|r| r.config_above_unused)
            || of_rust.is_some_and(|of| of.do_doc_tests_fail),
        notes: report.notes.clone(),
        test_files_left_out: report.test_files_left_out,
        test_files_not_tried: report.test_files_not_tried,
        no_test_loads_file: report.no_test_loads_file,
        unreliable_tests: report.unreliable_tests.clone(),
        failing_tests: report.failing_tests.clone(),
        still_running: report.still_running.clone(),
        complete: is_whole && !report.partial,
        limit: Limit {
            lines: report.lines.clone(),
            diff_base: report.diff_base.clone(),
            changed_lines: report.changed_lines.clone(),
        },
        fingerprint,
        measured_in: reused.into_iter().collect(),
        results: saved,
        skipped,
        read,
        language,
        root: project.root,
        file: project.file,
    };
    // The results are there, so whatever goes wrong here is no reason to lose them.
    match blocking(move || run.save()).await {
        Ok(Ok(id)) => report.run = Some(id.to_string()),
        Ok(Err(error)) => report.notes.push(not_saved(&error)),
        Err(error) => report.notes.push(not_saved(&error)),
    }
    Ok(report)
}

/// The entries that match no change that the file has now. Changes that are not made with these
/// settings can still be there.
fn outdated(
    of_file: &BTreeMap<MutantKey, &Entry>,
    made: &HashSet<MutantKey>,
    settings: &Settings,
) -> Vec<Entry> {
    let is_made = |mutator: Mutator| {
        !settings.mutations_off.contains(&mutator)
            && (settings.strings || mutator != Mutator::String)
    };
    let outdated = of_file
        .iter()
        .filter(|(key, entry)| is_made(entry.mutator) && !made.contains(*key));
    outdated.map(|(_, entry)| (*entry).clone()).collect()
}

/// Why nothing is known about the keys of the mutants.
pub(crate) const STILL_LOOKING: &str = "the time was up while Chaos still looked for changes";

/// Tests some mutants of a file, the one way both an audit and a check of a run do it.
pub(crate) struct Job<'a> {
    pub user: &'a UserSettings,
    pub settings: Settings,
    pub subset: Subset,
    /// The time limit counts from here.
    pub began: Instant,
    pub reuse: Reuse,
    /// Where a Rust project is built. Whoever made it removes it.
    pub builds: &'a Arc<BuildFolders>,
    /// Asked for often. `Machine::now`, except in tests.
    pub machine: &'a (dyn Fn() -> Machine + Sync),
}

/// What a job does with the results of earlier audits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reuse {
    /// Neither uses them nor takes a fingerprint, as for `verify`, which is there to test again.
    Never,
    /// Tests everything, and takes a fingerprint for later audits.
    Fresh,
    Yes,
}

/// What came out, with the copy of the project deleted.
pub(crate) struct Tested {
    pub project: Project,
    pub read: Read,
    /// False when the time was up before. Then the replacements were not all looked at for
    /// brackets, so a key can be wrong.
    pub all_looked_at: bool,
    /// `None` when there was nothing to test, and then nothing has run.
    pub results: Option<Results>,
    /// Those to test that cannot be switched.
    pub left_out: Vec<LeftOut>,
    /// Where the copy still is, when it could not be deleted.
    pub left_behind: Option<PathBuf>,
    /// Of the project, when it was the same before the copy and after the tests.
    pub fingerprint: Option<String>,
    /// The results that were used again, by number, with the run that measured each.
    pub reused: Vec<(u32, RunId)>,
    /// Those of the notes that are about the file and not about the project.
    pub notes_of_file: Vec<String>,
    /// The tests that were skipped, when that is in the notes.
    pub skipped: Option<SkippedTests>,
}

impl Job<'_> {
    /// `notes` as for `audit_located`.
    pub async fn run(
        self,
        location: Location,
        stop: CancellationToken,
        listen: impl Listen,
        notes: &mut Vec<String>,
    ) -> Result<Tested, AuditError> {
        let Job {
            user,
            settings,
            subset,
            began,
            reuse,
            builds,
            machine,
        } = self;
        let language = location.language;
        let deadline = began + settings.time_limit;
        let project = blocking({
            let settings = settings.clone();
            let user = user.clone();
            move || open_project(location, &settings, &user)
        })
        .await??;
        notes.clone_from(&project.notes);
        notes.extend(idle_memory_limit_note(&settings, language));
        // For Rust this looks at much more than the runner, and at whether the file can be audited at
        // all. That is said before anything about its text.
        let mut runner = None;
        if language == Language::Rust {
            let (project, settings) = (project.clone(), settings.clone());
            let find = move || TestRunner::find(&project, &settings, language);
            runner = Some(blocking(find).await??);
        }
        // A large file takes a while, and the runtime may have to answer somebody meanwhile.
        let read = blocking({
            let (file, settings) = (project.file.clone(), settings.clone());
            let stop = stop.clone();
            move || {
                let time_is_up = || stop.is_cancelled() || Instant::now() >= deadline;
                read_and_find(&file, language, &settings, &subset, &time_is_up)
            }
        })
        .await??;
        check(&stop)?;
        let all_looked_at = Instant::now() < deadline;
        if read.chosen.is_empty() {
            // Nothing to test, so there is nothing to copy or run.
            listen.progress(Progress { done: 0, total: 0 });
            return Ok(Tested {
                project,
                read,
                all_looked_at,
                results: None,
                left_out: Vec::new(),
                left_behind: None,
                fingerprint: None,
                reused: Vec::new(),
                notes_of_file: Vec::new(),
                skipped: None,
            });
        }

        let runner = match runner {
            Some(runner) => runner,
            None => {
                let (project, settings) = (project.clone(), settings.clone());
                blocking(move || TestRunner::find(&project, &settings, language)).await??
            }
        };
        if let TestRunner::Node(runner) = &runner {
            notes.extend(runner.notes.iter().cloned());
        }
        if let TestRunner::Cargo(workspace) = &runner {
            notes.extend(workspace.configs_note());
            notes.extend(unread_settings_note(workspace));
        }
        // Before the copy, so that a change after this shows in the one after the tests.
        let print = match reuse {
            Reuse::Never => None,
            Reuse::Fresh | Reuse::Yes => {
                let (project, settings, runner) =
                    (project.clone(), settings.clone(), runner.clone());
                let source = read.source.clone();
                let taken =
                    blocking(move || fingerprint_of(&project, &settings, &runner, &source)).await?;
                match taken {
                    Ok(print) => Some(print),
                    Err(why) => {
                        notes.push(match reuse {
                            Reuse::Yes => {
                                format!("Results are not reused or saved for reuse: {why}.")
                            }
                            _ => not_for_reuse(&why),
                        });
                        None
                    }
                }
            }
        };
        let earlier = match &print {
            // A key can be wrong when the time was up while finding.
            Some(print) if reuse == Reuse::Yes && all_looked_at => {
                let (root, file, print) =
                    (project.root.clone(), project.file.clone(), print.clone());
                let (source, mutants) = (read.source.clone(), read.found.mutants.clone());
                blocking(move || earlier_results(&root, &file, &print, &source, &mutants)).await?
            }
            _ => (HashMap::new(), Vec::new()),
        };
        let (earlier, earlier_runs) = earlier;
        let (carried, to_test) = Carried::of(&read, &earlier);
        check(&stop)?;
        listen.begin(&Begun {
            source: &read.source,
            language,
            mutants: &counted(&read, &to_test),
            known: &carried.outcomes,
        });
        // The runs the results come from, newest first, as their notes are repeated.
        let mut carriers: Vec<RunId> = Vec::new();
        for (id, _) in &carried.reused {
            let carrier = &earlier[id].carrier;
            if !carriers.contains(carrier) {
                carriers.push(carrier.clone());
            }
        }
        if to_test.is_empty() {
            // All is known, so there is nothing to copy or run.
            listen.progress(Progress { done: 0, total: 0 });
            let before = notes.len();
            let skipped =
                SkippedTests::told(skipped_in(&earlier_runs, &earlier, &carried.outcomes), true);
            notes.extend(skipped.iter().map(|skipped| skipped.note.clone()));
            repeat_notes(&earlier_runs, &carriers, notes, false);
            // With no test run, what those runs found out about the tests is all there is.
            let results = Results {
                no_test_loads_file: no_test_loads_in(&earlier_runs, &carriers),
                of_rust: (language == Language::Rust).then(|| OfRust {
                    not_compiled: carried.not_compiled(),
                    ..OfRust::default()
                }),
                outcomes: carried.outcomes,
                ..Results::default()
            };
            return Ok(Tested {
                project,
                read,
                all_looked_at,
                results: Some(results),
                left_out: carried.left_out,
                left_behind: None,
                fingerprint: print,
                reused: carried.reused,
                notes_of_file: notes[before..].to_vec(),
                skipped,
            });
        }
        let sandbox = blocking({
            let project = project.clone();
            let exclude = settings.exclude.clone();
            move || Sandbox::create(&project, &exclude)
        })
        .await??;
        notes.extend(sandbox.large_copy_note());
        if let TestRunner::Cargo(workspace) = &runner {
            notes.extend(workspace.not_run_note());
        }
        // Whatever happens in the steps, the copy of the project is deleted below, before the
        // caller prints anything, and a copy that stays is named in the result.
        let outcome = async {
            check(&stop)?;
            let steps = Steps {
                project: &project,
                settings: &settings,
                machine,
                sandbox: &sandbox,
                read: &read,
                to_test: &to_test,
                token: &random_token(),
                deadline,
                builds,
            };
            match &runner {
                TestRunner::Pytest => steps.python(stop, listen).await,
                TestRunner::Node(runner) => steps.typescript(runner, stop, listen, notes).await,
                TestRunner::PhpUnit(runner) => steps.php(runner, stop, listen, notes).await,
                TestRunner::Cargo(workspace) => steps.rust(workspace, stop, listen, notes).await,
            }
        }
        .await;
        // Deleting a large copy takes a while, and must not hold up the runtime's thread.
        let left_behind = blocking(move || sandbox.delete()).await?;
        match (outcome, left_behind) {
            (Ok((mut results, mut left_out)), left_behind) => {
                let covered = read.covered.iter().map(|(m, _)| m.id);
                let ids: HashSet<u32> = to_test.iter().map(|m| m.id).chain(covered).collect();
                left_out.retain(|l| ids.contains(&l.id));
                left_out.extend(carried.left_out);
                let mut notes_of_file = std::mem::take(&mut results.notes_of_file);
                let mut sources = skipped_in(&earlier_runs, &earlier, &carried.outcomes);
                let fresh = results.outcomes.values().collect();
                sources.insert(0, (results.skips.skipped(), fresh));
                // A check of a run gives no score.
                let skipped = SkippedTests::told(sources, reuse != Reuse::Never);
                notes_of_file.extend(skipped.iter().map(|skipped| skipped.note.clone()));
                notes.extend(notes_of_file.iter().cloned());
                results.outcomes.extend(carried.outcomes);
                let before = notes.len();
                repeat_notes(&earlier_runs, &carriers, notes, true);
                notes_of_file.extend_from_slice(&notes[before..]);
                // Saved with the results only when nothing changed while the tests ran.
                let not_seen = (results.of_rust.as_mut()).and_then(|of| of.not_seen.take());
                let print = match (print, not_seen) {
                    (Some(_), Some(why)) => {
                        notes.push(not_for_reuse(&why));
                        None
                    }
                    (Some(before), None) => {
                        let source = read.source.clone();
                        let (project, settings) = (project.clone(), settings.clone());
                        let after = blocking(move || {
                            let runner = runner.asked_again(&project, &settings)?;
                            fingerprint_of(&project, &settings, &runner, &source)
                        });
                        let why = match after.await? {
                            Ok(after) if after == before => None,
                            Ok(_) => Some("the project changed while the tests ran".to_string()),
                            Err(why) => Some(why),
                        };
                        match why {
                            None => Some(before),
                            Some(why) => {
                                notes.push(not_for_reuse(&why));
                                None
                            }
                        }
                    }
                    (None, _) => None,
                };
                Ok(Tested {
                    project,
                    read,
                    all_looked_at,
                    results: Some(results),
                    left_out,
                    left_behind,
                    fingerprint: print,
                    reused: carried.reused,
                    notes_of_file,
                    skipped,
                })
            }
            (Err(error), Some(folder)) => Err(AuditError::CopyLeft {
                error: Box::new(error),
                folder,
            }),
            (Err(error), None) => Err(error),
        }
    }
}

fn not_saved(why: &dyn std::fmt::Display) -> String {
    format!("This audit is not saved as a run: {why}")
}

/// Only for Rust does Chaos hold its workers to `memory_limit`.
fn idle_memory_limit_note(settings: &Settings, language: Language) -> Option<String> {
    (settings.memory_limit_mb.is_some() && language != Language::Rust).then(|| {
        format!(
            "`memory_limit` in chaos.toml does nothing for {}, only for Rust.",
            language.name()
        )
    })
}

/// Tells of a `chaos.toml` at the top of the workspace, when the package has none.
fn unread_settings_note(workspace: &Workspace) -> Option<String> {
    let [unread, own] = [&workspace.root, &workspace.folder].map(|it| it.join("chaos.toml"));
    (unread.is_file() && !own.is_file()).then(|| {
        format!(
            "{} is not read for this package, only one next to its Cargo.toml: {}.",
            unread.display(),
            own.display()
        )
    })
}

fn not_for_reuse(why: &str) -> String {
    format!("This run is not saved for reuse: {why}.")
}

/// What an audit has to save, before its mutants have keys.
struct NewRun {
    strings: bool,
    mutations_off: Vec<Mutator>,
    partial: bool,
    left_tests_out: bool,
    notes: Vec<String>,
    test_files_left_out: usize,
    test_files_not_tried: usize,
    no_test_loads_file: bool,
    unreliable_tests: Vec<String>,
    failing_tests: Vec<String>,
    still_running: Option<String>,
    complete: bool,
    limit: Limit,
    fingerprint: Option<String>,
    /// The run that measured each result that was used again.
    measured_in: HashMap<u32, RunId>,
    read: Read,
    results: HashMap<u32, SavedResult>,
    skipped: Option<SkippedTests>,
    language: Language,
    root: PathBuf,
    file: PathBuf,
}

impl NewRun {
    fn save(mut self) -> Result<RunId, RunError> {
        let Read { source, found, .. } = &self.read;
        // Of all mutants, also when only some were tested: equal ones are counted.
        let keys = keys(source, &self.file, self.language, &found.mutants).map_err(Box::new)?;
        let mutants = (found.mutants.iter().zip(keys)).filter_map(|(mutant, key)| {
            Some(SavedMutant {
                number: mutant.id,
                key,
                line: mutant.line,
                result: self.results.remove(&mutant.id)?,
                measured_in: self.measured_in.remove(&mutant.id),
            })
        });
        let run = SavedRun {
            version: runs::VERSION,
            id: runs::free_id()?,
            source: Some(crate::fingerprint::of_text(source)),
            covered: self.read.covered.len(),
            saved_at: runs::now(),
            mutants: mutants.collect(),
            root: self.root,
            file: self.file,
            strings: self.strings,
            mutations_off: self.mutations_off,
            partial: self.partial,
            left_tests_out: self.left_tests_out,
            complete: self.complete,
            limit: self.limit,
            fingerprint: self.fingerprint,
            notes: self.notes,
            test_files_left_out: self.test_files_left_out,
            test_files_not_tried: self.test_files_not_tried,
            no_test_loads_file: self.no_test_loads_file,
            unreliable_tests: self.unreliable_tests,
            failing_tests: self.failing_tests,
            still_running: self.still_running,
            skipped: self.skipped,
        };
        runs::save(run)
    }
}

/// What runs the tests of a project.
#[derive(Debug, Clone)]
enum TestRunner {
    /// With the Python of the project.
    Pytest,
    Node(Runner),
    PhpUnit(php::runner::Runner),
    Cargo(Box<Workspace>),
}

impl TestRunner {
    fn find(
        project: &Project,
        settings: &Settings,
        language: Language,
    ) -> Result<TestRunner, SetupError> {
        Ok(match language {
            Language::Python => TestRunner::Pytest,
            Language::TypeScript => TestRunner::Node(find_runner(project, settings)?),
            Language::Php => TestRunner::PhpUnit(php::runner::find_runner(project, settings)?),
            Language::Rust => TestRunner::Cargo(Box::new(find_workspace(project, settings)?)),
        })
    }

    /// For the fingerprint after the tests. The runner of PHP holds what PHP said about itself, and
    /// that of Rust what cargo and rustup said, so they are asked again. The others are looked at
    /// when the fingerprint is taken.
    fn asked_again(self, project: &Project, settings: &Settings) -> Result<TestRunner, String> {
        let language = match self {
            TestRunner::PhpUnit(_) => Language::Php,
            TestRunner::Cargo(_) => Language::Rust,
            other => return Ok(other),
        };
        TestRunner::find(project, settings, language).map_err(|e| e.to_string())
    }
}

/// The steps from the copy to the results, which differ by language.
struct Steps<'a> {
    project: &'a Project,
    settings: &'a Settings,
    machine: &'a (dyn Fn() -> Machine + Sync),
    sandbox: &'a Sandbox,
    read: &'a Read,
    /// Of the chosen mutants, those whose results are not known yet.
    to_test: &'a [Mutant],
    token: &'a str,
    deadline: Instant,
    builds: &'a Arc<BuildFolders>,
}

impl Steps<'_> {
    async fn python(
        self,
        stop: CancellationToken,
        listen: impl Listen,
    ) -> Result<(Results, Vec<LeftOut>), AuditError> {
        let deadline = self.deadline;
        let instrumented = blocking({
            let (python, source) = (self.project.python.clone(), self.read.source.clone());
            let (mutants, token) = (self.read.switched().mutants, self.token.to_string());
            let runtime = self.sandbox.runtime_dir().to_path_buf();
            move || {
                let compiler = Compiler::start(&python, deadline);
                instrument_for(compiler, &source, &mutants, &token, &runtime)
            }
        })
        .await??;
        let selection = blocking({
            let project = self.project.clone();
            let settings = self.settings.clone();
            move || select_tests(&project, &settings)
        })
        .await??;
        check(&stop)?;

        let context = Context {
            project: self.project,
            sandbox: self.sandbox,
            source: &self.read.source,
            instrumented: &instrumented,
            token: self.token,
            mutants: self.to_test,
            selection: &selection,
            settings: self.settings,
            deadline,
            machine: self.machine,
            said_when_lost: None,
        };
        let results = test_mutants(&context, stop, listen).await?;
        Ok((results, instrumented.left_out))
    }

    async fn typescript(
        self,
        runner: &Runner,
        stop: CancellationToken,
        listen: impl Listen,
        notes: &mut Vec<String>,
    ) -> Result<(Results, Vec<LeftOut>), AuditError> {
        let instrumented = blocking({
            let (source, file) = (self.read.source.clone(), self.project.file.clone());
            let (found, token) = (self.read.switched(), self.token.to_string());
            move || switch_in(&source, &file, &found, &token)
        })
        .await?;
        check(&stop)?;
        notes.extend(instrumented.notes.iter().cloned());
        let context = typescript::schedule::Context {
            project: self.project,
            runner,
            sandbox: self.sandbox,
            source: &self.read.source,
            instrumented: &instrumented,
            token: self.token,
            mutants: self.to_test,
            settings: self.settings,
            deadline: self.deadline,
            machine: self.machine,
        };
        let results = typescript::schedule::test_mutants(&context, stop, listen, notes).await?;
        Ok((results, instrumented.left_out))
    }

    async fn php(
        self,
        runner: &php::runner::Runner,
        stop: CancellationToken,
        listen: impl Listen,
        notes: &mut Vec<String>,
    ) -> Result<(Results, Vec<LeftOut>), AuditError> {
        let runtime = php::session::runtime_path(self.sandbox)
            .map_err(|error| AuditError::Internal(error.to_string()))?;
        let found = self.read.switched();
        let instrumented = blocking({
            let (source, found) = (self.read.source.clone(), found.clone());
            let token = self.token.to_string();
            move || php::instrument::instrument(&source, &found, &token, &runtime)
        })
        .await?;
        let selection = blocking({
            let (project, settings) = (self.project.clone(), self.settings.clone());
            let runner = runner.clone();
            move || php::select::select_tests(&project, &settings, &runner)
        })
        .await??;
        check(&stop)?;
        let context = php::schedule::Context {
            project: self.project,
            runner,
            sandbox: self.sandbox,
            source: &self.read.source,
            found: &found,
            instrumented: &instrumented,
            token: self.token,
            mutants: self.to_test,
            selection: &selection,
            settings: self.settings,
            deadline: self.deadline,
            machine: self.machine,
        };
        let results = php::schedule::test_mutants(&context, stop, listen, notes).await?;
        Ok((results, instrumented.left_out))
    }

    async fn rust(
        self,
        workspace: &Workspace,
        stop: CancellationToken,
        listen: impl Listen,
        notes: &mut Vec<String>,
    ) -> Result<(Results, Vec<LeftOut>), AuditError> {
        let folder = blocking({
            let (cache, workspace) = (self.sandbox.cache().to_path_buf(), workspace.clone());
            let builds = Arc::clone(self.builds);
            move || builds.of(&workspace, &cache)
        })
        .await?;
        let folder = folder.map_err(|error| Failure::Runner {
            text: format!("Chaos could not make a folder to build in: {error}"),
        })?;
        let locked = Lock::of_copy(self.sandbox, workspace);
        let covered = self.read.covered.iter().map(|(m, by)| (m.id, *by));
        let covered: Vec<(u32, u32)> = covered
            .filter(|(_, by)| self.to_test.iter().any(|m| m.id == *by))
            .collect();
        let context = rust::schedule::Context {
            project: self.project,
            workspace,
            sandbox: self.sandbox,
            source: &self.read.source,
            found: &self.read.found,
            mutants: self.to_test,
            covered: &covered,
            settings: self.settings,
            deadline: self.deadline,
            machine: self.machine,
            token: crate::sandbox::random_u32().max(1),
            folder: &folder,
        };
        let mut results = rust::schedule::test_mutants(&context, stop, listen, notes).await?;
        let mut left_out = Vec::new();
        if let Some(of_rust) = &mut results.of_rust {
            left_out.clone_from(&of_rust.left_out);
            let after = Lock::of_copy(self.sandbox, workspace);
            of_rust.not_seen = (locked.is_incomplete(&after)).or_else(|| {
                let seen = [self.sandbox.copy(), folder.path()];
                scripts::reads_outside(folder.path(), &after, &seen)
            });
        }
        Ok((results, left_out))
    }
}

fn check(stop: &CancellationToken) -> Result<(), AuditError> {
    if stop.is_cancelled() {
        return Err(Failure::Cancelled.into());
    }
    Ok(())
}

/// As one type for everyone who audits. Otherwise the whole engine is in the binary once for each.
pub(crate) fn any<'a>(
    listen: &'a (impl Listen + Send + Sync),
) -> Lent<'a, dyn Listen + Send + Sync + 'a> {
    Lent(listen)
}

/// The mutants that end up in the numbers: the chosen ones, and those that are tested instead of
/// what covers them.
fn counted<'a>(read: &'a Read, to_test: &'a [Mutant]) -> Vec<&'a Mutant> {
    let chosen: BTreeSet<u32> = read.chosen.iter().map(|m| m.id).collect();
    let more = to_test.iter().filter(|m| !chosen.contains(&m.id));
    read.chosen.iter().chain(more).collect()
}

/// Runs `work` where it may block. It is always waited for, so what it makes is dropped
/// here and never left behind when the audit is cancelled.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, AuditError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| AuditError::Internal(e.to_string()))
}

/// Tells the changed file's code apart from anything a project could print by chance.
fn random_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = (now ^ u128::from(std::process::id())).to_le_bytes()[..8]
            .try_into()
            .unwrap_or([7; 8]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_make_the_same_file_as_a_full_audit() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("a.py", "def f(a, b):\n    c = a + b\n    return c * 2\n"),
            (
                "a.ts",
                "function f(a, b) {\n  const c = a + b;\n  return c * 2;\n}\n",
            ),
            (
                "a.php",
                "<?php function f($a, $b) {\n  $c = $a + $b;\n  return $c * 2;\n}\n",
            ),
        ] {
            let file = tmp.path().join(name);
            std::fs::write(&file, text).unwrap();
            let language = Language::of(&file).unwrap();
            let written = |lines: Option<RangeInclusive<u32>>| {
                let subset = Subset {
                    lines: lines.map(|range| vec![range]),
                    only: None,
                    ..Default::default()
                };
                let settings = Settings::default();
                let read = read_and_find(&file, language, &settings, &subset, &|| false);
                let read = read.unwrap();
                let source = match language {
                    Language::Python => {
                        let mutants = &read.switched().mutants;
                        let folder = Path::new("/");
                        instrument(&read.source, mutants, "t", folder)
                            .unwrap()
                            .source
                    }
                    Language::TypeScript => {
                        switch_in(&read.source, &file, &read.switched(), "t").source
                    }
                    Language::Php => {
                        let runtime = Path::new("/");
                        php::instrument::instrument(&read.source, &read.switched(), "t", runtime)
                            .source
                    }
                    Language::Rust => unreachable!("not in the list above"),
                };
                (source, read.chosen)
            };
            let (whole, all) = written(None);
            let (part, chosen) = written(Some(3..=3));
            assert_eq!(whole, part, "{name}");
            assert!(!chosen.is_empty() && chosen.len() < all.len());
            let of_line: Vec<Mutant> = all.into_iter().filter(|m| m.line == 3).collect();
            assert_eq!(chosen, of_line, "also with the same ids");
        }
    }

    /// The changes of `a.ts` with this text, chosen by `subset`.
    fn read_of(text: &str, subset: &Subset) -> Read {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.ts");
        std::fs::write(&file, text).unwrap();
        let settings = Settings::default();
        read_and_find(&file, Language::TypeScript, &settings, subset, &|| false).unwrap()
    }

    fn shown(mutants: &[Mutant]) -> Vec<&str> {
        mutants.iter().map(|m| m.replacement.as_str()).collect()
    }

    #[test]
    fn a_covered_change_gets_no_switch_and_keeps_the_numbers_of_the_others() {
        let mut read = read_of("if (a) f();\n", &Subset::default());
        assert_eq!(shown(&read.found.mutants), ["true", "false", "!a", ";"]);
        assert_eq!(shown(&read.chosen), ["true", "false", ";"]);
        assert_eq!(read.chosen, read.switched().mutants);
        assert_eq!(read.chosen.last().unwrap().id, 4);
        let (turned, by) = read.covered[0].clone();
        assert_eq!((turned.replacement.as_str(), by), ("!a", 2));

        // With an answer for what covers it, it stays out.
        let killed = Outcome::Killed { test: "t".into() };
        let mut outcomes =
            BTreeMap::from([(1, killed.clone()), (2, killed), (4, Outcome::NotReached)]);
        let before = outcomes.clone();
        read.put_back(&mut outcomes);
        assert_eq!((read.covered.len(), &outcomes), (1, &before));
        // One that was tested after all has its own outcome.
        let mut read = read_of("if (a) f();\n", &Subset::default());
        outcomes.insert(3, Outcome::TimedOut);
        read.put_back(&mut outcomes);
        assert_eq!((read.covered.len(), &outcomes[&3]), (0, &Outcome::TimedOut));
        assert_eq!(shown(&read.chosen), ["true", "false", "!a", ";"]);
        // Without one it has none either, and that is said.
        let mut nothing = BTreeMap::new();
        let mut read = read_of("if (a) f();\n", &Subset::default());
        read.put_back(&mut nothing);
        assert!(matches!(nothing[&3], Outcome::NotMeasured { .. }));
        assert!(read.covered.is_empty());
        for none in [
            Outcome::NotRun { reason: "no time" },
            Outcome::NotMeasured { reason: "why" },
        ] {
            let mut read = read_of("if (a) f();\n", &Subset::default());
            outcomes.remove(&3);
            outcomes.insert(2, none.clone());
            read.put_back(&mut outcomes);
            assert_eq!(outcomes[&3], none);
            assert!(read.covered.is_empty());
            assert_eq!(shown(&read.chosen), ["true", "false", "!a", ";"]);
        }
    }

    /// As after an audit of a part of a row in a `const fn` that a constant uses: that one has what
    /// covers the other part, and says nothing about that part itself.
    #[test]
    fn a_covered_change_is_tested_when_an_earlier_build_did_not_hold_its_cover() {
        let read = read_of("if (a) f();\n", &Subset::default());
        assert_eq!((read.covered[0].0.id, read.covered[0].1), (3, 2));
        let of = |result: SavedResult| {
            let run: RunId = "abcdef".parse().unwrap();
            let carrier = run.clone();
            Earlier {
                result,
                run,
                carrier,
            }
        };
        let ids = |mutants: &[Mutant]| Vec::from_iter(mutants.iter().map(|m| m.id));
        let reason = crate::rust::build::DOES_NOT_COMPILE.to_string();
        let mut earlier = HashMap::from([(2, of(SavedResult::NotMeasured { reason }))]);
        let (carried, to_test) = Carried::of(&read, &earlier);
        assert_eq!(ids(&to_test), [1, 3, 4]);
        assert_eq!(Vec::from_iter(carried.outcomes.keys()), [&2]);

        // With a result of its own it keeps that.
        earlier.insert(3, of(SavedResult::Survived { tests_run: 1 }));
        let (carried, to_test) = Carried::of(&read, &earlier);
        assert_eq!(ids(&to_test), [1, 4]);
        assert_eq!(carried.outcomes[&3], Outcome::Survived { tests_run: 1 });

        // It stays out as long as the tests said something about its cover, or will.
        earlier.insert(2, of(SavedResult::Killed { test: "t".into() }));
        let (carried, to_test) = Carried::of(&read, &earlier);
        assert_eq!(ids(&to_test), [1, 4]);
        assert!(!carried.outcomes.contains_key(&3));
        let (_, to_test) = Carried::of(&read, &HashMap::new());
        assert_eq!(ids(&to_test), [1, 2, 4]);
    }

    #[test]
    fn a_cover_that_is_not_tested_covers_nothing() {
        let text = "if (a) f();\n";
        let all = read_of(text, &Subset::default());
        let path = Path::new("a.ts");
        let made = keys(text, path, Language::TypeScript, &all.found.mutants).unwrap();
        let ignoring = |ids: &[usize]| Subset {
            ignored: ids.iter().map(|id| made[id - 1].clone()).collect(),
            ..Default::default()
        };
        let read = read_of(text, &ignoring(&[1, 2]));
        assert_eq!(shown(&read.chosen), ["!a", ";"]);
        assert!(read.covered.is_empty());
        // One that is ignored itself is that, and not covered as well.
        let read = read_of(text, &ignoring(&[3]));
        assert_eq!((read.ignored.len(), read.covered.len()), (1, 0));
        // Who asks for a change by its key gets it.
        let only = Subset {
            only: Some([made[1].clone(), made[2].clone()].into()),
            ..Default::default()
        };
        assert_eq!(shown(&read_of(text, &only).chosen), ["false", "!a"]);
    }

    /// Of the row over two lines only the second one changed, and the side on the first line that
    /// would cover it is not tested then.
    #[test]
    fn a_change_over_more_lines_than_its_cover_is_tested_when_only_those_changed() {
        let text =
            "if ((a && b > c\n) && d) f();\nif ((e\n) > c) g();\nif (h && i > (\n  2)) j();\n";
        let whole = read_of(text, &Subset::default());
        let is_covered = |read: &Read, change: &str| {
            read.covered
                .iter()
                .any(|(m, _)| m.replacement.contains(change))
        };
        assert!(is_covered(&whole, "||"));
        let changed = |line| Subset {
            changed: Some(std::iter::once(line..=line).collect()),
            ..Default::default()
        };
        for line in 1..=6 {
            let read = read_of(text, &changed(line));
            let tested: HashSet<u32> = read.chosen.iter().map(|m| m.id).collect();
            assert!(read.covered.iter().all(|(_, by)| tested.contains(by)));
            let switched = read.switched();
            assert!(read.chosen.iter().all(|m| switched.mutants.contains(m)));
        }
    }

    #[test]
    fn skipped_places_follow_the_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.py");
        std::fs::write(&file, "f'{a + b=}'\nf'{a + b=}'\n").unwrap();
        let line = 2..=2;
        let subset = Subset {
            lines: Some(vec![line]),
            only: None,
            ..Default::default()
        };
        let settings = Settings::default();
        let read = read_and_find(&file, Language::Python, &settings, &subset, &|| false);
        let skipped = read.unwrap().found.skipped;
        assert_eq!(skipped.len(), 11);
        assert!(skipped.iter().all(|s| s.line == 2));
    }

    #[test]
    fn the_notes_of_a_run_that_results_come_from_are_said_again_as_its_own() {
        let run = |id: &str, notes: &[&str], left_out, not_tried| SavedRun {
            version: runs::VERSION,
            source: None,
            covered: 0,
            id: id.parse().unwrap(),
            saved_at: 0,
            root: "/p".into(),
            file: "/p/a.ts".into(),
            strings: false,
            mutations_off: Vec::new(),
            partial: false,
            left_tests_out: false,
            complete: true,
            limit: Limit::default(),
            fingerprint: None,
            notes: notes.iter().map(|n| n.to_string()).collect(),
            test_files_left_out: left_out,
            test_files_not_tried: not_tried,
            no_test_loads_file: id == "cccccc",
            failing_tests: Vec::new(),
            unreliable_tests: if id == "bbbbbb" {
                vec!["t1".into(), "t2".into()]
            } else {
                Vec::new()
            },
            still_running: (id == "bbbbbb").then(|| "slow".to_string()),
            mutants: Vec::new(),
            skipped: None,
        };
        let runs = [
            run(
                "bbbbbb",
                &[
                    "Copied a.",
                    "Broken while collecting.",
                    "From run aaaaaa: Old.",
                ],
                2,
                1,
            ),
            run("cccccc", &["Not used."], 0, 0),
        ];
        let mut notes = vec!["Copied a.".to_string()];
        repeat_notes(&runs, &["bbbbbb".parse().unwrap()], &mut notes, false);
        assert_eq!(
            notes,
            [
                "Copied a.",
                "From run bbbbbb: Broken while collecting.",
                "From run aaaaaa: Old.",
                "From run bbbbbb: 2 test files that can load this file were not used.",
                "From run bbbbbb: No time for the other test files: slow was still running.",
                "From run bbbbbb: Left out 2 unreliable tests: t1, t2",
                "From run bbbbbb: 1 test file that does not seem to load this file was not tried.",
            ]
        );
        // Said once, also when more results come from the same run.
        let before = notes.clone();
        repeat_notes(&runs, &["bbbbbb".parse().unwrap()], &mut notes, false);
        assert_eq!(notes, before);
        // Only when each run that results come from found it.
        let (b, c) = ("bbbbbb".parse().unwrap(), "cccccc".parse().unwrap());
        assert!(no_test_loads_in(&runs, std::slice::from_ref(&c)));
        assert!(!no_test_loads_in(&runs, &[b, c]));
        assert!(!no_test_loads_in(&runs, &[]));
    }

    #[test]
    fn an_error_names_the_copy_that_stays() {
        let error = AuditError::CopyLeft {
            error: Box::new(Failure::Cancelled.into()),
            folder: PathBuf::from("/cache/chaos/sandboxes/7-ab"),
        };
        let text = error.to_string();
        assert!(text.starts_with("The audit was cancelled. "), "{text}");
        assert!(
            text.contains("still at /cache/chaos/sandboxes/7-ab."),
            "{text}"
        );
    }
}
