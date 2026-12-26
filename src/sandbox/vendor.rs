//! The packages that a PHP project links to, in the copy.
//!
//! Composer installs a package from a folder (a path repository) as a link to that folder. PHP
//! loads code by its real place, so no link in the copy may lead to the project or to a package
//! that is copied: the original would load, without the mutants, and a test could write to it.
//!
//! So first all links of the project are looked at, to find the packages that are not copied
//! anyway. Each gets one place in the copy, that of the first link to it in `vendor`, else of the
//! first link. Then every link is judged by its real place:
//!
//! | The link leads to | In the copy |
//! |---|---|
//! | such a package, and this is its place | a real folder with the files of the package |
//! | the project or such a package, or into one | a link to the matching place in the copy |
//! | a folder around one of them | nothing |
//! | anywhere else | a link to that place |
//!
//! No package is in the copy twice: with two files for the same functions, PHP stops because they
//! are declared twice.

use super::remove::c_string;
use super::restore::{Holds, Node, Stamp};
use super::{Choice, Copied, Copier, copy_file, relative_path, relative_to, resolve_loose};
use crate::project::{SetupError, WideFolders};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

/// Whether Composer has installed packages in this folder, whatever its name.
fn is_vendor(folder: &Path) -> bool {
    folder.join("composer/installed.json").is_file()
}

/// Whether this is `vendor/name/package`, or `vendor/name` as a whole.
fn is_in_vendor(path: &Path) -> bool {
    path.ancestors().skip(1).take(2).any(is_vendor)
}

/// What the copy of a PHP project has in the place of a link.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PhpLink {
    /// The files of the package at this real place.
    Package(PathBuf),
    /// A link to this place, relative to the copy.
    Inside(PathBuf),
    /// A link to this real place outside the project.
    Outside(PathBuf),
    /// The same link: it goes round in a circle.
    AsItIs,
    /// Nothing: it leads to a folder around the project or a package.
    LeftOut,
}

/// The project and the packages that are copied into it, by their real places.
pub(crate) struct Packages {
    copy_root: PathBuf,
    /// Where each is in the copy, relative to it. That of the project is empty.
    places: BTreeMap<PathBuf, PathBuf>,
}

impl Packages {
    /// Looks at every link that the copy of the project at `copy_root` would have.
    pub(crate) fn find(choice: &Choice, copy_root: &Path) -> Packages {
        let mut found = Packages {
            copy_root: copy_root.to_path_buf(),
            places: BTreeMap::from([(copy_root.to_path_buf(), PathBuf::new())]),
        };
        found.look_in(choice, copy_root, Path::new(""));
        found
    }

    /// What cannot be read is told about when it is copied.
    fn look_in(&mut self, choice: &Choice, folder: &Path, rel: &Path) {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|entry| entry.file_name()).collect();
        names.sort();
        for name in names {
            let (path, rel) = (folder.join(&name), rel.join(&name));
            let Ok(kind) = fs::symlink_metadata(&path).map(|meta| meta.file_type()) else {
                continue;
            };
            if !(kind.is_dir() || kind.is_symlink()) || choice.of(&path, &rel, kind) != Copied::Yes
            {
                continue;
            }
            if kind.is_dir() {
                self.look_in(choice, &path, &rel);
            } else if let Some(real) = self.package_at(choice, &path) {
                let is_better = |known: &PathBuf| {
                    !is_in_vendor(&self.copy_root.join(known)) && is_in_vendor(&path)
                };
                if self.places.get(&real).is_none_or(is_better) {
                    self.places.insert(real, rel);
                }
            }
        }
    }

    /// The real place of the package that the link at `path` leads to, when it is not copied
    /// anyway. Outside `vendor` a folder with a `composer.json` is one.
    fn package_at(&self, choice: &Choice, path: &Path) -> Option<PathBuf> {
        let real = resolve_loose(path).filter(|real| real.is_dir())?;
        let in_vendor = is_in_vendor(path);
        let is_package = match relative_to(&real, &self.copy_root) {
            Some(rel) => {
                let is_copied = !choice.rules.excludes_path(&self.copy_root, &rel)
                    && !real.starts_with(choice.sandboxes);
                in_vendor && !is_copied
            }
            None => in_vendor || real.join("composer.json").is_file(),
        };
        is_package.then_some(real)
    }

    /// The packages that come from outside the project: the link to each, and its real place.
    pub(crate) fn outside(&self) -> impl Iterator<Item = (PathBuf, &Path)> {
        let places = self.places.iter();
        places
            .filter(|(real, _)| !real.starts_with(&self.copy_root))
            .map(|(real, place)| (self.copy_root.join(place), real.as_path()))
    }

    /// An error for a package folder that holds far more than a package.
    pub(crate) fn check(&self) -> Result<(), SetupError> {
        let wide = WideFolders::of_this_process();
        for (link, real) in self.outside() {
            if let Some(why) = wide.why_shared(real) {
                return Err(SetupError::SandboxProblem(format!(
                    "{} is a link to {}, and Chaos never copies that folder, because {why}. Remove the link. When Composer made it, first give the path repository in composer.json `\"options\": {{\"symlink\": false}}` and run `composer update` for that package, so that it is installed as a copy.",
                    link.display(),
                    real.display()
                )));
            }
        }
        Ok(())
    }

    /// Where the copy has the project or package that starts at this real place.
    pub(crate) fn starts_at(&self, real: &Path) -> Option<&Path> {
        self.places.get(real).map(PathBuf::as_path)
    }

    /// Where the copy has this real place, `None` when it is in none of them.
    fn place_of(&self, real: &Path) -> Option<PathBuf> {
        // The nearest, since a package can hold the project or another package.
        real.ancestors().find_map(|top| {
            let place = self.places.get(top)?;
            let rest = relative_to(real, top)?;
            Some(match rest.as_os_str().is_empty() {
                true => place.clone(),
                false => place.join(rest),
            })
        })
    }

    /// For the link at `path`, which is `rel` in the copy.
    pub(crate) fn link(&self, path: &Path, rel: &Path) -> PhpLink {
        let Some(real) = resolve_loose(path) else {
            return PhpLink::AsItIs;
        };
        if self.starts_at(&real) == Some(rel) {
            return PhpLink::Package(real);
        }
        if let Some(place) = self.place_of(&real) {
            return PhpLink::Inside(place);
        }
        if self.places.keys().any(|top| top.starts_with(&real)) {
            return PhpLink::LeftOut;
        }
        PhpLink::Outside(real)
    }
}

/// Whether the copy of a package has the entry at `path`, `rel` in the copy of the project. Its
/// own `vendor` is not used by the project that it is installed in.
pub(crate) fn package_has(choice: &Choice, path: &Path, rel: &Path, kind: fs::FileType) -> bool {
    choice.of(path, rel, kind) == Copied::Yes && !(kind.is_dir() && is_vendor(path))
}

impl Copier<'_> {
    /// Makes what the copy of a PHP project has for the link at `src`, in the project or in one
    /// of its packages.
    pub(super) fn copy_php_link(
        &self,
        packages: &Packages,
        src: &Path,
        dst: &Path,
        rel: &Path,
    ) -> Result<Option<Node>, SetupError> {
        let text = match packages.link(src, rel) {
            PhpLink::Package(real) => {
                return self.copy_package(packages, &real, dst, rel).map(Some);
            }
            PhpLink::LeftOut => return Ok(None),
            PhpLink::Inside(place) => text_to(rel, &place),
            PhpLink::Outside(real) => real,
            PhpLink::AsItIs => fs::read_link(src).map_err(|e| self.failed(src, e))?,
        };
        self.php_link(&text, dst).map(Some)
    }

    fn php_link(&self, text: &Path, dst: &Path) -> Result<Node, SetupError> {
        let stamp = symlink(text, dst)
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(dst, e))?;
        let holds = Holds::Link(c_string(text.as_os_str()));
        Ok(Node { stamp, holds })
    }

    /// The folder `src` of a package. No link is followed, so this ends.
    fn copy_package(
        &self,
        packages: &Packages,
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
            let node = if let Some(place) = packages.starts_at(&path) {
                // The package holds the project itself, or another package.
                Some(self.php_link(&text_to(&rel, place), &target)?)
            } else if !package_has(&self.choice(), &path, &rel, kind) {
                None
            } else if kind.is_symlink() {
                self.copy_php_link(packages, &path, &target, &rel)?
            } else if kind.is_dir() {
                Some(self.copy_package(packages, &path, &target, &rel)?)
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
}

/// The text of a link at `rel` in the copy to `place` there.
fn text_to(rel: &Path, place: &Path) -> PathBuf {
    relative_path(rel.parent().unwrap_or(Path::new("")), place)
}
