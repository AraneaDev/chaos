//! The config files of cargo around a project.

use super::real;
use super::toolchain::{Homes, Source};
use crate::project::Project;
use crate::typescript::runner::without_dots;
use std::collections::BTreeSet;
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
/// The path of an included one is as it was written, with its `..`: cargo counts folders in that.
pub(super) struct Configs(Vec<(PathBuf, Table)>);

impl Configs {
    pub fn around(folder: &Path, cargo_home: Option<&Path>) -> Configs {
        let mut files: Vec<PathBuf> = folder.ancestors().filter_map(config_in).collect();
        if let Some(file) = cargo_home.and_then(config_of)
            && !files.contains(&file)
        {
            files.push(file);
        }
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

    /// A text below `[build]`, from the nearest file that has it, with that file.
    pub fn build(&self, key: &str) -> Option<(&Path, &str)> {
        self.0.iter().find_map(|(file, table)| {
            let value = table.get("build")?.get(key)?.as_str()?;
            Some((file.as_path(), value))
        })
    }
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

/// The folder that `build.target-dir` names, for the copy to leave out. Cargo marks the one that it
/// makes itself, so this is for one that was there before. `None` when the audited file or its
/// package is in it.
pub(crate) fn target_folder(project: &Project) -> Option<PathBuf> {
    let cargo_home = Homes::of_this_process().of_cargo();
    let configs = Configs::around(&project.root, cargo_home.as_deref());
    let (file, set) = configs.build("target-dir")?;
    // Beside the folder of the file, which usually is `.cargo`.
    let base = file.parent()?.parent()?;
    let folder = real(&without_dots(&base.join(set)));
    let holds_source = project.root.starts_with(&folder) || project.file.starts_with(&folder);
    (!holds_source).then_some(folder)
}
