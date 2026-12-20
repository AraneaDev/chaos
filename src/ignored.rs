//! `.chaos/ignored.json`: the changes that somebody has set aside for good, each with the
//! reason. It is the one file that Chaos writes in a project, and only through `ignore`.
//!
//! ```text
//! <project>/.chaos/ignored.json     meant to be committed
//! ```

use crate::audit::{AuditError, shown_name};
use crate::config::UserSettings;
use crate::identity::MutantKey;
use crate::mutant::Mutator;
use crate::project::check_allowed;
use crate::report::{Shown, name};
use crate::runs::{self, RunId, SavedResult, SavedRun};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const FOLDER: &str = ".chaos";
const NAME: &CStr = c"ignored.json";
/// The path in the project, as the report names it.
pub const FILE: &str = ".chaos/ignored.json";
/// Of the files that this Chaos writes. Another one can mean something else with the same words.
const VERSION: u32 = 1;
const MOST_CHARS: usize = 500;

/// One change that is set aside: its key, the file it is in, and why.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Relative to the project folder.
    pub file: String,
    pub function: String,
    pub statement: String,
    pub mutator: Mutator,
    pub original: String,
    pub replacement: String,
    pub occurrence: u32,
    pub of: u32,
    pub reason: String,
}

impl Entry {
    fn new(file: &str, key: &MutantKey, reason: &str) -> Entry {
        Entry {
            file: file.to_string(),
            function: key.function.clone(),
            statement: key.statement.clone(),
            mutator: key.mutator,
            original: key.original.clone(),
            replacement: key.replacement.clone(),
            occurrence: key.occurrence,
            of: key.of,
            reason: reason.to_string(),
        }
    }

    pub fn key(&self) -> MutantKey {
        MutantKey {
            function: self.function.clone(),
            statement: self.statement.clone(),
            mutator: self.mutator,
            original: self.original.clone(),
            replacement: self.replacement.clone(),
            occurrence: self.occurrence,
            of: self.of,
        }
    }

    fn is_for(&self, file: &str, key: &MutantKey) -> bool {
        self.file == file && self.key() == *key
    }
}

/// What the file holds: at most one entry for each change, sorted so that a diff stays small.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ignored {
    entries: Vec<Entry>,
}

impl Ignored {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entries of `file`, relative to the project folder, by key.
    pub fn of_file(&self, file: &str) -> BTreeMap<MutantKey, &Entry> {
        let of_file = self.entries.iter().filter(|e| e.file == file);
        of_file.map(|entry| (entry.key(), entry)).collect()
    }

    /// Sets the change aside. One that is already there gets the new reason.
    fn set(&mut self, entry: Entry) {
        let key = entry.key();
        self.entries.retain(|e| !e.is_for(&entry.file, &key));
        self.entries.push(entry);
        self.entries.sort();
    }

    fn remove(&mut self, file: &str, key: &MutantKey) -> Option<Entry> {
        let index = self.entries.iter().position(|e| e.is_for(file, key))?;
        Some(self.entries.remove(index))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OnDisk {
    version: u32,
    ignored: Vec<Entry>,
}

#[derive(Debug, thiserror::Error)]
pub enum IgnoredError {
    #[error(
        "{} is a link. Chaos reads and writes {FILE} only as a real folder and file in the project, so that it never writes outside it.",
        .0.display()
    )]
    Link(PathBuf),
    #[error("{} is not a {what}, so Chaos does not use it", .path.display())]
    NotA { path: PathBuf, what: &'static str },
    #[error("cannot read {}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("cannot write {}: {source}", .path.display())]
    Write { path: PathBuf, source: io::Error },
    #[error("{} is broken: {reason}. Fix it, or remove what is wrong.", .path.display())]
    Broken { path: PathBuf, reason: String },
    #[error("{} has version {version}, which this Chaos does not know", .path.display())]
    Version { path: PathBuf, version: u32 },
    #[error("the reason {0}")]
    Reason(&'static str),
    #[error("give the number of at least one change")]
    NoNumber,
    #[error("run {run} has no change #{number}, so nothing is written")]
    Unknown { run: RunId, number: u32 },
    #[error(
        "change #{number} of run {run} was caught, so there is nothing to ignore. Nothing is written."
    )]
    Caught { run: RunId, number: u32 },
    #[error(
        "change #{number} of run {run} has no result in that run, and only a change that survived or was not reached can be ignored. Nothing is written."
    )]
    NoResult { run: RunId, number: u32 },
    #[error("change #{number} of run {run} is not ignored, so nothing is written")]
    NotIgnored { run: RunId, number: u32 },
    #[error("the project of run {run} was at {}, and that is not a folder of its own any more", .root.display())]
    Moved { run: RunId, root: PathBuf },
}

/// The reason, trimmed, or why it cannot be one.
pub(crate) fn checked_reason(reason: &str) -> Result<&str, IgnoredError> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(IgnoredError::Reason(
            "is empty, and every ignored change needs one",
        ));
    }
    if reason.contains(['\n', '\r']) {
        return Err(IgnoredError::Reason("has to be one line"));
    }
    if reason.chars().count() > MOST_CHARS {
        return Err(IgnoredError::Reason("has more than 500 characters"));
    }
    Ok(reason)
}

/// The file of the project in `root`. Without one nothing is ignored.
pub fn load_ignored(root: &Path) -> Result<Ignored, IgnoredError> {
    let Some(folder) = Folder::open(root, false)? else {
        return Ok(Ignored::default());
    };
    let path = folder.file();
    let text = match folder.read() {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(Ignored::default()),
        Err(error) => return Err(error),
    };
    let broken = |reason: String| IgnoredError::Broken {
        path: path.clone(),
        reason,
    };
    // Before the rest, which can look different in another version.
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    let Version { version } = serde_json::from_slice(&text).map_err(|e| broken(e.to_string()))?;
    if version != VERSION {
        return Err(IgnoredError::Version { path, version });
    }
    let on_disk: OnDisk = serde_json::from_slice(&text).map_err(|e| broken(e.to_string()))?;
    let mut ignored = Ignored::default();
    for entry in on_disk.ignored {
        if let Err(error) = checked_reason(&entry.reason) {
            return Err(broken(format!(
                "for {} in {}, {error}",
                entry.original, entry.file
            )));
        }
        if ignored
            .entries
            .iter()
            .any(|e| e.is_for(&entry.file, &entry.key()))
        {
            let change = format!("{} -> {}", entry.original, entry.replacement);
            return Err(broken(format!("{change} in {} is in it twice", entry.file)));
        }
        ignored.entries.push(entry);
    }
    ignored.entries.sort();
    Ok(ignored)
}

/// Writes the whole file, so whoever reads it sees the old one or the new one.
fn save(root: &Path, ignored: &Ignored) -> Result<PathBuf, IgnoredError> {
    let on_disk = OnDisk {
        version: VERSION,
        ignored: ignored.entries.clone(),
    };
    let folder = Folder::open(root, true)?.ok_or_else(|| IgnoredError::NotA {
        path: root.join(FOLDER),
        what: "folder",
    })?;
    let path = folder.file();
    let mut text = serde_json::to_string_pretty(&on_disk).map_err(|e| IgnoredError::Write {
        path: path.clone(),
        source: io::Error::other(e),
    })?;
    text.push('\n');
    folder.write(text.as_bytes())?;
    Ok(path)
}

/// `.chaos` of a project, open, so that a link put in its place later changes nothing.
struct Folder {
    path: PathBuf,
    dir: File,
}

impl Folder {
    /// `None` when there is none and `create` is false.
    fn open(root: &Path, create: bool) -> Result<Option<Folder>, IgnoredError> {
        let path = root.join(FOLDER);
        if create {
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => return Err(IgnoredError::Write { path, source }),
            }
        }
        let opened = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path);
        match opened {
            Ok(dir) => Ok(Some(Folder { path, dir })),
            Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
            Err(error) => Err(refused(path, error, "folder")),
        }
    }

    fn file(&self) -> PathBuf {
        self.path.join(NAME.to_string_lossy().as_ref())
    }

    /// `None` when there is no file.
    fn read(&self) -> Result<Option<Vec<u8>>, IgnoredError> {
        let path = self.file();
        // Without waiting for whoever is at the other end of a pipe.
        let flags = libc::O_RDONLY | libc::O_NONBLOCK;
        let mut file = match open_in(&self.dir, NAME, flags) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(refused(path, error, "file")),
        };
        let read = |source| IgnoredError::Read {
            path: path.clone(),
            source,
        };
        if !file.metadata().map_err(read)?.is_file() {
            return Err(IgnoredError::NotA { path, what: "file" });
        }
        let mut text = Vec::new();
        file.read_to_end(&mut text).map_err(read)?;
        Ok(Some(text))
    }

    /// Into a new file next to it, which then takes its place.
    fn write(&self, text: &[u8]) -> Result<(), IgnoredError> {
        let path = self.file();
        // What is there must be a file, not a link or a folder that the rename would replace.
        self.read()?;
        let write = |source| IgnoredError::Write {
            path: path.clone(),
            source,
        };
        let name = format!(
            ".ignored.json.new-{}-{:08x}",
            std::process::id(),
            crate::sandbox::random_u32()
        );
        let temporary = CString::new(name).map_err(|e| write(io::Error::other(e)))?;
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
        let mut file = open_in(&self.dir, &temporary, flags).map_err(write)?;
        let written = (file.write_all(text))
            // Some file systems only tell here that the disk is full.
            .and_then(|()| file.sync_all())
            .and_then(|()| rename_in(&self.dir, &temporary, NAME));
        if let Err(source) = written {
            remove_in(&self.dir, &temporary);
            return Err(write(source));
        }
        Ok(())
    }
}

/// Why a folder or file cannot be used, with a link named as one.
fn refused(path: PathBuf, error: io::Error, what: &'static str) -> IgnoredError {
    let is_link = fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
    if is_link {
        IgnoredError::Link(path)
    } else if error.raw_os_error() == Some(libc::ENOTDIR) {
        IgnoredError::NotA { path, what }
    } else {
        IgnoredError::Read {
            path,
            source: error,
        }
    }
}

/// Opens `name` in `dir`, never through a link.
fn open_in(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir` is open and `name` ends in a nul. The new descriptor is owned by the `File`.
    unsafe {
        let fd = libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o666 as libc::c_uint);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
}

fn rename_in(dir: &File, from: &CStr, to: &CStr) -> io::Result<()> {
    let fd = dir.as_raw_fd();
    // SAFETY: `dir` is open and both names end in a nul.
    if unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn remove_in(dir: &File, name: &CStr) {
    // SAFETY: `dir` is open and `name` ends in a nul. A failure leaves a file that is never read.
    unsafe {
        libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0);
    }
}

/// What `ignore` did, change by change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct IgnoreReport {
    /// The file that was written.
    pub file: String,
    /// The run whose numbers these are.
    pub run: String,
    /// True when the changes were brought back, false when they were set aside.
    pub removed: bool,
    /// By number.
    pub changes: Vec<IgnoredChange>,
}

/// A change that is set aside. In an audit as the file has it now, and in the answer of `ignore`
/// as the run knows it: the code without layout, on the line it had then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct IgnoredChange {
    pub number: u32,
    pub line: u32,
    pub function: String,
    pub mutator: Mutator,
    pub original: String,
    pub replacement: String,
    pub reason: String,
}

impl Shown for IgnoreReport {
    fn notes(&self) -> &[String] {
        &[]
    }

    fn text(&self) -> String {
        let what = if self.removed {
            "No longer ignored"
        } else {
            "Ignored"
        };
        let mut out = format!("{what}, written to {}:\n", self.file);
        for change in &self.changes {
            let _ = writeln!(
                out,
                " line {}  {}   {}   {}  ->  {}   #{}\n          {}",
                change.line,
                change.function,
                name(change.mutator),
                change.original,
                change.replacement,
                change.number,
                change.reason
            );
        }
        out
    }
}

/// Sets these changes of the run aside, for good, with the reason. Only one that survived or was
/// not reached can be, and with one that cannot, nothing is written.
pub fn ignore(
    run: &RunId,
    numbers: &[u32],
    reason: &str,
    user: &UserSettings,
) -> Result<IgnoreReport, AuditError> {
    let reason = checked_reason(reason)?;
    change(run, numbers, user, Some(reason))
}

/// Brings these changes of the run back, so that they are tested again.
pub fn unignore(
    run: &RunId,
    numbers: &[u32],
    user: &UserSettings,
) -> Result<IgnoreReport, AuditError> {
    change(run, numbers, user, None)
}

/// Ignores with `reason`, and brings back without.
fn change(
    id: &RunId,
    numbers: &[u32],
    user: &UserSettings,
    reason: Option<&str>,
) -> Result<IgnoreReport, AuditError> {
    if numbers.is_empty() {
        return Err(IgnoredError::NoNumber.into());
    }
    // The run has the keys, so its file may have moved since.
    let run = runs::load(id)?;
    let root = root_of(&run, user)?;
    let file = shown_name(&run.file, &run.root);
    let mut ignored = load_ignored(&root)?;
    let mut changes = Vec::new();
    let numbers: BTreeSet<u32> = numbers.iter().copied().collect();
    for number in numbers {
        let run_id = || id.clone();
        let saved = (run.mutants.iter()).find(|m| m.number == number);
        let saved = saved.ok_or_else(|| IgnoredError::Unknown {
            run: run_id(),
            number,
        })?;
        let key = &saved.key;
        let reason = match reason {
            Some(reason) => {
                match &saved.result {
                    SavedResult::Survived { .. }
                    | SavedResult::NotReached
                    | SavedResult::Ignored { .. } => {}
                    SavedResult::Killed { .. } | SavedResult::TimedOut => {
                        let run = run_id();
                        return Err(IgnoredError::Caught { run, number }.into());
                    }
                    SavedResult::NotMeasured { .. }
                    | SavedResult::NotRun { .. }
                    | SavedResult::CouldNotBeSwitched { .. } => {
                        let run = run_id();
                        return Err(IgnoredError::NoResult { run, number }.into());
                    }
                }
                ignored.set(Entry::new(&file, key, reason));
                reason.to_string()
            }
            None => {
                let entry = ignored.remove(&file, key);
                let run = run_id();
                entry
                    .ok_or(IgnoredError::NotIgnored { run, number })?
                    .reason
            }
        };
        changes.push(IgnoredChange {
            number,
            line: saved.line,
            function: key.function.clone(),
            mutator: key.mutator,
            original: key.original.clone(),
            replacement: key.replacement.clone(),
            reason,
        });
    }
    let path = save(&root, &ignored)?;
    Ok(IgnoreReport {
        file: path.display().to_string(),
        run: id.to_string(),
        removed: reason.is_none(),
        changes,
    })
}

/// The project folder of the run, if Chaos may still use it and it is still a folder of its own.
fn root_of(run: &SavedRun, user: &UserSettings) -> Result<PathBuf, AuditError> {
    let moved = || IgnoredError::Moved {
        run: run.id.clone(),
        root: run.root.clone(),
    };
    let real = run.root.canonicalize().map_err(|_| moved())?;
    if real != run.root || !real.is_dir() {
        return Err(moved().into());
    }
    check_allowed(&real, user)?;
    Ok(real)
}

#[cfg(test)]
mod tests;
