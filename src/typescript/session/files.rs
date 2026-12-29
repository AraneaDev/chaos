//! The test files of a first run, and whether each of them has run.

use super::results::{FileId, FirstRun};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How many files a message names.
const NAMES: usize = 10;

/// What its source tells about a test file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Found {
    /// It loads the audited file.
    Loads,
    /// It has something that could.
    Unsure,
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Listed {
    #[serde(flatten)]
    pub(super) id: FileId,
    /// As `TestFile::shared`.
    pub(super) shared: bool,
    pub(super) found: Found,
}

/// Every test file that matters for an audit. A first run that is done again uses the same list:
/// vitest gives its files in another order each time it is asked.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestFiles {
    pub(super) files: Vec<Listed>,
    pub(super) notes: Vec<String>,
    /// There are too many in which nothing leads to the audited file to run them all, and this
    /// note says so.
    pub(super) skips: Option<String>,
}

impl TestFiles {
    /// Whether each file was run, and only once. Without that nothing is known about what
    /// "survives".
    pub(super) fn check(&self, first: &FirstRun) -> Result<(), String> {
        let mut times: BTreeMap<&FileId, i32> = BTreeMap::new();
        for one in &self.files {
            if one.found != Found::Nothing || one.shared || !first.skipped {
                *times.entry(&one.id).or_default() += 1;
            }
        }
        for id in &first.ran {
            *times.entry(id).or_default() -= 1;
        }
        let names = |is_wrong: fn(i32) -> bool| {
            let wrong = times.iter().filter(move |(_, left)| is_wrong(**left));
            let names: Vec<_> = wrong.map(|(id, _)| id.to_string()).collect();
            let more = match names.len() {
                0..=NAMES => String::new(),
                count => format!(" and {} more", count - NAMES),
            };
            format!("{}{more}", names[..names.len().min(NAMES)].join(", "))
        };
        let (not_run, too_often) = (names(|left| left > 0), names(|left| left < 0));
        let mut wrong = Vec::new();
        if !not_run.is_empty() {
            wrong.push(format!("these did not run: {not_run}"));
        }
        if !too_often.is_empty() {
            wrong.push(format!("these ran more often than asked: {too_often}"));
        }
        if wrong.is_empty() {
            return Ok(());
        }
        Err(wrong.join(", and "))
    }
}

/// What `first` asks of the driver.
#[derive(Debug, Serialize)]
pub(super) struct Asked {
    pub(super) files: Vec<Listed>,
    pub(super) skips: bool,
}

impl TestFiles {
    /// With the files where `place` says that they are.
    pub(super) fn asked(&self, place: impl Fn(&PathBuf) -> PathBuf) -> Asked {
        let mut files = self.files.clone();
        for one in &mut files {
            one.id.file = place(&one.id.file);
        }
        Asked {
            files,
            skips: self.skips.is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(project: &str, file: &str, shared: bool, found: Found) -> Listed {
        Listed {
            id: FileId {
                project: project.into(),
                file: file.into(),
            },
            shared,
            found,
        }
    }

    fn many() -> TestFiles {
        let mut files = Vec::new();
        for n in 0..7 {
            let name = format!("{n}.test.ts");
            files.push(listed("one", &name, false, Found::Loads));
            files.push(listed("two", &name, n % 2 == 0, Found::Unsure));
            files.push(listed("", &name, false, Found::Nothing));
        }
        TestFiles {
            files,
            notes: vec!["a note".into()],
            skips: None,
        }
    }

    fn ran(files: impl IntoIterator<Item = FileId>) -> FirstRun {
        FirstRun {
            ran: files.into_iter().collect(),
            ..FirstRun::default()
        }
    }

    fn ids(all: &TestFiles) -> Vec<FileId> {
        all.files.iter().map(|one| one.id.clone()).collect()
    }

    #[test]
    fn a_file_that_ran_twice_or_not_is_named() {
        let all = many();
        assert_eq!(all.check(&ran(ids(&all))), Ok(()));
        let mut files = ids(&all);
        files[0] = files[1].clone();
        let said = all.check(&ran(files)).unwrap_err();
        assert_eq!(
            said,
            "these did not run: [one] 0.test.ts, and these ran more often than asked: [two] 0.test.ts"
        );
        // It is the same file for the disk, but not for vitest.
        let other = |id: &FileId| id.project != "two";
        let less = ids(&all).into_iter().filter(other);
        assert!(all.check(&ran(less)).unwrap_err().contains("[two] 6"));
    }

    #[test]
    fn files_may_only_be_left_out_when_a_note_says_so() {
        let all = many();
        let some = |skipped| FirstRun {
            skipped,
            ..ran(ids(&all).into_iter().filter(|id| !id.project.is_empty()))
        };
        assert!(all.check(&some(false)).is_err());
        assert_eq!(all.check(&some(true)), Ok(()));
    }
}
