//! The `node_modules` of a Node project in the copy: real folders that hold links.
//!
//! The packages are used from where they are, since there can be 100,000 files of them. Only
//! their names are read here, never what is in them. The folders around them are made anew,
//! because tools write there: Vite keeps `node_modules/.vite`, and through one link for the
//! whole folder that would end up in the user's project.
//!
//! Node and Vite follow a link to its real place and look for further packages from there.
//! For an installed package that is right: it finds its own dependencies where the package
//! manager put them. For a package of the workspace it would be the original instead of the
//! copy, so its link leads to the copy.

use super::remove::c_string;
use super::restore::{Holds, Node, Stamp};
use super::{Copier, copy_file, relative_to, resolve_loose};
use crate::project::SetupError;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

pub(super) const MODULES: &str = "node_modules";

/// The hidden folders in `node_modules` that hold packages or generated code. Any other is
/// taken for a cache and left out: tools make those again, and through a link they would
/// write into the project.
const HIDDEN_PACKAGES: [&str; 5] = [".pnpm", ".store", ".bun", ".deno", ".prisma"];

/// Whether `rel`, a place in a Node project, is the store of a package manager. It can hold
/// far more than the project uses, and `node_modules` has what it does use.
pub(super) fn is_store(rel: &Path) -> bool {
    rel.ends_with(".pnpm-store") || rel.ends_with(".yarn/cache")
}

/// One folder to make: `node_modules` itself, or `@scope` or `.bin` in it.
struct Place<'a> {
    src: &'a Path,
    dst: &'a Path,
    /// `node_modules` itself.
    top: bool,
    /// Whether `src` was reached through a link, so that it is not the same place in the
    /// project as `dst` is in the copy.
    through_link: bool,
}

impl Copier<'_> {
    /// Makes the `node_modules` at `src` in the copy. `None` when it is no folder, nor a link
    /// to one.
    pub(super) fn copy_modules(&self, src: &Path, dst: &Path) -> Result<Option<Node>, SetupError> {
        self.links_folder(src, dst, true, false)
    }

    fn links_folder(
        &self,
        src: &Path,
        dst: &Path,
        top: bool,
        through_link: bool,
    ) -> Result<Option<Node>, SetupError> {
        let meta = fs::symlink_metadata(src).map_err(|e| self.failed(src, e))?;
        let is_link = meta.is_symlink();
        let (src, meta) = if is_link {
            let Ok(real) = src.canonicalize() else {
                return Ok(None);
            };
            let meta = fs::metadata(&real).map_err(|e| self.failed(&real, e))?;
            (real, meta)
        } else {
            (src.to_path_buf(), meta)
        };
        if !meta.is_dir() {
            return Ok(None);
        }
        let place = Place {
            src: &src,
            dst,
            top,
            through_link: through_link || is_link,
        };
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dst)
            .map_err(|e| self.failed(dst, e))?;
        let mut children = BTreeMap::new();
        for entry in fs::read_dir(&src).map_err(|e| self.failed(&src, e))? {
            let entry = entry.map_err(|e| self.failed(&src, e))?;
            let kind = entry
                .file_type()
                .map_err(|e| self.failed(&entry.path(), e))?;
            let node = self.module(&place, &entry.file_name(), kind)?;
            children.extend(node.map(|node| (c_string(&entry.file_name()), node)));
        }
        let stamp = fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o777))
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(dst, e))?;
        let holds = Holds::Folder(children);
        Ok(Some(Node { stamp, holds }))
    }

    /// One entry of such a folder.
    fn module(
        &self,
        place: &Place,
        name: &OsStr,
        kind: fs::FileType,
    ) -> Result<Option<Node>, SetupError> {
        let (src, dst) = (place.src.join(name), place.dst.join(name));
        let hidden = place.top && name.as_bytes().starts_with(b".");
        if place.top && !kind.is_file() && (name == ".bin" || name.as_bytes().starts_with(b"@")) {
            return self.links_folder(&src, &dst, false, place.through_link);
        }
        if kind.is_file() && !place.through_link {
            // Such as the notes of the package manager, and the scripts that pnpm makes in
            // `.bin`, which look for their package from their real place.
            return copy_file(&src, &dst, &self.written).map_err(|e| self.failed(&src, e));
        }
        if hidden && (kind.is_file() || !HIDDEN_PACKAGES.iter().any(|kept| name == *kept)) {
            return Ok(None);
        }
        let target = if kind.is_symlink() {
            // A link in a loop leads nowhere.
            let Some(real) = resolve_loose(&src) else {
                return Ok(None);
            };
            self.in_copy(&real).unwrap_or(real)
        } else {
            src
        };
        let stamp = symlink(&target, &dst)
            .and_then(|()| Stamp::of_path(&dst))
            .map_err(|e| self.failed(&dst, e))?;
        let holds = Holds::Link(c_string(target.as_os_str()));
        Ok(Some(Node { stamp, holds }))
    }

    /// The place in the copy of a file or folder that is copied, as a package of the
    /// workspace is. `None` for an installed package and for anything outside the project.
    fn in_copy(&self, real: &Path) -> Option<PathBuf> {
        let rel = relative_to(real, self.copy_root)?;
        let copied = !self.is_environment(&rel) && !real.starts_with(self.sandboxes);
        copied.then(|| self.dest_root.join(rel))
    }
}
