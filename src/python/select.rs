//! Which test files can load the audited file, closest first.
//!
//! Every Python file in the copy of the project is parsed once, its imports are followed to
//! files, and a breadth-first walk goes backwards from the audited file. A test file that
//! imports it is in ring 0, a test file that imports a file that imports it is in ring 1,
//! and so on. This reads the original project and writes nothing.
//!
//! Where Python could not see the connection but pytest does, the walk follows pytest:
//! a `conftest.py` is loaded for every test file in its folder and below, and a plugin
//! named in `addopts` or in an entry point for every test file, so those test files are
//! one step behind it.

mod imports;
mod pattern;
mod pytest_config;
mod resolve;
mod tree;

use crate::config::Settings;
use crate::project::{Project, SetupError};
use crate::python::instrument::decode_source;
use imports::{All, Known, Parsed, references};
use pattern::fnmatch;
use pytest_config::PytestSettings;
use resolve::Resolver;
use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// No test file seems to load the audited file, so the one ring holds every test file.
    pub fallback: bool,
    /// Test files under `root` that are in no ring, sorted by path: nothing seen shows that
    /// they load the audited file, but a way of loading that is not followed could. Run
    /// them last, and only for mutants that are still unreached. Empty after a fallback,
    /// which has taken every test file already, and with the `tests` setting.
    pub rest: Vec<PathBuf>,
}

impl Selection {
    /// How many test files can load the audited file, over all rings. `rest` is not
    /// counted: those are only test files that might.
    pub fn total(&self) -> usize {
        self.rings.iter().map(Vec::len).sum()
    }
}

/// The test files for an audit. It is an error when the project has none at all: without any,
/// "not reached" would say nothing about the tests.
pub fn select_tests(project: &Project, settings: &Settings) -> Result<Selection, SetupError> {
    let pytest = pytest_config::load(&project.root, &project.copy_root)?;
    // The whole copy takes part in the graph, since `root` can be a folder inside it. Test
    // files are only those below `root`, where pytest runs.
    let tree = Tree::walk(&project.copy_root, &settings.exclude, &project.file);
    if let Some(entries) = &settings.tests {
        return fixed(project, &tree, &pytest, entries);
    }
    let tests = collect_tests(project, &tree, &pytest);
    if tests.is_empty() {
        return Err(SetupError::NoTestFile {
            folder: project.root.clone(),
            names: pytest.python_files,
        });
    }
    let Some(&audited) = tree.index.get(&project.file) else {
        return Ok(Selection {
            rings: Vec::new(),
            fixed: false,
            fallback: false,
            rest: Vec::new(),
        });
    };
    let manifest = read_manifest(&project.root);
    let first_parts = first_parts(&tree);
    let script_names: HashSet<String> = manifest.scripts.keys().cloned().collect();
    let known = Known {
        first_parts: &first_parts,
        scripts: &script_names,
    };
    let parsed: Vec<Option<Parsed>> = par_map(tree.files.len(), |file| {
        read_source(&tree.files[file]).and_then(|source| references(&source, &known))
    })
    .into_iter()
    .map(Option::flatten)
    .collect();
    let all: Vec<All> = parsed
        .iter()
        .map(|p| p.as_ref().map_or(All::Missing, |p| p.all.clone()))
        .collect();
    let resolver = Resolver {
        tree: &tree,
        root: &project.root,
        pythonpath: &pytest.pythonpath,
        scripts: &manifest.scripts,
        all: &all,
    };
    let loads: Vec<Option<Vec<usize>>> = par_map(tree.files.len(), |file| {
        parsed[file]
            .as_ref()
            .map(|parsed| resolver.loads(file, &parsed.refs))
    })
    .into_iter()
    .map(Option::flatten)
    .collect();

    // Files pytest loads for every test: plugins, found by name.
    let plugin_files: HashSet<usize> = pytest
        .plugins()
        .iter()
        .chain(&manifest.plugins)
        .flat_map(|name| resolver.module(name))
        .collect();
    let distance = distances(&tree, &loads, &tests, audited, &plugin_files, &project.root);

    let mut by_distance: BTreeMap<u32, Vec<PathBuf>> = BTreeMap::new();
    let mut unreadable = Vec::new();
    let mut placed: HashSet<usize> = HashSet::new();
    for &test in tests.iter().filter(|&&t| t != audited) {
        match distance[test] {
            // The first step is the test file loading the audited file itself: ring 0. A
            // test file that is as far away as the audited file, as one inside the package
            // when that is audited, is ring 0 too.
            Some(steps) => {
                placed.insert(test);
                by_distance
                    .entry(steps.max(1) - 1)
                    .or_default()
                    .push(tree.files[test].clone());
            }
            None if loads[test].is_none() => unreadable.push(test),
            None => {}
        }
    }
    if by_distance.is_empty() {
        // Nothing found that loads it, which may be a way of loading that is not followed.
        // Every test file could, so all are taken.
        let mut everything: Vec<PathBuf> = tests.iter().map(|&t| tree.files[t].clone()).collect();
        everything.sort();
        return Ok(Selection {
            rings: vec![everything],
            fixed: false,
            fallback: true,
            rest: Vec::new(),
        });
    }
    let mut rings: Vec<Vec<PathBuf>> = by_distance.into_values().collect();
    // Pytest may still use a test file that cannot be parsed, so it comes last.
    if let Some(last) = rings.last_mut() {
        last.extend(unreadable.iter().map(|&t| tree.files[t].clone()));
        placed.extend(&unreadable);
    }
    for ring in &mut rings {
        ring.sort();
    }
    let mut rest: Vec<PathBuf> = tests
        .iter()
        .filter(|t| !placed.contains(t))
        .map(|&t| tree.files[t].clone())
        .collect();
    rest.sort();
    Ok(Selection {
        rings,
        fixed: false,
        fallback: false,
        rest,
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
        add_found(
            tree,
            pytest,
            &tree.find(&project.root, entry),
            true,
            &mut own,
        );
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
        fallback: false,
        rest: Vec::new(),
    })
}

/// Adds the test files for what an entry found. A file that is named is a test file
/// whatever its name, as pytest takes it. A folder, and with `strict` a pattern, give only
/// the files that match `python_files`. A folder is entered as pytest enters it, which
/// leaves out `norecursedirs`.
fn add_found(
    tree: &Tree,
    pytest: &PytestSettings,
    found: &[Found],
    strict: bool,
    chosen: &mut HashSet<usize>,
) {
    for item in found {
        match item {
            Found::File(i) => {
                chosen.insert(*i);
            }
            Found::Matched(i) => {
                if !strict || is_test_file(&tree.files[*i], pytest) {
                    chosen.insert(*i);
                }
            }
            Found::Dir(dir) => {
                for (i, file) in tree.files.iter().enumerate() {
                    if file.starts_with(dir)
                        && is_test_file(file, pytest)
                        && !in_skipped_folder(file, dir, pytest)
                    {
                        chosen.insert(i);
                    }
                }
            }
        }
    }
}

/// pytest's `fnmatch_ex`: a pattern without a `/` is matched against the name, one with a
/// `/` against the whole path, as a tail of it unless it is absolute.
fn path_matches(pattern: &str, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let full = path.to_string_lossy();
    if !pattern.contains('/') {
        fnmatch(pattern, name)
    } else if pattern.starts_with('/') {
        fnmatch(pattern, &full)
    } else {
        fnmatch(&format!("*/{pattern}"), &full)
    }
}

fn is_test_file(file: &Path, pytest: &PytestSettings) -> bool {
    file.file_name().is_some_and(|n| n != "conftest.py")
        && pytest.python_files.iter().any(|p| path_matches(p, file))
}

/// Whether a folder between `below` and the file is one that pytest does not enter.
fn in_skipped_folder(file: &Path, below: &Path, pytest: &PytestSettings) -> bool {
    let Some(mut dir) = file.parent() else {
        return false;
    };
    while dir != below {
        if pytest.norecursedirs.iter().any(|p| path_matches(p, dir)) {
            return true;
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return false,
        }
    }
    false
}

/// The test files pytest would collect from `root`: those named by `testpaths` when pytest
/// starts in the folder of its settings and they match something, else everything below.
fn collect_tests(project: &Project, tree: &Tree, pytest: &PytestSettings) -> Vec<usize> {
    let mut chosen: HashSet<usize> = HashSet::new();
    if pytest.dir.as_deref() == Some(project.root.as_path()) {
        for entry in &pytest.testpaths {
            let found = tree.find(&project.root, entry);
            add_found(tree, pytest, &found, false, &mut chosen);
        }
    }
    if chosen.is_empty() {
        add_found(
            tree,
            pytest,
            &[Found::Dir(project.root.clone())],
            false,
            &mut chosen,
        );
    }
    let mut tests: Vec<usize> = chosen.into_iter().collect();
    tests.sort_unstable();
    tests
}

/// Steps from each file to the audited one, along "loads". A `conftest.py` is loaded for
/// every test file below its folder, and a plugin for all of them, which no import shows.
/// A link to a file is the file itself, so it is as far away as its target.
fn distances(
    tree: &Tree,
    loads: &[Option<Vec<usize>>],
    tests: &[usize],
    audited: usize,
    plugins: &HashSet<usize>,
    root: &Path,
) -> Vec<Option<u32>> {
    let mut loaded_by: Vec<Vec<usize>> = vec![Vec::new(); tree.files.len()];
    for (file, loads) in loads.iter().enumerate() {
        for &target in loads.iter().flatten() {
            loaded_by[target].push(file);
        }
    }
    let mut links_to: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(link, target) in &tree.links {
        links_to.entry(target).or_default().push(link);
    }
    // A file loads the `__init__.py` of its packages as it is imported, so it is as far
    // from the audited file as they are, not one step further.
    let mut in_package: HashMap<usize, Vec<usize>> = HashMap::new();
    for file in 0..tree.files.len() {
        for init in tree.package_inits(file) {
            in_package.entry(init).or_default().push(file);
        }
    }
    let mut distance: Vec<Option<u32>> = vec![None; tree.files.len()];
    distance[audited] = Some(0);
    let mut level = vec![audited];
    let mut steps = 0;
    while !level.is_empty() {
        steps += 1;
        // First the whole level: the links and the files of a package are as far away as
        // what they are tied to, and must not be reached by a longer way before this.
        let mut at = 0;
        while at < level.len() {
            let file = level[at];
            at += 1;
            let same = [&links_to, &in_package]
                .into_iter()
                .flat_map(|map| map.get(&file).map_or(&[][..], Vec::as_slice));
            for &tied in same {
                if distance[tied].is_none() {
                    distance[tied] = Some(steps - 1);
                    level.push(tied);
                }
            }
        }
        let mut next = Vec::new();
        for &file in &level {
            let path = &tree.files[file];
            let scope: Option<&Path> = if plugins.contains(&file) {
                Some(root)
            } else if path.file_name().is_some_and(|n| n == "conftest.py") {
                path.parent()
            } else {
                None
            };
            let served = scope.into_iter().flat_map(|dir| {
                tests
                    .iter()
                    .copied()
                    .filter(move |&t| tree.files[t].starts_with(dir))
            });
            for reached in loaded_by[file].iter().copied().chain(served) {
                if distance[reached].is_none() {
                    distance[reached] = Some(steps);
                    next.push(reached);
                }
            }
        }
        level = next;
    }
    distance
}

/// `work(0..count)` on several threads. A result is `None` when its thread could not run.
fn par_map<T: Send>(count: usize, work: impl Fn(usize) -> T + Sync) -> Vec<Option<T>> {
    let threads = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(1, MAX_THREADS)
        .min(count.div_ceil(BATCH).max(1));
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        loop {
            let start = next.fetch_add(BATCH, Ordering::Relaxed);
            if start >= count {
                break;
            }
            for item in start..(start + BATCH).min(count) {
                done.push((item, work(item)));
            }
        }
        done
    };
    let parts: Vec<Vec<(usize, T)>> = std::thread::scope(|scope| {
        // The tree of a file is walked here, so the stack must hold the deepest one.
        let handles: Vec<_> = (0..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .stack_size(crate::python::parse::STACK_BYTES)
                    .spawn_scoped(scope, worker)
                    .ok()
            })
            .collect();
        // With no thread there is no safe place to read in: nothing is read.
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut all: Vec<Option<T>> = (0..count).map(|_| None).collect();
    for (item, value) in parts.into_iter().flatten() {
        all[item] = Some(value);
    }
    all
}

/// The text of a regular file of reasonable size. A file is decoded as its coding line says,
/// and read lossily when that fails: names of modules are ASCII, so a stray byte elsewhere
/// does not matter. A FIFO is opened without waiting, and refused.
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
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.read_to_end(&mut bytes).ok()?;
    let text =
        decode_source(&bytes).unwrap_or_else(|_| String::from_utf8_lossy(&bytes).into_owned());
    Some(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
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

/// What `pyproject.toml` says about entry points.
#[derive(Default)]
struct Manifest {
    /// `[project.scripts]` (and Poetry's table): script name to entry point.
    scripts: HashMap<String, String>,
    /// Modules of the `pytest11` entry points, which pytest loads as plugins.
    plugins: Vec<String>,
}

fn read_manifest(root: &Path) -> Manifest {
    let mut manifest = Manifest::default();
    let Ok(text) = std::fs::read_to_string(root.join("pyproject.toml")) else {
        return manifest;
    };
    let Ok(doc) = text.parse::<toml::Table>() else {
        return manifest;
    };
    let project = doc.get("project");
    let poetry = doc.get("tool").and_then(|t| t.get("poetry"));
    let tables = [
        project.and_then(|t| t.get("scripts")),
        project.and_then(|t| t.get("gui-scripts")),
        poetry.and_then(|t| t.get("scripts")),
    ];
    for table in tables
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
    {
        for (name, target) in table {
            if let Some(target) = target.as_str() {
                manifest.scripts.insert(name.clone(), target.to_string());
            }
        }
    }
    let plugins = [
        project
            .and_then(|t| t.get("entry-points"))
            .and_then(|t| t.get("pytest11")),
        poetry
            .and_then(|t| t.get("plugins"))
            .and_then(|t| t.get("pytest11")),
    ];
    for table in plugins
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
    {
        for target in table.values().filter_map(toml::Value::as_str) {
            manifest
                .plugins
                .push(target.split(':').next().unwrap_or(target).to_string());
        }
    }
    manifest
}

#[cfg(test)]
mod tests;
