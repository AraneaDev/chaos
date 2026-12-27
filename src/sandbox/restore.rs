//! Puts the copy of the project back in an earlier state, so that what one job leaves
//! behind never reaches the next.
//!
//! There are two states: as it was copied, and as it was when a pytest session had loaded
//! the project. What has changed shows in the status of each entry. A test can fake all of
//! that but `ctime`, which the kernel sets. Contents come from the original project, as long
//! as that has not changed, or from a file kept in the runtime folder.
//!
//! As when deleting, nothing here follows a link or enters another mount. A file can also
//! have a second name outside the copy, a hard link. So a file that has more than one name is
//! never written to and keeps its permissions and times: it is removed and made again.

use super::clone_range;
use super::remove::{
    DIR_FLAGS, Open, c_string, chmod_entry, fchmod, fstat, list, make_accessible, open_checked,
    open_plain_dir, openat, remove_entry, stat_at, unlink_at,
};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs;
use std::io::{self, Seek};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The copy of the project could not be put back, so no later result could be trusted.
#[derive(Debug, thiserror::Error)]
pub enum PutBackError {
    /// The original is no longer what the sandbox holds a copy of.
    #[error("{} has changed since it was copied", .path.display())]
    Changed { path: PathBuf },
    #[error("cannot put {} back as it was: {source}", .path.display())]
    Failed { path: PathBuf, source: io::Error },
}

/// Seconds and nanoseconds.
type Time = (i64, i64);

/// What `stat` says about an entry. Two equal stamps mean that nothing was changed between,
/// once the clock of the file system has moved on from `changed`. See `States::settle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    device: u64,
    inode: u64,
    /// Kind and permissions.
    mode: u32,
    size: i64,
    modified: Time,
    changed: Time,
}

impl Stamp {
    // The types of these fields differ by platform.
    #[allow(clippy::unnecessary_cast)]
    pub(super) fn of(st: &libc::stat) -> Stamp {
        Stamp {
            device: st.st_dev as u64,
            inode: st.st_ino as u64,
            mode: st.st_mode as u32,
            size: st.st_size as i64,
            modified: (st.st_mtime as i64, st.st_mtime_nsec as i64),
            changed: (st.st_ctime as i64, st.st_ctime_nsec as i64),
        }
    }

    pub(super) fn of_file(file: &impl AsRawFd) -> io::Result<Stamp> {
        Ok(Stamp::of(&fstat(file.as_raw_fd())?))
    }

    /// Of the entry itself when it is a link.
    pub(super) fn of_path(path: &Path) -> io::Result<Stamp> {
        let name = c_string(path.as_os_str());
        Ok(Stamp::of(&stat_at(libc::AT_FDCWD, &name)?))
    }

    #[allow(clippy::unnecessary_cast)]
    fn kind(&self) -> u32 {
        self.mode & libc::S_IFMT as u32
    }

    #[allow(clippy::unnecessary_cast)]
    fn is(&self, kind: libc::mode_t) -> bool {
        self.kind() == kind as u32
    }

    fn permissions(&self) -> u32 {
        self.mode & 0o7777
    }

    fn same_entry(&self, other: &Stamp) -> bool {
        (self.device, self.inode, self.kind()) == (other.device, other.inode, other.kind())
    }
}

/// One entry of the copy, as it should be.
#[derive(Debug, Clone)]
pub(super) struct Node {
    pub stamp: Stamp,
    pub holds: Holds,
}

#[derive(Debug, Clone)]
pub(super) enum Holds {
    Folder(BTreeMap<CString, Node>),
    File(Contents),
    Link(CString),
    /// A socket, FIFO or device.
    Other,
}

/// Where the contents of a file can be read again.
#[derive(Debug, Clone)]
pub(super) struct Contents {
    /// The number of a kept file, `None` for the original at the same place.
    pub kept: Option<u32>,
    /// Of the file they are read from.
    pub stamp: Stamp,
}

/// Where two copies do not come from the same files, relative to them.
fn difference(one: &Node, two: &Node) -> Option<PathBuf> {
    let (one, two) = match (&one.holds, &two.holds) {
        (Holds::Folder(one), Holds::Folder(two)) => (one, two),
        (Holds::File(one), Holds::File(two)) if one.stamp == two.stamp => return None,
        // Links into the copy differ, because each has a place of its own.
        (Holds::Link(_), Holds::Link(_)) | (Holds::Other, Holds::Other) => return None,
        _ => return Some(PathBuf::new()),
    };
    let names = one.keys().chain(two.keys());
    for name in names {
        let inside = match (one.get(name), two.get(name)) {
            (Some(one), Some(two)) => difference(one, two),
            _ => Some(PathBuf::new()),
        };
        if let Some(inside) = inside {
            let name = Path::new(OsStr::from_bytes(name.as_bytes()));
            return Some(if inside.as_os_str().is_empty() {
                name.to_path_buf()
            } else {
                name.join(inside)
            });
        }
    }
    None
}

/// The states the copy can be put back in.
pub(super) struct States {
    /// The folder the copy is in, and the name of the copy.
    sandbox: PathBuf,
    name: CString,
    original: PathBuf,
    /// In the runtime folder. Holds the contents that the original project does not have.
    /// Held open, so that nothing else can come in its place.
    kept: OwnedFd,
    last_kept: u32,
    copied: Node,
    loaded: Option<Node>,
    clock: Clock,
    runtime: PathBuf,
    /// Folders outside of the copy that belong to its loaded state.
    others: Vec<States>,
}

impl States {
    /// `copied` describes the copy as it is now.
    pub(super) fn new(
        sandbox: &Path,
        name: &str,
        original: &Path,
        runtime: &Path,
        copied: Node,
    ) -> io::Result<States> {
        let kept = runtime.join("kept");
        fs::create_dir(&kept)?;
        let kept = open_plain_dir(libc::AT_FDCWD, &kept)?;
        let clock = Clock::new(&runtime.join("clock"))?;
        clock.note_all(&copied);
        clock.settle()?;
        Ok(States {
            sandbox: sandbox.to_path_buf(),
            name: c_string(OsStr::new(name)),
            original: original.to_path_buf(),
            kept,
            last_kept: 0,
            copied,
            loaded: None,
            clock,
            runtime: runtime.to_path_buf(),
            others: Vec::new(),
        })
    }

    /// Of a folder that is no copy of anything.
    fn of_folder(path: &Path, runtime: &Path) -> io::Result<States> {
        let nowhere = || io::Error::from(io::ErrorKind::InvalidInput);
        let parent = path.parent().ok_or_else(nowhere)?;
        let name = path.file_name().and_then(OsStr::to_str);
        fs::create_dir(runtime)?;
        // Nothing in it has an original.
        let empty = Node {
            stamp: Stamp::of_path(path)?,
            holds: Holds::Folder(BTreeMap::new()),
        };
        States::new(parent, name.ok_or_else(nowhere)?, path, runtime, empty)
    }

    pub(super) fn note_loaded_with(&mut self, folders: &[PathBuf]) -> Result<(), PutBackError> {
        for path in folders {
            if self.others.iter().any(|other| other.copy() == *path) {
                continue;
            }
            let runtime = self.runtime.join(format!("other{}", self.others.len()));
            let other = States::of_folder(path, &runtime);
            self.others
                .push(other.map_err(|source| PutBackError::Failed {
                    path: path.clone(),
                    source,
                })?);
        }
        self.note_loaded()
    }

    /// The first place where two copies, as they were made, come from different originals.
    pub(super) fn changed_between(&self, other: &States) -> Option<PathBuf> {
        difference(&self.copied, &other.copied)
    }

    /// Back to how it was right after copying.
    pub(super) fn put_back_copied(&mut self) -> Result<(), PutBackError> {
        self.loaded = None;
        let mut state = self.copied.clone();
        let result = self.put_back(&mut state);
        self.copied = state;
        result?;
        for number in 1..=self.last_kept {
            let _ = unlink_at(self.kept.as_raw_fd(), &kept_name(number), 0);
        }
        Ok(())
    }

    /// Takes the copy as it is now for the loaded state.
    pub(super) fn note_loaded(&mut self) -> Result<(), PutBackError> {
        let top = self.top()?;
        let path = self.copy();
        let mut look = Look {
            kept: &self.kept,
            last_kept: &mut self.last_kept,
            clock: &self.clock,
            path,
        };
        let name = self.name.clone();
        let result = look.entry(&top, &name, Some(&self.copied));
        let node = result.map_err(|source| PutBackError::Failed {
            path: look.path,
            source,
        })?;
        self.loaded = Some(node);
        self.settle()?;
        self.others.iter_mut().try_for_each(States::note_loaded)
    }

    /// Back to the loaded state.
    pub(super) fn put_back_loaded(&mut self) -> Result<(), PutBackError> {
        let Some(mut state) = self.loaded.take() else {
            return self.put_back_copied();
        };
        let result = self.put_back(&mut state);
        self.loaded = Some(state);
        result?;
        (self.others.iter_mut()).try_for_each(States::put_back_loaded)
    }

    /// The first entry that is not as in the state that `put_back_loaded` goes back to.
    pub(super) fn changed(&mut self) -> Result<Option<PathBuf>, PutBackError> {
        let top = self.top()?;
        let path = self.copy();
        let state = self.loaded.as_mut().unwrap_or(&mut self.copied);
        let mut compare = Compare {
            clock: &self.clock,
            place: PathBuf::new(),
        };
        let is_changed = compare.entry(&top, &self.name, state);
        let is_changed = is_changed.map_err(|source| PutBackError::Failed {
            path: path.join(&compare.place),
            source,
        })?;
        let place = compare.place;
        self.settle()?;
        if is_changed {
            return Ok(Some(place));
        }
        for other in &mut self.others {
            if let Some(place) = other.changed()? {
                return Ok(Some(other.copy().join(place)));
            }
        }
        Ok(None)
    }

    fn put_back(&self, state: &mut Node) -> Result<(), PutBackError> {
        let top = self.top()?;
        let mut work = PutBack {
            copy: self.copy(),
            original: &self.original,
            kept: &self.kept,
            clock: &self.clock,
            place: PathBuf::new(),
        };
        work.entry(&top, &self.name, state)?;
        self.settle()
    }

    fn top(&self) -> Result<Folder, PutBackError> {
        open_plain_dir(libc::AT_FDCWD, &self.sandbox)
            .map(Folder::new)
            .map_err(|source| self.failed(source))
    }

    fn settle(&self) -> Result<(), PutBackError> {
        self.clock.settle().map_err(|source| self.failed(source))
    }

    fn copy(&self) -> PathBuf {
        self.sandbox.join(OsStr::from_bytes(self.name.to_bytes()))
    }

    fn failed(&self, source: io::Error) -> PutBackError {
        PutBackError::Failed {
            path: self.copy(),
            source,
        }
    }
}

/// The clock that the file system takes `ctime` from. It moves in steps of some
/// milliseconds. Two changes in one step give the same time, so after noting how an entry is
/// we wait for the next step: a later change then always shows.
struct Clock {
    probe: fs::File,
    newest: Cell<Time>,
    settled: Cell<Time>,
}

impl Clock {
    fn new(path: &Path) -> io::Result<Clock> {
        Ok(Clock {
            probe: fs::File::create_new(path)?,
            newest: Cell::new((0, 0)),
            settled: Cell::new((0, 0)),
        })
    }

    fn note(&self, stamp: &Stamp) {
        self.newest.set(self.newest.get().max(stamp.changed));
    }

    fn note_all(&self, node: &Node) {
        self.note(&node.stamp);
        if let Holds::Folder(children) = &node.holds {
            children.values().for_each(|child| self.note_all(child));
        }
    }

    fn settle(&self) -> io::Result<()> {
        let newest = self.newest.get();
        if newest <= self.settled.get() {
            return Ok(());
        }
        // Some file systems only count in seconds. Longer than that means that the clock was
        // turned back, and then a change shows as an earlier time.
        let end = Instant::now() + Duration::from_millis(2500);
        loop {
            fchmod(self.probe.as_raw_fd(), 0o600)?;
            if Stamp::of_file(&self.probe)?.changed > newest || Instant::now() > end {
                self.settled.set(newest);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// An open folder of the copy.
struct Folder {
    fd: OwnedFd,
    /// Its permissions or its list of entries may have changed since it was opened.
    touched: Cell<bool>,
}

impl Folder {
    fn new(fd: OwnedFd) -> Folder {
        Folder {
            fd,
            touched: Cell::new(false),
        }
    }

    /// Opens a folder in this one, also when its permissions keep its owner out.
    fn open(&self, name: &CStr) -> io::Result<Folder> {
        let open = || open_checked(self.raw(), name, DIR_FLAGS).map(Folder::new);
        let folder = match open() {
            Err(Open::Failed(e)) if e.kind() == io::ErrorKind::PermissionDenied => {
                make_accessible(self.raw(), name)?;
                let folder = open()?;
                folder.touched.set(true);
                folder
            }
            other => other?,
        };
        if Stamp::of_file(&folder.fd)?.mode & 0o500 != 0o500 {
            folder.make_writable()?;
        }
        Ok(folder)
    }

    fn raw(&self) -> libc::c_int {
        self.fd.as_raw_fd()
    }

    /// Before an entry is added or removed.
    fn make_writable(&self) -> io::Result<()> {
        self.touched.set(true);
        if Stamp::of_file(&self.fd)?.mode & 0o700 != 0o700 {
            fchmod(self.raw(), 0o700)?;
        }
        Ok(())
    }

    fn stamp_of(&self, name: &CStr) -> io::Result<Option<Stamp>> {
        match stat_at(self.raw(), name) {
            Ok(st) => Ok(Some(Stamp::of(&st))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn remove(&self, name: &CStr) -> io::Result<()> {
        self.make_writable()?;
        remove_entry(self.raw(), name)
    }

    fn read_link(&self, name: &CStr) -> io::Result<CString> {
        let mut text = vec![0u8; libc::PATH_MAX as usize + 1];
        // SAFETY: a valid descriptor and C string, and the length is that of the buffer.
        let length = unsafe {
            libc::readlinkat(
                self.raw(),
                name.as_ptr(),
                text.as_mut_ptr().cast(),
                text.len(),
            )
        };
        if length < 0 {
            return Err(io::Error::last_os_error());
        }
        text.truncate(length as usize);
        CString::new(text).map_err(io::Error::other)
    }

    /// Sets the permissions and the time of the last change of the contents.
    fn finish(&self, as_it_was: &Stamp) -> io::Result<Stamp> {
        finish(&self.fd, as_it_was)
    }
}

/// Only for a folder, or a file without another name: see `has_one_name`.
fn finish(file: &impl AsRawFd, as_it_was: &Stamp) -> io::Result<Stamp> {
    fchmod(file.as_raw_fd(), as_it_was.permissions())?;
    let times = times(as_it_was.modified);
    // SAFETY: an open descriptor and an array of the two times the call takes.
    check(unsafe { libc::futimens(file.as_raw_fd(), times.as_ptr()) })?;
    Stamp::of_file(file)
}

/// Leaves the time of the last read as it is.
fn times(modified: Time) -> [libc::timespec; 2] {
    [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT as _,
        },
        libc::timespec {
            tv_sec: modified.0 as _,
            tv_nsec: modified.1 as _,
        },
    ]
}

fn check(status: libc::c_int) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether changing a file changes nothing outside the copy.
fn has_one_name(st: &libc::stat) -> bool {
    st.st_nlink == 1
}

fn kept_name(number: u32) -> CString {
    c_string(OsStr::new(&number.to_string()))
}

/// Opens a file without following a link, and without waiting when it is a FIFO by now.
const FILE_FLAGS: libc::c_int = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;

/// Notes the state of the copy.
struct Look<'a> {
    kept: &'a OwnedFd,
    last_kept: &'a mut u32,
    clock: &'a Clock,
    /// The entry it is at.
    path: PathBuf,
}

impl Look<'_> {
    /// `copied` is how this entry was right after copying.
    fn entry(&mut self, parent: &Folder, name: &CStr, copied: Option<&Node>) -> io::Result<Node> {
        let gone = || io::Error::from(io::ErrorKind::NotFound);
        let mut stamp = parent.stamp_of(name)?.ok_or_else(gone)?;
        let holds = if stamp.is(libc::S_IFDIR) {
            let folder = parent.open(name)?;
            let copied = match copied.map(|node| &node.holds) {
                Some(Holds::Folder(children)) => Some(children),
                _ => None,
            };
            let mut children = BTreeMap::new();
            for child in list(&folder.fd)? {
                self.path.push(OsStr::from_bytes(child.to_bytes()));
                let before = copied.and_then(|copied| copied.get(&child));
                match self.entry(&folder, &child, before) {
                    Ok(node) => {
                        children.insert(child, node);
                    }
                    // Something in the background has just deleted it.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                self.path.pop();
            }
            if folder.touched.get() {
                stamp = folder.finish(&stamp)?;
            }
            Holds::Folder(children)
        } else if stamp.is(libc::S_IFREG) {
            match copied {
                Some(node) if node.stamp == stamp => node.holds.clone(),
                _ => {
                    let (contents, now) = self.keep(parent, name, &stamp)?;
                    stamp = now;
                    Holds::File(contents)
                }
            }
        } else if stamp.is(libc::S_IFLNK) {
            Holds::Link(parent.read_link(name)?)
        } else {
            Holds::Other
        };
        self.clock.note(&stamp);
        Ok(Node { stamp, holds })
    }

    /// Keeps the contents of a file that is now as `stamp` says. Also returns its stamp
    /// after that, which is another one when it had to be made readable.
    fn keep(
        &mut self,
        parent: &Folder,
        name: &CStr,
        stamp: &Stamp,
    ) -> io::Result<(Contents, Stamp)> {
        let open = || openat(parent.raw(), name, libc::O_RDONLY | FILE_FLAGS, 0);
        let mut now = *stamp;
        let input = match open() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                chmod_entry(parent.raw(), name, 0o600, |st| {
                    if Stamp::of(st).is(libc::S_IFREG) && has_one_name(st) {
                        return Ok(());
                    }
                    Err(io::Error::other(
                        "it cannot be read, and its permissions are not changed because it is \
                         a hard link: the same file has another name",
                    ))
                })?;
                let input = open()?;
                fchmod(input.as_raw_fd(), stamp.permissions())?;
                now = Stamp::of_file(&input)?;
                input
            }
            other => other?,
        };
        let mut input = fs::File::from(input);
        *self.last_kept += 1;
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | FILE_FLAGS;
        let name = kept_name(*self.last_kept);
        let mut output = fs::File::from(openat(self.kept.as_raw_fd(), &name, flags, 0o600)?);
        copy_contents(&mut input, &mut output)?;
        let stamp = Stamp::of_file(&output)?;
        self.clock.note(&stamp);
        let kept = Some(*self.last_kept);
        Ok((Contents { kept, stamp }, now))
    }
}

fn copy_contents(input: &mut fs::File, output: &mut fs::File) -> io::Result<()> {
    if !clone_range(input, output) {
        io::copy(input, output)?;
    }
    Ok(())
}

/// Looks for the first entry that is not as a state says.
struct Compare<'a> {
    clock: &'a Clock,
    /// The entry it is at, below the copy.
    place: PathBuf,
}

impl Compare<'_> {
    fn entry(&mut self, parent: &Folder, name: &CStr, node: &mut Node) -> io::Result<bool> {
        let now = parent.stamp_of(name)?;
        let same_kind = |now: Stamp| now.same_entry(&node.stamp) && now.mode == node.stamp.mode;
        if matches!(node.holds, Holds::Other) {
            // Use changes the times of these, which says nothing.
            return Ok(!now.is_some_and(same_kind));
        }
        if now != Some(node.stamp) {
            return Ok(true);
        }
        let Holds::Folder(children) = &mut node.holds else {
            return Ok(false);
        };
        let folder = parent.open(name)?;
        for (child, node) in children {
            self.place.push(OsStr::from_bytes(child.to_bytes()));
            if self.entry(&folder, child, node)? {
                return Ok(true);
            }
            self.place.pop();
        }
        // One that keeps its owner out had to be opened up.
        if folder.touched.get() {
            node.stamp = folder.finish(&node.stamp)?;
            self.clock.note(&node.stamp);
        }
        Ok(false)
    }
}

/// Makes the copy what a state says, and updates the stamps in it.
struct PutBack<'a> {
    copy: PathBuf,
    original: &'a Path,
    kept: &'a OwnedFd,
    clock: &'a Clock,
    /// The entry it is at, below the copy.
    place: PathBuf,
}

impl PutBack<'_> {
    fn failed(&self, source: io::Error) -> PutBackError {
        PutBackError::Failed {
            path: self.copy.join(&self.place),
            source,
        }
    }

    fn entry(&mut self, parent: &Folder, name: &CStr, node: &mut Node) -> Result<(), PutBackError> {
        let now = parent.stamp_of(name).map_err(|e| self.failed(e))?;
        match &mut node.holds {
            Holds::Folder(children) => {
                node.stamp = self.folder(parent, name, children, &node.stamp, now)?;
            }
            _ if now == Some(node.stamp) => return Ok(()),
            Holds::File(contents) => {
                node.stamp = self.file(parent, name, contents, &node.stamp, now)?;
            }
            Holds::Link(text) => {
                node.stamp = link(parent, name, text, &node.stamp).map_err(|e| self.failed(e))?;
            }
            Holds::Other => {
                node.stamp = other(parent, name, &node.stamp, now).map_err(|e| self.failed(e))?;
            }
        }
        self.clock.note(&node.stamp);
        Ok(())
    }

    fn folder(
        &mut self,
        parent: &Folder,
        name: &CStr,
        children: &mut BTreeMap<CString, Node>,
        as_it_was: &Stamp,
        now: Option<Stamp>,
    ) -> Result<Stamp, PutBackError> {
        let opened = (|| {
            if now.is_none_or(|now| !now.is(libc::S_IFDIR)) {
                if now.is_some() {
                    parent.remove(name)?;
                }
                parent.make_writable()?;
                // SAFETY: a valid descriptor and C string.
                check(unsafe { libc::mkdirat(parent.raw(), name.as_ptr(), 0o700) })?;
            }
            let folder = parent.open(name)?;
            // With the same stamp it still has the same entries, whatever happened in them.
            if now != Some(*as_it_was) {
                folder.touched.set(true);
                for child in list(&folder.fd)? {
                    if !children.contains_key(&child) {
                        folder.remove(&child)?;
                    }
                }
            }
            Ok(folder)
        })();
        let folder = opened.map_err(|e| self.failed(e))?;
        for (child, node) in children {
            self.place.push(OsStr::from_bytes(child.to_bytes()));
            self.entry(&folder, child, node)?;
            self.place.pop();
        }
        if !folder.touched.get() {
            return Ok(*as_it_was);
        }
        folder.finish(as_it_was).map_err(|e| self.failed(e))
    }

    fn file(
        &self,
        parent: &Folder,
        name: &CStr,
        contents: &Contents,
        as_it_was: &Stamp,
        now: Option<Stamp>,
    ) -> Result<Stamp, PutBackError> {
        // A kept file is named after the file it belongs to.
        let source = match contents.kept {
            Some(_) => self.copy.join(&self.place),
            None => self.original.join(&self.place),
        };
        let opened = match contents.kept {
            Some(number) => open_file(self.kept.as_raw_fd(), &kept_name(number)),
            None => open_file(libc::AT_FDCWD, &c_string(source.as_os_str())),
        };
        let changed = || PutBackError::Changed {
            path: source.clone(),
        };
        let mut input = match opened {
            Ok(input) => input,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(changed()),
            Err(source_error) => {
                return Err(PutBackError::Failed {
                    path: source,
                    source: source_error,
                });
            }
        };
        let is_same = |input: &fs::File| {
            Stamp::of_file(input)
                .map(|stamp| stamp == contents.stamp)
                .map_err(|e| self.failed(e))
        };
        if !is_same(&input)? {
            return Err(changed());
        }
        let written = (|| {
            let mut output = match now {
                // The process that loaded the project can have it open, and the next job
                // gets that open file too. So when it is still the same file it stays so,
                // unless it has another name.
                Some(now) if now.same_entry(as_it_was) => open_same(parent, name, &now)?,
                _ => None,
            };
            if output.is_none() {
                if now.is_some() {
                    parent.remove(name)?;
                }
                parent.make_writable()?;
                let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | FILE_FLAGS;
                output = Some(openat(parent.raw(), name, flags, 0o600)?.into());
            }
            let output = output.as_mut().expect("it was just opened");
            copy_contents(&mut input, output)?;
            finish(output, as_it_was)
        })();
        let stamp = written.map_err(|e| self.failed(e))?;
        // It could also change while it was read.
        if !is_same(&input)? {
            return Err(changed());
        }
        Ok(stamp)
    }
}

fn open_file(folder: libc::c_int, name: &CStr) -> io::Result<fs::File> {
    openat(folder, name, libc::O_RDONLY | FILE_FLAGS, 0).map(fs::File::from)
}

/// Opens the file of `stamp` and empties it. `None` when that is not possible or not safe,
/// such as without permission or with another name, so that a new file has to take its place.
fn open_same(parent: &Folder, name: &CStr, stamp: &Stamp) -> io::Result<Option<fs::File>> {
    let Ok(fd) = openat(parent.raw(), name, libc::O_WRONLY | FILE_FLAGS, 0) else {
        return Ok(None);
    };
    let mut file = fs::File::from(fd);
    let st = fstat(file.as_raw_fd())?;
    if !Stamp::of(&st).same_entry(stamp) || !has_one_name(&st) {
        return Ok(None);
    }
    file.set_len(0)?;
    file.rewind()?;
    Ok(Some(file))
}

fn link(parent: &Folder, name: &CStr, text: &CStr, as_it_was: &Stamp) -> io::Result<Stamp> {
    parent.remove(name)?;
    // SAFETY: a valid descriptor and valid C strings.
    check(unsafe { libc::symlinkat(text.as_ptr(), parent.raw(), name.as_ptr()) })?;
    let times = times(as_it_was.modified);
    // SAFETY: as above, with an array of the two times the call takes. It does not follow
    // the link.
    check(unsafe {
        libc::utimensat(
            parent.raw(),
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })?;
    Ok(Stamp::of(&stat_at(parent.raw(), name)?))
}

/// Use changes the times of these, which says nothing. Only a FIFO can be made again.
fn other(parent: &Folder, name: &CStr, as_it_was: &Stamp, now: Option<Stamp>) -> io::Result<Stamp> {
    if let Some(now) = now
        && now.same_entry(as_it_was)
        && now.mode == as_it_was.mode
    {
        return Ok(now);
    }
    if !as_it_was.is(libc::S_IFIFO) {
        return Err(io::Error::other(
            "a socket or device that was made while the project was loaded is gone",
        ));
    }
    parent.remove(name)?;
    // SAFETY: a valid descriptor and C string.
    check(unsafe { libc::mkfifoat(parent.raw(), name.as_ptr(), 0o600) })?;
    let fifo = open_file(parent.raw(), name)?;
    fchmod(fifo.as_raw_fd(), as_it_was.permissions())?;
    Stamp::of_file(&fifo)
}
