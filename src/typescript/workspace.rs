//! Which folder has to be copied for a package that is in no git repository: the top of the
//! workspace it belongs to, since its packages use each other and one `node_modules`.

use super::runner::{is_package, read_package_json};
use serde_json::Value;
use std::fs;
use std::path::Path;

/// The top of the workspace that names the package around `start`, else that package
/// itself, looking no higher than `boundary`. `None` when there is neither.
pub(crate) fn around<'a>(start: &'a Path, boundary: &Path) -> Option<&'a Path> {
    let mut folders = start
        .ancestors()
        .take_while(|folder| folder.starts_with(boundary));
    let package = folders.find(|folder| package_json(folder).is_some_and(|j| is_package(&j)))?;
    let top = folders.find(|folder| {
        let rel = package.strip_prefix(folder).unwrap_or(package);
        names(&patterns(folder), rel)
    });
    Some(top.unwrap_or(package))
}

/// A file that cannot be read says nothing here. It may belong to something else.
fn package_json(folder: &Path) -> Option<Value> {
    read_package_json(folder).ok().flatten()
}

/// What the workspace at `folder` says its packages are, empty when it is none.
fn patterns(folder: &Path) -> Vec<String> {
    let yaml = folder.join("pnpm-workspace.yaml");
    if yaml.is_file() {
        return fs::read_to_string(yaml).map_or(vec![], |text| listed_packages(&text));
    }
    let json = package_json(folder).unwrap_or(Value::Null);
    let workspaces = &json["workspaces"];
    let list = workspaces.as_array().or(workspaces["packages"].as_array());
    let list = list.into_iter().flatten().filter_map(Value::as_str);
    list.map(str::to_string).collect()
}

/// The list under `packages:`, in either of the two ways YAML has to write one. That is all
/// we need of the file, so there is no YAML parser here.
fn listed_packages(yaml: &str) -> Vec<String> {
    let plain = |text: &str| text.trim().trim_matches(['"', '\'']).to_string();
    let mut lines = yaml
        .lines()
        .map(|line| line.split(" #").next().unwrap_or(line).trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .skip_while(|line| !line.starts_with("packages:"));
    let first = lines.next().unwrap_or("");
    if let Some((_, start)) = first.split_once('[') {
        let rest: String = std::iter::once(start).chain(lines).collect();
        let inside = rest.split(']').next().unwrap_or("");
        return inside.split(',').map(plain).collect();
    }
    lines
        .map_while(|line| line.strip_prefix('-'))
        .map(plain)
        .collect()
}

/// Whether the patterns name the folder `rel`. One that starts with `!` takes it out.
fn names(patterns: &[String], rel: &Path) -> bool {
    let rel: Vec<&str> = rel.iter().filter_map(|part| part.to_str()).collect();
    let matches = |pattern: &str| {
        let parts = pattern.split('/').filter(|p| !p.is_empty() && *p != ".");
        fits(&parts.collect::<Vec<_>>(), &rel)
    };
    let (out, wanted): (Vec<&String>, Vec<&String>) = patterns
        .iter()
        .partition(|pattern| pattern.starts_with('!'));
    wanted.iter().any(|pattern| matches(pattern)) && !out.iter().any(|p| matches(&p[1..]))
}

fn fits(pattern: &[&str], path: &[&str]) -> bool {
    match (pattern, path) {
        ([], []) => true,
        (["**", rest @ ..], _) => {
            fits(rest, path) || path.split_first().is_some_and(|(_, p)| fits(pattern, p))
        }
        ([first, pattern @ ..], [name, path @ ..]) => fits_name(first, name) && fits(pattern, path),
        _ => false,
    }
}

/// One part of a path, in which `*` stands for any text.
fn fits_name(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(name) = name.strip_prefix(start) else {
        return false;
    };
    let ends = name.char_indices().map(|(at, _)| at).chain([name.len()]);
    ends.into_iter().any(|at| fits_name(rest, &name[at..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_names_folders() {
        for (pattern, folder, expected) in [
            ("packages/*", "packages/a", true),
            ("packages/*", "packages/a/b", false),
            ("packages/**", "packages/a/b", true),
            ("packages/ui-*", "packages/ui-core", true),
            ("packages/ui-*", "packages/core", false),
            ("*-a*b", "x-a-cb", true),
            ("./apps/web/", "apps/web", true),
            ("apps", "apps/web", false),
            ("**/lib", "a/b/lib", true),
        ] {
            let found = names(&[pattern.to_string()], Path::new(folder));
            assert_eq!(found, expected, "{pattern} {folder}");
        }
    }
}
