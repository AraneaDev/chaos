//! The Python files of the project, found with the same rules as the sandbox copy.

use super::pattern::{glob_match, is_magic};
use crate::project::git::Kept;
use crate::sandbox::Rules;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct Tree {
    /// Sorted, so every later step is stable. Links to files are in here as files of their
    /// own, see `links`.
    pub files: Vec<PathBuf>,
    pub index: HashMap<PathBuf, usize>,
    /// Every folder that was entered, with or without `__init__.py`: a folder without one
    /// is a namespace package.
    pub dirs: HashSet<PathBuf>,
    /// Links to a file that is in the tree, as (the link, its target). They are the same
    /// file as the target.
    pub links: Vec<(usize, usize)>,
    /// A dotted name to the files it can be, wherever they are in the project: `shop.cart`
    /// is `src/shop/cart.py`, `x/shop/cart.py`, and so on.
    fits: HashMap<String, Vec<usize>>,
    /// The modules directly in a folder: its files, and the `__init__.py` of its folders.
    members: HashMap<PathBuf, Vec<usize>>,
}

/// What an entry of `tests` or `testpaths` names.
pub(super) enum Found {
    /// A file that the entry names exactly.
    File(usize),
    /// A file that a pattern in the entry matched.
    Matched(usize),
    Dir(PathBuf),
}

impl Tree {
    /// Reads `copy_root` and everything below it, never following a link to a folder.
    /// `exclude` entries are relative to it. `always` is added even when the rules would
    /// leave it out.
    pub(super) fn walk(
        copy_root: &Path,
        exclude: &[String],
        kept: Option<Arc<Kept>>,
        always: &Path,
    ) -> Tree {
        let rules = Rules::new(exclude, kept);
        let mut files = Vec::new();
        let mut dirs = HashSet::new();
        let mut links = Vec::new();
        let mut pending = vec![copy_root.to_path_buf()];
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
                } else if path.extension().is_some_and(|ext| ext == "py") {
                    if !kind.is_symlink() {
                        files.push(path);
                    } else if let Some(real) = project_link_target(&path, copy_root) {
                        links.push((path.clone(), real));
                        files.push(path);
                    }
                }
            }
        }
        if !files.iter().any(|f| f == always) {
            files.push(always.to_path_buf());
        }
        files.sort();
        let index: HashMap<PathBuf, usize> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.clone(), i))
            .collect();
        let links = links
            .into_iter()
            .filter_map(|(link, real)| Some((index[&link], *index.get(&real)?)))
            .collect();
        let (fits, members) = names_of(&files, copy_root);
        Tree {
            files,
            index,
            dirs,
            links,
            fits,
            members,
        }
    }

    /// The `__init__.py` files that are loaded before a file: those of the packages around it.
    pub(super) fn package_inits(&self, file: usize) -> Vec<usize> {
        let mut inits = Vec::new();
        let mut dir = self.files[file].parent();
        while let Some(d) = dir {
            match self.index.get(&d.join("__init__.py")) {
                Some(&init) => inits.push(init),
                None => break,
            }
            dir = d.parent();
        }
        inits.retain(|&i| i != file);
        inits
    }

    /// The files that a dotted name can be, in any folder of the project.
    pub(super) fn fits(&self, name: &str) -> &[usize] {
        self.fits.get(name).map_or(&[], Vec::as_slice)
    }

    /// The modules directly in a package folder.
    pub(super) fn members(&self, dir: &Path) -> &[usize] {
        self.members.get(dir).map_or(&[], Vec::as_slice)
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
        let matches = |path: &Path| {
            path.strip_prefix(root).is_ok_and(|rel| {
                let rel: Vec<String> = rel
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let rel: Vec<&str> = rel.iter().map(String::as_str).collect();
                glob_match(&parts, &rel)
            })
        };
        let mut found: Vec<Found> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| matches(file))
            .map(|(i, _)| Found::Matched(i))
            .collect();
        let mut dirs: Vec<&PathBuf> = self.dirs.iter().filter(|d| matches(d)).collect();
        dirs.sort();
        found.extend(dirs.into_iter().map(|d| Found::Dir(d.clone())));
        found
    }
}

/// Where a link to a file leads, when that is a file in the copy: a link out of it is not
/// a part of the project.
fn project_link_target(path: &Path, copy_root: &Path) -> Option<PathBuf> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let real = path.canonicalize().ok()?;
    real.starts_with(copy_root).then_some(real)
}

/// The dotted names of the files, and the modules each folder holds.
#[allow(clippy::type_complexity)]
fn names_of(
    files: &[PathBuf],
    copy_root: &Path,
) -> (HashMap<String, Vec<usize>>, HashMap<PathBuf, Vec<usize>>) {
    let mut fits: HashMap<String, Vec<usize>> = HashMap::new();
    let mut members: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        let is_init = file.file_name().is_some_and(|n| n == "__init__.py");
        let folder = file.parent().and_then(Path::parent);
        match (is_init, file.parent(), folder) {
            (true, _, Some(grand)) => members.entry(grand.to_path_buf()).or_default().push(i),
            (false, Some(dir), _) => members.entry(dir.to_path_buf()).or_default().push(i),
            _ => {}
        }
        let Ok(rel) = file.strip_prefix(copy_root) else {
            continue;
        };
        let mut parts: Vec<String> = rel
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if let Some(last) = parts.pop()
            && !is_init
        {
            parts.push(last.trim_end_matches(".py").to_string());
        }
        // The longest tail of the path that is made of names Python can import.
        let mut name = String::new();
        for part in parts.iter().rev() {
            if part.is_empty() || !part.chars().all(|c| c.is_alphanumeric() || c == '_') {
                break;
            }
            name = if name.is_empty() {
                part.clone()
            } else {
                format!("{part}.{name}")
            };
            fits.entry(name.clone()).or_default().push(i);
        }
    }
    (fits, members)
}
