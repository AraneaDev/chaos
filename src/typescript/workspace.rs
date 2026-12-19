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

/// Whether `package` is one of the packages of a workspace below `boundary`, and not its top.
pub(crate) fn is_part(package: &Path, boundary: &Path) -> bool {
    around(package, boundary).is_some_and(|top| top != package && package.starts_with(top))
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
    fits_all(pattern, path, &"**", |pattern, name| {
        fits_name(pattern, name)
    })
}

/// One part of a path, in which `*` stands for any text.
fn fits_name(pattern: &str, name: &str) -> bool {
    let (pattern, name): (Vec<char>, Vec<char>) =
        (pattern.chars().collect(), name.chars().collect());
    fits_all(&pattern, &name, &'*', |a, b| a == b)
}

/// Whether the items fit the pattern, in which `any` stands for any number of them. Only the
/// last `any` takes more when the rest does not fit, since an earlier one could gain
/// nothing. So the time stays within the product of the two lengths.
fn fits_all<T: PartialEq>(
    pattern: &[T],
    items: &[T],
    any: &T,
    fits_one: impl Fn(&T, &T) -> bool,
) -> bool {
    let (mut p, mut i) = (0, 0);
    let mut last: Option<(usize, usize)> = None;
    while i < items.len() {
        if pattern.get(p) == Some(any) {
            last = Some((p, i));
            p += 1;
        } else if pattern.get(p).is_some_and(|one| fits_one(one, &items[i])) {
            p += 1;
            i += 1;
        } else if let Some((at, taken)) = last {
            last = Some((at, taken + 1));
            p = at + 1;
            i = taken + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|rest| rest == any)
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
            ("**/b/**/d", "a/b/c/b/d", true),
            ("**/b/**/d", "a/c/d", false),
            ("*", "packages", true),
        ] {
            let found = names(&[pattern.to_string()], Path::new(folder));
            assert_eq!(found, expected, "{pattern} {folder}");
        }
    }

    /// Trying every way to fit took minutes for a name like this.
    #[test]
    fn a_pattern_with_many_stars_takes_no_time() {
        let began = std::time::Instant::now();
        let (pattern, name) = (format!("{}b", "*a".repeat(30)), "a".repeat(200));
        assert!(!names(&[pattern], Path::new(&name)));
        assert!(began.elapsed().as_secs() < 2);
    }
}
