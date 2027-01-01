//! The results of earlier audits, one file for each, so that a later command can use them.
//!
//! ```text
//! <cache>/chaos/runs/<id>.json     mode 0600, in a folder of 0700
//! ```

use crate::audit::AuditError;
use crate::identity::MutantKey;
use crate::left_out::{Named, Reach};
use crate::mutant::{Mutant, Mutator, Outcome};
use crate::report::LineRange;
use crate::sandbox::{RUNS_DIR, cache_folder, own_folder, random_u32};
use crate::schedule::Results;
use crate::skips::SkippedTests;
use crate::switches::LeftOut;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Of the files that this Chaos writes. Another one can mean something else with the same words. Those
/// up to 3 can say that a change was caught when only another worker was in the way of the test, 4
/// knows nothing of Rust, and up to 5 can say that a change survived when the test got its answer
/// from what another change had started. Up to 6 a change that a test which was left out gets to can
/// be told as one that survived, or only as not measured. New kinds of changes need no other number: a change that is
/// in no run is tested.
pub const VERSION: u32 = 7;
const KEPT: usize = 200;
/// All of them together. That of a large file can take some megabytes.
const MOST_MEGABYTES: u64 = 500;
const MOST_BYTES: u64 = MOST_MEGABYTES * 1_000_000;
/// What an audit that was killed while it saved has left can go after this long.
const ABANDONED: Duration = Duration::from_secs(60 * 60);
const UNFINISHED: &str = ".new-";

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// 6 to 12 hex digits. It is part of a path, so nothing else can be one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct RunId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not the id of a run, which has 6 to 12 of the digits 0-9 and a-f")]
pub struct NotARunId(String);

impl FromStr for RunId {
    type Err = NotARunId;

    fn from_str(text: &str) -> Result<RunId, NotARunId> {
        if !(6..=12).contains(&text.len()) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(NotARunId(text.to_string()));
        }
        Ok(RunId(text.to_ascii_lowercase()))
    }
}

impl TryFrom<String> for RunId {
    type Error = NotARunId;

    fn try_from(text: String) -> Result<RunId, NotARunId> {
        text.parse()
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRun {
    pub version: u32,
    pub id: RunId,
    /// In seconds since 1970.
    pub saved_at: u64,
    /// The project.
    pub root: PathBuf,
    /// The audited file, absolute.
    pub file: PathBuf,
    pub strings: bool,
    /// What was switched off. A check of the run makes its changes with these, since some are
    /// only made with them, such as a `not` in front of `a is None` while `equality` is off.
    /// Required: a run without it cannot say what was off.
    pub mutations_off: Vec<Mutator>,
    /// The hash of the audited code. Not there in a run of before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// How many changes were not tested because another one covers them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub covered: usize,
    /// The audit stopped before every result was in.
    pub partial: bool,
    /// A test file that could load the file was not run to its end, or a test was left out as
    /// unreliable. A change that survived then may still be caught by it.
    pub left_tests_out: bool,
    /// The whole file was audited and the audit did not stop early. A mutant can still have no
    /// result, with the reason, as when the tests could not say anything about it.
    pub complete: bool,
    /// Which part of the file was audited. Required: without it a later command cannot tell.
    pub limit: Limit,
    /// What the project was like, for using the results again.
    pub fingerprint: Option<String>,
    /// What the report said about the project and its tests, so that an audit that uses these
    /// results again can say it too.
    pub notes: Vec<String>,
    /// Test files that could load the file and were not used, and those that do not seem to load
    /// it and were not tried, as in the report.
    pub test_files_left_out: usize,
    pub test_files_not_tried: usize,
    /// As in the report.
    pub no_test_loads_file: bool,
    pub unreliable_tests: Vec<String>,
    /// Tests that failed without any change, which were left out too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing_tests: Vec<String>,
    pub still_running: Option<String>,
    /// Those that the audit was to test, also when it could not.
    pub mutants: Vec<SavedMutant>,
    /// The tests that were skipped, when the report told of them. After the mutants: what stands
    /// before them is read of every run.
    #[serde(
        default,
        deserialize_with = "crate::skips::if_readable",
        skip_serializing_if = "Option::is_none"
    )]
    pub skipped: Option<SkippedTests>,
}

/// The limits of an audit, as its report gives them. All absent for the whole file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub lines: Option<Vec<LineRange>>,
    pub diff_base: Option<String>,
    /// With `diff_base`: absent when the file was new since then, empty when nothing changed.
    pub changed_lines: Option<Vec<LineRange>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMutant {
    /// As the report gives it.
    pub number: u32,
    pub key: MutantKey,
    pub line: u32,
    pub result: SavedResult,
    /// The run that measured the result, when it was not this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_in: Option<RunId>,
}

/// An `Outcome` as it is in the report, where a mutant without a switch has one of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedResult {
    Killed {
        test: String,
    },
    TimedOut,
    Survived {
        tests_run: usize,
    },
    NotReached,
    /// No test that works notices it, and these tests that were left out could.
    Possible {
        reach: Reach,
        tests: Named,
    },
    NotMeasured {
        reason: String,
    },
    NotRun {
        reason: String,
    },
    CouldNotBeSwitched {
        reason: String,
    },
    /// Set aside in `.chaos/ignored.json`, so not tested.
    Ignored {
        reason: String,
    },
}

impl From<&Outcome> for SavedResult {
    fn from(outcome: &Outcome) -> SavedResult {
        match outcome {
            Outcome::Killed { test } => SavedResult::Killed { test: test.clone() },
            Outcome::TimedOut => SavedResult::TimedOut,
            Outcome::Survived { tests_run } => SavedResult::Survived {
                tests_run: *tests_run,
            },
            Outcome::NotReached => SavedResult::NotReached,
            Outcome::Possible { reach, tests } => SavedResult::Possible {
                reach: *reach,
                tests: tests.clone(),
            },
            Outcome::NotMeasured { reason } => SavedResult::NotMeasured {
                reason: (*reason).to_string(),
            },
            Outcome::NotRun { reason } => SavedResult::NotRun {
                reason: (*reason).to_string(),
            },
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The cache folder cannot be used, with the reason.
    #[error("{0}")]
    Folder(String),
    #[error("cannot write {}: {source}", .path.display())]
    Write { path: PathBuf, source: io::Error },
    #[error(
        "there is no run {0}. Runs are kept for the last {KEPT} audits, or for fewer when those take more than {MOST_MEGABYTES} MB."
    )]
    Unknown(RunId),
    #[error("cannot read {}: {source}", .path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("the saved run {} is broken: {reason}", .path.display())]
    Broken { path: PathBuf, reason: String },
    #[error("{} was saved by another version of Chaos, and this one cannot use it. {}", .path.display(), audit_again(.file.as_deref()))]
    Version {
        path: PathBuf,
        /// The audited one, when it can be read in that format.
        file: Option<PathBuf>,
    },
    #[error("{0}")]
    Keys(#[from] Box<AuditError>),
}

fn audit_again(file: Option<&Path>) -> String {
    match file {
        Some(file) => format!("Run `chaos audit` again on {}.", file.display()),
        None => "Run `chaos audit` again on the file that it was about.".into(),
    }
}

/// What the report says about each of `mutants`, by their number.
pub(crate) fn results_of(
    mutants: &[Mutant],
    results: &Results,
    left_out: &[LeftOut],
) -> HashMap<u32, SavedResult> {
    let switchless: HashMap<u32, &str> = left_out.iter().map(|l| (l.id, l.reason)).collect();
    let of = |mutant: &Mutant| {
        let result = match switchless.get(&mutant.id) {
            Some(reason) => SavedResult::CouldNotBeSwitched {
                reason: (*reason).to_string(),
            },
            None => results.outcomes.get(&mutant.id)?.into(),
        };
        Some((mutant.id, result))
    };
    mutants.iter().filter_map(of).collect()
}

/// Since 1970.
pub(crate) fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// An id that no saved run has.
pub fn free_id() -> Result<RunId, RunError> {
    free_id_in(&cache()?)
}

/// Writes the run, and removes the oldest ones. Gives the id it has got: another one than in `run`
/// when that is taken by now.
pub fn save(run: SavedRun) -> Result<RunId, RunError> {
    save_in(&cache()?, run)
}

pub fn load(id: &RunId) -> Result<SavedRun, RunError> {
    load_in(&cache()?, id)
}

/// The saved runs of `file` in the project at `root` that saw it as `fingerprint` says, the
/// newest first. One that cannot be read is left out: that costs a test, not a result.
pub fn earlier(root: &Path, file: &Path, fingerprint: &str) -> Vec<SavedRun> {
    cache().map_or_else(
        |_| Vec::new(),
        |cache| earlier_in(&cache, root, file, fingerprint),
    )
}

/// The first part of a saved run, without its mutants.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Head {
    /// Another one than `VERSION` when another version of Chaos saved it. Then `load` refuses it.
    pub version: u32,
    pub id: RunId,
    pub saved_at: u64,
    pub file: PathBuf,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    limit: Limit,
}

impl Head {
    /// Whether it is a run of the whole file. The time can have been up before its end.
    pub fn is_whole(&self) -> bool {
        self.limit == Limit::default()
    }
}

/// When a run was last saved or removed. Nothing when there is none.
pub fn changed_at() -> Option<SystemTime> {
    let folder = cache().ok()?.join("chaos").join(RUNS_DIR);
    folder.metadata().ok()?.modified().ok()
}

/// The saved runs of files below `folder`, the newest first. One that cannot be read is left out.
/// `read` holds those that were read before, because a run never changes.
pub fn below(folder: &Path, read: &mut HashMap<RunId, Option<Head>>) -> Vec<Head> {
    cache().map_or_else(|_| Vec::new(), |cache| below_in(&cache, folder, read))
}

fn below_in(cache: &Path, below: &Path, read: &mut HashMap<RunId, Option<Head>>) -> Vec<Head> {
    let Some(folder) = folder_if_there(cache) else {
        return Vec::new();
    };
    let mut before = std::mem::take(read);
    for id in ids_in(&folder) {
        let head = before
            .remove(&id)
            .unwrap_or_else(|| head_of(&path_in(&folder, &id)).filter(|head| head.id == id));
        read.insert(id, head);
    }
    let heads = read.values().flatten();
    let heads = heads.filter(|head| head.file.starts_with(below)).cloned();
    let mut heads: Vec<Head> = heads.collect();
    heads.sort_by(|a, b| (b.saved_at, &b.id.0).cmp(&(a.saved_at, &a.id.0)));
    heads
}

/// Where the mutants begin. In a string of the JSON a quote has a backslash before it, so this
/// stands nowhere else.
const MUTANTS: &[u8] = br#","mutants":["#;
/// The notes and the fingerprint are before the mutants, and take far less than this.
const HEAD_BYTES: u64 = 256 * 1024;

/// Reads no more of the file than its first part, because the mutants can take megabytes.
fn head_of(path: &Path) -> Option<Head> {
    let mut start = Vec::new();
    let file = open(path).ok()?;
    (&file).take(HEAD_BYTES).read_to_end(&mut start).ok()?;
    match start
        .windows(MUTANTS.len())
        .position(|part| part == MUTANTS)
    {
        Some(at) => {
            start.truncate(at);
            start.push(b'}');
        }
        // Another version can have it elsewhere.
        None => start = read(path).ok()?,
    }
    serde_json::from_slice(&start).ok()
}

/// Reading makes no folder.
fn folder_if_there(cache: &Path) -> Option<PathBuf> {
    let is_there = cache.join("chaos").join(RUNS_DIR).exists();
    is_there.then(|| folder_in(cache).ok()).flatten()
}

fn ids_in(folder: &Path) -> impl Iterator<Item = RunId> + use<> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter_map(|entry| {
        let name = entry.file_name();
        name.to_str()?.strip_suffix(".json")?.parse::<RunId>().ok()
    })
}

fn earlier_in(cache: &Path, root: &Path, file: &Path, fingerprint: &str) -> Vec<SavedRun> {
    if fingerprint.is_empty() {
        return Vec::new();
    }
    let Some(folder) = folder_if_there(cache) else {
        return Vec::new();
    };
    // Most runs are of other files or saw another project. The fingerprint stands before the
    // mutants, so the start of the file tells without reading or parsing all of it.
    let mentions = |id: &RunId| {
        let Ok(file) = fs::File::open(path_in(&folder, id)) else {
            return false;
        };
        let mut start = Vec::new();
        if file.take(256 * 1024).read_to_end(&mut start).is_err() {
            return false;
        }
        let has = |what: &[u8]| start.windows(what.len()).any(|part| part == what);
        has(fingerprint.as_bytes()) || !has(br#""mutants":"#)
    };
    let mut runs: Vec<SavedRun> = ids_in(&folder)
        .filter(mentions)
        .filter_map(|id| load_in(cache, &id).ok())
        .filter(|run| {
            run.root == root && run.file == file && run.fingerprint.as_deref() == Some(fingerprint)
        })
        .collect();
    runs.sort_by(|a, b| {
        b.saved_at
            .cmp(&a.saved_at)
            .then_with(|| b.id.0.cmp(&a.id.0))
    });
    runs
}

fn cache() -> Result<PathBuf, RunError> {
    cache_folder().map_err(RunError::Folder)
}

fn folder_in(cache: &Path) -> Result<PathBuf, RunError> {
    own_folder(cache, RUNS_DIR).map_err(RunError::Folder)
}

fn path_in(folder: &Path, id: &RunId) -> PathBuf {
    folder.join(format!("{id}.json"))
}

fn free_id_in(cache: &Path) -> Result<RunId, RunError> {
    let folder = folder_in(cache)?;
    let is_free = |id: &RunId| fs::symlink_metadata(path_in(&folder, id)).is_err();
    let mut short = (0..20).map(|_| RunId(format!("{:06x}", random_u32() >> 8)));
    let long = || RunId(format!("{:08x}{:04x}", random_u32(), random_u32() >> 16));
    Ok(short.find(is_free).unwrap_or_else(long))
}

fn save_in(cache: &Path, mut run: SavedRun) -> Result<RunId, RunError> {
    let folder = folder_in(cache)?;
    let mut tries_left = 20;
    loop {
        let path = path_in(&folder, &run.id);
        match write_whole(&folder, &path, &run) {
            Ok(()) => {
                clear(&folder, &path);
                return Ok(run.id);
            }
            // Another audit has saved its run under this id since it was free.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && tries_left > 0 => {
                tries_left -= 1;
                run.id = free_id_in(cache)?;
            }
            Err(source) => return Err(RunError::Write { path, source }),
        }
    }
}

/// Whoever reads the run sees all of it or none, and one that is there stays as it is.
fn write_whole(folder: &Path, path: &Path, run: &SavedRun) -> io::Result<()> {
    let text = serde_json::to_vec(run)?;
    let name = format!("{UNFINISHED}{}-{:08x}", std::process::id(), random_u32());
    let unfinished = folder.join(name);
    // Unlike a rename, a link never takes the place of another file.
    let written = write_new(&unfinished, &text).and_then(|()| fs::hard_link(&unfinished, path));
    let _ = fs::remove_file(&unfinished);
    written
}

fn write_new(path: &Path, text: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    file.write_all(text)?;
    // Some file systems only tell here that the disk is full.
    file.sync_all()
}

/// Removes all but the newest runs, as many as may stay, and never `saved`. Another process can do the same at this
/// moment, and what cannot be removed now goes another time, so nothing here is an error.
fn clear(folder: &Path, saved: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut runs: Vec<(SystemTime, PathBuf, u64)> = Vec::new();
    let mut bytes = fs::symlink_metadata(saved).map_or(0, |meta| meta.len());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(changed) = meta.modified() else {
            continue;
        };
        let path = entry.path();
        if name.starts_with(UNFINISHED) {
            if changed.elapsed().is_ok_and(|age| age > ABANDONED) {
                let _ = fs::remove_file(path);
            }
        } else if path != saved
            && (name.strip_suffix(".json")).is_some_and(|id| id.parse::<RunId>().is_ok())
        {
            runs.push((changed, path, meta.len()));
        }
    }
    runs.sort_unstable_by(|a, b| b.cmp(a));
    for (index, (_, path, length)) in runs.iter().enumerate() {
        bytes += length;
        if index + 1 >= KEPT || bytes > MOST_BYTES {
            let _ = fs::remove_file(path);
        }
    }
}

fn load_in(cache: &Path, id: &RunId) -> Result<SavedRun, RunError> {
    // Reading makes no folder.
    if !cache.join("chaos").join(RUNS_DIR).exists() {
        return Err(RunError::Unknown(id.clone()));
    }
    let path = path_in(&folder_in(cache)?, id);
    let text = match read(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(RunError::Unknown(id.clone()));
        }
        Err(source) => return Err(RunError::Read { path, source }),
    };
    let broken = |reason: String| RunError::Broken {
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
        let file = head_of(&path).map(|head| head.file);
        return Err(RunError::Version { path, file });
    }
    let run: SavedRun = serde_json::from_slice(&text).map_err(|e| broken(e.to_string()))?;
    if run.id != *id {
        return Err(broken(format!("it is run {}", run.id)));
    }
    Ok(run)
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut text = Vec::new();
    open(path)?.read_to_end(&mut text)?;
    Ok(text)
}

fn open(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        // Not through a link, and without waiting for whoever is at the other end of a pipe.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("it is not a regular file"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn id(text: &str) -> RunId {
        text.parse().unwrap()
    }

    fn run(name: &str) -> SavedRun {
        let results = [
            SavedResult::Killed {
                test: "tests/a.py::test_é".into(),
            },
            SavedResult::TimedOut,
            SavedResult::Survived { tests_run: 3 },
            SavedResult::NotReached,
            SavedResult::NotMeasured { reason: "a".into() },
            SavedResult::NotRun { reason: "b".into() },
            SavedResult::CouldNotBeSwitched { reason: "c".into() },
            SavedResult::Ignored { reason: "d".into() },
        ];
        let mutants = results.into_iter().zip(1..).map(|(result, number)| {
            let key = MutantKey {
                function: "Cart.total".into(),
                statement: "x=\"a b\"+c".into(),
                mutator: Mutator::Arithmetic,
                original: "\"a b\"+c".into(),
                replacement: "\"a b\"-c".into(),
                occurrence: number,
                of: 8,
            };
            SavedMutant {
                number,
                key,
                line: 12,
                result,
                measured_in: (number == 1).then(|| id("abcdef")),
            }
        });
        SavedRun {
            version: VERSION,
            source: None,
            covered: 0,
            id: id(name),
            saved_at: 1_766_240_000,
            root: "/p".into(),
            file: "/p/src/a.py".into(),
            strings: true,
            mutations_off: vec![Mutator::Equality],
            partial: false,
            left_tests_out: false,
            complete: true,
            limit: Limit {
                lines: Some(vec![LineRange { from: 3, to: 9 }]),
                diff_base: Some("main".into()),
                changed_lines: Some(vec![LineRange { from: 4, to: 4 }]),
            },
            fingerprint: None,
            notes: vec!["A note.".into()],
            test_files_left_out: 1,
            test_files_not_tried: 2,
            no_test_loads_file: false,
            failing_tests: Vec::new(),
            unreliable_tests: vec!["t".into()],
            still_running: Some("s".into()),
            mutants: mutants.collect(),
            skipped: None,
        }
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    }

    #[test]
    fn a_run_comes_back_as_it_was_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("new/cache");
        let saved = run("7f3a2c");
        save_in(&cache, saved.clone()).unwrap();
        assert_eq!(load_in(&cache, &saved.id).unwrap(), saved);
        let folder = cache.join("chaos/runs");
        assert_eq!(names(&folder), ["7f3a2c.json"], "nothing else stays");
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join("7f3a2c.json")), 0o600);
    }

    #[test]
    fn the_runs_below_a_folder_are_told_by_their_first_part() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            below_in(tmp.path(), Path::new("/p"), &mut HashMap::new()),
            []
        );
        assert!(
            !tmp.path().join("chaos").exists(),
            "reading makes no folder"
        );
        let whole = SavedRun {
            limit: Limit::default(),
            saved_at: 20,
            // What looks like the mutants, in a string.
            notes: vec![r#"","mutants":["#.into()],
            ..run("aaaaaa")
        };
        let part = SavedRun {
            saved_at: 30,
            ..run("bbbbbb")
        };
        let other = SavedRun {
            file: "/pq/a.py".into(),
            ..run("cccccc")
        };
        for run in [&whole, &part, &other] {
            save_in(tmp.path(), run.clone()).unwrap();
        }
        let folder = tmp.path().join("chaos/runs");
        let old = r#"{"version":3,"id":"dddddd","saved_at":10,"root":"/p","file":"/p/b.py"}"#;
        fs::write(folder.join("dddddd.json"), old).unwrap();
        fs::write(folder.join("eeeeee.json"), "{").unwrap();

        let heads = below_in(tmp.path(), Path::new("/p"), &mut HashMap::new());
        let told: Vec<_> = (heads.iter())
            .map(|h| (h.id.0.as_str(), h.version, h.is_whole()))
            .collect();
        assert_eq!(
            told,
            [
                ("bbbbbb", VERSION, false),
                ("aaaaaa", VERSION, true),
                ("dddddd", 3, true)
            ]
        );
        assert_eq!(heads[2].file, Path::new("/p/b.py"));
    }

    #[test]
    fn an_id_that_is_taken_is_not_taken_again() {
        let tmp = tempfile::tempdir().unwrap();
        let first = run("7f3a2c");
        assert_eq!(save_in(tmp.path(), first.clone()).unwrap(), first.id);
        let second = SavedRun {
            partial: true,
            ..first.clone()
        };
        let id = save_in(tmp.path(), second.clone()).unwrap();
        assert_ne!(id, first.id);
        assert_eq!(load_in(tmp.path(), &first.id).unwrap(), first);
        let second = SavedRun {
            id: id.clone(),
            ..second
        };
        assert_eq!(load_in(tmp.path(), &id).unwrap(), second);
        assert_eq!(names(&tmp.path().join("chaos/runs")).len(), 2);
    }

    #[test]
    fn an_id_that_is_no_hex_is_refused() {
        let long = "1".repeat(13);
        for text in [
            "../x",
            "",
            &long,
            "12345",
            "7f3a2g",
            "/7f3a2",
            "7f3a2c/",
            " 7f3a2c",
            "７f3a2c",
            "7f3a2c\0",
            "../../7f3a2c",
        ] {
            let error = text.parse::<RunId>().unwrap_err().to_string();
            assert!(error.contains("is not the id of a run"), "{error}");
            let json = serde_json::to_string(text).unwrap();
            assert!(serde_json::from_str::<RunId>(&json).is_err(), "{text}");
        }
        assert_eq!(id("7F3A2C").to_string(), "7f3a2c");
        assert_eq!(id("0123456789ab").to_string(), "0123456789ab");
    }

    #[test]
    fn a_new_id_is_one_that_is_free() {
        let tmp = tempfile::tempdir().unwrap();
        let new = free_id_in(tmp.path()).unwrap();
        assert_eq!(new.to_string().parse(), Ok(new.clone()));
        assert_eq!(new.to_string().len(), 6);
        assert_ne!(free_id_in(tmp.path()).unwrap(), new);
    }

    #[test]
    fn the_oldest_runs_go() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("chaos/runs");
        let name = |n: usize| format!("{n:06x}");
        let age = |file: &str, seconds: u64| {
            let file = fs::File::options().write(true).open(folder.join(file));
            let at = SystemTime::now() - Duration::from_secs(seconds);
            file.unwrap().set_modified(at).unwrap();
        };
        for n in 1..=KEPT {
            save_in(tmp.path(), run(&name(n))).unwrap();
        }
        // Not in the order of their names.
        for n in 1..=KEPT {
            age(&format!("{}.json", name(n)), 1000 - n as u64);
        }
        age(&format!("{}.json", name(90)), 5000);
        fs::write(folder.join("notes.json"), "").unwrap();
        age("notes.json", 9000);
        fs::write(folder.join(".new-1-2"), "").unwrap();
        fs::write(folder.join(".new-3-4"), "").unwrap();
        age(".new-3-4", 7200);

        save_in(tmp.path(), run(&name(201))).unwrap();
        let left = names(&folder);
        let runs = left.iter().filter(|name| name.len() == 11).count();
        assert_eq!(runs, 200);
        let gone = load_in(tmp.path(), &id(&name(90))).unwrap_err();
        assert!(matches!(gone, RunError::Unknown(_)), "{gone}");
        assert!(load_in(tmp.path(), &id(&name(1))).is_ok());
        assert!(load_in(tmp.path(), &id(&name(201))).is_ok());
        // Only what is certainly a run goes, and what no process can still be writing.
        assert!(left.contains(&"notes.json".to_string()));
        assert!(left.contains(&".new-1-2".to_string()));
        assert!(!left.contains(&".new-3-4".to_string()));
    }

    #[test]
    fn the_oldest_runs_go_when_all_are_too_large_together() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("chaos/runs");
        // A file with a hole takes no room here and has its length all the same.
        let grow = |name: &str, bytes: u64, seconds: u64| {
            let path = folder.join(format!("{name}.json"));
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_len(bytes).unwrap();
            let at = SystemTime::now() - Duration::from_secs(seconds);
            file.set_modified(at).unwrap();
        };
        for name in ["aaaaaa", "bbbbbb", "cccccc", "dddddd"] {
            save_in(tmp.path(), run(name)).unwrap();
        }
        grow("aaaaaa", 10, 400);
        grow("bbbbbb", 200_000_000, 300);
        grow("cccccc", 299_000_000, 200);
        grow("dddddd", 200_000_000, 100);
        save_in(tmp.path(), run("eeeeee")).unwrap();
        // With the one before it there are more than 500 MB, and what is older goes too.
        assert_eq!(
            names(&folder),
            ["cccccc.json", "dddddd.json", "eeeeee.json"]
        );
        // The newest stays, however large it is.
        grow("eeeeee", 600_000_000, 50);
        clear(&folder, &folder.join("eeeeee.json"));
        assert_eq!(names(&folder), ["eeeeee.json"]);
    }

    #[test]
    fn two_that_save_at_the_same_time_do_not_damage_each_other() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path();
        std::thread::scope(|scope| {
            for thread in 0..4 {
                scope.spawn(move || {
                    for n in 0..40 {
                        save_in(cache, run(&format!("{thread}{n:05x}"))).unwrap();
                        // All want the same one, and each gets its own.
                        let wanted = SavedRun {
                            saved_at: thread * 1000 + n,
                            ..run(&format!("f{n:05x}"))
                        };
                        let got = save_in(cache, wanted.clone()).unwrap();
                        let saved = load_in(cache, &got).unwrap();
                        assert_eq!(saved, SavedRun { id: got, ..wanted });
                    }
                });
            }
        });
        save_in(cache, run("eeeeee")).unwrap();
        let left = names(&cache.join("chaos/runs"));
        assert_eq!(left.len(), KEPT);
        assert!(left.iter().all(|name| name.ends_with(".json")), "{left:?}");
    }

    #[test]
    fn a_run_stays_readable_when_what_it_says_of_skipped_tests_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let id = save_in(tmp.path(), run("aaaaaa")).unwrap();
        let path = path_in(&folder_in(tmp.path()).unwrap(), &id);
        let text = fs::read_to_string(&path).unwrap();
        let saved = load_in(tmp.path(), &id).unwrap();
        let (before, _) = text.rsplit_once('}').unwrap();
        for skipped in ["{}", "[1]", "7", r#"{"note":"a","total":-1}"#, "null"] {
            fs::write(&path, format!("{before},\"skipped\":{skipped}}}")).unwrap();
            let read = load_in(tmp.path(), &id);
            assert_eq!(read.as_ref().ok(), Some(&saved), "{skipped}: {read:?}");
        }
    }

    #[test]
    fn earlier_runs_are_those_of_the_file_with_the_fingerprint_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let with = |name: &str, saved_at: u64, file: &str, print: Option<&str>| SavedRun {
            saved_at,
            file: file.into(),
            fingerprint: print.map(str::to_string),
            ..run(name)
        };
        for saved in [
            with("aaaaaa", 1, "/p/src/a.py", Some("f1")),
            with("bbbbbb", 3, "/p/src/a.py", Some("f1")),
            with("cccccc", 5, "/p/src/a.py", Some("f2")),
            with("dddddd", 7, "/p/src/b.py", Some("f1")),
            with("eeeeee", 9, "/p/src/a.py", None),
        ] {
            save_in(tmp.path(), saved).unwrap();
        }
        let ids = |print: &str| -> Vec<String> {
            let found = earlier_in(tmp.path(), Path::new("/p"), Path::new("/p/src/a.py"), print);
            found.iter().map(|run| run.id.to_string()).collect()
        };
        assert_eq!(ids("f1"), ["bbbbbb", "aaaaaa"]);
        assert_eq!(ids("f2"), ["cccccc"]);
        assert!(ids("").is_empty());
        let none = earlier_in(
            &tmp.path().join("new"),
            Path::new("/p"),
            Path::new("/p/a.py"),
            "f1",
        );
        assert!(none.is_empty());
        assert!(!tmp.path().join("new").exists(), "looking makes no folder");
    }

    #[test]
    fn a_broken_run_file_is_an_error_that_names_it() {
        let tmp = tempfile::tempdir().unwrap();
        save_in(tmp.path(), run("7f3a2c")).unwrap();
        let path = tmp.path().join("chaos/runs/7f3a2c.json");
        let whole = fs::read_to_string(&path).unwrap();
        let error = || load_in(tmp.path(), &id("7f3a2c")).unwrap_err().to_string();
        for text in [
            "",
            "{}",
            // The version of now, as a list, with nothing else.
            &format!("[{VERSION}]"),
            &whole[..whole.len() / 2],
            &whole.replace("7f3a2c", "../../x"),
            &whole.replace("7f3a2c", "aaaaaa"),
            &whole.replace("timed_out", "eaten"),
            // Without it nothing says what that audit had switched off.
            &whole.replace(r#""mutations_off":["equality"],"#, ""),
            // Nor which part of the file it audited.
            &whole.replace(
                r#""limit":{"lines":[{"from":3,"to":9}],"diff_base":"main","changed_lines":[{"from":4,"to":4}]},"#,
                "",
            ),
        ] {
            fs::write(&path, text).unwrap();
            let error = error();
            assert!(error.contains("7f3a2c.json is broken"), "{error}");
        }
        // Of a later version nothing else has to be as it is now.
        // Version 1 had no limit and no word on tests left out, version 2 no word on what the
        // tests of that run found, version 3 kills that only another worker caused, version 4
        // nothing about Rust, version 5 changes that survived because of another one.
        for version in (1..VERSION).chain([VERSION + 1]) {
            fs::write(&path, format!(r#"{{"version": {version}, "id": 7}}"#)).unwrap();
            let text = error();
            assert!(text.contains("7f3a2c.json"), "{text}");
            assert!(text.contains("another version of Chaos"), "{text}");
            assert!(
                text.contains("Run `chaos audit` again on the file"),
                "{text}"
            );
            // One that looks as it does now tells which file.
            let of_now = format!(r#""version":{VERSION}"#);
            let other = whole.replacen(&of_now, &format!(r#""version":{version}"#), 1);
            fs::write(&path, other).unwrap();
            let text = error();
            let again = "Run `chaos audit` again on /p/src/a.py.";
            assert!(text.ends_with(again), "{text}");
        }
        // A link is not followed.
        fs::write(tmp.path().join("elsewhere"), &whole).unwrap();
        fs::remove_file(&path).unwrap();
        symlink(tmp.path().join("elsewhere"), &path).unwrap();
        assert!(error().contains("cannot read"), "{}", error());
        // And saving does not write through it.
        let other = save_in(tmp.path(), run("7f3a2c")).unwrap();
        assert_ne!(other, id("7f3a2c"));
        let untouched = fs::read_to_string(tmp.path().join("elsewhere")).unwrap();
        assert_eq!(untouched, whole);
    }

    #[test]
    fn an_unknown_run_says_that_runs_are_kept_for_the_last_200_audits() {
        let tmp = tempfile::tempdir().unwrap();
        let expected = "there is no run abcdef. Runs are kept for the last 200 audits, \
                        or for fewer when those take more than 500 MB.";
        let error = || load_in(tmp.path(), &id("abcdef")).unwrap_err().to_string();
        assert_eq!(error(), expected);
        assert!(names(tmp.path()).is_empty(), "looking makes no folder");
        save_in(tmp.path(), run("7f3a2c")).unwrap();
        assert_eq!(error(), expected);
    }

    #[test]
    fn a_folder_of_runs_that_is_not_safe_is_not_used() {
        let tmp = tempfile::tempdir().unwrap();
        let chaos = tmp.path().join("chaos");
        let other = tmp.path().join("other");
        fs::create_dir(&chaos).unwrap();
        fs::create_dir(&other).unwrap();
        symlink(&other, chaos.join("runs")).unwrap();
        let error = save_in(tmp.path(), run("7f3a2c")).unwrap_err();
        assert!(error.to_string().contains("runs is a link"), "{error}");
        assert!(load_in(tmp.path(), &id("7f3a2c")).is_err());
        assert!(names(&other).is_empty());

        let runs = chaos.join("runs");
        fs::remove_file(&runs).unwrap();
        fs::create_dir(&runs).unwrap();
        fs::set_permissions(&runs, fs::Permissions::from_mode(0o777)).unwrap();
        let error = save_in(tmp.path(), run("7f3a2c")).unwrap_err();
        assert!(
            error.to_string().contains("written to by others"),
            "{error}"
        );
    }

    #[test]
    fn a_failed_write_leaves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("chaos/runs");
        save_in(tmp.path(), run("7f3a2c")).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
        let error = save_in(tmp.path(), run("abcdef")).unwrap_err().to_string();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(error.contains("cannot write"), "{error}");
        assert!(error.contains("abcdef.json"), "{error}");
        assert_eq!(names(&folder), ["7f3a2c.json"]);
    }
}
