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

use crate::config::{home_folder, passwd_home};
use crate::project::{Project, SetupError};
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};

/// Never copied, wherever they are in the project.
const NOT_COPIED: [&str; 12] = [
    ".git",
    ".hg",
    "venv",
    ".venv",
    "node_modules",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    "target",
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
}

impl Sandbox {
    /// Copies the project below `$XDG_CACHE_HOME`, else `~/.cache`. Blocking: the caller
    /// decides which thread it runs on.
    pub fn create(project: &Project, exclude: &[String]) -> Result<Sandbox, SetupError> {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home_folder().or_else(passwd_home).map(|h| h.join(".cache")))
            .ok_or_else(|| {
                SetupError::SandboxProblem(
                    "there is no cache folder: neither XDG_CACHE_HOME nor a home folder is known"
                        .to_string(),
                )
            })?;
        Sandbox::create_in(project, exclude, &cache)
    }

    /// As `create`, with the cache folder given, so tests never touch the real one.
    pub fn create_in(
        project: &Project,
        exclude: &[String],
        cache: &Path,
    ) -> Result<Sandbox, SetupError> {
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
        if rules.excludes(&file_rel) {
            return Err(problem(format!(
                "{} is the file to audit, but it would not be copied: it lies in a folder Chaos always leaves out ({}), or it matches `exclude` [{}]. Change `exclude` or audit another file.",
                project.file.display(),
                NOT_COPIED.join(", "),
                exclude.join(", ")
            )));
        }

        let sandboxes = prepare_sandboxes_dir(cache)?;
        remove_dead(&sandboxes);
        let folder = make_unique_folder(&sandboxes)?;
        let sandbox = Sandbox {
            copy: folder.join(COPY_DIR),
            runtime: folder.join(RUNTIME_DIR),
            root: folder.join(COPY_DIR).join(&root_rel),
            original_copy_root: copy_root.clone(),
            folder,
        };
        // From here on a failure drops `sandbox`, which deletes what was made.
        let longest = sandbox.runtime.as_os_str().len() + 1 + SOCKET_NAME_ROOM;
        if longest > SOCKET_LIMIT {
            return Err(problem(format!(
                "the runtime folder {} is too long for a Unix socket ({longest} bytes with a file name, at most {SOCKET_LIMIT} are allowed). Set XDG_CACHE_HOME to a shorter folder, for example /tmp/chaos-cache.",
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
        Copier {
            copy_root: &copy_root,
            dest_root: &sandbox.copy,
            rules: &rules,
            sandboxes: &sandboxes,
        }
        .copy_tree()?;
        match fs::symlink_metadata(sandbox.copy.join(&file_rel)) {
            Ok(meta) if meta.is_file() => {}
            _ => {
                return Err(problem(format!(
                    "{} is the file to audit, but it did not reach the copy. It must be a regular file.",
                    project.file.display()
                )));
            }
        }
        Ok(sandbox)
    }

    /// The place in the copy that matches `Project::root`.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// For sockets and other files of the run. Not part of the copy.
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime
    }

    /// The socket path for `name` in the runtime folder, refused when it is too long.
    pub fn socket_path(&self, name: &str) -> Result<PathBuf, SetupError> {
        let path = self.runtime.join(name);
        if path.as_os_str().len() > SOCKET_LIMIT {
            return Err(SetupError::SandboxProblem(format!(
                "the socket path {} is longer than {SOCKET_LIMIT} bytes. Set XDG_CACHE_HOME to a shorter folder.",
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
        let mode = fs::metadata(original)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o644);

        // Every folder is opened without following links, so a link in the copy that leads
        // to the original, such as one to `.venv`, can never be written through.
        let mut dir = open_dir(libc::AT_FDCWD, &self.copy)?;
        for part in dirs {
            dir = open_dir(dir.as_raw_fd(), Path::new(part))?;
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

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = remove_tree(&self.folder);
    }
}

/// The path below `base` as normal components only, `None` when it is not inside it or
/// has a `..` or `.` part, which could point out of the copy.
fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(base).ok()?;
    rel.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| rel.to_path_buf())
}

/// Which entries are left out of the copy.
struct Rules {
    /// `exclude` entries, each split into its path parts.
    exclude: Vec<Vec<OsString>>,
}

impl Rules {
    fn new(exclude: &[String]) -> Rules {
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

    /// True when the path, relative to the copied folder, has a fixed name among its parts
    /// or has all parts of an `exclude` entry next to each other. Whole parts only, so
    /// `log` does not match `logic.py`.
    fn excludes(&self, rel: &Path) -> bool {
        let parts: Vec<&OsStr> = rel.iter().collect();
        if parts
            .iter()
            .any(|p| NOT_COPIED.iter().any(|n| OsStr::new(n) == *p))
        {
            return true;
        }
        self.exclude.iter().any(|entry| {
            parts
                .windows(entry.len())
                .any(|w| w.iter().zip(entry).all(|(a, b)| *a == b.as_os_str()))
        })
    }
}

struct Copier<'a> {
    copy_root: &'a Path,
    dest_root: &'a Path,
    rules: &'a Rules,
    /// Where all sandboxes live. When it lies inside the project it is not copied, or a
    /// sandbox would hold a copy of itself.
    sandboxes: &'a Path,
}

impl Copier<'_> {
    fn copy_tree(&self) -> Result<(), SetupError> {
        let meta = fs::metadata(self.copy_root).map_err(|e| self.failed(self.copy_root, e))?;
        self.copy_dir(self.copy_root, self.dest_root, Path::new(""), &meta)
    }

    fn failed(&self, path: &Path, source: io::Error) -> SetupError {
        SetupError::CopyFailed {
            path: path.to_path_buf(),
            source,
        }
    }

    fn copy_dir(
        &self,
        src: &Path,
        dst: &Path,
        rel: &Path,
        meta: &fs::Metadata,
    ) -> Result<(), SetupError> {
        // Created owner-only and opened up to the original's mode at the end, so a folder
        // without write permission still takes its content.
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dst)
            .map_err(|e| self.failed(dst, e))?;
        let entries = fs::read_dir(src).map_err(|e| self.failed(src, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| self.failed(src, e))?;
            let path = entry.path();
            let rel = rel.join(entry.file_name());
            let target = dst.join(entry.file_name());
            if self.rules.excludes(&rel) || path == self.sandboxes {
                continue;
            }
            let kind = entry.file_type().map_err(|e| self.failed(&path, e))?;
            if kind.is_symlink() {
                self.copy_link(&path, &target, &rel)?;
            } else if kind.is_dir() {
                let meta = entry.metadata().map_err(|e| self.failed(&path, e))?;
                self.copy_dir(&path, &target, &rel, &meta)?;
            } else if kind.is_file() {
                copy_file(&path, &target).map_err(|e| self.failed(&path, e))?;
            }
            // Sockets, FIFOs and devices have no content to copy.
        }
        fs::set_permissions(dst, fs::Permissions::from_mode(meta.mode() & 0o777))
            .map_err(|e| self.failed(dst, e))
    }

    fn copy_link(&self, src: &Path, dst: &Path, rel: &Path) -> Result<(), SetupError> {
        let text = fs::read_link(src).map_err(|e| self.failed(src, e))?;
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let new_text = self.link_text(src, &text, parent_rel);
        symlink(&new_text, dst).map_err(|e| self.failed(src, e))
    }

    /// What the copy of a link points to. A link to a place that is copied points to its
    /// copy. Anything else keeps pointing to the same real place, which for a relative link
    /// means an absolute path, since the relative one would not resolve after the move.
    fn link_text(&self, src: &Path, text: &Path, parent_rel: &Path) -> PathBuf {
        // Broken links and loops cannot be resolved, and are copied as they are.
        let Ok(real) = src.canonicalize() else {
            return text.to_path_buf();
        };
        let inside = relative_to(&real, self.copy_root)
            .filter(|rel| !self.rules.excludes(rel) && !real.starts_with(self.sandboxes));
        match inside {
            Some(target_rel) if text.is_relative() => relative_path(parent_rel, &target_rel),
            Some(target_rel) => self.dest_root.join(target_rel),
            None if text.is_relative() => src.parent().unwrap_or(Path::new("/")).join(text),
            None => text.to_path_buf(),
        }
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
fn copy_file(src: &Path, dst: &Path) -> io::Result<()> {
    // Non-blocking, so a FIFO that took the place of the file since the listing is no trap.
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(src)?;
    let meta = input.metadata()?;
    if !meta.is_file() {
        return Ok(());
    }
    let mode = meta.mode() & 0o777;
    #[cfg(target_os = "macos")]
    {
        let from = CString::new(src.as_os_str().as_bytes())?;
        let to = CString::new(dst.as_os_str().as_bytes())?;
        // CLONE_NOFOLLOW is 1. The clone keeps the mode of the source.
        // SAFETY: both are valid C strings that live through the call.
        if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 1) } == 0 {
            return Ok(());
        }
    }
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dst)?;
    if !clone_range(&input, &output) {
        io::copy(&mut input, &mut output)?;
    }
    output.set_permissions(fs::Permissions::from_mode(mode))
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

/// `<cache>/chaos/sandboxes`, made owner-only and resolved to its real path.
fn prepare_sandboxes_dir(cache: &Path) -> Result<PathBuf, SetupError> {
    let dir = cache.join("chaos").join("sandboxes");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| SetupError::SandboxProblem(format!("cannot create {}: {e}", dir.display())))?;
    dir.canonicalize()
        .map_err(|e| SetupError::SandboxProblem(format!("cannot use {}: {e}", dir.display())))
}

fn make_unique_folder(sandboxes: &Path) -> Result<PathBuf, SetupError> {
    for _ in 0..50 {
        let folder = sandboxes.join(format!("{}-{:08x}", std::process::id(), random_u32()));
        match fs::DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(SetupError::SandboxProblem(format!(
                    "cannot create {}: {e}",
                    folder.display()
                )));
            }
        }
    }
    Err(SetupError::SandboxProblem(format!(
        "no free sandbox name in {}",
        sandboxes.display()
    )))
}

fn random_u32() -> u32 {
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

/// Deletes the sandboxes of processes that are gone. Only a folder, not a link, directly
/// inside `sandboxes`, owned by this user and named `<pid>-<8 hex digits>`. Two processes
/// may run this at once, so a folder that vanishes meanwhile is no error.
fn remove_dead(sandboxes: &Path) {
    let Ok(entries) = fs::read_dir(sandboxes) else {
        return;
    };
    // SAFETY: no arguments, no failure.
    let me = unsafe { libc::getuid() };
    let own_pid = std::process::id();
    let mut seen = HashSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(owner_pid) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_dir() || meta.uid() != me || pid == own_pid || !seen.insert(name) {
            continue;
        }
        if process_is_gone(pid) {
            let _ = remove_tree(&entry.path());
        }
    }
}

/// The pid in a name of the form `<pid>-<8 lowercase hex digits>`.
fn owner_pid(name: &str) -> Option<u32> {
    let (pid, random) = name.split_once('-')?;
    let hex = random.len() == 8
        && random
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let digits = !pid.is_empty() && pid.len() <= 10 && pid.bytes().all(|b| b.is_ascii_digit());
    let pid: u32 = pid.parse().ok().filter(|_| hex && digits)?;
    // 0 and negative values would signal whole groups.
    (1..=i32::MAX as u32).contains(&pid).then_some(pid)
}

fn process_is_gone(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let status = unsafe { libc::kill(pid as libc::pid_t, 0) };
    // EPERM means it exists but belongs to someone else, which is alive.
    status != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

fn c_string(name: &OsStr) -> CString {
    // A file name from the file system has no NUL byte.
    CString::new(name.as_bytes()).unwrap_or_default()
}

fn open_dir(parent: libc::c_int, path: &Path) -> io::Result<OwnedFd> {
    openat(
        parent,
        &c_string(path.as_os_str()),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )
}

fn openat(parent: libc::c_int, name: &CStr, flags: libc::c_int, mode: u32) -> io::Result<OwnedFd> {
    // SAFETY: `name` is a valid C string. The descriptor is wrapped at once.
    let fd = unsafe { libc::openat(parent, name.as_ptr(), flags, mode as libc::c_uint) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is new and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn fstat(fd: libc::c_int) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` is big enough, and is read only after the call succeeded.
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { st.assume_init() })
}

fn fchmod(fd: libc::c_int, mode: u32) -> io::Result<()> {
    // SAFETY: plain call on an open descriptor.
    if unsafe { libc::fchmod(fd, mode as libc::mode_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Deletes a folder with everything in it without ever following a link, and makes
/// folders writable on the way, since tests may leave read-only ones behind.
fn remove_tree(path: &Path) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no parent folder",
        ));
    };
    let parent = open_dir(libc::AT_FDCWD, parent)?;
    remove_at(parent.as_raw_fd(), &c_string(name))
}

fn remove_at(parent: libc::c_int, name: &CStr) -> io::Result<()> {
    let gone = |e: io::Error| {
        if e.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(e)
        }
    };
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: valid pointers; the status is read only after the call succeeded.
    if unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return gone(io::Error::last_os_error());
    }
    let is_dir = unsafe { st.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFDIR;
    if !is_dir {
        // SAFETY: valid descriptor and C string.
        return if unsafe { libc::unlinkat(parent, name.as_ptr(), 0) } == 0 {
            Ok(())
        } else {
            gone(io::Error::last_os_error())
        };
    }
    let dir = match openat(
        parent,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    ) {
        Ok(dir) => dir,
        Err(e) => return gone(e),
    };
    // Needed to list and to empty it. Fails on a folder that is not ours, and then the
    // listing below reports the real problem.
    let _ = fchmod(dir.as_raw_fd(), 0o700);
    let mut first_error = None;
    for child in list(&dir)? {
        if let Err(e) = remove_at(dir.as_raw_fd(), &child) {
            first_error.get_or_insert(e);
        }
    }
    drop(dir);
    if let Some(e) = first_error {
        return Err(e);
    }
    // SAFETY: valid descriptor and C string.
    if unsafe { libc::unlinkat(parent, name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
        return gone(io::Error::last_os_error());
    }
    Ok(())
}

fn list(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    // SAFETY: the duplicate is handed to `fdopendir`, which owns it from then on and
    // closes it with `closedir`.
    let copy = unsafe { libc::dup(dir.as_raw_fd()) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = unsafe { libc::fdopendir(copy) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        unsafe { libc::close(copy) };
        return Err(error);
    }
    let mut names = Vec::new();
    loop {
        // SAFETY: `stream` is open. The entry is valid until the next call and is copied.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    }
    unsafe { libc::closedir(stream) };
    Ok(names)
}
