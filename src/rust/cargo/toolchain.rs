//! Which Rust a project uses: where its cargo and rustc are, and their version.

use super::MANIFEST;
use crate::config::{home_folder, load_user_cargo, passwd_home};
use crate::project::{Answer, Project, SetupError, ask, ask_in};
use crate::sandbox::cache_folder;
use crate::typescript::runner::{can_run, folders_around, stays_outside};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The oldest Rust that Chaos runs with, and the same as text for messages.
pub(crate) const RUST_OLDEST: (u32, u32) = (1, 94);
pub(crate) const RUST_OLDEST_TEXT: &str = "1.94";

/// The cargo and rustc of the project, not rustup, which stands in front of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub cargo: PathBuf,
    pub rustc: PathBuf,
    pub version: (u32, u32, u32),
    /// `rustc -vV`, for the fingerprint.
    pub verbose: String,
    pub host: String,
    /// The value of `RUSTUP_TOOLCHAIN` for everything we start. `None` without rustup.
    pub name: Option<String>,
}

impl Toolchain {
    /// A command that uses this toolchain, also in what it starts itself, and that never makes
    /// rustup download one.
    pub fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env("RUSTUP_AUTO_INSTALL", "0");
        if let Some(name) = &self.name {
            command.env("RUSTUP_TOOLCHAIN", name);
        }
        command
    }
}

/// Where cargo can come from and what it reads outside the project, replaceable in tests.
#[derive(Debug, Clone, Default)]
pub(super) struct Source {
    /// As in the environment variable `PATH`.
    pub path: Option<OsString>,
    /// `cargo` from the user's own settings file.
    pub configured: Option<PathBuf>,
    pub home: Homes,
    /// The cache folder, which the copy is in.
    pub cache: Option<PathBuf>,
}

/// The folders where rustup puts cargo, for when the path does not have it: an MCP server often
/// starts with a short one.
#[derive(Debug, Clone, Default)]
pub struct Homes {
    /// `CARGO_HOME`.
    pub cargo: Option<PathBuf>,
    pub user: Option<PathBuf>,
}

impl Homes {
    pub(crate) fn of_this_process() -> Homes {
        let set = std::env::var_os("CARGO_HOME").map(PathBuf::from);
        Homes {
            cargo: set.filter(|folder| folder.is_absolute()),
            user: home_folder().or_else(passwd_home),
        }
    }

    /// Where cargo keeps its own things.
    pub fn of_cargo(&self) -> Option<PathBuf> {
        let usual = || self.user.as_ref().map(|home| home.join(".cargo"));
        self.cargo.clone().or_else(usual)
    }
}

impl Source {
    pub fn of_this_process() -> Result<Source, SetupError> {
        Ok(Source {
            path: std::env::var_os("PATH"),
            configured: load_user_cargo()?,
            home: Homes::of_this_process(),
            cache: cache_folder().ok(),
        })
    }
}

/// The `cargo` of the path, else the one in the folders where rustup puts it, by the rules that
/// Node and PHP have: never one that the project has a say in.
pub(crate) fn cargo_in(path: Option<&OsStr>, home: &Homes, project: &[PathBuf]) -> Option<PathBuf> {
    program_in("cargo", path, home, project)
}

fn program_in(
    name: &str,
    path: Option<&OsStr>,
    home: &Homes,
    project: &[PathBuf],
) -> Option<PathBuf> {
    let usual = [
        home.cargo.as_ref().map(|folder| folder.join("bin")),
        home.user.as_ref().map(|folder| folder.join(".cargo/bin")),
    ];
    std::env::split_paths(path.unwrap_or_default())
        .chain(usual.into_iter().flatten())
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|program| can_run(program) && stays_outside(program, project))
}

/// Whether this is what rustup says when it stands in front of nothing: no toolchain is installed,
/// or none is the default.
pub(crate) fn has_no_toolchain(said: &str) -> bool {
    said.contains("rustup could not choose a version") || not_installed(said).is_some()
}

/// The line with which rustup says that the toolchain it chose is not there.
fn not_installed(said: &str) -> Option<&str> {
    let mut lines = said.lines();
    let line = lines.find(|line| line.contains("toolchain '") && line.contains("not installed"))?;
    Some(line.trim_start_matches("error:").trim())
}

/// Asks in the folder of the project, because rustup chooses by the folder, and then uses the
/// toolchain itself, so that the choice holds in the copy too.
pub(super) fn find_toolchain(
    project: &Project,
    source: &Source,
    timeout: Duration,
) -> Result<Toolchain, SetupError> {
    let inside = folders_around(&project.copy_root, &[".git", MANIFEST]);
    let path = source.path.as_deref();
    let cargo = match &source.configured {
        Some(cargo) if can_run(cargo) => cargo.clone(),
        Some(cargo) => {
            // A rustc from elsewhere would hide that the setting is wrong.
            let source = match fs::metadata(cargo) {
                Err(error) => error,
                Ok(_) => std::io::ErrorKind::PermissionDenied.into(),
            };
            let program = cargo.clone();
            return Err(SetupError::InterpreterStart { program, source });
        }
        None => cargo_in(path, &source.home, &inside).ok_or(SetupError::NoCargo)?,
    };
    let beside = Some(cargo.with_file_name("rustc")).filter(|rustc| can_run(rustc));
    let rustc = beside
        .or_else(|| program_in("rustc", path, &source.home, &inside))
        .ok_or_else(|| SetupError::NoRustc(cargo.clone()))?;

    let mut command = Command::new(&rustc);
    command
        .args(["--print", "sysroot"])
        .env("RUSTUP_AUTO_INSTALL", "0");
    let answer = ask_in(&project.root, SMALL_CAP, &mut command, &rustc, timeout)?;
    let sysroot = PathBuf::from(answer.stdout.trim());
    if !answer.status.success() || !sysroot.is_absolute() {
        return Err(no_answer(project, &rustc, &answer));
    }
    // One that was linked with `rustup toolchain link` can be without cargo. Then rustup has one
    // for it, and so has a machine where the two are not installed together.
    let own = |name: &str, asked: PathBuf| {
        Some(sysroot.join("bin").join(name))
            .filter(|program| can_run(program))
            .unwrap_or(asked)
    };
    let name = name_for_rustup(&sysroot, &rustc);
    let mut toolchain = Toolchain {
        cargo: own("cargo", cargo),
        rustc: own("rustc", rustc),
        version: (0, 0, 0),
        verbose: String::new(),
        host: String::new(),
        name,
    };
    let mut command = toolchain.command(&toolchain.rustc);
    command.arg("-vV");
    let answer = ask(&mut command, &toolchain.rustc, timeout)?;
    let field = |name: &str| {
        let mut lines = answer.stdout.lines();
        lines.find_map(|line| Some(line.strip_prefix(name)?.trim().to_string()))
    };
    let release = field("release:");
    let version = release.as_deref().and_then(numbers);
    let (Some(release), Some(version), Some(host)) = (release, version, field("host:")) else {
        return Err(no_answer(project, &toolchain.rustc, &answer));
    };
    if (version.0, version.1) < RUST_OLDEST {
        return Err(SetupError::UnsupportedRust {
            folder: project.root.clone(),
            found: release,
        });
    }
    toolchain.version = version;
    toolchain.host = host;
    toolchain.verbose = answer.stdout;
    Ok(toolchain)
}

/// More than any answer about a toolchain.
const SMALL_CAP: usize = 64 * 1024;

/// Why rustc told nothing about itself.
fn no_answer(project: &Project, rustc: &Path, answer: &Answer) -> SetupError {
    if let Some(said) = not_installed(&answer.stderr) {
        return SetupError::ToolchainNotInstalled {
            folder: project.root.clone(),
            said: said.to_string(),
        };
    }
    if has_no_toolchain(&answer.stderr) {
        return SetupError::NoCargo;
    }
    let detail = match answer.stderr.trim() {
        "" => format!("unexpected answer: {}", answer.stdout.trim()),
        said => said.to_string(),
    };
    SetupError::InterpreterFailed {
        program: rustc.to_path_buf(),
        detail,
    }
}

/// How rustup knows the toolchain at `sysroot`, which `asked` led to. The path is a name too, and
/// the only one that is known for a toolchain that was linked.
pub(super) fn name_for_rustup(sysroot: &Path, asked: &Path) -> Option<String> {
    let folder = sysroot.parent().and_then(Path::file_name);
    if folder.is_some_and(|folder| folder == "toolchains") {
        return Some(sysroot.file_name()?.to_str()?.to_string());
    }
    let real = asked.canonicalize().ok()?;
    let is_rustup = real.file_name().is_some_and(|name| name == "rustup")
        || (can_run(&asked.with_file_name("rustup")) && !real.starts_with(sysroot));
    is_rustup.then(|| sysroot.to_str().map(String::from))?
}

/// `1.94.1`, `1.101.0-nightly` and `1.95.0-beta.3`.
fn numbers(release: &str) -> Option<(u32, u32, u32)> {
    let plain = release.split('-').next()?;
    let mut parts = plain.split('.').map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}
