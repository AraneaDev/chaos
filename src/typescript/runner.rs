//! Which program runs the tests of a Node project: the runner, its version, the folder it
//! runs in, its config and the Node that runs it.
//!
//! The runner comes from the project's `node_modules`, as pytest comes from its virtual
//! environment. Node never does: a project must not decide which program Chaos starts.

use crate::config::{Settings, load_user_node};
use crate::project::{Project, SetupError, ask};
use serde_json::Value;
use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerKind {
    Vitest,
    Jest,
}

impl RunnerKind {
    const ALL: [RunnerKind; 2] = [RunnerKind::Vitest, RunnerKind::Jest];

    /// The name of its package and of its command.
    pub fn name(self) -> &'static str {
        match self {
            RunnerKind::Vitest => "vitest",
            RunnerKind::Jest => "jest",
        }
    }

    fn supports(self, major: u32) -> bool {
        match self {
            RunnerKind::Vitest => (4..=5).contains(&major),
            RunnerKind::Jest => major == 30,
        }
    }

    /// The names of its config files, in the order in which it looks for them itself.
    fn config_names(self) -> impl Iterator<Item = String> {
        let (names, extensions): (&[&str], &[&str]) = match self {
            RunnerKind::Vitest => (
                &["vitest.config", "vite.config"],
                &["ts", "mts", "cts", "js", "mjs", "cjs"],
            ),
            RunnerKind::Jest => (
                &["jest.config"],
                &["js", "ts", "mjs", "mts", "cjs", "cts", "json"],
            ),
        };
        names
            .iter()
            .flat_map(move |name| extensions.iter().map(move |ext| format!("{name}.{ext}")))
    }
}

impl fmt::Display for RunnerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// `4.1.12`, `v22.20.0` and `5.0.0-beta.1`.
    fn parse(text: &str) -> Option<Version> {
        let text = text.trim();
        let mut parts = text.strip_prefix('v').unwrap_or(text).splitn(3, '.');
        let mut number = || -> Option<u32> {
            let part = parts.next()?;
            let end = part.find(|c: char| !c.is_ascii_digit());
            part[..end.unwrap_or(part.len())].parse().ok()
        };
        Some(Version {
            major: number()?,
            minor: number()?,
            patch: number()?,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// How the tests of the project run. The paths are those of the original project, and
/// `Sandbox::path_of` gives the ones in the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runner {
    pub kind: RunnerKind,
    /// Of the installed package.
    pub version: Version,
    /// The file the runner would read, which is `package.json` for jest settings in there.
    /// `None` when there is none, and the runner uses its defaults.
    pub config: Option<PathBuf>,
    /// Where the runner is started. This can be a folder above `Project::root`: the top of
    /// a workspace that tests all its packages together.
    pub package_root: PathBuf,
    /// Node itself, not a version manager that stands in front of it.
    pub node: PathBuf,
}

const OLDEST_NODE: u32 = 22;

/// Where Node can come from, replaceable in tests.
#[derive(Debug, Clone, Default)]
struct NodeSource {
    /// As in the environment variable `PATH`.
    path: Option<OsString>,
    /// From the user's own settings file.
    configured: Option<PathBuf>,
}

/// Finds the runner of the project and the Node for it. Starts Node once, outside the
/// project, and reads the rest from files.
pub fn find_runner(project: &Project, settings: &Settings) -> Result<Runner, SetupError> {
    let node = NodeSource {
        path: std::env::var_os("PATH"),
        configured: load_user_node()?,
    };
    find_runner_with(project, settings, &node, Duration::from_secs(20))
}

fn find_runner_with(
    project: &Project,
    settings: &Settings,
    node: &NodeSource,
    timeout: Duration,
) -> Result<Runner, SetupError> {
    let packages = packages_around(project)?;
    let (package, kind) = choose(project, &packages, settings.runner)?;
    let version = installed_version(project, package, kind)?;
    let config = match package.script_config(kind) {
        Some(named) if !named.starts_with(&project.copy_root) => {
            return Err(SetupError::RunnerConfigOutside {
                config: named,
                folder: project.copy_root.clone(),
            });
        }
        Some(named) if named.is_file() => Some(named),
        _ => package.config(kind),
    };
    Ok(Runner {
        kind,
        version,
        config,
        package_root: package.folder.clone(),
        node: find_node(&project.copy_root, node, timeout)?,
    })
}

/// A folder with a `package.json`.
struct Package {
    folder: PathBuf,
    json: Value,
}

/// The packages that hold the audited file, the nearest first, up to the top of the copy.
fn packages_around(project: &Project) -> Result<Vec<Package>, SetupError> {
    let mut found = vec![];
    let start = project.file.parent().unwrap_or(&project.file);
    for folder in start.ancestors() {
        if !folder.starts_with(&project.copy_root) {
            break;
        }
        if let Some(json) = read_package_json(folder)?
            && is_package(&json)
        {
            let folder = folder.to_path_buf();
            found.push(Package { folder, json });
        }
    }
    if found.is_empty() {
        // Without a package there can still be a runner and a config beside the code.
        found.push(Package {
            folder: project.root.clone(),
            json: Value::Null,
        });
    }
    Ok(found)
}

/// A `package.json` with no more than `{"type": "module"}` only tells Node how to read the
/// files below it.
pub(crate) fn is_package(json: &Value) -> bool {
    const KEYS: [&str; 5] = [
        "name",
        "scripts",
        "dependencies",
        "devDependencies",
        "workspaces",
    ];
    KEYS.iter().any(|key| json.get(key).is_some())
}

/// `None` when the folder has none.
pub(crate) fn read_package_json(folder: &Path) -> Result<Option<Value>, SetupError> {
    const CAP: u64 = 8 * 1024 * 1024;
    let file = folder.join("package.json");
    let failed = |source| SetupError::ReadFile {
        file: file.clone(),
        source,
    };
    let bad = |detail: String| SetupError::BadFile {
        file: file.clone(),
        detail,
    };
    // Non-blocking, so that opening a FIFO returns at once.
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&file);
    let opened = match opened {
        Ok(opened) => opened,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    if !opened.metadata().map_err(failed)?.is_file() {
        return Err(bad("this is not a regular file".to_string()));
    }
    let mut bytes = vec![];
    opened.take(CAP).read_to_end(&mut bytes).map_err(failed)?;
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice(text)
        .map(Some)
        .map_err(|e| bad(e.to_string()))
}

impl Package {
    /// The runner that the `test` script starts, or the scripts named `test:...` when that
    /// one starts none itself.
    fn named_by_script(&self) -> Vec<RunnerKind> {
        let starts = |scripts: &[&str]| -> Vec<RunnerKind> {
            let started =
                |kind: &RunnerKind| scripts.iter().any(|s| options_of(s, *kind).is_some());
            RunnerKind::ALL.into_iter().filter(started).collect()
        };
        let main = starts(&self.scripts(|name| name == "test"));
        if main.is_empty() {
            starts(&self.scripts(|name| name.starts_with("test:")))
        } else {
            main
        }
    }

    fn scripts(&self, wanted: impl Fn(&str) -> bool) -> Vec<&str> {
        let Some(scripts) = self.json.get("scripts").and_then(Value::as_object) else {
            return vec![];
        };
        let wanted = scripts.iter().filter(|(name, _)| wanted(name));
        wanted.filter_map(|(_, script)| script.as_str()).collect()
    }

    /// The config file that the script gives the runner.
    fn script_config(&self, kind: RunnerKind) -> Option<PathBuf> {
        let mut scripts = self.scripts(|name| name == "test");
        scripts.extend(self.scripts(|name| name.starts_with("test:")));
        let mut all = scripts.iter().filter_map(|s| options_of(s, kind));
        let named = all.find_map(|options| {
            let mut options = options.iter();
            while let Some(option) = options.next() {
                if ["--config", "-c"].contains(option) {
                    return options.next().copied();
                }
                let value = option.strip_prefix("--config=");
                if let Some(value) = value.or_else(|| option.strip_prefix("-c=")) {
                    return Some(value);
                }
            }
            None
        })?;
        // jest also takes its settings here, as JSON.
        (!named.starts_with('{')).then(|| without_dots(&self.folder.join(named)))
    }

    /// The config file that the runner finds by itself in this folder.
    fn config(&self, kind: RunnerKind) -> Option<PathBuf> {
        let mut files = kind.config_names().map(|name| self.folder.join(name));
        files.find(|file| file.is_file()).or_else(|| {
            let inside = kind == RunnerKind::Jest && self.json.get("jest").is_some();
            inside.then(|| self.folder.join("package.json"))
        })
    }

    /// The runners that have a config here. One of Vite says nothing about tests, unless it
    /// speaks of vitest.
    fn named_by_config(&self) -> Vec<RunnerKind> {
        let names = |kind: &RunnerKind| {
            self.config(*kind).is_some_and(|file| {
                let vite = file.file_stem().is_some_and(|stem| stem == "vite.config");
                !vite || std::fs::read_to_string(&file).is_ok_and(|text| text.contains("vitest"))
            })
        };
        RunnerKind::ALL.into_iter().filter(names).collect()
    }

    fn depends_on(&self, kind: RunnerKind) -> bool {
        ["devDependencies", "dependencies"].iter().any(|key| {
            let packages = self.json.get(key);
            packages.is_some_and(|p| p.get(kind.name()).is_some())
        })
    }
}

/// What follows the runner in the command that starts it, `None` when the script does not.
/// Words are split at spaces: a shell would do better, but a script that hides the runner
/// from this has a config or a dependency that names it, or the `runner` setting.
fn options_of(script: &str, kind: RunnerKind) -> Option<Vec<&str>> {
    let around = |c: char| "\"'();".contains(c);
    let mut words = script.split_whitespace();
    let start = words.by_ref().find(|word| {
        let word = word.trim_matches(around);
        let name = word.rsplit('/').next().unwrap_or(word);
        let name = name.split('@').next().unwrap_or(name);
        let stem = ["js", "mjs"].iter().find_map(|ext| {
            let stem = name.strip_suffix(ext)?;
            stem.strip_suffix('.')
        });
        !word.starts_with('-') && stem.unwrap_or(name) == kind.name()
    })?;
    if start.ends_with(';') {
        return Some(vec![]);
    }
    let same_command = words.take_while(|word| !["&&", "||", "|", ";", "&"].contains(word));
    Some(same_command.map(|word| word.trim_matches(around)).collect())
}

/// Without `.` and `..`, by text alone, since the place need not exist.
fn without_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// The folder of the runner's package, found as Node does: in the `node_modules` of the
/// package or of a folder above it, no higher than the top of the copy.
fn installed(project: &Project, package: &Package, kind: RunnerKind) -> Option<PathBuf> {
    package
        .folder
        .ancestors()
        .take_while(|folder| folder.starts_with(&project.copy_root))
        .map(|folder| folder.join("node_modules").join(kind.name()))
        .find(|folder| folder.join("package.json").is_file())
}

fn installed_version(
    project: &Project,
    package: &Package,
    kind: RunnerKind,
) -> Result<Version, SetupError> {
    let folder = installed(project, package, kind)
        .ok_or_else(|| not_installed(project, &package.folder, Some(kind)))?;
    let json = read_package_json(&folder)?.unwrap_or(Value::Null);
    let text = json.get("version").and_then(Value::as_str).unwrap_or("");
    Version::parse(text)
        .filter(|version| kind.supports(version.major))
        .ok_or_else(|| SetupError::UnsupportedRunner {
            folder: package.folder.clone(),
            runner: kind.name(),
            found: if text.is_empty() {
                "without a version"
            } else {
                text
            }
            .to_string(),
        })
}

fn not_installed(project: &Project, folder: &Path, kind: Option<RunnerKind>) -> SetupError {
    let folders = folder.ancestors();
    let plug_and_play = folders
        .take_while(|folder| folder.starts_with(&project.copy_root))
        .flat_map(|folder| [".pnp.cjs", ".pnp.js"].map(|name| folder.join(name)))
        .find(|file| file.is_file());
    if let Some(file) = plug_and_play {
        return SetupError::PlugAndPlay { file };
    }
    SetupError::NoRunner {
        what: match kind {
            Some(kind) => format!("{kind} is not"),
            None => "Neither vitest nor jest is".to_string(),
        },
        folder: folder.to_path_buf(),
        top: project.copy_root.clone(),
    }
}

/// The package to run the tests from, and the runner.
///
/// The nearest package whose script or config names a runner decides, since that is where
/// its tests are run. In a workspace a package often only depends on the runner, which tells
/// the kind, while the script and the config are at the top.
fn choose<'a>(
    project: &Project,
    packages: &'a [Package],
    setting: Option<RunnerKind>,
) -> Result<(&'a Package, RunnerKind), SetupError> {
    let both = |package: &Package| SetupError::TwoRunners {
        folder: package.folder.clone(),
        settings: project.root.join("chaos.toml"),
    };
    let mut kinds = setting.map_or(RunnerKind::ALL.to_vec(), |kind| vec![kind]);
    let mut depends = None;
    for package in packages {
        let wanted = |named: Vec<RunnerKind>| -> Vec<RunnerKind> {
            named.into_iter().filter(|k| kinds.contains(k)).collect()
        };
        let mut named = wanted(package.named_by_script());
        if named.len() != 1 {
            let mut configs = wanted(package.named_by_config());
            configs.retain(|kind| installed(project, package, *kind).is_some());
            if named.is_empty() || configs.len() == 1 {
                named = configs;
            }
        }
        match named[..] {
            [] => {}
            [kind] => return Ok((package, kind)),
            _ => return Err(both(package)),
        }
        let here: Vec<_> = (kinds.iter().copied())
            .filter(|kind| package.depends_on(*kind))
            .filter(|kind| installed(project, package, *kind).is_some())
            .collect();
        if depends.is_none() && !here.is_empty() {
            depends = Some(package);
            if here.len() == 1 {
                kinds = here;
            }
        }
    }
    let package = depends.unwrap_or(&packages[0]);
    let found: Vec<_> = (kinds.iter().copied())
        .filter(|kind| installed(project, package, *kind).is_some())
        .collect();
    match found[..] {
        [] => Err(not_installed(project, &package.folder, setting)),
        [kind] => Ok((package, kind)),
        _ => Err(both(package)),
    }
}

/// The Node of the user's own settings file, else the first on the path that is not in the
/// project. `npx` and scripts put the project's `node_modules/.bin` on the path, and a
/// project must not decide which program runs.
fn find_node(
    copy_root: &Path,
    source: &NodeSource,
    timeout: Duration,
) -> Result<PathBuf, SetupError> {
    let node = match &source.configured {
        Some(node) => node.clone(),
        None => {
            let path = source.path.clone().unwrap_or_default();
            std::env::split_paths(&path)
                .filter(|folder| folder.is_absolute())
                .map(|folder| folder.join("node"))
                .find(|node| {
                    let can_run = std::fs::metadata(node)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
                    can_run && stays_outside(node, copy_root)
                })
                .ok_or(SetupError::NoNode)?
        }
    };
    // A version manager puts a program of its own on the path, which chooses a Node by the
    // folder it is started in. Asked for its real place, outside the project, the choice is
    // the user's and stays the same for the whole run.
    let mut command = Command::new(&node);
    command
        .args(["-p", "process.version + '\\n' + process.execPath"])
        .env_remove("NODE_OPTIONS");
    let answer = ask(&mut command, &node, timeout)?;
    let failed = |detail: &str| SetupError::InterpreterFailed {
        python: node.clone(),
        detail: detail.trim().to_string(),
    };
    if !answer.status.success() {
        return Err(failed(&answer.stderr));
    }
    let unexpected = || failed(&format!("unexpected answer: {}", answer.stdout.trim()));
    let mut lines = answer.stdout.lines();
    let version = lines.next().and_then(Version::parse);
    let version = version.ok_or_else(unexpected)?;
    if version.major < OLDEST_NODE {
        return Err(SetupError::UnsupportedNode {
            node: node.clone(),
            found: version.to_string(),
        });
    }
    let real = lines.next().map(PathBuf::from);
    real.filter(|real| real.is_absolute() && real.is_file())
        .ok_or_else(unexpected)
}

/// Whether neither the file nor any link on the way to it is in `folder`, which could change
/// where such a link leads.
fn stays_outside(file: &Path, folder: &Path) -> bool {
    let mut file = file.to_path_buf();
    for _ in 0..40 {
        let (Some(parent), Some(name)) = (file.parent(), file.file_name()) else {
            return false;
        };
        let Ok(parent) = parent.canonicalize() else {
            return false;
        };
        if parent.starts_with(folder) {
            return false;
        }
        match std::fs::read_link(parent.join(name)) {
            Ok(target) => file = parent.join(target),
            Err(_) => return true,
        }
    }
    false
}

#[cfg(test)]
mod tests;
