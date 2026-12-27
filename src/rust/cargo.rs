//! The toolchain, the package and the workspace of a Rust file, as rustup and cargo tell them.
//!
//! Tried with rustup 1.29.3 and cargo 1.94.1, on Linux:
//!
//! - `cargo metadata --no-deps --offline --format-version 1` writes nothing. A folder without
//!   `Cargo.lock` has none afterwards, and an outdated one keeps its date. So the project itself is
//!   asked, not a copy. It does not start `rustc`, and works without `PATH` and `HOME`.
//! - It does not tell `harness`, which is read from the manifest. A missing `edition` is "2015".
//! - `rustc --print sysroot` follows the `rust-toolchain.toml` and the `rustup override` of the
//!   folder it is started in, and `RUSTUP_TOOLCHAIN` before both.
//! - With `RUSTUP_AUTO_INSTALL=0` it ends with an error when that toolchain is not installed, and
//!   downloads nothing.
//! - `RUSTUP_TOOLCHAIN` can also be the path of a toolchain, for one that was linked.
//!
//! The copy that is built lies elsewhere, so neither rustup nor cargo would find there what belongs
//! to the folder of the project. That is why all of it is looked up here.

use crate::config::{Settings, home_folder, load_user_cargo, passwd_home};
use crate::project::{Answer, Project, SetupError, ask, ask_in};
use crate::sandbox::{Rules, cache_folder};
use crate::typescript::runner::{can_run, folders_around, stays_outside, without_dots};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use toml::{Table, Value};

/// The oldest Rust that Chaos runs with, and the same as text for messages.
pub(crate) const RUST_OLDEST: (u32, u32) = (1, 94);
pub(crate) const RUST_OLDEST_TEXT: &str = "1.94";

/// What `cargo metadata` can answer at most. A workspace of hundreds of packages has megabytes.
const METADATA_CAP: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    E2018,
    E2021,
    E2024,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Lib,
    ProcMacro,
    Bin,
    Test,
}

/// Something that cargo builds from a package, and that can hold tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The package it is of, which is another one when `tests` in chaos.toml says so.
    pub package: String,
    pub name: String,
    pub kind: TargetKind,
    /// Its main file.
    pub source: PathBuf,
    pub harness: bool,
    /// Whether `cargo test` runs it.
    pub test: bool,
    pub doctest: bool,
}

/// The package of the audited file and what is around it. The paths are those of the original
/// project, and `Sandbox::path_of` gives the ones in the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub toolchain: Toolchain,
    pub root: PathBuf,
    pub package: String,
    pub folder: PathBuf,
    pub edition: Edition,
    /// All of the package.
    pub targets: Vec<Target>,
    /// Those whose tests run: what `tests` in chaos.toml picks, else what `cargo test` runs in the
    /// package.
    pub chosen: Vec<Target>,
    /// Packages of the workspace that depend on this one, also through another.
    pub dependents: Vec<String>,
    /// The folders of all packages of the workspace.
    pub members: Vec<PathBuf>,
    pub features: Features,
    /// The config files of cargo in folders above the copy, the nearest first. Cargo does not find
    /// them from the copy, so they are given to it with `--config`. There the last one wins, and all
    /// win over the files that cargo finds, so one inside the copy has to follow them.
    pub configs_above: Vec<PathBuf>,
}

/// Which features are on, from `features` in chaos.toml.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Features {
    #[default]
    Default,
    All,
    /// With the default ones.
    Named(Vec<String>),
}

/// A program that cargo has built, and how cargo starts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub target: String,
    pub kind: TargetKind,
    pub file: PathBuf,
    pub folder: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub runner: Vec<OsString>,
    pub harness: bool,
}

/// Where cargo can come from and what it reads outside the project, replaceable in tests.
#[derive(Debug, Clone, Default)]
struct Source {
    /// As in the environment variable `PATH`.
    path: Option<OsString>,
    /// `cargo` from the user's own settings file.
    configured: Option<PathBuf>,
    home: Homes,
    /// The cache folder, which the copy is in.
    cache: Option<PathBuf>,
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
    fn of_cargo(&self) -> Option<PathBuf> {
        let usual = || self.user.as_ref().map(|home| home.join(".cargo"));
        self.cargo.clone().or_else(usual)
    }
}

impl Source {
    fn of_this_process() -> Result<Source, SetupError> {
        Ok(Source {
            path: std::env::var_os("PATH"),
            configured: load_user_cargo()?,
            home: Homes::of_this_process(),
            cache: cache_folder().ok(),
        })
    }
}

const TIMEOUT: Duration = Duration::from_secs(20);

/// Finds what an audit of the file needs to know before it builds, and refuses what Chaos cannot
/// audit. Changes nothing in the project.
pub fn find_workspace(project: &Project, settings: &Settings) -> Result<Workspace, SetupError> {
    let source = Source::of_this_process()?;
    find_workspace_with(project, settings, &source, TIMEOUT)
}

fn find_workspace_with(
    project: &Project,
    settings: &Settings,
    source: &Source,
    timeout: Duration,
) -> Result<Workspace, SetupError> {
    let toolchain = usable_toolchain(project, source, timeout)?;
    let read = metadata(&toolchain, &project.root, timeout)?;
    let Some(own) = read.package_in(&project.root) else {
        return Err(SetupError::NoRustPackage {
            file: project.file.clone(),
            manifest: project.root.join(MANIFEST),
        });
    };
    let edition = own.edition()?;
    own.refuse_if_never_tested(project)?;
    check_copied(project, settings, &toolchain, &read, timeout)?;
    let targets = own.targets();
    Ok(Workspace {
        chosen: chosen(project, settings, &read, &targets)?,
        targets,
        edition,
        package: own.name.clone(),
        folder: own.folder(),
        dependents: read.dependents(own),
        members: read.packages.iter().map(Package::folder).collect(),
        features: settings.features.clone(),
        configs_above: configs_above(project, source),
        root: read.workspace_root,
        toolchain,
    })
}

/// The toolchain of a project for `chaos check`, with the refusals that do not depend on a file.
/// The folder can also be the top of a workspace, which needs no package of its own.
pub(crate) fn check_folder(project: &Project) -> Result<Toolchain, SetupError> {
    let source = Source::of_this_process()?;
    let toolchain = usable_toolchain(project, &source, TIMEOUT)?;
    let read = metadata(&toolchain, &project.root, TIMEOUT)?;
    if let Some(own) = read.package_in(&project.root) {
        own.edition()?;
    }
    Ok(toolchain)
}

fn usable_toolchain(
    project: &Project,
    source: &Source,
    timeout: Duration,
) -> Result<Toolchain, SetupError> {
    if !project.root.join(MANIFEST).is_file() {
        return Err(SetupError::NoCargoToml {
            folder: (project.file.parent().unwrap_or(&project.root)).to_path_buf(),
            top: project.copy_root.clone(),
        });
    }
    let configs = Configs::around(&project.root, source.home.of_cargo().as_deref());
    if let Some((file, value)) = configs.build("rustc-workspace-wrapper")
        && !value.is_empty()
    {
        return Err(SetupError::RustcWorkspaceWrapper {
            file: file.to_path_buf(),
            value: value.to_string(),
        });
    }
    find_toolchain(project, source, timeout)
}

const MANIFEST: &str = "Cargo.toml";

// The toolchain.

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
fn find_toolchain(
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
fn name_for_rustup(sysroot: &Path, asked: &Path) -> Option<String> {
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

// What cargo says about the packages.

/// The part of `cargo metadata --no-deps` that is used. The packages are those of the workspace.
#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_root: PathBuf,
}

#[derive(Debug, Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    edition: String,
    dependencies: Vec<Dependency>,
    targets: Vec<CargoTarget>,
}

#[derive(Debug, Deserialize)]
struct Dependency {
    /// Only for one from a folder.
    path: Option<PathBuf>,
    /// `dev`, `build`, or none for a usual one.
    kind: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
    src_path: PathBuf,
    #[serde(default)]
    test: bool,
    #[serde(default)]
    doctest: bool,
}

fn metadata(
    toolchain: &Toolchain,
    folder: &Path,
    timeout: Duration,
) -> Result<Metadata, SetupError> {
    let mut command = toolchain.command(&toolchain.cargo);
    command.args(["metadata", "--no-deps", "--offline"]).args([
        "--format-version",
        "1",
        "--color",
        "never",
    ]);
    let answer = ask_in(
        folder,
        METADATA_CAP,
        &mut command,
        &toolchain.cargo,
        timeout,
    )?;
    let failed = |detail: &str| SetupError::CargoFailed {
        folder: folder.to_path_buf(),
        detail: detail.trim().to_string(),
    };
    if !answer.status.success() {
        return Err(failed(&answer.stderr));
    }
    serde_json::from_str(&answer.stdout).map_err(|error| failed(&error.to_string()))
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Metadata {
    fn package_in(&self, folder: &Path) -> Option<&Package> {
        let folder = real(folder);
        let mut packages = self.packages.iter();
        packages.find(|package| real(&package.folder()) == folder)
    }

    fn dependents(&self, own: &Package) -> Vec<String> {
        let mut reached = BTreeSet::from([own.folder()]);
        loop {
            let before = reached.len();
            for package in &self.packages {
                let mut paths = package.dependencies.iter().filter_map(|d| d.path.as_ref());
                if paths.any(|path| reached.contains(path)) {
                    reached.insert(package.folder());
                }
            }
            if reached.len() == before {
                break;
            }
        }
        let others = self.packages.iter().filter(|package| {
            package.manifest_path != own.manifest_path && reached.contains(&package.folder())
        });
        others.map(|package| package.name.clone()).collect()
    }
}

impl Package {
    fn folder(&self) -> PathBuf {
        let folder = self.manifest_path.parent();
        folder.unwrap_or(&self.manifest_path).to_path_buf()
    }

    fn edition(&self) -> Result<Edition, SetupError> {
        match self.edition.as_str() {
            "2018" => Ok(Edition::E2018),
            "2021" => Ok(Edition::E2021),
            "2024" => Ok(Edition::E2024),
            found => Err(SetupError::UnsupportedEdition {
                manifest: self.manifest_path.clone(),
                found: found.to_string(),
            }),
        }
    }

    /// An error for the main file of something that no test runs, wherever the manifest puts it.
    /// Those in their usual folders are refused by `refused` already.
    fn refuse_if_never_tested(&self, project: &Project) -> Result<(), SetupError> {
        let file = real(&project.file);
        let shown = file.strip_prefix(real(&project.root)).unwrap_or(&file);
        let shown = shown.display().to_string();
        let mut targets = self.targets.iter();
        let Some(target) = targets.find(|target| real(&target.src_path) == file) else {
            return Ok(());
        };
        match target.kind.first().map(String::as_str) {
            Some("custom-build") => Err(SetupError::BuildScript(shown)),
            Some("bench") => Err(SetupError::Benchmark(shown)),
            Some("example") => Err(SetupError::Example(shown)),
            Some("test") => Err(SetupError::TestFile(shown)),
            _ => Ok(()),
        }
    }

    fn targets(&self) -> Vec<Target> {
        // Cargo has just read it, so it is there and it is TOML.
        let manifest = read_toml(&self.manifest_path).unwrap_or_default();
        let targets = self.targets.iter().filter_map(|target| {
            let kind = match target.kind.first()?.as_str() {
                "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" => TargetKind::Lib,
                "proc-macro" => TargetKind::ProcMacro,
                "bin" => TargetKind::Bin,
                "test" => TargetKind::Test,
                _ => return None,
            };
            Some(Target {
                package: self.name.clone(),
                name: target.name.clone(),
                kind,
                source: target.src_path.clone(),
                harness: has_harness(&manifest, kind, &target.name),
                test: target.test,
                doctest: target.doctest,
            })
        });
        targets.collect()
    }
}

fn has_harness(manifest: &Table, kind: TargetKind, name: &str) -> bool {
    let list = |key: &str| {
        let mut entries = manifest.get(key)?.as_array()?.iter();
        entries.find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
    };
    let entry = match kind {
        TargetKind::Lib | TargetKind::ProcMacro => manifest.get("lib"),
        TargetKind::Bin => list("bin"),
        TargetKind::Test => list("test"),
    };
    let harness = entry.and_then(|entry| entry.get("harness")?.as_bool());
    harness.unwrap_or(true)
}

/// What `tests` in chaos.toml picks. An entry counts from the folder of chaos.toml, or else from
/// the top of the workspace, so that the tests of another package can be named.
fn chosen(
    project: &Project,
    settings: &Settings,
    read: &Metadata,
    own: &[Target],
) -> Result<Vec<Target>, SetupError> {
    let is_run = |target: &Target| target.test || target.doctest;
    let Some(entries) = &settings.tests else {
        return Ok(own.iter().filter(|t| is_run(t)).cloned().collect());
    };
    let all: Vec<Target> = read.packages.iter().flat_map(Package::targets).collect();
    let picked_by = |place: &Path| -> Vec<Target> {
        let place = real(place);
        if let Some(package) = read.package_in(&place) {
            return package.targets().into_iter().filter(is_run).collect();
        }
        let picked = all.iter().filter_map(|target| {
            let source = real(&target.source);
            // Who names the file itself wants it to run, also when `cargo test` passes it over.
            let is_named = source == place;
            let is_picked = is_named || (is_run(target) && source.starts_with(&place));
            is_picked.then(|| Target {
                test: target.test || is_named,
                ..target.clone()
            })
        });
        picked.collect()
    };
    let mut chosen: Vec<Target> = vec![];
    for entry in entries {
        let places = [&project.root, &read.workspace_root].map(|top| top.join(entry));
        let picked = places.iter().map(|place| picked_by(place));
        let Some(picked) = picked.into_iter().find(|picked| !picked.is_empty()) else {
            return Err(SetupError::InvalidValue {
                file: project.root.join("chaos.toml"),
                key: "tests",
                allowed: format!(
                    "a list of test programs, such as `tests/it.rs`, and of folders of packages (nothing that `cargo test` runs is at `{entry}`)"
                ),
            });
        };
        for target in picked {
            if !chosen.contains(&target) {
                chosen.push(target);
            }
        }
    }
    Ok(chosen)
}

/// Whether everything that cargo reads for the build is in the copy: the whole workspace, and the
/// packages from other folders.
fn check_copied(
    project: &Project,
    settings: &Settings,
    toolchain: &Toolchain,
    read: &Metadata,
    timeout: Duration,
) -> Result<(), SetupError> {
    let top = real(&project.copy_root);
    let is_inside = |folder: &Path| {
        let written = folder.starts_with(&top) || folder.starts_with(&project.copy_root);
        written && real(folder).starts_with(&top)
    };
    if !is_inside(&read.workspace_root) {
        return Err(SetupError::WorkspaceOutside {
            folder: project.root.clone(),
            root: read.workspace_root.clone(),
            top: project.copy_root.clone(),
        });
    }
    let rules = Rules::new(&settings.exclude);
    let members: BTreeSet<PathBuf> = read.packages.iter().map(Package::folder).collect();
    // Who needs a folder, and the folder. Cargo reads all packages of a workspace, whichever it
    // builds.
    let mut waiting = patched(&read.workspace_root);
    for package in &read.packages {
        waiting.push((read.workspace_root.clone(), package.folder()));
        waiting.extend(package.needs(true));
    }
    let mut seen = BTreeSet::new();
    while let Some((needed_by, folder)) = waiting.pop() {
        if !seen.insert(folder.clone()) {
            continue;
        }
        if !is_inside(&folder) {
            return Err(SetupError::PackageOutside {
                needed_by,
                folder,
                top: project.copy_root.clone(),
            });
        }
        if let Ok(rel) = real(&folder).strip_prefix(&top)
            && rules.excludes_path(&top, rel)
        {
            return Err(SetupError::Excluded {
                path: folder,
                settings: project.root.join("chaos.toml"),
                exclude: settings.exclude.join(", "),
            });
        }
        if members.contains(&folder) {
            continue;
        }
        // What cargo cannot read alone shows in the build, with cargo's own words.
        if let Ok(there) = metadata(toolchain, &folder, timeout)
            && let Some(package) = there.package_in(&folder)
        {
            waiting.extend(package.needs(false));
        }
    }
    Ok(())
}

impl Package {
    /// The folders of the packages that this one needs, each with this one's own. Those that only
    /// its tests need count for a package of the workspace alone.
    fn needs(&self, with_tests: bool) -> Vec<(PathBuf, PathBuf)> {
        let needed = self.dependencies.iter();
        let needed = needed.filter(|d| with_tests || d.kind.as_deref() != Some("dev"));
        let folders = needed.filter_map(|d| d.path.clone());
        folders.map(|folder| (self.folder(), folder)).collect()
    }
}

/// The folders that the manifest at the top puts in the place of packages from elsewhere.
fn patched(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let manifest = read_toml(&root.join(MANIFEST)).unwrap_or_default();
    let patches = manifest.get("patch").and_then(Value::as_table);
    let tables = patches.into_iter().flat_map(Table::values);
    let entries = tables
        .chain(manifest.get("replace"))
        .filter_map(Value::as_table)
        .flat_map(Table::values);
    let paths = entries.filter_map(|entry| entry.get("path")?.as_str());
    paths
        .map(|path| (root.to_path_buf(), without_dots(&root.join(path))))
        .collect()
}

// What the manifests and the config files of cargo say.

/// `None` for a file that is not there or cannot be read. Cargo tells about it when it matters.
fn read_toml(file: &Path) -> Option<Table> {
    // Not something that waits for a writer.
    let text = file.is_file().then(|| fs::read_to_string(file).ok())??;
    text.parse().ok()
}

/// The top of the workspace around the package in `folder`, looking no higher than `boundary`.
/// `None` when there is none. A package that the workspace leaves out counts too: cargo looks
/// there all the same, and copying more changes nothing.
pub(crate) fn workspace_around<'a>(folder: &'a Path, boundary: &Path) -> Option<&'a Path> {
    let own = read_toml(&folder.join(MANIFEST))?;
    let named = own
        .get("package")
        .and_then(|package| package.get("workspace"));
    let named = named.and_then(Value::as_str);
    let named = named.map(|path| without_dots(&folder.join(path)));
    let mut folders = folder
        .ancestors()
        .take_while(|above| above.starts_with(boundary));
    folders.find(|above| match &named {
        Some(named) => above == named,
        None => read_toml(&above.join(MANIFEST)).is_some_and(|m| m.contains_key("workspace")),
    })
}

/// The config files that cargo reads when it starts in a folder, the nearest first.
struct Configs(Vec<(PathBuf, Table)>);

impl Configs {
    fn around(folder: &Path, cargo_home: Option<&Path>) -> Configs {
        let mut files: Vec<PathBuf> = folder.ancestors().filter_map(config_in).collect();
        if let Some(file) = cargo_home.and_then(config_of)
            && !files.contains(&file)
        {
            files.push(file);
        }
        let read = files.into_iter().filter_map(|file| {
            let table = read_toml(&file)?;
            Some((file, table))
        });
        Configs(read.collect())
    }

    /// A text below `[build]`, from the nearest file that has it, with that file.
    fn build(&self, key: &str) -> Option<(&Path, &str)> {
        self.0.iter().find_map(|(file, table)| {
            let value = table.get("build")?.get(key)?.as_str()?;
            Some((file.as_path(), value))
        })
    }
}

fn config_in(folder: &Path) -> Option<PathBuf> {
    config_of(&folder.join(".cargo"))
}

/// Of the two names cargo takes the old one when both are there.
fn config_of(folder: &Path) -> Option<PathBuf> {
    let mut files = ["config", "config.toml"]
        .map(|name| folder.join(name))
        .into_iter();
    files.find(|file| file.is_file())
}

/// See `Workspace::configs_above`. Those that cargo also finds from the copy are left out.
fn configs_above(project: &Project, source: &Source) -> Vec<PathBuf> {
    let cargo_home = source.home.of_cargo();
    let cache = source.cache.as_deref().map(real);
    let found_there = |folder: &Path| {
        cargo_home.as_deref() == Some(&folder.join(".cargo"))
            || cache
                .as_ref()
                .is_some_and(|cache| cache.starts_with(folder))
    };
    let above = project.copy_root.ancestors().skip(1);
    above
        .filter(|folder| !found_there(folder))
        .filter_map(config_in)
        .collect()
}

/// The folder that `build.target-dir` names, for the copy to leave out. Cargo marks the one that it
/// makes itself, so this is for one that was there before. `None` when the audited file or its
/// package is in it.
pub(crate) fn target_folder(project: &Project) -> Option<PathBuf> {
    let cargo_home = Homes::of_this_process().of_cargo();
    let configs = Configs::around(&project.root, cargo_home.as_deref());
    let (file, set) = configs.build("target-dir")?;
    // Beside the folder `.cargo`.
    let base = file.parent()?.parent()?;
    let folder = real(&without_dots(&base.join(set)));
    let holds_source = project.root.starts_with(&folder) || project.file.starts_with(&folder);
    (!holds_source).then_some(folder)
}

// Files that no audit is for.

/// Whether a file is a test by its name. `rel` is its path from the folder of its package.
pub(crate) fn is_test_file(rel: &Path) -> bool {
    let name = rel.file_name().and_then(OsStr::to_str).unwrap_or("");
    let is_named = name == "tests.rs" || name.ends_with("_test.rs") || name.ends_with("_tests.rs");
    let mut folders = rel.parent().into_iter().flat_map(Path::iter);
    is_named || folders.any(|part| part == "tests" || part == "benches" || part == "examples")
}

/// Why a file is not audited, by its name alone, or `None`.
pub(crate) fn refused(rel: &Path) -> Option<SetupError> {
    let shown = rel.display().to_string();
    let mut parts = rel.iter();
    match parts.next()?.to_str() {
        Some("build.rs") => Some(SetupError::BuildScript(shown)),
        Some("benches") if parts.next().is_some() => Some(SetupError::Benchmark(shown)),
        Some("examples") if parts.next().is_some() => Some(SetupError::Example(shown)),
        _ => is_test_file(rel).then_some(SetupError::TestFile(shown)),
    }
}

#[cfg(test)]
mod tests;
