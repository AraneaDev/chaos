//! `.chaos/ignored.json`: the changes that somebody has set aside for good, each with the
//! reason. It is the one file that Chaos writes in a project, and only through `ignore`.
//!
//! ```text
//! <project>/.chaos/ignored.json     meant to be committed
//! ```

use crate::audit::{AuditError, keys_now, shown_name};
use crate::config::UserSettings;
use crate::identity::MutantKey;
use crate::mutant::Mutator;
use crate::project::{Language, locate};
use crate::report::{Shown, name};
use crate::runs::{self, RunId, SavedResult, SavedRun};
use crate::sandbox::{cache_folder, own_folder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CStr;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const FOLDER: &str = ".chaos";
const NAME: &CStr = c"ignored.json";
/// What is written before it takes the place of `NAME`.
const TEMPORARY: &CStr = c".ignored.json.new";
/// In the cache folder of Chaos.
const LOCKS_DIR: &str = "locks";
/// The path in the project, as the report names it.
pub const FILE: &str = ".chaos/ignored.json";
/// Of the files that this Chaos writes. Another one can mean something else with the same words.
const VERSION: u32 = 1;
const MOST_CHARS: usize = 500;
/// How long `ignore` waits for another one. Writing the file takes milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(10);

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
    /// With the number of each change and the reason that is there. Only for who asks first.
    #[error("these changes are ignored for another reason already, so nothing is written")]
    OtherReasons(Vec<(u32, String)>),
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
    #[error(
        "change #{number} of run {run} is a possible weak spot: whether the tests notice it is only known once these tests work: {tests}. Repair them and check the run again, and ignore it then if no test should notice it. Nothing is written."
    )]
    OnlyPossible {
        run: RunId,
        number: u32,
        tests: String,
    },
    #[error("change #{number} of run {run} is not ignored, so nothing is written")]
    NotIgnored { run: RunId, number: u32 },
    #[error(
        "the project of run {run} was {}, and an audit of its file uses {} now, so nothing is written. Audit the file again and give the numbers of that run.",
        .was.display(), .now.display()
    )]
    OtherRoot {
        run: RunId,
        was: PathBuf,
        now: PathBuf,
    },
    #[error(
        "the file of run {run}, {}, is not there any more, so Chaos cannot tell which project reads its entries. Nothing is written. Its entries can be deleted from {} by hand.",
        .file.display(), .ignored.display()
    )]
    FileGone {
        run: RunId,
        file: PathBuf,
        ignored: PathBuf,
    },
    #[error("cannot lock the ignore file of the project: {0}")]
    Lock(String),
}

/// The reason, trimmed, or why it cannot be one.
pub(crate) fn checked_reason(reason: &str) -> Result<&str, IgnoredError> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(IgnoredError::Reason(
            "is empty, and every ignored change needs one",
        ));
    }
    // A control character or a Unicode line end would print as something else on a terminal.
    if reason
        .chars()
        .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
    {
        return Err(IgnoredError::Reason(
            "has to be one line, without control characters",
        ));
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

    fn temporary(&self) -> PathBuf {
        self.path.join(TEMPORARY.to_string_lossy().as_ref())
    }

    /// `None` when there is no file.
    fn read(&self) -> Result<Option<Vec<u8>>, IgnoredError> {
        let Some((mut file, _)) = self.existing()? else {
            return Ok(None);
        };
        let mut text = Vec::new();
        file.read_to_end(&mut text)
            .map_err(|source| IgnoredError::Read {
                path: self.file(),
                source,
            })?;
        Ok(Some(text))
    }

    /// The file, open, with its mode, or `None` when there is none.
    fn existing(&self) -> Result<Option<(File, u32)>, IgnoredError> {
        let path = self.file();
        // Without waiting for whoever is at the other end of a pipe.
        let flags = libc::O_RDONLY | libc::O_NONBLOCK;
        let file = match open_in(&self.dir, NAME, flags) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(refused(path, error, "file")),
        };
        let meta = file.metadata().map_err(|source| IgnoredError::Read {
            path: path.clone(),
            source,
        })?;
        if !meta.is_file() {
            return Err(IgnoredError::NotA { path, what: "file" });
        }
        Ok(Some((file, meta.permissions().mode() & 0o7777)))
    }

    /// Into a new file next to it, which then takes its place.
    fn write(&self, text: &[u8]) -> Result<(), IgnoredError> {
        let path = self.file();
        // What is there must be a file, not a link or a folder that the rename would replace.
        let mode = self.existing()?.map(|(_, mode)| mode);
        // Named after the file that it is about, so that the user knows what is in the way.
        let write = |path: PathBuf| move |source| IgnoredError::Write { path, source };
        // One name, under the lock: what a killed `ignore` left goes here, also a link.
        let temporary = TEMPORARY;
        remove_in(&self.dir, temporary);
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
        let mut file = open_in(&self.dir, temporary, flags).map_err(write(self.temporary()))?;
        // A new file has the mode of the umask, one that is there keeps its own.
        let kept = mode.map_or(Ok(()), |mode| {
            file.set_permissions(fs::Permissions::from_mode(mode))
        });
        let written = kept
            .and_then(|()| file.write_all(text))
            // Some file systems only tell here that the disk is full.
            .and_then(|()| file.sync_all())
            .map_err(write(self.temporary()))
            .and_then(|()| rename_in(&self.dir, temporary, NAME).map_err(write(path)));
        if written.is_err() {
            remove_in(&self.dir, temporary);
        }
        written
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
    /// What you should know, such as that the file has changed since the run.
    pub notes: Vec<String>,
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
        &self.notes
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

/// With a reason, sets these changes of the run aside for good. Only one that survived or was not
/// reached can be, and with one that cannot, nothing is written. Without, brings them back, so
/// that they are tested again.
pub fn ignore(
    id: &RunId,
    numbers: &[u32],
    reason: Option<&str>,
    user: &UserSettings,
) -> Result<IgnoreReport, AuditError> {
    ignore_seen(id, numbers, reason, &|_, _| true, user)
}

/// The same, but writes nothing when it would take away a reason that nobody has seen. That is
/// decided while no other `ignore` can write.
pub(crate) fn ignore_seen(
    id: &RunId,
    numbers: &[u32],
    reason: Option<&str>,
    is_seen: &dyn Fn(u32, &str) -> bool,
    user: &UserSettings,
) -> Result<IgnoreReport, AuditError> {
    let reason = reason.map(checked_reason).transpose()?;
    if numbers.is_empty() {
        return Err(IgnoredError::NoNumber.into());
    }
    let run = runs::load(id)?;
    if fs::symlink_metadata(&run.file).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(IgnoredError::FileGone {
            run: id.clone(),
            file: run.file,
            ignored: run.root.join(FILE),
        }
        .into());
    }
    // Where an audit of the file reads now. Another root would get a file that no audit reads.
    let location = locate(&run.file, user)?;
    if location.root != run.root {
        return Err(IgnoredError::OtherRoot {
            run: id.clone(),
            was: run.root,
            now: location.root,
        }
        .into());
    }
    let file = shown_name(&location.file, &location.root);
    let cache = cache_folder().map_err(IgnoredError::Lock)?;
    let (path, changes) = update_in(&cache, &location.root, |ignored| {
        let unseen = other_reasons(&run, &file, numbers, reason, ignored, is_seen);
        if !unseen.is_empty() {
            return Err(IgnoredError::OtherReasons(unseen).into());
        }
        apply(id, &run, &file, numbers, reason, ignored)
    })?;
    let mut notes = location.notes;
    if reason.is_some() {
        notes.extend(not_in_the_file_now(id, &run, location.language, &changes));
    }
    Ok(IgnoreReport {
        file: path.display().to_string(),
        run: id.to_string(),
        removed: reason.is_none(),
        changes,
        notes,
    })
}

/// A note when the file has changed since the run, so that some of the new entries match
/// nothing in it now.
fn not_in_the_file_now(
    id: &RunId,
    run: &SavedRun,
    language: Language,
    changes: &[IgnoredChange],
) -> Option<String> {
    let made = match keys_now(&run.file, language, run.strings, &run.mutations_off) {
        Ok(made) => made,
        Err(error) => {
            return Some(format!(
                "Chaos could not read the file as it is now, so it cannot tell whether these changes are still in it: {error}"
            ));
        }
    };
    let numbers: BTreeSet<u32> = changes.iter().map(|c| c.number).collect();
    let gone: Vec<String> = (run.mutants.iter())
        .filter(|m| numbers.contains(&m.number) && !made.contains(&m.key))
        .map(|m| format!("#{}", m.number))
        .collect();
    (!gone.is_empty()).then(|| {
        format!(
            "The file has changed since run {id}: {} are not in it as it is now, so their entries match nothing until that code is back. Audit the file again to ignore what it has now.",
            gone.join(", ")
        )
    })
}

/// The reasons that would be gone after this, and that nobody has seen.
fn other_reasons(
    run: &SavedRun,
    file: &str,
    numbers: &[u32],
    reason: Option<&str>,
    ignored: &Ignored,
    is_seen: &dyn Fn(u32, &str) -> bool,
) -> Vec<(u32, String)> {
    let mutants = run.mutants.iter().filter(|m| numbers.contains(&m.number));
    let entries = mutants.filter_map(|m| {
        let mut entries = ignored.entries().iter();
        let entry = entries.find(|entry| entry.is_for(file, &m.key))?;
        Some((m.number, entry.reason.clone()))
    });
    entries
        .filter(|(at, there)| Some(there.as_str()) != reason && !is_seen(*at, there))
        .collect()
}

/// Makes the change in `ignored`, and says what it did.
fn apply(
    id: &RunId,
    run: &SavedRun,
    file: &str,
    numbers: &[u32],
    reason: Option<&str>,
    ignored: &mut Ignored,
) -> Result<Vec<IgnoredChange>, AuditError> {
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
                    SavedResult::Possible { tests, .. } => {
                        return Err(IgnoredError::OnlyPossible {
                            run: run_id(),
                            number,
                            tests: tests.shown(),
                        }
                        .into());
                    }
                    SavedResult::NotMeasured { .. }
                    | SavedResult::NotRun { .. }
                    | SavedResult::CouldNotBeSwitched { .. } => {
                        let run = run_id();
                        return Err(IgnoredError::NoResult { run, number }.into());
                    }
                }
                ignored.set(Entry::new(file, key, reason));
                reason.to_string()
            }
            None => {
                let entry = ignored.remove(file, key);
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
    Ok(changes)
}

/// Reads the file of the project in `root`, changes it and writes it, while no other `ignore`
/// does the same to it. The lock is in the cache folder, never in the project.
fn update_in<T>(
    cache: &Path,
    root: &Path,
    change: impl FnOnce(&mut Ignored) -> Result<T, AuditError>,
) -> Result<(PathBuf, T), AuditError> {
    let _held = lock(cache, root, LOCK_WAIT)?;
    let mut ignored = load_ignored(root)?;
    let done = change(&mut ignored)?;
    Ok((save(root, &ignored)?, done))
}

/// Held until it is dropped. One file for each project, named after its folder. Tried again
/// for at most `wait`, so that Ctrl-C still works while another `ignore` holds it.
fn lock(cache: &Path, root: &Path, wait: Duration) -> Result<File, IgnoredError> {
    let folder = own_folder(cache, LOCKS_DIR).map_err(IgnoredError::Lock)?;
    let digest = Sha256::digest(root.as_os_str().as_bytes());
    let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    let path = folder.join(format!("{name}.lock"));
    let failed = |error: io::Error| IgnoredError::Lock(format!("{}: {error}", path.display()));
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(failed)?;
    let until = Instant::now() + wait;
    loop {
        // SAFETY: the descriptor is open. The lock goes when the file is closed.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(50));
            }
            io::ErrorKind::WouldBlock => {
                return Err(IgnoredError::Lock(format!(
                    "another ignore has held {} for {} seconds. Try again when it is done.",
                    path.display(),
                    wait.as_secs_f32()
                )));
            }
            _ => return Err(failed(error)),
        }
    }
}

#[cfg(test)]
mod tests;
