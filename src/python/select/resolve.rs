//! Turns the references of a file into the project files it loads. Looks only at the list
//! of files from the walk, never at the disk.

use super::imports::Ref;
use super::tree::Tree;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(super) struct Resolver<'a> {
    pub tree: &'a Tree,
    pub root: &'a Path,
    pub pythonpath: &'a [PathBuf],
    /// Script name to the module of its entry point, from `pyproject.toml`.
    pub scripts: &'a HashMap<String, String>,
}

/// What a dotted name stands for: files that are loaded, and folders that can hold more
/// modules (for `from a import b`, where `b` may be one).
#[derive(Default)]
struct Hit {
    files: Vec<usize>,
    dirs: Vec<PathBuf>,
}

impl Resolver<'_> {
    /// The files that `file` loads. Sorted, without doubles, and without `file` itself.
    pub(super) fn loads(&self, file: usize, refs: &[Ref]) -> Vec<usize> {
        let path = &self.tree.files[file];
        let roots = self.search_roots(path);
        let mut out = Vec::new();
        // Loading a file first loads the `__init__.py` of each package around it.
        let mut dir = path.parent();
        while let Some(d) = dir {
            match self.tree.index.get(&d.join("__init__.py")) {
                Some(&init) => out.push(init),
                None => break,
            }
            dir = d.parent();
        }
        for reference in refs {
            match reference {
                Ref::Import {
                    level: 0,
                    module,
                    names,
                } => self.absolute(&roots, module, names, &mut out),
                Ref::Import {
                    level,
                    module,
                    names,
                } => self.relative(path, *level, module, names, &mut out),
                Ref::Dotted { text, top } => self.dotted(&roots, text, *top, &mut out),
                Ref::Script(name) => {
                    if let Some(entry) = self.scripts.get(name) {
                        let module = entry.split(':').next().unwrap_or(entry);
                        self.absolute(&roots, module, &[], &mut out);
                    }
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out.retain(|&f| f != file);
        out
    }

    /// Where Python looks for a module name in a file: the folder above its package (the
    /// folder pytest puts on the path), the project root, `src`, and `pythonpath`.
    fn search_roots(&self, file: &Path) -> Vec<PathBuf> {
        let mut base = file.parent();
        while let Some(dir) = base {
            if !self.tree.index.contains_key(&dir.join("__init__.py")) {
                break;
            }
            base = dir.parent();
        }
        let mut roots: Vec<PathBuf> = base.map(Path::to_path_buf).into_iter().collect();
        for root in [self.root.to_path_buf(), self.root.join("src")]
            .into_iter()
            .chain(self.pythonpath.iter().cloned())
        {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        roots
    }

    fn absolute(&self, roots: &[PathBuf], module: &str, names: &[String], out: &mut Vec<usize>) {
        let Some(parts) = split(module) else { return };
        for root in roots {
            let hit = self.walk(root, &parts);
            self.with_names(hit, names, out);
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
            }
        } else {
            match split(module) {
                Some(parts) => self.walk(base, &parts),
                None => return,
            }
        };
        self.with_names(hit, names, out);
    }

    /// `from a import b`: the package `a`, and `b` too where it is a module.
    fn with_names(&self, hit: Hit, names: &[String], out: &mut Vec<usize>) {
        out.extend(&hit.files);
        for dir in &hit.dirs {
            for name in names {
                if !name.is_empty() && !name.contains('.') {
                    let child = self.walk(dir, &[name.as_str()]);
                    out.extend(&child.files);
                }
            }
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
            self.absolute(roots, name, &[], out);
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
                }
                if is_dir {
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

/// The parts of a dotted name, `None` when one is empty or has a path separator in it.
fn split(module: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = module.split('.').collect();
    parts
        .iter()
        .all(|p| !p.is_empty() && !p.contains(['/', '\\']))
        .then_some(parts)
}
