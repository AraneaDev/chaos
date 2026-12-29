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
//!   An older rustup does not know that variable, see `check_rustup`.
//!   One behind the shim of a version manager is not recognised, so an old one there can still
//!   download a toolchain. That is a known limit.
//! - `RUSTUP_TOOLCHAIN` can also be the path of a toolchain, for one that was linked.
//! - `rustup show active-toolchain` starts nothing of the toolchain, and names one that comes from
//!   `path` in rust-toolchain.toml by that path.
//! - `cargo metadata --no-deps` starts none of the programs that a config can set: not `rustc`,
//!   `rustc-wrapper`, `rustc-workspace-wrapper`, `rustdoc` or a credential provider, not one from
//!   `[env]`, and an alias called `metadata` is passed over. A build does start them.
//!
//! The copy that is built lies elsewhere, so neither rustup nor cargo would find there what belongs
//! to the folder of the project. That is why all of it is looked up here.

mod configs;
mod toolchain;

use super::modules::is_only_for_tests;
use crate::config::Settings;
use crate::project::{Project, SetupError, ask_in};
use crate::sandbox::Rules;
use crate::typescript::runner::without_dots;
pub(crate) use configs::{Configs, config_in, programs_of_variables, without_included};
use configs::{configs_above, configs_above_cache, read_toml};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;
use toml::{Table, Value};
pub use toolchain::{Homes, Toolchain};
pub(crate) use toolchain::{
    RUST_OLDEST, RUST_OLDEST_TEXT, RUSTUP_OLDEST_TEXT, cargo_in, check_rustup, has_no_toolchain,
    toolchain_by_path,
};
use toolchain::{Source, find_toolchain};

/// What `cargo metadata` can answer at most. A workspace of hundreds of packages has megabytes.
const METADATA_CAP: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    E2018,
    E2021,
    E2024,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Lib,
    ProcMacro,
    Bin,
    Test,
    Bench,
    Example,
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
    /// Whether its tests run: `cargo test` does it, or chaos.toml names its file.
    pub test: bool,
    /// `cargo test` does not run its tests by itself.
    pub passed_over: bool,
    /// It has `required-features`. Cargo passes it over when one of them is off, but it stops when
    /// such a target is asked for by its name.
    pub needs_features: bool,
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
    /// As cargo has to get them for these packages, see `Metadata::features`.
    pub features: Features,
    /// The config files of cargo in folders above the project, the nearest first. Cargo does not find
    /// them from the copy, so the build gives them to it.
    pub configs_above: Vec<PathBuf>,
    /// Config files in folders above the cache folder, the nearest first, that cargo does not read in
    /// the project. It does in the copy.
    pub configs_above_cache: Vec<PathBuf>,
    /// Config files in the copy with a file from outside it that they include. A relative path leads
    /// nowhere from the copy, and then cargo stops, so the one in the copy has to name the full path.
    pub includes_outside: Vec<(PathBuf, PathBuf)>,
}

/// How many packages a note names.
const NAMED: usize = 3;

impl Workspace {
    /// Tells which packages depend on this one while none of their tests run.
    pub(crate) fn not_run_note(&self) -> Option<String> {
        let runs = |name: &&String| self.chosen.iter().any(|target| target.package == **name);
        let mut names: Vec<&str> = (self.dependents.iter())
            .filter(|name| !runs(name))
            .map(String::as_str)
            .collect();
        let more = names.len().saturating_sub(NAMED);
        names.truncate(NAMED);
        let last = if more > 0 {
            format!("{more} more")
        } else {
            names.pop()?.to_string()
        };
        Some(if names.is_empty() {
            format!(
                "{last} depends on this package. Its tests did not run. Name it in the setting \
                 `tests`."
            )
        } else {
            format!(
                "{} and {last} depend on this package. Their tests did not run. Name them in the \
                 setting `tests`.",
                names.join(", ")
            )
        })
    }
}

impl Workspace {
    /// Of one package, with a toolchain that is not there.
    #[cfg(test)]
    pub(crate) fn for_tests(root: &Path) -> Workspace {
        Workspace {
            toolchain: Toolchain {
                cargo: "/no/cargo".into(),
                rustc: "/no/rustc".into(),
                version: (1, 94, 1),
                verbose: "rustc 1.94.1".to_string(),
                host: "h".to_string(),
                name: None,
            },
            root: root.to_path_buf(),
            package: "a".to_string(),
            folder: root.to_path_buf(),
            edition: Edition::E2021,
            targets: vec![],
            chosen: vec![],
            dependents: vec![],
            members: vec![root.to_path_buf()],
            features: Features::Default,
            configs_above: vec![],
            configs_above_cache: vec![],
            includes_outside: vec![],
        }
    }

    /// Whether the project has a `.git`, which the copy does not get.
    pub(crate) fn is_in_git(&self) -> bool {
        let mut above = self.root.ancestors();
        above.any(|folder| folder.join(".git").exists())
    }

    /// Tells of config files that cargo reads in an audit and not in the project.
    pub(crate) fn configs_note(&self) -> Option<String> {
        let files = self.configs_above_cache.iter();
        let files: Vec<String> = files.map(|file| file.display().to_string()).collect();
        let (last, others) = files.split_last()?;
        let named = if others.is_empty() {
            last.clone()
        } else {
            format!("{} and {last}", others.join(", "))
        };
        Some(format!(
            "Cargo also reads {named} in this audit, because the copy of the project is below it. In \
             the project itself it does not. To audit without it, set XDG_CACHE_HOME to a folder \
             somewhere else."
        ))
    }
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
    /// Without a harness: it has to end by a panic. For a doc test with `should_panic`.
    pub must_panic: bool,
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
    let others = check_copied(project, settings, &toolchain, &read, timeout)?;
    let targets = own.targets();
    let chosen = chosen(project, settings, &read, &targets)?;
    Ok(Workspace {
        features: read.features(project, settings, own, &chosen)?,
        chosen,
        targets,
        edition,
        package: own.name.clone(),
        folder: own.folder(),
        dependents: read.dependents(own, &others),
        members: read.packages.iter().map(Package::folder).collect(),
        configs_above: configs_above(project, source),
        configs_above_cache: configs_above_cache(project, source),
        includes_outside: Configs::around(&project.root, None).includes_outside(&project.copy_root),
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
            file: without_dots(file),
            value: value.to_string(),
        });
    }
    if let Some((name, value)) = &source.workspace_wrapper {
        return Err(SetupError::RustcWorkspaceWrapperSet {
            name,
            value: value.clone(),
        });
    }
    find_toolchain(project, source, timeout)
}

const MANIFEST: &str = "Cargo.toml";

// What cargo says about the packages.

/// The part of `cargo metadata --no-deps` that is used. The packages are those of the workspace.
#[derive(Debug, Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_root: PathBuf,
    target_directory: PathBuf,
}

#[derive(Debug, Deserialize)]
struct Package {
    name: String,
    id: String,
    /// Also those that an optional dependency makes.
    features: BTreeMap<String, Vec<String>>,
    manifest_path: PathBuf,
    edition: String,
    dependencies: Vec<Dependency>,
    targets: Vec<CargoTarget>,
}

#[derive(Debug, Deserialize)]
struct Dependency {
    name: String,
    rename: Option<String>,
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
    #[serde(default, rename = "required-features")]
    required_features: Vec<String>,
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
    // From its folder alone cargo would not know the soft link that led there, and it follows a
    // `..` in the path of a dependency from the link.
    command.arg("--manifest-path").arg(folder.join(MANIFEST));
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

/// What cargo calls each package of the workspace around `folder`, by its name. A name alone can also
/// be that of a dependency, such as the published version of the package itself. The path of the
/// folder is in it, so the copy has other ones than the project.
pub(crate) fn package_ids(
    toolchain: &Toolchain,
    folder: &Path,
) -> Result<BTreeMap<String, String>, SetupError> {
    let packages = metadata(toolchain, folder, TIMEOUT)?.packages.into_iter();
    Ok(packages.map(|package| (package.name, package.id)).collect())
}

/// The folder in which the project is built when a setting names it, for the copy to leave out. Cargo
/// marks the one that it makes itself, so this is for one that was there before. `None` when the
/// audited file or its package is in it.
///
/// Cargo itself is asked, because its versions do not agree on the folder that a relative path in an
/// included config file counts from. Without a setting it is `target`, and nothing is started.
pub(crate) fn target_folder(project: &Project) -> Option<PathBuf> {
    target_folder_with(project, &Source::of_this_process().ok()?)
}

fn target_folder_with(project: &Project, source: &Source) -> Option<PathBuf> {
    let configs = Configs::around(&project.root, source.home.of_cargo().as_deref());
    let variables = ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"];
    let is_set = variables
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    if !is_set && configs.build("target-dir").is_none() {
        return None;
    }
    let toolchain = find_toolchain(project, source, TIMEOUT).ok()?;
    let read = metadata(&toolchain, &project.root, TIMEOUT).ok()?;
    let folder = real(&read.target_directory);
    let holds_source = project.root.starts_with(&folder) || project.file.starts_with(&folder);
    (!holds_source).then_some(folder)
}

pub(crate) fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Metadata {
    fn package_in(&self, folder: &Path) -> Option<&Package> {
        let folder = real(folder);
        let mut packages = self.packages.iter();
        packages.find(|package| real(&package.folder()) == folder)
    }

    /// What to give to `--features`, so that each package that is built gets those that it has.
    ///
    /// With resolver 1 cargo gives a plain name only to the package in the folder where it starts,
    /// and stops when that one does not have it. With the later ones it goes to each package that has
    /// it. `package/name` works with all of them, for every other package.
    fn features(
        &self,
        project: &Project,
        settings: &Settings,
        own: &Package,
        chosen: &[Target],
    ) -> Result<Features, SetupError> {
        let Features::Named(names) = &settings.features else {
            return Ok(settings.features.clone());
        };
        let is_built =
            |p: &&Package| p.id == own.id || chosen.iter().any(|target| target.package == p.name);
        let built: Vec<&Package> = self.packages.iter().filter(is_built).collect();
        let mut given = vec![];
        for name in names {
            let before = given.len();
            if let Some((of, feature)) = name.split_once('/') {
                let of = of.trim_end_matches('?');
                let has = |p: &&Package| p.name == of && p.features.contains_key(feature);
                let is_known =
                    |p: &&Package| has(p) || p.dependencies.iter().any(|d| d.key() == of);
                given.extend(built.iter().any(is_known).then(|| name.clone()));
            } else {
                let having = built.iter().filter(|p| p.features.contains_key(name));
                given.extend(having.map(|p| match p.id == own.id {
                    true => name.clone(),
                    false => format!("{}/{name}", p.name),
                }));
            }
            if given.len() == before {
                let packages: Vec<&str> = built.iter().map(|p| p.name.as_str()).collect();
                return Err(SetupError::InvalidValue {
                    file: project.root.join("chaos.toml"),
                    key: "features",
                    allowed: format!(
                        "a list of features of the packages that are tested, or the text \"all\" (`{name}` is no feature of {})",
                        packages.join(" or ")
                    ),
                });
            }
        }
        Ok(Features::Named(given))
    }

    /// `others` are packages outside the workspace that lead back into it.
    fn dependents(&self, own: &Package, others: &[Package]) -> Vec<String> {
        let mut reached = BTreeSet::from([real(&own.folder())]);
        let members = self.packages.iter().map(|package| (package, true));
        let all = members.chain(others.iter().map(|other| (other, false)));
        // Each folder with those that it needs. One can have two names, by a soft link.
        let all = all.map(|(package, is_member)| {
            let needs = package.needs(is_member).into_iter();
            let needs = needs.map(|(_, folder)| real(&folder));
            (real(&package.folder()), needs.collect::<Vec<_>>())
        });
        let all: Vec<_> = all.collect();
        loop {
            let before = reached.len();
            for (folder, needs) in &all {
                if needs.iter().any(|needed| reached.contains(needed)) {
                    reached.insert(folder.clone());
                }
            }
            if reached.len() == before {
                break;
            }
        }
        let others = self.packages.iter().filter(|package| {
            package.manifest_path != own.manifest_path && reached.contains(&real(&package.folder()))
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

    /// An error for the main file of something that no test runs, wherever the manifest puts it, and
    /// for a file that is only there for the tests.
    /// Those in their usual folders are refused by `refused` already.
    fn refuse_if_never_tested(&self, project: &Project) -> Result<(), SetupError> {
        let file = real(&project.file);
        let shown = file.strip_prefix(real(&project.root)).unwrap_or(&file);
        let shown = shown.display().to_string();
        let mut targets = self.targets.iter();
        let Some(target) = targets.find(|target| real(&target.src_path) == file) else {
            let mains = self.targets.iter().map(|target| real(&target.src_path));
            return match is_only_for_tests(&file, &mains.collect::<Vec<_>>()) {
                true => Err(SetupError::OnlyForTests(shown)),
                false => Ok(()),
            };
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
                "bench" => TargetKind::Bench,
                "example" => TargetKind::Example,
                _ => return None,
            };
            Some(Target {
                package: self.name.clone(),
                name: target.name.clone(),
                kind,
                source: target.src_path.clone(),
                harness: has_harness(&manifest, kind, &target.name),
                test: target.test,
                passed_over: !target.test,
                needs_features: !target.required_features.is_empty(),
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
        TargetKind::Bench => list("bench"),
        TargetKind::Example => list("example"),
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
            let known = chosen.iter_mut().find(|known| {
                (&known.package, known.kind, &known.name)
                    == (&target.package, target.kind, &target.name)
            });
            match known {
                // Named by one entry, and only in the folder of another.
                Some(known) => known.test |= target.test,
                None => chosen.push(target),
            }
        }
    }
    Ok(chosen)
}

/// Whether everything that cargo reads for the build is in the copy: the whole workspace, and the
/// packages from other folders. Gives those of them that are not of the workspace.
fn check_copied(
    project: &Project,
    settings: &Settings,
    toolchain: &Toolchain,
    read: &Metadata,
    timeout: Duration,
) -> Result<Vec<Package>, SetupError> {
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
    let members = read.packages.iter().map(|package| real(&package.folder()));
    let members: BTreeSet<PathBuf> = members.collect();
    // Who needs a folder, and the folder. Cargo reads all packages of a workspace, whichever it
    // builds.
    let mut waiting = patched(&read.workspace_root);
    for package in &read.packages {
        waiting.push((read.workspace_root.clone(), package.folder()));
        waiting.extend(package.needs(true));
    }
    let mut others = vec![];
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
        let there_really = real(&folder);
        if members.contains(&there_really) {
            continue;
        }
        // What cargo cannot read alone shows in the build, with cargo's own words.
        if let Ok(there) = metadata(toolchain, &folder, timeout)
            && let Some(at) = there
                .packages
                .iter()
                .position(|p| real(&p.folder()) == there_really)
        {
            let package = there.packages.into_iter().nth(at);
            waiting.extend(package.iter().flat_map(|package| package.needs(false)));
            others.extend(package);
        }
    }
    Ok(others)
}

impl Dependency {
    /// By which the package that needs it calls it.
    fn key(&self) -> &str {
        self.rename.as_ref().unwrap_or(&self.name)
    }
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
