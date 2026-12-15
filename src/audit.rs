//! Runs the steps of an audit in order: locate, settings, project, find, sandbox,
//! instrument, select, test, report. It prints nothing, so a command and a tool can both
//! use it.

use crate::config::{UserSettings, load_settings};
use crate::project::{Project, SetupError, git, locate, open_project};
use crate::python::find::{FindError, FindOptions, find_mutants};
use crate::python::instrument::{DecodeError, decode_source, instrument};
use crate::python::parse::NoStack;
use crate::python::select::select_tests;
use crate::report::{Facts, LineRange, Report};
use crate::sandbox::Sandbox;
use crate::schedule::{Context, Failure, Progress, test_mutants};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Whether a number that is the default value of a parameter is mutated. Off until the
/// loading mutants it adds are judged to be worth their time: a default at module or
/// class level needs its own pytest start. Not a setting, so one line switches it.
const NUMBER_DEFAULTS: bool = false;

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
    #[error("{0}")]
    NoStack(#[from] NoStack),
    #[error("{0}")]
    Failed(#[from] Failure),
    #[error("a step of the audit stopped unexpectedly: {0}")]
    Internal(String),
    #[error(
        "{error}\n\nOnly the files git keeps were copied, and the output names files that git ignores: {}. If the tests need them, list them in `copy_also` in chaos.toml, for example copy_also = [{}].",
        .files.join(", "),
        .files.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>().join(", ")
    )]
    IgnoredFilesNeeded {
        error: Box<AuditError>,
        files: Vec<String>,
    },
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
    let bytes = std::fs::read(&project.file).map_err(|source| AuditError::Read {
        file: project.file.clone(),
        source,
    })?;
    let source = decode_source(&bytes).map_err(|error| AuditError::Decode {
        file: project.file.clone(),
        error,
    })?;
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        lines: request.lines.clone(),
        number_defaults: NUMBER_DEFAULTS,
    };
    let found = find_mutants(&source, &options).map_err(|error| AuditError::Find {
        file: project.file.clone(),
        error,
    })?;
    check(&stop)?;

    let shown = project
        .file
        .strip_prefix(&project.root)
        .unwrap_or(&project.file)
        .display()
        .to_string();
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

    let sandbox = blocking({
        let project = project.clone();
        let exclude = settings.exclude.clone();
        move || Sandbox::create(&project, &exclude)
    })
    .await??;
    // Whatever happens in the steps, the copy of the project is deleted below, before the
    // caller prints anything, and a copy that stays is named in the result.
    let outcome = async {
        check(&stop)?;
        let token = random_token();
        let instrumented = instrument(&source, &found.mutants, &token, sandbox.runtime_dir())?;
        let selection = blocking({
            let project = project.clone();
            let settings = settings.clone();
            move || select_tests(&project, &settings)
        })
        .await??;
        check(&stop)?;

        let context = Context {
            project: &project,
            sandbox: &sandbox,
            source: &source,
            instrumented: &instrumented,
            token: &token,
            mutants: &found.mutants,
            selection: &selection,
            settings: &settings,
            deadline,
            machine: &crate::limits::Machine::now,
        };
        let results = test_mutants(&context, stop, progress).await?;
        let report = Report::build(&facts!(
            Some(&results),
            &instrumented.left_out,
            began.elapsed().as_secs()
        ));
        Ok::<Report, AuditError>(report)
    }
    .await;
    let outcome = match outcome {
        Err(error) => Err(hint_copy_also(error, &project).await),
        ok => ok,
    };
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

/// When the tests could not run in a copy limited to what git keeps, and their output
/// names a file git ignores, says so with the setting that copies it.
async fn hint_copy_also(error: AuditError, project: &Project) -> AuditError {
    let output = match &error {
        AuditError::Failed(Failure::TestsFail { output, .. }) => output.clone(),
        AuditError::Failed(Failure::CannotCollect { text }) => text.clone(),
        _ => return error,
    };
    if project.kept.is_none() {
        return error;
    }
    let top = project.copy_root.clone();
    // What the copy leaves out anyway, such as a virtual environment, is no news, and
    // tracebacks name it all the time.
    let listing = blocking(move || {
        git::ignored_files(&top).map(|found| {
            let always_out = crate::sandbox::Rules::new(&[], None);
            found
                .into_iter()
                .filter(|rel| {
                    let path = top.join(rel);
                    !always_out.skips(rel, &path, path.is_dir())
                })
                .collect::<Vec<_>>()
        })
    });
    let Ok(Ok(ignored)) = listing.await else {
        return error;
    };
    let root_rel = project
        .root
        .strip_prefix(&project.copy_root)
        .unwrap_or(Path::new(""));
    let named = git::named_in(&output, &ignored, root_rel);
    if named.is_empty() {
        return error;
    }
    AuditError::IgnoredFilesNeeded {
        error: Box::new(error),
        files: named.iter().map(|f| f.display().to_string()).collect(),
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
