//! What choosing the test files takes in every language that reads the whole project: the files of
//! the project, those that an entry of the setting `tests` names, and work on all of them at once.
//! Also what comes of it.

use crate::python::select::pattern::{glob_match, is_magic};
use crate::sandbox::Rules;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A source file larger than this is not read.
const SOURCE_CAP: u64 = 8 * 1024 * 1024;
const BATCH: usize = 64;
const MAX_THREADS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Absolute paths in the original project. Ring 0 is the closest, each ring holds the
    /// test files that no earlier ring has, sorted by path. Empty rings are left out.
    pub rings: Vec<Vec<PathBuf>>,
    /// The `tests` setting was used, which gives one ring.
    pub fixed: bool,
    /// No test file seems to load the audited file, so the one ring holds every test file.
    pub fallback: bool,
    /// Test files under `root` that are in no ring, sorted by path: nothing seen shows that
    /// they load the audited file, but a way of loading that is not followed could. Run
    /// them last, and only for mutants that are still unreached. Empty after a fallback,
    /// which has taken every test file already, and with the `tests` setting.
    pub rest: Vec<PathBuf>,
    /// Test files that the runner takes and Chaos cannot run. Only known for PHP.
    pub unusable: Vec<PathBuf>,
}

impl Selection {
    /// How many test files can load the audited file, over all rings. `rest` is not
    /// counted: those are only test files that might.
    pub fn total(&self) -> usize {
        self.rings.iter().map(Vec::len).sum()
    }
}

/// What an entry of `tests`, or of a setting like it, names.
pub(crate) enum Found {
    /// A file that the entry names exactly.
    File(usize),
    /// A file that a pattern in the entry matched.
    Matched(usize),
    Dir(PathBuf),
}

/// The files of a project, found with the same rules as the sandbox copy.
pub(crate) struct Files {
    /// Sorted, so every later step is stable. Links to files are in here as files of their
    /// own, see `links`.
    pub files: Vec<PathBuf>,
    pub index: HashMap<PathBuf, usize>,
    /// Every folder that was entered.
    pub dirs: HashSet<PathBuf>,
    /// Links to a file that is in here, as (the link, its target). They are the same file as
    /// the target.
    pub links: Vec<(usize, usize)>,
}

impl Files {
    /// Reads `copy_root` and every folder below it that `enters`, never following a link to a
    /// folder, and keeps the files that are `wanted`. `exclude` entries are relative to
    /// `copy_root`. `always` is added even when the rules would leave it out.
    pub fn walk(
        copy_root: &Path,
        exclude: &[String],
        always: &Path,
        enters: impl Fn(&Path) -> bool,
        wanted: impl Fn(&Path) -> bool,
    ) -> Files {
        let rules = Rules::new(exclude);
        let mut files = Vec::new();
        let mut dirs = HashSet::new();
        let mut links = Vec::new();
        let mut pending = vec![copy_root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            dirs.insert(dir.clone());
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let rel = path.strip_prefix(copy_root).unwrap_or(&path);
                if rules.skips(rel, &path, kind.is_dir()) {
                    continue;
                }
                if kind.is_dir() {
                    if enters(&path) {
                        pending.push(path);
                    }
                } else if wanted(&path) {
                    if !kind.is_symlink() {
                        files.push(path);
                    } else if let Some(real) = project_link_target(&path, copy_root) {
                        links.push((path.clone(), real));
                        files.push(path);
                    }
                }
            }
        }
        if !files.iter().any(|f| f == always) {
            files.push(always.to_path_buf());
        }
        files.sort();
        let index: HashMap<PathBuf, usize> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.clone(), i))
            .collect();
        let links = links
            .into_iter()
            .filter_map(|(link, real)| Some((index[&link], *index.get(&real)?)))
            .collect();
        Files {
            files,
            index,
            dirs,
            links,
        }
    }

    /// The files and folders an entry of `tests` or `testpaths` names, relative to `root`.
    /// A part after `::` is a test inside the file, and left out.
    pub fn find(&self, root: &Path, entry: &str) -> Vec<Found> {
        let entry = entry.split("::").next().unwrap_or(entry);
        let parts: Vec<&str> = entry
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if parts.is_empty() {
            return vec![Found::Dir(root.to_path_buf())];
        }
        if !is_magic(entry) {
            let path = parts
                .iter()
                .fold(root.to_path_buf(), |p, part| p.join(part));
            return if let Some(&i) = self.index.get(&path) {
                vec![Found::File(i)]
            } else if self.dirs.contains(&path) {
                vec![Found::Dir(path)]
            } else {
                Vec::new()
            };
        }
        let matches = |path: &Path| {
            path.strip_prefix(root).is_ok_and(|rel| {
                let rel: Vec<String> = rel
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let rel: Vec<&str> = rel.iter().map(String::as_str).collect();
                glob_match(&parts, &rel)
            })
        };
        let mut found: Vec<Found> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| matches(file))
            .map(|(i, _)| Found::Matched(i))
            .collect();
        let mut dirs: Vec<&PathBuf> = self.dirs.iter().filter(|d| matches(d)).collect();
        dirs.sort();
        found.extend(dirs.into_iter().map(|d| Found::Dir(d.clone())));
        found
    }
}

/// Where a link to a file leads, when that is a file in the copy: a link out of it is not
/// a part of the project.
fn project_link_target(path: &Path, copy_root: &Path) -> Option<PathBuf> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let real = path.canonicalize().ok()?;
    real.starts_with(copy_root).then_some(real)
}

/// `work(0..count)` on several threads, each with `stack` bytes for its stack. A result is `None`
/// when its thread could not run.
pub(crate) fn par_map<T: Send>(
    count: usize,
    stack: usize,
    work: impl Fn(usize) -> T + Sync,
) -> Vec<Option<T>> {
    let threads = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(1, MAX_THREADS)
        .min(count.div_ceil(BATCH).max(1));
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        loop {
            let start = next.fetch_add(BATCH, Ordering::Relaxed);
            if start >= count {
                break;
            }
            for item in start..(start + BATCH).min(count) {
                done.push((item, work(item)));
            }
        }
        done
    };
    let parts: Vec<Vec<(usize, T)>> = std::thread::scope(|scope| {
        // The tree of a file is walked here, so the stack must hold the deepest one.
        let handles: Vec<_> = (0..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .stack_size(stack)
                    .spawn_scoped(scope, worker)
                    .ok()
            })
            .collect();
        // With no thread there is no safe place to read in: nothing is read.
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut all: Vec<Option<T>> = (0..count).map(|_| None).collect();
    for (item, value) in parts.into_iter().flatten() {
        all[item] = Some(value);
    }
    all
}

/// The bytes of a regular file of reasonable size. A FIFO is opened without waiting, and refused.
pub(crate) fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > SOURCE_CAP {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
