//! The `vendor` of a PHP project in the copy.
//!
//! Composer installs a package from a folder (a path repository) as a link to that folder. PHP
//! loads code by its real place, so such a link must never lead out of the copy: the original
//! would load, without the mutants, and a test could write to it.
//!
//! | The link leads to | In the copy |
//! |---|---|
//! | a place that is copied | a link to that place in the copy |
//! | a package outside the copy, or left out of it | a real folder with the files of the package |
//! | a place that another path in the copy leads to | a link to that path |
//! | a folder around the project | nothing, unless it is a package |
//! | anywhere else | a link to that place |
//!
//! A package that is copied anyway is not copied again into `vendor`: with two files for the same
//! functions, PHP stops because they are declared twice.

use super::remove::c_string;
use super::restore::{Holds, Node, Stamp};
use super::{Choice, Copied, Copier, copy_file, relative_path, relative_to, resolve_loose};
use crate::project::{SetupError, WideFolders};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

/// Whether Composer has installed packages in this folder, whatever its name.
fn is_vendor(folder: &Path) -> bool {
    folder.join("composer/installed.json").is_file()
}

/// What the copy of a PHP project has in the place of a link.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PhpLink {
    /// The files of the package at this real place.
    Package(PathBuf),
    /// A link to the place in the copy that the link names, given relative to the copy. From
    /// there another link goes on.
    Through(PathBuf),
    /// Nothing: it leads to a folder around the project.
    LeftOut,
    /// What a copied link becomes in any project.
    Other,
}

impl PhpLink {
    /// For the link at `path` in the project at `copy_root`.
    pub(crate) fn of(choice: &Choice, copy_root: &Path, path: &Path) -> PhpLink {
        let Some(real) = resolve_loose(path) else {
            return PhpLink::Other;
        };
        let is_copied = |rel: &Path| {
            !choice.rules.excludes_path(copy_root, rel)
                && !copy_root.join(rel).starts_with(choice.sandboxes)
        };
        let inside = relative_to(&real, copy_root);
        if inside.as_deref().is_some_and(is_copied) {
            return PhpLink::Other;
        }
        let parent = path.parent().unwrap_or(Path::new("/"));
        if let Ok(text) = fs::read_link(path) {
            let named = crate::typescript::runner::without_dots(&parent.join(text));
            if let Some(rel) = relative_to(&named, copy_root)
                && is_copied(&rel)
                && named != path
                && resolve_loose(&named).as_ref() == Some(&real)
            {
                return PhpLink::Through(rel);
            }
        }
        // `vendor/name/package`, or `vendor/name` as a whole.
        let in_vendor = path.ancestors().skip(1).take(2).any(is_vendor);
        if in_vendor && real.is_dir() {
            return PhpLink::Package(real);
        }
        if copy_root.starts_with(&real) && inside.is_none() {
            return PhpLink::LeftOut;
        }
        PhpLink::Other
    }
}

/// Whether the copy of a package has the entry at `path`, `rel` in the copy of the project. Its
/// own `vendor` is not used by the project that it is installed in.
pub(crate) fn package_has(choice: &Choice, path: &Path, rel: &Path, kind: fs::FileType) -> bool {
    choice.of(path, rel, kind) == Copied::Yes && !(kind.is_dir() && is_vendor(path))
}

impl Copier<'_> {
    /// Makes what the copy of a PHP project has for the link at `src`.
    pub(super) fn copy_php_link(
        &self,
        src: &Path,
        dst: &Path,
        rel: &Path,
    ) -> Result<Option<Node>, SetupError> {
        match PhpLink::of(&self.choice(), self.copy_root, src) {
            PhpLink::Other => self.copy_link(src, dst, rel).map(Some),
            PhpLink::LeftOut => Ok(None),
            PhpLink::Through(place) => {
                let from = rel.parent().unwrap_or(Path::new(""));
                self.php_link(&relative_path(from, &place), dst).map(Some)
            }
            PhpLink::Package(real) => {
                if let Some(why) = WideFolders::of_this_process().why_shared(&real) {
                    return Err(SetupError::SandboxProblem(format!(
                        "{} is a link to {}, and Chaos never copies that folder, because {why}.",
                        src.display(),
                        real.display()
                    )));
                }
                let first = {
                    let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
                    let first = made.entry(real.clone());
                    first.or_insert_with(|| dst.to_path_buf()).clone()
                };
                if first != dst {
                    return self.php_link(&first, dst).map(Some);
                }
                self.copy_package(&real, &real, dst, rel).map(Some)
            }
        }
    }

    fn php_link(&self, text: &Path, dst: &Path) -> Result<Node, SetupError> {
        let stamp = symlink(text, dst)
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(dst, e))?;
        let holds = Holds::Link(c_string(text.as_os_str()));
        Ok(Node { stamp, holds })
    }

    /// The folder `src` of the package at `top`. No link is followed, so this ends.
    fn copy_package(
        &self,
        top: &Path,
        src: &Path,
        dst: &Path,
        rel: &Path,
    ) -> Result<Node, SetupError> {
        let meta = fs::metadata(src).map_err(|e| self.failed(src, e))?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dst)
            .map_err(|e| self.failed(dst, e))?;
        let mut children = BTreeMap::new();
        for entry in fs::read_dir(src).map_err(|e| self.failed(src, e))? {
            let entry = entry.map_err(|e| self.failed(src, e))?;
            let path = entry.path();
            let rel = rel.join(entry.file_name());
            let target = dst.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| self.failed(&path, e))?;
            let node = if path == self.copy_root {
                // The package holds the project itself.
                Some(self.php_link(self.dest_root, &target)?)
            } else if !package_has(&self.choice(), &path, &rel, kind) {
                None
            } else if kind.is_symlink() {
                match self.package_link(top, &path)? {
                    Some(text) => Some(self.php_link(&text, &target)?),
                    None => None,
                }
            } else if kind.is_dir() {
                Some(self.copy_package(top, &path, &target, &rel)?)
            } else if kind.is_file() {
                let node =
                    copy_file(&path, &target, &self.written).map_err(|e| self.failed(&path, e))?;
                if node.is_some() {
                    self.count(&rel, &entry);
                }
                node
            } else {
                None
            };
            children.extend(node.map(|node| (c_string(&entry.file_name()), node)));
        }
        let stamp = fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o777))
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(dst, e))?;
        let holds = Holds::Folder(children);
        Ok(Node { stamp, holds })
    }

    /// The text of a link in the package at `top`, `None` for one that leads to a folder around
    /// the package or the project.
    fn package_link(&self, top: &Path, src: &Path) -> Result<Option<PathBuf>, SetupError> {
        let Some(real) = resolve_loose(src) else {
            return fs::read_link(src)
                .map(Some)
                .map_err(|e| self.failed(src, e));
        };
        if let Some(place) = relative_to(&real, self.copy_root) {
            return Ok(Some(self.dest_root.join(place)));
        }
        let from = src.parent().and_then(|parent| relative_to(parent, top));
        if let (Some(from), Some(place)) = (from, relative_to(&real, top)) {
            return Ok(Some(relative_path(&from, &place)));
        }
        let is_around = self.copy_root.starts_with(&real) || top.starts_with(&real);
        Ok((!is_around).then_some(real))
    }
}
