//! Where cargo builds: a folder of its own in the cache of Chaos.
//!
//! ```text
//! <cache>/chaos/builds/<pid>-<random>/     mode 0700
//!     lock   held while the folder is in use
//!     t/     the target folder with the changes in it
//!     o/     the same for the unchanged file, only when it is needed
//!     d/     the doc tests that rustdoc has compiled
//! ```

use crate::rust::cargo::{Workspace, real, workspace_around};
use crate::sandbox::{
    free_space, make_unique_folder, own_folder, remove_tree, remove_unused, report,
};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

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

/// The build folders of one command: one for each workspace and toolchain, so that the dependencies
/// are built once for all files. They are made when they are needed. Whoever makes this calls
/// `remove` at the end, and dropping it does the same.
#[derive(Debug, Default)]
pub struct BuildFolders(Mutex<Vec<(Key, Arc<BuildFolder>)>>);

/// The top of the workspace, the compiler and what it says about itself.
type Key = (PathBuf, PathBuf, String);

impl BuildFolders {
    /// The folder for this workspace, with nothing in it of a file that was audited before, except
    /// libraries. Blocking.
    pub(crate) fn of(&self, workspace: &Workspace, cache: &Path) -> io::Result<Arc<BuildFolder>> {
        self.of_with(workspace, cache, LEAST_SPACE)
    }

    fn of_with(
        &self,
        workspace: &Workspace,
        cache: &Path,
        least: u64,
    ) -> io::Result<Arc<BuildFolder>> {
        let toolchain = &workspace.toolchain;
        let key = (
            workspace.root.clone(),
            toolchain.rustc.clone(),
            toolchain.verbose.clone(),
        );
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, folder)) = all.iter().find(|(known, _)| *known == key) {
            folder.clear_programs()?;
            check_space(&folder.folder, least)?;
            return Ok(Arc::clone(folder));
        }
        let folder = Arc::new(create_with(cache, least)?);
        all.push((key, Arc::clone(&folder)));
        Ok(folder)
    }

    /// Whether something was built for the workspace that this file is in, by the manifests alone.
    pub(crate) fn has_built_for(&self, file: &Path) -> bool {
        let mut folders = file.ancestors().skip(1);
        let Some(package) = folders.find(|folder| folder.join("Cargo.toml").is_file()) else {
            return false;
        };
        let tops = [workspace_around(package, Path::new("/")), Some(package)];
        let tops = tops.map(|top| top.map(real));
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter()
            .any(|((root, ..), _)| tops.contains(&Some(real(root))))
    }

    /// Deletes them all. Blocking.
    pub(crate) fn remove(&self) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.clear();
    }
}

impl BuildFolder {
    /// Removes the programs of the file that was audited before, so that none of them can run for
    /// the next one, and their many megabytes go. Libraries and build scripts stay. Cargo gives what
    /// it builds of another copy other names, so it does not miss them.
    fn clear_programs(&self) -> io::Result<()> {
        for other in ["o", "u", "d"] {
            let other = self.folder.join(other);
            if other.exists() {
                remove_tree(&other)?;
            }
        }
        clear_programs_in(&self.target)
    }
}

fn clear_programs_in(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let (path, meta) = (entry.path(), entry.metadata()?);
        if meta.is_dir() {
            clear_programs_in(&path)?;
        } else if is_test_program(&path, &meta) {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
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
            if is_test_program(&from, &meta) {
                continue;
            }
            fs::copy(&from, &to)?;
            fs::File::open(&to)?.set_modified(meta.modified()?)?;
        }
    }
    Ok(())
}

/// A program of the project or of its tests.
fn is_test_program(file: &Path, meta: &fs::Metadata) -> bool {
    let is_program = file.extension().is_none() && meta.permissions().mode() & 0o100 != 0;
    meta.is_file() && is_program && !is_of_build_script(file)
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
    use std::collections::BTreeSet;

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

    #[test]
    fn each_workspace_and_toolchain_has_its_own_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = |name: &str| {
            let root = tmp.path().join(name);
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("Cargo.toml"), "[package]\nname = \"a\"\n").unwrap();
            Workspace::for_tests(&root)
        };
        let (one, two) = (workspace("one"), workspace("two"));
        let (mut newer, mut other) = (one.clone(), one.clone());
        newer.toolchain.verbose = "2".to_string();
        other.toolchain.rustc = "/other/rustc".into();
        let builds = BuildFolders::default();
        let path = |workspace: &Workspace| {
            let folder = builds.of_with(workspace, tmp.path(), 0).unwrap();
            folder.path().to_path_buf()
        };
        let file = |name: &str| tmp.path().join(name).join("src/lib.rs");
        assert!(!builds.has_built_for(&file("one")));
        let first = path(&one);
        assert!(builds.has_built_for(&file("one")) && !builds.has_built_for(&file("two")));
        let all = BTreeSet::from([first.clone(), path(&two), path(&newer), path(&other)]);
        assert_eq!(all.len(), 4);
        assert_eq!(path(&one), first);
        // The disk can be full by now.
        let error = builds.of_with(&one, tmp.path(), u64::MAX).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        builds.remove();
        assert!(all.iter().all(|folder| !folder.exists()));
    }

    #[test]
    fn the_programs_of_one_file_are_gone_for_the_next() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = create_with(tmp.path(), 0).unwrap();
        let deps = folder.path().join("debug/deps");
        let script = folder.path().join("debug/build/dep-1");
        fs::create_dir_all(&deps).unwrap();
        fs::create_dir_all(script.join("out")).unwrap();
        let write = |file: PathBuf, mode| {
            fs::write(&file, "").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        };
        let programs = [folder.path().join("debug/a"), deps.join("a-1")];
        for program in &programs {
            write(program.clone(), 0o755);
            write(program.with_extension("d"), 0o644);
        }
        let stay = [
            deps.join("libdep-1.rlib"),
            deps.join("libmacro-1.so"),
            script.join("build-script-build"),
            script.join("build_script_build-1"),
            // A build script has made it.
            script.join("out/tool"),
        ];
        for file in &stay {
            write(file.clone(), 0o755);
        }
        write(script.join("build_script_build-1.d"), 0o644);
        let other = folder.for_original()().unwrap();
        folder.clear_programs().unwrap();
        assert!(!other.exists());
        assert!(programs.iter().all(|program| !program.exists()));
        assert!(stay.iter().all(|file| file.exists()));
    }
}
