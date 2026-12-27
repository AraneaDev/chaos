//! Which Rust a project uses: where its cargo and rustc are, and their version.

use super::MANIFEST;
use crate::config::{home_folder, load_user_cargo, passwd_home};
use crate::project::{Answer, Project, SetupError, ask, ask_in};
use crate::sandbox::cache_folder;
use crate::typescript::runner::{can_run, folders_around, stays_outside, without_dots};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use toml::Table;

/// The oldest Rust that Chaos runs with, and the same as text for messages.
pub(crate) const RUST_OLDEST: (u32, u32) = (1, 94);
pub(crate) const RUST_OLDEST_TEXT: &str = "1.94";

/// The oldest rustup that is started. By its changelog and its source, 1.28.0 never installs a
/// toolchain because a program of it is started, and from 1.28.1 on `RUSTUP_AUTO_INSTALL=0` keeps it
/// from that. Up to 1.27.1 nothing does.
const RUSTUP_OLDEST: (u32, u32) = (1, 28);
pub(crate) const RUSTUP_OLDEST_TEXT: &str = "1.28";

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
    /// Whether `RUSTUP_TOOLCHAIN` is set. It comes before what a project asks for.
    pub is_chosen: bool,
    /// The cache folder, which the copy is in.
    pub cache: Option<PathBuf>,
    /// The environment variable that sets a wrapper for the compiler, and the wrapper. One in a
    /// config file is looked up there.
    pub workspace_wrapper: Option<(&'static str, String)>,
}

/// The folders where rustup puts cargo, for when the path does not have it: an MCP server often
/// starts with a short one.
#[derive(Debug, Clone, Default)]
pub struct Homes {
    /// `CARGO_HOME`.
    pub cargo: Option<PathBuf>,
    /// `RUSTUP_HOME`.
    pub rustup: Option<PathBuf>,
    pub user: Option<PathBuf>,
}

impl Homes {
    pub(crate) fn of_this_process() -> Homes {
        let set = |name: &str| {
            let folder = std::env::var_os(name).map(PathBuf::from);
            folder.filter(|folder| folder.is_absolute())
        };
        Homes {
            cargo: set("CARGO_HOME"),
            rustup: set("RUSTUP_HOME"),
            user: home_folder().or_else(passwd_home),
        }
    }

    /// Where cargo keeps its own things.
    pub fn of_cargo(&self) -> Option<PathBuf> {
        let usual = || self.user.as_ref().map(|home| home.join(".cargo"));
        self.cargo.clone().or_else(usual)
    }

    /// Where rustup keeps the toolchains that it installed, under their names.
    fn of_toolchains(&self) -> Option<PathBuf> {
        let usual = || self.user.as_ref().map(|home| home.join(".rustup"));
        let home = self.rustup.clone().or_else(usual)?;
        home.join("toolchains").canonicalize().ok()
    }
}

impl Source {
    pub fn of_this_process() -> Result<Source, SetupError> {
        Ok(Source {
            path: std::env::var_os("PATH"),
            configured: load_user_cargo()?,
            home: Homes::of_this_process(),
            is_chosen: std::env::var_os("RUSTUP_TOOLCHAIN").is_some_and(|name| !name.is_empty()),
            cache: cache_folder().ok(),
            workspace_wrapper: workspace_wrapper(|name| std::env::var_os(name)),
        })
    }
}

/// The first name goes first in cargo, and an empty value turns the wrapper off.
fn workspace_wrapper(
    variable: impl Fn(&str) -> Option<OsString>,
) -> Option<(&'static str, String)> {
    let names = [
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ];
    let mut set = names
        .iter()
        .filter_map(|name| Some((*name, variable(name)?)));
    let (name, value) = set.next()?;
    (!value.is_empty()).then(|| (name, value.display().to_string()))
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

/// The rustup that `program` is, when it only stands in front of a toolchain.
fn rustup_behind(program: &Path) -> Option<PathBuf> {
    let real = program.canonicalize().ok()?;
    if real.file_name()? == "rustup" {
        return Some(real);
    }
    // Where it made no soft links, there are hard links or copies of it, and a soft link from
    // another folder can lead to one of those.
    let other = fs::metadata(&real).ok()?;
    let is_same = |rustup: &PathBuf| {
        fs::metadata(rustup).is_ok_and(|one| {
            (one.dev(), one.ino()) == (other.dev(), other.ino()) || one.len() == other.len()
        })
    };
    let beside = [&real, program].map(|program| program.with_file_name("rustup"));
    beside.into_iter().find(is_same)
}

/// Refuses a rustup that would download a toolchain, before anything else is asked of it. Gives the
/// rustup, or `None` when `program` is none.
pub(crate) fn check_rustup(
    program: &Path,
    timeout: Duration,
) -> Result<Option<PathBuf>, SetupError> {
    let Some(rustup) = rustup_behind(program) else {
        return Ok(None);
    };
    // With its version it also tells that of the active rustc, and an old one installs it for that.
    // It never installs a toolchain that is chosen by its path.
    let mut command = Command::new(&rustup);
    command
        .arg("--version")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("RUSTUP_TOOLCHAIN", "/dev/null/none");
    let answer = ask(&mut command, &rustup, timeout)?;
    // The version comes first. What fails after it is that toolchain.
    let said = answer.stdout.trim();
    let found = said.strip_prefix("rustup ");
    let found = found.and_then(|rest| rest.split_whitespace().next());
    let version = found.and_then(|found| Some((found, numbers(found)?)));
    let Some((found, (major, minor, _))) = version else {
        let detail = format!("unexpected answer: {said} {}", answer.stderr.trim());
        return Err(SetupError::InterpreterFailed {
            program: rustup,
            detail,
        });
    };
    if (major, minor) < RUSTUP_OLDEST {
        return Err(SetupError::OldRustup {
            found: found.to_string(),
            rustup,
        });
    }
    Ok(Some(rustup))
}

/// The cargo to start, and the rustc that belongs to it.
fn programs(project: &Path, source: &Source) -> Result<(PathBuf, PathBuf), SetupError> {
    let inside = folders_around(project, &[".git", MANIFEST]);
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
    Ok((cargo, rustc))
}

/// The toolchain that a project names by its path in rust-toolchain.toml. That starts a program that
/// the project chose, so it is asked before any of it is started. One with a name is installed or
/// linked by the user.
pub(crate) fn toolchain_by_path(root: &Path) -> Result<Option<PathBuf>, SetupError> {
    toolchain_by_path_with(root, &Source::of_this_process()?, super::TIMEOUT)
}

pub(super) fn toolchain_by_path_with(
    root: &Path,
    source: &Source,
    timeout: Duration,
) -> Result<Option<PathBuf>, SetupError> {
    if source.is_chosen {
        return Ok(None);
    }
    // `find_toolchain` says what is wrong when there is none.
    let Ok((_, rustc)) = programs(root, source) else {
        return Ok(None);
    };
    let Some(rustup) = check_rustup(&rustc, timeout)? else {
        // It can still be a script of a version manager that starts a rustup.
        return Ok(path_in_file(root));
    };
    // This starts nothing of the toolchain. An override of the user cannot be a path.
    let mut command = Command::new(&rustup);
    command
        .args(["show", "active-toolchain"])
        .env("RUSTUP_AUTO_INSTALL", "0");
    let answer = ask_in(root, SMALL_CAP, &mut command, &rustup, timeout)?;
    let line = answer.stdout.lines().next().unwrap_or("");
    // Some versions say why it is active behind it.
    let name = line.rsplit_once(" (").map_or(line, |(name, _)| name);
    Ok(Some(PathBuf::from(name.trim())).filter(|name| name.is_absolute()))
}

/// The `path` in the nearest toolchain file, read as rustup does. The old form of the file is one
/// line without a key.
fn path_in_file(root: &Path) -> Option<PathBuf> {
    let read = |folder: &Path| {
        let names = ["rust-toolchain", "rust-toolchain.toml"];
        let file = names.map(|name| folder.join(name)).into_iter();
        let mut file = file.filter(|file| file.is_file());
        fs::read_to_string(file.next()?).ok()
    };
    let (folder, text) = root
        .ancestors()
        .find_map(|folder| Some((folder, read(folder)?)))?;
    let table = text.parse::<Table>().ok();
    let path = match &table {
        Some(table) => table.get("toolchain")?.get("path")?.as_str()?,
        None => Some(text.trim()).filter(|line| line.contains('/') && !line.contains('\n'))?,
    };
    Some(without_dots(&folder.join(path)))
}

/// Asks in the folder of the project, because rustup chooses by the folder, and then uses the
/// toolchain itself, so that the choice holds in the copy too.
pub(super) fn find_toolchain(
    project: &Project,
    source: &Source,
    timeout: Duration,
) -> Result<Toolchain, SetupError> {
    let (cargo, rustc) = programs(&project.copy_root, source)?;
    check_rustup(&rustc, timeout)?;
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
    let name = name_for_rustup(&sysroot, &rustc, &source.home);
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
/// the only one that is known for a toolchain that rustup did not install itself.
pub(super) fn name_for_rustup(sysroot: &Path, asked: &Path, home: &Homes) -> Option<String> {
    let real = sysroot.canonicalize().ok()?;
    if real.parent().map(Path::to_path_buf) == home.of_toolchains() {
        return Some(real.file_name()?.to_str()?.to_string());
    }
    rustup_behind(asked)?;
    sysroot.to_str().map(String::from)
}

/// `1.94.1`, `1.101.0-nightly` and `1.95.0-beta.3`.
fn numbers(release: &str) -> Option<(u32, u32, u32)> {
    let plain = release.split('-').next()?;
    let mut parts = plain.split('.').map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_of_the_environment_is_found() {
        let set = |variables: &[(&str, &str)]| {
            workspace_wrapper(|asked| {
                let mut set = variables.iter();
                set.find(|(name, _)| *name == asked)
                    .map(|(_, value)| value.into())
            })
        };
        let (first, second) = (
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        );
        assert_eq!(set(&[]), None);
        assert_eq!(set(&[(first, "a")]), Some((first, "a".to_string())));
        assert_eq!(set(&[(second, "b")]), Some((second, "b".to_string())));
        assert_eq!(set(&[(first, ""), (second, "b")]), None);
    }
}
