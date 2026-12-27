//! A private copy of the project, where a later step replaces one file and runs pytest.
//! The user's project is only ever read.
//!
//! Layout of one sandbox, with short names because a Unix socket path is limited to about
//! 100 bytes on macOS:
//!
//! ```text
//! <cache>/chaos/sandboxes/<pid>-<random>/     mode 0700
//!     p/   the copy of `Project::copy_root`
//!     r/   runtime files, outside the copy so no test that lists project files sees them
//! ```

mod packages;
mod remove;
mod restore;
mod session_folder;
mod vendor;

use crate::config::{home_folder, passwd_home};
use crate::project::{Language, Project, SetupError};
use crate::rust::build::{BUILDS_DIR, remove_left_behind};
use crate::rust::cargo::target_folder;
use packages::OwnCode;
pub use remove::JobFolders;
use remove::{
    DIR_FLAGS, LOCK_FILE, c_string, fchmod, fstat, lock_exclusive, open_checked, open_plain_dir,
    openat,
};
pub(crate) use remove::{remove_tree, remove_unused, report};
pub use restore::PutBackError;
use restore::{Contents, Holds, Node, Stamp, States};
pub use session_folder::{Runtime, SessionFolder};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
pub(crate) use vendor::{Packages, PhpLink, package_has};

/// Never copied, wherever they are in the project. A virtual environment (a folder with
/// `pyvenv.cfg`, whatever its name) and a build folder (`target` with a `CACHEDIR.TAG`) are
/// left out too, but by what they hold, since `venv` and `target` are also package names.
/// The copy of a Node project gets a `node_modules` of its own, see `packages`.
const NOT_COPIED: [&str; 9] = [
    ".git",
    ".hg",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
];
/// The longest socket path macOS takes is 103 bytes, and Linux 107. 100 leaves room.
const SOCKET_LIMIT: usize = 100;
/// The room kept for the file name of a socket, as in `/w12.sock` or `/session.sock`.
const SOCKET_NAME_ROOM: usize = 16;
const COPY_DIR: &str = "p";
const RUNTIME_DIR: &str = "r";

pub struct Sandbox {
    /// `<id>`, the folder that is deleted as a whole.
    folder: PathBuf,
    /// The copy of `Project::copy_root`.
    copy: PathBuf,
    original_copy_root: PathBuf,
    root: PathBuf,
    runtime: PathBuf,
    /// The same folder, held open.
    opened_runtime: Option<Runtime>,
    states: CopyStates,
    cache: PathBuf,
    made: Made,
    /// What the copy holds, with the size of each folder at its top, biggest first.
    contents: CopySize,
    /// Folders of a Node project that a runner could find test files in and the copy does not
    /// have, in the project. Those of `exclude` are not in here, because the user left them out.
    left_out: Vec<PathBuf>,
    /// Held while the sandbox exists. Whoever can take it knows nobody uses this sandbox.
    _lock: fs::File,
    /// Set once `delete` has tried, so that `drop` does not report the same failure again.
    deleted: bool,
}

/// What it took to make a copy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Made {
    /// The disk space it uses. Files that the file system can share take none.
    pub bytes: u64,
    pub took: Duration,
}

/// Puts the copy back in an earlier state. Separate from `Sandbox`, so that it can be done
/// on a thread that may block. The entries are compared one by one, so no test and no
/// pytest session that is starting may use the copy meanwhile.
#[derive(Clone)]
pub struct CopyStates(Arc<Mutex<Option<States>>>);

impl CopyStates {
    /// As it was right after copying, before any session.
    pub fn put_back_copied(&self) -> Result<(), PutBackError> {
        self.with(States::put_back_copied)
    }

    /// Notes that a session has loaded the project, for `put_back_loaded`.
    pub fn note_loaded(&self) -> Result<(), PutBackError> {
        self.with(States::note_loaded)
    }

    /// As `note_loaded`, also for these folders outside of the copy, which are then a part of it for
    /// `put_back_loaded` and `changed`. Those of an earlier call stay.
    pub fn note_loaded_with(&self, folders: &[PathBuf]) -> Result<(), PutBackError> {
        self.with(|states| states.note_loaded_with(folders))
    }

    /// As it was when a session had loaded the project.
    pub fn put_back_loaded(&self) -> Result<(), PutBackError> {
        self.with(States::put_back_loaded)
    }

    /// The first place where the copy is no longer as `put_back_loaded` makes it, relative to the
    /// copy, or the full path when it is in another folder. Also something that was only there for a
    /// moment, since that changes the date of its folder. Changes nothing.
    pub fn changed(&self) -> Result<Option<PathBuf>, PutBackError> {
        self.with(States::changed)
    }

    fn with<T: Default>(
        &self,
        work: impl FnOnce(&mut States) -> Result<T, PutBackError>,
    ) -> Result<T, PutBackError> {
        // Without states the sandbox is being deleted, and nobody waits for the answer.
        self.lock().as_mut().map_or(Ok(T::default()), work)
    }

    fn lock(&self) -> MutexGuard<'_, Option<States>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Sandbox {
    /// Copies the project below `$XDG_CACHE_HOME`, else `~/.cache`. Blocking: the caller
    /// decides which thread it runs on.
    pub fn create(project: &Project, exclude: &[String]) -> Result<Sandbox, SetupError> {
        let cache = cache_folder().map_err(SetupError::SandboxProblem)?;
        Sandbox::create_in(project, exclude, &cache)
    }

    /// As `create`, with the cache folder given, so tests never touch the real one.
    pub fn create_in(
        project: &Project,
        exclude: &[String],
        cache: &Path,
    ) -> Result<Sandbox, SetupError> {
        let began = Instant::now();
        let problem = |text: String| SetupError::SandboxProblem(text);
        let copy_root =
            project
                .copy_root
                .canonicalize()
                .map_err(|source| SetupError::CopyFailed {
                    path: project.copy_root.clone(),
                    source,
                })?;
        let root_rel = relative_to(&project.root, &copy_root).ok_or_else(|| {
            problem(format!(
                "{} is not inside {}",
                project.root.display(),
                copy_root.display()
            ))
        })?;
        let file_rel = relative_to(&project.file, &copy_root).ok_or_else(|| {
            problem(format!(
                "{} is not inside {}",
                project.file.display(),
                copy_root.display()
            ))
        })?;
        let rules = Rules::new(exclude);
        if rules.excludes_path(&copy_root, &file_rel) {
            return Err(problem(format!(
                "{} is the file to audit, but it would not be copied: it lies in a folder Chaos always leaves out ({}), or it matches `exclude` [{}]. Change the setting or audit another file.",
                project.file.display(),
                NOT_COPIED.join(", "),
                exclude.join(", ")
            )));
        }

        let sandboxes = prepare_sandboxes_dir(cache)?;
        remove_unused(&sandboxes, "the sandbox");
        remove_left_behind(cache);
        let (folder, lock) = make_unique_folder(&sandboxes)?;
        let mut sandbox = Sandbox {
            cache: cache.to_path_buf(),
            made: Made::default(),
            contents: CopySize::default(),
            left_out: Vec::new(),
            states: CopyStates(Arc::default()),
            _lock: lock,
            deleted: false,
            copy: folder.join(COPY_DIR),
            runtime: folder.join(RUNTIME_DIR),
            opened_runtime: None,
            root: folder.join(COPY_DIR).join(&root_rel),
            original_copy_root: copy_root.clone(),
            folder,
        };
        // From here on a failure drops `sandbox`, which deletes what was made.
        let longest = sandbox.runtime.as_os_str().len() + 1 + SOCKET_NAME_ROOM;
        if longest > SOCKET_LIMIT {
            return Err(problem(format!(
                "the runtime folder {} is too long for a Unix socket ({longest} bytes with a file name, at most {SOCKET_LIMIT} are allowed). Set XDG_CACHE_HOME to a folder with a shorter path.",
                sandbox.runtime.display()
            )));
        }
        let private = |path: &Path| {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|e| problem(format!("cannot create {}: {e}", path.display())))
        };
        private(&sandbox.runtime)?;
        let runtime = Runtime::open(&sandbox.runtime)
            .map_err(|e| problem(format!("cannot open {}: {e}", sandbox.runtime.display())))?;
        sandbox.opened_runtime = Some(runtime);
        let is_node = Language::of(&project.file) == Some(Language::TypeScript);
        let runs = sandboxes.with_file_name(RUNS_DIR);
        let packages = (Language::of(&project.file) == Some(Language::Php)).then(|| {
            let choice = Choice {
                rules: &rules,
                node: false,
                built: None,
                sandboxes: &sandboxes,
                runs: &runs,
            };
            Packages::find(&choice, &copy_root)
        });
        if let Some(packages) = &packages {
            packages.check()?;
        }
        let copier = Copier {
            copy_root: &copy_root,
            dest_root: &sandbox.copy,
            rules: &rules,
            sandboxes: &sandboxes,
            runs,
            node: is_node,
            built: built_in(project),
            packages,
            made: Mutex::new(BTreeMap::new()),
            own_code: if is_node {
                OwnCode::of(&copy_root)
            } else {
                OwnCode::WithoutPackageJson
            },
            written: AtomicU64::new(0),
            folders: Mutex::new(BTreeMap::new()),
            left_out: Mutex::default(),
        };
        let copied = copier.copy_tree()?;
        let bytes = copier.written.into_inner();
        sandbox.left_out = copier.left_out.into_inner().unwrap_or_default();
        sandbox.contents = CopySize::from_folders(copier.folders.into_inner().unwrap_or_default());
        match fs::symlink_metadata(sandbox.copy.join(&file_rel)) {
            Ok(meta) if meta.is_file() => {}
            _ => {
                return Err(problem(format!(
                    "{} is the file to audit, but it did not reach the copy. It must be a regular file.",
                    project.file.display()
                )));
            }
        }
        let states = States::new(
            &sandbox.folder,
            COPY_DIR,
            &copy_root,
            &sandbox.runtime,
            copied,
        );
        let states = states.map_err(|e| {
            let runtime = sandbox.runtime.display();
            problem(format!(
                "cannot keep the state of the copy in {runtime}: {e}"
            ))
        })?;
        *sandbox.states.lock() = Some(states);
        sandbox.made = Made {
            bytes,
            took: began.elapsed(),
        };
        Ok(sandbox)
    }

    /// The cache folder that this sandbox is in.
    pub fn cache(&self) -> &Path {
        &self.cache
    }

    pub fn made(&self) -> Made {
        self.made
    }

    /// A line for the person when the copy is large, naming its biggest folders, so that
    /// they can list what the tests do not need in `exclude`.
    pub fn large_copy_note(&self) -> Option<String> {
        self.copy_note_over(LARGE_COPY)
    }

    /// Folders that a runner could find test files in and that are only in the project.
    pub fn left_out(&self) -> &[PathBuf] {
        &self.left_out
    }

    /// As `large_copy_note`, for a copy above `limit` bytes. Tests lower the limit.
    pub fn copy_note_over(&self, limit: u64) -> Option<String> {
        self.contents.note(limit)
    }

    /// How many bytes can still be written where the sandboxes are.
    pub fn free_space(&self) -> io::Result<u64> {
        free_space(&self.folder)
    }

    /// A file of the project that was changed between the making of this copy and `other`,
    /// so that tests can do something else in each.
    pub fn changed_between(&self, other: &Sandbox) -> Option<PathBuf> {
        let (one, two) = (self.states.lock(), other.states.lock());
        let changed = one.as_ref()?.changed_between(two.as_ref()?)?;
        Some(self.original_copy_root.join(changed))
    }

    pub fn states(&self) -> CopyStates {
        self.states.clone()
    }

    /// The place in the copy that matches `Project::root`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The copy of all that `Project::copy_root` holds.
    pub(crate) fn copy(&self) -> &Path {
        &self.copy
    }

    /// For sockets and other files of the run. Not part of the copy.
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime
    }

    /// The runtime folder, to make and delete things in it whatever the tests did to its path.
    pub fn runtime(&self) -> &Runtime {
        let runtime = self.opened_runtime.as_ref();
        runtime.expect("it was opened when the sandbox was made")
    }

    /// The socket path for `name` in the runtime folder, refused when it is too long.
    pub fn socket_path(&self, name: &str) -> Result<PathBuf, SetupError> {
        let path = self.runtime.join(name);
        if path.as_os_str().len() > SOCKET_LIMIT {
            return Err(SetupError::SandboxProblem(format!(
                "the socket path {} is longer than {SOCKET_LIMIT} bytes. Set XDG_CACHE_HOME to a folder with a shorter path.",
                path.display()
            )));
        }
        Ok(path)
    }

    /// Where a path of the original project lies in the copy. A path outside
    /// `Project::copy_root` is returned as it is.
    pub fn path_of(&self, original: &Path) -> PathBuf {
        match relative_to(original, &self.original_copy_root) {
            Some(rel) => self.copy.join(rel),
            None => original.to_path_buf(),
        }
    }

    /// Gives the copy of `original` the contents `source`, with the mode of the original.
    /// The entry is removed first, so a link or a hard link is never written through.
    pub fn replace_file(&self, original: &Path, source: &str) -> io::Result<()> {
        let outside = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is not inside {}, so it is not replaced",
                    original.display(),
                    self.original_copy_root.display()
                ),
            )
        };
        let rel = relative_to(original, &self.original_copy_root).ok_or_else(outside)?;
        let parts: Vec<&OsStr> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        let Some((name, dirs)) = parts.split_last() else {
            return Err(outside());
        };
        let mode = fs::metadata(original)?.permissions().mode() & 0o777;

        // Every folder is opened without following links, so a link in the copy that leads
        // to the original, such as one to `.venv`, can never be written through. Nor can a
        // mount.
        let mut dir = open_plain_dir(libc::AT_FDCWD, &self.folder)?;
        for part in [OsStr::new(COPY_DIR)].iter().chain(dirs) {
            dir = open_checked(dir.as_raw_fd(), &c_string(part), DIR_FLAGS)?;
        }
        let name = c_string(name);
        // A folder without write permission has to take the new entry anyway.
        let dir_mode = fstat(dir.as_raw_fd())?.st_mode as u32 & 0o7777;
        let widened = dir_mode & 0o200 == 0;
        if widened {
            fchmod(dir.as_raw_fd(), dir_mode | 0o200)?;
        }
        let result = (|| {
            // SAFETY: `dir` is an open folder and `name` is a valid C string.
            let removed = unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
            if removed != 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
            }
            let fd = openat(
                dir.as_raw_fd(),
                &name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )?;
            let mut file = fs::File::from(fd);
            file.write_all(source.as_bytes())?;
            file.set_permissions(fs::Permissions::from_mode(mode))
        })();
        if widened {
            let _ = fchmod(dir.as_raw_fd(), dir_mode);
        }
        result
    }
}

impl Sandbox {
    /// Deletes the sandbox now. When something stays, which is named on stderr too, this
    /// returns the folder, so that a caller without a stderr can say where it is.
    pub fn delete(mut self) -> Option<PathBuf> {
        self.remove().then(|| self.folder.clone())
    }

    /// Whether something was left behind.
    fn remove(&mut self) -> bool {
        self.deleted = true;
        // Waits for a thread that is still putting the copy back.
        self.states.lock().take();
        match remove_tree(&self.folder) {
            Ok(()) => false,
            Err(e) => {
                report("the sandbox", &self.folder, &e);
                true
            }
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if !self.deleted {
            self.remove();
        }
    }
}

/// How many bytes can still be written where `folder` is.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn free_space(folder: &Path) -> io::Result<u64> {
    let path = c_string(folder.as_os_str());
    // SAFETY: zeroes are valid for this plain structure.
    let mut answer: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is a valid C string and `answer` a valid place to write to.
    if unsafe { libc::statvfs(path.as_ptr(), &mut answer) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((answer.f_bavail as u64).saturating_mul(answer.f_frsize as u64))
}

/// The path below `base` as normal components only, `None` when it is not inside it or
/// has a `..` or `.` part, which could point out of the copy.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(base).ok()?;
    rel.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| rel.to_path_buf())
}

/// Which entries are left out of the copy. The test selection walks the project with the
/// same rules, so it never reads a file that the sandbox does not have.
pub(crate) struct Rules {
    /// `exclude` entries, each split into its path parts.
    exclude: Vec<Vec<OsString>>,
}

impl Rules {
    pub(crate) fn new(exclude: &[String]) -> Rules {
        let exclude = exclude
            .iter()
            .map(|entry| {
                entry
                    .split(['/', '\\'])
                    .filter(|part| !part.is_empty() && *part != ".")
                    .map(OsString::from)
                    .collect::<Vec<_>>()
            })
            .filter(|parts| !parts.is_empty())
            .collect();
        Rules { exclude }
    }

    /// True when the copy leaves this entry out: `rel` is its path below the copied folder
    /// and `path` the real one. A virtual environment or build folder is recognised by what
    /// it holds, so that check needs the real path.
    pub(crate) fn skips(&self, rel: &Path, path: &Path, is_dir: bool) -> bool {
        self.excludes_names(rel) || (is_dir && is_environment_folder(path))
    }

    /// As `skips`, for an entry of a folder that is copied, so that only its own name is left
    /// to judge. The folders around it can have a fixed name: own code in `node_modules`.
    fn skips_entry(&self, rel: &Path, path: &Path, is_dir: bool) -> bool {
        let is_fixed = |name: &OsStr| NOT_COPIED.iter().any(|n| name == *n);
        rel.file_name().is_some_and(is_fixed)
            || self.is_excluded(rel)
            || (is_dir && is_environment_folder(path))
    }

    /// True when a part of the path is one of the fixed names, or the parts of an `exclude`
    /// entry stand next to each other. Whole parts only, so `log` does not match `logic.py`.
    fn excludes_names(&self, rel: &Path) -> bool {
        let parts: Vec<&OsStr> = rel.iter().collect();
        if parts
            .iter()
            .any(|p| NOT_COPIED.iter().any(|n| OsStr::new(n) == *p))
        {
            return true;
        }
        self.is_excluded(rel)
    }

    fn is_excluded(&self, rel: &Path) -> bool {
        let parts: Vec<&OsStr> = rel.iter().collect();
        self.exclude.iter().any(|entry| {
            parts
                .windows(entry.len())
                .any(|w| w.iter().zip(entry).all(|(a, b)| *a == b.as_os_str()))
        })
    }

    /// As `excludes_names`, and also true when a folder on the way is a virtual environment
    /// or a build folder. `root` is where `rel` starts.
    pub(crate) fn excludes_path(&self, root: &Path, rel: &Path) -> bool {
        if self.excludes_names(rel) {
            return true;
        }
        let mut folder = root.to_path_buf();
        rel.iter().any(|part| {
            folder.push(part);
            is_environment_folder(&folder)
        })
    }
}

/// A virtual environment holds `pyvenv.cfg`, whatever its name. `target` holds a
/// `CACHEDIR.TAG` when cargo built it, and is a package otherwise.
fn is_environment_folder(folder: &Path) -> bool {
    let has = |name: &str| fs::symlink_metadata(folder.join(name)).is_ok();
    has("pyvenv.cfg") || (folder.file_name() == Some(OsStr::new("target")) && has("CACHEDIR.TAG"))
}

/// The folder in the cache that has a file for each saved run, see `runs.rs`.
pub(crate) const RUNS_DIR: &str = "runs";

/// Where Chaos keeps its own folder, `chaos`.
pub(crate) fn cache_folder() -> Result<PathBuf, String> {
    let xdg = std::env::var_os("XDG_CACHE_HOME");
    cache_base_from(xdg, home_folder(), passwd_home).ok_or_else(|| {
        "there is no cache folder: neither XDG_CACHE_HOME nor a home folder is known".to_string()
    })
}

/// Where the cache lives: `XDG_CACHE_HOME`, else `.cache` in the home folder. A relative
/// path from either is ignored, since it would depend on where Chaos was started.
fn cache_base_from(
    xdg: Option<OsString>,
    home: Option<PathBuf>,
    lookup: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let xdg = xdg.map(PathBuf::from).filter(|p| p.is_absolute());
    xdg.or_else(|| {
        home.filter(|h| h.is_absolute())
            .or_else(lookup)
            .map(|h| h.join(".cache"))
    })
}

struct Copier<'a> {
    copy_root: &'a Path,
    dest_root: &'a Path,
    rules: &'a Rules,
    /// Where all sandboxes live. When it lies inside the project it is not copied, or a
    /// sandbox would hold a copy of itself.
    sandboxes: &'a Path,
    /// The saved runs next to them, which other audits write to meanwhile.
    runs: PathBuf,
    /// Whether the tests run in Node and need `node_modules`.
    node: bool,
    /// See `built_in`.
    built: Option<PathBuf>,
    /// What the links of a PHP project lead to, `None` for any other project.
    packages: Option<Packages>,
    /// The real folders made for what `node_modules` leads to, by the place they stand for.
    made: Mutex<BTreeMap<PathBuf, PathBuf>>,
    own_code: OwnCode,
    /// Bytes that were copied and not shared with the original.
    written: AtomicU64,
    /// The size of the files in each folder at the top of the copy, `.` for those in the
    /// top itself.
    folders: Mutex<BTreeMap<OsString, u64>>,
    /// See `Sandbox::left_out`.
    left_out: Mutex<Vec<PathBuf>>,
}

/// A copy above this many bytes is worth a note.
const LARGE_COPY: u64 = 500 * 1024 * 1024;

/// How much the copy holds, as the sizes of the files, shared with the original or not.
#[derive(Debug, Default)]
struct CopySize {
    total: u64,
    /// The three biggest folders at the top of the copy.
    biggest: Vec<(String, u64)>,
}

impl CopySize {
    fn from_folders(folders: BTreeMap<OsString, u64>) -> CopySize {
        let total = folders.values().sum();
        let mut all: Vec<(String, u64)> = folders
            .into_iter()
            .map(|(name, bytes)| (name.to_string_lossy().into_owned(), bytes))
            .collect();
        // The name settles a tie, so the note does not change from run to run.
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.truncate(3);
        CopySize {
            total,
            biggest: all,
        }
    }

    fn note(&self, limit: u64) -> Option<String> {
        if self.total <= limit {
            return None;
        }
        let named: Vec<String> = self
            .biggest
            .iter()
            .map(|(name, bytes)| format!("{name} ({} MB)", bytes / (1024 * 1024)))
            .collect();
        Some(format!(
            "The copy of your project is {} MB, and every worker has one. The biggest folders are {}. List those the tests do not need in `exclude`.",
            self.total / (1024 * 1024),
            named.join(", ")
        ))
    }
}

/// What the copy does with an entry of a folder that it copies. The fingerprint asks the same, so
/// that it reads what the copy holds and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Copied {
    Yes,
    /// The `node_modules` of a Node project, which the copy makes of links, see `packages`.
    Modules,
    /// Left out. `tests_there` when it is a folder a runner could find test files in.
    No {
        tests_there: bool,
    },
}

/// What decides which entries are copied.
pub(crate) struct Choice<'a> {
    pub rules: &'a Rules,
    /// Whether the tests run in Node.
    pub node: bool,
    /// See `built_in`.
    pub built: Option<&'a Path>,
    /// Where all sandboxes live, and the saved runs next to them. Never copied: other audits
    /// write there.
    pub sandboxes: &'a Path,
    pub runs: &'a Path,
}

impl Choice<'_> {
    /// For the entry at `path`, which is `rel` below the folder that is copied.
    pub(crate) fn of(&self, path: &Path, rel: &Path, kind: fs::FileType) -> Copied {
        let name = rel.file_name().unwrap_or_default();
        if self.node && name == packages::MODULES {
            return Copied::Modules;
        }
        let is_skipped = self.rules.skips_entry(rel, path, kind.is_dir());
        let is_builds = name == BUILDS_DIR && path.parent() == self.runs.parent();
        let is_own = path == self.sandboxes || path == self.runs || is_builds;
        let is_built = self.built == Some(path);
        if !is_skipped && !is_own && !is_built && !(self.node && packages::is_store(rel)) {
            return Copied::Yes;
        }
        let is_history = [".git", ".hg"].iter().any(|history| name == *history);
        let tests_there =
            is_skipped && self.node && kind.is_dir() && !is_history && !self.rules.is_excluded(rel);
        Copied::No { tests_there }
    }
}

/// The folder in which a Rust project is built when it says so itself. It is left out like a
/// `target`, and it can have any name.
pub(crate) fn built_in(project: &Project) -> Option<PathBuf> {
    let is_rust = Language::of(&project.file) == Some(Language::Rust);
    is_rust.then(|| target_folder(project))?
}

/// `<cache>/chaos/sandboxes` and `<cache>/chaos/runs` as a copy compares them, made or not: the
/// real path of the nearest folder that exists, with the rest of the path after it.
pub(crate) fn own_places(cache: &Path) -> (PathBuf, PathBuf) {
    let place = |name: &str| {
        let path = cache.join("chaos").join(name);
        let found = path
            .ancestors()
            .find_map(|above| Some((above, above.canonicalize().ok()?)));
        match found {
            Some((above, real)) => real.join(path.strip_prefix(above).unwrap_or(Path::new(""))),
            None => path,
        }
    };
    (place("sandboxes"), place(RUNS_DIR))
}

impl Copier<'_> {
    fn choice(&self) -> Choice<'_> {
        Choice {
            rules: self.rules,
            node: self.node,
            built: self.built.as_deref(),
            sandboxes: self.sandboxes,
            runs: &self.runs,
        }
    }

    fn copy_tree(&self) -> Result<Node, SetupError> {
        let meta = fs::metadata(self.copy_root).map_err(|e| self.failed(self.copy_root, e))?;
        self.copy_dir(self.copy_root, self.dest_root, Path::new(""), &meta)
    }

    /// Adds the size of a copied file to the folder at the top of the copy that holds it.
    fn count(&self, rel: &Path, entry: &fs::DirEntry) {
        let Ok(meta) = entry.metadata() else {
            return;
        };
        let mut parts = rel.components();
        let top = match (parts.next(), parts.next()) {
            (Some(first), Some(_)) => first.as_os_str().to_os_string(),
            _ => OsString::from("."),
        };
        let mut folders = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
        *folders.entry(top).or_insert(0) += meta.len();
    }

    fn failed(&self, path: &Path, source: io::Error) -> SetupError {
        copy_error(path, self.sandboxes, source)
    }

    fn copy_dir(
        &self,
        src: &Path,
        dst: &Path,
        rel: &Path,
        meta: &fs::Metadata,
    ) -> Result<Node, SetupError> {
        // Created owner-only and opened up to the original's mode at the end, so a folder
        // without write permission still takes its content.
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dst)
            .map_err(|e| self.failed(dst, e))?;
        let entries = fs::read_dir(src).map_err(|e| self.failed(src, e))?;
        let mut children = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|e| self.failed(src, e))?;
            let path = entry.path();
            let rel = rel.join(entry.file_name());
            let target = dst.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| self.failed(&path, e))?;
            match self.choice().of(&path, &rel, kind) {
                Copied::Yes => {}
                Copied::Modules => {
                    let node = self.copy_modules(&path, &target)?;
                    children.extend(node.map(|node| (c_string(&entry.file_name()), node)));
                    continue;
                }
                Copied::No { tests_there } => {
                    if tests_there {
                        let mut left_out =
                            self.left_out.lock().unwrap_or_else(PoisonError::into_inner);
                        left_out.push(path);
                    }
                    continue;
                }
            }
            let node = if kind.is_symlink() {
                match &self.packages {
                    Some(packages) => self.copy_php_link(packages, &path, &target, &rel)?,
                    None => Some(self.copy_link(&path, &target, &rel)?),
                }
            } else if kind.is_dir() {
                let meta = entry.metadata().map_err(|e| self.failed(&path, e))?;
                Some(self.copy_dir(&path, &target, &rel, &meta)?)
            } else if kind.is_file() {
                let node =
                    copy_file(&path, &target, &self.written).map_err(|e| self.failed(&path, e))?;
                if node.is_some() {
                    self.count(&rel, &entry);
                }
                node
            } else {
                // Sockets, FIFOs and devices have no content to copy.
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

    fn copy_link(&self, src: &Path, dst: &Path, rel: &Path) -> Result<Node, SetupError> {
        let text = fs::read_link(src).map_err(|e| self.failed(src, e))?;
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let new_text = self.link_text(src, &text, parent_rel);
        let stamp = symlink(&new_text, dst)
            .and_then(|()| Stamp::of_path(dst))
            .map_err(|e| self.failed(src, e))?;
        let holds = Holds::Link(c_string(new_text.as_os_str()));
        Ok(Node { stamp, holds })
    }

    /// What the copy of a link points to. A link to a place in the project points to the
    /// matching place in the copy, also when nothing is there, so a write through it cannot
    /// reach the original. Only a virtual environment and `node_modules` are used from where
    /// they are, and the latter only when the copy has none of its own. A link to somewhere
    /// else keeps pointing to the same real place, which for a relative link means an
    /// absolute path, since the relative one would not resolve after the move.
    fn link_text(&self, src: &Path, text: &Path, parent_rel: &Path) -> PathBuf {
        // Loops and unreadable links cannot be resolved, and are copied as they are.
        let Some(real) = resolve_loose(src) else {
            return text.to_path_buf();
        };
        let inside = relative_to(&real, self.copy_root)
            .filter(|rel| self.node || !in_modules(rel))
            .filter(|rel| !self.in_virtual_environment(rel) && !real.starts_with(self.sandboxes));
        match inside {
            Some(target_rel) if text.is_relative() => relative_path(parent_rel, &target_rel),
            Some(target_rel) => self.dest_root.join(target_rel),
            None if text.is_relative() => src.parent().unwrap_or(Path::new("/")).join(text),
            None => text.to_path_buf(),
        }
    }

    /// True when the place is in a virtual environment or in `node_modules`, the two that
    /// are used from where they are. A build folder is left out of the copy like them, but
    /// tests may write there, so a link into it must not reach the original.
    fn is_environment(&self, rel: &Path) -> bool {
        in_modules(rel) || self.in_virtual_environment(rel)
    }

    fn in_virtual_environment(&self, rel: &Path) -> bool {
        let mut folder = self.copy_root.to_path_buf();
        rel.iter().any(|part| {
            folder.push(part);
            fs::symlink_metadata(folder.join("pyvenv.cfg")).is_ok()
        })
    }
}

fn in_modules(rel: &Path) -> bool {
    rel.iter().any(|part| part == packages::MODULES)
}

/// Follows a link as far as it leads, also over parts that do not exist yet and through
/// chains of broken links, which `canonicalize` cannot do. `None` for a loop.
fn resolve_loose(link: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::from("/");
    let mut pending: VecDeque<OsString> = link
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect();
    let mut hops = 0;
    while let Some(part) = pending.pop_front() {
        if part == ".." {
            resolved.pop();
            continue;
        }
        let next = resolved.join(&part);
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > 40 {
                    return None;
                }
                let text = fs::read_link(&next).ok()?;
                if text.is_absolute() {
                    resolved = PathBuf::from("/");
                }
                for c in text.components().rev() {
                    match c {
                        Component::Normal(n) => pending.push_front(n.to_os_string()),
                        Component::ParentDir => pending.push_front("..".into()),
                        _ => {}
                    }
                }
            }
            Ok(_) => resolved = next,
            Err(e) if e.kind() == io::ErrorKind::NotFound => resolved = next,
            Err(_) => return None,
        }
    }
    Some(resolved)
}

/// A failed copy. A full disk is the one cause the person can do something about.
fn copy_error(path: &Path, sandboxes: &Path, source: io::Error) -> SetupError {
    if matches!(source.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
        return SetupError::SandboxProblem(format!(
            "the disk is full: there was no room to copy {} into {}. Free space there, add large folders to `exclude`, or set XDG_CACHE_HOME to a folder on a bigger disk.",
            path.display(),
            sandboxes.display()
        ));
    }
    SetupError::CopyFailed {
        path: path.to_path_buf(),
        source,
    }
}

/// The relative path that leads from the folder `from` to `to`, both relative to the same
/// root.
fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<_> = from.iter().collect();
    let to: Vec<_> = to.iter().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for part in &to[common..] {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Copies one regular file with its mode, as a copy-on-write clone where the file system
/// has them, else by reading and writing. Opened without following links.
/// `None` when it is not a regular file after all.
fn copy_file(src: &Path, dst: &Path, written: &AtomicU64) -> io::Result<Option<Node>> {
    // Non-blocking, so a FIFO that took the place of the file since the listing is no trap.
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(src)?;
    let meta = input.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }
    // From before reading, so that a change while it is read shows too.
    let contents = Contents {
        kept: None,
        stamp: Stamp::of_file(&input)?,
    };
    let copied = |stamp| {
        let holds = Holds::File(contents);
        Some(Node { stamp, holds })
    };
    let mode = meta.mode() & 0o777;
    #[cfg(target_os = "macos")]
    {
        let from = remove::c_string(src.as_os_str());
        let to = remove::c_string(dst.as_os_str());
        // CLONE_NOFOLLOW is 1. The clone keeps the mode of the source.
        // SAFETY: both are valid C strings that live through the call.
        if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 1) } == 0 {
            return Stamp::of_path(dst).map(copied);
        }
    }
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dst)?;
    if !clone_range(&input, &output) {
        let bytes = io::copy(&mut input, &mut output)?;
        // Also the smallest file takes a block.
        written.fetch_add(bytes.next_multiple_of(4096), Ordering::Relaxed);
    }
    output.set_permissions(fs::Permissions::from_mode(mode))?;
    Stamp::of_file(&output).map(copied)
}

/// FICLONE exists on btrfs, XFS and others. Where the request number differs by
/// architecture, or the file system cannot do it, the answer is no and the caller copies.
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64"
    )
))]
fn clone_range(input: &fs::File, output: &fs::File) -> bool {
    const FICLONE: u32 = 0x4004_9409;
    // SAFETY: both descriptors are open for the whole call.
    unsafe { libc::ioctl(output.as_raw_fd(), FICLONE as _, input.as_raw_fd()) == 0 }
}

#[cfg(not(all(
    target_os = "linux",
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv64"
    )
)))]
fn clone_range(_input: &fs::File, _output: &fs::File) -> bool {
    false
}

/// `<cache>/chaos/sandboxes`.
fn prepare_sandboxes_dir(cache: &Path) -> Result<PathBuf, SetupError> {
    own_folder(cache, "sandboxes").map_err(SetupError::SandboxProblem)
}

/// `<cache>/chaos/<name>`, made owner-only and resolved to its real path. The two folders
/// Chaos owns must be real folders of this user that nobody else can write to, since
/// what is below them is deleted later. Links higher up are the user's own choice.
pub(crate) fn own_folder(cache: &Path, name: &str) -> Result<PathBuf, String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(cache)
        .map_err(|e| format!("cannot create {}: {e}", cache.display()))?;
    let mut dir = cache.to_path_buf();
    for part in ["chaos", name] {
        dir.push(part);
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("cannot create {}: {e}", dir.display())),
        }
        let meta =
            fs::symlink_metadata(&dir).map_err(|e| format!("cannot use {}: {e}", dir.display()))?;
        // SAFETY: no arguments, no failure.
        let me = unsafe { libc::getuid() };
        let reason = if meta.file_type().is_symlink() {
            Some("is a link")
        } else if !meta.is_dir() {
            Some("is not a folder")
        } else if meta.uid() != me {
            Some("belongs to another user")
        } else if meta.mode() & 0o022 != 0 {
            Some("can be written to by others")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(format!(
                "{} {reason}, so Chaos does not keep {name} in it. Fix it, or set XDG_CACHE_HOME to another folder.",
                dir.display()
            ));
        }
    }
    dir.canonicalize()
        .map_err(|e| format!("cannot use {}: {e}", dir.display()))
}

/// A new sandbox or build folder with its lock file, locked. The lock is taken before anyone else
/// can, and checked to still be the file in the folder, since a cleaner that was faster may
/// have deleted it.
pub(crate) fn make_unique_folder(sandboxes: &Path) -> Result<(PathBuf, fs::File), SetupError> {
    let problem = |text: String| SetupError::SandboxProblem(text);
    for _ in 0..50 {
        let folder = sandboxes.join(format!("{}-{:08x}", std::process::id(), random_u32()));
        match fs::DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(problem(format!("cannot create {}: {e}", folder.display())));
            }
        }
        let lock = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(folder.join(LOCK_FILE));
        let lock = match lock {
            Ok(lock) => lock,
            Err(e) => {
                let _ = fs::remove_dir(&folder);
                return Err(problem(format!(
                    "cannot create the lock file in {}: {e}",
                    folder.display()
                )));
            }
        };
        match lock_exclusive(&lock) {
            // Checked after the lock is taken: a cleaner that was faster may have deleted
            // the file, and then the lock is on a file nobody can find.
            Ok(true) if lock.metadata().is_ok_and(|m| m.nlink() > 0) => {
                return Ok((folder, lock));
            }
            // Somebody else got there first: try another name.
            Ok(_) => {}
            Err(e) => {
                let _ = fs::remove_file(folder.join(LOCK_FILE));
                let _ = fs::remove_dir(&folder);
                return Err(problem(format!(
                    "cannot lock {}: {e}. The file system may not support file locks, so set XDG_CACHE_HOME to a folder on a local disk.",
                    folder.display()
                )));
            }
        }
    }
    Err(problem(format!(
        "no free sandbox name in {}",
        sandboxes.display()
    )))
}

pub(crate) fn random_u32() -> u32 {
    use std::io::Read;
    let mut bytes = [0u8; 4];
    if fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok()
    {
        return u32::from_le_bytes(bytes);
    }
    // Only a collision check follows, so the clock is enough as a fallback.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    nanos ^ std::process::id().rotate_left(16)
}

#[cfg(test)]
mod tests;
