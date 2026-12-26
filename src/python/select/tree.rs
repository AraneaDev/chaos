//! The Python files of the project, found with the same rules as the sandbox copy.

use crate::select::Files;
use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};

pub(super) struct Tree {
    /// A folder without `__init__.py` is in here too: it is a namespace package.
    all: Files,
    /// A dotted name to the files it can be, wherever they are in the project: `shop.cart`
    /// is `src/shop/cart.py`, `x/shop/cart.py`, and so on.
    fits: HashMap<String, Vec<usize>>,
    /// The modules directly in a folder: its files, and the `__init__.py` of its folders.
    members: HashMap<PathBuf, Vec<usize>>,
}

impl Deref for Tree {
    type Target = Files;

    fn deref(&self) -> &Files {
        &self.all
    }
}

impl Tree {
    /// See `Files::walk`.
    pub(super) fn walk(copy_root: &Path, exclude: &[String], always: &Path) -> Tree {
        let is_python = |path: &Path| path.extension().is_some_and(|ext| ext == "py");
        let all = Files::walk(copy_root, exclude, always, |_| true, is_python);
        let (fits, members) = names_of(&all.files, copy_root);
        Tree { all, fits, members }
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
