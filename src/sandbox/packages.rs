//! The `node_modules` of a Node project in the copy: real folders that hold links.
//!
//! The packages are used from where they are, since there can be 100,000 files of them. Only
//! their names are read here, and whether they have a `node_modules` of their own. The
//! folders around them are made anew, because tools write there: Vite keeps
//! `node_modules/.vite`, and through one link for the whole folder that would end up in the
//! user's project.
//!
//! Nothing here may lead to the part of the project that is copied. A test could change the
//! original through it, and an import would load the file without the mutants. So each entry
//! is judged by its real place, after all links on the way:
//!
//! | Real place | In the copy |
//! |---|---|
//! | copied, such as a package of the workspace | a link to that place in the copy |
//! | in a `node_modules` that the copy has too | the same |
//! | leads to the copied part further down | a real folder, with its entries judged again |
//! | anywhere else | a link to that place |

use super::remove::c_string;
use super::restore::{Holds, Node, Stamp};
use super::{Copier, copy_file, in_modules, relative_to, resolve_loose};
use crate::project::SetupError;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

pub(super) const MODULES: &str = "node_modules";

/// Where pnpm and others keep the packages that the entries of `node_modules` link to. The
/// copy has no store: its links lead to the packages in the original one.
const STORES: [&str; 4] = [".pnpm", ".store", ".bun", ".deno"];

/// The one hidden folder in `node_modules` that holds code and is no store. Any other is
/// taken for a cache and left out: tools make those again, and through a link they would
/// write into the project.
const GENERATED: &str = ".prisma";

/// Whether `rel`, a place in a Node project, is the store of a package manager. It can hold
/// far more than the project uses, and `node_modules` has what it does use.
pub(super) fn is_store(rel: &Path) -> bool {
    rel.ends_with(".pnpm-store") || rel.ends_with(".yarn/cache")
}

/// What a folder is, which says what its entries are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `node_modules`.
    Modules,
    /// `@scope` or `.bin` in a `node_modules`.
    Group,
    /// One of `STORES`. Its entries hold a `node_modules`, as packages can.
    Store,
    /// A package, or any other folder.
    Package,
}

impl Kind {
    fn of_entry(self, name: &OsStr) -> Kind {
        let is_modules = name == MODULES;
        match self {
            Kind::Modules if name == ".bin" || name.as_bytes().starts_with(b"@") => Kind::Group,
            Kind::Modules if STORES.iter().any(|store| name == *store) => Kind::Store,
            Kind::Store | Kind::Package if is_modules => Kind::Modules,
            _ => Kind::Package,
        }
    }

    /// By its place alone.
    fn of(folder: &Path) -> Kind {
        let name = |path: &Path| path.file_name().unwrap_or_default().to_os_string();
        if name(folder) == MODULES {
            return Kind::Modules;
        }
        match folder.parent() {
            Some(parent) if name(parent) == MODULES => Kind::Modules.of_entry(&name(folder)),
            _ => Kind::Package,
        }
    }
}

/// Whether `rel` is in a store in a `node_modules`, or is one.
fn in_store(rel: &Path) -> bool {
    rel.ancestors().any(|place| Kind::of(place) == Kind::Store)
}

/// Whether Node could load the folder by its name. Without any of these files it is no
/// package but something that a tool keeps there, such as a cache.
fn can_be_loaded(folder: &Path) -> bool {
    const FILES: [&str; 6] = [
        "package.json",
        "index.js",
        "index.d.ts",
        "index.cjs",
        "index.json",
        "index.node",
    ];
    let absent = |name: &str| {
        let found = fs::metadata(folder.join(name));
        found.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    !FILES.iter().all(|name| absent(name))
}

impl Copier<'_> {
    /// Whether the link at `src`, outside any `node_modules`, leads into a store, which the
    /// copy does not have.
    pub(super) fn leads_to_store(&self, src: &Path) -> bool {
        let real = resolve_loose(src);
        real.is_some_and(|real| relative_to(&real, self.copy_root).is_some_and(|r| in_store(&r)))
    }

    /// Makes the `node_modules` at `src` in the copy, or the link at `src` to a package.
    /// `None` when there is nothing to make.
    pub(super) fn copy_modules(&self, src: &Path, dst: &Path) -> Result<Option<Node>, SetupError> {
        self.entry(Kind::Package, src, dst)
    }

    /// The entry at `src` of a folder of the kind `parent`.
    fn entry(&self, parent: Kind, src: &Path, dst: &Path) -> Result<Option<Node>, SetupError> {
        let name = src.file_name().unwrap_or_default();
        let kind = parent.of_entry(name);
        let is_group = matches!(kind, Kind::Modules | Kind::Group);
        let meta = fs::symlink_metadata(src).map_err(|e| self.failed(src, e))?;
        let hidden = parent == Kind::Modules && name.as_bytes().starts_with(b".");
        if hidden && !meta.is_file() && !is_group && name != GENERATED {
            return Ok(None);
        }
        let real = if meta.is_symlink() {
            // A link in a loop leads nowhere.
            let Some(real) = resolve_loose(src) else {
                return Ok(None);
            };
            real
        } else {
            src.to_path_buf()
        };
        // The folder that this very entry stands for, and not another one it leads to.
        let own = !meta.is_symlink()
            && relative_to(&real, self.copy_root).is_some_and(|r| self.dest_root.join(r) == dst);
        if meta.is_file() && matches!(parent, Kind::Modules | Kind::Group) {
            if own {
                // Such as the notes of the package manager, and the scripts that pnpm makes
                // in `.bin`, which look for their package from their real place.
                return copy_file(src, dst, &self.written).map_err(|e| self.failed(src, e));
            }
            if hidden {
                return Ok(None);
            }
        }
        let is_dir = fs::metadata(&real).is_ok_and(|m| m.is_dir());
        if is_group && !is_dir && !meta.is_file() {
            return Ok(None);
        }
        if !own && let Some(place) = self.in_copy(&real, is_group) {
            return self.link(&place, dst).map(Some);
        }
        if !is_dir {
            return self.link(&real, dst).map(Some);
        }
        if is_group {
            return self.folder(kind, &real, dst);
        }
        if own && !hidden && parent != Kind::Package && !can_be_loaded(&real) {
            return Ok(None);
        }
        let kind = Kind::of(&real);
        if self.copy_root.starts_with(&real) || self.leads_back(kind, &real) {
            return self.folder(kind, &real, dst);
        }
        self.link(&real, dst).map(Some)
    }

    fn link(&self, target: &Path, dst: &Path) -> Result<Node, SetupError> {
        let stamp = symlink(target, dst)
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(dst, e))?;
        let holds = Holds::Link(c_string(target.as_os_str()));
        Ok(Node { stamp, holds })
    }

    /// A real folder for the one at `src`, with its entries judged one by one.
    fn folder(&self, kind: Kind, src: &Path, dst: &Path) -> Result<Option<Node>, SetupError> {
        // Packages can lead to each other in a circle, so each folder is made once.
        let earlier = {
            let made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
            made.get(src).cloned()
        };
        if let Some(earlier) = earlier.filter(|_| self.in_copy(src, false).as_deref() != Some(dst))
        {
            return self.link(&earlier, dst).map(Some);
        }
        let meta = fs::metadata(src).map_err(|e| self.failed(src, e))?;
        let entries = match fs::read_dir(src) {
            Ok(entries) => entries,
            // A folder around the project that this user may not list.
            Err(_) if self.copy_root.starts_with(src) => return Ok(None),
            Err(e) => return Err(self.failed(src, e)),
        };
        self.made
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(src.to_path_buf(), dst.to_path_buf());
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dst)
            .map_err(|e| self.failed(dst, e))?;
        let mut children = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|e| self.failed(src, e))?;
            let name = entry.file_name();
            let node = self.entry(kind, &entry.path(), &dst.join(&name))?;
            children.extend(node.map(|node| (c_string(&name), node)));
        }
        let mode = fs::Permissions::from_mode(meta.mode() & 0o777);
        let stamp = fs::set_permissions(dst, mode)
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(dst, e))?;
        let holds = Holds::Folder(children);
        Ok(Some(Node { stamp, holds }))
    }

    /// The place in the copy of something real in the project: what is copied, and what is
    /// in a `node_modules`, since the copy has those as well. `None` for what it does not
    /// have. A `group` has to lead to a real folder of the copy, where tools can write, and
    /// in the middle of a `node_modules` there may only be a link to a package.
    fn in_copy(&self, real: &Path, group: bool) -> Option<PathBuf> {
        let rel = relative_to(real, self.copy_root)?;
        if self.in_virtual_environment(&rel) || real.starts_with(self.sandboxes) {
            return None;
        }
        let in_the_middle = || rel.parent().is_some_and(in_modules);
        if in_store(&rel) || (group && in_the_middle()) {
            return None;
        }
        Some(if rel.as_os_str().is_empty() {
            self.dest_root.to_path_buf()
        } else {
            self.dest_root.join(rel)
        })
    }

    /// Whether a path that goes on from the folder `start` through the `node_modules` below
    /// it reaches the part of the project that is copied, or a folder around it. A package
    /// without a `node_modules` costs one look.
    fn leads_back(&self, kind: Kind, start: &Path) -> bool {
        let mut seen = HashSet::new();
        let mut pending = vec![(kind, start.to_path_buf())];
        while let Some((kind, folder)) = pending.pop() {
            if !seen.insert((kind as u8, folder.clone())) {
                continue;
            }
            let found: Vec<PathBuf> = if kind == Kind::Package {
                vec![folder.join(MODULES)]
            } else {
                let entries = fs::read_dir(&folder).into_iter().flatten().flatten();
                entries.map(|entry| entry.path()).collect()
            };
            for path in found {
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                let mut kind = kind.of_entry(path.file_name().unwrap_or_default());
                let mut real = path;
                if meta.is_symlink() {
                    let Some(there) = resolve_loose(&real) else {
                        continue;
                    };
                    real = there;
                    let rel = relative_to(&real, self.copy_root);
                    let copied = rel.is_some_and(|rel| !self.is_environment(&rel));
                    if copied || self.copy_root.starts_with(&real) {
                        return true;
                    }
                    if kind == Kind::Package {
                        kind = Kind::of(&real);
                    }
                } else if !meta.is_dir() {
                    continue;
                }
                pending.push((kind, real));
            }
        }
        false
    }
}
