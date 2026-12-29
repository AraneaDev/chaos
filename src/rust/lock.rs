//! Whether `Cargo.lock` says which version every package from elsewhere has. What it does not say,
//! cargo chooses at each build from what is on the machine, so the next build can have another one.

use super::cargo::Workspace;
use crate::sandbox::Sandbox;
use std::collections::BTreeSet;
use std::path::Path;
use toml::Table;

/// A package in `Cargo.lock`: its name, its version and where it is from.
type Locked = [Option<String>; 3];

/// What the copy had before the build, which writes the rest in it, or after it.
pub(crate) struct Lock {
    from_elsewhere: BTreeSet<Locked>,
    /// The names of the packages of the project itself.
    pub own: BTreeSet<String>,
}

impl Lock {
    pub fn of_copy(sandbox: &Sandbox, workspace: &Workspace) -> Lock {
        let file = sandbox.path_of(&workspace.root.join("Cargo.lock"));
        Lock::of(&std::fs::read_to_string(file).unwrap_or_default())
    }

    fn of(lock: &str) -> Lock {
        let (from_elsewhere, own): (BTreeSet<Locked>, BTreeSet<Locked>) =
            packages(lock).into_iter().partition(is_from_elsewhere);
        Lock {
            from_elsewhere,
            own: own.into_iter().filter_map(|[name, ..]| name).collect(),
        }
    }

    /// Why another audit of the same files can have other packages, as the end of a sentence.
    /// `self` is from before the build and `after` from after it.
    pub fn is_incomplete(&self, after: &Lock) -> Option<String> {
        let mut added = after.from_elsewhere.difference(&self.from_elsewhere);
        let added = added.next()?;
        let name = added[0].as_deref().unwrap_or("a package");
        Some(format!(
            "Cargo.lock does not say which version of {name} is used, so the next build can have \
             another one"
        ))
    }
}

/// Whether the file is there and has only packages of the project itself. Then it is as if it was not
/// there: cargo writes the same one.
pub(crate) fn names_nothing_from_elsewhere(file: &Path) -> bool {
    let lock = std::fs::read_to_string(file).ok();
    lock.is_some_and(|lock| {
        lock.parse::<Table>().is_ok() && !packages(&lock).iter().any(is_from_elsewhere)
    })
}

/// Those of the project itself have no source, and their code is in the copy.
fn is_from_elsewhere([.., source]: &Locked) -> bool {
    source.is_some()
}

fn packages(lock: &str) -> BTreeSet<Locked> {
    let table: Table = lock.parse().unwrap_or_default();
    let packages = table.get("package").and_then(|all| all.as_array());
    let packages = packages.into_iter().flatten();
    let text = |package: &toml::Value, key: &str| Some(package.get(key)?.as_str()?.to_string());
    let packages =
        packages.map(|package| ["name", "version", "source"].map(|key| text(package, key)));
    packages.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_package_from_elsewhere_that_is_new_makes_it_incomplete() {
        let own = "version = 4\n[[package]]\nname = \"own\"\nversion = \"0.1.0\"\n";
        let dep = |version: &str| {
            format!(
                "[[package]]\nname = \"dep\"\nversion = \"{version}\"\nsource = \"registry+x\"\n"
            )
        };
        let lock = Lock::of;
        let full = format!("{own}{}", dep("1.0.0"));
        assert_eq!(lock(&full).own, BTreeSet::from(["own".to_string()]));
        let why = |before: &str, after: &str| lock(before).is_incomplete(&lock(after));
        assert_eq!(why("", own), None);
        assert_eq!(why(&full, &full), None);
        // One that is not needed any more goes, and nothing else changes by that.
        assert_eq!(why(&full, own), None);
        for before in ["", own, &format!("{own}{}", dep("1.0.1"))] {
            let said = why(before, &full).unwrap();
            assert!(said.contains("which version of dep is used"), "{said}");
        }
    }
}
