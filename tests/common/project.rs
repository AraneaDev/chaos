//! A small project with real tests, shared by the tests that run the `chaos` binary.

use super::python;
use assert_cmd::cargo::cargo_bin_cmd;
use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

pub const PRICE: &str = "\
def total(a, b):
    return a + b


def discount(amount):
    if amount > 100:
        return amount - 10
    return amount
";

pub const PRICE_TESTS: &str = "\
from price import discount, total


def test_total():
    assert total(1, 2) == 3


def test_discount():
    assert discount(200) == 190
    assert discount(50) == 50
";

pub const PRICE_TS: &str = "\
export function discount(amount: number) {
  if (amount > 100) {
    return amount - 10;
  }
  return amount;
}

export function twice(a: number) {
  return a * 2;
}
";

pub const PRICE_TS_TESTS: &str = "\
import { expect, test } from 'vitest';
import { discount } from './price';

test('discount', () => {
  expect(discount(200)).toBe(190);
  expect(discount(50)).toBe(50);
});
";

pub const PRICE_RS: &str = "\
pub struct Order {
    pub price: i32,
    pub amount: i32,
}

impl Order {
    pub fn total(&self) -> i32 {
        self.price * self.amount
    }
}

pub fn reduced(price: i32) -> i32 {
    if price > 100 { price - 10 } else { price }
}

pub fn unused(price: i32) -> bool {
    price == 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_is_right() {
        assert_eq!(Order { price: 3, amount: 2 }.total(), 6);
    }

    #[test]
    fn a_high_price_is_reduced() {
        assert_eq!(reduced(200), 190);
        assert_eq!(reduced(50), 50);
    }
}
";

pub struct Project {
    // Short on purpose: a socket path is limited to about 100 bytes on macOS.
    pub tmp: TempDir,
    pub repo: PathBuf,
}

impl Project {
    pub fn new() -> Project {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(base.join("cfg/chaos")).unwrap();
        fs::create_dir_all(base.join(".cache")).unwrap();
        fs::write(
            base.join("cfg/chaos/config.toml"),
            format!(
                "allowed_folders = [{:?}]\nallow_project_commands = true\n",
                base.display().to_string()
            ),
        )
        .unwrap();
        let project = Project { tmp, repo };
        project.write(
            "chaos.toml",
            // Less than the default, so that a test does not take as long when its audit hangs.
            &format!(
                "python = {:?}\ntime_limit = 300\n",
                python().display().to_string()
            ),
        );
        project.write(
            "pyproject.toml",
            "[tool.pytest.ini_options]\npythonpath = [\".\"]\naddopts = \"-p no:randomly\"\n",
        );
        project
    }

    /// The usual `price.py` with tests that miss the boundary at 100.
    pub fn priced() -> Project {
        let project = Project::new();
        project.write("price.py", PRICE);
        project.write("tests/test_price.py", PRICE_TESTS);
        project
    }

    /// `price.ts` with the same gap in its tests, and a function that no test calls. Runs with
    /// vitest 5.
    pub fn priced_typescript() -> Project {
        let project = Project::new();
        project.write("package.json", r#"{"type": "module"}"#);
        project.write("chaos.toml", "workers = 1\ntime_limit = 300\n");
        project.write("price.ts", PRICE_TS);
        project.write("price.test.ts", PRICE_TS_TESTS);
        super::link_vitest(5, &project.repo.join("node_modules"));
        project
    }

    /// A crate with the same gap in its tests, and a function that no test calls.
    pub fn priced_rust() -> Project {
        let project = Project::new();
        let manifest = "[package]\nname = \"price\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
        project.write("Cargo.toml", manifest);
        project.write("chaos.toml", "workers = 1\ntime_limit = 300\n");
        project.write("src/lib.rs", PRICE_RS);
        project
    }

    pub fn write(&self, rel: &str, text: &str) {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn base(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    pub fn sandboxes(&self) -> usize {
        let folder = self.base().join(".cache/chaos/sandboxes");
        let Ok(entries) = fs::read_dir(folder) else {
            return 0;
        };
        entries
            .filter(|e| e.as_ref().unwrap().path().is_dir())
            .count()
    }

    pub fn env(&self, cmd: &mut Command) {
        cmd.current_dir(&self.repo)
            .env("XDG_CONFIG_HOME", self.base().join("cfg"))
            .env("XDG_CACHE_HOME", self.base().join(".cache"))
            .env_remove("VIRTUAL_ENV");
    }

    pub fn chaos(&self, args: &[&str]) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("chaos");
        cmd.args(args)
            .current_dir(&self.repo)
            .env("XDG_CONFIG_HOME", self.base().join("cfg"))
            .env("XDG_CACHE_HOME", self.base().join(".cache"))
            .env_remove("VIRTUAL_ENV")
            .timeout(Duration::from_secs(600));
        cmd
    }

    /// A hash of every file and its place, to see that nothing was changed or added.
    pub fn fingerprint(&self) -> BTreeMap<PathBuf, u64> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, u64>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.insert(path.clone(), 0);
                    walk(&path, out);
                } else {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    fs::read(&path).unwrap().hash(&mut hasher);
                    out.insert(path, hasher.finish());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.repo, &mut out);
        out
    }
}
