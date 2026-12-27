//! The small crate that the switches in a changed file ask, `rust/chaos_rt.rs`.
//!
//! A test process is told three things in its environment, which it reads before `main`:
//! - `ACTIVE`: the number of the change that is on, or 0 for none.
//! - `TOKEN`: the number of the build, from 1. A switch of another build stays off and is noted.
//! - `REACH`: a file from `make_reach_file`. The process sets the byte of each switch that it comes
//!   to, in memory that it shares with the file. So nothing is lost when it is killed, and the
//!   processes that it starts write there too.
//!
//! A process that lacks one of these, because a test started it with another environment, has all
//! switches off and writes to the file `lost` in the same way. That has to be there too, from
//! `make_reach_file` with the same number.
//!
//! Tried on Linux: the start function runs with `--gc-sections`, in a library of the kind `cdylib`
//! and when `main` clears the environment first. The one for macOS, in `__DATA,__mod_init_func`, is
//! written after its documentation. It compiles, and is untried until CI runs there. A program for
//! musl is untried too. Where the start function does not run, the first switch does the same.

use super::cargo::Toolchain;
use crate::project::{SetupError, ask_in};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const ACTIVE: &str = "CHAOS_ACTIVE";
pub const REACH: &str = "CHAOS_REACH";
pub const TOKEN: &str = "CHAOS_TOKEN";

/// The byte of a file with what was reached that says that a switch of another build was asked, or
/// one with a number that the file has no byte for. Such a switch stays off. The byte of a change is
/// at its number, and those begin with 1.
pub const ANOTHER_BUILD: usize = 0;

/// The name of the crate, as the switches use it.
pub const CRATE: &str = "chaos_rt";

const SOURCE: &str = include_str!("rust/chaos_rt.rs");
const TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_CAP: usize = 64 * 1024;

/// Makes the file for `REACH` or for `lost`, for changes up to the number `count`: a byte for each
/// and one for `ANOTHER_BUILD`. A file that is there already begins anew, which no process
/// may have open then.
///
/// The zeros are written out. A file that only has the length has no room on the disk yet, and on a
/// full disk the first switch would then end the process with a SIGBUS.
pub fn make_reach_file(path: &Path, count: u32) -> std::io::Result<()> {
    std::fs::write(path, vec![0; count as usize + 1])
}

/// Compiles the helper with the project's rustc into `folder` and gives the file. `target` is what
/// the project is built for, when that is not this machine as rustc knows it.
pub async fn compile(
    toolchain: &Toolchain,
    target: Option<&str>,
    folder: &Path,
    lost: &Path,
) -> Result<PathBuf, SetupError> {
    let failed = |detail: String| SetupError::RustHelper {
        rustc: toolchain.rustc.clone(),
        detail,
    };
    let source = folder.join(format!("{CRATE}.rs"));
    let library = folder.join(format!("lib{CRATE}.rlib"));
    let mut command = toolchain.command(&toolchain.rustc);
    command
        .args(["--edition", "2021", "--crate-type", "rlib"])
        .args(["--crate-name", CRATE, "--cap-lints", "allow"])
        // With one unit the start function is always in the same part as `on`, so it is linked.
        .args(["-O", "-C", "codegen-units=1"])
        .args(target.iter().flat_map(|target| ["--target", *target]))
        .arg("-o")
        .arg(&library)
        .arg(&source);
    let mut path = lost.as_os_str().as_bytes().to_vec();
    path.push(0);
    let (rustc, folder) = (toolchain.rustc.clone(), folder.to_path_buf());
    let answer = tokio::task::spawn_blocking(move || {
        let written = std::fs::write(folder.join("lost_path"), path)
            .and_then(|()| std::fs::write(source, SOURCE));
        if let Err(error) = written {
            return Ok(Err(error.to_string()));
        }
        let answer = ask_in(&folder, OUTPUT_CAP, &mut command, &rustc, TIMEOUT)?;
        Ok(if answer.status.success() {
            Ok(())
        } else {
            Err(answer.stderr.trim().to_string())
        })
    });
    match answer.await {
        Ok(Ok(Ok(()))) => Ok(library),
        Ok(Ok(Err(detail))) => Err(failed(detail)),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(failed(error.to_string())),
    }
}
