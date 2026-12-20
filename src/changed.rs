//! Which lines of a file, and which files of a folder, changed since a commit, as git tells
//! it. The files are compared as they are now, changes that are not committed included, with
//! the commit where `HEAD` left the line of the base. Only the hash that git made of the base
//! is passed on, and a base that git could take as an option never reaches it.

use crate::project::git::{self, GitFailed};
use std::ffi::OsStr;
use std::ops::RangeInclusive;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangedLines {
    /// The base has no such file: it is new, or git does not track it.
    WholeFile,
    /// In order. Empty when nothing changed, or when lines were only deleted.
    Lines(Vec<RangeInclusive<u32>>),
}

#[derive(Debug, thiserror::Error)]
pub enum ChangedError {
    #[error("the base {base:?} {why}, so Chaos does not give it to git")]
    Refused { base: String, why: &'static str },
    #[error("{} is not in a git repository that git accepts, and a base needs one", .0.display())]
    NoRepository(PathBuf),
    #[error("`{base}` is not a commit in the git repository at {}", .top.display())]
    Unknown { base: String, top: PathBuf },
    #[error("{} is not in the git repository at {}", .file.display(), .top.display())]
    Outside { file: PathBuf, top: PathBuf },
    #[error("cannot find {}: {source}", .path.display())]
    Missing {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot compare with the base: {0}")]
    Git(String),
}

impl From<GitFailed> for ChangedError {
    fn from(GitFailed(why): GitFailed) -> ChangedError {
        ChangedError::Git(why)
    }
}

/// Refuses a base that git could read as something other than a name of a commit.
pub fn checked_base(base: &str) -> Result<(), ChangedError> {
    let why = if base.is_empty() {
        "is empty"
    } else if base.starts_with('-') {
        "starts with `-`"
    } else if base.chars().any(char::is_control) {
        "has a control character"
    } else {
        return Ok(());
    };
    Err(ChangedError::Refused {
        base: base.to_string(),
        why,
    })
}

/// The repository around `dir`, and the commit to compare with.
struct Compared {
    top: PathBuf,
    commit: String,
}

impl Compared {
    fn find(dir: &Path, base: &str) -> Result<Compared, ChangedError> {
        checked_base(base)?;
        let top = git::toplevel(dir, None).ok_or_else(|| ChangedError::NoRepository(dir.into()))?;
        let commit = git::commit_of(&top, base)?.ok_or_else(|| ChangedError::Unknown {
            base: base.to_string(),
            top: top.clone(),
        })?;
        let commit = git::merge_base(&top, &commit)?.unwrap_or(commit);
        Ok(Compared { top, commit })
    }

    /// `path`, a real path, relative to the top. Git names every path that way.
    fn relative<'p>(&self, path: &'p Path) -> Result<&'p Path, ChangedError> {
        path.strip_prefix(&self.top)
            .map_err(|_| ChangedError::Outside {
                file: path.to_path_buf(),
                top: self.top.clone(),
            })
    }
}

fn real(path: &Path) -> Result<PathBuf, ChangedError> {
    path.canonicalize().map_err(|source| ChangedError::Missing {
        path: path.to_path_buf(),
        source,
    })
}

/// The lines of `file` that changed since `base`. A renamed file counts by its own changes.
pub fn changed_lines(file: &Path, base: &str) -> Result<ChangedLines, ChangedError> {
    let file = real(file)?;
    let compared = Compared::find(file.parent().unwrap_or(&file), base)?;
    let rel = compared.relative(&file)?;
    let names = git::diff(
        &compared.top,
        &compared.commit,
        &["-z", "--name-status"],
        &[],
    )?;
    let entry = name_status(&names).into_iter().find(|e| e.path == rel);
    let Some(entry) = entry else {
        // Not in the diff: unchanged when git tracks it, else new.
        let tracked = git::tracks(&compared.top, std::slice::from_ref(&file))?;
        return Ok(if tracked {
            ChangedLines::Lines(Vec::new())
        } else {
            ChangedLines::WholeFile
        });
    };
    let (filter, paths): (&str, Vec<&Path>) = match (entry.status, &entry.from) {
        (b'M', _) => ("--diff-filter=M", vec![rel]),
        // With both names, so that git sees the rename again, and only the rename.
        (b'R', Some(from)) => ("--diff-filter=R", vec![from.as_path(), rel]),
        // Added, a link that became a file, or not tracked any more: the base has no such file.
        _ => return Ok(ChangedLines::WholeFile),
    };
    let args = ["--unified=0", "--inter-hunk-context=0", filter];
    let patch = git::diff(&compared.top, &compared.commit, &args, &paths)?;
    Ok(ChangedLines::Lines(new_lines(&patch)?))
}

/// The files below `folder` that exist and have a line added or deleted since `base`, real paths in
/// order. Files that git does not track count, unless git ignores them.
pub fn changed_files(folder: &Path, base: &str) -> Result<Vec<PathBuf>, ChangedError> {
    let folder = real(folder)?;
    let compared = Compared::find(&folder, base)?;
    let below = compared.relative(&folder)?;
    let stat = git::diff(&compared.top, &compared.commit, &["-z", "--numstat"], &[])?;
    let mut found: Vec<PathBuf> = numstat(&stat)
        .into_iter()
        // Lines only deleted count too: the lines around them are changed lines.
        .filter(|(changed, _)| *changed > 0)
        .map(|(_, path)| path)
        .chain(git::untracked(&compared.top)?)
        .filter(|rel| rel.starts_with(below))
        .map(|rel| compared.top.join(rel))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found.dedup();
    Ok(found)
}

/// One file in `git diff -z --name-status`.
#[derive(Debug)]
struct NameStatus {
    status: u8,
    path: PathBuf,
    /// The old name of a rename or a copy.
    from: Option<PathBuf>,
}

fn path_of(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes))
}

fn name_status(out: &[u8]) -> Vec<NameStatus> {
    let mut parts = out.split(|b| *b == 0);
    let mut found = Vec::new();
    while let Some(status) = parts.next() {
        let Some(&letter) = status.first() else {
            continue;
        };
        let Some(first) = parts.next() else { break };
        // A rename or a copy has the old name first.
        if matches!(letter, b'R' | b'C') {
            let Some(second) = parts.next() else { break };
            found.push(NameStatus {
                status: letter,
                path: path_of(second),
                from: Some(path_of(first)),
            });
        } else {
            found.push(NameStatus {
                status: letter,
                path: path_of(first),
                from: None,
            });
        }
    }
    found
}

/// The lines added and deleted in each file in `git diff -z --numstat`, with its name now.
fn numstat(out: &[u8]) -> Vec<(u64, PathBuf)> {
    let mut parts = out.split(|b| *b == 0);
    let mut found = Vec::new();
    while let Some(part) = parts.next() {
        let mut fields = part.splitn(3, |b| *b == b'\t');
        let (Some(added), Some(deleted), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // A rename has an empty name here, and then the old and the new one.
        let path = if path.is_empty() {
            let _from = parts.next();
            match parts.next() {
                Some(to) => to,
                None => break,
            }
        } else {
            path
        };
        // `-` for a binary file, which `--text` leaves none of.
        let count = |n: &[u8]| {
            std::str::from_utf8(n)
                .ok()
                .and_then(|n| n.parse::<u64>().ok())
        };
        let changed = count(added).unwrap_or(1) + count(deleted).unwrap_or(1);
        found.push((changed, path_of(path)));
    }
    found
}

/// The lines on the new side of each `@@ -a,b +c,d @@` of a patch without context. A hunk with
/// `d` of 0 only deletes after line `c`: then the lines on both sides of it count, as what they
/// do can change with it, such as code that a removed guard kept from running.
fn new_lines(patch: &[u8]) -> Result<Vec<RangeInclusive<u32>>, ChangedError> {
    let mut lines = Vec::new();
    for line in patch.split(|b| *b == b'\n') {
        let Some(rest) = line.strip_prefix(b"@@ -") else {
            continue;
        };
        // Skipped, it would leave changed lines out.
        let unknown = || {
            ChangedError::Git(format!(
                "git wrote a hunk header that Chaos does not know: {}",
                String::from_utf8_lossy(line)
            ))
        };
        let plus = rest.iter().position(|b| *b == b'+').ok_or_else(unknown)?;
        let new = &rest[plus + 1..];
        let end = new.iter().position(|b| *b == b' ').unwrap_or(new.len());
        let new = std::str::from_utf8(&new[..end]).map_err(|_| unknown())?;
        let (start, count) = match new.split_once(',') {
            Some((start, count)) => (start.parse::<u32>(), count.parse::<u32>()),
            None => (new.parse::<u32>(), Ok(1)),
        };
        let (Ok(start), Ok(count)) = (start, count) else {
            return Err(unknown());
        };
        let range = if count == 0 {
            start.max(1)..=start.checked_add(1).ok_or_else(unknown)?
        } else {
            start..=start.checked_add(count - 1).ok_or_else(unknown)?
        };
        lines.push(range);
    }
    lines.sort_by_key(|r| *r.start());
    Ok(lines)
}

#[cfg(test)]
mod tests;
