//! Where cargo builds: a folder of its own in the cache of Chaos.
//!
//! ```text
//! <cache>/chaos/builds/<pid>-<random>/     mode 0700
//!     lock   held while the folder is in use
//!     t/     the target folder with the changes in it
//!     o/     the same for the unchanged file, only when it is needed
//!     d/     the doc tests that rustdoc has compiled
//! ```

use crate::sandbox::{
    free_space, make_unique_folder, own_folder, remove_tree, remove_unused, report,
};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

pub(crate) const BUILDS_DIR: &str = "builds";
const WHAT: &str = "the build folder";
/// Below this a build is not begun: the programs of a small project are 300 MB.
const LEAST_SPACE: u64 = 1024 * 1024 * 1024;

/// A target folder for one command, in the cache of Chaos. Locked while it is in use, removed on
/// drop, and by the next Chaos when this one was killed.
#[derive(Debug)]
pub struct BuildFolder {
    folder: PathBuf,
    target: PathBuf,
    _lock: fs::File,
}

impl BuildFolder {
    /// Blocking.
    pub fn create(cache: &Path) -> io::Result<BuildFolder> {
        create_with(cache, LEAST_SPACE)
    }

    /// The target folder, for `--target-dir`.
    pub fn path(&self) -> &Path {
        &self.target
    }

    /// The folders that cargo has made for what tests write, `CARGO_TARGET_TMPDIR` in the tests of
    /// `tests/`. One for each target folder, and with a `--target` one level deeper.
    pub fn of_tests(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for target in [&self.target, &self.folder.join("o")] {
            let inside = fs::read_dir(target).into_iter().flatten().flatten();
            let deeper = inside.map(|entry| entry.path().join("tmp"));
            let all = std::iter::once(target.join("tmp")).chain(deeper);
            found.extend(all.filter(|path| fs::symlink_metadata(path).is_ok_and(|it| it.is_dir())));
        }
        found
    }

    /// An empty folder for the doc tests.
    pub(super) fn for_doc_tests(&self) -> io::Result<PathBuf> {
        let folder = self.folder.join("d");
        match fs::remove_dir_all(&folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => check_space(&self.folder, LEAST_SPACE / 2)?,
        }
        fs::create_dir(&folder)?;
        Ok(folder)
    }

    /// Makes a second target folder, for programs of the unchanged file beside the others. It
    /// begins with the dependencies that are built already. For a thread that may block.
    pub(super) fn for_original(&self) -> impl FnOnce() -> io::Result<PathBuf> + Send + use<> {
        let (folder, target) = (self.folder.clone(), self.target.clone());
        move || {
            let other = folder.join("o");
            if !other.exists() {
                check_space(&folder, LEAST_SPACE)?;
                // Under another name until it is complete.
                let unfinished = folder.join("u");
                if unfinished.exists() {
                    fs::remove_dir_all(&unfinished)?;
                }
                copy_built(&target, &unfinished)?;
                fs::rename(&unfinished, &other)?;
            }
            Ok(other)
        }
    }
}

impl Drop for BuildFolder {
    fn drop(&mut self) {
        if let Err(error) = remove_tree(&self.folder) {
            report(WHAT, &self.folder, &error);
        }
    }
}

fn create_with(cache: &Path, least: u64) -> io::Result<BuildFolder> {
    let builds = own_folder(cache, BUILDS_DIR).map_err(io::Error::other)?;
    remove_unused(&builds, WHAT);
    check_space(&builds, least)?;
    let made = make_unique_folder(&builds);
    let (folder, lock) = made.map_err(|error| io::Error::other(error.to_string()))?;
    let made = BuildFolder {
        target: folder.join("t"),
        folder,
        _lock: lock,
    };
    // From here on a failure drops `made`, which deletes the folder.
    fs::create_dir(&made.target)?;
    Ok(made)
}

fn check_space(folder: &Path, least: u64) -> io::Result<()> {
    let free = free_space(folder)?;
    if free >= least {
        return Ok(());
    }
    let text = format!(
        "there is only {} MB free in {}, too little to build the project. Free at least {} MB, or set XDG_CACHE_HOME to a folder on a bigger disk.",
        free / (1024 * 1024),
        folder.display(),
        least / (1024 * 1024),
    );
    Err(io::Error::new(io::ErrorKind::StorageFull, text))
}

/// Removes the build folders that a killed Chaos has left.
pub(crate) fn remove_left_behind(cache: &Path) {
    let builds = cache.join("chaos").join(BUILDS_DIR);
    if fs::symlink_metadata(&builds).is_ok_and(|meta| meta.is_dir()) {
        remove_unused(&builds, WHAT);
    }
}

/// Copies a target folder with its dates, which cargo compares. Libraries are shared: whoever
/// builds one again puts a new file in its place. The test programs are left out, since they are
/// built again in any case.
fn copy_built(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (from, to) = (entry.path(), to.join(entry.file_name()));
        let meta = entry.metadata()?;
        if meta.is_dir() {
            copy_built(&from, &to)?;
        } else if meta.is_symlink() {
            symlink(fs::read_link(&from)?, &to)?;
        } else if meta.is_file() {
            if is_library(&from) && fs::hard_link(&from, &to).is_ok() {
                continue;
            }
            let is_program = from.extension().is_none() && meta.permissions().mode() & 0o100 != 0;
            if is_program && !is_of_build_script(&from) {
                continue;
            }
            fs::copy(&from, &to)?;
            fs::File::open(&to)?.set_modified(meta.modified()?)?;
        }
    }
    Ok(())
}

/// Whether it is a build script, or something that one has made. The compiler writes a list of the
/// source files beside each program, and cargo gives the scripts names of their own.
fn is_of_build_script(program: &Path) -> bool {
    let name = program.file_name().and_then(OsStr::to_str).unwrap_or("");
    let is_script = name.starts_with("build-script") || name.starts_with("build_script");
    is_script || !program.with_extension("d").exists()
}

fn is_library(file: &Path) -> bool {
    // Not those that a program loads: one that replaces it in place would do that here too.
    let known = ["rlib", "rmeta", "a"];
    let extension = file.extension().and_then(OsStr::to_str);
    extension.is_some_and(|extension| known.contains(&extension))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_there_until_it_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = create_with(tmp.path(), 0).unwrap();
        let target = folder.path().to_path_buf();
        assert!(target.is_dir());
        fs::create_dir_all(target.join("debug/deps")).unwrap();
        // Another Chaos leaves it alone while it is in use.
        remove_left_behind(tmp.path());
        let other = create_with(tmp.path(), 0).unwrap();
        assert!(target.is_dir() && other.path() != target);
        drop(folder);
        assert!(!target.exists() && !target.parent().unwrap().exists());
    }

    #[test]
    fn a_folder_of_a_killed_chaos_goes() {
        let tmp = tempfile::tempdir().unwrap();
        // As a kill leaves it: nobody holds the lock.
        let leave = || {
            let folder = tmp.path().join("chaos/builds/1-0123abcd");
            fs::create_dir_all(folder.join("t/debug")).unwrap();
            fs::write(folder.join("lock"), "").unwrap();
            folder
        };
        let _own = create_with(tmp.path(), 0).unwrap();
        let left = leave();
        let _other = create_with(tmp.path(), 0).unwrap();
        assert!(!left.exists());
        let left = leave();
        remove_left_behind(tmp.path());
        assert!(!left.exists());
    }

    #[test]
    fn too_little_space_is_said_before() {
        let tmp = tempfile::tempdir().unwrap();
        let error = create_with(tmp.path(), u64::MAX).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        let text = error.to_string();
        assert!(text.contains("too little to build"), "{text}");
        assert!(text.contains("XDG_CACHE_HOME"), "{text}");
        let builds = fs::read_dir(tmp.path().join("chaos/builds")).unwrap();
        assert_eq!(builds.count(), 0);
    }

    #[test]
    fn the_folder_for_the_original_has_what_was_built_with_its_dates() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = create_with(tmp.path(), 0).unwrap();
        let deps = folder.path().join("debug/deps");
        fs::create_dir_all(&deps).unwrap();
        let program = deps.join("a-1");
        for name in ["libb-1.rlib", "a-1.d", "a-1"] {
            fs::write(deps.join(name), name).unwrap();
        }
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let file = fs::File::open(deps.join("a-1.d")).unwrap();
        file.set_modified(old).unwrap();
        let other = folder.for_original()().unwrap();
        assert_eq!(folder.for_original()().unwrap(), other);
        let copied = other.join("debug/deps");
        assert_eq!(
            fs::read(copied.join("libb-1.rlib")).unwrap(),
            b"libb-1.rlib"
        );
        let date = fs::metadata(copied.join("a-1.d")).unwrap().modified();
        assert_eq!(date.unwrap(), old);
        assert!(!copied.join("a-1").exists());
        assert!(program.exists());
    }
}
