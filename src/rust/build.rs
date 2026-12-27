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

mod errors;
mod folder;
mod rounds;
mod wrapper;

use super::cargo::{Program, Workspace};
use super::instrument::{Instrumented, Without, instrument};
use crate::config::Settings;
use crate::find::Found;
use crate::sandbox::Sandbox;
pub use crate::schedule::bounds::{Bounds, Halt};
use crate::switches::LeftOut;
use errors::Fault;
pub use folder::BuildFolder;
pub(crate) use folder::{BUILDS_DIR, remove_left_behind};
use rounds::{MOST_ROUNDS, Search};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
pub use wrapper::target_of_build;
use wrapper::{Cargo, Holds, Round, cannot_prepare};

/// Reasons in `Built::left_out`. The first one makes a change invalid, so that it does not count
/// in the score. There is one more, for the changes of a function that a constant uses.
pub const DOES_NOT_COMPILE: &str = "it does not compile";
pub const NOT_COMPILED_HERE: &str = "not compiled here: another system or a feature that is off";

const NOT_BUILT: &str =
    "no `mod` in the package names it, or only for another system or with a feature that is off";
/// Of the errors, for a message.
const MOST_TEXT: usize = 4000;

/// The project with all changes that compile.
#[derive(Debug)]
pub struct Built {
    /// What is in the copy now.
    pub instrumented: Instrumented,
    /// Those of `Workspace::chosen` that have tests, in that order.
    pub programs: Vec<Program>,
    /// Those of the build, with their reason, in id order. The ones of `instrument` are in
    /// `instrumented`. One that is not compiled here still has a switch in the source.
    pub left_out: Vec<LeftOut>,
    pub rounds: usize,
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
/// compiles, and leaves the changed file in the copy. Takes at most half of the time limit.
pub async fn build(ctx: &BuildContext<'_>) -> Result<Built, BuildError> {
    let began = Instant::now();
    let time = ctx.settings.time_limit / 2;
    prepare_copy(ctx).await.map_err(cannot_prepare)?;
    let target = ctx.folder.path().to_path_buf();
    let mut cargo = Cargo::new(ctx, target, began + time).map_err(cannot_prepare)?;
    let input = Arc::new((ctx.source.to_string(), ctx.found.clone()));
    let mut search = Search::default();
    let mut without_switch = None;
    let mut rounds = 0;
    let (written, round) = loop {
        let written = write(ctx, &input, &search.without).await?;
        // The first one has taken nothing out, so what it leaves out is no matter of the build.
        without_switch.get_or_insert_with(|| ids(&written.left_out));
        put(ctx, &written.source)?;
        let round = cargo.build().await?;
        rounds += 1;
        // What was guessed is only looked at again when there is time for it.
        let may_try = rounds < MOST_ROUNDS && began.elapsed() < time / 2;
        if round.is_built {
            search.has_built();
            if !may_try || !search.try_more() {
                break (written, round);
            }
            continue;
        }
        let faults = faults(&cargo, &round);
        if search.is_trying() {
            if may_try {
                search.has_failed(&faults, &written, rounds);
                search.try_more();
            } else {
                search.give_up();
            }
        } else if rounds >= MOST_ROUNDS || !search.has_failed(&faults, &written, rounds) {
            return Err(unexplained(ctx, &mut cargo, text_of(&faults, &round)).await);
        }
    };
    match cargo.holds_file(&round.artifacts) {
        Holds::Nowhere => return Err(BuildError::NotBuilt { why: NOT_BUILT }),
        Holds::OnlyTests => return Err(BuildError::OnlyForTests),
        Holds::Program => {}
    }
    let compiled = compiled(&cargo, &round, &written);
    let programs = cargo.programs(&round.artifacts).await?;
    let without_switch = without_switch.unwrap_or_default();
    let (instrumented, left_out) = sort_out(written, &without_switch, &search.without, &compiled);
    Ok(Built {
        instrumented,
        programs,
        left_out,
        rounds,
        took: began.elapsed(),
    })
}

/// The unchanged file, for tests that fail without a change. Puts the changed one back afterwards.
/// The programs are beside those of `build`, which stay as they are.
pub async fn build_original(ctx: &BuildContext<'_>) -> Result<Vec<Program>, BuildError> {
    let end = Instant::now() + ctx.settings.time_limit / 2;
    let changed = std::fs::read_to_string(ctx.sandbox.path_of(ctx.file)).map_err(cannot_prepare)?;
    let copied = tokio::task::spawn_blocking(ctx.folder.for_original()).await;
    let copied = copied.map_err(|error| cannot_prepare(io::Error::other(error)))?;
    let target = copied.map_err(cannot_prepare)?;
    let mut cargo = Cargo::new(ctx, target, end).map_err(cannot_prepare)?;
    put(ctx, ctx.source)?;
    let programs = async {
        let round = cargo.build().await?;
        if !round.is_built {
            let text = text_of(&faults(&cargo, &round), &round);
            return Err(BuildError::DoesNotBuild { text });
        }
        cargo.programs(&round.artifacts).await
    };
    let programs = programs.await;
    put(ctx, &changed)?;
    programs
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

/// The errors as the compiler shows them, or else what cargo says.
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
    text.trim().to_string()
}

/// Tells whose fault an error is that no change explains.
async fn unexplained(ctx: &BuildContext<'_>, cargo: &mut Cargo<'_>, text: String) -> BuildError {
    if let Err(error) = put(ctx, ctx.source) {
        return error;
    }
    match cargo.build().await {
        Ok(round) if round.is_built => BuildError::BrokenByChaos { text },
        Ok(round) => BuildError::DoesNotBuild {
            text: text_of(&faults(cargo, &round), &round),
        },
        Err(error) => error,
    }
}

/// Splits what has no switch, or none that was compiled, into that of `instrument`, which stays
/// with it, and that of the build.
fn sort_out(
    mut written: Instrumented,
    without_switch: &BTreeSet<u32>,
    without: &Without,
    compiled: &BTreeSet<u32>,
) -> (Instrumented, Vec<LeftOut>) {
    let (own, mut of_build): (Vec<_>, Vec<_>) =
        (written.left_out.into_iter()).partition(|left_out| without_switch.contains(&left_out.id));
    written.left_out = own;
    for left_out in &mut of_build {
        if without.mutants.contains(&left_out.id) {
            left_out.reason = DOES_NOT_COMPILE;
        }
    }
    let elsewhere = written.switched.iter().filter(|id| !compiled.contains(id));
    of_build.extend(elsewhere.map(|&id| LeftOut {
        id,
        reason: NOT_COMPILED_HERE,
    }));
    of_build.sort_by_key(|left_out| left_out.id);
    (written, of_build)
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
