//! The config files of cargo around a project.

use super::toolchain::{Homes, Source};
use super::{Workspace, real};
use crate::project::Project;
use crate::sandbox::own_places;
use crate::typescript::runner::{can_run, without_dots};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// `None` for a file that is not there or cannot be read. Cargo tells about it when it matters.
pub(super) fn read_toml(file: &Path) -> Option<Table> {
    // Not something that waits for a writer.
    let text = file.is_file().then(|| fs::read_to_string(file).ok())??;
    text.parse().ok()
}

/// The config files that cargo reads when it starts in a folder, the one that counts most first: the
/// nearest, then what it includes, then the next. What two of them say about one key is not joined.
/// The path of an included one is as it was written, with its `..`.
pub(crate) struct Configs(Vec<(PathBuf, Table)>);

impl Configs {
    pub fn around(folder: &Path, cargo_home: Option<&Path>) -> Configs {
        let mut files: Vec<PathBuf> = folder.ancestors().filter_map(config_in).collect();
        if let Some(file) = cargo_home.and_then(config_of)
            && !files.contains(&file)
        {
            files.push(file);
        }
        Configs::of(files)
    }

    /// All that cargo reads when it starts on the copy: what it reads in the project, and what is
    /// only above the copy.
    pub fn of_audit(workspace: &Workspace) -> Configs {
        let cargo_home = Homes::of_this_process().of_cargo();
        let mut configs = Configs::around(&workspace.folder, cargo_home.as_deref());
        let more = Configs::of(workspace.configs_above_cache.clone());
        configs.0.extend(more.0);
        configs
    }

    fn of(files: Vec<PathBuf>) -> Configs {
        let mut configs = Configs(vec![]);
        let mut seen = BTreeSet::new();
        for file in files {
            configs.read(file, &mut seen);
        }
        configs
    }

    /// Reads a file and what it includes. Of those the last one counts most. A file that was read
    /// before has nothing to add, also when it includes itself, which cargo refuses.
    fn read(&mut self, file: PathBuf, seen: &mut BTreeSet<PathBuf>) {
        if !seen.insert(without_dots(&file)) {
            return;
        }
        let Some(table) = read_toml(&file) else {
            return;
        };
        let included = included(&file, &table);
        self.0.push((file, table));
        for file in included.into_iter().rev() {
            self.read(file, seen);
        }
    }

    /// See `Workspace::includes_outside`.
    pub fn includes_outside(&self, top: &Path) -> Vec<(PathBuf, PathBuf)> {
        let files = self
            .0
            .iter()
            .map(|(file, table)| (without_dots(file), table));
        let inside = files.filter(|(file, _)| file.starts_with(top));
        let pairs = inside.flat_map(|(file, table)| {
            let included = included(&file, table).into_iter();
            included.map(move |other| (file.clone(), without_dots(&other)))
        });
        pairs
            .filter(|(_, other)| !other.starts_with(top) && other.is_file())
            .collect()
    }

    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(|(file, _)| file.as_path())
    }

    /// A folder outside `top` from which one of them takes packages, with `paths`, `[patch]` or a
    /// `[source]` that is a folder, and that file.
    pub fn package_outside(&self, top: &Path) -> Option<(&Path, PathBuf)> {
        self.0.iter().find_map(|(file, table)| {
            let from = base_of(file);
            let paths = table.get("paths").and_then(Value::as_array);
            let paths = paths.into_iter().flatten().filter_map(Value::as_str);
            let patches = table.get("patch").and_then(Value::as_table);
            let patches = patches.into_iter().flat_map(Table::values);
            let patches = patches.filter_map(Value::as_table).flat_map(Table::values);
            let patches = patches.filter_map(|patch| patch.get("path")?.as_str());
            let sources = table.get("source").and_then(Value::as_table);
            let sources = sources.into_iter().flat_map(Table::values);
            let sources = sources.flat_map(|source| {
                let folders = ["directory", "local-registry"].map(|key| source.get(key));
                folders.into_iter().flatten().filter_map(Value::as_str)
            });
            let all = paths.chain(patches).chain(sources);
            let mut folders = all.map(|path| from.join(path));
            let outside = folders.find(|folder| !real(&without_dots(folder)).starts_with(top))?;
            Some((file.as_path(), without_dots(&outside)))
        })
    }

    /// The files that they name in a `runner` or a `linker`, for any target. An argument counts from
    /// `folder`, where the tests start.
    pub fn programs(&self, folder: &Path) -> Vec<PathBuf> {
        let targets = self.0.iter().flat_map(|(file, table)| {
            let targets = table.get("target").and_then(Value::as_table);
            let targets = targets.into_iter().flat_map(Table::values);
            targets.map(move |target| (base_of(file), target))
        });
        let files = targets.flat_map(|(base, target)| {
            let linker = target.get("linker").and_then(Value::as_str);
            let linker = linker.map(|linker| files_of(&[linker], base, folder));
            let runner = target.get("runner").map(|runner| {
                let words: Vec<&str> = match runner {
                    Value::String(line) => line.split_whitespace().collect(),
                    Value::Array(words) => words.iter().filter_map(Value::as_str).collect(),
                    _ => vec![],
                };
                files_of(&words, base, folder)
            });
            linker.into_iter().chain(runner).flatten()
        });
        files.collect()
    }

    /// Whether a runner for this triple is written as one text, and not as a list. Cargo stops when
    /// another one for the same triple has the other form.
    pub fn has_text_runner(&self, triple: &str) -> bool {
        self.0.iter().any(|(_, table)| {
            let targets = table.get("target").and_then(|targets| targets.get(triple));
            targets.is_some_and(|target| target.get("runner").is_some_and(Value::is_str))
        })
    }

    /// Whether one of them says how many jobs a build has.
    pub fn sets_jobs(&self) -> bool {
        let mut builds = self.0.iter().filter_map(|(_, table)| table.get("build"));
        builds.any(|build| build.get("jobs").is_some())
    }

    /// A text below `[build]`, from the nearest file that has it, with that file.
    pub fn build(&self, key: &str) -> Option<(&Path, &str)> {
        self.0.iter().find_map(|(file, table)| {
            let value = table.get("build")?.get(key)?.as_str()?;
            Some((file.as_path(), value))
        })
    }
}

/// What a relative path in a config file counts from: the folder that `.cargo` is in.
fn base_of(file: &Path) -> &Path {
    file.parent().and_then(Path::parent).unwrap_or(file)
}

/// The files in a command: the program, from `base` or the search path as cargo finds it, and each
/// argument that names one, also after a `=`.
fn files_of(words: &[&str], base: &Path, folder: &Path) -> Vec<PathBuf> {
    let Some((program, arguments)) = words.split_first() else {
        return vec![];
    };
    let program = if program.contains('/') {
        Some(base.join(program))
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut places = std::env::split_paths(&path).map(|place| folder.join(place).join(program));
        places.find(|file| can_run(file))
    };
    let arguments = arguments.iter().flat_map(|argument| {
        let value = argument.split_once('=').map(|(_, value)| value);
        [Some(*argument), value].into_iter().flatten()
    });
    let arguments = arguments.map(|argument| folder.join(argument));
    let files = program.into_iter().chain(arguments);
    files.filter(|file| file.is_file()).collect()
}

/// As `Configs::programs`, from the environment variables of cargo.
pub(crate) fn programs_of_variables(
    variables: impl Iterator<Item = (OsString, OsString)>,
    folder: &Path,
) -> Vec<PathBuf> {
    let files = variables.flat_map(|(name, value)| {
        let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
            return vec![];
        };
        let words: Vec<&str> = match name.strip_prefix("CARGO_TARGET_") {
            Some(rest) if rest.ends_with("_RUNNER") => value.split_whitespace().collect(),
            Some(rest) if rest.ends_with("_LINKER") => vec![value],
            _ => vec![],
        };
        files_of(&words, folder, folder)
    });
    files.collect()
}

/// The files that `include` names, from the folder of the file that has it: a list of paths, or of
/// tables with a `path`. Cargo itself complains about one that is not there and not `optional`.
fn included(file: &Path, table: &Table) -> Vec<PathBuf> {
    let entries = table.get("include").and_then(Value::as_array);
    let paths = entries.into_iter().flatten().filter_map(|entry| {
        let path = entry.as_str().or_else(|| entry.get("path")?.as_str())?;
        Some(file.parent()?.join(path))
    });
    paths.collect()
}

pub(crate) fn config_in(folder: &Path) -> Option<PathBuf> {
    config_of(&folder.join(".cargo"))
}

/// Of the two names cargo takes the old one when both are there.
fn config_of(folder: &Path) -> Option<PathBuf> {
    let mut files = ["config", "config.toml"]
        .map(|name| folder.join(name))
        .into_iter();
    files.find(|file| file.is_file())
}

/// See `Workspace::configs_above_cache`.
pub(super) fn configs_above_cache(project: &Project, source: &Source) -> Vec<PathBuf> {
    let Some(cache) = &source.cache else {
        return vec![];
    };
    let of_cargo = source.home.of_cargo().and_then(|home| config_of(&home));
    let own = real(&project.root);
    let own = own.ancestors().filter_map(config_in).chain(of_cargo);
    let own: Vec<PathBuf> = own.map(|file| real(&file)).collect();
    let above = own_places(cache).0;
    let above = above.ancestors().filter_map(config_in);
    above.filter(|file| !own.contains(&real(file))).collect()
}

/// Leaves out what cargo reads already with the file before it, the nearest first: cargo 1.100
/// refuses a file that is read twice. One that a file further on includes stays, and so does one with
/// another file in between, since the order would change without them. Cargo then says what is wrong.
pub(crate) fn without_included(above: &[PathBuf]) -> Vec<PathBuf> {
    let mut kept: Vec<PathBuf> = vec![];
    for file in above {
        let is_read = kept.last().is_some_and(|before| {
            let read = Configs::of(vec![before.clone()]);
            read.files().any(|other| real(other) == real(file))
        });
        if !is_read {
            kept.push(file.clone());
        }
    }
    kept
}

/// See `Workspace::configs_above`. Those that cargo also finds from the copy are left out.
pub(super) fn configs_above(project: &Project, source: &Source) -> Vec<PathBuf> {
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
