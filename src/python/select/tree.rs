//! The Python files of the project, found with the same rules as the sandbox copy.

use super::pattern::{glob_match, is_magic};
use crate::sandbox::Rules;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(super) struct Tree {
    /// Sorted, so every later step is stable.
    pub files: Vec<PathBuf>,
    pub index: HashMap<PathBuf, usize>,
    /// Every folder that was entered, with or without `__init__.py`: a folder without one
    /// is a namespace package.
    pub dirs: HashSet<PathBuf>,
}

/// What an entry of `tests` or `testpaths` names.
pub(super) enum Found {
    File(usize),
    Dir(PathBuf),
}

impl Tree {
    /// Reads `root` and everything below it, never following a link to a folder. `copy_root`
    /// is where the sandbox starts, which is what `exclude` entries are relative to.
    /// `always` is added even when the rules would leave it out.
    pub(super) fn walk(copy_root: &Path, root: &Path, exclude: &[String], always: &Path) -> Tree {
        let rules = Rules::new(exclude);
        let mut files = Vec::new();
        let mut dirs = HashSet::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            dirs.insert(dir.clone());
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let rel = path.strip_prefix(copy_root).unwrap_or(&path);
                if rules.skips(rel, &path, kind.is_dir()) {
                    continue;
                }
                if kind.is_dir() {
                    pending.push(path);
                } else if is_python(&path) && is_project_file(&path, kind.is_symlink(), copy_root) {
                    files.push(path);
                }
            }
        }
        if !files.iter().any(|f| f == always) {
            files.push(always.to_path_buf());
        }
        files.sort();
        let index = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.clone(), i))
            .collect();
        Tree { files, index, dirs }
    }

    /// The files and folders an entry of `tests` or `testpaths` names, relative to `root`.
    /// A part after `::` is a test inside the file, and left out.
    pub(super) fn find(&self, root: &Path, entry: &str) -> Vec<Found> {
        let entry = entry.split("::").next().unwrap_or(entry);
        let parts: Vec<&str> = entry
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.is_empty() {
            return vec![Found::Dir(root.to_path_buf())];
        }
        if !is_magic(entry) {
            let path = parts
                .iter()
                .fold(root.to_path_buf(), |p, part| p.join(part));
            return if let Some(&i) = self.index.get(&path) {
                vec![Found::File(i)]
            } else if self.dirs.contains(&path) {
                vec![Found::Dir(path)]
            } else {
                Vec::new()
            };
        }
        let mut found = Vec::new();
        let relative = |path: &Path| -> Option<Vec<String>> {
            let rel = path.strip_prefix(root).ok()?;
            Some(
                rel.iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
            )
        };
        let matches = |path: &Path| {
            relative(path).is_some_and(|rel| {
                let rel: Vec<&str> = rel.iter().map(String::as_str).collect();
                glob_match(&parts, &rel)
            })
        };
        for (i, file) in self.files.iter().enumerate() {
            if matches(file) {
                found.push(Found::File(i));
            }
        }
        let mut dirs: Vec<&PathBuf> = self.dirs.iter().filter(|d| matches(d)).collect();
        dirs.sort();
        found.extend(dirs.into_iter().map(|d| Found::Dir(d.clone())));
        found
    }
}

fn is_python(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "py")
}

/// A link to a file is followed only when the file is in the copy: a link out of it is not
/// a part of the project.
fn is_project_file(path: &Path, is_link: bool, copy_root: &Path) -> bool {
    if !is_link {
        return true;
    }
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
        && path
            .canonicalize()
            .is_ok_and(|real| real.starts_with(copy_root))
}
