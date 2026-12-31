//! Deleting sandboxes: the one of this process when it is dropped, and the leftovers of
//! earlier runs. Also single entries of a copy that is put back, and what tests leave in their
//! temporary folders. Nothing here follows a link or enters another mount, and a folder that
//! is not a sandbox of Chaos is never touched.

use crate::out::safe;
use std::ffi::{CStr, CString, OsStr};
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Marks a folder as a sandbox of Chaos, and is held with `flock` while it is in use.
pub(super) const LOCK_FILE: &str = "lock";

pub(super) const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// One line on stderr, when `what` at `path` could not be deleted. It never panics, so it is
/// safe in `drop`.
pub(crate) fn report(what: &str, path: &Path, error: &io::Error) {
    let _ = writeln!(
        io::stderr(),
        "chaos: cannot delete {what} {}: {error}",
        safe(&path.display().to_string())
    );
}

/// The folder of one session, with a temporary folder for each job. Kept open, so that a
/// test that replaces it cannot lead the deleting to another place.
#[derive(Clone)]
pub struct JobFolders {
    folder: Arc<OwnedFd>,
    path: PathBuf,
}

impl JobFolders {
    /// `path` is a new folder that no test has been able to change.
    pub fn open(path: &Path) -> io::Result<JobFolders> {
        Ok(JobFolders {
            folder: Arc::new(open_plain_dir(libc::AT_FDCWD, path)?),
            path: path.to_path_buf(),
        })
    }

    /// Deletes what a job has left, on a thread that may block. What cannot be deleted, such
    /// as a folder with a mount in it, is named on stderr and stays. No other job uses it,
    /// and it is tried again when the sandbox is deleted, now or by a later run.
    pub async fn remove(&self, name: String) {
        let this = self.clone();
        let removing = tokio::task::spawn_blocking(move || {
            let entry = c_string(OsStr::new(&name));
            if let Err(e) = remove_entry(this.folder.as_raw_fd(), &entry) {
                report("the temporary folder", &this.path.join(name), &e);
            }
        });
        // Fails only when the runtime is shutting down.
        let _ = removing.await;
    }
}

pub(super) fn c_string(name: &OsStr) -> CString {
    // A file name from the file system has no NUL byte.
    CString::new(name.as_bytes()).unwrap_or_default()
}

/// Deletes the sandboxes that nobody uses, or the build folders, which have the same names and
/// lock. `what` is for messages. Only folders directly inside `sandboxes`, not links, owned by
/// this user, named `<pid>-<8 hex digits>` and holding the lock file, and only when nobody holds
/// the lock. The pid in the name decides nothing: a process that has gone released its lock, and a
/// process that is running holds it. Two processes may run this at once, since the one that gets
/// the lock is the one that deletes.
pub(crate) fn remove_unused(sandboxes: &Path, what: &str) {
    let Ok(entries) = fs::read_dir(sandboxes) else {
        return;
    };
    // SAFETY: no arguments, no failure.
    let me = unsafe { libc::getuid() };
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(is_sandbox_name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.uid() != me {
            continue;
        }
        let Some(_held) = take_lock(&path, me) else {
            continue;
        };
        if let Err(e) = remove_tree(&path) {
            report(what, &path, &e);
        }
    }
}

/// `<pid>-<8 lowercase hex digits>`.
pub(super) fn is_sandbox_name(name: &str) -> bool {
    let Some((pid, random)) = name.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && pid.len() <= 10
        && pid.bytes().all(|b| b.is_ascii_digit())
        && random.len() == 8
        && random
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The lock of a sandbox folder, when it is a regular file of ours and nobody else holds it.
fn take_lock(folder: &Path, me: u32) -> Option<fs::File> {
    let dir = open_plain_dir(libc::AT_FDCWD, folder).ok()?;
    let fd = openat(
        dir.as_raw_fd(),
        &c_string(OsStr::new(LOCK_FILE)),
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        0,
    )
    .ok()?;
    let file = fs::File::from(fd);
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != me || meta.nlink() == 0 {
        return None;
    }
    lock_exclusive(&file).ok()?.then_some(file)
}

/// Takes the lock without waiting. The descriptors of this crate are close-on-exec, so a
/// test process that pytest starts does not inherit it.
/// `Ok(false)` when somebody else holds it, an error when the file system cannot lock.
pub(super) fn lock_exclusive(file: &fs::File) -> io::Result<bool> {
    // SAFETY: the descriptor is open for the whole call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(error)
    }
}

impl From<Open> for io::Error {
    fn from(open: Open) -> io::Error {
        match open {
            Open::Gone => io::ErrorKind::NotFound.into(),
            Open::Refuse(error) | Open::Failed(error) => error,
        }
    }
}

/// What went wrong while opening a folder to delete it or to put it back.
pub(super) enum Open {
    Gone,
    /// Another mount, or it cannot be told. Deleting stops and the sandbox stays.
    Refuse(io::Error),
    Failed(io::Error),
}

struct Frame {
    name: CString,
    device: u64,
    inode: u64,
    /// Folders in it that are still to be deleted. Files are deleted when it is listed.
    pending: Vec<CString>,
}

/// Deletes the folder at `path` with everything in it. Only one descriptor is open at a
/// time besides the one of the folder above, however deep the tree is: going up opens `..`
/// and checks that it is the folder that was left. Folders are made writable on the way,
/// since tests may leave read-only ones behind.
///
/// The lock file goes last, so a deletion that is interrupted or refused leaves the marker
/// that a later run needs to find the folder again.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no folder above it",
        ));
    };
    match open_plain_dir(libc::AT_FDCWD, parent) {
        Ok(parent) => remove_below(parent.as_raw_fd(), &c_string(name), Some(LOCK_FILE)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Deletes one entry of an open folder, with everything in it when it is a folder.
pub(super) fn remove_entry(parent: libc::c_int, name: &CStr) -> io::Result<()> {
    remove_below(parent, name, None)
}

/// `last` is a file directly in the folder that goes after everything else.
fn remove_below(parent: libc::c_int, name: &CStr, last: Option<&str>) -> io::Result<()> {
    match stat_at(parent, name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(st) if !is_dir(&st) => return unlink_at(parent, name, 0),
        Ok(_) => {}
    }
    let mut current = match open_dir_below(parent, name) {
        Ok(fd) => fd,
        Err(Open::Gone) => return Ok(()),
        Err(Open::Refuse(e) | Open::Failed(e)) => return Err(e),
    };
    let mut first_error: Option<io::Error> = None;
    let note = |e: io::Error, first: &mut Option<io::Error>| {
        first.get_or_insert(e);
    };
    let mut frames = vec![new_frame(&current, name, last, &mut |e| {
        note(e, &mut first_error)
    })?];
    loop {
        let next = frames.last_mut().and_then(|f| f.pending.pop());
        if let Some(child) = next {
            match open_dir_below(current.as_raw_fd(), &child) {
                Ok(fd) => {
                    let frame = new_frame(&fd, &child, None, &mut |e| note(e, &mut first_error))?;
                    current = fd;
                    frames.push(frame);
                }
                Err(Open::Gone) => {}
                Err(Open::Refuse(e)) => return Err(e),
                Err(Open::Failed(e)) => note(e, &mut first_error),
            }
            continue;
        }
        let Some(done) = frames.pop() else {
            break;
        };
        // The folder above: the one given for the top, else `..`, checked.
        let above = if frames.is_empty() {
            None
        } else {
            let fd = openat(current.as_raw_fd(), c"..", DIR_FLAGS, 0)?;
            let st = fstat(fd.as_raw_fd())?;
            let expected = frames.last().map(|f| (f.device, f.inode));
            if expected != Some((st.st_dev as u64, st.st_ino as u64)) {
                return Err(io::Error::other(
                    "the folders changed while they were deleted, so deleting stopped",
                ));
            }
            Some(fd)
        };
        if let Some(last) = last
            && above.is_none()
            && first_error.is_none()
        {
            // Everything else is gone: the marker goes now, then the folder itself.
            unlink_at(current.as_raw_fd(), &c_string(OsStr::new(last)), 0)?;
        }
        let above_fd = above.as_ref().map_or(parent, |fd| fd.as_raw_fd());
        if let Err(e) = unlink_at(above_fd, &done.name, libc::AT_REMOVEDIR) {
            note(e, &mut first_error);
        }
        match above {
            Some(fd) => current = fd,
            None => break,
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Lists the folder, deletes the files in it at once and returns what is left to do.
fn new_frame(
    fd: &OwnedFd,
    name: &CStr,
    keep: Option<&str>,
    note: &mut dyn FnMut(io::Error),
) -> io::Result<Frame> {
    let st = fstat(fd.as_raw_fd())?;
    let mut pending = Vec::new();
    match list(fd) {
        Ok(names) => {
            for child in names {
                if keep.is_some_and(|k| child.to_bytes() == k.as_bytes()) {
                    continue;
                }
                match stat_at(fd.as_raw_fd(), &child) {
                    Ok(st) if is_dir(&st) => pending.push(child),
                    Ok(_) => {
                        if let Err(e) = unlink_at(fd.as_raw_fd(), &child, 0) {
                            note(e);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => note(e),
                }
            }
        }
        Err(e) => note(e),
    }
    Ok(Frame {
        name: name.to_owned(),
        device: st.st_dev as u64,
        inode: st.st_ino as u64,
        pending,
    })
}

pub(super) fn is_dir(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}

pub(super) fn stat_at(parent: libc::c_int, name: &CStr) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the pointers are valid, and the status is read only after the call succeeded.
    let status = unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the status is filled in.
    Ok(unsafe { st.assume_init() })
}

pub(super) fn unlink_at(parent: libc::c_int, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: a valid descriptor and a valid C string.
    if unsafe { libc::unlinkat(parent, name.as_ptr(), flags) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

pub(super) fn fstat(fd: libc::c_int) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the pointer is valid, and the status is read only after the call succeeded.
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the status is filled in.
    Ok(unsafe { st.assume_init() })
}

pub(super) fn fchmod(fd: libc::c_int, mode: u32) -> io::Result<()> {
    // SAFETY: a plain call on an open descriptor.
    if unsafe { libc::fchmod(fd, mode as libc::mode_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn openat(
    parent: libc::c_int,
    name: &CStr,
    flags: libc::c_int,
    mode: u32,
) -> io::Result<OwnedFd> {
    // SAFETY: `name` is a valid C string.
    let fd = unsafe { libc::openat(parent, name.as_ptr(), flags, mode as libc::c_uint) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is new and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens a folder without following a link in its last part, and without a mount check.
/// For folders whose place is trusted: the one above a sandbox, or the copy's own.
pub(super) fn open_plain_dir(parent: libc::c_int, path: &Path) -> io::Result<OwnedFd> {
    openat(parent, &c_string(path.as_os_str()), DIR_FLAGS, 0)
}

/// Opens a folder inside the one being deleted: never through a link, never into another
/// mount, and made accessible first when its mode keeps even its owner out.
fn open_dir_below(parent: libc::c_int, name: &CStr) -> Result<OwnedFd, Open> {
    let fd = match open_checked(parent, name, DIR_FLAGS) {
        Err(Open::Failed(e)) if e.raw_os_error() == Some(libc::EACCES) => {
            make_accessible(parent, name)?;
            open_checked(parent, name, DIR_FLAGS)?
        }
        other => other?,
    };
    // Needed to list it and to empty it. Fails on a folder that is not ours, and then the
    // listing reports the real problem.
    let _ = fchmod(fd.as_raw_fd(), 0o700);
    Ok(fd)
}

fn classify(error: io::Error) -> Open {
    match error.kind() {
        io::ErrorKind::NotFound => Open::Gone,
        _ => Open::Failed(error),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn open_checked(
    parent: libc::c_int,
    name: &CStr,
    flags: libc::c_int,
) -> Result<OwnedFd, Open> {
    /// Resolution must not cross a mount point, a bind mount included, nor follow a link.
    const NO_XDEV_NO_SYMLINKS: u64 = 0x01 | 0x04;
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    let how = OpenHow {
        flags: flags as u64,
        mode: 0,
        resolve: NO_XDEV_NO_SYMLINKS,
    };
    // SAFETY: `how` and `name` are valid for the call, and the size is that of `how`.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent,
            name.as_ptr(),
            &raw const how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd >= 0 {
        // SAFETY: `fd` is new and owned by nobody else.
        return Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) });
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EXDEV) => Err(Open::Refuse(io::Error::other(format!(
            "{} is a mount point, so it is not entered",
            name.to_string_lossy()
        )))),
        // An older kernel, or a filter that does not know the call: open it the plain way
        // and compare mount ids.
        Some(libc::ENOSYS | libc::EPERM | libc::EINVAL | libc::E2BIG) => {
            let fd = openat(parent, name, flags, 0).map_err(classify)?;
            match mount_id(fd.as_raw_fd())
                .and_then(|child| mount_id(parent).map(|above| child == above))
            {
                Ok(true) => Ok(fd),
                Ok(false) => Err(Open::Refuse(io::Error::other(format!(
                    "{} is a mount point, so it is not entered",
                    name.to_string_lossy()
                )))),
                Err(e) => Err(Open::Refuse(io::Error::other(format!(
                    "cannot tell whether {} is a mount point: {e}",
                    name.to_string_lossy()
                )))),
            }
        }
        _ => Err(classify(error)),
    }
}

/// The mount a file lives on, from `statx` (Linux 5.8 and later).
#[cfg(target_os = "linux")]
fn mount_id(fd: libc::c_int) -> io::Result<u64> {
    const STATX_MNT_ID: u32 = 0x1000;
    let mut info = std::mem::MaybeUninit::<libc::statx>::zeroed();
    // SAFETY: `info` is big enough, the empty path and AT_EMPTY_PATH name the descriptor
    // itself, and the result is read only after the call succeeded.
    let status = unsafe {
        libc::syscall(
            libc::SYS_statx,
            fd,
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            STATX_MNT_ID,
            info.as_mut_ptr(),
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so the structure is filled in.
    let info = unsafe { info.assume_init() };
    if info.stx_mask & STATX_MNT_ID == 0 {
        return Err(io::Error::other("this kernel does not report mount ids"));
    }
    Ok(info.stx_mnt_id)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn open_checked(
    parent: libc::c_int,
    name: &CStr,
    flags: libc::c_int,
) -> Result<OwnedFd, Open> {
    let fd = openat(parent, name, flags, 0).map_err(classify)?;
    match same_mount(parent, fd.as_raw_fd()) {
        Ok(true) => Ok(fd),
        Ok(false) => Err(Open::Refuse(io::Error::other(format!(
            "{} is a mount point, so it is not entered",
            name.to_string_lossy()
        )))),
        Err(e) => Err(Open::Refuse(io::Error::other(format!(
            "cannot tell whether {} is a mount point: {e}",
            name.to_string_lossy()
        )))),
    }
}

/// On macOS a mount shows as another device or another mount-on name.
#[cfg(not(target_os = "linux"))]
fn same_mount(parent: libc::c_int, child: libc::c_int) -> io::Result<bool> {
    let on = |fd: libc::c_int| -> io::Result<(u64, Vec<u8>)> {
        let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: the pointer is valid, and the result is read only after success.
        if unsafe { libc::fstatfs(fd, fs.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so the structure is filled in.
        let fs = unsafe { fs.assume_init() };
        // SAFETY: the name is a NUL-terminated string inside the structure.
        let mount_on = unsafe { CStr::from_ptr((&raw const fs.f_mntonname).cast()) };
        Ok((fstat(fd)?.st_dev as u64, mount_on.to_bytes().to_vec()))
    };
    Ok(on(parent)? == on(child)?)
}

/// Gives a folder with no permission for its owner the mode 0700.
pub(super) fn make_accessible(parent: libc::c_int, name: &CStr) -> Result<(), Open> {
    chmod_entry(parent, name, 0o700, |st| {
        if is_dir(st) {
            return Ok(());
        }
        Err(io::Error::other("it is not a folder"))
    })
}

/// Changes the permissions of an entry that cannot be opened, when `may_change` has nothing
/// against it. Reaches it through the folder above and never through a link.
#[cfg(target_os = "linux")]
pub(super) fn chmod_entry(
    parent: libc::c_int,
    name: &CStr,
    mode: u32,
    may_change: impl FnOnce(&libc::stat) -> io::Result<()>,
) -> Result<(), Open> {
    // A descriptor that only names the entry. It needs no permission on it.
    let fd = open_checked(
        parent,
        name,
        libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    )?;
    fstat(fd.as_raw_fd())
        .and_then(|st| may_change(&st))
        .map_err(Open::Failed)?;
    let through = CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd())).unwrap_or_default();
    // SAFETY: a valid C string. The path leads to the entry the descriptor names.
    if unsafe { libc::chmod(through.as_ptr(), mode as libc::mode_t) } != 0 {
        return Err(Open::Failed(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(super) fn chmod_entry(
    parent: libc::c_int,
    name: &CStr,
    mode: u32,
    may_change: impl FnOnce(&libc::stat) -> io::Result<()>,
) -> Result<(), Open> {
    stat_at(parent, name)
        .and_then(|st| may_change(&st))
        .map_err(Open::Failed)?;
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: a valid descriptor and C string. The flag keeps it from following a link.
    let status = unsafe { libc::fchmodat(parent, name.as_ptr(), mode as libc::mode_t, flags) };
    if status != 0 {
        return Err(Open::Failed(io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn list(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    // SAFETY: a plain call on an open descriptor.
    let copy = unsafe { libc::dup(dir.as_raw_fd()) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fdopendir` takes over the duplicate, which `closedir` closes below.
    let stream = unsafe { libc::fdopendir(copy) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: `copy` was not taken over, so it is still ours to close.
        unsafe { libc::close(copy) };
        return Err(error);
    }
    let mut names = Vec::new();
    loop {
        // SAFETY: `stream` is open. The entry is valid until the next call, and is copied.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: the name is a NUL-terminated string inside the entry.
        let name = unsafe { CStr::from_ptr((&raw const (*entry).d_name).cast()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    }
    // SAFETY: `stream` is open and not used again.
    unsafe { libc::closedir(stream) };
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_gone_already_counts_as_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        remove_tree(&tmp.path().join("gone")).unwrap();
        remove_tree(&tmp.path().join("gone/too")).unwrap();
    }
}
