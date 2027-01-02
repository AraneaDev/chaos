//! Finds the project a file belongs to, enforces which folders Chaos may copy and
//! picks the interpreter that runs the tests.

pub mod git;

use crate::config::{Settings, UserSettings};
use crate::host::Off;
use crate::limits::stop_tree;
use crate::php;
use crate::rust::cargo::{self, RUST_OLDEST_TEXT, RUSTUP_OLDEST_TEXT};
use crate::sandbox::{Choice, Packages, Rules, cache_folder, own_places};
use crate::typescript::workspace;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const USER_FILE: &str = "$XDG_CONFIG_HOME/chaos/config.toml, else ~/.config/chaos/config.toml";

/// The languages that Chaos reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Python,
    /// JavaScript too: it is read the same way.
    TypeScript,
    Php,
    Rust,
}

impl Language {
    pub const ALL: [Language; 4] = [
        Language::Python,
        Language::TypeScript,
        Language::Php,
        Language::Rust,
    ];

    /// As `languages_off` and the JSON of `chaos check` name it.
    pub fn key(self) -> &'static str {
        match self {
            Language::Python => "python",
            Language::TypeScript => "typescript",
            Language::Php => "php",
            Language::Rust => "rust",
        }
    }

    /// As a sentence names it.
    pub fn name(self) -> &'static str {
        match self {
            Language::Python => "Python",
            Language::TypeScript => "TypeScript and JavaScript",
            Language::Php => "PHP",
            Language::Rust => "Rust",
        }
    }

    /// Chosen by the file extension alone. A `.d.ts` file holds types and no code.
    pub fn of(path: &Path) -> Option<Language> {
        match path.extension()?.to_str()? {
            "py" => Some(Language::Python),
            "ts" | "mts" | "cts" if is_declaration(path) => None,
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => {
                Some(Language::TypeScript)
            }
            "php" => Some(Language::Php),
            "rs" => Some(Language::Rust),
            _ => None,
        }
    }

    /// The files that mark the folder of a project.
    fn project_files(self) -> &'static [&'static str] {
        match self {
            Language::Python => &[
                "pyproject.toml",
                "pytest.ini",
                "setup.cfg",
                "setup.py",
                "tox.ini",
            ],
            Language::TypeScript => &["package.json"],
            Language::Php => &["composer.json"],
            Language::Rust => &["Cargo.toml"],
        }
    }

    /// `file` is the path from the folder of the project. Only Rust looks at more than its name.
    pub(crate) fn is_test_file(self, file: &Path) -> bool {
        let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        match self {
            Language::Python => {
                name == "conftest.py" || name.ends_with("_test.py") || name.starts_with("test_")
            }
            Language::TypeScript => {
                let stem = file.file_stem().and_then(|n| n.to_str()).unwrap_or(name);
                stem.ends_with(".test") || stem.ends_with(".spec")
            }
            Language::Php => name.ends_with("Test.php"),
            Language::Rust => cargo::is_test_file(file),
        }
    }

    /// Why a file is not one to audit, by its path from the folder of the project.
    fn refused(self, file: &Path) -> Option<SetupError> {
        if self == Language::Rust {
            return cargo::refused(file);
        }
        self.is_test_file(file)
            .then(|| SetupError::TestFile(file.display().to_string()))
    }
}

/// `index.d.ts`, and `index.d.mts` and `index.d.cts`.
fn is_declaration(path: &Path) -> bool {
    path.file_stem()
        .is_some_and(|stem| Path::new(stem).extension().is_some_and(|ext| ext == "d"))
}

/// The Pythons that Chaos runs with, as (major, minor), both ends included. The host check
/// and `probe` both go by these, so they cannot tell different stories.
pub(crate) const PYTHON_OLDEST: (u32, u32) = (3, 11);
pub(crate) const PYTHON_NEWEST: (u32, u32) = (3, 15);
/// The same as text for messages. A test holds them to the numbers.
pub(crate) const PYTHON_OLDEST_TEXT: &str = "3.11";
pub(crate) const PYTHON_RANGE_TEXT: &str = "3.11 to 3.15";

/// Whether Chaos runs with this Python.
pub(crate) fn python_supported(version: (u32, u32)) -> bool {
    (PYTHON_OLDEST..=PYTHON_NEWEST).contains(&version)
}
/// The PHPs that Chaos runs with, as for Python.
pub(crate) const PHP_OLDEST: (u32, u32) = (8, 3);
pub(crate) const PHP_NEWEST: (u32, u32) = (8, 6);
pub(crate) const PHP_RANGE_TEXT: &str = "8.3 to 8.6";
const SUPPORTED_PHP: &str = "Chaos supports PHP 8.3 to 8.6 and PHPUnit 12 and 13";

/// Whether Chaos runs with this PHP.
pub(crate) fn php_supported(version: (u32, u32)) -> bool {
    (PHP_OLDEST..=PHP_NEWEST).contains(&version)
}
const SUPPORTED_RUNNERS: &str = "Chaos supports vitest 4 and 5, and jest 30";

/// Everything that can stop an audit before it starts. The messages are for the person
/// who ran it.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("cannot read {}: {source}", .file.display())]
    ReadFile {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {detail}", .file.display())]
    BadFile { file: PathBuf, detail: String },
    #[error(
        "{}: `{key}` cannot be set in a project. It belongs in your own settings file ({USER_FILE}), because a project must not decide which folders Chaos may copy or which commands it may run.",
        .file.display()
    )]
    UserOnlyKey { file: PathBuf, key: String },
    #[error("{}: `{key}` must be {allowed}.", .file.display())]
    InvalidValue {
        file: PathBuf,
        key: &'static str,
        allowed: String,
    },
    #[error(
        "Chaos finds no test file in {}. It looks for the names in the pytest setting \
         `python_files`: {}. A file with another name counts when `tests` in chaos.toml names it.",
        .folder.display(),
        .names.join(", ")
    )]
    NoTestFile { folder: PathBuf, names: Vec<String> },
    #[error(
        "Chaos finds no test file. {}.{} A file with another name counts when `tests` in chaos.toml names it.",
        .config.as_ref().map_or_else(
            || format!("There is no config for PHPUnit, so it looks in {} for names that end in Test.php or .phpt", .folder.display()),
            |config| format!("The test suites in {} that PHPUnit runs by default have none that is copied", config.display()),
        ),
        match .exclude.is_empty() {
            true => String::new(),
            false => format!(" What `exclude` in chaos.toml names is left out: {}.", .exclude.join(", ")),
        }
    )]
    NoPhpTestFile {
        folder: PathBuf,
        config: Option<PathBuf>,
        exclude: Vec<String>,
    },
    #[error("Cannot find out which tests PHPUnit runs{}: {detail}", .config.as_ref().map_or(String::new(), |config| format!(" with {}", config.display())))]
    PhpunitConfig {
        config: Option<PathBuf>,
        /// What PHPUnit says about it.
        detail: String,
    },
    #[error("{}: allowed_folders entry `{entry}`: {problem}.", .file.display())]
    BadAllowedFolder {
        file: PathBuf,
        entry: String,
        problem: String,
    },
    #[error("{} does not exist.", .0.display())]
    FileMissing(PathBuf),
    #[error("{} is a folder. Give one file.", .0.display())]
    FileIsFolder(PathBuf),
    #[error("{} is not a regular file, so Chaos will not read it.", .0.display())]
    NotRegularFile(PathBuf),
    #[error(
        "{} cannot be audited because no folder is allowed. By default Chaos allows only the git root of the folder you start it in, or that folder outside git, and never /, your home folder or a parent of it, a system temporary folder or a folder of another user. Set `allowed_folders` in your own settings file ({config}), for example allowed_folders = [\"~/code\"].",
        .file.display()
    )]
    NoAllowedFolder { file: PathBuf, config: String },
    #[error(
        "{} cannot be audited: its project would be {}, and Chaos never copies that folder, because {why}. Move the file into a project folder.",
        .file.display(), .folder.display()
    )]
    FolderTooWide {
        file: PathBuf,
        folder: PathBuf,
        why: &'static str,
    },
    #[error("{} is a broken link: what it points to does not exist.", .0.display())]
    BrokenLink(PathBuf),
    #[error("{} is not a Python file, and not a TypeScript, JavaScript, PHP or Rust file either. Chaos reads files that end in .py, .ts, .tsx, .mts, .cts, .js, .jsx, .mjs, .cjs, .php or .rs, but no .d.ts files, which hold only types.", .0.display())]
    UnknownLanguage(PathBuf),
    #[error("{0} is a test file. Audit the code it tests instead.")]
    TestFile(String),
    #[error(
        "{0} is only compiled for tests: the `mod` for it is behind `#[cfg(test)]`. Audit the code that the tests are for instead."
    )]
    OnlyForTests(String),
    #[error(
        "{} is not inside a folder Chaos may use ({}). Add its folder to allowed_folders in your own settings file ({USER_FILE}).",
        .file.display(), .allowed
    )]
    OutsideAllowed { file: PathBuf, allowed: String },
    #[error(
        "The project sets `python` to {}, which runs a program from the project. Chaos only does that when allow_project_commands is true in your own settings file ({USER_FILE}).",
        .0.display()
    )]
    PythonNeedsPermission(PathBuf),
    #[error("Cannot start the interpreter {}: {source}", .program.display())]
    InterpreterStart {
        program: PathBuf,
        source: std::io::Error,
    },
    #[error("The interpreter {} did not answer within {seconds} seconds.", .program.display())]
    InterpreterTimeout { program: PathBuf, seconds: u64 },
    #[error("The interpreter {} failed when asked for its versions: {detail}", .program.display())]
    InterpreterFailed { program: PathBuf, detail: String },
    #[error("pytest is not installed for the interpreter {}. Chaos supports Python {PYTHON_RANGE_TEXT} and pytest 9.", .python.display())]
    NoPytest { python: PathBuf },
    #[error("The interpreter {} has pytest {found}, which is not supported. Chaos supports Python {PYTHON_RANGE_TEXT} and pytest 9.", .python.display())]
    UnsupportedPytest { python: PathBuf, found: String },
    #[error("The interpreter {} is Python {found}, which is not supported. Chaos supports Python {PYTHON_RANGE_TEXT} and pytest 9.", .python.display())]
    UnsupportedPython { python: PathBuf, found: String },
    #[error("The interpreter {} answered with too much output.", .python.display())]
    TooMuchOutput { python: PathBuf },
    #[error(
        "{what} installed for {}. Chaos looks in the node_modules folder there and in the folders above it, up to {}. Install the packages of the project first, for example with `npm install`. {SUPPORTED_RUNNERS}.",
        .folder.display(), .top.display()
    )]
    NoRunner {
        /// Which runner, with its verb.
        what: String,
        folder: PathBuf,
        top: PathBuf,
    },
    #[error("{} shows that this project uses Yarn Plug'n'Play, which Chaos does not support: there is no node_modules folder to run the tests with. Set `nodeLinker: node-modules` in .yarnrc.yml and run `yarn install`.", .file.display())]
    PlugAndPlay { file: PathBuf },
    #[error("{} has both vitest and jest installed, and neither a config file nor the `test` script says which one runs its tests. Set `runner` to \"vitest\" or \"jest\" in {}.", .folder.display(), .settings.display())]
    TwoRunners { folder: PathBuf, settings: PathBuf },
    #[error("{} has {runner} {found}, which is not supported. {SUPPORTED_RUNNERS}.", .folder.display())]
    UnsupportedRunner {
        folder: PathBuf,
        runner: &'static str,
        found: String,
    },
    #[error("The `{script}` script in {} {problem} Set `runner_config` in {} to the config file that the tests use.", .file.display(), .settings.display())]
    RunnerConfig {
        script: String,
        file: PathBuf,
        problem: String,
        settings: PathBuf,
    },
    #[error(
        "Node was not found on your path. Chaos does not use one from inside the project. Install Node 22 or newer, or set `node` to its path in your own settings file ({USER_FILE})."
    )]
    NoNode,
    #[error("{} is Node {found}, which is not supported. Chaos needs Node 22 or newer. Set `node` to the path of a newer one in your own settings file ({USER_FILE}).", .node.display())]
    UnsupportedNode { node: PathBuf, found: String },
    #[error(
        "PHP was not found on your path. Chaos does not use one from inside the project. Install PHP {PHP_RANGE_TEXT}, or set `php` to its path in your own settings file ({USER_FILE})."
    )]
    NoPhp,
    #[error("{} is PHP {found}, which is not supported. {SUPPORTED_PHP}. Set `php` to the path of a supported one in your own settings file ({USER_FILE}).", .php.display())]
    UnsupportedPhp { php: PathBuf, found: String },
    #[error("There is no composer.json in {} or in a folder above it, up to {}. Chaos needs one to find PHPUnit.", .folder.display(), .top.display())]
    NoComposerJson { folder: PathBuf, top: PathBuf },
    #[error(
        "PHPUnit is not installed for {}. Chaos looks in the vendor folder there and in the folders above it that have a composer.json, up to {}. Run `composer install` in the project first, or `composer require --dev phpunit/phpunit` when it does not ask for PHPUnit yet. {SUPPORTED_PHP}.",
        .folder.display(), .top.display()
    )]
    NoPhpunit { folder: PathBuf, top: PathBuf },
    #[error("PHPUnit for {} is installed in {}, which is not copied, because {why}. {fix}", .folder.display(), .found.display())]
    PhpunitNotCopied {
        folder: PathBuf,
        found: PathBuf,
        /// What follows "because", and what to do as a sentence.
        why: String,
        fix: String,
    },
    #[error(
        "The project uses a package from a folder that Chaos may not copy: {packages}. To allow it, let this line take the place of `allowed_folders` in your own settings file ({USER_FILE}): {line}"
    )]
    PackagesNotAllowed {
        /// Each link and where it leads.
        packages: String,
        /// With the folders that are allowed now.
        line: String,
    },
    #[error("{} is needed to run the tests, but it is not copied, because of `exclude` in {}: [{exclude}]. Take out what matches it.", .path.display(), .settings.display())]
    Excluded {
        path: PathBuf,
        settings: PathBuf,
        exclude: String,
    },
    #[error("{} has PHPUnit {found}, which is not supported. {SUPPORTED_PHP}. Run `composer require --dev phpunit/phpunit:^12 --with-all-dependencies` there to install a supported one.", .folder.display())]
    UnsupportedPhpunit { folder: PathBuf, found: String },
    #[error("{} has PHPUnit {phpunit}, which needs PHP 8.4 or newer, and {} is PHP {found}. Set `php` to the path of a newer one in your own settings file ({USER_FILE}).", .folder.display(), .php.display())]
    PhpTooOldForPhpunit {
        folder: PathBuf,
        phpunit: String,
        php: PathBuf,
        found: String,
    },
    #[error("{} has {name} installed, which Chaos does not support: its tests do not run with PHPUnit alone. {SUPPORTED_PHP}. When the tests do not need {name}, run `composer remove --dev {package}` there, and then `composer require --dev phpunit/phpunit:^12 --with-all-dependencies`.", .folder.display())]
    OtherPhpRunner {
        folder: PathBuf,
        name: &'static str,
        package: &'static str,
    },
    #[error("The packages of {} are in {}, which leads to {}. That is outside {}, the folder that Chaos copies, and Composer would load the code of the original project from there. Install them in the project itself.", .folder.display(), .vendor.display(), .real.display(), .top.display())]
    VendorOutside {
        folder: PathBuf,
        vendor: PathBuf,
        real: PathBuf,
        top: PathBuf,
    },
    #[error(
        "{0} is a build script. Cargo runs it before any test, so no test can notice a change in it. Audit a file that the tests use instead."
    )]
    BuildScript(String),
    #[error("{0} is a benchmark, and no test runs it. Audit the code it measures instead.")]
    Benchmark(String),
    #[error("{0} is an example, and no test runs it. Audit the code it shows instead.")]
    Example(String),
    #[error(
        "Rust was not found: there is no `cargo` on your path or in the folder where rustup puts it, or it has no toolchain. Chaos does not take a `cargo` that is inside the project. Install Rust {RUST_OLDEST_TEXT} or newer from https://rustup.rs, or set `cargo` to its path in your own settings file ({USER_FILE})."
    )]
    NoCargo,
    #[error("rustup {found} was found ({}). Chaos needs rustup {RUSTUP_OLDEST_TEXT} or newer, because an older one downloads a toolchain that is missing. Run `rustup self update` first, or update it the way you installed it.", .rustup.display())]
    OldRustup { rustup: PathBuf, found: String },
    #[error(
        "The project sets `path` in rust-toolchain.toml to {}, which runs a program from the project. Chaos only does that when allow_project_commands is true in your own settings file ({USER_FILE}).",
        .0.display()
    )]
    ToolchainNeedsPermission(PathBuf),
    #[error("There is no `rustc` next to {} or on your path. Install Rust {RUST_OLDEST_TEXT} or newer from https://rustup.rs.", .0.display())]
    NoRustc(PathBuf),
    #[error("The Rust that {} uses is not on this machine: {said}. Chaos does not download it. Run `rustup toolchain install` in that folder first.", .folder.display())]
    ToolchainNotInstalled { folder: PathBuf, said: String },
    #[error("Rust {found} was found. Chaos supports Rust {RUST_OLDEST_TEXT} and newer. This is the Rust that {} uses. Run `rustup update`, or name a newer one in the rust-toolchain.toml of the project.", .folder.display())]
    UnsupportedRust { folder: PathBuf, found: String },
    #[error("{} has edition {found}{}, which is not supported. Chaos supports the editions 2018, 2021 and 2024.{}",
        .manifest.display(),
        if .found == "2015" { ", which also counts when `edition` is missing" } else { "" },
        if .found == "2015" { " `cargo fix --edition` helps to move to a newer one." } else { "" },
    )]
    UnsupportedEdition { manifest: PathBuf, found: String },
    #[error("There is no Cargo.toml in {} or in a folder above it, up to {}. Chaos needs one to build the tests.", .folder.display(), .top.display())]
    NoCargoToml { folder: PathBuf, top: PathBuf },
    #[error("{} belongs to no package: the nearest Cargo.toml, {}, has only a workspace.", .file.display(), .manifest.display())]
    NoRustPackage { file: PathBuf, manifest: PathBuf },
    #[error("Cargo cannot read the project in {}: {detail}", .folder.display())]
    CargoFailed { folder: PathBuf, detail: String },
    #[error("{} cannot build the small helper that the changes need: {detail}", .rustc.display())]
    RustHelper { rustc: PathBuf, detail: String },
    #[error("{} sets `rustc-workspace-wrapper` to `{value}`. Chaos needs that setting for itself, to build the changes, so it cannot audit this project. Take the setting out to audit it.", .file.display())]
    RustcWorkspaceWrapper { file: PathBuf, value: String },
    #[error(
        "The environment variable {name} is set to `{value}`. Chaos needs that setting for itself, to build the changes, so it cannot audit a Rust project. Start Chaos without it."
    )]
    RustcWorkspaceWrapperSet { name: &'static str, value: String },
    #[error("{} is part of the workspace in {}, which is outside {}, the folder that Chaos copies. The build needs both. Put them in one git repository, or, outside git, allow the folder of the workspace in `allowed_folders` in your own settings file ({USER_FILE}).", .folder.display(), .root.display(), .top.display())]
    WorkspaceOutside {
        folder: PathBuf,
        root: PathBuf,
        top: PathBuf,
    },
    #[error("{} needs the package in {}, which is outside {}, the folder that Chaos copies. Put both in one git repository, or in one Cargo workspace.", .needed_by.display(), .folder.display(), .top.display())]
    PackageOutside {
        needed_by: PathBuf,
        folder: PathBuf,
        top: PathBuf,
    },
    #[error("Cannot copy {} to the sandbox: {source}. If the tests do not need it, list it in `exclude` in chaos.toml.", .path.display())]
    CopyFailed {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Cannot set up the sandbox: {0}")]
    SandboxProblem(String),
    #[error("{} cannot be audited: {}", .file.display(), language_off(*.language, .why))]
    LanguageOff {
        language: Language,
        file: PathBuf,
        /// What `host::LanguageCheck::why` says.
        why: String,
    },
}

/// Why a language is off, without the file, so that triage can tell files alike once.
pub(crate) fn language_off(language: Language, why: &str) -> String {
    let is = match language {
        Language::Python | Language::Php | Language::Rust => "is",
        Language::TypeScript => "are",
    };
    format!(
        "{} {is} off on this machine, because {why}",
        language.name()
    )
}

#[derive(Debug, Clone)]
pub struct Project {
    /// Everything below this folder is copied to the sandbox.
    pub copy_root: PathBuf,
    /// Where pytest runs from, inside `copy_root`. For TypeScript the folder with the nearest
    /// `package.json`, for PHP with the nearest `composer.json`, and for Rust with the nearest
    /// `Cargo.toml`. The `Runner` of the first two says where the tests run from.
    pub root: PathBuf,
    /// The real path of the file to audit.
    pub file: PathBuf,
    /// As found, links kept: a virtual environment's `bin/python` is a link. Empty for a
    /// project in another language, and the versions below are zero.
    pub python: PathBuf,
    pub python_version: (u8, u8),
    pub pytest_version: (u16, u16),
    pub plugins: Vec<String>,
    /// What was decided about the folders that the person should know, one sentence each.
    pub notes: Vec<String>,
}

/// What the process environment contributes, replaceable in tests.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    pub virtual_env: Option<PathBuf>,
    /// The last resort. `None` means `python3` from the path.
    pub fallback_python: Option<PathBuf>,
}

/// The top of the git repository that holds `start`, as git itself finds and accepts it,
/// looking no higher than `ceiling`. A `.git` that git does not accept (a folder with only
/// `HEAD`, a `gitdir:` line that points nowhere, a repository git calls dubious) is none.
pub(crate) fn git_root(start: &Path, ceiling: Option<&Path>) -> Option<PathBuf> {
    git::toplevel(start, ceiling)
}

/// The `.git` entries from `start` up to `top`, for the notes.
fn git_entries(start: &Path, top: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        if fs::symlink_metadata(&dot_git).is_ok() {
            found.push(dot_git);
        }
        if dir == top {
            break;
        }
    }
    found
}

/// Folders that hold far more than one project, so Chaos never copies everything below
/// them and never allows them by default: `/`, the home folder and its parents, the
/// system temporary folders, and folders of another user.
pub(crate) struct WideFolders {
    /// `$HOME` and the home in the user database, when they differ both. Empty when
    /// neither is known: then no folder can be called safe.
    homes: Vec<PathBuf>,
    temp: Vec<PathBuf>,
    uid: u32,
}

impl WideFolders {
    /// For this process, with the home folders as given.
    pub(crate) fn with_homes(homes: &[&Path]) -> WideFolders {
        let mut temp: Vec<PathBuf> = [
            Some(PathBuf::from("/tmp")),
            Some(PathBuf::from("/var/tmp")),
            std::env::var_os("TMPDIR").map(PathBuf::from),
            Some(std::env::temp_dir()),
        ]
        .into_iter()
        .flatten()
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .collect();
        temp.dedup();
        WideFolders {
            homes: homes
                .iter()
                .filter(|h| h.is_absolute())
                .filter_map(|h| h.canonicalize().ok())
                .collect(),
            temp,
            // SAFETY: geteuid cannot fail and touches no memory of ours.
            uid: unsafe { libc::geteuid() },
        }
    }

    /// For this process. `HOME` can point elsewhere than the user's real home, as in CI or
    /// a tool that runs Chaos, so the home in the user database counts too.
    pub(crate) fn of_this_process() -> WideFolders {
        let homes = [crate::config::home_folder(), crate::config::passwd_home()];
        let homes: Vec<&Path> = homes.iter().flatten().map(PathBuf::as_path).collect();
        WideFolders::with_homes(&homes)
    }

    /// Why `folder` (a real path) is too wide, or `None` when it is not.
    pub(crate) fn why(&self, folder: &Path) -> Option<&'static str> {
        use std::os::unix::fs::MetadataExt;
        if let Some(why) = self.why_shared(folder) {
            return Some(why);
        }
        match fs::metadata(folder) {
            Ok(meta) if meta.uid() == self.uid => None,
            Ok(_) => Some("it belongs to another user"),
            Err(_) => Some("it cannot be read"),
        }
    }

    /// As `why`, for the reasons that do not depend on who owns the folder.
    pub(crate) fn why_shared(&self, folder: &Path) -> Option<&'static str> {
        if folder.parent().is_none() {
            return Some("it is /");
        }
        if self.homes.is_empty() {
            return Some("the home folder is not known, so no folder can be called safe");
        }
        if self.homes.iter().any(|home| home.starts_with(folder)) {
            return Some("it is your home folder or a folder above it");
        }
        if self.temp.iter().any(|t| t == folder) {
            return Some("it is a system temporary folder");
        }
        None
    }

    /// Whether `folder` can hold things that have nothing to do with a project in it.
    pub(crate) fn holds_more(&self, folder: &Path) -> bool {
        self.why_shared(folder).is_some()
    }
}

/// Where a file sits: checked against the allowed folders, nothing of the project read.
#[derive(Debug, Clone)]
pub struct Location {
    /// The real path of the file to audit.
    pub file: PathBuf,
    pub language: Language,
    /// Where pytest runs from, inside `copy_root`.
    pub root: PathBuf,
    /// Everything below this folder is copied to the sandbox.
    pub copy_root: PathBuf,
    /// Whether `copy_root` is the top of a git repository that tracks the project.
    pub in_git: bool,
    /// What was decided about the folders that the person should know, one sentence each.
    pub notes: Vec<String>,
}

/// Checks the file against the allowed folders and finds the project folders. Only paths
/// are looked at here, so nothing from the project is read before this has said yes.
pub fn locate(file: &Path, user: &UserSettings) -> Result<Location, SetupError> {
    locate_with(file, user, &WideFolders::of_this_process())
}

/// As `locate`, for many files at once. What git says of a folder or a repository is remembered,
/// because a process for each file takes far longer than all the rest.
pub(crate) struct Locator {
    wide: WideFolders,
    git: Asked,
}

impl Locator {
    pub fn new() -> Locator {
        Locator {
            wide: WideFolders::of_this_process(),
            git: Asked {
                keeps: true,
                ..Asked::default()
            },
        }
    }

    pub fn locate(&mut self, file: &Path, user: &UserSettings) -> Result<Location, SetupError> {
        locate_asked(file, user, &self.wide, &mut self.git)
    }
}

/// What git has said, when it is kept.
#[derive(Default)]
struct Asked {
    keeps: bool,
    /// By folder and ceiling.
    roots: HashMap<(PathBuf, Option<PathBuf>), Option<PathBuf>>,
    /// The files that each repository tracks.
    tracked: HashMap<PathBuf, Result<HashSet<PathBuf>, git::GitFailed>>,
}

impl Asked {
    fn root(&mut self, folder: &Path, ceiling: Option<&Path>) -> Option<PathBuf> {
        if !self.keeps {
            return git_root(folder, ceiling);
        }
        let key = (folder.to_path_buf(), ceiling.map(Path::to_path_buf));
        if let Some(root) = self.roots.get(&key) {
            return root.clone();
        }
        // Without a `.git`, and without the parts of a bare repository, git looks in the folder
        // above, and so do we. Not in the ceiling itself.
        let is_there = |name: &str| fs::symlink_metadata(folder.join(name)).is_ok();
        let above = folder.parent().filter(|above| {
            let is_below =
                ceiling.is_none_or(|ceiling| above.starts_with(ceiling) && *above != ceiling);
            is_below && !is_there(".git") && !is_there("HEAD")
        });
        let root = match above {
            Some(above) => self.root(above, ceiling),
            None => git_root(folder, ceiling),
        };
        self.roots.insert(key, root.clone());
        root
    }

    fn tracks(&mut self, top: &Path, files: &[PathBuf]) -> Result<bool, git::GitFailed> {
        if !self.keeps {
            return git::tracks(top, files);
        }
        let tracked = (self.tracked)
            .entry(top.to_path_buf())
            .or_insert_with(|| git::tracked(top));
        let tracked = tracked.as_ref().map_err(Clone::clone)?;
        let mut files = files.iter().filter_map(|file| file.strip_prefix(top).ok());
        Ok(files.any(|file| tracked.contains(file)))
    }
}

/// The widest allowed folder around `real`, or why there is none.
fn boundary_of<'a>(
    allowed: &'a [PathBuf],
    user: &UserSettings,
    real: &Path,
) -> Result<&'a PathBuf, SetupError> {
    widest_around(allowed, real).ok_or_else(|| {
        if user.allowed_folders.is_empty() {
            SetupError::NoAllowedFolder {
                file: real.to_path_buf(),
                config: crate::config::user_config_path()
                    .map_or_else(|| USER_FILE.to_string(), |p| p.display().to_string()),
            }
        } else {
            SetupError::OutsideAllowed {
                file: real.to_path_buf(),
                allowed: allowed
                    .iter()
                    .map(|f| f.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        }
    })
}

/// For `chaos check` of a folder: the project of `language` around it, as an audit of a file
/// in that folder would find it, but only its own folder as the copy. `folder` is a real path.
/// `None` for a language other than Python without its project file. Python needs none, so then the
/// folder itself is the project.
pub(crate) fn locate_folder(
    folder: &Path,
    language: Language,
    user: &UserSettings,
) -> Result<Option<Location>, SetupError> {
    let allowed = allowed_folders(user);
    let boundary = boundary_of(&allowed, user, folder)?;
    if user.languages_off.contains(&language) {
        return Err(SetupError::LanguageOff {
            language,
            file: folder.to_path_buf(),
            why: Off::Setting.why(language, None),
        });
    }
    let names = language.project_files();
    let root = match (project_file_dir(folder, boundary, names), language) {
        (Some(root), _) => root,
        (None, Language::Python) => folder.to_path_buf(),
        (None, Language::TypeScript | Language::Php | Language::Rust) => return Ok(None),
    };
    // A file in the project's own folder, as the file an audit starts from.
    let file = names
        .iter()
        .map(|name| root.join(name))
        .find(|file| file.is_file())
        .unwrap_or_else(|| root.join("chaos.toml"));
    Ok(Some(Location {
        file,
        language,
        root: root.clone(),
        copy_root: root,
        in_git: false,
        notes: vec![],
    }))
}

/// As `locate`, with the too-wide folders given, so tests can name a home folder.
pub(crate) fn locate_with(
    file: &Path,
    user: &UserSettings,
    wide: &WideFolders,
) -> Result<Location, SetupError> {
    locate_asked(file, user, wide, &mut Asked::default())
}

fn locate_asked(
    file: &Path,
    user: &UserSettings,
    wide: &WideFolders,
    asked: &mut Asked,
) -> Result<Location, SetupError> {
    let (real, language) = real_source_file(file)?;
    let allowed = allowed_folders(user);
    let boundary = boundary_of(&allowed, user, &real)?;
    // Only the setting is told here, from the paths alone. Whether the interpreter works is
    // known once the project says which one it uses, in `open_project`.
    if user.languages_off.contains(&language) {
        return Err(SetupError::LanguageOff {
            language,
            file: real,
            why: Off::Setting.why(language, None),
        });
    }
    let file_dir = real.parent().unwrap_or(&real);
    let mut notes = vec![];
    let git = asked
        .root(file_dir, boundary.parent())
        .filter(|g| allowed.iter().any(|a| g.starts_with(a)));
    let git_usable = git.clone().filter(|g| match wide.why(g) {
        None => true,
        Some(why) => {
            notes.push(format!(
                "The git repository at {} is not used as the project, because {why}.",
                g.display()
            ));
            false
        }
    });
    // A project file above the repository belongs to something else, and would pull every
    // sibling project into the copy.
    let found = project_file_dir(
        file_dir,
        git_usable.as_deref().unwrap_or(boundary),
        language.project_files(),
    );
    // A repository above the project's own folder is the copy root only when it holds the
    // project. A stray `git init` higher up tracks nothing of it.
    let git_usable = git_usable.filter(|g| {
        let project_dir = found.as_deref().unwrap_or(file_dir);
        if project_dir == g.as_path() {
            return true;
        }
        let mut files = vec![real.clone()];
        if let Some(found) = &found {
            let names = language.project_files().iter();
            files.extend(names.map(|n| found.join(n)).filter(|f| f.is_file()));
        }
        let why = match asked.tracks(g, &files) {
            Ok(true) => return true,
            Ok(false) => "it does not track this project".to_string(),
            Err(git::GitFailed(why)) => why,
        };
        notes.push(format!(
            "The git repository at {} is not used as the project, because {why}. Only {} is copied.",
            g.display(),
            project_dir.display()
        ));
        false
    });
    for entry in git_entries(file_dir, git_usable.as_deref().unwrap_or(boundary)) {
        if entry.parent() != git.as_deref() {
            notes.push(format!(
                "{} is not a repository that git accepts, so Chaos ignored it.",
                entry.display()
            ));
        }
    }
    let (mut root, mut copy_root) = match (found, git_usable.as_ref()) {
        (Some(found), Some(git)) if found.starts_with(git) => (found, git.clone()),
        (Some(found), _) => (found.clone(), found),
        (None, Some(git)) => (git.clone(), git.clone()),
        (None, None) => (file_dir.to_path_buf(), file_dir.to_path_buf()),
    };
    // The project file can sit in the home folder or in /tmp itself. Then only the audited
    // file's folder is copied, and when that is too wide as well, nothing is.
    if let Some(why) = wide.why(&copy_root) {
        let narrower = [root.clone(), file_dir.to_path_buf()]
            .into_iter()
            .find(|dir| dir.starts_with(&copy_root) && wide.why(dir).is_none());
        let Some(narrower) = narrower else {
            return Err(SetupError::FolderTooWide {
                file: real.clone(),
                folder: copy_root,
                why,
            });
        };
        notes.push(format!(
            "Only {} is copied, not {}, because {why}.",
            narrower.display(),
            copy_root.display()
        ));
        if !root.starts_with(&narrower) {
            root = narrower.clone();
        }
        copy_root = narrower;
    }
    let in_git = git_usable.as_ref().is_some_and(|g| *g == copy_root);
    if let Some(refused) = language.refused(real.strip_prefix(&root).unwrap_or(&real)) {
        return Err(refused);
    }
    Ok(Location {
        file: real,
        language,
        root,
        copy_root,
        in_git,
        notes,
    })
}

/// The real path of a folder that Chaos may look through, and the widest allowed folder around
/// it, which bounds where git looks for a repository. Checked as `locate` checks a file, before
/// anything below the folder is read.
pub(crate) fn allowed_folder(
    folder: &Path,
    user: &UserSettings,
) -> Result<(PathBuf, PathBuf), SetupError> {
    let real = folder.canonicalize().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => SetupError::FileMissing(folder.to_path_buf()),
        _ => SetupError::ReadFile {
            file: folder.to_path_buf(),
            source: e,
        },
    })?;
    let allowed = allowed_folders(user);
    match widest_around(&allowed, &real) {
        Some(boundary) => Ok((real.clone(), boundary.clone())),
        None if user.allowed_folders.is_empty() => Err(SetupError::NoAllowedFolder {
            file: real,
            config: crate::config::user_config_path()
                .map_or_else(|| USER_FILE.to_string(), |p| p.display().to_string()),
        }),
        None => Err(SetupError::OutsideAllowed {
            file: real,
            allowed: allowed
                .iter()
                .map(|f| f.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

/// The folders that Chaos may use, as real paths. Entries that cannot be resolved are
/// dropped, so an empty or relative path can never match anything.
fn allowed_folders(user: &UserSettings) -> Vec<PathBuf> {
    user.allowed_folders
        .iter()
        .filter(|folder| folder.is_absolute())
        .filter_map(|folder| folder.canonicalize().ok())
        .filter(|folder| folder.is_dir())
        .collect()
}

/// The widest of the allowed folders that holds `path`. It bounds a search, so adding a
/// narrower one changes nothing. Whole path parts count, never text prefixes: /a/project-2
/// is not inside /a/project.
fn widest_around<'a>(allowed: &'a [PathBuf], path: &Path) -> Option<&'a PathBuf> {
    let around = allowed.iter().filter(|folder| path.starts_with(folder));
    around.min_by_key(|folder| folder.components().count())
}

pub fn open_project(
    location: Location,
    settings: &Settings,
    user: &UserSettings,
) -> Result<Project, SetupError> {
    let env = Environment {
        virtual_env: std::env::var_os("VIRTUAL_ENV")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        fallback_python: None,
    };
    open_project_with(location, settings, user, &env, Duration::from_secs(20))
}

pub fn open_project_with(
    location: Location,
    settings: &Settings,
    user: &UserSettings,
    env: &Environment,
    probe_timeout: Duration,
) -> Result<Project, SetupError> {
    let mut location = location;
    let language = location.language;
    // The host check looked at the interpreter that the machine offers: the first `python3` on
    // the path, and the Node that Chaos picks. It refuses an audit only when that is also the
    // one this audit would use. A project with an interpreter of its own (a `.venv`, an active
    // environment, `python` in chaos.toml) is audited with that one and stands or falls by
    // what `probe` finds in it, also when the `python3` on the path is missing or too old.
    // Node and PHP never come from the project, so for those it is the same one. The one case
    // apart: a Node or PHP inside the project is passed over too, which the host check cannot
    // know, so one there that is first on the path decides the check alone.
    let off = |uses_the_checked_one: bool| match user.host.why_off(language) {
        Some(why) if uses_the_checked_one => Err(SetupError::LanguageOff {
            language,
            file: location.file.clone(),
            why,
        }),
        _ => Ok(()),
    };
    let (python, info) = match language {
        Language::Python => {
            let python = choose_python(settings, user, env, &location.root, &location.copy_root)?;
            off(env.fallback_python.is_none() && python == Path::new("python3"))?;
            let info = probe(&python, probe_timeout)?;
            (python, info)
        }
        // `find_runner` of `typescript::runner` and `php::runner` finds what runs these tests.
        Language::TypeScript | Language::Php => {
            off(true)?;
            (PathBuf::new(), Probe::default())
        }
        // A project can have a toolchain of its own, by rust-toolchain.toml or an override, and
        // the check asked for the default one. `rust::cargo::find_workspace` finds the right one.
        Language::Rust => {
            if !user.allow_project_commands
                && let Some(path) = cargo::toolchain_by_path(&location.root)?
            {
                return Err(SetupError::ToolchainNeedsPermission(path));
            }
            (PathBuf::new(), Probe::default())
        }
    };
    let mut notes = std::mem::take(&mut location.notes);
    if location.in_git && !nested_repositories_noted(&location, &mut notes) {
        // Without git's word on what lies below the repository, it could hold anything:
        // only the project's own folder is copied then.
        location.copy_root = location.root.clone();
    }
    if !location.in_git && matches!(location.language, Language::TypeScript | Language::Rust) {
        widen_to_workspace(&mut location, user, &mut notes);
    }
    if location.language == Language::Php {
        widen_to_phpunit(&mut location, user, &mut notes)?;
        check_packages(&location.copy_root, settings, user, &mut notes)?;
    }
    Ok(Project {
        copy_root: location.copy_root,
        root: location.root,
        file: location.file,
        python,
        python_version: info.python,
        pytest_version: info.pytest,
        plugins: info.plugins,
        notes,
    })
}

/// Outside git only the folder with the nearest `package.json` or `Cargo.toml` is copied, which is
/// too little for a package of a workspace. No folder comes in that is not allowed.
fn widen_to_workspace(location: &mut Location, user: &UserSettings, notes: &mut Vec<String>) {
    let allowed = allowed_folders(user);
    let wider = widest_around(&allowed, &location.root)
        .and_then(|boundary| match location.language {
            Language::Rust => cargo::workspace_around(&location.root, boundary),
            _ => workspace::around(&location.root, boundary),
        })
        .filter(|folder| WideFolders::of_this_process().why(folder).is_none());
    let Some(wider) = wider else {
        return;
    };
    if location.copy_root.starts_with(wider) && location.copy_root != wider {
        notes.push(format!(
            "{} is copied, because {} is part of the workspace or package there.",
            wider.display(),
            location.root.display()
        ));
        location.copy_root = wider.to_path_buf();
    }
}

/// The tests of a package can run with the PHPUnit of a folder above it. Outside git that folder
/// is not in the copy yet. No folder comes in that is not allowed, or that is too wide.
fn widen_to_phpunit(
    location: &mut Location,
    user: &UserSettings,
    notes: &mut Vec<String>,
) -> Result<(), SetupError> {
    if php::runner::has_phpunit(&location.file, &location.copy_root) {
        return Ok(());
    }
    let allowed = allowed_folders(user);
    let boundary = widest_around(&allowed, &location.root);
    // `php::runner::find_runner` says that there is none.
    let Some(found) = php::runner::phpunit_above(&location.copy_root, boundary) else {
        return Ok(());
    };
    let in_project =
        "Install PHPUnit in the project itself, with `composer require --dev phpunit/phpunit`.";
    let (why, fix) = if let Some(why) = WideFolders::of_this_process().why(&found) {
        (
            format!("Chaos never copies that folder: {why}"),
            in_project.to_string(),
        )
    } else if location.in_git {
        (
            format!(
                "Chaos copies nothing outside the git repository of the file, {}",
                location.copy_root.display()
            ),
            in_project.to_string(),
        )
    } else if boundary.is_none_or(|boundary| !found.starts_with(boundary)) {
        (
            "Chaos may not use that folder".to_string(),
            format!(
                "Add {} to allowed_folders in your own settings file ({USER_FILE}).",
                found.display()
            ),
        )
    } else {
        notes.push(format!(
            "{} is copied, because the PHPUnit that {} uses is installed there.",
            found.display(),
            location.root.display()
        ));
        location.copy_root = found;
        return Ok(());
    };
    Err(SetupError::PhpunitNotCopied {
        folder: location.root.clone(),
        found,
        why,
        fix,
    })
}

/// A project does not decide which folders Chaos copies, so a package that it links to from
/// outside has to be in an allowed folder too.
fn check_packages(
    copy_root: &Path,
    settings: &Settings,
    user: &UserSettings,
    notes: &mut Vec<String>,
) -> Result<(), SetupError> {
    let cache = cache_folder().map_err(SetupError::SandboxProblem)?;
    let (sandboxes, runs) = own_places(&cache);
    let choice = Choice {
        rules: &Rules::new(&settings.exclude),
        node: false,
        built: None,
        sandboxes: &sandboxes,
        runs: &runs,
    };
    let packages = Packages::find(&choice, copy_root);
    packages.check()?;
    let allowed = allowed_folders(user);
    let mut refused = vec![];
    for (link, real) in packages.outside() {
        if widest_around(&allowed, real).is_none() {
            refused.push((link, real));
            continue;
        }
        notes.push(format!(
            "{} is copied too, because {} links to that package.",
            real.display(),
            link.display()
        ));
    }
    if refused.is_empty() {
        return Ok(());
    }
    let shown = refused
        .iter()
        .map(|(link, real)| format!("{} links to {}", link.display(), real.display()));
    let folders = (allowed.iter().map(PathBuf::as_path)).chain(refused.iter().map(|(_, r)| *r));
    let folders = folders.map(|f| toml::Value::from(f.display().to_string()).to_string());
    Err(SetupError::PackagesNotAllowed {
        packages: shown.collect::<Vec<_>>().join(", and "),
        line: format!(
            "allowed_folders = [{}]",
            folders.collect::<Vec<_>>().join(", ")
        ),
    })
}

/// Names the untracked nested repositories below the copy root in the notes. False when
/// git cannot tell, and the notes say why.
fn nested_repositories_noted(location: &Location, notes: &mut Vec<String>) -> bool {
    match git::nested_repositories(&location.copy_root) {
        Ok(nested) => {
            for folder in nested {
                notes.push(format!(
                    "{} is a git repository that {} does not track. Chaos copies it too, ignored files included.",
                    location.copy_root.join(folder).display(),
                    location.copy_root.display()
                ));
            }
            true
        }
        Err(git::GitFailed(why)) => {
            notes.push(format!(
                "Only {} is copied, because git could not list the repository around it: {why}.",
                location.root.display()
            ));
            false
        }
    }
}

/// The real path of a file that Chaos can read and its language, with a message for each way
/// that can fail.
fn real_source_file(file: &Path) -> Result<(PathBuf, Language), SetupError> {
    let meta = fs::symlink_metadata(file).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => SetupError::FileMissing(file.to_path_buf()),
        _ => SetupError::ReadFile {
            file: file.to_path_buf(),
            source: e,
        },
    })?;
    let real = file.canonicalize().map_err(|e| {
        if meta.is_symlink() && e.kind() == std::io::ErrorKind::NotFound {
            SetupError::BrokenLink(file.to_path_buf())
        } else {
            SetupError::ReadFile {
                file: file.to_path_buf(),
                source: e,
            }
        }
    })?;
    if real.is_dir() {
        return Err(SetupError::FileIsFolder(file.to_path_buf()));
    }
    if !real.metadata().is_ok_and(|m| m.is_file()) {
        return Err(SetupError::NotRegularFile(file.to_path_buf()));
    }
    match Language::of(&real) {
        Some(language) => Ok((real, language)),
        None => Err(SetupError::UnknownLanguage(file.to_path_buf())),
    }
}

/// The nearest folder with a project file, looking no further up than `boundary`.
fn project_file_dir(start: &Path, boundary: &Path, names: &[&str]) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if names.iter().any(|name| dir.join(name).is_file()) {
            return Some(dir.to_path_buf());
        }
        if dir == boundary {
            break;
        }
    }
    None
}

fn venv_python(dir: &Path) -> Option<PathBuf> {
    [".venv", "venv"]
        .iter()
        .map(|venv| dir.join(venv).join("bin/python"))
        .find(|python| python.is_file())
}

fn choose_python(
    settings: &Settings,
    user: &UserSettings,
    env: &Environment,
    root: &Path,
    copy_root: &Path,
) -> Result<PathBuf, SetupError> {
    if let Some(python) = &settings.python {
        if !user.allow_project_commands {
            return Err(SetupError::PythonNeedsPermission(python.clone()));
        }
        // A bare name is looked up on the path, anything with a folder is relative to root.
        return Ok(if python.is_absolute() || python.components().count() < 2 {
            python.clone()
        } else {
            root.join(python)
        });
    }
    // An environment inside the project is how its tests are normally run, so it needs
    // no permission.
    if let Some(python) = venv_python(root).or_else(|| venv_python(copy_root)) {
        return Ok(python);
    }
    if let Some(active) = env
        .virtual_env
        .as_ref()
        .filter(|venv| venv.is_absolute())
        .map(|venv| venv.join("bin/python"))
        .filter(|python| python.is_file())
    {
        return Ok(active);
    }
    Ok(env
        .fallback_python
        .clone()
        .unwrap_or_else(|| PathBuf::from("python3")))
}

#[derive(Default)]
struct Probe {
    python: (u8, u8),
    pytest: (u16, u16),
    plugins: Vec<String>,
}

/// Installed package data, not imports: importing a plugin can run its code. The version
/// is printed before anything that only newer Pythons have, so an old one can still be
/// named in the refusal.
const PROBE_SCRIPT: &str = "\
import sys
print(sys.version_info[0], sys.version_info[1])
sys.stdout.flush()
from importlib import metadata
def version(name):
    try:
        return metadata.version(name)
    except metadata.PackageNotFoundError:
        return ''
print(version('pytest'))
for package, name in (('pytest-xdist', 'xdist'), ('pytest-cov', 'pytest_cov'), ('pytest-randomly', 'randomly')):
    if version(package):
        print('plugin', name)
";

const OUTPUT_CAP: usize = 64 * 1024;

/// Output of one pipe, capped. It keeps reading past the cap so the child never blocks on
/// a full pipe, and tells through `done` when the pipe is closed.
struct Reader {
    text: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

fn read_capped<R: Read + Send + 'static>(pipe: Option<R>, cap: usize) -> Reader {
    let text = Arc::new(Mutex::new(Vec::new()));
    let (sender, done) = mpsc::channel();
    let kept = Arc::clone(&text);
    std::thread::spawn(move || {
        if let Some(mut pipe) = pipe {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut kept = kept.lock().unwrap();
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
        let _ = sender.send(());
    });
    Reader { text, done }
}

impl Reader {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.text.lock().unwrap()).into_owned()
    }
}

/// True once the child has ended, without collecting it: until it is collected its
/// process number stays reserved, so what it started can still be stopped safely.
pub(crate) fn has_exited(pid: u32) -> std::io::Result<bool> {
    // SAFETY: siginfo_t is plain data that zeroed memory is a valid value of.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid place to write to for the length of the call.
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid has filled in the structure.
    #[cfg(target_os = "linux")]
    let ended = unsafe { info.si_pid() } != 0;
    #[cfg(not(target_os = "linux"))]
    let ended = info.si_pid != 0;
    Ok(ended)
}

/// What a program answered.
pub(crate) struct Answer {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Starts `command` once and waits for its answer. Its working directory is outside the
/// project, so nothing of the project can load. It gets its own process group and one
/// deadline covers running and reading. `program` is its name in messages.
pub(crate) fn ask(
    command: &mut Command,
    program: &Path,
    timeout: Duration,
) -> Result<Answer, SetupError> {
    ask_for_up_to(OUTPUT_CAP, command, program, timeout)
}

/// As `ask`, for an answer of at most `cap` bytes.
pub(crate) fn ask_for_up_to(
    cap: usize,
    command: &mut Command,
    program: &Path,
    timeout: Duration,
) -> Result<Answer, SetupError> {
    ask_in(&std::env::temp_dir(), cap, command, program, timeout)
}

/// As `ask_for_up_to`, in a folder where the program has to look around itself.
pub(crate) fn ask_in(
    folder: &Path,
    cap: usize,
    command: &mut Command,
    program: &Path,
    timeout: Duration,
) -> Result<Answer, SetupError> {
    let mut child = command
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|source| SetupError::InterpreterStart {
            program: program.to_path_buf(),
            source,
        })?;
    let pid = child.id();
    let out = read_capped(child.stdout.take(), cap);
    let err = read_capped(child.stderr.take(), cap);
    let deadline = Instant::now() + timeout;
    let timed_out = || SetupError::InterpreterTimeout {
        program: program.to_path_buf(),
        seconds: timeout.as_secs().max(1),
    };
    loop {
        match has_exited(pid) {
            Ok(true) => break,
            Ok(false) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(false) => {
                stop_tree(pid);
                let _ = child.wait();
                return Err(timed_out());
            }
            Err(source) => {
                stop_tree(pid);
                let _ = child.wait();
                return Err(SetupError::InterpreterStart {
                    program: program.to_path_buf(),
                    source,
                });
            }
        }
    }
    // Something left behind may still hold the pipes open. The child is not collected yet,
    // so its number cannot belong to anyone else.
    stop_tree(pid);
    let status = child
        .wait()
        .map_err(|source| SetupError::InterpreterStart {
            program: program.to_path_buf(),
            source,
        })?;
    for reader in [&out, &err] {
        let left = deadline.saturating_duration_since(Instant::now());
        if reader.done.recv_timeout(left).is_err() {
            return Err(timed_out());
        }
    }
    Ok(Answer {
        status,
        stdout: out.text(),
        stderr: err.text(),
    })
}

/// Asks the interpreter once. `-I` ignores the environment and the current folder. `-B`
/// keeps it from writing `__pycache__` into the project's own environment.
fn probe(python: &Path, timeout: Duration) -> Result<Probe, SetupError> {
    let mut command = Command::new(python);
    command.args(["-I", "-B", "-c", PROBE_SCRIPT]);
    let Answer {
        status,
        stdout,
        stderr,
    } = ask(&mut command, python, timeout)?;
    let failed = |detail: String| SetupError::InterpreterFailed {
        program: python.to_path_buf(),
        detail,
    };
    let unsupported = |found: String| SetupError::UnsupportedPython {
        python: python.to_path_buf(),
        found,
    };
    let mut lines = stdout.lines();
    let version = lines
        .next()
        .and_then(|line| line.split_once(' '))
        .and_then(|(major, minor)| Some((major.parse::<u8>().ok()?, minor.parse::<u8>().ok()?)));
    if let Some((major, minor)) = version
        && !python_supported((major.into(), minor.into()))
    {
        return Err(unsupported(format!("{major}.{minor}")));
    }
    if !status.success() {
        if stderr.contains("Unknown option") {
            return Err(unsupported("older than 3.4".to_string()));
        }
        return Err(failed(stderr.trim().to_string()));
    }
    if stdout.len() >= OUTPUT_CAP {
        return Err(SetupError::TooMuchOutput {
            python: python.to_path_buf(),
        });
    }
    let version = version.ok_or_else(|| failed(format!("unexpected answer: {}", stdout.trim())))?;
    let pytest_text = lines.next().unwrap_or("").trim();
    if pytest_text.is_empty() {
        return Err(SetupError::NoPytest {
            python: python.to_path_buf(),
        });
    }
    let pytest = parse_version(pytest_text)
        .filter(|(major, _)| *major == 9)
        .ok_or_else(|| SetupError::UnsupportedPytest {
            python: python.to_path_buf(),
            found: pytest_text.to_string(),
        })?;
    let plugins = lines
        .filter_map(|line| line.strip_prefix("plugin "))
        .map(str::to_string)
        .collect();
    Ok(Probe {
        python: version,
        pytest,
        plugins,
    })
}

/// `9.2.0` and `9.0.0rc1` both give the first two numbers.
fn parse_version(text: &str) -> Option<(u16, u16)> {
    let number = |part: Option<&str>| -> Option<u16> {
        let digits: String = part?.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let mut parts = text.split('.');
    let major = number(parts.next())?;
    let minor = number(parts.next()).unwrap_or(0);
    Some((major, minor))
}

#[cfg(test)]
mod tests;
