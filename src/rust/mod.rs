//! Rust: what cargo and rustup say about a project, the changes of a file, the build with the
//! switches for them, and running its tests.

pub mod build;
pub mod cargo;
pub mod find;
pub mod helper;
pub mod instrument;
pub(crate) mod kept;
pub(crate) mod lock;
pub(crate) mod modules;
pub mod parse;
pub mod schedule;
pub(crate) mod scripts;
pub mod session;
pub(crate) mod statements;

use crate::project::SetupError;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// Whether an audit refuses the file for what it is: a test, a benchmark, an example, a build script
/// or a module that is only there for the tests. Without asking cargo, so a file that only the
/// manifest makes one of these is taken for code, and the audit says what it is.
pub(crate) fn is_never_audited(file: &Path) -> bool {
    let mut folders = file.ancestors().skip(1);
    let Some(package) = folders.find(|folder| folder.join("Cargo.toml").is_file()) else {
        return false;
    };
    let rel = file.strip_prefix(package).unwrap_or(file);
    let mains: Vec<PathBuf> = ["src/lib.rs", "src/main.rs"]
        .map(|main| package.join(main))
        .into();
    cargo::refused(rel).is_some() || modules::is_only_for_tests(file, &mains)
}

/// An error for a file that an audit refuses, as far as the manifests and the sources tell: for its
/// edition, or as a module that is only there for the tests. `package` is the folder of its
/// `Cargo.toml`. What only cargo knows, the audit says.
pub(crate) fn check_unasked(file: &Path, package: &Path) -> Result<(), SetupError> {
    let manifest = package.join("Cargo.toml");
    let Some(own) = read_manifest(&manifest) else {
        return Ok(());
    };
    if let Some(edition) = edition(&own, package)
        && !["2018", "2021", "2024"].contains(&edition.as_str())
    {
        let found = edition;
        return Err(SetupError::UnsupportedEdition { manifest, found });
    }
    let bins = own.get("bin").and_then(Value::as_array);
    let targets = own.get("lib").into_iter().chain(bins.into_iter().flatten());
    let named = targets.filter_map(|target| target.get("path")?.as_str());
    let mains: Vec<PathBuf> = (["src/lib.rs", "src/main.rs"].into_iter().chain(named))
        .map(|main| package.join(main))
        .collect();
    if modules::is_only_for_tests(file, &mains) {
        let shown = file.strip_prefix(package).unwrap_or(file);
        return Err(SetupError::OnlyForTests(shown.display().to_string()));
    }
    Ok(())
}

fn read_manifest(file: &Path) -> Option<Table> {
    std::fs::read_to_string(file).ok()?.parse().ok()
}

/// `None` when only cargo can tell.
fn edition(manifest: &Table, package: &Path) -> Option<String> {
    let of = |package: &Value| match package.get("edition") {
        // As cargo has it.
        None => Some("2015".to_string()),
        Some(edition) => edition.as_str().map(str::to_string),
    };
    let own = manifest.get("package")?;
    if own.get("edition").is_none_or(Value::is_str) {
        return of(own);
    }
    let top = cargo::workspace_around(package, Path::new("/"))?;
    let top = read_manifest(&top.join("Cargo.toml"))?;
    of(top.get("workspace")?.get("package")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_audit_refuses_is_known_without_cargo() {
        let tmp = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let file = tmp.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write("Cargo.toml", "[workspace.package]\nedition = \"2015\"\n");
        write("a/src/lib.rs", "#[cfg(test)]\nmod testing;\nmod code;\n");
        write("a/src/testing.rs", "");
        write("a/src/code.rs", "");
        let check = |more: &str, file: &str| {
            write("a/Cargo.toml", &format!("[package]\nname = \"a\"\n{more}"));
            let package = tmp.path().join("a");
            let checked = check_unasked(&package.join(file), &package);
            checked.map_err(|error| error.to_string())
        };
        let new = "edition = \"2021\"\n";
        assert_eq!(check(new, "src/code.rs"), Ok(()));
        assert!(check(new, "src/testing.rs").is_err());
        // It is a program too.
        let bin = format!("{new}[[bin]]\nname = \"b\"\npath = \"src/testing.rs\"\n");
        assert_eq!(check(&bin, "src/testing.rs"), Ok(()));
        for old in ["", "edition = \"2015\"\n", "edition.workspace = true\n"] {
            let said = check(old, "src/code.rs").unwrap_err();
            assert!(said.contains("2015"), "{old}: {said}");
        }
    }
}
