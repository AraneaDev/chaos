//! A vitest config in a folder above the package of the audited file. When it lists projects
//! and that package is in one of them, the tests of all its projects count, as long as none of
//! the package's own tests is lost that way.

use super::first_run::{asked, run_all};
use super::lane::Lane;
use super::{Context, Work};
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::typescript::runner::Runner;
use crate::typescript::session::{
    FileId, FirstRun, SessionError, SetupFile, State, TestFile, TestId, TestResult,
};
use crate::typescript::workspace::is_part;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How long one config gets to load, at most.
const LOOK_TIME: Duration = Duration::from_secs(60);
/// The same for the config of the package itself and its global setup together. A setup can have to
/// start a database.
const SETUP_TIME: Duration = Duration::from_secs(120);
/// The part of the time that is left which one run of the package's tests gets.
const PART: u32 = 4;
/// How many names a note has at most.
const NAMES: usize = 5;

/// The runner to use: `ctx.runner`, or the one from the nearest folder above whose config lists
/// the package and runs all of its tests as its own config does. Only vitest can tell what a
/// config lists and what comes of the tests, so it loads each of them in the copy, and runs the
/// tests of the package there and with its own config. Tells in `notes` which config it is when
/// there was a choice, and whose tests do not run. True as well when a config above that lists or
/// may list the package was not used.
pub(super) async fn choose(
    ctx: &Context<'_>,
    stop: &CancellationToken,
    notes: &mut Vec<String>,
) -> Result<(Runner, bool), Failure> {
    let shown = |path: &Path| {
        let top = &ctx.project.copy_root;
        path.strip_prefix(top).unwrap_or(path).display().to_string()
    };
    let mut runner = ctx.runner.clone();
    let package = shown(&runner.package_root);
    let above = std::mem::take(&mut runner.above);
    // A setup of a project can refuse the switches for their types. Here only the tests matter.
    let ctx = &Context {
        runner: &runner.clone(),
        instrumented: &ctx.instrumented.unchecked(),
        ..*ctx
    };
    let mut own = None;
    let mut unused = false;
    for above in above {
        let config = shown(&above.config);
        let higher = Runner {
            package_root: above.folder,
            config: Some(above.config),
            // A test run in that folder gets this, and nothing of what the script of the package
            // sets. Tests that need that fail there, so then the config is not used.
            script: above.script,
            ..runner.clone()
        };
        let there = match run_above(ctx, &higher, stop).await? {
            Above::Other => continue,
            Above::Unknown(why) => {
                unused = true;
                notes.push(format!(
                    "The vitest config {config} is not used, so if it lists the package \
                     {package}, tests of its other projects did not run. {why}"
                ));
                continue;
            }
            Above::Lists(there) => there,
        };
        notes.extend(above.notes);
        let why_not = match *there {
            Ok(there) => {
                let own = match &own {
                    Some(own) => own,
                    None => own.insert(run_own(ctx, stop).await?),
                };
                match &own.tests {
                    Ok(own) => lost(ctx, own, there, &higher, stop).await?,
                    Err(why) => Some(format!(
                        "nobody knows whether the tests of the package do the same there, because \
                         with its own config they {why}"
                    )),
                }
            }
            Err(why) => Some(format!("the tests of the package {why} there")),
        };
        let Some(why) = why_not else {
            let nothing = own.as_ref().and_then(|own| own.nothing.as_ref());
            let nothing =
                nothing.map(|why| format!(" On its own {why}, so nothing of it is lost."));
            notes.push(format!(
                "The tests ran with the vitest config {config}, because {package} is in one of \
                 the projects that it lists. The tests of its other projects count too.{} Set \
                 `runner_config` to use another config.",
                nothing.unwrap_or_default()
            ));
            // What is known of the package's own config and script does not count any more.
            notes.retain(|note| !runner.notes.contains(note));
            runner = higher;
            break;
        };
        unused = true;
        notes.push(format!(
            "The vitest config {config} lists the package {package}, but it is not used: {why}. \
             Set `runner_config` to use it all the same."
        ));
    }
    if is_part(&runner.package_root, &ctx.project.copy_root) {
        let package = shown(&runner.package_root);
        let with = match &runner.config {
            Some(config) => format!("with the config {}", shown(config)),
            None => "without a config".to_string(),
        };
        notes.push(format!(
            "Only the tests of the package {package} ran, {with}. Those of other packages in the \
             workspace did not, also when they use this file."
        ));
    }
    Ok((runner, unused))
}

/// What a config above says about the package.
enum Above {
    /// It lists no projects, or none with the package.
    Other,
    /// It does not load, for this reason.
    Unknown(String),
    /// It lists the package, and this came of the tests of that.
    Lists(Box<Tests>),
}

/// A run of tests without a mutant. The error is the end of a sentence about them.
type Tests = Result<FirstRun, String>;

/// Runs the tests of the package with the config of `higher`, when it lists that. One start of
/// vitest does both.
async fn run_above(
    ctx: &Context<'_>,
    higher: &Runner,
    stop: &CancellationToken,
) -> Result<Above, Failure> {
    let package = ctx.sandbox.path_of(&ctx.runner.package_root);
    in_lane(ctx, higher, stop, async |work, lane| {
        let limit = LOOK_TIME.min(work.bounds.left() / PART);
        let why = match lane.lists(&package, ctx.instrumented, limit).await {
            Ok(Ok(true)) => {
                let files = match ctx.settings.tests {
                    Some(_) => None,
                    None => Some(vec![ctx.runner.package_root.clone()]),
                };
                let tests = run_there(work, lane, files).await?;
                return Ok(Above::Lists(Box::new(tests)));
            }
            Ok(Ok(false)) => return Ok(Above::Other),
            Ok(Err(None)) => format!("It took longer than {} s to load.", limit.as_secs()),
            Ok(Err(Some(error))) => error.to_string(),
            Err(Halt::Failed(failure)) => return Err(failure),
            Err(Halt::Memory) => "There was not enough memory to load it.".to_string(),
            Err(Halt::Deadline) => "There was no time to load it.".to_string(),
        };
        Ok(Above::Unknown(why))
    })
    .await
}

/// What the package does without a config above.
struct Own {
    tests: Tests,
    /// Why no test of it can be lost, as the end of a sentence that begins with "On its own".
    nothing: Option<String>,
}

/// Why there are no results of tests.
enum Wrong {
    /// The config has no test file.
    NoTests,
    /// The config does not load, or its global setup fails, with this text.
    Config(String),
    /// The end of a sentence about the tests.
    Tests(String),
}

/// Runs the tests of the package with its own config.
async fn run_own(ctx: &Context<'_>, stop: &CancellationToken) -> Result<Own, Failure> {
    let none = |why: String| Own {
        tests: Ok(FirstRun::default()),
        nothing: Some(why),
    };
    in_lane(ctx, ctx.runner, stop, async |work, lane| {
        let limit = SETUP_TIME.min(work.bounds.left() / PART);
        match lane.set_up(ctx.instrumented, limit).await {
            Ok(Err(None)) => {
                let limit = limit.as_secs();
                return Ok(none(format!(
                    "the package was not ready after {limit} s, with its global setup"
                )));
            }
            Err(Halt::Failed(failure)) => return Err(failure),
            // With any other error the run does this again, and tells what is wrong.
            _ => {}
        }
        Ok(match run(work, lane, None).await? {
            Ok(tests) => {
                let passes = passed(&tests).next().is_some();
                let fails = !tests.tests.is_empty()
                    || !tests.errors.is_empty()
                    || !tests.unhandled.is_empty()
                    || !tests.failed_files.is_empty();
                let why = (tests.errors.iter().chain(&tests.unhandled)).next();
                let why = why.map(|error| format!(" ({})", first_line(&error.message)));
                let nothing = (!passes && fails).then(|| {
                    format!(
                        "no test of the package that uses this file passes{}",
                        why.unwrap_or_default()
                    )
                });
                Own {
                    tests: Ok(tests),
                    nothing,
                }
            }
            Err(Wrong::NoTests) => none("the package has no test file that can run".to_string()),
            Err(Wrong::Config(text)) => {
                let why = first_line(&text);
                none(format!("the package does not work ({why})"))
            }
            Err(Wrong::Tests(why)) => Own {
                tests: Err(why),
                nothing: None,
            },
        })
    })
    .await
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

/// Runs the tests of the package with a config above it.
async fn run_there(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    files: Option<Vec<PathBuf>>,
) -> Result<Tests, Failure> {
    Ok(match run(work, lane, files).await? {
        Ok(tests) => Ok(tests),
        // Whether that loses something depends on the tests with the own config. Test files that
        // are only not in the copy are another error.
        Err(Wrong::NoTests) => Ok(FirstRun::default()),
        Err(Wrong::Config(text)) => Err(format!("do not run ({text})")),
        Err(Wrong::Tests(why)) => Err(why),
    })
}

/// Runs these test files, or those that the settings name, or else all.
async fn run(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    files: Option<Vec<PathBuf>>,
) -> Result<Result<FirstRun, Wrong>, Failure> {
    let files = files.or_else(|| asked(work));
    let end = Instant::now() + work.bounds.left() / PART;
    let tests = |why: &str| Ok(Err(Wrong::Tests(why.to_string())));
    match run_all(work, lane, files.as_deref(), work.ctx.instrumented, end).await {
        Ok(Ok(first)) if first.signal.is_some() => tests("were stopped"),
        Ok(Ok(first)) => Ok(Ok(first)),
        Ok(Err(SessionError::NoTests(..))) => Ok(Err(Wrong::NoTests)),
        Ok(Err(SessionError::Load(_, text) | SessionError::NoSetup(_, text))) => {
            Ok(Err(Wrong::Config(text)))
        }
        Ok(Err(error)) => tests(&format!("do not run ({error})")),
        Err(Failure::TooSlowFor { .. }) => tests("take too long"),
        Err(Failure::NotEnoughMemory { .. }) => tests("need too much memory"),
        Err(failure) => Err(failure),
    }
}

/// Does `work` in the copy of the project with this runner. Nothing of it is left open.
async fn in_lane<T>(
    ctx: &Context<'_>,
    runner: &Runner,
    stop: &CancellationToken,
    look: impl AsyncFnOnce(&Work<'_>, &mut Lane<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let ctx = Context { runner, ..*ctx };
    let work = Work::new(&ctx, stop.clone());
    let mut lane = Lane::new(&work, 0, ctx.sandbox);
    let looking = async {
        let seen = look(&work, &mut lane).await;
        lane.close().await;
        seen
    };
    let seen = tokio::select! {
        biased;
        seen = looking => seen,
        () = work.bounds.watch.run() => unreachable!("it watches until it is dropped"),
    };
    work.bounds.check_left()?;
    if stop.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    seen
}

/// What would be lost of the package's own tests, as the reason not to use the config above.
async fn lost(
    ctx: &Context<'_>,
    own: &FirstRun,
    there: FirstRun,
    higher: &Runner,
    stop: &CancellationToken,
) -> Result<Option<String>, Failure> {
    let mut runs = vec![there];
    // The config of a package can name test files in another folder too.
    let package = &ctx.runner.package_root;
    let inside = package.strip_prefix(&ctx.project.copy_root);
    let inside = inside.unwrap_or(package);
    let mut far = files_of(own);
    far.extend(open_files(own));
    far.retain(|file| !file.starts_with(inside));
    if ctx.settings.tests.is_none() && !far.is_empty() {
        let top = &ctx.project.copy_root;
        let files = far.iter().map(|file| top.join(file)).collect();
        let more = in_lane(ctx, higher, stop, async |work, lane| {
            run_there(work, lane, Some(files)).await
        });
        match more.await? {
            Ok(more) => runs.push(more),
            Err(why) => return Ok(Some(format!("the tests of the package {why} there"))),
        }
    }
    Ok(difference(own, &runs))
}

/// The test files that use the audited file and have a test that passes. The others say nothing
/// about a mutant.
fn files_of(run: &FirstRun) -> BTreeSet<&Path> {
    let passed: HashSet<&Path> = passed(run).map(|test| test.id.file.as_path()).collect();
    let files = run.files.iter().map(|file| file.file.as_path());
    files.filter(|file| passed.contains(file)).collect()
}

/// The test files that failed before they could load the audited file, when no other loads it. One
/// of them may use it, so then nobody knows what the tests say about a mutant.
fn open_files(run: &FirstRun) -> Vec<&Path> {
    let failed = run.failed_files.iter().map(|(file, _)| file);
    let broken = run.errors.iter().filter_map(|error| error.file.as_ref());
    let all = failed.chain(broken).chain(&run.late_files);
    let open = all.filter(|_| !run.is_loaded()).map(PathBuf::as_path);
    open.collect::<BTreeSet<_>>().into_iter().collect()
}

fn passed(run: &FirstRun) -> impl Iterator<Item = &TestResult> {
    run.tests.iter().filter(|test| test.state == State::Passed)
}

/// Why `there` does not stand for `own`: a test file that is not run, one that fails, a test
/// that passes only in `own`, or code that only `own` reaches. What fails in `own` too is used
/// with neither, so it is not lost. vitest projects can have other names there, so those do not
/// count.
fn difference(own: &FirstRun, there: &[FirstRun]) -> Option<String> {
    let files = files_of(own);
    let ran: HashSet<&Path> = (there.iter().flat_map(|run| &run.ran))
        .map(|id| id.file.as_path())
        .collect();
    let open = open_files(own);
    let gone = (files.iter().chain(&open)).filter(|file| !ran.contains(*file));
    let gone: Vec<String> = gone.map(|file| file.display().to_string()).collect();
    if !gone.is_empty() {
        let verb = if gone.len() == 1 { "does" } else { "do" };
        return Some(format!("{} {verb} not run there", listed(&gone)));
    }

    let missing = not_passed(own, there);
    let tests = || there.iter().flat_map(|run| &run.tests);
    let fails_there = |id: &TestId| {
        let mut same = tests().filter(|test| name_of(&test.id) == name_of(id));
        same.find(|test| matches!(test.state, State::Failed | State::Unfinished))
    };
    let failed = missing.iter().filter_map(|id| fails_there(id));
    let failed = failed.map(|test| test.id.to_string());
    let broken = (there.iter())
        .flat_map(|run| &run.errors)
        .filter(|error| !own.errors.iter().any(|usual| usual.file == error.file))
        .filter_map(|error| error.file.as_deref())
        .filter(|file| files.contains(file))
        .map(|file| file.display().to_string());
    // These can say something else every time, so only whether there are any is compared.
    let unhandled = (there.iter())
        .flat_map(|run| &run.unhandled)
        .filter(|_| own.unhandled.is_empty())
        .map(|error| format!("{}: {}", error.name, error.message));
    let ended = (there.iter())
        .flat_map(|run| {
            let failed = run.failed_files.iter().map(|(file, _)| file);
            run.late_files.iter().chain(failed)
        })
        .chain(there.iter().flat_map(|run| &run.lost).map(|id| &id.file))
        .filter(|file| files.contains(file.as_path()))
        .map(|file| file.display().to_string());
    let mut fails: Vec<String> = Vec::new();
    for name in failed.chain(broken).chain(unhandled).chain(ended) {
        if !fails.contains(&name) {
            fails.push(name);
        }
    }
    if !fails.is_empty() {
        return Some(format!(
            "without any change to the code this fails there: {}",
            listed(&fails)
        ));
    }
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(ToString::to_string).collect();
        return Some(format!(
            "this runs with the config of the package and not there: {}",
            listed(&names)
        ));
    }

    if let Some(why) = checks_less(own, there, &files, &open) {
        return Some(why);
    }

    // Files that share a process reach things for each other.
    let shares = |file: &Path| {
        let all = there.iter().flat_map(|run| &run.files).chain(&own.files);
        all.filter(|one| one.file == file).any(|one| one.shared)
    };
    let all_there = reached(there, |_| true);
    let mut other: Vec<String> = Vec::new();
    for file in files {
        let wanted = reached(std::slice::from_ref(own), |one| one == file);
        let is_there = if shares(file) {
            wanted.is_subset(&all_there)
        } else {
            wanted.is_subset(&reached(there, |one| one == file))
        };
        if !is_there {
            other.push(file.display().to_string());
        }
    }
    if !other.is_empty() {
        let verb = if other.len() == 1 { "does" } else { "do" };
        return Some(format!(
            "{} {verb} not reach all of the same code there",
            listed(&other)
        ));
    }
    let outside: HashSet<u32> = own.outside.ids.iter().copied().collect();
    (!outside.is_subset(&all_there)).then(|| {
        "the config of the package or its global setup reaches code that is not reached there"
            .to_string()
    })
}

/// Why tests that pass in both can notice less in `there`: these test files have no setup file
/// there that `own` gives them, or errors that nothing catches do not count. A setup file is known
/// by its text, since the config above can have a copy of it somewhere else.
fn checks_less(
    own: &FirstRun,
    there: &[FirstRun],
    files: &BTreeSet<&Path>,
    open: &[&Path],
) -> Option<String> {
    let counts = |id: &&FileId| {
        let file = id.file.as_path();
        files.contains(file) || open.contains(&file)
    };
    let setups = |run: &'_ FirstRun, project: &str| -> Vec<SetupFile> {
        let all = run.checks.setups.iter();
        all.filter(|setup| setup.project == project)
            .cloned()
            .collect()
    };
    let mut gone = BTreeSet::new();
    for id in own.ran.iter().filter(counts) {
        let mut least: Option<Vec<SetupFile>> = None;
        for run in there {
            for same in run.ran.iter().filter(|one| one.file == id.file) {
                let has = setups(run, &same.project);
                let mut lost = setups(own, &id.project);
                lost.retain(|setup| !has.iter().any(|one| one.digest == setup.digest));
                if least.as_ref().is_none_or(|least| lost.len() < least.len()) {
                    least = Some(lost);
                }
            }
        }
        let names = least.into_iter().flatten().map(|setup| setup.file);
        gone.extend(names.map(|file| file.display().to_string()));
    }
    if !gone.is_empty() {
        let gone: Vec<String> = gone.into_iter().collect();
        return Some(format!(
            "the tests of the package do not get this setup file there, which can make them \
             fail: {}",
            listed(&gone)
        ));
    }
    let ignores = there.iter().any(|run| run.checks.ignores_unhandled);
    let has_tests = own.ran.iter().any(|id| counts(&id));
    (ignores && !own.checks.ignores_unhandled && has_tests).then(|| {
        "errors that nothing catches do not count there, because it sets \
         `dangerouslyIgnoreUnhandledErrors`"
            .to_string()
    })
}

/// The tests that pass in `own` and have none in `there` that passes for them.
fn not_passed<'a>(own: &'a FirstRun, there: &[FirstRun]) -> Vec<&'a TestId> {
    let exact = |id: &'_ TestId| (id.file.clone(), id.names.clone(), id.nth);
    let mut left: BTreeMap<_, Vec<&TestId>> = BTreeMap::new();
    for test in there.iter().flat_map(passed) {
        left.entry(exact(&test.id)).or_default().push(&test.id);
    }
    let mut missing: Vec<&TestId> = passed(own).map(|test| &test.id).collect();
    missing.retain(|id| (left.get_mut(&exact(id)).and_then(Vec::pop)).is_none());
    // Of the others a name can have changed. One that `own` knows by that name is another test.
    for test in own.tests.iter().filter(|test| test.state != State::Passed) {
        left.remove(&exact(&test.id));
    }
    let mut others: BTreeMap<_, usize> = BTreeMap::new();
    for id in left.into_values().flatten() {
        *others.entry(name_of(id)).or_default() += 1;
    }
    missing.retain(|id| match others.get_mut(&name_of(id)) {
        Some(count) if *count > 0 => {
            *count -= 1;
            false
        }
        _ => true,
    });
    missing
}

/// The mutants that tests which pass reach in these test files, and those that came by outside of
/// any file.
fn reached(runs: &[FirstRun], of: impl Fn(&Path) -> bool) -> HashSet<u32> {
    let tests = runs.iter().flat_map(passed);
    let tests = tests.filter(|test| of(&test.id.file));
    let files = runs.iter().flat_map(|run| {
        let used = files_of(run);
        let files = run.files.iter();
        files.filter(move |file: &&TestFile| used.contains(file.file.as_path()))
    });
    let files = files.filter(|file| of(&file.file));
    let outside = runs.iter().flat_map(|run| &run.outside.ids);
    (tests.flat_map(|test| &test.reached))
        .chain(files.flat_map(|file| &file.loading))
        .chain(outside)
        .copied()
        .collect()
}

/// What a test is known by under another config. A number in a name can be a time or a port, and
/// tests that differ in no more than that are counted.
fn name_of(id: &TestId) -> (&Path, Vec<String>) {
    let plain = |name: &String| name.chars().filter(|c| !c.is_ascii_digit()).collect();
    (&id.file, id.names.iter().map(plain).collect())
}

fn listed(names: &[String]) -> String {
    let text = names[..names.len().min(NAMES)].join(", ");
    match names.len().saturating_sub(NAMES) {
        0 => text,
        more => format!("{text} and {more} more"),
    }
}

#[cfg(test)]
mod tests;
