//! `chaos.toml` and the user's own settings file.

use crate::host::HostCheck;
use crate::mutant::Mutator;
use crate::project::{Language, SetupError, WideFolders, git_root};
use crate::rust::cargo::Features;
use crate::typescript::runner::RunnerKind;
use serde::Deserialize;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod edit;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub exclude: Vec<String>,
    pub tests: Option<Vec<String>>,
    pub strings: bool,
    pub mutations_off: Vec<Mutator>,
    pub time_limit: Duration,
    pub workers: Option<usize>,
    pub memory_limit_mb: Option<u64>,
    pub max_survivors: usize,
    pub python: Option<PathBuf>,
    /// For TypeScript and JavaScript. `None` when the project does not say, and for
    /// `"pytest"` and `"phpunit"`, the only runners there are for Python and PHP.
    pub runner: Option<RunnerKind>,
    /// The config file of that runner, relative to the folder of `chaos.toml`. `None` for
    /// the one that the `test` script uses.
    pub runner_config: Option<PathBuf>,
    /// For Rust.
    pub features: Features,
    /// Sessions for mutants that work while the file loads are forked from a process that
    /// has imported the installed modules. No setting of its own: the others only to compare
    /// and to test.
    pub warm_start: WarmStart,
}

/// When sessions are forked from a process that has imported the installed modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmStart {
    Never,
    /// When its import time says that it saves more than its check costs.
    WhenItPays,
    Always,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            exclude: Vec::new(),
            tests: None,
            strings: false,
            mutations_off: Vec::new(),
            time_limit: Duration::from_secs(900),
            workers: None,
            memory_limit_mb: None,
            max_survivors: 20,
            python: None,
            runner: None,
            runner_config: None,
            features: Features::Default,
            warm_start: WarmStart::WhenItPays,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserSettings {
    pub allowed_folders: Vec<PathBuf>,
    pub allow_project_commands: bool,
    /// Off even when this machine can run them.
    pub languages_off: Vec<Language>,
    /// What this machine can run, as `host::check` found it when Chaos started. Not a setting:
    /// empty until the command line or the MCP server fills it in, and empty means unchecked.
    pub host: HostCheck,
}

/// Keys that only the user's own settings file may hold. A project that could set them
/// would decide for itself what Chaos is allowed to copy and run.
const USER_ONLY_KEYS: [&str; 6] = [
    "allowed_folders",
    "allow_project_commands",
    "node",
    "php",
    "cargo",
    "languages_off",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettings {
    exclude: Option<Vec<String>>,
    tests: Option<Vec<String>>,
    strings: Option<bool>,
    mutations_off: Option<Vec<Mutator>>,
    time_limit: Option<i64>,
    workers: Option<i64>,
    memory_limit: Option<i64>,
    max_survivors: Option<i64>,
    runner: Option<String>,
    runner_config: Option<PathBuf>,
    features: Option<toml::Value>,
    python: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUserSettings {
    allowed_folders: Option<Vec<String>>,
    allow_project_commands: Option<bool>,
    node: Option<String>,
    php: Option<String>,
    cargo: Option<String>,
    languages_off: Option<Vec<String>>,
}

fn invalid(file: &Path, key: &'static str, allowed: impl Into<String>) -> SetupError {
    SetupError::InvalidValue {
        file: file.to_path_buf(),
        key,
        allowed: allowed.into(),
    }
}

/// Paths and patterns that `tests` and `exclude` hand on to pytest and the file walker.
/// Nothing may reach outside the project or look like an option.
fn check_relative(file: &Path, key: &'static str, entries: &[String]) -> Result<(), SetupError> {
    for entry in entries {
        // pytest reads arguments from a file named after an `@`.
        let bad = entry.is_empty()
            || entry.starts_with('-')
            || (key == "tests" && entry.starts_with('@'))
            || Path::new(entry).is_absolute()
            || entry.split(['/', '\\']).any(|part| part == "..");
        if bad {
            return Err(invalid(
                file,
                key,
                format!(
                    "a list of relative paths that are not empty, do not start with `-` (or `@` for tests) and have no `..` part (got `{entry}`)"
                ),
            ));
        }
    }
    Ok(())
}

/// Reads `chaos.toml` in the project root. No file means the defaults.
pub fn load_settings(project_root: &Path) -> Result<Settings, SetupError> {
    let file = project_root.join("chaos.toml");
    match project_text(project_root, &file)? {
        Some(text) => check_text(&file, &text),
        None => Ok(Settings::default()),
    }
}

fn project_text(project_root: &Path, file: &Path) -> Result<Option<String>, SetupError> {
    let root = project_root
        .canonicalize()
        .map_err(|source| SetupError::ReadFile {
            file: project_root.to_path_buf(),
            source,
        })?;
    read_optional(file, Some(&root))
}

/// The settings that this text of a `chaos.toml` gives. `file` is only for the messages.
pub fn check_text(file: &Path, text: &str) -> Result<Settings, SetupError> {
    let file = file.to_path_buf();
    let table: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| bad_file(&file, &e))?;
    for key in USER_ONLY_KEYS {
        if table.contains_key(key) {
            return Err(SetupError::UserOnlyKey {
                file,
                key: key.to_string(),
            });
        }
    }
    let raw: RawSettings = toml::from_str(text).map_err(|e| bad_file(&file, &e))?;
    let mut settings = Settings {
        exclude: raw.exclude.unwrap_or_default(),
        ..Settings::default()
    };
    check_relative(&file, "exclude", &settings.exclude)?;
    if let Some(tests) = &raw.tests {
        check_relative(&file, "tests", tests)?;
    }
    settings.tests = raw.tests;
    settings.strings = raw.strings.unwrap_or(false);
    settings.mutations_off = raw.mutations_off.unwrap_or_default();
    if let Some(seconds) = raw.time_limit {
        let seconds = u64::try_from(seconds)
            .ok()
            .filter(|s| (1..=86_400).contains(s))
            .ok_or_else(|| {
                invalid(
                    &file,
                    "time_limit",
                    "a number of seconds above 0, at most 86400",
                )
            })?;
        settings.time_limit = Duration::from_secs(seconds);
    }
    if let Some(workers) = raw.workers {
        settings.workers = Some(
            usize::try_from(workers)
                .ok()
                .filter(|w| (1..=1024).contains(w))
                .ok_or_else(|| {
                    invalid(
                        &file,
                        "workers",
                        "a whole number of at least 1, at most 1024",
                    )
                })?,
        );
    }
    if let Some(limit) = raw.memory_limit {
        settings.memory_limit_mb = Some(
            u64::try_from(limit)
                .ok()
                .filter(|m| (1..=16_777_216).contains(m))
                .ok_or_else(|| {
                    invalid(
                        &file,
                        "memory_limit",
                        "a number of megabytes above 0, at most 16777216",
                    )
                })?,
        );
    }
    if let Some(max) = raw.max_survivors {
        settings.max_survivors = usize::try_from(max)
            .map_err(|_| invalid(&file, "max_survivors", "a whole number of 0 or more"))?;
    }
    settings.python = raw.python;
    if let Some(config) = &raw.runner_config
        && (config.as_os_str().is_empty() || config.is_absolute())
    {
        let allowed = format!("a path relative to this file (got `{}`)", config.display());
        return Err(invalid(&file, "runner_config", allowed));
    }
    settings.runner_config = raw.runner_config;
    if let Some(value) = &raw.features {
        settings.features = features_of(&file, value)?;
    }
    settings.runner = match raw.runner.as_deref() {
        None | Some("pytest" | "phpunit") => None,
        Some("vitest") => Some(RunnerKind::Vitest),
        Some("jest") => Some(RunnerKind::Jest),
        Some(_) => {
            let allowed = "\"pytest\", \"vitest\", \"jest\" or \"phpunit\"";
            return Err(invalid(&file, "runner", allowed));
        }
    };
    Ok(settings)
}

/// A list of names, or the text `"all"`. Cargo itself says whether the project has them.
fn features_of(file: &Path, value: &toml::Value) -> Result<Features, SetupError> {
    if value.as_str() == Some("all") {
        return Ok(Features::All);
    }
    // Cargo splits a name at a comma or a space, and takes a dash for an option.
    let is_name = |name: &str| {
        !name.is_empty()
            && !name.starts_with('-')
            && !name.contains(|c: char| c == ',' || c.is_whitespace())
    };
    let names = value.as_array().and_then(|names| {
        let names = names
            .iter()
            .map(|name| name.as_str().filter(|n| is_name(n)));
        names.map(|name| name.map(String::from)).collect()
    });
    let allowed = "a list of the names of features, or the text \"all\"";
    names
        .map(Features::Named)
        .ok_or_else(|| invalid(file, "features", allowed))
}

const FILE_CAP: u64 = 64 * 1024;

/// Reads a settings file, `None` when it is absent. With `inside` set, as for the project's
/// own file, it must be a regular file whose real path is inside that folder: parse errors
/// quote the line, so a link to a file elsewhere would leak its content.
fn read_optional(file: &Path, inside: Option<&Path>) -> Result<Option<String>, SetupError> {
    let bad = |detail: &str| SetupError::BadFile {
        file: file.to_path_buf(),
        detail: detail.to_string(),
    };
    let io = |source| SetupError::ReadFile {
        file: file.to_path_buf(),
        source,
    };
    if let Err(e) = std::fs::symlink_metadata(file) {
        return match e.kind() {
            std::io::ErrorKind::NotFound => Ok(None),
            _ => Err(io(e)),
        };
    }
    // With `inside` set the resolved path is what gets opened, and O_NOFOLLOW refuses it if
    // its last part has become a link since the check. A link swapped in higher up the path
    // is not caught by that flag, but the folders are the project's own.
    let mut flags = libc::O_NONBLOCK;
    let target = match inside {
        Some(inside) => {
            let real = file.canonicalize().map_err(io)?;
            if !real.starts_with(inside) {
                return Err(bad(
                    "this link leads outside the project, so Chaos does not read it",
                ));
            }
            flags |= libc::O_NOFOLLOW;
            real
        }
        None => file.to_path_buf(),
    };
    // Non-blocking, so that opening a FIFO returns at once. The regular-file check is on
    // the opened file, so it cannot be a different one than the one that is read.
    let mut opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(&target)
        .map_err(io)?;
    let meta = opened.metadata().map_err(io)?;
    if !meta.is_file() {
        return Err(bad("this is not a regular file"));
    }
    let mut text = String::new();
    Read::take(&mut opened, FILE_CAP + 1)
        .read_to_string(&mut text)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidData => bad("this is not text"),
            _ => io(e),
        })?;
    if text.len() as u64 > FILE_CAP {
        return Err(bad("this file is larger than 64 KB"));
    }
    Ok(Some(text))
}

fn bad_file(file: &Path, error: &toml::de::Error) -> SetupError {
    SetupError::BadFile {
        file: file.to_path_buf(),
        detail: error.to_string().trim_end().to_string(),
    }
}

/// `$XDG_CONFIG_HOME/chaos/config.toml`, else `~/.config/chaos/config.toml`.
pub fn user_config_path() -> Option<PathBuf> {
    config_path_from(
        std::env::var_os("XDG_CONFIG_HOME"),
        home_folder(),
        passwd_home,
    )
}

/// The path from its sources, so tests can leave out `HOME` without touching the process
/// environment. The user database is asked when `HOME` is not set, as the home check does.
fn config_path_from(
    xdg: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    lookup: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let xdg = xdg.map(PathBuf::from).filter(|p| p.is_absolute());
    let base = xdg.or_else(|| {
        home.filter(|h| h.is_absolute())
            .or_else(lookup)
            .map(|h| h.join(".config"))
    })?;
    Some(base.join("chaos/config.toml"))
}

pub(crate) fn home_folder() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Reads the user's own settings from `user_config_path()`.
pub fn load_user_settings(working_dir: &Path) -> Result<UserSettings, SetupError> {
    let home = home_folder().or_else(passwd_home);
    match user_config_path() {
        Some(file) => load_user_settings_at(working_dir, &file, home.as_deref()),
        None => default_user_settings(working_dir, home.as_deref(), passwd_home),
    }
}

/// The Node that the user's own settings file names.
pub(crate) fn load_user_node() -> Result<Option<PathBuf>, SetupError> {
    let home = home_folder().or_else(passwd_home);
    match user_config_path() {
        Some(file) => load_user_node_at(&file, home.as_deref()),
        None => Ok(None),
    }
}

/// The PHP that the user's own settings file names.
pub(crate) fn load_user_php() -> Result<Option<PathBuf>, SetupError> {
    let home = home_folder().or_else(passwd_home);
    match user_config_path() {
        Some(file) => load_user_php_at(&file, home.as_deref()),
        None => Ok(None),
    }
}

/// The cargo that the user's own settings file names.
pub(crate) fn load_user_cargo() -> Result<Option<PathBuf>, SetupError> {
    let home = home_folder().or_else(passwd_home);
    match user_config_path() {
        Some(file) => load_user_cargo_at(&file, home.as_deref()),
        None => Ok(None),
    }
}

/// As `load_user_node`, with the file and the home folder given.
fn load_user_node_at(file: &Path, home: Option<&Path>) -> Result<Option<PathBuf>, SetupError> {
    load_user_program_at(file, home, "node", |raw| raw.node)
}

/// As `load_user_php`, with the file and the home folder given.
fn load_user_php_at(file: &Path, home: Option<&Path>) -> Result<Option<PathBuf>, SetupError> {
    load_user_program_at(file, home, "php", |raw| raw.php)
}

/// As `load_user_cargo`, with the file and the home folder given.
fn load_user_cargo_at(file: &Path, home: Option<&Path>) -> Result<Option<PathBuf>, SetupError> {
    load_user_program_at(file, home, "cargo", |raw| raw.cargo)
}

fn load_user_program_at(
    file: &Path,
    home: Option<&Path>,
    key: &'static str,
    entry: impl FnOnce(RawUserSettings) -> Option<String>,
) -> Result<Option<PathBuf>, SetupError> {
    match read_optional(file, None)? {
        Some(text) => program_of(file, &text, home, key, entry),
        None => Ok(None),
    }
}

fn program_of(
    file: &Path,
    text: &str,
    home: Option<&Path>,
    key: &'static str,
    entry: impl FnOnce(RawUserSettings) -> Option<String>,
) -> Result<Option<PathBuf>, SetupError> {
    let raw: RawUserSettings = toml::from_str(text).map_err(|e| bad_file(file, &e))?;
    let Some(entry) = entry(raw) else {
        return Ok(None);
    };
    let path = match (entry.strip_prefix("~/"), home) {
        (Some(below), Some(home)) => home.join(below),
        _ => PathBuf::from(&entry),
    };
    if !path.is_absolute() {
        let allowed = format!("an absolute path, or one that starts with ~/ (got `{entry}`)");
        return Err(invalid(file, key, allowed));
    }
    Ok(Some(path))
}

/// The home folder from the user database, for when `HOME` is not set or is no use.
pub(crate) fn passwd_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: the buffer and the entry outlive the call and the sizes are the real ones.
    // The strings in the entry point into the buffer, and are copied before it is dropped.
    unsafe {
        let status = libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        );
        if status != 0 || found.is_null() || (*found).pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr((*found).pw_dir);
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes()));
        path.is_absolute().then_some(path)
    }
}

/// Same as `load_user_settings` with the file and the home folder given, so tests never
/// touch the real ones.
pub fn load_user_settings_at(
    working_dir: &Path,
    file: &Path,
    home: Option<&Path>,
) -> Result<UserSettings, SetupError> {
    load_user_settings_with(working_dir, file, home, passwd_home)
}

/// As `load_user_settings_at`, with the second source for the home folder replaceable.
fn load_user_settings_with(
    working_dir: &Path,
    file: &Path,
    home: Option<&Path>,
    lookup: impl FnOnce() -> Option<PathBuf>,
) -> Result<UserSettings, SetupError> {
    match read_optional(file, None)? {
        Some(text) => user_settings_of(working_dir, file, &text, home, lookup),
        None => default_user_settings(working_dir, home, lookup),
    }
}

/// What this text of the user's own settings file gives.
fn user_settings_of(
    working_dir: &Path,
    file: &Path,
    text: &str,
    home: Option<&Path>,
    lookup: impl FnOnce() -> Option<PathBuf>,
) -> Result<UserSettings, SetupError> {
    let raw: RawUserSettings = toml::from_str(text).map_err(|e| bad_file(file, &e))?;
    let allowed_folders = match raw.allowed_folders {
        None => default_user_settings(working_dir, home, lookup)?.allowed_folders,
        Some(entries) => entries
            .iter()
            .map(|entry| resolve_allowed(file, entry, home))
            .collect::<Result<_, _>>()?,
    };
    Ok(UserSettings {
        allowed_folders,
        allow_project_commands: raw.allow_project_commands.unwrap_or(false),
        languages_off: languages_of(file, raw.languages_off.unwrap_or_default())?,
        host: HostCheck::default(),
    })
}

/// Checks a text of the user's own settings file by every rule that reading it has.
fn check_user_text(
    working_dir: &Path,
    file: &Path,
    text: &str,
    home: Option<&Path>,
) -> Result<(), SetupError> {
    user_settings_of(working_dir, file, text, home, passwd_home)?;
    program_of(file, text, home, "node", |raw| raw.node)?;
    program_of(file, text, home, "php", |raw| raw.php)?;
    program_of(file, text, home, "cargo", |raw| raw.cargo)?;
    Ok(())
}

/// `python`, `typescript`, which covers JavaScript too, `php` and `rust`.
fn languages_of(file: &Path, names: Vec<String>) -> Result<Vec<Language>, SetupError> {
    let mut languages = vec![];
    for name in names {
        let Some(language) = Language::ALL.into_iter().find(|l| l.key() == name) else {
            let allowed = format!(
                "a list of `python`, `typescript`, which covers JavaScript too, `php` and `rust` (got `{name}`)"
            );
            return Err(invalid(file, "languages_off", allowed));
        };
        if !languages.contains(&language) {
            languages.push(language);
        }
    }
    Ok(languages)
}

/// Without a setting only the repository the user works in is open to Chaos, or the
/// working folder when that is in no repository. A folder that is too wide (`/`, the home
/// folder or a parent of it, a system temporary folder, another user's folder) would open
/// far more than a project: a repository like that is passed over for the working folder,
/// and when that is too wide as well, nothing is allowed until the user's file says what is.
fn default_user_settings(
    working_dir: &Path,
    home: Option<&Path>,
    lookup: impl FnOnce() -> Option<PathBuf>,
) -> Result<UserSettings, SetupError> {
    let real = working_dir
        .canonicalize()
        .map_err(|source| SetupError::ReadFile {
            file: working_dir.to_path_buf(),
            source,
        })?;
    // Both the given home and the one in the user database count; with neither known,
    // nothing can be called safe.
    let homes = [home.map(Path::to_path_buf), lookup()];
    let homes: Vec<&Path> = homes.iter().flatten().map(PathBuf::as_path).collect();
    let wide = WideFolders::with_homes(&homes);
    let folder = git_root(&real, None)
        .into_iter()
        .chain([real])
        .find(|folder| wide.why(folder).is_none());
    Ok(UserSettings {
        allowed_folders: folder.into_iter().collect(),
        allow_project_commands: false,
        languages_off: vec![],
        host: HostCheck::default(),
    })
}

fn resolve_allowed(file: &Path, entry: &str, home: Option<&Path>) -> Result<PathBuf, SetupError> {
    allowed_folder(entry, home).map_err(|problem| SetupError::BadAllowedFolder {
        file: file.to_path_buf(),
        entry: entry.to_string(),
        problem,
    })
}

/// The real path of one entry of `allowed_folders`, or what is wrong with it.
pub(crate) fn allowed_folder(entry: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let expanded = if entry == "~" || entry.starts_with("~/") {
        let home = home.ok_or_else(|| "the home folder is not known".to_string())?;
        home.join(entry.trim_start_matches('~').trim_start_matches('/'))
    } else {
        PathBuf::from(entry)
    };
    if !expanded.is_absolute() {
        return Err("write an absolute path, or one that starts with ~/".to_string());
    }
    let real = expanded
        .canonicalize()
        .map_err(|e| format!("the folder cannot be used: {e}"))?;
    if !real.is_dir() {
        return Err("it is not a folder".to_string());
    }
    Ok(real)
}

/// A folder that `chaos setup` may write into `allowed_folders`: one `allowed_folder`
/// accepts, and that is not too wide to allow (`/`, the home folder or a parent of it, a
/// system temporary folder, another user's folder), with `home` and the home in the user
/// database both counting.
pub(crate) fn folder_to_allow(entry: &str, home: &Path) -> Result<PathBuf, String> {
    let real = allowed_folder(entry, Some(home))?;
    let homes = [Some(home.to_path_buf()), passwd_home()];
    let homes: Vec<&Path> = homes.iter().flatten().map(PathBuf::as_path).collect();
    match WideFolders::with_homes(&homes).why(&real) {
        Some(why) => Err(why.to_string()),
        None => Ok(real),
    }
}

#[cfg(test)]
mod tests;
