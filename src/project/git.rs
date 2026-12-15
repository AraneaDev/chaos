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

/// Lists what git keeps in the repository whose top is `top`: tracked files, those of
/// checked-out submodules too, and untracked files that are not ignored.
pub fn kept_files(top: &Path) -> Result<Vec<PathBuf>, GitFailed> {
    let mut files = run_git(top, &["ls-files", "-z", "--cached", "--recurse-submodules"])?;
    files.extend(run_git(
        top,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?);
    Ok(files)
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
    )
}

/// Runs git in `top` and reads the NUL separated paths it prints. A path that could leave
/// the folder is dropped.
fn run_git(top: &Path, args: &[&str]) -> Result<Vec<PathBuf>, GitFailed> {
    let mut command = Command::new("git");
    command
        // Of all a repository's configuration, the file system monitor is what ls-files
        // could run. Hooks do not run for ls-files.
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(top)
        .args(args)
        // Variables that point git at another repository than the one at `top`.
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
    Ok(stdout
        .0
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| PathBuf::from(OsStr::from_bytes(part)))
        .map(|path| strip_trailing_slash(&path))
        .filter(|path| path.components().all(|c| matches!(c, Component::Normal(_))))
        .collect())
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

#[cfg(test)]
mod tests {
    use super::*;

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
