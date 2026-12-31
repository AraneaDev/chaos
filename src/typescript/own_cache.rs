//! Whether the project works with the cache of Node for compiled code itself.
//!
//! Chaos turns that cache on to save time. Code that asks whether it is on, or turns it on, would
//! then do something else than without Chaos, and so would a test of that code.

use crate::sandbox::Sandbox;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The functions of `node:module` have the first in their name, and the variables the second.
const TEXTS: [&str; 2] = ["CompileCache", "COMPILE_CACHE"];
/// A script in a `package.json` can set a variable too.
const EXTENSIONS: [&str; 12] = [
    "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "vue", "svelte", "json", "sh",
];

/// How far a look goes. Beyond that the answer is a yes, so the audit only loses some speed.
struct Most {
    /// Files, folders and links.
    entries: usize,
    /// Of all files together, and of one.
    bytes: u64,
    bytes_of_one: u64,
}

/// Listing an entry and opening a file takes about 10 microseconds, and looking through a megabyte
/// about one millisecond, so this is over in well under a second. That is why nothing stops a look
/// halfway, also not the end of the time or Ctrl+C. Source that a person writes stays far below it.
const MOST: Most = Most {
    entries: 30_000,
    bytes: 64 << 20,
    bytes_of_one: 4 << 20,
};

/// Looks in the source of the project in the copy. What is installed is there as a link to a
/// `node_modules` and is passed over. A package of the project itself is a real folder there, also
/// when a `node_modules` leads to it, and one from elsewhere is looked at where it is.
///
/// Any other link to a folder elsewhere counts as a yes, since anything can be behind it, such as
/// data of any size. So does what cannot be read.
///
/// One look for each copy, since a session can start for every mutant.
pub fn is_used_in(sandbox: &Sandbox) -> bool {
    sandbox.works_with_node_cache(|copy| {
        let copy = copy.canonicalize().ok();
        copy.and_then(|copy| is_free(&copy, &MOST)) != Some(true)
    })
}

/// Whether nothing in there has one of the texts. `None` when that is not known.
fn is_free(copy: &Path, most: &Most) -> Option<bool> {
    let (mut entries, mut bytes) = (most.entries, most.bytes);
    let mut seen = HashSet::new();
    let mut left = vec![copy.to_path_buf()];
    while let Some(folder) = left.pop() {
        if !seen.insert(folder.clone()) {
            continue;
        }
        for entry in fs::read_dir(&folder).ok()? {
            entries = entries.checked_sub(1)?;
            let entry = entry.ok()?;
            let (mut path, kind) = (entry.path(), entry.file_type().ok()?);
            let is_source = is_source(&path);
            if kind.is_dir() {
                // The copy has links in there, and folders only for code of the project.
                if folder.starts_with(copy) || !is_modules(&path) {
                    left.push(path);
                }
                continue;
            }
            if kind.is_symlink() {
                let Some(there) = elsewhere(&path, copy) else {
                    continue;
                };
                if there.is_dir() {
                    if !folder.ancestors().any(is_modules) {
                        return None;
                    }
                    left.push(there);
                    continue;
                }
                path = there;
            }
            if !is_source {
                continue;
            }
            let meta = fs::metadata(&path).ok()?;
            if !meta.is_file() {
                continue;
            }
            // Read no further than was counted, also when the file grows meanwhile.
            let size = meta.len();
            if size > most.bytes_of_one {
                return None;
            }
            bytes = bytes.checked_sub(size)?;
            let mut text = Vec::new();
            let file = fs::File::open(&path).ok()?;
            file.take(size).read_to_end(&mut text).ok()?;
            let text = String::from_utf8_lossy(&text);
            if TEXTS.iter().any(|one| text.contains(one)) {
                return Some(false);
            }
        }
    }
    Some(true)
}

fn is_modules(path: &Path) -> bool {
    path.file_name() == Some(OsStr::new("node_modules"))
}

/// Where a link leads, when that is neither in the copy nor something that is installed.
fn elsewhere(link: &Path, copy: &Path) -> Option<PathBuf> {
    let there = link.canonicalize().ok()?;
    let is_installed = there.ancestors().any(is_modules);
    (!is_installed && !there.starts_with(copy)).then_some(there)
}

fn is_source(path: &Path) -> bool {
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let extension = path.extension().and_then(OsStr::to_str);
    name.starts_with(".env") || extension.is_some_and(|one| EXTENSIONS.contains(&one))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const CODE: &str = "module.enableCompileCache();\n";

    fn is_yes(copy: &Path, most: &Most) -> bool {
        is_free(copy, most) != Some(true)
    }

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn only_code_of_the_project_counts() {
        for (file, text, expected) in [
            ("copy/src/a.ts", CODE, true),
            ("copy/src/a.ts", "export {};\n", false),
            ("copy/README.md", CODE, false),
            ("copy/package.json", "\"NODE_COMPILE_CACHE=x vitest\"", true),
            ("copy/.env.test", "NODE_DISABLE_COMPILE_CACHE=1\n", true),
            // Own code in there is copied.
            ("copy/node_modules/own/index.js", CODE, true),
            ("installed/node_modules/left/index.js", CODE, false),
            ("next/index.js", CODE, true),
            ("next/node_modules/left/index.js", CODE, false),
        ] {
            let base = tempfile::tempdir().unwrap();
            let base = base.path().canonicalize().unwrap();
            let copy = base.join("copy");
            write(base.join("installed/node_modules/left/package.json"), "{}");
            write(base.join("next/package.json"), "{}");
            write(copy.join("node_modules/.keep"), "");
            for (name, there) in [("left", "installed/node_modules/left"), ("next", "next")] {
                symlink(base.join(there), copy.join("node_modules").join(name)).unwrap();
            }
            symlink(&copy, copy.join("round")).unwrap();
            symlink(base.join("gone"), copy.join("gone.js")).unwrap();
            write(base.join(file), text);
            assert_eq!(is_yes(&copy, &MOST), expected, "{file}: {text}");
        }
    }

    /// Behind it can be anything of any size, such as data for the tests.
    #[test]
    fn a_link_to_a_folder_elsewhere_is_only_followed_from_node_modules() {
        for (link, there, expected) in [
            ("node_modules/next", "next", false),
            ("node_modules/@own/next", "next", false),
            ("src/next", "next", true),
            ("src/left", "installed/node_modules/left", false),
            ("src/inside", "copy/src", false),
        ] {
            let base = tempfile::tempdir().unwrap();
            let base = base.path().canonicalize().unwrap();
            write(base.join("copy/src/a.ts"), "export {};\n");
            write(base.join("next/index.js"), "export {};\n");
            write(base.join("installed/node_modules/left/index.js"), CODE);
            let link = base.join("copy").join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(base.join(there), &link).unwrap();
            assert_eq!(is_yes(&base.join("copy"), &MOST), expected, "{link:?}");
        }
    }

    #[test]
    fn a_look_that_would_take_long_ends_with_a_yes() {
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        for number in 0..4 {
            write(base.join(format!("{number}.json")), "0123456789");
        }
        let look = |entries, bytes, bytes_of_one| {
            let most = Most {
                entries,
                bytes,
                bytes_of_one,
            };
            is_yes(&base, &most)
        };
        assert!(!look(4, 40, 10));
        assert!(look(3, 40, 10));
        assert!(look(4, 39, 10));
        assert!(look(4, 40, 9));
        // What is not source is not read.
        write(base.join("film.mp4"), &"0".repeat(100));
        assert!(!look(5, 40, 10));
    }
}
