//! The first part of every saved run together in one file, so that finding the runs of a file does
//! not take opening thousands of them.
//!
//! ```text
//! <cache>/chaos/runs/index-1.jsonl     a line of JSON for each run
//! ```
//!
//! Only the runs themselves count. A line is believed while the size and the time of its run are
//! still those in it, and a run without such a line is read itself and gets one at the next save.
//! So nobody waits for a lock: a line that is lost in a crash, or because two wrote at the same
//! time, costs the reading of one run.

use super::{Head, RunId, UNFINISHED, head_of, open, path_in, random_u32, write_new};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// With another number when a line gets to say more, since a Chaos of before would leave that out.
pub(super) const INDEX: &str = "index-1.jsonl";
/// Far more than it takes for all runs that are kept. A larger one is not read, and made again.
const MOST_BYTES: u64 = 256 * 1024 * 1024;
/// So many runs are read as quickly as the index is.
const FEW: usize = 50;

/// The file of a saved run.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub id: RunId,
    pub path: PathBuf,
    pub bytes: u64,
    /// That time in seconds and nanoseconds.
    pub stamp: (i64, i64),
}

impl Entry {
    pub fn of(folder: &Path, id: RunId) -> Option<Entry> {
        let path = path_in(folder, &id);
        let about = fs::symlink_metadata(&path).ok()?;
        Some(Entry {
            id,
            path,
            bytes: about.len(),
            stamp: (about.mtime(), about.mtime_nsec()),
        })
    }

    fn head(&self) -> Option<Head> {
        let head = head_of(&self.path).filter(|head| head.id == self.id)?;
        Some(Head {
            written: self.stamp,
            ..head
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Line {
    bytes: u64,
    /// When the run was written, in seconds and nanoseconds.
    stamp: (i64, i64),
    head: Head,
}

/// What the runs say at their start. One that cannot be read is not in it.
pub(super) fn heads(folder: &Path, entries: &[Entry]) -> HashMap<RunId, Head> {
    if entries.len() > FEW {
        return Index::read(folder, entries).heads;
    }
    let heads = entries.iter().filter_map(Entry::head);
    heads.map(|head| (head.id.clone(), head)).collect()
}

pub(super) struct Index {
    pub heads: HashMap<RunId, Head>,
    /// Those that had no line.
    new: HashSet<RunId>,
    /// How many lines there are, also of runs that are gone.
    lines: usize,
    is_too_large: bool,
}

impl Index {
    pub fn read(folder: &Path, entries: &[Entry]) -> Index {
        let mut text = Vec::new();
        // Without it every run is read.
        let file = open(&folder.join(INDEX)).ok();
        let size = file.as_ref().and_then(|file| file.metadata().ok());
        let is_too_large = size.is_some_and(|about| about.len() > MOST_BYTES);
        if let Some(file) = file.filter(|_| !is_too_large) {
            let _ = file.take(MOST_BYTES).read_to_end(&mut text);
        }
        let lines = text.split(|byte| *byte == b'\n');
        let lines: Vec<&[u8]> = lines.filter(|line| !line.is_empty()).collect();
        let told = lines
            .iter()
            .filter_map(|line| serde_json::from_slice(line).ok());
        let mut told: HashMap<RunId, Line> = told
            .map(|line: Line| (line.head.id.clone(), line))
            .collect();
        let mut index = Index {
            heads: HashMap::with_capacity(entries.len()),
            new: HashSet::new(),
            lines: lines.len(),
            is_too_large,
        };
        for entry in entries {
            let line = told.remove(&entry.id);
            let line = line.filter(|l| (l.bytes, l.stamp) == (entry.bytes, entry.stamp));
            let told = line.map(|line| Head {
                written: entry.stamp,
                ..line.head
            });
            let head = told.or_else(|| {
                let head = entry.head()?;
                index.new.insert(entry.id.clone());
                Some(head)
            });
            if let Some(head) = head {
                index.heads.insert(entry.id.clone(), head);
            }
        }
        index
    }

    /// Adds what was new. `left` are the runs that are still there: when most lines are of others,
    /// the file is made again.
    pub fn write(&self, folder: &Path, left: &[&Entry]) -> io::Result<()> {
        let path = folder.join(INDEX);
        if self.is_too_large || self.lines > 2 * left.len() + 200 {
            let name = format!("{UNFINISHED}{}-{:08x}", std::process::id(), random_u32());
            let unfinished = folder.join(name);
            let written = write_new(&unfinished, &self.text(left.iter().copied())?)
                .and_then(|()| fs::rename(&unfinished, &path));
            if written.is_err() {
                let _ = fs::remove_file(&unfinished);
            }
            return written;
        }
        let new = left.iter().filter(|entry| self.new.contains(&entry.id));
        // The last line can have been cut off in a crash.
        let mut text = b"\n".to_vec();
        text.extend(self.text(new.copied())?);
        let mut file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        // At once, so that the lines of another Chaos do not end up in between.
        file.write_all(&text)
    }

    fn text<'a>(&self, entries: impl Iterator<Item = &'a Entry>) -> io::Result<Vec<u8>> {
        let mut text = Vec::new();
        for entry in entries {
            if let Some(head) = self.heads.get(&entry.id) {
                let line = Line {
                    bytes: entry.bytes,
                    stamp: entry.stamp,
                    head: head.clone(),
                };
                serde_json::to_writer(&mut text, &line)?;
                text.push(b'\n');
            }
        }
        Ok(text)
    }
}
