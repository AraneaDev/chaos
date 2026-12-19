//! Runs the steps of an audit in order: locate, settings, project, find, sandbox,
//! instrument, select, test, report. It prints nothing, so a command and a tool can both
//! use it.

use crate::config::{Settings, UserSettings, load_settings};
use crate::find::{FindError, FindOptions, Found};
use crate::mutant::{Mutant, Skipped};
use crate::project::{Language, Project, SetupError, locate, open_project};
use crate::python::compiler::Compiler;
use crate::python::instrument::{DecodeError, LeftOut, decode_source, instrument, instrument_for};
use crate::python::parse::NoStack;
use crate::python::select::select_tests;
use crate::report::{Facts, LineRange, Report};
use crate::sandbox::Sandbox;
use crate::schedule::{Context, Failure, Progress, Results, test_mutants};
use crate::typescript::runner::{Runner, RunnerKind, find_runner};
use crate::{python, typescript};
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Whether a number that is the default value of a parameter is marked as one, for its own
/// hint in the report. The number is mutated either way. Not a setting.
const NUMBER_DEFAULTS: bool = true;

/// What to audit. Anything that is `None` comes from `chaos.toml`, else the defaults.
#[derive(Debug, Clone)]
pub struct AuditRequest {
    pub file: PathBuf,
    pub lines: Option<RangeInclusive<u32>>,
    pub strings: Option<bool>,
    pub max_survivors: Option<usize>,
    /// For the whole audit, from its start.
    pub time_limit: Option<Duration>,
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
    #[error("The tests of {} run with jest. Chaos can only test changes with vitest so far. `chaos audit <file> --list` prints them. When the project has vitest too, set `runner = \"vitest\"` in chaos.toml.", .0.display())]
    OnlyListed(PathBuf),
    #[error("{0}")]
    NoStack(#[from] NoStack),
    #[error("{0}")]
    Failed(#[from] Failure),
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
    fn noted(self, notes: &[String]) -> AuditError {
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
    pub mutants: Vec<Mutant>,
    pub skipped: Vec<Skipped>,
    /// Found but impossible to switch, so an audit would not test them, with the reason.
    pub left_out: Vec<(Mutant, &'static str)>,
}

/// What `chaos audit --list` shows. Settings come from `chaos.toml` like for an audit, but
/// no interpreter is looked for, because nothing runs.
pub fn list(request: &AuditRequest, user: &UserSettings) -> Result<Listing, AuditError> {
    let location = locate(&request.file, user)?;
    let mut settings = load_settings(&location.root)?;
    if let Some(strings) = request.strings {
        settings.strings = strings;
    }
    let language = location.language;
    let (source, found) = read_and_find(
        &location.file,
        language,
        &settings,
        request.lines.clone(),
        &|| false,
    )?;
    let file = shown_name(&location.file, &location.root);
    // Whether a mutant can be switched depends on the source alone, so writing the switches
    // in memory tells which ones an audit would leave out, without running anything.
    let left_out = match language {
        Language::Python => instrument(&source, &found.mutants, "list", Path::new("/"))?.left_out,
        Language::TypeScript => switch_in(&source, &location.file, &found, "list").left_out,
    };
    let reasons: HashMap<u32, &'static str> = left_out.iter().map(|l| (l.id, l.reason)).collect();
    let (mut mutants, mut left_out) = (Vec::new(), Vec::new());
    for mutant in found.mutants {
        match reasons.get(&mutant.id) {
            Some(reason) => left_out.push((mutant, *reason)),
            None => mutants.push(mutant),
        }
    }
    Ok(Listing {
        file,
        mutants,
        skipped: found.skipped,
        left_out,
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

fn shown_name(file: &Path, root: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .display()
        .to_string()
}

/// Reads the file and finds its mutants, the one way both an audit and a list do it. For
/// `time_is_up` see `find_mutants_until`.
fn read_and_find(
    file: &Path,
    language: Language,
    settings: &Settings,
    lines: Option<RangeInclusive<u32>>,
    time_is_up: &(dyn Fn() -> bool + Sync),
) -> Result<(String, Found), AuditError> {
    let bytes = std::fs::read(file).map_err(|source| AuditError::Read {
        file: file.to_path_buf(),
        source,
    })?;
    let decoded = match language {
        Language::Python => decode_source(&bytes),
        Language::TypeScript => String::from_utf8(bytes).map_err(|_| DecodeError::Invalid),
    };
    let source = decoded.map_err(|error| AuditError::Decode {
        file: file.to_path_buf(),
        error,
    })?;
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        lines,
        number_defaults: NUMBER_DEFAULTS,
    };
    let found = match language {
        Language::Python => python::find::find_mutants_until(&source, &options, time_is_up),
        Language::TypeScript => typescript::find::find_mutants(&source, file, &options),
    }
    .map_err(|error| {
        let file = file.to_path_buf();
        AuditError::Find { file, error }
    })?;
    Ok((source, found))
}

pub async fn audit(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(Progress),
) -> Result<Report, AuditError> {
    // The limit covers everything, so the clock starts here.
    let began = Instant::now();
    let location = locate(&request.file, user)?;
    let mut notes = location.notes.clone();
    audit_located(request, user, stop, progress, began, location, &mut notes)
        .await
        .map_err(|error| error.noted(&notes))
}

/// The audit once the file is located. `notes` holds the notes about the copy so far, so
/// that a failure can carry them.
async fn audit_located(
    request: AuditRequest,
    user: &UserSettings,
    stop: CancellationToken,
    progress: impl Fn(Progress),
    began: Instant,
    location: crate::project::Location,
    notes: &mut Vec<String>,
) -> Result<Report, AuditError> {
    let language = location.language;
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
    let deadline = began + settings.time_limit;
    let project = blocking({
        let settings = settings.clone();
        let user = user.clone();
        move || open_project(location, &settings, &user)
    })
    .await??;
    notes.clone_from(&project.notes);
    // A large file takes a while, and the runtime may have to answer somebody meanwhile.
    let (source, found) = blocking({
        let (file, settings) = (project.file.clone(), settings.clone());
        let (lines, stop) = (request.lines.clone(), stop.clone());
        move || {
            let time_is_up = || stop.is_cancelled() || Instant::now() >= deadline;
            read_and_find(&file, language, &settings, lines, &time_is_up)
        }
    })
    .await??;
    check(&stop)?;

    let shown = shown_name(&project.file, &project.root);
    let lines = request.lines.as_ref().map(|r| LineRange {
        from: *r.start(),
        to: *r.end(),
    });
    // A macro, not a closure: a closure cannot tell that each use borrows something new.
    macro_rules! facts {
        ($results:expr, $left_out:expr, $seconds:expr) => {
            Facts {
                file: shown.clone(),
                seconds: $seconds,
                strings: settings.strings,
                lines,
                max_survivors: settings.max_survivors,
                mutants: &found.mutants,
                skipped: &found.skipped,
                left_out: $left_out,
                results: $results,
            }
        };
    }
    if found.mutants.is_empty() {
        // Nothing to switch, so there is nothing to copy or run.
        progress(Progress { done: 0, total: 0 });
        let mut report = Report::build(&facts!(None, &[], began.elapsed().as_secs()));
        report.notes = notes.clone();
        return Ok(report);
    }

    let runner = match language {
        Language::Python => None,
        Language::TypeScript => Some(runner_for(&project, &settings, notes).await?),
    };
    let sandbox = blocking({
        let project = project.clone();
        let exclude = settings.exclude.clone();
        move || Sandbox::create(&project, &exclude)
    })
    .await??;
    notes.extend(sandbox.large_copy_note());
    // Whatever happens in the steps, the copy of the project is deleted below, before the
    // caller prints anything, and a copy that stays is named in the result.
    let outcome = async {
        check(&stop)?;
        let steps = Steps {
            project: &project,
            settings: &settings,
            sandbox: &sandbox,
            source: &source,
            found: &found,
            token: &random_token(),
            deadline,
        };
        let (results, left_out) = match &runner {
            None => steps.python(stop, progress).await?,
            Some(runner) => steps.typescript(runner, stop, progress, notes).await?,
        };
        let report = Report::build(&facts!(
            Some(&results),
            &left_out,
            began.elapsed().as_secs()
        ));
        Ok::<Report, AuditError>(report)
    }
    .await;
    // Deleting a large copy takes a while, and must not hold up the runtime's thread.
    let left = blocking(move || sandbox.delete()).await?;
    match (outcome, left) {
        (Ok(mut report), left) => {
            report.sandbox_left_behind = left.map(|folder| folder.display().to_string());
            report.notes = notes.clone();
            Ok(report)
        }
        (Err(error), Some(folder)) => Err(AuditError::CopyLeft {
            error: Box::new(error),
            folder,
        }),
        (Err(error), None) => Err(error),
    }
}

/// The runner of a TypeScript project, with what the person should know about it.
async fn runner_for(
    project: &Project,
    settings: &Settings,
    notes: &mut Vec<String>,
) -> Result<Runner, AuditError> {
    let (opened, settings) = (project.clone(), settings.clone());
    let runner = blocking(move || find_runner(&opened, &settings)).await??;
    if runner.kind == RunnerKind::Jest {
        return Err(AuditError::OnlyListed(project.file.clone()));
    }
    notes.extend(runner.notes.iter().cloned());
    if typescript::workspace::is_part(&runner.package_root, &project.copy_root) {
        let package = shown_name(&runner.package_root, &project.copy_root);
        notes.push(format!(
            "Only the tests of the package {package} ran. Those of other packages in the workspace did not, also when they use this file."
        ));
    }
    Ok(runner)
}

/// The steps from the copy to the results, which differ by language.
struct Steps<'a> {
    project: &'a Project,
    settings: &'a Settings,
    sandbox: &'a Sandbox,
    source: &'a str,
    found: &'a Found,
    token: &'a str,
    deadline: Instant,
}

impl Steps<'_> {
    async fn python(
        self,
        stop: CancellationToken,
        progress: impl Fn(Progress),
    ) -> Result<(Results, Vec<LeftOut>), AuditError> {
        let deadline = self.deadline;
        let instrumented = blocking({
            let (python, source) = (self.project.python.clone(), self.source.to_string());
            let (mutants, token) = (self.found.mutants.clone(), self.token.to_string());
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
            source: self.source,
            instrumented: &instrumented,
            token: self.token,
            mutants: &self.found.mutants,
            selection: &selection,
            settings: self.settings,
            deadline,
            machine: &crate::limits::Machine::now,
        };
        let results = test_mutants(&context, stop, progress).await?;
        Ok((results, instrumented.left_out))
    }

    async fn typescript(
        self,
        runner: &Runner,
        stop: CancellationToken,
        progress: impl Fn(Progress),
        notes: &mut Vec<String>,
    ) -> Result<(Results, Vec<LeftOut>), AuditError> {
        let instrumented = blocking({
            let (source, file) = (self.source.to_string(), self.project.file.clone());
            let (found, token) = (self.found.clone(), self.token.to_string());
            move || switch_in(&source, &file, &found, &token)
        })
        .await?;
        check(&stop)?;
        notes.extend(instrumented.notes.iter().cloned());
        let context = typescript::schedule::Context {
            project: self.project,
            runner,
            sandbox: self.sandbox,
            source: self.source,
            instrumented: &instrumented,
            token: self.token,
            mutants: &self.found.mutants,
            settings: self.settings,
            deadline: self.deadline,
            machine: &crate::limits::Machine::now,
        };
        let results = typescript::schedule::test_mutants(&context, stop, progress, notes).await?;
        Ok((results, instrumented.left_out))
    }
}

fn check(stop: &CancellationToken) -> Result<(), AuditError> {
    if stop.is_cancelled() {
        return Err(Failure::Cancelled.into());
    }
    Ok(())
}

/// Runs `work` where it may block. It is always waited for, so what it makes is dropped
/// here and never left behind when the audit is cancelled.
async fn blocking<T: Send + 'static>(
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
