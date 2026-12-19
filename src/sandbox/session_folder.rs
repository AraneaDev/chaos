//! The folder of one vitest session, and what the tests leave in it between two jobs.
//!
//! Tests can put a link in the place of any folder in here, also halfway. So every folder is
//! held open or opened from the one above it, never through a link, and only what is in there
//! is deleted.

use super::remove::{
    DIR_FLAGS, Open, c_string, fchmod, fstat, is_dir, list, make_accessible, open_checked,
    open_plain_dir, openat, remove_entry, report, stat_at,
};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

const TEMPORARY: &CStr = c"t";
/// Folders deeper than this, which were there before any test ran, stay with all that is in them.
const DEEPEST: usize = 64;

/// The runtime folder of a sandbox, opened before anything of the project has run.
#[derive(Clone)]
pub struct Runtime {
    folder: Arc<OwnedFd>,
    path: PathBuf,
}

impl Runtime {
    pub(super) fn open(path: &Path) -> io::Result<Runtime> {
        Ok(Runtime {
            folder: Arc::new(open_plain_dir(libc::AT_FDCWD, path)?),
            path: path.to_path_buf(),
        })
    }

    /// An error when its path leads somewhere else by now, since what is made there would end up
    /// in a place that is not of Chaos.
    pub fn check(&self) -> io::Result<()> {
        if leads_to(&self.path, &self.folder) {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "{} is no longer the folder that Chaos made",
            self.path.display()
        )))
    }

    /// Deletes one entry of it.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        remove_entry(self.folder.as_raw_fd(), &c_string(OsStr::new(name)))
    }

    /// Makes the folder `name` with a temporary folder in it, in the place of what is there.
    pub fn session_folder(&self, name: &str) -> io::Result<SessionFolder> {
        self.remove(name)?;
        let folder = make(self.folder.as_raw_fd(), &c_string(OsStr::new(name)))?;
        self.check()?;
        Ok(SessionFolder {
            temporary: make(folder.as_raw_fd(), TEMPORARY)?,
            folder,
            path: self.path.join(name),
            kept: None,
        })
    }
}

/// What was in a folder before any test ran.
enum Kept {
    /// It stays as it is, whatever happened to it.
    Whole,
    /// It stays, without what is new in it.
    Folder(BTreeMap<CString, Kept>),
}

pub struct SessionFolder {
    folder: OwnedFd,
    path: PathBuf,
    temporary: OwnedFd,
    /// `None` when nothing in the temporary folder may be deleted.
    kept: Option<BTreeMap<CString, Kept>>,
}

impl SessionFolder {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folder that the tests get for temporary files.
    pub fn temporary(&self) -> PathBuf {
        self.path.join(OsStr::from_bytes(TEMPORARY.to_bytes()))
    }

    /// Whether its path still leads to it.
    pub fn is_in_place(&self) -> bool {
        leads_to(&self.path, &self.folder)
    }

    /// From now on `clear` deletes what is not yet in the temporary folder. `own` has the folders
    /// of vitest itself, which can also be made later.
    pub fn note_temporary(&mut self, own: &[PathBuf]) -> io::Result<()> {
        let mut kept = look(&self.temporary, 0)?;
        for path in own {
            if let Ok(inside) = path.strip_prefix(self.temporary()) {
                keep_whole(&mut kept, inside);
            }
        }
        self.kept = Some(kept);
        Ok(())
    }

    /// Deletes what a job has left: the entry `name`, and what is new in the temporary folder.
    /// What cannot be deleted, such as a folder with a mount in it, is named on stderr and stays.
    pub fn clear(&mut self, name: &str) {
        let parent = self.folder.as_raw_fd();
        if let Err(e) = remove_entry(parent, &c_string(OsStr::new(name))) {
            report("what was reached", &self.path.join(name), &e);
        }
        let Some(kept) = &self.kept else {
            return;
        };
        let mut place = self.path.join(OsStr::from_bytes(TEMPORARY.to_bytes()));
        if !is_entry(parent, TEMPORARY, &self.temporary) {
            // A test has put something in its place.
            let made = remove_entry(parent, TEMPORARY).and_then(|()| make(parent, TEMPORARY));
            match made {
                Ok(folder) => self.temporary = folder,
                Err(e) => report("the temporary folder", &place, &e),
            }
            return;
        }
        sweep(&self.temporary, kept, &mut place);
    }
}

fn make(parent: libc::c_int, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: an open folder and a valid C string.
    if unsafe { libc::mkdirat(parent, name.as_ptr(), 0o700) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(open_checked(parent, name, DIR_FLAGS)?)
}

fn leads_to(path: &Path, folder: &OwnedFd) -> bool {
    is_entry(libc::AT_FDCWD, &c_string(path.as_os_str()), folder)
}

/// Whether this name is that of the open folder, and not of a link to it.
fn is_entry(parent: libc::c_int, name: &CStr, folder: &OwnedFd) -> bool {
    let (Ok(there), Ok(held)) = (stat_at(parent, name), fstat(folder.as_raw_fd())) else {
        return false;
    };
    (there.st_dev, there.st_ino) == (held.st_dev, held.st_ino)
}

/// What is in an open folder. A descriptor remembers how far it was read, also after the reading,
/// so this takes another one of the same folder.
fn entries(folder: &OwnedFd) -> io::Result<Vec<CString>> {
    list(&openat(folder.as_raw_fd(), c".", DIR_FLAGS, 0)?)
}

fn look(folder: &OwnedFd, depth: usize) -> io::Result<BTreeMap<CString, Kept>> {
    let mut kept = BTreeMap::new();
    for name in entries(folder)? {
        let is_folder = stat_at(folder.as_raw_fd(), &name).is_ok_and(|st| is_dir(&st));
        let inside = (is_folder && depth < DEEPEST)
            .then(|| open_checked(folder.as_raw_fd(), &name, DIR_FLAGS).ok())
            .flatten()
            .and_then(|inside| look(&inside, depth + 1).ok());
        kept.insert(name, inside.map_or(Kept::Whole, Kept::Folder));
    }
    Ok(kept)
}

/// Notes the entry at this path, which may not be there yet.
fn keep_whole(kept: &mut BTreeMap<CString, Kept>, inside: &Path) {
    let mut parts = inside.components();
    let Some(Component::Normal(name)) = parts.next() else {
        return;
    };
    let (name, rest) = (c_string(name), parts.as_path());
    if rest.as_os_str().is_empty() {
        kept.insert(name, Kept::Whole);
        return;
    }
    let entry = kept.entry(name);
    if let Kept::Folder(below) = entry.or_insert_with(|| Kept::Folder(BTreeMap::new())) {
        keep_whole(below, rest);
    }
}

/// Deletes what is not in `kept`. `place` is only for what is told.
fn sweep(folder: &OwnedFd, kept: &BTreeMap<CString, Kept>, place: &mut PathBuf) {
    let names = match entries(folder) {
        Ok(names) => names,
        Err(e) => return report("what is in", place, &e),
    };
    let parent = folder.as_raw_fd();
    for name in names {
        place.push(OsStr::from_bytes(name.to_bytes()));
        let result = match kept.get(&name) {
            Some(Kept::Whole) => Ok(()),
            Some(Kept::Folder(below)) => match stat_at(parent, &name) {
                Ok(st) if is_dir(&st) => sweep_below(parent, &name, &st, below, place),
                // It was a folder, and now it is a link or a file.
                _ => remove_entry(parent, &name),
            },
            None => remove_entry(parent, &name),
        };
        if let Err(e) = result {
            report("the temporary", place, &e);
        }
        place.pop();
    }
}

fn sweep_below(
    parent: libc::c_int,
    name: &CStr,
    st: &libc::stat,
    kept: &BTreeMap<CString, Kept>,
    place: &mut PathBuf,
) -> io::Result<()> {
    let is_locked = st.st_mode & 0o700 != 0o700;
    let folder = match open_checked(parent, name, DIR_FLAGS) {
        Err(Open::Gone) => return Ok(()),
        Err(Open::Failed(e)) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_accessible(parent, name)?;
            open_checked(parent, name, DIR_FLAGS)?
        }
        other => other?,
    };
    if is_locked {
        fchmod(folder.as_raw_fd(), 0o700)?;
    }
    sweep(&folder, kept, place);
    if is_locked {
        #[allow(clippy::unnecessary_cast)]
        fchmod(folder.as_raw_fd(), st.st_mode as u32 & 0o7777)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// A folder of the user, and the folder of a session beside it.
    fn places(base: &Path) -> (PathBuf, SessionFolder) {
        let (outside, runtime) = (base.join("outside"), base.join("r"));
        fs::create_dir_all(outside.join("deep")).unwrap();
        fs::create_dir(&runtime).unwrap();
        fs::write(outside.join("own"), "own").unwrap();
        fs::write(outside.join("deep/own"), "own").unwrap();
        let session = Runtime::open(&runtime).unwrap().session_folder("n-1");
        (outside, session.unwrap())
    }

    fn is_whole(outside: &Path) -> bool {
        ["own", "deep/own"]
            .iter()
            .all(|name| fs::read(outside.join(name)).is_ok_and(|text| text == b"own"))
            && fs::read_dir(outside).unwrap().count() == 2
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    }

    #[test]
    fn only_what_is_new_goes() {
        let base = tempfile::tempdir().unwrap();
        let (outside, mut session) = places(base.path());
        let at = session.temporary();
        fs::create_dir_all(at.join("a/b")).unwrap();
        fs::write(at.join("a/b/old"), "").unwrap();
        fs::create_dir(at.join("was-folder")).unwrap();
        symlink(&outside, at.join("link")).unwrap();
        let own = [at.join("vitest"), at.join("a/later"), outside.clone()];
        session.note_temporary(&own).unwrap();

        fs::create_dir_all(at.join("vitest/ssr")).unwrap();
        fs::create_dir_all(at.join("a/later/x")).unwrap();
        fs::write(at.join("a/b/new"), "").unwrap();
        fs::remove_dir(at.join("was-folder")).unwrap();
        for folder in ["", "a/b"] {
            let folder = at.join(folder);
            symlink(&outside, folder.join("new-link")).unwrap();
            symlink("../../../../outside", folder.join("new-near")).unwrap();
            symlink(outside.join("own"), folder.join("new-file")).unwrap();
            symlink("nowhere", folder.join("new-broken")).unwrap();
            symlink(".", folder.join("new-circle")).unwrap();
        }
        symlink(&outside, at.join("was-folder")).unwrap();
        let locked = at.join("locked/in");
        fs::create_dir_all(&locked).unwrap();
        symlink(&outside, locked.join("link")).unwrap();
        for folder in [&locked, &at.join("locked"), &at.join("a/b")] {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o0)).unwrap();
        }
        fs::create_dir(session.path().join("reached")).unwrap();

        session.clear("reached");
        assert_eq!(names(&at), ["a", "link", "vitest"]);
        let mode = fs::metadata(at.join("a/b")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0);
        fs::set_permissions(at.join("a/b"), fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(names(&at.join("a")), ["b", "later"]);
        assert_eq!(names(&at.join("a/b")), ["old"]);
        assert_eq!(names(&at.join("a/later")), ["x"]);
        assert_eq!(names(session.path()), ["t"]);
        assert!(is_whole(&outside));
    }

    #[test]
    fn nothing_goes_when_nothing_was_noted() {
        let base = tempfile::tempdir().unwrap();
        let (_, mut session) = places(base.path());
        fs::write(session.temporary().join("of-the-global-setup"), "").unwrap();
        session.clear("reached");
        assert_eq!(names(&session.temporary()), ["of-the-global-setup"]);
    }

    #[test]
    fn a_folder_that_became_a_link_is_not_followed() {
        let base = tempfile::tempdir().unwrap();
        let (outside, mut session) = places(base.path());
        session.note_temporary(&[]).unwrap();
        let (at, away) = (session.temporary(), base.path().join("away"));
        fs::rename(&at, &away).unwrap();
        symlink(&outside, &at).unwrap();
        session.clear("deep");
        assert!(is_whole(&outside));
        assert!(!at.is_symlink() && at.is_dir());
        fs::write(at.join("new"), "").unwrap();
        session.clear("deep");
        assert_eq!(names(&at), [""; 0]);

        // The folder it is in, and then the one above that.
        assert!(session.is_in_place());
        let runtime = Runtime::open(&base.path().join("r")).unwrap();
        fs::rename(session.path(), base.path().join("away-too")).unwrap();
        symlink(&outside, session.path()).unwrap();
        session.clear("deep");
        assert!(is_whole(&outside));
        assert!(!session.is_in_place());
        let again = runtime.session_folder("n-1").unwrap();
        assert!(again.is_in_place() && is_whole(&outside));
        fs::rename(base.path().join("r"), base.path().join("r-away")).unwrap();
        symlink(&outside, base.path().join("r")).unwrap();
        runtime.remove("deep").unwrap();
        assert!(runtime.session_folder("deep").is_err());
        assert!(is_whole(&outside));
    }

    /// Another process can still swap a folder and a link while this deletes.
    #[test]
    fn a_link_that_appears_halfway_is_not_followed() {
        let base = tempfile::tempdir().unwrap();
        let (outside, mut session) = places(base.path());
        let at = session.temporary();
        fs::create_dir_all(at.join("kept")).unwrap();
        session.note_temporary(&[]).unwrap();
        let over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(Ordering::Relaxed) {
                    for name in ["kept", "new"] {
                        let (at, away) = (at.join(name), base.path().join(name));
                        let _ = fs::create_dir_all(at.join("in"));
                        let _ = fs::rename(&at, &away);
                        let _ = symlink(&outside, &at);
                        let _ = fs::remove_file(&at);
                        let _ = fs::remove_dir_all(&away);
                    }
                }
            });
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(1) {
                session.clear("reached");
            }
            over.store(true, Ordering::Relaxed);
        });
        assert!(is_whole(&outside));
    }
}
