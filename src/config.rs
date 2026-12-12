//! `chaos.toml` and the user's own settings file.

use crate::mutant::Mutator;
use crate::project::{SetupError, git_root};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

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
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            exclude: Vec::new(),
            tests: None,
            strings: false,
            mutations_off: Vec::new(),
            time_limit: Duration::from_secs(300),
            workers: None,
            memory_limit_mb: None,
            max_survivors: 20,
            python: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserSettings {
    pub allowed_folders: Vec<PathBuf>,
    pub allow_project_commands: bool,
}

/// Keys that only the user's own settings file may hold. A project that could set them
/// would decide for itself what Chaos is allowed to copy and run.
const USER_ONLY_KEYS: [&str; 2] = ["allowed_folders", "allow_project_commands"];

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
    python: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUserSettings {
    allowed_folders: Option<Vec<String>>,
    allow_project_commands: Option<bool>,
}

fn invalid(file: &Path, key: &'static str, allowed: &'static str) -> SetupError {
    SetupError::InvalidValue {
        file: file.to_path_buf(),
        key,
        allowed,
    }
}

/// Reads `chaos.toml` in the project root. No file means the defaults.
pub fn load_settings(project_root: &Path) -> Result<Settings, SetupError> {
    let file = project_root.join("chaos.toml");
    let Some(text) = read_optional(&file)? else {
        return Ok(Settings::default());
    };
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
    let raw: RawSettings = toml::from_str(&text).map_err(|e| bad_file(&file, &e))?;
    let mut settings = Settings::default();
    if let Some(runner) = raw.runner
        && runner != "pytest"
    {
        return Err(invalid(&file, "runner", "only \"pytest\""));
    }
    settings.exclude = raw.exclude.unwrap_or_default();
    settings.tests = raw.tests;
    settings.strings = raw.strings.unwrap_or(false);
    settings.mutations_off = raw.mutations_off.unwrap_or_default();
    if let Some(seconds) = raw.time_limit {
        let seconds = u64::try_from(seconds)
            .ok()
            .filter(|s| *s > 0)
            .ok_or_else(|| invalid(&file, "time_limit", "a number of seconds above 0"))?;
        settings.time_limit = Duration::from_secs(seconds);
    }
    if let Some(workers) = raw.workers {
        settings.workers = Some(
            usize::try_from(workers)
                .ok()
                .filter(|w| *w >= 1)
                .ok_or_else(|| invalid(&file, "workers", "a whole number of at least 1"))?,
        );
    }
    if let Some(limit) = raw.memory_limit {
        settings.memory_limit_mb = Some(
            u64::try_from(limit)
                .ok()
                .filter(|m| *m > 0)
                .ok_or_else(|| invalid(&file, "memory_limit", "a number of megabytes above 0"))?,
        );
    }
    if let Some(max) = raw.max_survivors {
        settings.max_survivors = usize::try_from(max)
            .map_err(|_| invalid(&file, "max_survivors", "a whole number of 0 or more"))?;
    }
    settings.python = raw.python;
    Ok(settings)
}

fn read_optional(file: &Path) -> Result<Option<String>, SetupError> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SetupError::ReadFile {
            file: file.to_path_buf(),
            source,
        }),
    }
}

fn bad_file(file: &Path, error: &toml::de::Error) -> SetupError {
    SetupError::BadFile {
        file: file.to_path_buf(),
        detail: error.to_string().trim_end().to_string(),
    }
}

/// Reads the user's own settings from `$XDG_CONFIG_HOME/chaos/config.toml`, else
/// `~/.config/chaos/config.toml`.
pub fn load_user_settings(working_dir: &Path) -> Result<UserSettings, SetupError> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let base = xdg.or_else(|| home.as_ref().map(|h| h.join(".config")));
    match base {
        Some(base) => load_user_settings_at(
            working_dir,
            &base.join("chaos/config.toml"),
            home.as_deref(),
        ),
        None => default_user_settings(working_dir),
    }
}

/// Same as `load_user_settings` with the file and the home folder given, so tests never
/// touch the real ones.
pub fn load_user_settings_at(
    working_dir: &Path,
    file: &Path,
    home: Option<&Path>,
) -> Result<UserSettings, SetupError> {
    let Some(text) = read_optional(file)? else {
        return default_user_settings(working_dir);
    };
    let raw: RawUserSettings = toml::from_str(&text).map_err(|e| bad_file(file, &e))?;
    let allowed_folders = match raw.allowed_folders {
        None => default_user_settings(working_dir)?.allowed_folders,
        Some(entries) => entries
            .iter()
            .map(|entry| resolve_allowed(file, entry, home))
            .collect::<Result<_, _>>()?,
    };
    Ok(UserSettings {
        allowed_folders,
        allow_project_commands: raw.allow_project_commands.unwrap_or(false),
    })
}

/// Without a setting only the repository the user works in is open to Chaos.
fn default_user_settings(working_dir: &Path) -> Result<UserSettings, SetupError> {
    let real = working_dir
        .canonicalize()
        .map_err(|source| SetupError::ReadFile {
            file: working_dir.to_path_buf(),
            source,
        })?;
    let folder = git_root(&real).unwrap_or(real);
    Ok(UserSettings {
        allowed_folders: vec![folder],
        allow_project_commands: false,
    })
}

fn resolve_allowed(file: &Path, entry: &str, home: Option<&Path>) -> Result<PathBuf, SetupError> {
    let expanded = if entry == "~" || entry.starts_with("~/") {
        let home = home.ok_or_else(|| SetupError::BadAllowedFolder {
            file: file.to_path_buf(),
            entry: entry.to_string(),
            problem: "the home folder is not known".to_string(),
        })?;
        home.join(entry.trim_start_matches('~').trim_start_matches('/'))
    } else {
        PathBuf::from(entry)
    };
    if !expanded.is_absolute() {
        return Err(SetupError::BadAllowedFolder {
            file: file.to_path_buf(),
            entry: entry.to_string(),
            problem: "write an absolute path, or one that starts with ~/".to_string(),
        });
    }
    let real = expanded
        .canonicalize()
        .map_err(|e| SetupError::BadAllowedFolder {
            file: file.to_path_buf(),
            entry: entry.to_string(),
            problem: format!("the folder cannot be used: {e}"),
        })?;
    if !real.is_dir() {
        return Err(SetupError::BadAllowedFolder {
            file: file.to_path_buf(),
            entry: entry.to_string(),
            problem: "it is not a folder".to_string(),
        });
    }
    Ok(real)
}

#[cfg(test)]
mod tests;
