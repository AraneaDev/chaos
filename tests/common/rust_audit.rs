//! Audits of a small package, with the real cargo.

use crate::common::told::Told;
use crate::rust::{Opened, Repo};
use chaos::config::Settings;
use chaos::left_out::Reach;
use chaos::limits::Machine;
use chaos::mutant::Outcome;
use chaos::rust::schedule::{Context, test_mutants};
use chaos::schedule::{Failure, Results};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

/// The machine is shared with the person who works on it.
static AUDITS: Semaphore = Semaphore::const_new(1);

/// A package `a` with room beside it for what tests keep outside of it. In its files `OUTSIDE` is
/// that folder.
pub struct World {
    pub repo: Repo,
    pub settings: Settings,
    pub notes: Vec<String>,
    /// The audited one.
    pub file: &'static str,
    _permit: SemaphorePermit<'static>,
}

pub struct Audited {
    pub opened: Opened,
    pub results: Results,
}

/// Code of the file, and tests in the usual module.
pub fn lib(code: &str, tests: &str) -> String {
    format!("{code}\n#[cfg(test)]\nmod tests {{\n    use super::*;\n{tests}\n}}\n")
}

pub const ADD: &str = "pub fn add(a: i32, b: i32) -> i32 { a + b }";
pub const MINUS: (&str, &str) = ("a + b", "a - b");
pub const TIMES: &str = "pub fn times(c: i32, d: i32) -> i32 { c * d }";
pub const DIVIDED: (&str, &str) = ("c * d", "c / d");

impl World {
    pub async fn new(files: &[(&str, &str)]) -> World {
        let permit = AUDITS.acquire().await.unwrap();
        let repo = Repo::package(&[]);
        for (name, text) in files {
            let text = text.replace("OUTSIDE", repo.base.to_str().unwrap());
            repo.write(&format!("repo/{name}"), &text);
        }
        World {
            repo,
            settings: Settings {
                workers: Some(1),
                ..Settings::default()
            },
            notes: Vec::new(),
            file: "src/lib.rs",
            _permit: permit,
        }
    }

    pub async fn with(code: &str, tests: &str) -> World {
        World::new(&[("src/lib.rs", &lib(code, tests))]).await
    }

    pub fn workers(mut self, count: usize) -> World {
        self.settings.workers = Some(count);
        self
    }

    pub fn outside(&self, name: &str) -> PathBuf {
        self.repo.base.join(name)
    }

    /// Only with these changes, or with all of the file when there are none.
    pub async fn audit(&mut self, changes: &[(&str, &str)]) -> Audited {
        let (opened, results) = self.try_audit(changes, CancellationToken::new()).await;
        let results = results.unwrap_or_else(|failure| panic!("{failure}\n{failure:#?}"));
        Audited { opened, results }
    }

    pub async fn fail(&mut self) -> Failure {
        let (_, results) = self.try_audit(&[], CancellationToken::new()).await;
        results.unwrap_err()
    }

    pub async fn try_audit(
        &mut self,
        changes: &[(&str, &str)],
        stop: CancellationToken,
    ) -> (Opened, Result<Results, Failure>) {
        let base = &self.repo.base;
        let before = files_in(&base.join("repo"));
        let mut opened = self.repo.open(self.file, &self.settings);
        if !changes.is_empty() {
            opened = opened.only(changes);
        }
        let folder = self.repo.folder();
        let context = Context {
            project: &opened.project,
            workspace: &opened.workspace,
            sandbox: &opened.sandbox,
            source: &opened.source,
            found: &opened.found,
            mutants: &opened.found.mutants,
            covered: &[],
            settings: &self.settings,
            deadline: Instant::now() + self.settings.time_limit,
            // A test makes the machine short of memory for a moment with this file.
            machine: &|| {
                let made = base.join("short").metadata().and_then(|it| it.modified());
                let age = made.ok().and_then(|made| made.elapsed().ok());
                let now = Machine::now();
                Machine {
                    cores: 5,
                    available: match age {
                        Some(age) if age < Duration::from_millis(500) => 0,
                        // After that the real machine must not be short as well.
                        Some(_) => now.total,
                        _ => now.available,
                    },
                    ..now
                }
            },
            token: 7,
            folder: &folder,
        };
        let told = Told::with_doc_tests(|_| ());
        let results = test_mutants(&context, stop, &told, &mut self.notes).await;
        told.check(&results);
        if let Ok(results) = &results {
            self.notes.extend(results.notes_of_file.iter().cloned());
        }
        let running = processes_in(base);
        assert!(running.is_empty(), "{running:?}");
        let after = files_in(&base.join("repo"));
        assert!(after == before, "the project has changed");
        if let Ok(results) = &results {
            let ids = opened.found.mutants.iter().map(|m| &m.id);
            assert!(results.outcomes.keys().eq(ids));
        }
        (opened, results)
    }
}

impl Audited {
    pub fn of(&self, (original, new): (&str, &str)) -> &Outcome {
        &self.results.outcomes[&self.opened.id(original, new)]
    }

    #[track_caller]
    pub fn is_killed_by(&self, change: (&str, &str), name: &str) {
        match self.of(change) {
            Outcome::Killed { test } => assert_eq!(test, name),
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    pub fn has_survived(&self, change: (&str, &str)) {
        let outcome = self.of(change);
        assert!(matches!(outcome, Outcome::Survived { .. }), "{outcome:?}");
    }

    /// A possible weak spot, with these tests to repair first.
    #[track_caller]
    pub fn is_possible(&self, change: (&str, &str), reach: Reach, tests: &[&str]) {
        match self.of(change) {
            Outcome::Possible {
                reach: by,
                tests: of,
            } => {
                assert_eq!((*by, &*of.names), (reach, &*strings(tests)));
            }
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    pub fn is_not_measured(&self, change: (&str, &str), why: &str) {
        match self.of(change) {
            Outcome::NotMeasured { reason } => assert!(reason.contains(why), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
}

fn strings(all: &[&str]) -> Vec<String> {
    all.iter().map(|one| one.to_string()).collect()
}

/// All files and links below a folder, each with when it changed.
pub fn files_in(folder: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                folders.push(path.clone());
            }
            found.insert(path, meta.modified().unwrap());
        }
    }
    found
}

/// The commands of processes that have this folder in them.
pub fn processes_in(base: &Path) -> Vec<String> {
    let output = std::process::Command::new("ps")
        .args(["-axwwo", "args="])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let base = base.to_str().unwrap();
    let all = text.lines().filter(|command| command.contains(base));
    all.map(str::to_string).collect()
}
