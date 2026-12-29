//! What the build scripts of the project have said to cargo. A script can read a file from outside the
//! project, and the fingerprint is taken before the build, so it does not see such a file.

use super::cargo::real;
use super::lock::Lock;
use crate::typescript::runner::without_dots;
use std::fs;
use std::path::{Path, PathBuf};

/// Why the next build can be another one, as the end of a sentence: a build script of the project has
/// told cargo to run it again when a file changes that is in none of the folders `seen`. `target` is
/// the target folder of the build.
///
/// Those of packages from elsewhere are left out. Their code has a version, and what they look for is
/// the system, as any linker does.
pub(crate) fn reads_outside(target: &Path, lock: &Lock, seen: &[&Path]) -> Option<String> {
    let seen: Vec<PathBuf> = seen.iter().map(|folder| real(folder)).collect();
    // With a `--target` it is one level deeper.
    let folders = inside(target).into_iter().flat_map(|of| {
        let deeper = inside(&of).into_iter().map(|of| of.join("build"));
        std::iter::once(of.join("build")).chain(deeper)
    });
    let mut said = folders.flat_map(|build| outputs(&build));
    said.find_map(|(package, output)| {
        if !lock.own.contains(&package) {
            return None;
        }
        // Not every script prints only text.
        let output = String::from_utf8_lossy(&fs::read(output).ok()?).into_owned();
        let named = output.lines().filter_map(names_file);
        // A relative one counts from the package in the copy.
        let mut files = named.filter(|file| file.is_absolute());
        let file = files.find(|file| {
            let file = real(&without_dots(file));
            !seen.iter().any(|folder| file.starts_with(folder))
        })?;
        Some(format!(
            "the build script of {package} names {}, which lies outside the project, and nothing \
             says when that changes",
            file.display()
        ))
    })
}

fn names_file(line: &str) -> Option<&Path> {
    let said = line
        .strip_prefix("cargo::")
        .or(line.strip_prefix("cargo:"))?;
    said.strip_prefix("rerun-if-changed=").map(Path::new)
}

/// What each build script has printed, with the name of its package. Cargo 1.94 keeps that in
/// `<name>-<hash>/output`, and 1.100 in `<name>/<hash>/run/stdout`.
fn outputs(build: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for folder in inside(build) {
        let Some(name) = folder.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some((package, _)) = name.rsplit_once('-') {
            found.push((package.to_string(), folder.join("output")));
        }
        let runs = inside(&folder).into_iter();
        found.extend(runs.map(|run| (name.to_string(), run.join("run/stdout"))));
    }
    found.retain(|(_, output)| output.is_file());
    found.sort();
    found
}

fn inside(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}
