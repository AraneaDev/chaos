//! Which test files can load the audited file, closest first.
//!
//! Every Python file below the project root is parsed once, its imports are followed to
//! files, and a breadth-first walk goes backwards from the audited file. A test file that
//! imports it is in ring 0, a test file that imports a file that imports it is in ring 1,
//! and so on. This reads the original project and writes nothing.
//!
//! Where Python could not see the connection but pytest does, the walk follows pytest:
//! a `conftest.py` is loaded for every test file in its folder and below, so those test
//! files are one step behind it.

mod imports;
mod pattern;
mod pytest_config;
mod resolve;
mod tree;

use crate::config::Settings;
use crate::project::{Project, SetupError};
use imports::{Known, references};
use pattern::fnmatch;
use pytest_config::PytestSettings;
use resolve::Resolver;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tree::{Found, Tree};

/// A source file larger than this is not read.
const SOURCE_CAP: u64 = 8 * 1024 * 1024;
const BATCH: usize = 64;
const MAX_THREADS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Absolute paths in the original project. Ring 0 is the closest, each ring holds the
    /// test files that no earlier ring has, sorted by path. Empty rings are left out.
    pub rings: Vec<Vec<PathBuf>>,
    /// The `tests` setting was used, which gives one ring.
    pub fixed: bool,
}

impl Selection {
    /// How many test files can load the audited file, over all rings.
    pub fn total(&self) -> usize {
        self.rings.iter().map(Vec::len).sum()
    }
}

pub fn select_tests(project: &Project, settings: &Settings) -> Result<Selection, SetupError> {
    let pytest = pytest_config::load(&project.root, &project.copy_root)?;
    let tree = Tree::walk(
        &project.copy_root,
        &project.root,
        &settings.exclude,
        &project.file,
    );
    if let Some(entries) = &settings.tests {
        return fixed(project, &tree, &pytest, entries);
    }
    let tests = collect_tests(project, &tree, &pytest);
    let scripts = read_scripts(&project.root);
    let first_parts = first_parts(&tree);
    let script_names: HashSet<String> = scripts.keys().cloned().collect();
    let known = Known {
        first_parts: &first_parts,
        scripts: &script_names,
    };
    let resolver = Resolver {
        tree: &tree,
        root: &project.root,
        pythonpath: &pytest.pythonpath,
        scripts: &scripts,
    };
    // `None` for a file that cannot be read or parsed.
    let loads = load_all(&tree, &known, &resolver);

    let Some(&audited) = tree.index.get(&project.file) else {
        return Ok(Selection {
            rings: Vec::new(),
            fixed: false,
        });
    };
    let mut loaded_by: Vec<Vec<usize>> = vec![Vec::new(); tree.files.len()];
    for (file, loads) in loads.iter().enumerate() {
        for &target in loads.iter().flatten() {
            loaded_by[target].push(file);
        }
    }
    let distance = distances(&tree, &loaded_by, &tests, audited);

    let mut by_distance: BTreeMap<u32, Vec<PathBuf>> = BTreeMap::new();
    let mut unreadable = Vec::new();
    for &test in &tests {
        match distance[test] {
            // The first step is the test file loading the audited file itself: ring 0.
            Some(steps) if steps > 0 => by_distance
                .entry(steps - 1)
                .or_default()
                .push(tree.files[test].clone()),
            _ if loads[test].is_none() => unreadable.push(tree.files[test].clone()),
            _ => {}
        }
    }
    let mut rings: Vec<Vec<PathBuf>> = by_distance.into_values().collect();
    // Pytest may still use a test file that cannot be parsed, so it comes last.
    if !unreadable.is_empty() {
        match rings.last_mut() {
            Some(last) => last.extend(unreadable),
            None => rings.push(unreadable),
        }
    }
    for ring in &mut rings {
        ring.sort();
    }
    Ok(Selection {
        rings,
        fixed: false,
    })
}

/// The `tests` setting: its entries give the test files, in one ring.
fn fixed(
    project: &Project,
    tree: &Tree,
    pytest: &PytestSettings,
    entries: &[String],
) -> Result<Selection, SetupError> {
    let mut chosen: HashSet<usize> = HashSet::new();
    for entry in entries {
        let mut own = HashSet::new();
        add_found(tree, pytest, &tree.find(&project.root, entry), &mut own);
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
    let mut files: Vec<PathBuf> = chosen.into_iter().map(|i| tree.files[i].clone()).collect();
    files.sort();
    Ok(Selection {
        rings: vec![files],
        fixed: true,
    })
}

/// Adds the test files for what an entry found. A file that is named is a test file
/// whatever its name, as pytest takes it; a folder gives the files that match `python_files`.
fn add_found(tree: &Tree, pytest: &PytestSettings, found: &[Found], chosen: &mut HashSet<usize>) {
    for item in found {
        match item {
            Found::File(i) => {
                chosen.insert(*i);
            }
            Found::Dir(dir) => {
                for (i, file) in tree.files.iter().enumerate() {
                    if file.starts_with(dir) && is_test_file(file, pytest) {
                        chosen.insert(i);
                    }
                }
            }
        }
    }
}

/// Whether `python_files` takes this file. A pattern without a `/` is matched against the
/// file name, one with a `/` against the whole path, as pytest does.
fn is_test_file(file: &Path, pytest: &PytestSettings) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name == "conftest.py" || name == "__init__.py" {
        return false;
    }
    let full = file.to_string_lossy();
    pytest.python_files.iter().any(|pattern| {
        if !pattern.contains('/') {
            fnmatch(pattern, name)
        } else if pattern.starts_with('/') {
            fnmatch(pattern, &full)
        } else {
            fnmatch(&format!("*/{pattern}"), &full)
        }
    })
}

/// The test files pytest would collect: those named by `testpaths` when pytest starts in
/// the folder of its settings and they match something, else everything below the root.
fn collect_tests(project: &Project, tree: &Tree, pytest: &PytestSettings) -> Vec<usize> {
    let mut chosen: HashSet<usize> = HashSet::new();
    if pytest.dir.as_deref() == Some(project.root.as_path()) {
        for entry in &pytest.testpaths {
            let found = tree.find(&project.root, entry);
            add_found(tree, pytest, &found, &mut chosen);
        }
    }
    if chosen.is_empty() {
        add_found(
            tree,
            pytest,
            &[Found::Dir(project.root.clone())],
            &mut chosen,
        );
    }
    let mut tests: Vec<usize> = chosen.into_iter().collect();
    tests.sort_unstable();
    tests
}

/// Steps from each file to the audited one, along "loads". A `conftest.py` is loaded by
/// every test file below its folder, which no import shows.
fn distances(
    tree: &Tree,
    loaded_by: &[Vec<usize>],
    tests: &[usize],
    audited: usize,
) -> Vec<Option<u32>> {
    let mut distance: Vec<Option<u32>> = vec![None; tree.files.len()];
    distance[audited] = Some(0);
    let mut queue = VecDeque::from([audited]);
    while let Some(file) = queue.pop_front() {
        let steps = distance[file].unwrap_or(0) + 1;
        let path = &tree.files[file];
        let mut reached: Vec<usize> = loaded_by[file].clone();
        if path.file_name().is_some_and(|n| n == "conftest.py")
            && let Some(dir) = path.parent()
        {
            reached.extend(
                tests
                    .iter()
                    .copied()
                    .filter(|&t| tree.files[t].starts_with(dir)),
            );
        }
        for next in reached {
            if distance[next].is_none() {
                distance[next] = Some(steps);
                queue.push_back(next);
            }
        }
    }
    distance
}

/// Reads, parses and resolves every file on several threads.
fn load_all(tree: &Tree, known: &Known, resolver: &Resolver) -> Vec<Option<Vec<usize>>> {
    let count = tree.files.len();
    let threads = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(1, MAX_THREADS)
        .min(count.div_ceil(BATCH).max(1));
    let next = AtomicUsize::new(0);
    let parts: Vec<Vec<(usize, Option<Vec<usize>>)>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let start = next.fetch_add(BATCH, Ordering::Relaxed);
                        if start >= count {
                            break;
                        }
                        let end = (start + BATCH).min(count);
                        for (file, path) in tree.files[start..end].iter().enumerate() {
                            let file = start + file;
                            let loads = read_source(path)
                                .and_then(|source| references(&source, known))
                                .map(|refs| resolver.loads(file, &refs));
                            done.push((file, loads));
                        }
                    }
                    done
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap_or_default())
            .collect()
    });
    let mut all: Vec<Option<Vec<usize>>> = vec![None; count];
    for (file, loads) in parts.into_iter().flatten() {
        all[file] = loads;
    }
    all
}

/// The text of a regular file of reasonable size, `None` when it is not UTF-8. A FIFO is
/// opened without waiting, and refused.
fn read_source(path: &Path) -> Option<String> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > SOURCE_CAP {
        return None;
    }
    let mut text = String::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.read_to_string(&mut text).ok()?;
    Some(text)
}

/// The names that the first part of a module name can have in this project.
fn first_parts(tree: &Tree) -> HashSet<String> {
    let mut parts: HashSet<String> = tree
        .dirs
        .iter()
        .filter_map(|d| d.file_name()?.to_str().map(str::to_string))
        .collect();
    parts.extend(tree.files.iter().filter_map(|f| {
        let stem = f.file_stem()?.to_str()?;
        (stem != "__init__").then(|| stem.to_string())
    }));
    parts
}

/// `[project.scripts]` (and Poetry's table) of `pyproject.toml`: script name to entry point.
fn read_scripts(root: &Path) -> HashMap<String, String> {
    let mut scripts = HashMap::new();
    let Ok(text) = std::fs::read_to_string(root.join("pyproject.toml")) else {
        return scripts;
    };
    let Ok(doc) = text.parse::<toml::Table>() else {
        return scripts;
    };
    let tables = [
        doc.get("project").and_then(|t| t.get("scripts")),
        doc.get("project").and_then(|t| t.get("gui-scripts")),
        doc.get("tool")
            .and_then(|t| t.get("poetry"))
            .and_then(|t| t.get("scripts")),
    ];
    for table in tables
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
    {
        for (name, target) in table {
            if let Some(target) = target.as_str() {
                scripts.insert(name.clone(), target.to_string());
            }
        }
    }
    scripts
}

#[cfg(test)]
mod tests;
