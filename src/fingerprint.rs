//! When two audits saw the same project, so that the results of one can stand for the other.
//!
//! A fingerprint holds whatever can change a result: every file of the copy, the settings, the
//! interpreter, Node, PHP or Rust with the runner, the installed packages, Chaos itself and the
//! environment.
//! When in doubt something is in it: a needless test costs time, a wrong result costs trust.

use crate::config::Settings;
use crate::identity::MutantKey;
use crate::ignored;
use crate::php;
use crate::php::runner::Remembered;
use crate::project::{Language, Project, ask};
use crate::runs::{RunId, SavedResult, SavedRun, has_run_all};
use crate::rust::build::is_lasting;
use crate::rust::cargo::{Configs, Workspace, programs_of_variables};
use crate::rust::lock::names_nothing_from_elsewhere;
use crate::sandbox::{
    Choice, Copied, Packages, PhpLink, Rules, built_in, cache_folder, own_places, package_has,
};
use crate::typescript::runner::Runner;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Above this much in the copy no fingerprint is taken: reading it all twice costs more than the
/// tests that it could save.
const MOST_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Variables that differ from one terminal or session to the next, and that tests do not read.
/// The last three systemd sets anew for every program it starts.
const PER_TERMINAL: [&str; 10] = [
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "COLUMNS",
    "LINES",
    "WINDOWID",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
];
const PER_TERMINAL_STARTS: [&str; 7] = [
    "TERM",
    "SSH_",
    "TMUX",
    "XDG_SESSION",
    "DBUS_",
    "CLAUDE",
    "VSCODE_",
];

/// What a `node_modules` says about the versions it holds, for each package manager.
const INSTALLED: [&str; 4] = [
    ".package-lock.json",
    ".modules.yaml",
    ".yarn-state.yml",
    ".yarn-integrity",
];

/// Where the interpreter finds its packages. `-I` leaves out the variables and the user's own
/// folder, which are added from the environment.
const PATHS: &str = "\
import site, sys
print(sys.version.replace('\\n', ' '))
print(sys.executable)
print(sys.prefix)
print(sys.base_prefix)
print(site.getusersitepackages())
for path in sys.path:
    print(path)
";

/// Of the project as an audit sees it now. The error says why it cannot be taken, as the end of
/// a sentence, and then nothing is reused: the copy is over 2 GB, a file cannot be read, or the
/// tests can load code that is not in the copy and not installed with a version.
pub fn fingerprint(
    project: &Project,
    settings: &Settings,
    runner: Option<&Runner>,
) -> Result<String, String> {
    let tests = runner.map_or(Tests::Pytest, Tests::Node);
    fingerprint_with(project, settings, tests)
}

/// As `fingerprint`, for a PHP project.
pub fn fingerprint_php(
    project: &Project,
    settings: &Settings,
    runner: &php::runner::Runner,
) -> Result<String, String> {
    fingerprint_with(project, settings, Tests::Php(runner))
}

/// As `fingerprint`, for a Rust project. Which versions the dependencies have is only known from
/// `Cargo.lock`, so whether that names all of them is for the caller, see `lock`.
pub fn fingerprint_rust(
    project: &Project,
    workspace: &Workspace,
    settings: &Settings,
) -> Result<String, String> {
    fingerprint_with(project, settings, Tests::Cargo(workspace))
}

/// What runs the tests.
enum Tests<'a> {
    Pytest,
    Node(&'a Runner),
    Php(&'a php::runner::Runner),
    Cargo(&'a Workspace),
}

fn fingerprint_with(
    project: &Project,
    settings: &Settings,
    tests: Tests,
) -> Result<String, String> {
    let mut print = Print::new();
    let taken = take(&mut print, project, settings, tests);
    match taken {
        Some(()) => Ok(print.finish()),
        None => Err((print.why.take())
            .unwrap_or_else(|| "Chaos could not see all that the tests can use".to_string())),
    }
}

fn take(print: &mut Print, project: &Project, settings: &Settings, tests: Tests) -> Option<()> {
    print.part("chaos");
    print.field(own_program()?);
    print.part("settings");
    let mut settings = settings.clone();
    // Only how many survivors are shown.
    settings.max_survivors = 0;
    // Only when the audit stops, and a run that stops early is partial, so that only what it
    // caught is used again. A triage gives each file another share on every run.
    settings.time_limit = std::time::Duration::ZERO;
    print.field(format!("{settings:?}").as_bytes());
    let copy_root = project.copy_root.canonicalize().ok()?;
    let node = Language::of(&project.file) == Some(Language::TypeScript);
    let remembered = match &tests {
        Tests::Php(runner) => Some(runner.remembered()),
        _ => None,
    };
    // The first `cargo test` writes it, with nothing in it that was not known.
    let lock = match &tests {
        Tests::Cargo(workspace) => Some(workspace.root.join("Cargo.lock")),
        _ => None,
    };
    print.lock = lock.filter(|lock| names_nothing_from_elsewhere(lock));
    if let Tests::Cargo(workspace) = &tests {
        let folders = workspace.members.iter();
        print.members = folders.filter_map(|it| it.canonicalize().ok()).collect();
    }
    print.files(project, &copy_root, &settings, node, remembered)?;
    match tests {
        Tests::Pytest => print.python(project, &copy_root)?,
        Tests::Node(runner) => print.node(runner, &copy_root)?,
        Tests::Php(runner) => print.php(runner)?,
        Tests::Cargo(workspace) => print.rust(workspace, &copy_root)?,
    }
    print.part("environment");
    print.environment(std::env::vars_os());
    Some(())
}

/// A result that an earlier run measured, with that run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Earlier {
    pub result: SavedResult,
    /// The run that measured it.
    pub run: RunId,
    /// The run it was read from, which says what was known of the tests then.
    pub carrier: RunId,
}

/// What may stand for a test of each change, from `runs` of the same fingerprint, the newest
/// first. A change that was caught was caught in any run. One that was missed only counts from a
/// run that did not stop early and ran every test that could catch it. A time-out, and whatever
/// said nothing about the tests, is tested again. That a change cannot be switched is no test
/// result, and stays as it was. So does what the build of a Rust project says about a change, unless
/// the time was up. Of the results that may be used, the newest counts: an older catch
/// never overrules a miss measured since, as after `--fresh`.
pub(crate) fn reusable(runs: &[SavedRun]) -> HashMap<MutantKey, Earlier> {
    let may_be_used = |result: &SavedResult, run: &SavedRun| match result {
        SavedResult::Killed { .. } | SavedResult::CouldNotBeSwitched { .. } => true,
        SavedResult::Survived { .. } | SavedResult::NotReached => {
            has_run_all(run.partial, run.left_tests_out)
        }
        SavedResult::NotMeasured { reason } => is_lasting(reason),
        _ => false,
    };
    let mut found: HashMap<MutantKey, Earlier> = HashMap::new();
    for run in runs {
        for mutant in &run.mutants {
            if found.contains_key(&mutant.key) || !may_be_used(&mutant.result, run) {
                continue;
            }
            let earlier = Earlier {
                result: mutant.result.clone(),
                // The run that measured it, also when this one had it from another.
                run: mutant.measured_in.clone().unwrap_or_else(|| run.id.clone()),
                carrier: run.id.clone(),
            };
            found.insert(mutant.key.clone(), earlier);
        }
    }
    found
}

/// The reason of a saved result as the report has reasons: one string for the whole process for
/// each text, so that only as many are kept as there are reasons.
pub(crate) fn reason(text: &str) -> &'static str {
    static REASONS: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut reasons = REASONS.lock().unwrap_or_else(PoisonError::into_inner);
    let reasons = reasons.get_or_insert_with(HashSet::new);
    if let Some(known) = reasons.get(text) {
        return known;
    }
    let kept: &'static str = Box::leak(text.to_string().into_boxed_str());
    reasons.insert(kept);
    kept
}

/// The content of the running Chaos, once for the process.
fn own_program() -> Option<&'static [u8]> {
    static OWN: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    let own = OWN.get_or_init(|| {
        // The program that runs, also when another one has taken its place on disk since.
        let running = Path::new("/proc/self/exe");
        let path = if running.exists() {
            running.to_path_buf()
        } else {
            std::env::current_exe().ok()?
        };
        let mut print = Print::new();
        print.content(&path, &mut 0)?;
        Some(print.finish().into_bytes())
    });
    own.as_deref()
}

struct Print {
    hash: Sha256,
    /// Why there is no fingerprint, where that is known: the end of a sentence.
    why: Option<String>,
    /// A `Cargo.lock` that says nothing, for `files` to leave out.
    lock: Option<PathBuf>,
    /// The folders of the packages of a Rust workspace.
    members: Vec<PathBuf>,
}

impl Print {
    fn new() -> Print {
        Print {
            hash: Sha256::new(),
            why: None,
            lock: None,
            members: Vec::new(),
        }
    }

    /// Gives up, for this reason. The first reason is the one that counts.
    fn cannot(&mut self, why: String) -> Option<()> {
        self.why.get_or_insert(why);
        None
    }

    /// With its length, so that no two lists of fields give the same bytes.
    fn field(&mut self, bytes: &[u8]) {
        self.hash.update((bytes.len() as u64).to_le_bytes());
        self.hash.update(bytes);
    }

    fn part(&mut self, name: &str) {
        self.field(b"part");
        self.field(name.as_bytes());
    }

    fn finish(self) -> String {
        let bytes = self.hash.finalize();
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The bytes of a regular file, counted into `total`. `None` when it cannot be read or the
    /// total is over the limit.
    fn content(&mut self, path: &Path, total: &mut u64) -> Option<()> {
        let unreadable = || format!("{} cannot be read", path.display());
        let Ok(mut file) = fs::File::open(path) else {
            return self.cannot(unreadable());
        };
        let Ok(meta) = file.metadata() else {
            return self.cannot(unreadable());
        };
        *total += meta.len();
        if *total > MOST_BYTES {
            let most = MOST_BYTES >> 30;
            return self.cannot(format!("what the tests can read is over {most} GB"));
        }
        self.field(b"content");
        let mut buffer = vec![0u8; 64 * 1024];
        let mut length = 0u64;
        loop {
            let n = file.read(&mut buffer).ok()?;
            if n == 0 {
                break;
            }
            length += n as u64;
            self.hash.update(&buffer[..n]);
        }
        self.hash.update(length.to_le_bytes());
        Some(())
    }

    /// Which program this is, without reading all of it: its real place and what the file system
    /// knows of it. Another version is another file.
    fn program(&mut self, path: &Path) -> Option<()> {
        let real = path.canonicalize().ok()?;
        let meta = fs::metadata(&real).ok()?;
        self.field(real.as_os_str().as_bytes());
        for number in [
            meta.len(),
            meta.dev(),
            meta.ino(),
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
        ] {
            self.field(&number.to_le_bytes());
        }
        Some(())
    }

    /// Every entry that the copy of the project holds, as the copy decides, except the list of
    /// ignored changes, for Rust that of every package of the workspace: an ignored change is never
    /// tested, and setting one aside changes no other result.
    fn files(
        &mut self,
        project: &Project,
        copy_root: &Path,
        settings: &Settings,
        node: bool,
        remembered: Option<Remembered>,
    ) -> Option<()> {
        let cache = cache_folder().ok()?;
        let (sandboxes, runs) = own_places(&cache);
        let rules = Rules::new(&settings.exclude);
        let built = built_in(project);
        let choice = Choice {
            rules: &rules,
            node,
            built: built.as_deref(),
            sandboxes: &sandboxes,
            runs: &runs,
        };
        let root = project.root.canonicalize().ok()?;
        let walk = Walk {
            choice: &choice,
            copy_root,
            packages: (Language::of(&project.file) == Some(Language::Php))
                .then(|| Packages::find(&choice, copy_root)),
            ignored: (std::iter::once(&root).chain(&self.members))
                .map(|folder| folder.join(ignored::FILE))
                .collect(),
            remembered,
            lock: self.lock.clone(),
        };
        self.part("files");
        let mut total = 0;
        walk.folder(self, copy_root, Path::new(""), &mut total)
    }

    /// Of a Node project: Node, the runner, and the packages in every `node_modules` that Node
    /// can reach from above the copy. Those in the copy are in `files` already.
    fn node(&mut self, runner: &Runner, copy_root: &Path) -> Option<()> {
        self.part("node");
        self.program(&runner.node)?;
        self.field(format!("{runner:?}").as_bytes());
        for above in copy_root.ancestors().skip(1) {
            let modules = above.join("node_modules");
            if modules.is_dir() {
                self.field(modules.as_os_str().as_bytes());
                self.modules(&modules, copy_root, &mut 0)?;
            }
        }
        Some(())
    }

    /// The versions in a `node_modules`: what the package manager wrote down, and the
    /// `package.json` of every package. A folder there without one is not installed, so all of it
    /// is read.
    fn modules(&mut self, folder: &Path, copy_root: &Path, total: &mut u64) -> Option<()> {
        for (name, path) in sorted(folder)? {
            let text = name.as_bytes();
            if INSTALLED
                .iter()
                .any(|installed| text == installed.as_bytes())
            {
                self.field(text);
                self.content(&path, total)?;
            } else if text == b".pnpm" {
                self.field(text);
                self.names(&path)?;
                let lock = path.join("lock.yaml");
                if lock.is_file() {
                    self.content(&lock, total)?;
                }
            } else if text.starts_with(b"@") {
                for (_, package) in sorted(&path)? {
                    self.package(&package, copy_root, total)?;
                }
            } else if !text.starts_with(b".") {
                self.package(&path, copy_root, total)?;
            }
        }
        Some(())
    }

    /// `None` for a package outside the copy and outside every `node_modules`, such as a `file:`
    /// dependency or `npm link`: its code changes without another version, as an editable install
    /// does in Python.
    fn package(&mut self, path: &Path, copy_root: &Path, total: &mut u64) -> Option<()> {
        self.field(path.as_os_str().as_bytes());
        if let Ok(text) = fs::read_link(path) {
            self.field(text.as_os_str().as_bytes());
            let real = path.canonicalize().ok()?;
            if !real.starts_with(copy_root) && !installed(&real) {
                return self.cannot(format!(
                    "the Node package {} lies outside the project, at {}, without a version \
                     that says when its code changes",
                    path.display(),
                    real.display()
                ));
            }
        }
        let manifest = path.join("package.json");
        if manifest.is_file() {
            return self.content(&manifest, total);
        }
        if path.is_file() {
            return self.content(path, total);
        }
        self.everything(path, total)
    }

    /// All below `folder`, links as their text.
    fn everything(&mut self, folder: &Path, total: &mut u64) -> Option<()> {
        for (name, path) in sorted(folder)? {
            self.field(name.as_bytes());
            let meta = fs::symlink_metadata(&path).ok()?;
            if meta.file_type().is_symlink() {
                self.field(fs::read_link(&path).ok()?.as_os_str().as_bytes());
            } else if meta.is_dir() {
                self.everything(&path, total)?;
            } else if meta.is_file() {
                self.content(&path, total)?;
            }
        }
        Some(())
    }

    fn names(&mut self, folder: &Path) -> Option<()> {
        for (name, _) in sorted(folder)? {
            self.field(name.as_bytes());
        }
        Some(())
    }

    /// Of a PHP project: PHP with its extensions, its settings, the content of its ini files and of
    /// what they run around every file, PHPUnit and the `composer.lock`. The packages are in `files`
    /// already.
    fn php(&mut self, runner: &php::runner::Runner) -> Option<()> {
        self.part("php");
        self.program(&runner.php)?;
        // With what PHP said about itself: its version, extensions and settings.
        self.field(format!("{runner:?}").as_bytes());
        for file in &runner.said.ini_files {
            self.field(file.as_os_str().as_bytes());
            self.content(file, &mut 0)?;
        }
        for file in runner.around() {
            self.field(file.as_os_str().as_bytes());
            self.content(&file, &mut 0)?;
        }
        // Also when `exclude` keeps it out of the copy.
        self.part("lock");
        let lock = runner.root.join("composer.lock");
        if lock.is_file() {
            self.content(&lock, &mut 0)?;
        }
        Some(())
    }

    /// Of a Rust project: the toolchain, what cargo says about the workspace, every config file that
    /// cargo reads, and the programs that those name. `files` has the rest: the code with its doc
    /// tests, and `Cargo.lock` with a checksum of each package from elsewhere.
    fn rust(&mut self, workspace: &Workspace, copy_root: &Path) -> Option<()> {
        self.part("rust");
        self.program(&workspace.toolchain.cargo)?;
        self.program(&workspace.toolchain.rustc)?;
        // It compiles the doc tests, and not every toolchain has it.
        let rustdoc = workspace.toolchain.rustc.with_file_name("rustdoc");
        if rustdoc.exists() {
            self.program(&rustdoc)?;
        }
        // With `rustc -vV` and the features.
        self.field(format!("{workspace:?}").as_bytes());
        let configs = Configs::of_audit(workspace);
        for file in configs.files() {
            self.field(file.as_os_str().as_bytes());
            self.content(file, &mut 0)?;
        }
        if let Some((config, folder)) = configs.package_outside(copy_root) {
            return self.cannot(format!(
                "{} takes packages from {}, which lies outside the project, and nothing says when the \
                 code there changes",
                config.display(),
                folder.display()
            ));
        }
        // What starts the tests or links them can be outside the project too.
        let folder = &workspace.folder;
        let mut programs = configs.programs(folder);
        programs.extend(programs_of_variables(std::env::vars_os(), folder));
        for program in &programs {
            self.program(program)?;
        }
        Some(())
    }

    /// Of a Python project: the interpreter, and the packages in every folder it loads them from.
    fn python(&mut self, project: &Project, copy_root: &Path) -> Option<()> {
        self.part("python");
        // As chosen. Which program that is comes from the interpreter below.
        self.field(project.python.as_os_str().as_bytes());
        let (major, minor) = project.python_version;
        let (pytest_major, pytest_minor) = project.pytest_version;
        let versions = format!(
            "{major}.{minor} {pytest_major}.{pytest_minor} {:?}",
            project.plugins
        );
        self.field(versions.as_bytes());
        let mut command = Command::new(&project.python);
        command.args(["-I", "-B", "-c", PATHS]);
        let answer = ask(&mut command, &project.python, Duration::from_secs(60)).ok()?;
        if !answer.status.success() {
            return None;
        }
        self.field(answer.stdout.as_bytes());
        let mut lines = answer.stdout.lines();
        let _version = lines.next()?;
        self.program(Path::new(lines.next()?))?;
        let prefixes = [PathBuf::from(lines.next()?), PathBuf::from(lines.next()?)];
        // Not on the path with `-I`, and pytest can still load from it.
        let mut folders = vec![PathBuf::from(lines.next()?)];
        folders.extend(lines.map(PathBuf::from));
        let from_environment = std::env::var_os("PYTHONPATH").unwrap_or_default();
        folders.extend(std::env::split_paths(&from_environment));
        let places = Places {
            copy_root,
            prefixes: &prefixes,
        };
        for folder in folders {
            match places.of(&folder) {
                Place::Packages => {
                    self.field(folder.as_os_str().as_bytes());
                    self.packages(&folder, copy_root)?;
                }
                Place::Seen => {}
                Place::Unseen => {
                    return self.cannot(format!(
                        "Python loads code from {}, which lies outside the project and is no \
                         installed package with a version",
                        folder.display()
                    ));
                }
            }
        }
        Some(())
    }

    /// The names of what is installed in a folder of packages, which have their versions in
    /// them, and the `.pth` files that add folders. An editable install of code outside the copy
    /// is code that the fingerprint does not see.
    fn packages(&mut self, folder: &Path, copy_root: &Path) -> Option<()> {
        for (name, path) in sorted(folder)? {
            self.field(name.as_bytes());
            let text = name.as_bytes();
            if text.ends_with(b".pth") || text.ends_with(b".egg-link") {
                self.content(&path, &mut 0)?;
            }
            if text.ends_with(b".dist-info") && !editable_inside(&path, copy_root) {
                return self.cannot(format!(
                    "{} is an editable install of code outside the project",
                    path.display()
                ));
            }
        }
        Some(())
    }

    fn environment(&mut self, vars: impl Iterator<Item = (OsString, OsString)>) {
        let mut vars: Vec<(OsString, OsString)> = vars
            .filter(|(name, _)| {
                let name = name.as_bytes();
                !PER_TERMINAL.iter().any(|n| name == n.as_bytes())
                    && !PER_TERMINAL_STARTS
                        .iter()
                        .any(|s| name.starts_with(s.as_bytes()))
            })
            .collect();
        vars.sort();
        for (name, value) in vars {
            self.field(name.as_bytes());
            self.field(value.as_bytes());
        }
    }
}

/// The entries of a folder by name, so that the order of the file system does not count.
fn sorted(folder: &Path) -> Option<Vec<(OsString, PathBuf)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        entries.push((entry.file_name(), entry.path()));
    }
    entries.sort();
    Some(entries)
}

/// A package that sits directly in a `node_modules` folder, in a scope there, or in the store of
/// pnpm, as a package manager puts it. A folder that only lies somewhere below one is not.
fn installed(real: &Path) -> bool {
    if real.iter().any(|part| part == ".pnpm") {
        return true;
    }
    let mut parent = real.parent();
    if parent
        .and_then(Path::file_name)
        .is_some_and(|name| name.as_bytes().starts_with(b"@"))
    {
        parent = parent.and_then(Path::parent);
    }
    parent
        .and_then(Path::file_name)
        .is_some_and(|name| name == "node_modules")
}

/// False for an editable install of a folder outside the copy, whose code can change without
/// another version.
fn editable_inside(dist_info: &Path, copy_root: &Path) -> bool {
    let Ok(text) = fs::read(dist_info.join("direct_url.json")) else {
        return true;
    };
    let Ok(url) = serde_json::from_slice::<serde_json::Value>(&text) else {
        return false;
    };
    if url["dir_info"]["editable"] != serde_json::Value::Bool(true) {
        return true;
    }
    let place = url["url"]
        .as_str()
        .and_then(|url| url.strip_prefix("file://"));
    place.is_some_and(|place| Path::new(place).starts_with(copy_root))
}

/// Where a folder that Python loads from stands.
#[derive(Debug, PartialEq, Eq)]
enum Place {
    /// Installed packages, by name and version.
    Packages,
    /// In the copy, which has it already, or part of the interpreter, which has its version. Or
    /// not there.
    Seen,
    /// Code somewhere else.
    Unseen,
}

struct Places<'a> {
    copy_root: &'a Path,
    prefixes: &'a [PathBuf],
}

impl Places<'_> {
    fn of(&self, folder: &Path) -> Place {
        let Ok(real) = folder.canonicalize() else {
            return Place::Seen;
        };
        if !real.is_dir() || real.starts_with(self.copy_root) {
            return Place::Seen;
        }
        let name = real.file_name().unwrap_or_default();
        if name == "site-packages" || name == "dist-packages" {
            return Place::Packages;
        }
        let real_prefix = |prefix: &PathBuf| prefix.canonicalize().unwrap_or(prefix.clone());
        if self
            .prefixes
            .iter()
            .any(|p| real.starts_with(real_prefix(p)))
        {
            return Place::Seen;
        }
        Place::Unseen
    }
}

/// The walk over what the copy holds.
struct Walk<'a> {
    choice: &'a Choice<'a>,
    copy_root: &'a Path,
    /// What the links of a PHP project lead to, `None` for any other project.
    packages: Option<Packages>,
    /// `.chaos/ignored.json` of the project, and of the other packages of a Rust workspace, which are
    /// left out.
    ignored: Vec<PathBuf>,
    /// What PHPUnit writes at each run, which is left out too.
    remembered: Option<Remembered>,
    /// A `Cargo.lock` that says nothing, which is left out as well.
    lock: Option<PathBuf>,
}

impl Walk<'_> {
    fn folder(&self, print: &mut Print, folder: &Path, rel: &Path, total: &mut u64) -> Option<()> {
        for (name, path) in sorted(folder)? {
            let rel = rel.join(&name);
            let meta = fs::symlink_metadata(&path).ok()?;
            let kind = meta.file_type();
            match self.choice.of(&path, &rel, kind) {
                Copied::No { .. } => continue,
                Copied::Modules => {
                    print.field(b"modules");
                    print.field(rel.as_os_str().as_bytes());
                    print.modules(&path, self.copy_root, total)?;
                    continue;
                }
                Copied::Yes => {}
            }
            if self.ignored.contains(&path) || Some(&path) == self.lock.as_ref() {
                continue;
            }
            let remembered = self.remembered.as_ref();
            if remembered.is_some_and(|own| own.files.contains(&path)) {
                continue;
            }
            // `ignore` makes the folder of that file, and it holds nothing else of its own. PHPUnit
            // makes its own folder too.
            let is_of_phpunit =
                kind.is_dir() && remembered.is_some_and(|own| own.folders.contains(&path));
            let mut of_ignored = self.ignored.iter().filter_map(|file| file.parent());
            if is_of_phpunit || of_ignored.any(|folder| folder == path) {
                self.folder(print, &path, &rel, total)?;
                continue;
            }
            print.field(rel.as_os_str().as_bytes());
            print.field(&(meta.mode() & 0o777).to_le_bytes());
            if kind.is_symlink() {
                print.field(b"link");
                print.field(fs::read_link(&path).ok()?.as_os_str().as_bytes());
                match &self.packages {
                    Some(packages) => self.php_link(print, packages, &path, &rel, total)?,
                    None => self.outside(print, &path, total)?,
                }
            } else if kind.is_dir() {
                print.field(b"folder");
                self.folder(print, &path, &rel, total)?;
            } else if kind.is_file() {
                print.content(&path, total)?;
            }
            // The copy has no sockets, pipes or devices.
        }
        Some(())
    }

    /// What the copy has for a link of a PHP project.
    fn php_link(
        &self,
        print: &mut Print,
        packages: &Packages,
        path: &Path,
        rel: &Path,
        total: &mut u64,
    ) -> Option<()> {
        match packages.link(path, rel) {
            PhpLink::Package(real) => {
                print.field(b"package");
                self.package(print, packages, &real, rel, total)
            }
            // What is there is counted where it is.
            PhpLink::Inside(_) | PhpLink::LeftOut | PhpLink::AsItIs => Some(()),
            PhpLink::Outside(_) => self.outside(print, path, total),
        }
    }

    /// The files of a PHP package that the copy has in the place of a link.
    fn package(
        &self,
        print: &mut Print,
        packages: &Packages,
        folder: &Path,
        rel: &Path,
        total: &mut u64,
    ) -> Option<()> {
        for (name, path) in sorted(folder)? {
            let rel = rel.join(&name);
            let meta = fs::symlink_metadata(&path).ok()?;
            let kind = meta.file_type();
            if packages.starts_at(&path).is_some() || !package_has(self.choice, &path, &rel, kind) {
                continue;
            }
            print.field(rel.as_os_str().as_bytes());
            print.field(&(meta.mode() & 0o777).to_le_bytes());
            if kind.is_symlink() {
                print.field(b"link");
                print.field(fs::read_link(&path).ok()?.as_os_str().as_bytes());
                self.php_link(print, packages, &path, &rel, total)?;
            } else if kind.is_dir() {
                print.field(b"folder");
                self.package(print, packages, &path, &rel, total)?;
            } else if kind.is_file() {
                print.content(&path, total)?;
            }
        }
        Some(())
    }

    /// What a link leads to when that is outside the copy: the copy keeps such a link, so its
    /// tests read what is there. A folder there is too much to read, so then there is no
    /// fingerprint. A link that leads nowhere is its text alone.
    fn outside(&self, print: &mut Print, link: &Path, total: &mut u64) -> Option<()> {
        let Ok(real) = link.canonicalize() else {
            return Some(());
        };
        if real.starts_with(self.copy_root) {
            return Some(());
        }
        if real.is_dir() {
            return print.cannot(format!(
                "{} links to a folder outside the project, {}",
                link.display(),
                real.display()
            ));
        }
        if real.is_file() {
            return print.content(&real, total);
        }
        Some(())
    }
}

/// The hash of one text.
pub(crate) fn of_text(text: &str) -> String {
    of_bytes(text.as_bytes())
}

pub(crate) fn of_bytes(bytes: &[u8]) -> String {
    let bytes = Sha256::digest(bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests;
