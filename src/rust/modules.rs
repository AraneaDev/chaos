//! Which files of a package are only there for its tests.

use super::find::is_test;
use super::parse::read;
use std::path::{Path, PathBuf};
use syn::Item;

/// No path is this deep, and two files that name each other would go on for ever.
const MOST_ABOVE: usize = 50;

/// Whether every `mod` that names this file is behind `#[cfg(test)]`, itself or further up. `roots`
/// are the main files of the targets. A file that is not found this way, because of a `#[path]` or a
/// `mod` inside another one, is taken for code: the build tells the rest.
pub(crate) fn is_only_for_tests(file: &Path, roots: &[PathBuf]) -> bool {
    is_for_tests(file, roots, MOST_ABOVE)
}

fn is_for_tests(file: &Path, roots: &[PathBuf], left: usize) -> bool {
    if left == 0 || roots.iter().any(|root| root == file) {
        return false;
    }
    let Some((name, above)) = names_it(file) else {
        return false;
    };
    let mut is_named = false;
    for above in above.into_iter().filter(|above| above != file) {
        let Ok(text) = std::fs::read_to_string(&above) else {
            continue;
        };
        let Ok(parsed) = read(&text) else {
            continue;
        };
        for item in &parsed.file.items {
            if let Item::Mod(item) = item
                && item.content.is_none()
                && item.ident == name
            {
                is_named = true;
                if !is_test(&item.attrs)
                    && !is_test(&parsed.file.attrs)
                    && !is_for_tests(&above, roots, left - 1)
                {
                    return false;
                }
            }
        }
    }
    is_named
}

/// The name of the module in this file, and the files that can have the `mod` for it.
fn names_it(file: &Path) -> Option<(String, Vec<PathBuf>)> {
    let mut folder = file.parent()?;
    let mut name = file.file_stem()?.to_str()?;
    if name == "mod" {
        name = folder.file_name()?.to_str()?;
        folder = folder.parent()?;
    }
    let mut above: Vec<PathBuf> = ["mod.rs", "lib.rs", "main.rs"]
        .iter()
        .map(|name| folder.join(name))
        .collect();
    above.push(folder.with_extension("rs"));
    Some((name.to_string(), above))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn a_file_behind_cfg_test_is_told_apart() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path();
        for (file, text) in [
            (
                "lib.rs",
                "#[cfg(test)] mod testing; mod code; #[path = \"x.rs\"] mod y;",
            ),
            ("testing.rs", "pub mod deep;"),
            ("testing/deep.rs", "pub mod deeper;"),
            ("testing/deep/deeper/mod.rs", ""),
            (
                "code.rs",
                "mod a; #[cfg(all(test, unix))] mod b; #[cfg(not(test))] mod c;",
            ),
            ("code/a.rs", ""),
            ("code/b/mod.rs", ""),
            ("code/c.rs", ""),
            ("x.rs", ""),
            // Both name it, and one of them is code.
            ("main.rs", "mod both; #[cfg(test)] mod testing;"),
            ("both.rs", ""),
            ("main/lib.rs", "mod main;"),
            ("main/main.rs", "mod lib;"),
        ] {
            fs::create_dir_all(src.join(file).parent().unwrap()).unwrap();
            fs::write(src.join(file), text).unwrap();
        }
        let roots = [src.join("lib.rs"), src.join("main.rs")];
        let is_test = |file: &str| is_only_for_tests(&src.join(file), &roots);
        for file in [
            "testing.rs",
            "testing/deep.rs",
            "testing/deep/deeper/mod.rs",
            "code/b/mod.rs",
        ] {
            assert!(is_test(file), "{file}");
        }
        for file in [
            "lib.rs",
            "main.rs",
            "code.rs",
            "code/a.rs",
            "code/c.rs",
            "x.rs",
            "both.rs",
            "main/lib.rs",
            "none.rs",
        ] {
            assert!(!is_test(file), "{file}");
        }
    }
}
