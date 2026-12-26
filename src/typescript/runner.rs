//! Which program runs the tests of a Node project: the runner, its version, the folder it
//! runs in, its config and the Node that runs it.
//!
//! The runner comes from the project's `node_modules`, as pytest comes from its virtual
//! environment. Node never does: a project must not decide which program Chaos starts.

pub use super::scripts::ScriptStart;
use super::scripts::{self, Reading};
use crate::config::{Settings, load_user_node};
use crate::project::{Project, SetupError, WideFolders, ask};
use serde_json::{Map, Value};
use std::ffi::{OsStr, OsString};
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
    pub(super) const ALL: [RunnerKind; 2] = [RunnerKind::Vitest, RunnerKind::Jest];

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
    /// What the person should know about these choices, one sentence or two each.
    pub notes: Vec<String>,
    /// The vitest configs in folders above `package_root`, the nearest first. One that lists
    /// the package as a project goes before `config`, but only vitest can tell. Empty when the
    /// settings name the config.
    pub above: Vec<Above>,
    /// What the `test` script gives to the runner and its Node.
    pub script: ScriptStart,
}

/// A config and the folder that the runner is started in for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Above {
    pub folder: PathBuf,
    pub config: PathBuf,
    /// As `Runner::script`, for the `test` script in that folder.
    pub script: ScriptStart,
    /// What to know about that script.
    pub notes: Vec<String>,
}

/// The oldest Node that Chaos runs with. There is no newest. The host check goes by it too.
pub(crate) const OLDEST_NODE: u32 = 22;
/// The same as text for messages. A test holds it to the number.
pub(crate) const OLDEST_NODE_TEXT: &str = "22";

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
    let read_scripts = settings.runner_config.is_none();
    let (package, kind) = choose(project, &packages, settings.runner, read_scripts)?;
    let version = installed_version(project, package, kind)?;
    let mut notes = vec![];
    let config = config_file(project, package, kind, settings, &mut notes)?;
    let above = match (kind, &settings.runner_config) {
        (RunnerKind::Vitest, None) => configs_above(project, package, settings),
        _ => vec![],
    };
    let script = script_start(package, kind, &mut notes);
    Ok(Runner {
        above,
        script,
        kind,
        version,
        config,
        package_root: package.folder.clone(),
        node: find_node(&project_folders(&project.copy_root), node, timeout)?,
        notes,
    })
}

/// The config file that the tests run with: the one that is set, else the one that the
/// `test` script names, else the one that the runner finds by itself. When the script is not
/// understood it is the last one, with a note. A file that is named but is not there is an
/// error, since the script itself would fail too.
fn config_file(
    project: &Project,
    package: &Package,
    kind: RunnerKind,
    settings: &Settings,
    notes: &mut Vec<String>,
) -> Result<Option<PathBuf>, SetupError> {
    let settings_file = project.root.join("chaos.toml");
    if let Some(set) = &settings.runner_config {
        let config = without_dots(&project.root.join(set));
        if !config.starts_with(&project.copy_root) || !config.is_file() {
            return Err(SetupError::InvalidValue {
                file: settings_file,
                key: "runner_config",
                allowed: format!(
                    "a file inside {} (got `{}`)",
                    project.copy_root.display(),
                    set.display()
                ),
            });
        }
        return Ok(Some(config));
    }
    let Some(script) = package.read_test() else {
        return Ok(package.config(kind));
    };
    let mut named: Option<PathBuf> = None;
    let mut without = false;
    for start in script.starts.iter().filter(|start| start.kind == kind) {
        let Some(path) = &start.config else {
            without |= start.clear;
            continue;
        };
        let problem = |problem: String| SetupError::RunnerConfig {
            script: start.script.clone(),
            file: package.folder.join("package.json"),
            problem,
            settings: settings_file.clone(),
        };
        let config = without_dots(&package.folder.join(path));
        if !config.starts_with(&project.copy_root) {
            return Err(problem(format!(
                "names the config file {}, which is not inside {}, the folder that Chaos copies.",
                config.display(),
                project.copy_root.display()
            )));
        }
        let config = in_folder(project, &config, kind)?
            .filter(|config| config.is_file())
            .ok_or_else(|| {
                let shown = config.display();
                problem(format!(
                    "names the config file {shown}, which does not exist."
                ))
            })?;
        if let Some(other) = named.as_ref().filter(|named| **named != config) {
            return Err(problem(format!(
                "starts {kind} with the config file {}, and another command that the tests run starts it with {}.",
                config.display(),
                other.display()
            )));
        }
        named = Some(config);
    }
    let own = package.config(kind);
    let agree = !without || named.is_none() || named == own;
    if script.is_complete(kind) && agree {
        return Ok(named.or(own));
    }
    notes.push(format!(
        "The `test` script in {} could not be read completely; the default {kind} config is used. Set `runner_config` in {} to choose another.",
        package.folder.join("package.json").display(),
        settings_file.display()
    ));
    Ok(own)
}

/// How the `test` script starts the runner. Several that differ cannot all be followed.
fn script_start(package: &Package, kind: RunnerKind, notes: &mut Vec<String>) -> ScriptStart {
    let starts = package.read_test().unwrap_or_default().starts;
    let mut starts = (starts.into_iter().filter(|start| start.kind == kind)).map(|start| start.how);
    let Some(mut first) = starts.next() else {
        return ScriptStart::default();
    };
    let shown = package.folder.join("package.json");
    let others: Vec<_> = starts.filter(|other| *other != first).collect();
    if !others.is_empty() {
        notes.push(format!(
            "The `test` script in {} starts {kind} more than once, in different ways. Chaos uses what they have in common.",
            shown.display()
        ));
    }
    for other in others {
        (first.environment).retain(|pair| other.environment.contains(pair));
        if first.node_flags != other.node_flags {
            first.node_flags.clear();
        }
        if first.arguments != other.arguments {
            first.arguments.clear();
        }
        let more = other.not_followed.into_iter();
        let is_new = |name: &String| !first.not_followed.contains(name);
        let more: Vec<_> = more.filter(is_new).collect();
        first.not_followed.extend(more);
    }
    if !first.not_followed.is_empty() {
        notes.push(format!(
            "The `test` script in {} uses `{}`, which Chaos does not follow. The variables that it sets for the tests have to be there when Chaos starts.",
            shown.display(),
            first.not_followed.join("`, `")
        ));
    }
    if first.is_partial {
        notes.push(format!(
            "The `test` script in {} gives {kind} something that only a shell can work out. Chaos runs the tests without that.",
            shown.display()
        ));
    }
    first
}

/// For `Runner::above`. A folder whose script or vitest cannot be used is passed over, since
/// the tests do not need it.
fn configs_above(project: &Project, package: &Package, settings: &Settings) -> Vec<Above> {
    let kind = RunnerKind::Vitest;
    let folders = package.folder.ancestors().skip(1);
    folders
        .take_while(|folder| folder.starts_with(&project.copy_root))
        .filter_map(|folder| {
            let json = read_package_json(folder).ok()?;
            let higher = Package {
                folder: folder.to_path_buf(),
                json: json.unwrap_or(Value::Null),
            };
            let config = config_file(project, &higher, kind, settings, &mut vec![]).ok()??;
            installed_version(project, &higher, kind).ok()?;
            let mut notes = vec![];
            let script = script_start(&higher, kind, &mut notes);
            Some(Above {
                folder: higher.folder,
                config,
                script,
                notes,
            })
        })
        .collect()
}

/// The file that the runner reads for the config `path`. jest also takes a folder: it uses
/// the config in there, else in the nearest folder above it, and ends at a `package.json`.
fn in_folder(
    project: &Project,
    path: &Path,
    kind: RunnerKind,
) -> Result<Option<PathBuf>, SetupError> {
    if kind != RunnerKind::Jest || !path.is_dir() {
        return Ok(Some(path.to_path_buf()));
    }
    for folder in path.ancestors() {
        if !folder.starts_with(&project.copy_root) {
            break;
        }
        let json = read_package_json(folder)?;
        let has_json = json.is_some();
        let package = Package {
            folder: folder.to_path_buf(),
            json: json.unwrap_or(Value::Null),
        };
        let config = package.config(kind);
        if config.is_some() || has_json {
            return Ok(Some(config.unwrap_or_else(|| folder.join("package.json"))));
        }
    }
    Ok(None)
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
    read_json(folder.join("package.json"), 8 * 1024 * 1024)
}

/// No more than `cap` bytes of `file` are read. `None` when there is none.
pub(crate) fn read_json(file: PathBuf, cap: u64) -> Result<Option<Value>, SetupError> {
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
    opened.take(cap).read_to_end(&mut bytes).map_err(failed)?;
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice(text)
        .map(Some)
        .map_err(|e| bad(e.to_string()))
}

impl Package {
    fn scripts(&self) -> Option<&Map<String, Value>> {
        self.json.get("scripts").and_then(Value::as_object)
    }

    /// What the `test` script starts, also through other scripts. `None` without one.
    fn read_test(&self) -> Option<Reading> {
        let scripts = self.scripts()?;
        scripts.get("test").map(|_| scripts::read(scripts, "test"))
    }

    /// The runners that the `test` script starts, or the scripts named `test:...` when that
    /// one starts none.
    fn named_by_script(&self) -> Vec<RunnerKind> {
        let mut found = self.read_test().unwrap_or_default().starts;
        if let Some(scripts) = self.scripts().filter(|_| found.is_empty()) {
            let others = scripts.keys().filter(|name| name.starts_with("test:"));
            found = others
                .flat_map(|name| scripts::read(scripts, name).starts)
                .collect();
        }
        let kinds = RunnerKind::ALL.into_iter();
        kinds
            .filter(|kind| found.iter().any(|start| start.kind == *kind))
            .collect()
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

/// Without `.` and `..`, by text alone, since the place need not exist.
pub(crate) fn without_dots(path: &Path) -> PathBuf {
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
    read_scripts: bool,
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
        let mut named = vec![];
        if read_scripts {
            named = wanted(package.named_by_script());
        }
        // A word can look like a runner, so with several names only the installed ones count.
        let is_here = |kind: &RunnerKind| installed(project, package, *kind).is_some();
        if named.len() > 1 && named.iter().any(is_here) {
            named.retain(is_here);
        }
        if named.len() != 1 {
            let mut configs = wanted(package.named_by_config());
            configs.retain(is_here);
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

/// The folders in which nothing may decide which Node starts: the copied one, and the top of
/// the workspace or repository around it, which can be more than is copied. Any folder with
/// the marks of a project counts, up to the home folder.
fn project_folders(copy_root: &Path) -> Vec<PathBuf> {
    folders_around(copy_root, &[".git", "package.json", "pnpm-workspace.yaml"])
}

/// As `project_folders`, with the names that mark a folder of a project.
pub(crate) fn folders_around(copy_root: &Path, marks: &[&str]) -> Vec<PathBuf> {
    let wide = WideFolders::of_this_process();
    let around = copy_root.ancestors().skip(1);
    let top = around
        .take_while(|folder| !wide.holds_more(folder))
        .filter(|folder| {
            marks
                .iter()
                .any(|m| folder.join(m).symlink_metadata().is_ok())
        })
        .last();
    let copied = copy_root.to_path_buf();
    top.map(Path::to_path_buf)
        .into_iter()
        .chain([copied])
        .collect()
}

/// The Node of the user's own settings file, else the first on the path that the project has
/// no say in. `npx` and scripts put the project's `node_modules/.bin` on the path, and a
/// project must not decide which program runs.
fn find_node(
    project: &[PathBuf],
    source: &NodeSource,
    timeout: Duration,
) -> Result<PathBuf, SetupError> {
    let node = match &source.configured {
        Some(node) => node.clone(),
        None => node_on_path(source.path.as_deref(), project).ok_or(SetupError::NoNode)?,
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
        program: node.clone(),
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

/// The first `node` on the path that can run, in a folder that is no package folder and with
/// a way to it that never enters one of `project`.
pub(crate) fn node_on_path(path: Option<&OsStr>, project: &[PathBuf]) -> Option<PathBuf> {
    std::env::split_paths(path.unwrap_or_default())
        .filter(|folder| folder.is_absolute() && !is_of_packages(folder))
        .map(|folder| folder.join("node"))
        .find(|node| can_run(node) && stays_outside(node, project))
}

/// A regular file that someone may run.
pub(crate) fn can_run(file: &Path) -> bool {
    std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether a folder of the path is in a `node_modules`. Those are put there for the tools of
/// some project, and which one cannot be told when projects share their packages.
fn is_of_packages(folder: &Path) -> bool {
    let inside = |path: &Path| path.iter().any(|part| part == "node_modules");
    inside(folder) || folder.canonicalize().is_ok_and(|real| inside(&real))
}

/// Whether the way to the file, as written and through every link, never enters one of the
/// folders. What is in there could change where the way leads.
pub(crate) fn stays_outside(file: &Path, folders: &[PathBuf]) -> bool {
    let is_outside = |place: &Path| !folders.iter().any(|folder| place.starts_with(folder));
    let mut place = PathBuf::from("/");
    let mut parts: Vec<PathBuf> = parts_reversed(file);
    let mut links = 0;
    while let Some(part) = parts.pop() {
        if part == Path::new("..") {
            place.pop();
            continue;
        }
        let next = place.join(part);
        if !is_outside(&next) {
            return false;
        }
        let Ok(target) = std::fs::read_link(&next) else {
            place = next;
            continue;
        };
        links += 1;
        if links > 40 {
            return false;
        }
        if target.is_absolute() {
            place = PathBuf::from("/");
        }
        parts.extend(parts_reversed(&target));
    }
    true
}

/// The names and `..` in a path, the last one first.
fn parts_reversed(path: &Path) -> Vec<PathBuf> {
    let parts = path.components().rev();
    let parts = parts.filter(|part| matches!(part, Component::Normal(_) | Component::ParentDir));
    parts.map(|part| PathBuf::from(part.as_os_str())).collect()
}

#[cfg(test)]
mod tests;
