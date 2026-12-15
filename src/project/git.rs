//! Which files git keeps in a repository: the ones the copy is limited to.
//!
//! Git runs with the user's own configuration, so it sees the same ignore rules the user
//! does. What a repository can set in `.git/config` and could make git run a command with
//! is switched off on the command line, which wins over every configuration file.

use crate::limits::stop_tree;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Longer than listing even a large repository takes on a busy machine.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// A listing larger than this is not a source repository Chaos should copy file by file.
const OUTPUT_CAP: usize = 256 * 1024 * 1024;

/// The files git keeps below the copy root, as paths relative to it, and the folders on
/// the way to them.
#[derive(Debug, Default)]
pub struct Kept {
    files: HashSet<PathBuf>,
    folders: HashSet<PathBuf>,
    /// From `copy_also`: copied whole, whatever git says.
    also: Vec<PathBuf>,
}

impl Kept {
    /// From the paths git listed and the `copy_also` entries, all relative to the copy root.
    pub fn new(files: impl IntoIterator<Item = PathBuf>, also: Vec<PathBuf>) -> Kept {
        let files: HashSet<PathBuf> = files.into_iter().collect();
        let mut folders = HashSet::new();
        for path in files.iter().chain(&also) {
            for folder in path.ancestors().skip(1) {
                if folder.as_os_str().is_empty() || !folders.insert(folder.to_path_buf()) {
                    break;
                }
            }
        }
        Kept {
            files,
            folders,
            also,
        }
    }

    /// True when the entry at `rel` belongs in the copy. A folder does when something
    /// kept lies below it. A submodule that is not checked out is listed as a path and is
    /// an empty folder, so a listed path counts for folders too.
    pub fn keeps(&self, rel: &Path, is_dir: bool) -> bool {
        self.also.iter().any(|a| rel.starts_with(a))
            || self.files.contains(rel)
            || (is_dir && self.folders.contains(rel))
    }
}

/// Why git could not say which files it keeps.
#[derive(Debug)]
pub struct GitFailed(pub String);

/// What git keeps below the top of a repository.
#[derive(Debug, Default)]
pub struct Listing {
    /// Tracked files, those of checked-out submodules too, and untracked files that are
    /// not ignored.
    pub files: Vec<PathBuf>,
    /// Untracked folders that are repositories of their own. Git names only the folder,
    /// so they are copied whole.
    pub nested: Vec<PathBuf>,
}

/// Lists what git keeps in the repository whose top is `top`.
pub fn kept_files(top: &Path) -> Result<Listing, GitFailed> {
    let mut files = paths(&run_git(
        top,
        &["ls-files", "-z", "--cached", "--recurse-submodules"],
        None,
    )?);
    let others = run_git(
        top,
        &["ls-files", "-z", "--others", "--exclude-standard"],
        None,
    )?;
    // Without `--directory`, the only folders git lists are repositories it does not
    // enter, written with a slash at the end.
    let (nested, loose): (Vec<&[u8]>, Vec<&[u8]>) = others
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .partition(|part| part.ends_with(b"/"));
    files.extend(paths(&loose.join(&0u8)));
    let nested = paths(&nested.join(&0u8));
    Ok(Listing { files, nested })
}

/// Files and folders below `top` that git ignores, folders as one entry each. For the
/// hint after a failed first run.
pub fn ignored_files(top: &Path) -> Result<Vec<PathBuf>, GitFailed> {
    run_git(
        top,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
        None,
    )
    .map(|out| paths(&out))
}

/// The top of the repository that git itself finds from `dir`, looking no higher than
/// `ceiling`. `None` when git finds none, refuses the one it finds, or is missing: a
/// `.git` that git does not accept is no repository.
pub fn toplevel(dir: &Path, ceiling: Option<&Path>) -> Option<PathBuf> {
    let out = run_git(dir, &["rev-parse", "--show-toplevel"], ceiling).ok()?;
    let text = std::str::from_utf8(&out).ok()?.trim_end_matches('\n');
    let top = PathBuf::from(text).canonicalize().ok()?;
    // The folder git names must hold the `.git` itself.
    std::fs::symlink_metadata(top.join(".git")).ok()?;
    Some(top)
}

/// Whether the repository at `top` tracks any of `files` (real paths below it).
pub fn tracks(top: &Path, files: &[PathBuf]) -> Result<bool, GitFailed> {
    let mut args = vec![
        "ls-files".to_string(),
        "-z".to_string(),
        "--cached".to_string(),
        "--".to_string(),
    ];
    for file in files {
        let Some(rel) = file.strip_prefix(top).ok().and_then(Path::to_str) else {
            continue;
        };
        // Literal, so a name with `*` or `?` is not a pattern.
        args.push(format!(":(literal){rel}"));
    }
    if args.len() == 4 {
        return Ok(false);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(!run_git(top, &args, None)?.is_empty())
}

/// The NUL separated paths git printed. A path that could leave the folder is dropped.
fn paths(out: &[u8]) -> Vec<PathBuf> {
    out.split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| PathBuf::from(OsStr::from_bytes(part)))
        .map(|path| strip_trailing_slash(&path))
        .filter(|path| path.components().all(|c| matches!(c, Component::Normal(_))))
        .collect()
}

/// The git program, found once, before git first runs: only through absolute `PATH`
/// entries outside the folder Chaos was started in. An empty or relative entry names that
/// folder, which is often the project, and a project must not choose the git Chaos runs.
fn git_program() -> Result<&'static Path, GitFailed> {
    static GIT: OnceLock<Option<PathBuf>> = OnceLock::new();
    GIT.get_or_init(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let here = std::env::current_dir()
            .ok()
            .and_then(|d| d.canonicalize().ok());
        find_git(&path, here.as_deref())
    })
    .as_deref()
    .ok_or_else(|| GitFailed("git was not found in an absolute PATH entry".to_string()))
}

/// The first executable `git` in an absolute entry of `path` that is not inside `here`.
fn find_git(path: &OsStr, here: Option<&Path>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .filter(|entry| entry.is_absolute())
        .filter(|entry| {
            let real = entry.canonicalize().unwrap_or_else(|_| entry.clone());
            here.is_none_or(|here| !real.starts_with(here))
        })
        .map(|entry| entry.join("git"))
        .find(|git| {
            std::fs::metadata(git).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Runs git in `dir` and gives what it printed. With `ceiling`, git looks for a repository
/// no higher than it, as well as no higher than the user's own `GIT_CEILING_DIRECTORIES`.
fn run_git(dir: &Path, args: &[&str], ceiling: Option<&Path>) -> Result<Vec<u8>, GitFailed> {
    let git = git_program()?;
    // Found once for the whole process, so it can still lie in this folder.
    if git.starts_with(dir) {
        return Err(GitFailed(format!(
            "the git found in PATH, {}, lies inside {}",
            git.display(),
            dir.display()
        )));
    }
    let mut command = Command::new(git);
    command
        // Of all a repository's configuration, the file system monitor is what ls-files
        // and rev-parse could run. Hooks do not run for them.
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(dir)
        .args(args)
        // Variables that point git at another repository than the one at `dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        // Chaos writes nothing in the project, also not a refreshed index.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // A ceiling with a colon cannot be written in the list; then git looks up to the
    // user's own ceilings, and the caller checks the answer against its boundary anyway.
    if let Some(ceiling) = ceiling.and_then(Path::to_str).filter(|c| !c.contains(':')) {
        let mut list = ceiling.to_string();
        if let Some(own) =
            std::env::var_os("GIT_CEILING_DIRECTORIES").and_then(|o| o.into_string().ok())
            && !own.is_empty()
        {
            list = format!("{own}:{list}");
        }
        command.env("GIT_CEILING_DIRECTORIES", list);
    }
    let mut child = command
        .spawn()
        .map_err(|e| GitFailed(format!("git could not be started: {e}")))?;
    let pid = child.id();
    let out = read_all(child.stdout.take(), OUTPUT_CAP);
    let err = read_all(child.stderr.take(), 64 * 1024);
    let deadline = Instant::now() + GIT_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                stop_tree(pid);
                let _ = child.wait();
                return Err(GitFailed(format!(
                    "git did not answer within {} seconds",
                    GIT_TIMEOUT.as_secs()
                )));
            }
            Err(e) => {
                stop_tree(pid);
                let _ = child.wait();
                return Err(GitFailed(format!("git could not be waited for: {e}")));
            }
        }
    };
    let left = deadline.saturating_duration_since(Instant::now());
    let (Ok(stdout), Ok(stderr)) = (out.recv_timeout(left), err.recv_timeout(left)) else {
        return Err(GitFailed("git left its output open".to_string()));
    };
    if !status.success() {
        let text = String::from_utf8_lossy(&stderr.0);
        return Err(GitFailed(format!("git failed: {}", text.trim())));
    }
    if stdout.1 {
        return Err(GitFailed("git listed too many files".to_string()));
    }
    Ok(stdout.0)
}

fn strip_trailing_slash(path: &Path) -> PathBuf {
    path.components().collect()
}

/// Reads a pipe to its end on a thread, keeping at most `cap` bytes, and sends the bytes
/// and whether there were more.
fn read_all<R: Read + Send + 'static>(
    pipe: Option<R>,
    cap: usize,
) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut over = false;
        if let Some(mut pipe) = pipe {
            let mut chunk = [0u8; 64 * 1024];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let room = cap.saturating_sub(kept.len());
                over |= n > room;
                kept.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
        let _ = sender.send((kept, over));
    });
    receiver
}

/// The ignored files and folders that `output` names, as paths relative to `root`, which
/// is `root_rel` below the copy root. Only whole paths count, so `data` does not match
/// `metadata`.
pub fn named_in(output: &str, ignored: &[PathBuf], root_rel: &Path) -> Vec<PathBuf> {
    let mut named = Vec::new();
    for path in ignored {
        let Ok(rel) = path.strip_prefix(root_rel) else {
            continue;
        };
        let Some(text) = rel.to_str() else {
            continue;
        };
        if text.len() < 3 {
            continue;
        }
        if mentions(output, text) && !named.contains(&rel.to_path_buf()) {
            named.push(rel.to_path_buf());
        }
    }
    named
}

/// True when `text` appears in `output` as a path of its own, or as the start of one.
fn mentions(output: &str, text: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    output.match_indices(text).any(|(at, _)| {
        let before = output[..at].chars().next_back();
        let after = output[at + text.len()..].chars().next();
        before.is_none_or(|c| !part(c)) && after.is_none_or(|c| c == '/' || !part(c))
    })
}

/// For tests: makes `dir` a repository that tracks everything in it, with no config of
/// the machine's user involved.
#[cfg(test)]
pub(crate) fn commit_everything(dir: &Path) {
    test_git(dir, &["init", "-q"]);
    test_git(dir, &["add", "-A"]);
    test_git(dir, &["commit", "-q", "--allow-empty", "-m", "start"]);
}

/// For tests: runs git in `dir` without the machine's user config.
#[cfg(test)]
pub(crate) fn test_git(dir: &Path, args: &[&str]) {
    {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_is_found_only_in_absolute_entries_outside_the_start_folder() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        for dir in ["proj", "proj/bin", "tools"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        for git in ["proj/git", "proj/bin/git", "tools/git"] {
            std::fs::write(base.join(git), "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(base.join(git), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let path = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("bin"),
            base.join("proj/bin"),
            base.join("tools"),
        ])
        .unwrap();
        assert_eq!(
            find_git(&path, Some(&base.join("proj"))),
            Some(base.join("tools/git"))
        );
        let only_inside = std::env::join_paths([base.join("proj")]).unwrap();
        assert_eq!(find_git(&only_inside, Some(&base.join("proj"))), None);
    }

    #[test]
    fn a_folder_is_kept_when_something_below_it_is() {
        let kept = Kept::new(
            [PathBuf::from("src/shop/cart.py")],
            vec![PathBuf::from("data/big")],
        );
        assert!(kept.keeps(Path::new("src"), true));
        assert!(kept.keeps(Path::new("src/shop"), true));
        assert!(kept.keeps(Path::new("src/shop/cart.py"), false));
        assert!(!kept.keeps(Path::new("src/shop/secret.py"), false));
        assert!(!kept.keeps(Path::new("build"), true));
        assert!(kept.keeps(Path::new("data"), true));
        assert!(kept.keeps(Path::new("data/big/x/y.bin"), false));
        assert!(!kept.keeps(Path::new("data/other.bin"), false));
        // A listed path is not a folder by being a prefix of text.
        assert!(!kept.keeps(Path::new("src/sho"), true));
    }

    #[test]
    fn only_whole_paths_are_named() {
        let ignored: Vec<PathBuf> = ["data/", "secret.json", "ab"]
            .iter()
            .map(|p| strip_trailing_slash(Path::new(p)))
            .collect();
        let output = "FileNotFoundError: 'data/fixture.json' and metadata.json and ab";
        assert_eq!(
            named_in(output, &ignored, Path::new("")),
            [PathBuf::from("data")]
        );
        let output = "open('secret.json')";
        assert_eq!(
            named_in(output, &ignored, Path::new("")),
            [PathBuf::from("secret.json")]
        );
        assert!(named_in("mysecret.json", &ignored, Path::new("")).is_empty());
    }

    #[test]
    fn paths_are_shown_from_the_project_root() {
        let ignored = vec![
            PathBuf::from("svc/data.json"),
            PathBuf::from("other/x.json"),
        ];
        let output = "cannot read data.json, nor other/x.json";
        assert_eq!(
            named_in(output, &ignored, Path::new("svc")),
            [PathBuf::from("data.json")]
        );
    }
}
