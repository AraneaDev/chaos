//! What Chaos asks git: where a repository starts, whether it tracks the project, and which
//! folders inside it are repositories of their own.
//!
//! Git runs with the user's own configuration, so it sees the same ignore rules the user
//! does. What a repository can set in `.git/config` and could make git run a command with
//! is switched off on the command line, which wins over every configuration file.

use crate::limits::stop_tree;
use std::collections::{BTreeSet, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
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

/// Why git could not say which files it keeps.
#[derive(Debug, Clone)]
pub struct GitFailed(pub String);

/// Untracked folders below the top of a repository that are repositories of their own, as
/// paths relative to it. Git names only the folder and does not enter it. An error means
/// git cannot read the repository, so Chaos cannot vouch for what lies below it.
pub fn nested_repositories(top: &Path) -> Result<Vec<PathBuf>, GitFailed> {
    let others = run_git(
        top,
        &["ls-files", "-z", "--others", "--exclude-standard"],
        None,
    )?;
    // Without `--directory`, the only folders git lists are repositories it does not
    // enter, written with a slash at the end.
    let nested: Vec<&[u8]> = others
        .split(|b| *b == 0)
        .filter(|part| part.ends_with(b"/"))
        .collect();
    Ok(paths(&nested.join(&0u8)))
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

/// Every file that the repository at `top` tracks, relative to it.
pub fn tracked(top: &Path) -> Result<HashSet<PathBuf>, GitFailed> {
    let names = run_git(top, &["ls-files", "-z", "--cached"], None)?;
    let names = names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty());
    Ok(names.map(|name| OsStr::from_bytes(name).into()).collect())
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

/// The files below a `node_modules` that the repository at `top` tracks, relative to it.
pub fn tracked_in_modules(top: &Path) -> Result<Vec<PathBuf>, GitFailed> {
    const FILES: &str = ":(glob)**/node_modules/**";
    let files = run_git(top, &["ls-files", "-z", "--cached", "--", FILES], None)?;
    Ok(paths(&files))
}

/// The commit that `base` names in the repository at `top`, as its hash. `None` when it names
/// none. `base` must not start with `-`, which the caller checks.
pub fn commit_of(top: &Path, base: &str) -> Result<Option<String>, GitFailed> {
    let commit = format!("{base}^{{commit}}");
    let args = [
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &commit,
    ];
    let (code, out) = run_git_with(top, &args, None, &[0, 1])?;
    Ok((code == 0).then(|| String::from_utf8_lossy(&out).trim().to_string()))
}

/// Where `HEAD` left the line of `commit`, a hash. `None` when they have nothing in common.
pub fn merge_base(top: &Path, commit: &str) -> Result<Option<String>, GitFailed> {
    let args = ["merge-base", "--end-of-options", commit, "HEAD"];
    let (code, out) = run_git_with(top, &args, None, &[0, 1])?;
    Ok((code == 0).then(|| String::from_utf8_lossy(&out).trim().to_string()))
}

/// The options of every `git diff` Chaos runs: bytes compared as text, never an external
/// program, paths from the top, and nothing of the submodules, which have a config of their own.
const DIFF: [&str; 9] = [
    "diff",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--text",
    "--no-relative",
    "--ignore-submodules=all",
    "--ignore-cr-at-eol",
    "-M",
];

/// `git diff` of the files as they are now against `commit`, with `args` after the options
/// and before the paths. Git runs a filter of the config on a file to compare it, so each
/// filter is switched off on the command line first.
pub fn diff(
    top: &Path,
    commit: &str,
    args: &[&str],
    paths: &[&Path],
) -> Result<Vec<u8>, GitFailed> {
    let mut all: Vec<OsString> = no_filters(top)?;
    all.extend(DIFF.iter().chain(args).map(OsString::from));
    all.extend([OsString::from(commit), OsString::from("--")]);
    for path in paths {
        let mut literal = OsString::from(":(literal)");
        literal.push(path.as_os_str());
        all.push(literal);
    }
    run_git(top, &all, None)
}

/// `-c` options that leave every filter of the config without a command. A name that cannot
/// be written in a `-c` option is an error rather than a filter that runs.
fn no_filters(top: &Path) -> Result<Vec<OsString>, GitFailed> {
    // All of them, since a pattern of git passes over a name that is not UTF-8 on macOS.
    let args = ["config", "-z", "--name-only", "--list"];
    let (_, out) = run_git_with(top, &args, None, &[0, 1])?;
    // As bytes: a name that is not UTF-8 is a filter too, and has to be switched off as it is.
    let mut names: BTreeSet<&[u8]> = BTreeSet::new();
    for key in out.split(|b| *b == 0).filter(|k| !k.is_empty()) {
        let Some(rest) = key.strip_prefix(b"filter.") else {
            continue;
        };
        if let Some(dot) = rest.iter().rposition(|b| *b == b'.') {
            names.insert(&rest[..dot]);
        }
    }
    let mut options = Vec::new();
    for name in names {
        if name.iter().any(|b| matches!(b, b'=' | b'\n')) {
            return Err(GitFailed(format!(
                "the git filter {:?} cannot be switched off, so Chaos does not run git diff",
                String::from_utf8_lossy(name)
            )));
        }
        for setting in ["clean=", "smudge=", "process=", "required=false"] {
            let mut option = b"filter.".to_vec();
            option.extend_from_slice(name);
            option.push(b'.');
            option.extend_from_slice(setting.as_bytes());
            options.push(OsString::from("-c"));
            options.push(OsString::from_vec(option));
        }
    }
    Ok(options)
}

/// The files below `top` that git does not track and does not ignore, relative to it.
pub fn untracked(top: &Path) -> Result<Vec<PathBuf>, GitFailed> {
    let others = run_git(
        top,
        &["ls-files", "-z", "--others", "--exclude-standard"],
        None,
    )?;
    // A folder that git names is a repository of its own.
    let files: Vec<&[u8]> = others
        .split(|b| *b == 0)
        .filter(|part| !part.ends_with(b"/"))
        .collect();
    Ok(paths(&files.join(&0u8)))
}

/// The files below `top` that git tracks or would add, so not what it ignores, relative to it.
/// A tracked file that is deleted is still named. A repository inside, untracked or a
/// submodule, is named as its folder and not entered.
pub fn kept(top: &Path) -> Result<Vec<PathBuf>, GitFailed> {
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ];
    Ok(paths(&run_git(top, &args, None)?))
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
fn run_git<S: AsRef<OsStr>>(
    dir: &Path,
    args: &[S],
    ceiling: Option<&Path>,
) -> Result<Vec<u8>, GitFailed> {
    Ok(run_git_with(dir, args, ceiling, &[0])?.1)
}

/// As `run_git`, with the exit codes that are an answer rather than a failure, and the code.
fn run_git_with<S: AsRef<OsStr>>(
    dir: &Path,
    args: &[S],
    ceiling: Option<&Path>,
    answers: &[i32],
) -> Result<(i32, Vec<u8>), GitFailed> {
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
        // No transport either: a partial clone fetches what it lacks, and that can run the
        // ssh command of the repository's config.
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
            "-C",
        ])
        .arg(dir)
        .args(args)
        // Variables that point git at another repository than the one at `dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_OBJECT_DIRECTORY")
        // It would set the context of a diff, which has to be none.
        .env_remove("GIT_DIFF_OPTS")
        // Chaos writes nothing in the project, also not a refreshed index.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // Never a fetch of a missing object (git 2.45 and later), and never a prompt.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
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
    let code = status.code().unwrap_or(-1);
    if !answers.contains(&code) {
        let text = String::from_utf8_lossy(&stderr.0);
        return Err(GitFailed(format!("git failed: {}", text.trim())));
    }
    if stdout.1 {
        // The same cap holds for a list of files and for a diff.
        return Err(GitFailed(format!(
            "git gave more than the {} MB of output that Chaos reads",
            OUTPUT_CAP / (1024 * 1024)
        )));
    }
    Ok((code, stdout.0))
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
                // No cleaning up in the background while a test reads the project.
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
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
}
