//! Which test files can load the audited file, closest first, as in `python/select.rs`.
//!
//! The test files are those that PHPUnit takes from its config. Every PHP file of the project is
//! read once for the names that it declares and uses, and for the paths in it, and a breadth-first
//! walk goes backwards from the audited file. A class is found by where it is declared and not by
//! the rules of the autoloader, so it does not matter which of these the project has: PSR-4, PSR-0,
//! a class map or its own. A name that is only known when the code runs is not followed. Test files
//! that nothing leads to are in `Selection::rest`.
//!
//! The files that are loaded for every test (the bootstrap file, those that Composer always loads,
//! and the extensions of PHPUnit in the config) make every test file one step behind them.

mod names;
mod test_files;

use crate::config::Settings;
use crate::php::runner::Runner;
use crate::project::{Project, SetupError};
use crate::python::select::Selection;
use crate::select::{Files, Found, par_map, read_bytes};
use names::{Names, Written, names_in};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use test_files::TestFiles;

/// Nothing here goes deep: the tokens of a file are a list.
const STACK_BYTES: usize = 8 * 1024 * 1024;

/// The test files for an audit. It is an error when there are none at all: without any, "not
/// reached" would say nothing about the tests. Reads the original project and writes nothing.
pub fn select_tests(
    project: &Project,
    settings: &Settings,
    runner: &Runner,
) -> Result<Selection, SetupError> {
    let told = test_files::ask(runner)?;
    let listed: HashSet<&PathBuf> = told.files.iter().collect();
    // What is in `vendor` does not use the project. A package that is linked from the project is
    // found at its own place.
    let enters = |folder: &Path| !folder.join("composer/installed.json").is_file();
    let is_php = |path: &Path| {
        let extension = path.extension().and_then(|extension| extension.to_str());
        matches!(extension, Some("php" | "phtml" | "inc" | "phpt"))
    };
    let wanted = |path: &Path| is_php(path) || listed.contains(&path.to_path_buf());
    let exclude = &settings.exclude;
    let all = Files::walk(&project.copy_root, exclude, &project.file, enters, wanted);
    let is_test = |file: &Path| {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        listed.contains(&file.to_path_buf())
            || name.ends_with("Test.php")
            || name.ends_with(".phpt")
    };
    if let Some(entries) = &settings.tests {
        let chosen = named(project, &all, entries, is_test)?;
        let graph = Graph::of(&all, &told);
        let files = graph.in_order(chosen);
        return Ok(Selection {
            rings: vec![all.paths(&files)],
            fixed: true,
            fallback: false,
            rest: Vec::new(),
            unusable: Vec::new(),
        });
    }
    let mut unusable: Vec<PathBuf> = Vec::new();
    // Without test suites PHPUnit takes what it is told to, and by itself only these names.
    let mut tests: Vec<usize> = if !told.suites {
        let below = |file: &PathBuf| file.starts_with(&runner.root) && is_test(file);
        (0..all.files.len())
            .filter(|&file| below(&all.files[file]))
            .collect()
    } else {
        let place = |file: &PathBuf| {
            let found = all.index.get(file).copied();
            found.or_else(|| all.index.get(&file.canonicalize().ok()?).copied())
        };
        let (found, missing) = (told.files.iter()).partition::<Vec<_>, _>(|f| place(f).is_some());
        unusable.extend(missing.into_iter().cloned());
        unusable.sort_unstable();
        unusable.dedup();
        found.into_iter().filter_map(place).collect()
    };
    tests.sort_unstable();
    tests.dedup();
    if tests.is_empty() {
        return Err(SetupError::NoPhpTestFile {
            folder: runner.root.clone(),
            config: runner.config.clone(),
            exclude: settings.exclude.clone(),
        });
    }
    let graph = Graph::of(&all, &told);
    Ok(Selection {
        unusable,
        ..graph.selection(&tests, all.index[&project.file])
    })
}

/// What the entries of the setting `tests` name.
fn named(
    project: &Project,
    all: &Files,
    entries: &[String],
    is_test: impl Fn(&Path) -> bool,
) -> Result<Vec<usize>, SetupError> {
    let mut chosen: HashSet<usize> = HashSet::new();
    for entry in entries {
        let mut own = HashSet::new();
        for found in all.find(&project.root, entry) {
            match found {
                Found::File(file) => {
                    own.insert(file);
                }
                Found::Matched(file) => own.extend(is_test(&all.files[file]).then_some(file)),
                Found::Dir(folder) => own.extend((0..all.files.len()).filter(|&file| {
                    all.files[file].starts_with(&folder) && is_test(&all.files[file])
                })),
            }
        }
        if own.is_empty() {
            return Err(SetupError::InvalidValue {
                file: project.root.join("chaos.toml"),
                key: "tests",
                allowed: format!(
                    "files, folders or patterns that match test files in the project (`{entry}` matches nothing)"
                ),
            });
        }
        chosen.extend(own);
    }
    let mut chosen: Vec<usize> = chosen.into_iter().collect();
    chosen.sort_unstable();
    Ok(chosen)
}

impl Files {
    fn paths(&self, files: &[usize]) -> Vec<PathBuf> {
        files.iter().map(|&file| self.files[file].clone()).collect()
    }
}

/// Which file uses which.
struct Graph<'a> {
    all: &'a Files,
    /// The files that each one names, `None` for one that cannot be read.
    uses: Vec<Option<Vec<usize>>>,
    /// Those with an attribute that makes a test need one of another class.
    needs_others: HashSet<usize>,
    /// Loaded for every test.
    before: HashSet<usize>,
}

impl<'a> Graph<'a> {
    fn of(all: &'a Files, told: &TestFiles) -> Graph<'a> {
        let read = |file: usize| {
            let path = &all.files[file];
            Some(names_in(&read_bytes(path)?, path)).filter(|names| names.is_whole)
        };
        let names: Vec<Option<Names>> = par_map(all.files.len(), STACK_BYTES, read)
            .into_iter()
            .map(Option::flatten)
            .collect();
        let mut declared: HashMap<&str, Vec<usize>> = HashMap::new();
        for (file, names) in names.iter().enumerate() {
            for name in names.iter().flat_map(|names| &names.declares) {
                declared.entry(name).or_default().push(file);
            }
        }
        let by_name = |name: &str| declared.get(name).map_or(&[][..], Vec::as_slice);
        let mut by_last: HashMap<&std::ffi::OsStr, Vec<usize>> = HashMap::new();
        for (file, path) in all.files.iter().enumerate() {
            if let Some(last) = path.file_name() {
                by_last.entry(last).or_default().push(file);
            }
        }
        let by_path = |path: &Written| -> Vec<usize> {
            match path {
                Written::Whole(path) => all.index.get(path).copied().into_iter().collect(),
                Written::End(end) => {
                    let same = end.file_name().and_then(|last| by_last.get(last));
                    let same = same.into_iter().flatten().copied();
                    same.filter(|&file| all.files[file].ends_with(end))
                        .collect()
                }
            }
        };
        let uses = |file: usize, names: &Names| {
            let mut uses: Vec<usize> = (names.names.iter())
                .flat_map(|name| by_name(name))
                .copied()
                .chain(names.paths.iter().flat_map(by_path))
                .filter(|&used| used != file)
                .collect();
            uses.sort_unstable();
            uses.dedup();
            uses
        };
        let classes = told.classes.iter().map(|class| class.to_lowercase());
        let before = (classes.flat_map(|class| by_name(class.trim_start_matches('\\')).to_vec()))
            .chain(told.before.iter().filter_map(|file| {
                let real = file.canonicalize().ok()?;
                all.index.get(&real).copied()
            }));
        Graph {
            before: before.collect(),
            needs_others: (names.iter().enumerate())
                .filter(|(_, names)| names.as_ref().is_some_and(|names| names.needs_others))
                .map(|(file, _)| file)
                .collect(),
            uses: (names.iter().enumerate())
                .map(|(file, names)| names.as_ref().map(|names| uses(file, names)))
                .collect(),
            all,
        }
    }

    fn selection(&self, tests: &[usize], audited: usize) -> Selection {
        let steps = self.steps(tests, audited);
        let mut rings: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        let mut unreadable = Vec::new();
        let mut rest = Vec::new();
        for &test in tests.iter().filter(|&&test| test != audited) {
            match steps[test] {
                // The first step is the test file that uses the audited file itself.
                Some(steps) => rings.entry(steps.max(1) - 1).or_default().push(test),
                None if self.uses[test].is_none() => unreadable.push(test),
                None => rest.push(test),
            }
        }
        let paths = |files: Vec<usize>| self.all.paths(&self.in_order(files));
        if rings.is_empty() {
            // Any of them could use it in a way that is not followed.
            unreadable.extend(rest);
            unreadable.sort_unstable();
            return Selection {
                rings: vec![paths(unreadable)],
                fixed: false,
                fallback: true,
                rest: Vec::new(),
                unusable: Vec::new(),
            };
        }
        // PHPUnit may still take a file that cannot be read here, so it comes last.
        if let Some(mut last) = rings.last_entry() {
            last.get_mut().extend(unreadable);
            last.get_mut().sort_unstable();
        }
        Selection {
            rings: rings.into_values().map(paths).collect(),
            fixed: false,
            fallback: false,
            rest: paths(rest),
            unusable: Vec::new(),
        }
    }

    /// Steps from each file to the audited one, along "uses".
    fn steps(&self, tests: &[usize], audited: usize) -> Vec<Option<u32>> {
        let mut used_by: Vec<Vec<usize>> = vec![Vec::new(); self.uses.len()];
        for (file, uses) in self.uses.iter().enumerate() {
            for &used in uses.iter().flatten() {
                used_by[used].push(file);
            }
        }
        let mut found: Vec<Option<u32>> = vec![None; self.uses.len()];
        found[audited] = Some(0);
        let mut level = vec![audited];
        let mut steps = 0;
        while !level.is_empty() {
            // A link to a file is the file itself, so it is as far away.
            for &(link, target) in &self.all.links {
                if found[target] == Some(steps) && found[link].is_none() {
                    found[link] = Some(steps);
                    level.push(link);
                }
            }
            steps += 1;
            let mut next = Vec::new();
            for &file in &level {
                let is_before = self.before.contains(&file);
                let served = tests.iter().filter(|_| is_before);
                for &user in used_by[file].iter().chain(served) {
                    if found[user].is_none() {
                        found[user] = Some(steps);
                        next.push(user);
                    }
                }
            }
            level = next;
        }
        // PHPUnit has to know a test that another one needs, so that one comes no later.
        let is_test: HashSet<usize> = tests.iter().copied().collect();
        let mut open: Vec<usize> = tests
            .iter()
            .copied()
            .filter(|&t| found[t].is_some())
            .collect();
        while let Some(test) = open.pop() {
            for needed in self.needed(test).filter(|needed| is_test.contains(needed)) {
                if found[needed].is_none_or(|steps| Some(steps) > found[test]) {
                    found[needed] = found[test];
                    open.push(needed);
                }
            }
        }
        found
    }

    /// The files with tests that the tests in this one can need. They can come from a parent class
    /// in another file.
    fn needed(&self, test: usize) -> impl Iterator<Item = usize> {
        let uses = |file: usize| self.uses[file].iter().flatten().copied();
        let parents = std::iter::once(test).chain(uses(test));
        let with_needs = parents.filter(|file| self.needs_others.contains(file));
        with_needs.flat_map(uses).filter(move |&file| file != test)
    }

    /// The same files, each behind those that it needs.
    fn in_order(&self, files: Vec<usize>) -> Vec<usize> {
        let given: HashSet<usize> = files.iter().copied().collect();
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();
        for file in files {
            let mut open = vec![(file, false)];
            while let Some((file, is_done)) = open.pop() {
                if is_done {
                    ordered.push(file);
                } else if seen.insert(file) {
                    open.push((file, true));
                    let needed = self.needed(file).filter(|needed| given.contains(needed));
                    open.extend(needed.map(|needed| (needed, false)));
                }
            }
        }
        ordered
    }
}

#[cfg(test)]
mod tests;
