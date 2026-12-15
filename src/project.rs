//! Finds the project a file belongs to, enforces which folders Chaos may copy and
//! picks the interpreter that runs the tests.

pub mod git;

use crate::config::{Settings, UserSettings};
use crate::limits::stop_tree;
use git::Kept;
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const USER_FILE: &str = "$XDG_CONFIG_HOME/chaos/config.toml, else ~/.config/chaos/config.toml";
const PROJECT_FILES: [&str; 5] = [
    "pyproject.toml",
    "pytest.ini",
    "setup.cfg",
    "setup.py",
    "tox.ini",
];
const SUPPORTED: &str = "Chaos supports Python 3.11 to 3.15 and pytest 9";

/// Everything that can stop an audit before it starts. The messages are for the person
/// who ran it.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("cannot read {}: {source}", .file.display())]
    ReadFile {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {detail}", .file.display())]
    BadFile { file: PathBuf, detail: String },
    #[error(
        "{}: `{key}` cannot be set in a project. It belongs in your own settings file ({USER_FILE}), because a project must not decide which folders Chaos may copy or which commands it may run.",
        .file.display()
    )]
    UserOnlyKey { file: PathBuf, key: String },
    #[error("{}: `{key}` must be {allowed}.", .file.display())]
    InvalidValue {
        file: PathBuf,
        key: &'static str,
        allowed: String,
    },
    #[error("{}: allowed_folders entry `{entry}`: {problem}.", .file.display())]
    BadAllowedFolder {
        file: PathBuf,
        entry: String,
        problem: String,
    },
    #[error("{} does not exist.", .0.display())]
    FileMissing(PathBuf),
    #[error("{} is a folder. Give one Python file.", .0.display())]
    FileIsFolder(PathBuf),
    #[error("{} is not a regular file, so Chaos will not read it.", .0.display())]
    NotRegularFile(PathBuf),
    #[error(
        "{} cannot be audited because no folder is allowed. By default Chaos allows only the git root of the folder you start it in, or that folder outside git, and never /, your home folder or a parent of it, a system temporary folder or a folder of another user. Set `allowed_folders` in your own settings file ({config}), for example allowed_folders = [\"~/code\"].",
        .file.display()
    )]
    NoAllowedFolder { file: PathBuf, config: String },
    #[error(
        "{} cannot be audited: its project would be {}, and Chaos never copies that folder, because {why}. Move the file into a project folder.",
        .file.display(), .folder.display()
    )]
    FolderTooWide {
        file: PathBuf,
        folder: PathBuf,
        why: &'static str,
    },
    #[error("{} is a broken link: what it points to does not exist.", .0.display())]
    BrokenLink(PathBuf),
    #[error("{} is not a Python file. Chaos audits files that end in .py.", .0.display())]
    NotPython(PathBuf),
    #[error("{0} is a test file. Audit the code it tests instead.")]
    TestFile(String),
    #[error(
        "{} is not inside a folder Chaos may use ({}). Add its folder to allowed_folders in your own settings file ({USER_FILE}).",
        .file.display(), .allowed
    )]
    OutsideAllowed { file: PathBuf, allowed: String },
    #[error(
        "The project sets `python` to {}, which runs a program from the project. Chaos only does that when allow_project_commands is true in your own settings file ({USER_FILE}).",
        .0.display()
    )]
    PythonNeedsPermission(PathBuf),
    #[error("Cannot start the interpreter {}: {source}", .python.display())]
    InterpreterStart {
        python: PathBuf,
        source: std::io::Error,
    },
    #[error("The interpreter {} did not answer within {seconds} seconds.", .python.display())]
    InterpreterTimeout { python: PathBuf, seconds: u64 },
    #[error("The interpreter {} failed when asked for its versions: {detail}", .python.display())]
    InterpreterFailed { python: PathBuf, detail: String },
    #[error("pytest is not installed for the interpreter {}. {SUPPORTED}.", .python.display())]
    NoPytest { python: PathBuf },
    #[error("The interpreter {} has pytest {found}, which is not supported. {SUPPORTED}.", .python.display())]
    UnsupportedPytest { python: PathBuf, found: String },
    #[error("The interpreter {} is Python {found}, which is not supported. {SUPPORTED}.", .python.display())]
    UnsupportedPython { python: PathBuf, found: String },
    #[error("The interpreter {} answered with too much output.", .python.display())]
    TooMuchOutput { python: PathBuf },
    #[error("Cannot copy {} to the sandbox: {source}", .path.display())]
    CopyFailed {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Cannot set up the sandbox: {0}")]
    SandboxProblem(String),
}

#[derive(Debug, Clone)]
pub struct Project {
    /// Everything below this folder is copied to the sandbox.
    pub copy_root: PathBuf,
    /// Where pytest runs from, inside `copy_root`.
    pub root: PathBuf,
    /// The real path of the file to audit.
    pub file: PathBuf,
    /// As found, links kept: a virtual environment's `bin/python` is a link.
    pub python: PathBuf,
    pub python_version: (u8, u8),
    pub pytest_version: (u16, u16),
    pub plugins: Vec<String>,
    /// In a git repository, the files the copy is limited to. `None`: everything below
    /// `copy_root`.
    pub kept: Option<Arc<Kept>>,
    /// What was decided about the folders that the person should know, one sentence each.
    pub notes: Vec<String>,
}

/// What the process environment contributes, replaceable in tests.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    pub virtual_env: Option<PathBuf>,
    /// The last resort. `None` means `python3` from the path.
    pub fallback_python: Option<PathBuf>,
}

/// The nearest folder at or above `start` that holds a real git repository: a `.git`
/// folder with `HEAD` in it, or a `.git` file that starts with `gitdir:` as in a worktree.
/// An empty `.git` left by something else is no repository and is passed over. Git itself
/// is never started.
pub(crate) fn git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| is_repository(&dir.join(".git")))
        .map(Path::to_path_buf)
}

fn is_repository(dot_git: &Path) -> bool {
    match fs::metadata(dot_git) {
        Ok(meta) if meta.is_dir() => dot_git.join("HEAD").is_file(),
        Ok(meta) if meta.is_file() => {
            let mut start = [0u8; 7];
            fs::File::open(dot_git)
                .and_then(|mut f| f.read_exact(&mut start))
                .is_ok()
                && &start == b"gitdir:"
        }
        _ => false,
    }
}

/// The `.git` entries between `start` and `top` that are no repository, for the report.
fn stray_git_entries(start: &Path, top: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        if fs::symlink_metadata(&dot_git).is_ok() && !is_repository(&dot_git) {
            found.push(dot_git);
        }
        if dir == top {
            break;
        }
    }
    found
}

/// Folders that hold far more than one project, so Chaos never copies everything below
/// them and never allows them by default: `/`, the home folder and its parents, the
/// system temporary folders, and folders of another user.
pub(crate) struct WideFolders {
    /// `None` when the home folder is not known: then no folder can be called safe.
    home: Option<PathBuf>,
    temp: Vec<PathBuf>,
    uid: u32,
}

impl WideFolders {
    /// For this process, with the home folder as given (already from `HOME` or the user
    /// database).
    pub(crate) fn with_home(home: Option<&Path>) -> WideFolders {
        let mut temp: Vec<PathBuf> = [
            Some(PathBuf::from("/tmp")),
            Some(PathBuf::from("/var/tmp")),
            std::env::var_os("TMPDIR").map(PathBuf::from),
            Some(std::env::temp_dir()),
        ]
        .into_iter()
        .flatten()
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .collect();
        temp.dedup();
        WideFolders {
            home: home.and_then(|h| h.canonicalize().ok()),
            temp,
            // SAFETY: geteuid cannot fail and touches no memory of ours.
            uid: unsafe { libc::geteuid() },
        }
    }

    /// For this process, with the home folder from `HOME`, else the user database.
    pub(crate) fn of_this_process() -> WideFolders {
        // A `HOME` that does not exist would leave no folder safe, so the user database
        // gets its turn then too.
        let home = crate::config::home_folder()
            .filter(|h| h.canonicalize().is_ok())
            .or_else(crate::config::passwd_home);
        WideFolders::with_home(home.as_deref())
    }

    /// Why `folder` (a real path) is too wide, or `None` when it is not.
    pub(crate) fn why(&self, folder: &Path) -> Option<&'static str> {
        use std::os::unix::fs::MetadataExt;
        if folder.parent().is_none() {
            return Some("it is /");
        }
        match &self.home {
            None => return Some("the home folder is not known, so no folder can be called safe"),
            Some(home) if home.starts_with(folder) => {
                return Some("it is your home folder or a folder above it");
            }
            Some(_) => {}
        }
        if self.temp.iter().any(|t| t == folder) {
            return Some("it is a system temporary folder");
        }
        match fs::metadata(folder) {
            Ok(meta) if meta.uid() == self.uid => None,
            Ok(_) => Some("it belongs to another user"),
            Err(_) => Some("it cannot be read"),
        }
    }
}

/// Where a file sits: checked against the allowed folders, nothing of the project read.
#[derive(Debug, Clone)]
pub struct Location {
    /// The real path of the file to audit.
    pub file: PathBuf,
    /// Where pytest runs from, inside `copy_root`.
    pub root: PathBuf,
    /// Everything below this folder is copied to the sandbox.
    pub copy_root: PathBuf,
    /// Whether `copy_root` is the top of a git repository, so that only what git keeps
    /// is copied.
    pub in_git: bool,
    /// What was decided about the folders that the person should know, one sentence each.
    pub notes: Vec<String>,
}

/// Checks the file against the allowed folders and finds the project folders. Only paths
/// are looked at here, so nothing from the project is read before this has said yes.
pub fn locate(file: &Path, user: &UserSettings) -> Result<Location, SetupError> {
    locate_with(file, user, &WideFolders::of_this_process())
}

/// As `locate`, with the too-wide folders given, so tests can name a home folder.
pub(crate) fn locate_with(
    file: &Path,
    user: &UserSettings,
    wide: &WideFolders,
) -> Result<Location, SetupError> {
    let real = real_python_file(file)?;
    // Entries that cannot be resolved are dropped, so an empty or relative path can
    // never match anything.
    let allowed: Vec<PathBuf> = user
        .allowed_folders
        .iter()
        .filter(|folder| folder.is_absolute())
        .filter_map(|folder| folder.canonicalize().ok())
        .filter(|folder| folder.is_dir())
        .collect();
    // Whole path parts, never text prefixes: /a/project-2 is not inside /a/project. The
    // widest folder bounds the search, so adding a narrower one changes nothing.
    let boundary = allowed
        .iter()
        .filter(|folder| real.starts_with(folder))
        .min_by_key(|folder| folder.components().count())
        .ok_or_else(|| {
            if user.allowed_folders.is_empty() {
                SetupError::NoAllowedFolder {
                    file: real.clone(),
                    config: crate::config::user_config_path()
                        .map_or_else(|| USER_FILE.to_string(), |p| p.display().to_string()),
                }
            } else {
                SetupError::OutsideAllowed {
                    file: real.clone(),
                    allowed: allowed
                        .iter()
                        .map(|f| f.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                }
            }
        })?;
    let file_dir = real.parent().unwrap_or(&real);
    let mut notes = vec![];
    let git = git_root(file_dir).filter(|g| allowed.iter().any(|a| g.starts_with(a)));
    let git_usable = git.as_ref().filter(|g| match wide.why(g) {
        None => true,
        Some(why) => {
            notes.push(format!(
                "The git repository at {} is not used as the project, because {why}.",
                g.display()
            ));
            false
        }
    });
    for stray in stray_git_entries(file_dir, git_usable.map_or(boundary, |g| g.as_path())) {
        notes.push(format!(
            "{} is not a git repository (no HEAD, and no gitdir line), so Chaos ignored it.",
            stray.display()
        ));
    }
    // A project file above the repository belongs to something else, and would pull every
    // sibling project into the copy.
    let found = project_file_dir(file_dir, git_usable.map_or(boundary, |g| g.as_path()));
    let (mut root, mut copy_root) = match (found, git_usable) {
        (Some(found), Some(git)) if found.starts_with(git) => (found, git.clone()),
        (Some(found), _) => (found.clone(), found),
        (None, Some(git)) => (git.clone(), git.clone()),
        (None, None) => (file_dir.to_path_buf(), file_dir.to_path_buf()),
    };
    // The project file can sit in the home folder or in /tmp itself. Then only the audited
    // file's folder is copied, and when that is too wide as well, nothing is.
    if let Some(why) = wide.why(&copy_root) {
        let narrower = [root.clone(), file_dir.to_path_buf()]
            .into_iter()
            .find(|dir| dir.starts_with(&copy_root) && wide.why(dir).is_none());
        let Some(narrower) = narrower else {
            return Err(SetupError::FolderTooWide {
                file: real.clone(),
                folder: copy_root,
                why,
            });
        };
        notes.push(format!(
            "Only {} is copied, not {}, because {why}.",
            narrower.display(),
            copy_root.display()
        ));
        if !root.starts_with(&narrower) {
            root = narrower.clone();
        }
        copy_root = narrower;
    }
    let in_git = git_usable.is_some_and(|g| *g == copy_root);
    if is_test_file(&real) {
        let shown = real.strip_prefix(&root).unwrap_or(&real);
        return Err(SetupError::TestFile(shown.display().to_string()));
    }
    Ok(Location {
        file: real,
        root,
        copy_root,
        in_git,
        notes,
    })
}

pub fn open_project(
    location: Location,
    settings: &Settings,
    user: &UserSettings,
) -> Result<Project, SetupError> {
    let env = Environment {
        virtual_env: std::env::var_os("VIRTUAL_ENV")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        fallback_python: None,
    };
    open_project_with(location, settings, user, &env, Duration::from_secs(20))
}

pub fn open_project_with(
    location: Location,
    settings: &Settings,
    user: &UserSettings,
    env: &Environment,
    probe_timeout: Duration,
) -> Result<Project, SetupError> {
    let python = choose_python(settings, user, env, &location.root, &location.copy_root)?;
    let info = probe(&python, probe_timeout)?;
    let mut notes = location.notes.clone();
    let kept = if location.in_git {
        files_git_keeps(&location, settings, &mut notes)
    } else {
        None
    };
    Ok(Project {
        copy_root: location.copy_root,
        root: location.root,
        file: location.file,
        python,
        python_version: info.python,
        pytest_version: info.pytest,
        plugins: info.plugins,
        kept,
        notes,
    })
}

/// What git keeps, plus `copy_also`. When git cannot tell, everything is copied, and the
/// notes say why.
fn files_git_keeps(
    location: &Location,
    settings: &Settings,
    notes: &mut Vec<String>,
) -> Option<Arc<Kept>> {
    match git::kept_files(&location.copy_root) {
        Ok(files) => {
            let root_rel = location
                .root
                .strip_prefix(&location.copy_root)
                .unwrap_or(Path::new(""));
            let also = settings
                .copy_also
                .iter()
                .map(|entry| root_rel.join(entry))
                .collect();
            Some(Arc::new(Kept::new(files, also)))
        }
        Err(git::GitFailed(why)) => {
            notes.push(format!(
                "Chaos copies everything below {}, not only the files git keeps, because {why}.",
                location.copy_root.display()
            ));
            None
        }
    }
}

/// The real path of a Python file, with a message for each way that can fail.
fn real_python_file(file: &Path) -> Result<PathBuf, SetupError> {
    let meta = fs::symlink_metadata(file).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => SetupError::FileMissing(file.to_path_buf()),
        _ => SetupError::ReadFile {
            file: file.to_path_buf(),
            source: e,
        },
    })?;
    let real = file.canonicalize().map_err(|e| {
        if meta.is_symlink() && e.kind() == std::io::ErrorKind::NotFound {
            SetupError::BrokenLink(file.to_path_buf())
        } else {
            SetupError::ReadFile {
                file: file.to_path_buf(),
                source: e,
            }
        }
    })?;
    if real.is_dir() {
        return Err(SetupError::FileIsFolder(file.to_path_buf()));
    }
    if !real.metadata().is_ok_and(|m| m.is_file()) {
        return Err(SetupError::NotRegularFile(file.to_path_buf()));
    }
    if real.extension().is_none_or(|ext| ext != "py") {
        return Err(SetupError::NotPython(file.to_path_buf()));
    }
    Ok(real)
}

/// The nearest folder with a project file, looking no further up than `boundary`.
fn project_file_dir(start: &Path, boundary: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if PROJECT_FILES.iter().any(|name| dir.join(name).is_file()) {
            return Some(dir.to_path_buf());
        }
        if dir == boundary {
            break;
        }
    }
    None
}

fn is_test_file(file: &Path) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name == "conftest.py" || name.ends_with("_test.py") || name.starts_with("test_")
}

fn venv_python(dir: &Path) -> Option<PathBuf> {
    [".venv", "venv"]
        .iter()
        .map(|venv| dir.join(venv).join("bin/python"))
        .find(|python| python.is_file())
}

fn choose_python(
    settings: &Settings,
    user: &UserSettings,
    env: &Environment,
    root: &Path,
    copy_root: &Path,
) -> Result<PathBuf, SetupError> {
    if let Some(python) = &settings.python {
        if !user.allow_project_commands {
            return Err(SetupError::PythonNeedsPermission(python.clone()));
        }
        // A bare name is looked up on the path, anything with a folder is relative to root.
        return Ok(if python.is_absolute() || python.components().count() < 2 {
            python.clone()
        } else {
            root.join(python)
        });
    }
    // An environment inside the project is how its tests are normally run, so it needs
    // no permission.
    if let Some(python) = venv_python(root).or_else(|| venv_python(copy_root)) {
        return Ok(python);
    }
    if let Some(active) = env
        .virtual_env
        .as_ref()
        .filter(|venv| venv.is_absolute())
        .map(|venv| venv.join("bin/python"))
        .filter(|python| python.is_file())
    {
        return Ok(active);
    }
    Ok(env
        .fallback_python
        .clone()
        .unwrap_or_else(|| PathBuf::from("python3")))
}

struct Probe {
    python: (u8, u8),
    pytest: (u16, u16),
    plugins: Vec<String>,
}

/// Installed package data, not imports: importing a plugin can run its code. The version
/// is printed before anything that only newer Pythons have, so an old one can still be
/// named in the refusal.
const PROBE_SCRIPT: &str = "\
import sys
print(sys.version_info[0], sys.version_info[1])
sys.stdout.flush()
from importlib import metadata
def version(name):
    try:
        return metadata.version(name)
    except metadata.PackageNotFoundError:
        return ''
print(version('pytest'))
for package, name in (('pytest-xdist', 'xdist'), ('pytest-cov', 'pytest_cov'), ('pytest-randomly', 'randomly')):
    if version(package):
        print('plugin', name)
";

const OUTPUT_CAP: usize = 64 * 1024;

/// Output of one pipe, capped. It keeps reading past the cap so the child never blocks on
/// a full pipe, and tells through `done` when the pipe is closed.
struct Reader {
    text: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

fn read_capped<R: Read + Send + 'static>(pipe: Option<R>) -> Reader {
    let text = Arc::new(Mutex::new(Vec::new()));
    let (sender, done) = mpsc::channel();
    let kept = Arc::clone(&text);
    std::thread::spawn(move || {
        if let Some(mut pipe) = pipe {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let mut kept = kept.lock().unwrap();
                let room = OUTPUT_CAP.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
        let _ = sender.send(());
    });
    Reader { text, done }
}

impl Reader {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.text.lock().unwrap()).into_owned()
    }
}

/// True once the child has ended, without collecting it: until it is collected its
/// process number stays reserved, so what it started can still be stopped safely.
fn has_exited(pid: u32) -> std::io::Result<bool> {
    // SAFETY: siginfo_t is plain data that zeroed memory is a valid value of.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid place to write to for the length of the call.
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid has filled in the structure.
    #[cfg(target_os = "linux")]
    let ended = unsafe { info.si_pid() } != 0;
    #[cfg(not(target_os = "linux"))]
    let ended = info.si_pid != 0;
    Ok(ended)
}

/// Asks the interpreter once. `-I` ignores the environment and the current folder, and the
/// working directory is outside the project, so nothing of the project can load. `-B`
/// keeps it from writing `__pycache__` into the project's own environment. The
/// interpreter gets its own process group and one deadline covers running and reading.
fn probe(python: &Path, timeout: Duration) -> Result<Probe, SetupError> {
    let mut child = Command::new(python)
        .args(["-I", "-B", "-c", PROBE_SCRIPT])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|source| SetupError::InterpreterStart {
            python: python.to_path_buf(),
            source,
        })?;
    let pid = child.id();
    let out = read_capped(child.stdout.take());
    let err = read_capped(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let timed_out = || SetupError::InterpreterTimeout {
        python: python.to_path_buf(),
        seconds: timeout.as_secs().max(1),
    };
    loop {
        match has_exited(pid) {
            Ok(true) => break,
            Ok(false) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(false) => {
                stop_tree(pid);
                let _ = child.wait();
                return Err(timed_out());
            }
            Err(source) => {
                stop_tree(pid);
                let _ = child.wait();
                return Err(SetupError::InterpreterStart {
                    python: python.to_path_buf(),
                    source,
                });
            }
        }
    }
    // Something left behind may still hold the pipes open. The child is not collected yet,
    // so its number cannot belong to anyone else.
    stop_tree(pid);
    let status = child
        .wait()
        .map_err(|source| SetupError::InterpreterStart {
            python: python.to_path_buf(),
            source,
        })?;
    for reader in [&out, &err] {
        let left = deadline.saturating_duration_since(Instant::now());
        if reader.done.recv_timeout(left).is_err() {
            return Err(timed_out());
        }
    }
    let (stdout, stderr) = (out.text(), err.text());
    let failed = |detail: String| SetupError::InterpreterFailed {
        python: python.to_path_buf(),
        detail,
    };
    let unsupported = |found: String| SetupError::UnsupportedPython {
        python: python.to_path_buf(),
        found,
    };
    let mut lines = stdout.lines();
    let version = lines
        .next()
        .and_then(|line| line.split_once(' '))
        .and_then(|(major, minor)| Some((major.parse::<u8>().ok()?, minor.parse::<u8>().ok()?)));
    if let Some((major, minor)) = version
        && (major != 3 || !(11..=15).contains(&minor))
    {
        return Err(unsupported(format!("{major}.{minor}")));
    }
    if !status.success() {
        if stderr.contains("Unknown option") {
            return Err(unsupported("older than 3.4".to_string()));
        }
        return Err(failed(stderr.trim().to_string()));
    }
    if stdout.len() >= OUTPUT_CAP {
        return Err(SetupError::TooMuchOutput {
            python: python.to_path_buf(),
        });
    }
    let version = version.ok_or_else(|| failed(format!("unexpected answer: {}", stdout.trim())))?;
    let pytest_text = lines.next().unwrap_or("").trim();
    if pytest_text.is_empty() {
        return Err(SetupError::NoPytest {
            python: python.to_path_buf(),
        });
    }
    let pytest = parse_version(pytest_text)
        .filter(|(major, _)| *major == 9)
        .ok_or_else(|| SetupError::UnsupportedPytest {
            python: python.to_path_buf(),
            found: pytest_text.to_string(),
        })?;
    let plugins = lines
        .filter_map(|line| line.strip_prefix("plugin "))
        .map(str::to_string)
        .collect();
    Ok(Probe {
        python: version,
        pytest,
        plugins,
    })
}

/// `9.2.0` and `9.0.0rc1` both give the first two numbers.
fn parse_version(text: &str) -> Option<(u16, u16)> {
    let number = |part: Option<&str>| -> Option<u16> {
        let digits: String = part?.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let mut parts = text.split('.');
    let major = number(parts.next())?;
    let minor = number(parts.next()).unwrap_or(0);
    Some((major, minor))
}

#[cfg(test)]
mod tests;
