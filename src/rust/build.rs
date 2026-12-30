//! Builds the project once with all changes in it, takes out those that do not compile, and gives
//! the test programs.
//!
//! Each round is the real build of the programs and the tests, not a `cargo check`: it stops at the
//! same errors, and when it passes there is nothing left to do.
//!
//! Tried with cargo 1.94.1 and 1.100.1, on Linux:
//!
//! - `cargo build --lib --bins --tests --keep-going` and `cargo test --no-run --no-fail-fast` report
//!   the same errors: those of a library and of its unit tests in one round, those of what needs the
//!   library in the next. Only the first one always builds the program without tests too.
//!   With `--profile test` it leaves nothing to build for `cargo test`, and without it everything.
//! - A script as `target.<triple>.runner` is started with the folder, the arguments and the
//!   environment of a test program, `[env]` and `LD_LIBRARY_PATH` included. `cargo test --no-run -v`
//!   shows the runner of the project.
//! - `rustflags` of a file given with `--config` are added to those of the project. Of a single value
//!   the last file wins. By the documentation of cargo they also win over an environment variable.
//! - An empty `RUSTC_WRAPPER` turns off a wrapper from the environment and from a config file.
//! - The program for an integration test, `target/debug/a`, is overwritten by the next build. So the
//!   unchanged file is built in a folder of its own.

mod doc_tests;
mod edits;
mod errors;
mod folder;
mod lints;
mod names;
mod proof;
mod rounds;
mod wrapper;

use super::cargo::{Program, Workspace};
use super::instrument::{
    Instrumented, KEEPS_CONST, NO_COMPILE, NO_COMPILE_BEHIND, Without, instrument,
};
use crate::config::Settings;
use crate::find::Found;
use crate::sandbox::Sandbox;
pub use crate::schedule::bounds::{Bounds, Halt};
use crate::switches::LeftOut;
pub use doc_tests::{DocTest, DocTests, Examples, doc_tests, fail_without_changes, has_doc_tests};
pub use doc_tests::{run_without_changes, shows_example, without_const};
use errors::Fault;
pub(crate) use folder::{BUILDS_DIR, remove_left_behind};
pub use folder::{BuildFolder, BuildFolders};
use lints::Warning;
use names::ConstNames;
use rounds::{Known, MOST_ROUNDS, Next, Search};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
pub use wrapper::target_of_build;
use wrapper::{Cargo, Holds, Round, cannot_prepare};

/// Reasons in `Built::left_out`. Only this one makes a change invalid, so that it does not count in
/// the score: with no other change in its function it does not build, and neither does the edit without
/// a switch. Or only the edit does not, when a lint of the compiler refuses it. All others say that it
/// was not measured.
/// There are two more, of `instrument`, for what a constant uses and for a place where the switch
/// can be what does not compile.
pub const DOES_NOT_COMPILE: &str = "it does not compile";
/// It has failed with others in, and nothing has shown that it also fails without them.
pub const NOT_WITH_OTHERS: &str = "it does not compile together with another change";
/// There was no round left to try it alone.
pub const NOT_TRIED: &str = "not tried: the build failed with it and others together";
/// The same, because there was no time left.
pub const NO_TIME_TO_TRY: &str =
    "no time to try it alone: the build failed with it and others together";
/// Without a switch it is fine, or there was no round left to see that. See `edits`.
pub const NO_SWITCH_HERE: &str = "a switch does not compile here";
/// The same, when the time was up before that was seen, or cargo or the linker failed.
pub const NO_EDIT_SEEN: &str = "a switch does not compile here, and it was not tried without one";
/// There was no time left to see what the project allows, or it is code that runs during the build.
pub const CAN_BE_REFUSED: &str =
    "the compiler can refuse it, and it was not tried without a switch to see that";
pub const NOT_COMPILED_HERE: &str = "not compiled here: another system or a feature that is off";

const NOT_BUILT: &str =
    "no `mod` in the package names it, or only for another system or with a feature that is off";
const ONLY_READ: &str =
    "it is only read as text, or all of it is for another system or a feature that is off";
/// Whether a change that was not measured for this reason is not measured the next time either, when
/// nothing in the project has changed. What the time or the load of the machine has a part in is not
/// here, nor is a fault.
pub(crate) fn is_lasting(reason: &str) -> bool {
    is_of_build(reason) || super::instrument::is_of_source(reason)
}

/// Whether only the build gives this reason.
pub(crate) fn is_of_build(reason: &str) -> bool {
    [
        DOES_NOT_COMPILE,
        NOT_WITH_OTHERS,
        NOT_TRIED,
        NO_SWITCH_HERE,
        NOT_COMPILED_HERE,
        NO_COMPILE_BEHIND,
        KEEPS_CONST,
    ]
    .contains(&reason)
}

/// The warnings that name the switches can be among what could not be read.
const NOT_KNOWN: &str = "not known whether it was compiled: some messages of cargo cannot be read";
/// Of the errors, for a message.
const MOST_TEXT: usize = 4000;

/// The project with all changes that compile.
#[derive(Debug)]
pub struct Built {
    /// What is in the copy now.
    pub instrumented: Instrumented,
    /// Those of `Workspace::chosen` that have tests, in the order of `cargo test`. What it only runs
    /// by name comes last.
    pub programs: Vec<Program>,
    /// The names of those that need a feature that is off, which `cargo test` passes over too.
    pub not_built: Vec<String>,
    /// Those of the build, with their reason, in id order. The ones of `instrument` are in
    /// `instrumented`. One that is not compiled here still has a switch in the source.
    pub left_out: Vec<LeftOut>,
    /// How many builds it took until this one.
    pub rounds: usize,
    /// Messages of cargo about the last build that could not be read.
    pub unread: usize,
    pub took: Duration,
}

pub struct BuildContext<'a> {
    pub workspace: &'a Workspace,
    pub sandbox: &'a Sandbox,
    /// The audited file, in the project.
    pub file: &'a Path,
    pub source: &'a str,
    pub found: &'a Found,
    pub token: u32,
    pub folder: &'a BuildFolder,
    /// From `helper::compile`, for `target_of_build`.
    pub helper: &'a Path,
    /// Somebody has to run its `watch` meanwhile.
    pub bounds: &'a Bounds<'a>,
    pub settings: &'a Settings,
}

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("The project does not build, also without a change:\n{text}")]
    DoesNotBuild { text: String },
    #[error(
        "The project builds, and the copy that Chaos has prepared does not. This is a fault in Chaos:\n{text}"
    )]
    BrokenByChaos { text: String },
    /// Rustdoc stops before it comes to them.
    #[error("{text}")]
    NoDocTests { text: String },
    #[error(
        "The build needs a crate that is not on this machine, and Chaos does not download any: {said}. Run `cargo fetch` in {} and start the audit again.",
        .folder.display()
    )]
    MissingCrate { said: String, folder: PathBuf },
    #[error(
        "The file is only compiled for tests, so no test has to notice a change in it. Audit the code that the tests are for."
    )]
    OnlyForTests,
    #[error("Cargo builds the package without this file: {why}.")]
    NotBuilt { why: &'static str },
    #[error(
        "Building the project took too long: it may use half of the time limit. Set a higher `time_limit` in chaos.toml."
    )]
    TooSlow,
    #[error(
        "There is not enough memory to build the project, also with one job at a time. Close other programs and start the audit again."
    )]
    NoMemory,
    #[error("{}", halt_text(.0))]
    Halt(Halt),
}

fn halt_text(halt: &Halt) -> String {
    match halt {
        Halt::Deadline => BuildError::TooSlow.to_string(),
        Halt::Memory => BuildError::NoMemory.to_string(),
        Halt::Failed(failure) => failure.to_string(),
    }
}

/// Builds the changes of the file into the project, round after round until all that is left
/// compiles, and leaves the changed file in the copy. Takes at most half of the time limit, and
/// looks for more changes that can stay for half of that, from the end of the first round on.
pub async fn build(ctx: &BuildContext<'_>) -> Result<Built, BuildError> {
    let began = Instant::now();
    let time = ctx.settings.time_limit / 2;
    prepare_copy(ctx).await.map_err(cannot_prepare)?;
    let target = ctx.folder.path().to_path_buf();
    let cargo = Cargo::new(ctx, target, began + time).await;
    let mut cargo = cargo.map_err(cannot_prepare)?;
    let input = Arc::new((ctx.source.to_string(), ctx.found.clone()));
    let mut written = write(ctx, &input, &Without::default()).await?;
    // The first one has taken nothing out, so what it leaves out is no matter of the build.
    let without_switch = ids(&written.left_out);
    let mut search = new_search(&input, &written).await?;
    let mut first_end = None;
    let mut has_own_levels = false;
    let mut round = loop {
        put(ctx, &written.source)?;
        (cargo.use_levels_of_project(has_own_levels)).map_err(cannot_prepare)?;
        let round_began = Instant::now();
        let round = cargo.build().await?;
        let first_end = *first_end.get_or_insert_with(Instant::now);
        let has_time = may_try(
            time,
            began.elapsed(),
            first_end.elapsed(),
            // The first one also builds the dependencies, so it says nothing of the next ones.
            (search.rounds() > 0).then(|| round_began.elapsed()),
        );
        let faults = (!round.is_built).then(|| faults(&cargo, &round));
        if round.is_built {
            search.doubt(doubted(&cargo, &round, &written));
        }
        if round.is_built && cargo.runs_file(&round.artifacts) {
            search.make_no_edits();
        }
        let next = search.after(faults.as_ref(), &written, has_time);
        has_own_levels = next == Next::Lint;
        match next {
            Next::Build => written = write(ctx, &input, &search.without()).await?,
            Next::Edit => written = edit(ctx, &input, search.edits(), false).await?,
            Next::Lint => {
                written = edit(ctx, &input, search.refusals().next(), true).await?;
            }
            Next::Done => break round,
            Next::Unexplained => {
                let text = text_of(&faults.unwrap_or_default(), &round);
                return Err(unexplained(ctx, &mut cargo, text).await);
            }
        }
    };
    match cargo.holds_file(&round.artifacts) {
        Holds::Nowhere => return Err(BuildError::NotBuilt { why: NOT_BUILT }),
        Holds::OnlyTests => return Err(BuildError::OnlyForTests),
        Holds::Program => {}
    }
    let mut compiled = compiled(&cargo, &round, &written);
    if compiled.is_empty() && !written.switched.is_empty() && round.unread == 0 {
        if !is_code(ctx, &mut cargo, &written).await? {
            return Err(BuildError::NotBuilt { why: ONLY_READ });
        }
        put(ctx, &written.source)?;
        round = cargo.build().await?;
        if !round.is_built {
            let text = text_of(&faults(&cargo, &round), &round);
            return Err(unexplained(ctx, &mut cargo, text).await);
        }
        compiled = self::compiled(&cargo, &round, &written);
    }
    let elsewhere = if round.unread > 0 {
        NOT_KNOWN
    } else {
        NOT_COMPILED_HERE
    };
    let (programs, not_built) = cargo.programs(&round.artifacts).await?;
    let (instrumented, left_out) =
        sort_out(written, &without_switch, &search, &compiled, elsewhere);
    Ok(Built {
        instrumented,
        programs,
        not_built,
        left_out,
        rounds: search.rounds(),
        unread: round.unread,
        took: began.elapsed(),
    })
}

/// Whether more can be tried in the `time` for the whole build, of which `spent` is over, and
/// `searched` since the first round. A round that is stopped ends all, so when it is known how long
/// the last one took there has to be room for the next ones.
fn may_try(time: Duration, spent: Duration, searched: Duration, last: Option<Duration>) -> bool {
    searched < time / 2 && spent + 3 * last.unwrap_or_default() < time
}

async fn new_search(
    input: &Arc<(String, Found)>,
    written: &Instrumented,
) -> Result<Search, BuildError> {
    let input = Arc::clone(input);
    let reading = move || {
        let (source, mutants) = (&input.0, &input.1.mutants);
        Known {
            names: ConstNames::of(source),
            replaceable: edits::replaceable(mutants),
            leaking: proof::leaking(source, mutants),
            closed: proof::closed(source, mutants),
            patterns: edits::patterns(mutants),
        }
    };
    let known = tokio::task::spawn_blocking(reading).await;
    let known = known.map_err(|error| cannot_prepare(io::Error::other(error)))?;
    Ok(Search::new(written, known, MOST_ROUNDS))
}

/// Whether the compiler reads the file as code, and not only with `include_str!`. For when it has
/// compiled no switch of it, which is also so when each of them is for another system.
async fn is_code(
    ctx: &BuildContext<'_>,
    cargo: &mut Cargo<'_>,
    written: &Instrumented,
) -> Result<bool, BuildError> {
    let end = written.source.len();
    let probe = "\nfn chaos_probe() { ::chaos_rt::on(0); }\n";
    put(ctx, &format!("{}{probe}", written.source))?;
    let round = cargo.build().await?;
    let is_file = cargo.is_audited_file();
    let mut places = (round.said.iter()).flat_map(|said| said.switch_places(&is_file));
    Ok(!round.is_built || round.unread > 0 || places.any(|(start, _)| start > end))
}

/// The unchanged file, for tests that fail without a change. Puts the changed one back afterwards.
/// The programs are beside those of `build`, which stay as they are.
pub async fn build_original(ctx: &BuildContext<'_>) -> Result<Vec<Program>, BuildError> {
    let end = Instant::now() + ctx.settings.time_limit / 2;
    with_original(ctx, end, async |cargo| {
        let round = cargo.build().await?;
        if !round.is_built {
            return Err(does_not_build(ctx, cargo, &round));
        }
        Ok(cargo.programs(&round.artifacts).await?.0)
    })
    .await
}

/// Does this with the unchanged file in the copy, in the folder for it.
async fn with_original<T>(
    ctx: &BuildContext<'_>,
    end: Instant,
    work: impl AsyncFnOnce(&mut Cargo<'_>) -> Result<T, BuildError>,
) -> Result<T, BuildError> {
    let changed = std::fs::read_to_string(ctx.sandbox.path_of(ctx.file)).map_err(cannot_prepare)?;
    let copied = tokio::task::spawn_blocking(ctx.folder.for_original()).await;
    let copied = copied.map_err(|error| cannot_prepare(io::Error::other(error)))?;
    let target = copied.map_err(cannot_prepare)?;
    let cargo = Cargo::new(ctx, target, end).await;
    let mut cargo = cargo.map_err(cannot_prepare)?;
    put(ctx, ctx.source)?;
    let done = work(&mut cargo).await;
    put(ctx, &changed)?;
    done
}

fn ids(left_out: &[LeftOut]) -> BTreeSet<u32> {
    left_out.iter().map(|left_out| left_out.id).collect()
}

fn put(ctx: &BuildContext<'_>, source: &str) -> Result<(), BuildError> {
    (ctx.sandbox.replace_file(ctx.file, source)).map_err(cannot_prepare)
}

async fn write(
    ctx: &BuildContext<'_>,
    input: &Arc<(String, Found)>,
    without: &Without,
) -> Result<Instrumented, BuildError> {
    let (input, without) = (Arc::clone(input), without.clone());
    let (token, edition) = (ctx.token, ctx.workspace.edition);
    let writing = move || instrument(&input.0, &input.1, &without, token, edition);
    let written = tokio::task::spawn_blocking(writing).await;
    written.map_err(|error| cannot_prepare(io::Error::other(error)))
}

/// As `write`, with edits of some of these changes and without a switch.
async fn edit(
    ctx: &BuildContext<'_>,
    input: &Arc<(String, Found)>,
    changes: BTreeSet<u32>,
    all: bool,
) -> Result<Instrumented, BuildError> {
    let input = Arc::clone(input);
    let (token, edition) = (ctx.token, ctx.workspace.edition);
    let editing = move || edits::make(&input.0, &input.1, &changes, all, token, edition);
    let made = tokio::task::spawn_blocking(editing).await;
    made.map_err(|error| cannot_prepare(io::Error::other(error)))
}

/// Errors of the round. Most come twice, from the program and from its tests.
fn faults(cargo: &Cargo<'_>, round: &Round) -> BTreeSet<Fault> {
    let is_file = cargo.is_audited_file();
    let said = round.said.iter();
    said.filter_map(|said| said.fault(&is_file)).collect()
}

fn compiled(cargo: &Cargo<'_>, round: &Round, written: &Instrumented) -> BTreeSet<u32> {
    let is_file = cargo.is_audited_file();
    let said = round.said.iter();
    said.filter_map(|said| said.compiled_switch(&is_file, &written.pieces))
        .collect()
}

fn doubted(cargo: &Cargo<'_>, round: &Round, written: &Instrumented) -> BTreeSet<Warning> {
    let is_file = cargo.is_audited_file();
    let said = round.said.iter();
    said.filter_map(|said| said.doubted(&is_file, &written.pieces))
        .collect()
}

/// The errors as the compiler shows them, or else what cargo says, and how much of it is missing.
fn text_of(faults: &BTreeSet<Fault>, round: &Round) -> String {
    let mut text = String::new();
    for fault in faults {
        if text.len() + fault.text.len() > MOST_TEXT && !text.is_empty() {
            break;
        }
        text.push_str(fault.text.trim());
        text.push('\n');
    }
    if text.is_empty() {
        text.push_str(&round.text);
    }
    if round.unread > 0 {
        text.push_str(&format!(
            "\n{} messages of cargo could not be read.",
            round.unread
        ));
    }
    text.trim().to_string()
}

/// Tells whose fault an error is that no change explains.
async fn unexplained(ctx: &BuildContext<'_>, cargo: &mut Cargo<'_>, text: String) -> BuildError {
    if let Err(error) = put(ctx, ctx.source) {
        return error;
    }
    match cargo.build().await {
        Ok(round) if round.is_built => BuildError::BrokenByChaos { text },
        Ok(round) => does_not_build(ctx, cargo, &round),
        Err(error) => error,
    }
}

/// With what can be different from `cargo test` in the project.
fn does_not_build(ctx: &BuildContext<'_>, cargo: &Cargo<'_>, round: &Round) -> BuildError {
    let mut text = text_of(&faults(cargo, round), round);
    if let Some(names) = only_programs_failed(&round.text) {
        text.push_str(&format!(
            "\nThis is the build of {names} as a usual program, without its tests. Chaos always \
             does that, and `cargo test` only when there are test programs in `tests`."
        ));
    }
    if text.contains("failed to run custom build command") && ctx.workspace.is_in_git() {
        text.push_str("\nThe copy that Chaos builds has no `.git`, so a build script that needs it fails here.");
    }
    BuildError::DoesNotBuild { text }
}

/// The programs that did not compile without their tests, when nothing else failed.
fn only_programs_failed(said: &str) -> Option<String> {
    let failed = said.lines().filter_map(|line| {
        let line = line.trim().strip_prefix("error: could not compile `")?;
        line.split_once("` ").map(|(_, rest)| rest)
    });
    let names = failed.map(|what| {
        let (name, rest) = what.strip_prefix("(bin \"")?.split_once('"')?;
        rest.starts_with(')').then(|| format!("`{name}`"))
    });
    let names: Option<BTreeSet<String>> = names.collect();
    let names: Vec<String> = names?.into_iter().collect();
    (!names.is_empty()).then(|| names.join(" and "))
}

/// Splits what has no switch, or none that was compiled, into that of `instrument`, which stays
/// with it, and that of the build.
fn sort_out(
    mut written: Instrumented,
    without_switch: &BTreeSet<u32>,
    search: &Search,
    compiled: &BTreeSet<u32>,
    elsewhere: &'static str,
) -> (Instrumented, Vec<LeftOut>) {
    let (own, mut of_build): (Vec<_>, Vec<_>) =
        (written.left_out.into_iter()).partition(|left_out| without_switch.contains(&left_out.id));
    written.left_out = own;
    for left_out in &mut of_build {
        left_out.reason = reason_of(search.reason(left_out.id), left_out.reason);
    }
    let not_compiled = written.switched.iter().filter(|id| !compiled.contains(id));
    of_build.extend(not_compiled.map(|&id| LeftOut {
        id,
        reason: elsewhere,
    }));
    // These have a switch too, and are compiled: only by hand the compiler does not take them.
    let refusals = search.refusals();
    for (ids, reason) in [
        (refusals.refused(), DOES_NOT_COMPILE),
        (&refusals.doubted(), CAN_BE_REFUSED),
    ] {
        let is_in = |id: &&u32| written.switched.contains(id) && compiled.contains(id);
        of_build.extend(ids.iter().filter(is_in).map(|&id| LeftOut { id, reason }));
    }
    of_build.sort_by_key(|left_out| left_out.id);
    (written, of_build)
}

/// `own` is what `instrument` says of a change that the search has taken out.
fn reason_of(found: Option<&'static str>, own: &'static str) -> &'static str {
    match found {
        // It says more there: the switch can be what does not compile.
        Some(DOES_NOT_COMPILE | NO_SWITCH_HERE | NO_EDIT_SEEN) if own != NO_COMPILE => own,
        Some(found) => found,
        None => own,
    }
}

/// Makes the copy ready for cargo.
///
/// - Every file gets a new date. Cargo gives what it builds of two copies the same names and compares
///   dates, so it can take the library of an earlier copy for new. The path of the wrapper is in
///   those names and is another one for each copy, which already prevents it. This is for when cargo
///   no longer does that.
/// - A config file that includes one from outside the copy names it by its full path.
async fn prepare_copy(ctx: &BuildContext<'_>) -> io::Result<()> {
    for (config, _) in &ctx.workspace.includes_outside {
        wrapper::name_outside(ctx, config)?;
    }
    let top = ctx.sandbox.copy().to_path_buf();
    let renewing = tokio::task::spawn_blocking(move || renew_dates(&top));
    renewing.await.map_err(io::Error::other)?
}

fn renew_dates(folder: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            renew_dates(&entry.path())?;
        } else if kind.is_file() {
            let path = std::ffi::CString::new(entry.path().as_os_str().as_bytes())?;
            // By its name, so that it does not have to be opened. Without times it is now.
            // SAFETY: the path is a valid C string, and no times are allowed.
            let status = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    std::ptr::null(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if status != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_round_does_not_count_for_the_time_to_try() {
        let may_try = |spent, searched, last: Option<u64>| {
            let of = Duration::from_secs;
            may_try(of(100), of(spent), of(searched), last.map(of))
        };
        assert!(may_try(60, 0, None));
        assert!(may_try(85, 25, Some(4)));
        assert!(!may_try(85, 25, Some(5)));
        assert!(!may_try(60, 50, Some(1)));
        assert!(!may_try(100, 0, None));
    }

    #[test]
    fn a_program_that_only_fails_without_its_tests_is_told() {
        let of = |target: &str| {
            format!(
                "error: could not compile `a` ({target}) due to 1 previous error; 2 warnings emitted\n"
            )
        };
        let bin = of("bin \"rb\"");
        let failed = |said: &str| only_programs_failed(said);
        assert_eq!(failed(&bin).as_deref(), Some("`rb`"));
        assert_eq!(failed(&format!("{bin}{}", of("bin \"rb\" test"))), None);
        assert_eq!(failed(&format!("{bin}{}", of("lib"))), None);
        assert_eq!(failed("error: no matching package"), None);
    }

    #[test]
    fn a_reason_that_says_more_stays() {
        let behind = NO_COMPILE_BEHIND;
        assert_eq!(
            reason_of(Some(DOES_NOT_COMPILE), NO_COMPILE),
            DOES_NOT_COMPILE
        );
        assert_eq!(reason_of(Some(NO_SWITCH_HERE), NO_COMPILE), NO_SWITCH_HERE);
        assert_eq!(reason_of(Some(DOES_NOT_COMPILE), behind), behind);
        assert_eq!(reason_of(Some(NOT_TRIED), behind), NOT_TRIED);
        let constant = "a constant uses this function";
        assert_eq!(reason_of(None, constant), constant);
    }
}
