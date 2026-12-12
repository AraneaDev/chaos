//! Turns the references of a file into the project files it loads. Looks only at the list
//! of files from the walk, never at the disk.

use super::imports::{All, Ref};
use super::tree::Tree;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

pub(super) struct Resolver<'a> {
    pub tree: &'a Tree,
    pub root: &'a Path,
    pub pythonpath: &'a [PathBuf],
    /// Script name to the module of its entry point, from `pyproject.toml`.
    pub scripts: &'a HashMap<String, String>,
    /// `__all__` of every file, by index.
    pub all: &'a [All],
}

/// What a dotted name stands for: files that are loaded, and folders that can hold more
/// modules (for `from a import b`, where `b` may be one).
#[derive(Default)]
struct Hit {
    files: Vec<usize>,
    dirs: Vec<PathBuf>,
    /// The last part is a module file or the `__init__.py` of a package. A folder of that
    /// name without one is a namespace folder, which proves little.
    solid: bool,
}

impl Resolver<'_> {
    /// The files that `file` loads. Sorted, without doubles, and without `file` itself.
    pub(super) fn loads(&self, file: usize, refs: &[Ref]) -> Vec<usize> {
        let path = &self.tree.files[file];
        let roots = self.search_roots(path);
        let mut out = Vec::new();
        for reference in refs {
            match reference {
                Ref::Import {
                    level: 0,
                    module,
                    names,
                } => self.absolute(&roots, module, names, false, &mut out),
                Ref::Import {
                    level,
                    module,
                    names,
                } => self.relative(path, *level, module, names, &mut out),
                Ref::Dotted { text, top } => self.dotted(&roots, text, *top, &mut out),
                Ref::RunModule(text) => self.absolute(&roots, text, &[], true, &mut out),
                Ref::Script(name) => {
                    if let Some(entry) = self.scripts.get(name) {
                        let module = entry.split(':').next().unwrap_or(entry);
                        self.absolute(&roots, module, &[], false, &mut out);
                    }
                }
                Ref::Path(text) => self.path(path, text, &mut out),
                Ref::Below(package) => self.below(&roots, package, &mut out),
                Ref::Own => {
                    if let Some(dir) = path.parent() {
                        out.extend(self.tree.members(dir));
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out.retain(|&f| f != file);
        out
    }

    /// The files that a module name stands for, looked up from the project root. For
    /// plugins, which pytest loads by name.
    pub(super) fn module(&self, name: &str) -> Vec<usize> {
        let mut roots = vec![self.root.to_path_buf(), self.root.join("src")];
        roots.extend(self.pythonpath.iter().cloned());
        let mut out = Vec::new();
        self.absolute(&roots, name, &[], false, &mut out);
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Where Python looks for a module name in a file: the folder above its package (the
    /// folder pytest puts on the path), the same for every `conftest.py` at or above the
    /// file, the project root, `src`, and `pythonpath`.
    fn search_roots(&self, file: &Path) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        let mut add = |root: PathBuf| {
            if !roots.contains(&root) {
                roots.push(root);
            }
        };
        if let Some(base) = self.import_folder(file) {
            add(base);
        }
        for dir in file.ancestors().skip(1) {
            let conftest = dir.join("conftest.py");
            if self.tree.index.contains_key(&conftest)
                && let Some(base) = self.import_folder(&conftest)
            {
                add(base);
            }
        }
        add(self.root.to_path_buf());
        add(self.root.join("src"));
        for path in self.pythonpath {
            add(path.clone());
        }
        roots
    }

    /// The first folder above a file that is not a package.
    fn import_folder(&self, file: &Path) -> Option<PathBuf> {
        let mut base = file.parent();
        while let Some(dir) = base {
            if !self.tree.index.contains_key(&dir.join("__init__.py")) {
                break;
            }
            base = dir.parent();
        }
        base.map(Path::to_path_buf)
    }

    fn absolute(
        &self,
        roots: &[PathBuf],
        module: &str,
        names: &[String],
        run: bool,
        out: &mut Vec<usize>,
    ) {
        let Some(parts) = split(module) else { return };
        let mut solid = false;
        for root in roots {
            let hit = self.walk(root, &parts);
            solid |= hit.solid;
            if run {
                for dir in &hit.dirs {
                    out.extend(self.tree.index.get(&dir.join("__main__.py")));
                }
            }
            self.with_names(hit, names, out);
        }
        if !solid {
            // No file on the path, or only a folder of that name without `__init__.py`, as
            // when a test adds a folder with `sys.path`: every file that fits the name is
            // taken. Too many files cost time, one missed is a wrong answer.
            out.extend(self.tree.fits(module));
            for name in names.iter().filter(|n| n.as_str() != "*") {
                out.extend(self.tree.fits(&format!("{module}.{name}")));
            }
        }
    }

    fn relative(
        &self,
        file: &Path,
        level: u32,
        module: &str,
        names: &[String],
        out: &mut Vec<usize>,
    ) {
        let mut base = file.parent();
        for _ in 1..level {
            base = base.and_then(Path::parent);
        }
        let Some(base) = base else { return };
        let hit = if module.is_empty() {
            Hit {
                files: self
                    .tree
                    .index
                    .get(&base.join("__init__.py"))
                    .copied()
                    .into_iter()
                    .collect(),
                dirs: vec![base.to_path_buf()],
                solid: true,
            }
        } else {
            match split(module) {
                Some(parts) => self.walk(base, &parts),
                None => return,
            }
        };
        self.with_names(hit, names, out);
    }

    /// `from a import b`: the package `a`, and `b` too where it is a module. `*` brings
    /// in what `__all__` of the package lists, or every module in it when that is not a
    /// plain list.
    fn with_names(&self, hit: Hit, names: &[String], out: &mut Vec<usize>) {
        out.extend(&hit.files);
        for dir in &hit.dirs {
            for name in names {
                if name == "*" {
                    self.star(dir, out);
                } else if !name.is_empty() && !name.contains('.') {
                    out.extend(&self.walk(dir, &[name.as_str()]).files);
                }
            }
        }
    }

    fn star(&self, dir: &Path, out: &mut Vec<usize>) {
        let all = self
            .tree
            .index
            .get(&dir.join("__init__.py"))
            .map_or(&All::Missing, |&init| &self.all[init]);
        match all {
            All::Missing => {}
            All::List(names) => {
                for name in names {
                    out.extend(&self.walk(dir, &[name.as_str()]).files);
                }
            }
            All::Unreadable => out.extend(self.tree.members(dir)),
        }
    }

    /// A string: the module it starts with counts, so does the whole string if that is one.
    fn dotted(&self, roots: &[PathBuf], text: &str, top: bool, out: &mut Vec<usize>) {
        let colon = text.contains(':');
        let head = text.split(':').next().unwrap_or(text);
        let mut names: Vec<&str> = head.match_indices('.').map(|(i, _)| &head[..i]).collect();
        if colon || top || head.contains('.') {
            names.push(head);
        }
        for name in names {
            self.absolute(roots, name, &[], false, out);
        }
    }

    /// Every module in the package `package`, in its folders too.
    fn below(&self, roots: &[PathBuf], package: &str, out: &mut Vec<usize>) {
        let Some(parts) = split(package) else { return };
        let mut dirs: Vec<PathBuf> = roots
            .iter()
            .flat_map(|r| self.walk(r, &parts).dirs)
            .collect();
        for &init in self.tree.fits(package) {
            let file = &self.tree.files[init];
            if file.file_name().is_some_and(|n| n == "__init__.py")
                && let Some(dir) = file.parent()
            {
                dirs.push(dir.to_path_buf());
            }
        }
        for dir in dirs {
            out.extend(
                self.tree
                    .files
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.starts_with(&dir))
                    .map(|(i, _)| i),
            );
        }
    }

    /// A string that is a path, taken from the project root or from the folder of the file.
    fn path(&self, file: &Path, text: &str, out: &mut Vec<usize>) {
        let from_file = file.parent().map(|dir| dir.join(text));
        for candidate in [Some(self.root.join(text)), from_file]
            .into_iter()
            .flatten()
        {
            if let Some(&found) = self.tree.index.get(&clean(&candidate)) {
                out.push(found);
            }
        }
    }

    /// Follows `parts` down from `start`. Each folder on the way adds its `__init__.py`. The
    /// last part is a module file, a package, or a folder without `__init__.py`.
    fn walk(&self, start: &Path, parts: &[&str]) -> Hit {
        let mut hit = Hit::default();
        let mut current = start.to_path_buf();
        for (i, part) in parts.iter().enumerate() {
            let dir = current.join(part);
            let is_dir = self.tree.dirs.contains(&dir);
            if is_dir && let Some(&init) = self.tree.index.get(&dir.join("__init__.py")) {
                hit.files.push(init);
            }
            if i + 1 == parts.len() {
                if let Some(&module) = self.tree.index.get(&current.join(format!("{part}.py"))) {
                    hit.files.push(module);
                    hit.solid = true;
                }
                if is_dir {
                    hit.solid |= self.tree.index.contains_key(&dir.join("__init__.py"));
                    hit.dirs.push(dir);
                }
                break;
            }
            if !is_dir {
                // Only a folder can hold the next part. The files found so far stay, as
                // `a/__init__.py` is loaded before Python finds out that `a.b` is missing.
                break;
            }
            current = dir;
        }
        hit
    }
}

/// The path without `.` and `..` parts, which a string from a test may hold.
fn clean(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    clean
}

/// The parts of a dotted name, `None` when one is empty or has a path separator in it.
fn split(module: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = module.split('.').collect();
    parts
        .iter()
        .all(|p| !p.is_empty() && !p.contains(['/', '\\']))
        .then_some(parts)
}
