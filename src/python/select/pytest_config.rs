//! The three pytest settings that decide which test files exist: `testpaths`,
//! `python_files` and `pythonpath`. The file is found the way pytest 9.2 finds it
//! (`_pytest/config/findpaths.py`): from the folder pytest runs in upwards, and in each
//! folder the first name in `ORDER` that holds pytest settings wins.

use super::pattern::shlex_split;
use crate::project::SetupError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const ORDER: [&str; 7] = [
    "pytest.toml",
    ".pytest.toml",
    "pytest.ini",
    ".pytest.ini",
    "pyproject.toml",
    "tox.ini",
    "setup.cfg",
];
const FILE_CAP: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PytestSettings {
    /// The folder of the settings file, pytest's rootdir. `testpaths` only applies when
    /// pytest starts in it.
    pub dir: Option<PathBuf>,
    pub testpaths: Vec<String>,
    pub python_files: Vec<String>,
    /// Absolute: relative entries are relative to `dir`.
    pub pythonpath: Vec<PathBuf>,
    /// Folders that are not entered when test files are collected.
    pub norecursedirs: Vec<String>,
    /// The words of `addopts`, where `-p name` loads a plugin.
    pub addopts: Vec<String>,
}

impl Default for PytestSettings {
    fn default() -> Self {
        PytestSettings {
            dir: None,
            testpaths: Vec::new(),
            python_files: vec!["test_*.py".to_string(), "*_test.py".to_string()],
            pythonpath: Vec::new(),
            norecursedirs: [
                "*.egg",
                ".*",
                "_darcs",
                "build",
                "CVS",
                "dist",
                "node_modules",
                "venv",
                "{arch}",
            ]
            .map(String::from)
            .to_vec(),
            addopts: Vec::new(),
        }
    }
}

impl PytestSettings {
    /// The plugins that `addopts` loads with `-p name` or `-pname`.
    pub(super) fn plugins(&self) -> Vec<String> {
        let mut plugins = Vec::new();
        let mut words = self.addopts.iter();
        while let Some(word) = words.next() {
            let name = match word.as_str() {
                "-p" => words.next().map(String::as_str),
                other => other
                    .strip_prefix("-p")
                    .filter(|rest| !rest.starts_with('-')),
            };
            // `no:name` switches a plugin off.
            if let Some(name) = name.filter(|n| !n.starts_with("no:")) {
                plugins.push(name.to_string());
            }
        }
        plugins
    }
}

/// A value as pytest sees it: one string, or a list of strings.
enum Value {
    Text(String),
    List(Vec<String>),
}

impl Value {
    fn words(&self) -> Vec<String> {
        match self {
            Value::Text(text) => shlex_split(text),
            Value::List(list) => list.clone(),
        }
    }
}

type Table = HashMap<String, Value>;

fn bad(file: &Path, detail: impl Into<String>) -> SetupError {
    SetupError::BadFile {
        file: file.to_path_buf(),
        detail: detail.into(),
    }
}

/// Looks for the settings file from `start` up to `stop`, which is the top of the copy.
pub(super) fn load(start: &Path, stop: &Path) -> Result<PytestSettings, SetupError> {
    let mut bare_pyproject: Option<PathBuf> = None;
    for dir in start.ancestors() {
        for name in ORDER {
            let file = dir.join(name);
            if !file.is_file() {
                continue;
            }
            if name == "pyproject.toml" && bare_pyproject.is_none() {
                bare_pyproject = Some(dir.to_path_buf());
            }
            if let Some(table) = load_file(&file, name)? {
                return Ok(settings_from(dir, &table));
            }
        }
        if dir == stop {
            break;
        }
    }
    // pytest also takes the folder of a pyproject.toml without pytest settings as its rootdir.
    Ok(PytestSettings {
        dir: bare_pyproject,
        ..PytestSettings::default()
    })
}

fn settings_from(dir: &Path, table: &Table) -> PytestSettings {
    let mut settings = PytestSettings {
        dir: Some(dir.to_path_buf()),
        ..PytestSettings::default()
    };
    if let Some(value) = table.get("testpaths") {
        settings.testpaths = value.words();
    }
    if let Some(value) = table.get("python_files") {
        settings.python_files = value.words();
    }
    if let Some(value) = table.get("norecursedirs") {
        settings.norecursedirs = value.words();
    }
    if let Some(value) = table.get("addopts") {
        settings.addopts = value.words();
    }
    if let Some(value) = table.get("pythonpath") {
        settings.pythonpath = value.words().iter().map(|p| dir.join(p)).collect();
    }
    settings
}

fn read(file: &Path) -> Result<String, SetupError> {
    let io = |source| SetupError::ReadFile {
        file: file.to_path_buf(),
        source,
    };
    let meta = std::fs::metadata(file).map_err(io)?;
    if meta.len() > FILE_CAP {
        return Err(bad(file, "this file is larger than 1 MB"));
    }
    std::fs::read_to_string(file).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidData => bad(file, "this is not UTF-8 text"),
        _ => io(e),
    })
}

/// The settings in one file, `None` when pytest would not take this file.
fn load_file(file: &Path, name: &str) -> Result<Option<Table>, SetupError> {
    let text = read(file)?;
    match name {
        "pytest.toml" | ".pytest.toml" => {
            let doc = parse_toml(file, &text)?;
            Ok(Some(match doc.get("pytest") {
                Some(toml::Value::Table(table)) => from_toml(table),
                _ => Table::new(),
            }))
        }
        "pyproject.toml" => {
            let doc = parse_toml(file, &text)?;
            let Some(toml::Value::Table(tool)) = doc.get("tool").and_then(|t| t.get("pytest"))
            else {
                return Ok(None);
            };
            let native: toml::Table = tool
                .iter()
                .filter(|(key, _)| key.as_str() != "ini_options")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let ini = tool.get("ini_options").and_then(toml::Value::as_table);
            match (native.is_empty(), ini) {
                (false, Some(_)) => Err(bad(
                    file,
                    "pytest does not take both [tool.pytest] and [tool.pytest.ini_options]",
                )),
                (false, None) => Ok(Some(from_toml(&native))),
                (true, Some(ini)) => Ok(Some(from_toml(ini))),
                (true, None) => Ok(None),
            }
        }
        "pytest.ini" | ".pytest.ini" => Ok(Some(ini_section(&text, "pytest").unwrap_or_default())),
        "tox.ini" => Ok(ini_section(&text, "pytest")),
        _ => Ok(ini_section(&text, "tool:pytest")),
    }
}

fn parse_toml(file: &Path, text: &str) -> Result<toml::Table, SetupError> {
    text.parse::<toml::Table>()
        .map_err(|e| bad(file, e.to_string().trim_end().to_string()))
}

fn from_toml(table: &toml::Table) -> Table {
    table
        .iter()
        .map(|(key, value)| {
            let value = match value {
                toml::Value::Array(items) => Value::List(
                    items
                        .iter()
                        .map(|item| match item {
                            toml::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .collect(),
                ),
                toml::Value::String(s) => Value::Text(s.clone()),
                other => Value::Text(other.to_string()),
            };
            (key.clone(), value)
        })
        .collect()
}

/// The keys of one section of an ini file as iniconfig reads them: `key = value` or
/// `key: value`, indented lines continue the value, and lines that start with `#` or `;`
/// are comments. `None` when the section is not there.
fn ini_section(text: &str, wanted: &str) -> Option<Table> {
    let mut section: Option<String> = None;
    let mut found = false;
    let mut pieces: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            continue;
        }
        let line = line.trim_end();
        if line.starts_with('[') {
            let head = line.split(['#', ';']).next().unwrap_or(line).trim_end();
            if let Some(name) = head.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
                section = Some(name.to_string());
                found |= name == wanted;
                continue;
            }
        }
        if section.as_deref() != Some(wanted) {
            continue;
        }
        if line.starts_with(char::is_whitespace) || line.starts_with('[') {
            if let Some((_, value)) = pieces.last_mut() {
                value.push(line.trim().to_string());
            }
            continue;
        }
        let split = match line.split_once('=') {
            Some((name, value)) if !name.contains(':') => Some((name, value)),
            _ => line.split_once(':'),
        };
        if let Some((name, value)) = split {
            let value = value.trim();
            pieces.push((
                name.trim().to_string(),
                if value.is_empty() {
                    Vec::new()
                } else {
                    vec![value.to_string()]
                },
            ));
        }
    }
    found.then(|| {
        pieces
            .into_iter()
            .map(|(key, lines)| (key, Value::Text(lines.join("\n"))))
            .collect()
    })
}
