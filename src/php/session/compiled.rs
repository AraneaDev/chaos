//! The compiled code of PHP files, which one PHPUnit process after the other can load instead of
//! compiling all of PHPUnit and the project again. The file cache of opcache holds it, in the
//! runtime folder.
//!
//! opcache only knows a file by its path and by the second in which it was changed, so by itself it
//! would now and then give what a file was before. That would hide a mutant. So:
//!
//! - Nothing is added by a run of tests. The files are compiled once, while the copy is as it was
//!   copied, and in a later second than the one in which the copy was made. What is written after
//!   that has another date.
//! - The audited file is never in it.
//! - After each run every one of these files has to be as it was. A date can be set by hand and moves
//!   along with a file that gets another name, but the inode and `ctime` tell. See `is_whole`.
//! - No folder above them may have been moved in that run. Moved away and back it leaves no trace on
//!   the files in it, and in the meantime opcache takes a file of the same date for another. See
//!   `may_have_moved`.
//!
//! A run without mutants shows whether the tests do the same with it, see `schedule::compiled`. What
//! PHP works out while compiling, such as `'a' . 1.5`, it works out with the settings of the start.
//! Of those that a script can set only `precision` counts there.

use crate::sandbox::Stamp;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What `chaos_compile.php` prints last.
pub(super) const DONE: &str = "chaos-compiled";
/// In the runtime folder.
pub(super) const FOLDER: &str = "compiled";
/// What the loaded extensions of PHP call it.
pub(super) const EXTENSION: &str = "Zend OPcache";

/// Without this the settings of the user would count, which are for a server.
const OFF: &str = "opcache.enable_cli=0";

/// Without shared memory, which takes longer to set up than it saves. The code has to be what PHP
/// makes of it by itself: not optimised, and with the comments, since attributes of older tests are
/// in there. The rest takes back what a user can have set for a server.
const ON: [&str; 17] = [
    "opcache.enable=1",
    "opcache.enable_cli=1",
    "opcache.file_cache_only=1",
    "opcache.file_cache_read_only=0",
    "opcache.optimization_level=0",
    "opcache.save_comments=1",
    "opcache.validate_timestamps=1",
    "opcache.use_cwd=1",
    "opcache.enable_file_override=0",
    "opcache.max_file_size=0",
    "opcache.dups_fix=0",
    "opcache.jit=disable",
    "opcache.jit_buffer_size=0",
    "opcache.preload=",
    "opcache.blacklist_filename=",
    "opcache.restrict_api=",
    "opcache.log_verbosity_level=0",
];

/// opcache does not keep a file that is younger than this many seconds. All are younger than so
/// many, so a run keeps nothing.
const KEEP_NOTHING: &str = "opcache.file_update_protection=4000000000";
/// Nothing of the second in which PHP starts.
const KEEP: &str = "opcache.file_update_protection=1";

/// Beyond the second itself, since the clock of the file system is a few milliseconds behind.
const MARGIN: Duration = Duration::from_millis(20);

/// How many shorter runs make up for one that is done again.
const PER_RUN_AGAIN: u32 = 4;
/// So many done again say nothing yet about the changes after it.
const FREE: u32 = 2;

/// How long to wait until the second is over in which the newest of these files was made: at most
/// one. A file of a later date is never kept.
pub fn wait_to_compile(files: &[PathBuf]) -> Duration {
    let since = |time: SystemTime| time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let now = since(SystemTime::now());
    let modified = |file: &PathBuf| Some(since(fs::metadata(file).ok()?.modified().ok()?));
    let is_made = |seconds: &u64| *seconds <= now.as_secs();
    let seconds = files.iter().filter_map(modified).map(|time| time.as_secs());
    let newest = seconds.filter(is_made).max().unwrap_or(0);
    (Duration::from_secs(newest + 1) + MARGIN).saturating_sub(now)
}

pub(super) fn off() -> Vec<OsString> {
    vec!["-d".into(), OFF.into()]
}

/// The settings of a run, or with `keeps` of the process that compiles.
pub(super) fn on(folder: &Path, keeps: bool) -> Vec<OsString> {
    let mut place = OsString::from("opcache.file_cache=");
    place.push(folder);
    let protection = if keeps { KEEP } else { KEEP_NOTHING };
    let settings = ON.into_iter().chain([protection]).map(OsString::from);
    let settings = settings.chain([place]);
    settings
        .flat_map(|setting| ["-d".into(), setting])
        .collect()
}

#[derive(Debug)]
pub(super) struct Compiled {
    folder: PathBuf,
    files: Vec<(PathBuf, Stamp)>,
    /// Every folder above these files, as it was before the last run.
    above: BTreeMap<PathBuf, Option<Stamp>>,
    /// The runs that had it, and those of them that had to be done again although it was whole.
    runs: u32,
    in_vain: u32,
    /// The test files that may run with it.
    tests: BTreeSet<PathBuf>,
}

impl Compiled {
    /// Notes how the files are now, before they are compiled. Those that are not there, such as what
    /// a test has made, are left out.
    pub fn new(folder: PathBuf, files: Vec<PathBuf>, tests: BTreeSet<PathBuf>) -> Compiled {
        let files = files.into_iter().filter_map(|path| {
            let stamp = Stamp::of_path(&path).ok()?;
            Some((path, stamp))
        });
        let files: Vec<(PathBuf, Stamp)> = files.collect();
        let above = files.iter().flat_map(|(path, _)| path.ancestors().skip(1));
        Compiled {
            folder,
            above: above.map(|path| (path.to_path_buf(), None)).collect(),
            files,
            runs: 0,
            in_vain: 0,
            tests,
        }
    }

    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|(path, _)| &**path)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Whether PHPUnit can run these with it. PHP would not even start without the folder.
    pub fn is_for(&self, tests: &[PathBuf]) -> bool {
        let is_open =
            |meta: fs::Metadata| meta.is_dir() && meta.permissions().mode() & 0o700 == 0o700;
        !tests.is_empty()
            && tests.iter().all(|file| self.tests.contains(file))
            && fs::symlink_metadata(&self.folder).is_ok_and(is_open)
    }

    /// Before each run that has it. Putting the copy back changes folders too, so how they were
    /// earlier says nothing.
    pub fn note_run(&mut self) {
        self.runs += 1;
        for (path, stamp) in &mut self.above {
            *stamp = Stamp::of_path(path).ok();
        }
    }

    /// Whether one of the folders can have had another name for a while in the last run. That changes
    /// the `ctime` of the folder and that of the one it is in. A test that only makes or removes a
    /// file changes one folder, which is common and does no harm.
    pub fn may_have_moved(&self) -> bool {
        let is_changed =
            |(path, stamp): &(&PathBuf, &Option<Stamp>)| Stamp::of_path(path).ok() != **stamp;
        let changed: BTreeSet<&Path> = (self.above.iter().filter(is_changed))
            .map(|(path, _)| &**path)
            .collect();
        let mut parents = changed.iter().filter_map(|path| path.parent());
        parents.any(|parent| changed.contains(parent))
    }

    /// The last run is done again without it.
    pub fn note_in_vain(&mut self) {
        self.in_vain += 1;
    }

    /// Whether the runs that it shortens make up for those that are done again.
    pub fn pays(&self) -> bool {
        self.in_vain.saturating_sub(FREE) * PER_RUN_AGAIN <= self.runs
    }

    /// Whether nothing has happened to these files. When something has, a test can have got what one
    /// of them was before.
    pub fn is_whole(&self) -> bool {
        let mut files = self.files.iter();
        files.all(|(path, stamp)| Stamp::of_path(path).is_ok_and(|now| now == *stamp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Longer than the clock of a file system takes for a step.
    fn wait() {
        std::thread::sleep(Duration::from_millis(30));
    }

    #[test]
    fn a_folder_that_was_moved_away_and_back_is_seen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let at = |name: &str| root.join(name);
        fs::create_dir_all(at("a/b/c")).unwrap();
        fs::write(at("a/b/c/d.php"), "").unwrap();
        let files = vec![at("a/b/c/d.php"), at("a/gone.php")];
        let mut compiled = Compiled::new(at("cache"), files, BTreeSet::new());
        for moved in ["a", "a/b", "a/b/c"] {
            wait();
            compiled.note_run();
            assert!(!compiled.may_have_moved(), "{moved}");
            wait();
            fs::rename(at(moved), at("x")).unwrap();
            fs::rename(at("x"), at(moved)).unwrap();
            assert!(compiled.may_have_moved(), "{moved}");
            assert!(compiled.is_whole(), "{moved}");
        }
        for written in ["a", "a/b", "a/b/c"] {
            wait();
            compiled.note_run();
            wait();
            fs::write(at(written).join("new"), "").unwrap();
            assert!(!compiled.may_have_moved(), "{written}");
        }
    }

    #[test]
    fn it_has_to_pay() {
        let mut compiled = Compiled::new(PathBuf::new(), Vec::new(), BTreeSet::new());
        for _ in 0..FREE {
            compiled.note_run();
            compiled.note_in_vain();
            assert!(compiled.pays());
        }
        compiled.note_run();
        compiled.note_in_vain();
        assert!(!compiled.pays());
        compiled.note_run();
        assert!(compiled.pays());
    }
}
