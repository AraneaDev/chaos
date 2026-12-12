//! Finds the project a file belongs to, enforces which folders Chaos may copy and
//! picks the interpreter that runs the tests.

use crate::config::{Settings, UserSettings};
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
        "{} cannot be audited because no folder is allowed. By default Chaos allows only the git root of the folder you start it in, and never your home folder, a parent of it, or /. Set `allowed_folders` in your own settings file ({config}), for example allowed_folders = [\"~/code\"].",
        .file.display()
    )]
    NoAllowedFolder { file: PathBuf, config: String },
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
}

/// What the process environment contributes, replaceable in tests.
#[derive(Debug, Clone, Default)]
pub struct Environment {
    pub virtual_env: Option<PathBuf>,
    /// The last resort. `None` means `python3` from the path.
    pub fallback_python: Option<PathBuf>,
}

/// The nearest folder at or above `start` that holds `.git`, a folder, or a file in a
/// worktree. Git itself is never started.
pub(crate) fn git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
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
}

/// Checks the file against the allowed folders and finds the project folders. Only paths
/// are looked at here, so nothing from the project is read before this has said yes.
pub fn locate(file: &Path, user: &UserSettings) -> Result<Location, SetupError> {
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
    let git = git_root(file_dir);
    let git_usable = git
        .as_ref()
        .filter(|g| allowed.iter().any(|a| g.starts_with(a)));
    // A project file above the repository belongs to something else, and would pull every
    // sibling project into the copy.
    let found = project_file_dir(file_dir, git_usable.map_or(boundary, |g| g.as_path()));
    let (root, copy_root) = match (found, git_usable) {
        (Some(found), Some(git)) if found.starts_with(git) => (found, git.clone()),
        (Some(found), _) => (found.clone(), found),
        (None, Some(git)) => (git.clone(), git.clone()),
        (None, None) => (file_dir.to_path_buf(), file_dir.to_path_buf()),
    };
    if is_test_file(&real) {
        let shown = real.strip_prefix(&root).unwrap_or(&real);
        return Err(SetupError::TestFile(shown.display().to_string()));
    }
    Ok(Location {
        file: real,
        root,
        copy_root,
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
    Ok(Project {
        copy_root: location.copy_root,
        root: location.root,
        file: location.file,
        python,
        python_version: info.python,
        pytest_version: info.pytest,
        plugins: info.plugins,
    })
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

/// Stops every process the probe started, including ones it left running in the background.
fn kill_group(group: u32) {
    // SAFETY: plain system call with numbers only. The group was created for this probe.
    unsafe {
        libc::kill(-(group as i32), libc::SIGKILL);
    }
}

/// True once the child has ended, without collecting it: until it is collected its
/// process number stays reserved, so the group can still be killed safely.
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
/// working directory is outside the project, so nothing of the project can load. The
/// interpreter gets its own process group and one deadline covers running and reading.
fn probe(python: &Path, timeout: Duration) -> Result<Probe, SetupError> {
    let mut child = Command::new(python)
        .args(["-I", "-c", PROBE_SCRIPT])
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
    let group = child.id();
    let out = read_capped(child.stdout.take());
    let err = read_capped(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let timed_out = || SetupError::InterpreterTimeout {
        python: python.to_path_buf(),
        seconds: timeout.as_secs().max(1),
    };
    // The group is killed while the child is still waiting to be collected, so its
    // number cannot belong to anyone else yet. The child itself is killed too, because an
    // interpreter can move itself to another group.
    let stop = |child: &mut std::process::Child| {
        kill_group(group);
        let _ = child.kill();
    };
    loop {
        match has_exited(group) {
            Ok(true) => break,
            Ok(false) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(false) => {
                stop(&mut child);
                let _ = child.wait();
                return Err(timed_out());
            }
            Err(source) => {
                stop(&mut child);
                let _ = child.wait();
                return Err(SetupError::InterpreterStart {
                    python: python.to_path_buf(),
                    source,
                });
            }
        }
    }
    // Something left behind may still hold the pipes open.
    stop(&mut child);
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
