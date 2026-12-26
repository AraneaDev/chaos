//! Checks the choice of test files against what Python really does: each test file of a
//! project runs on its own under real pytest, and the audited file counts as loaded when it
//! is in `sys.modules` afterwards. Every test file that loads it must be in a ring.
//!
//! The same for PHP and PHPUnit, with the files that PHP says it has loaded.

mod common;

use chaos::config::Settings;
use chaos::php;
use chaos::php::runner::find_runner;
use chaos::project::{Project, SetupError};
use chaos::python::select::select_tests;
use chaos::select::Selection;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct Case {
    name: &'static str,
    /// Where pytest runs from, relative to the repository.
    root: &'static str,
    files: &'static [(&'static str, &'static str)],
    /// Files to audit, relative to the repository.
    audited: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        name: "flat",
        root: "",
        files: &[
            (
                "calc.py",
                "import util\n\ndef add(a, b):\n    return util.same(a) + b\n",
            ),
            ("util.py", "def same(x):\n    return x\n"),
            (
                "tests/test_calc.py",
                "import calc\n\ndef test_add():\n    assert calc.add(1, 2) == 3\n",
            ),
            (
                "tests/test_util.py",
                "from util import same\n\ndef test_same():\n    assert same(1) == 1\n",
            ),
            (
                "tests/test_other.py",
                "import os\n\ndef test_os():\n    assert os.sep\n",
            ),
        ],
        audited: &["calc.py", "util.py"],
    },
    Case {
        name: "src layout",
        root: "",
        files: &[
            (
                "pyproject.toml",
                "[project]\nname = 'shop'\nversion = '1'\n[project.scripts]\nshopctl = 'shop.cli:main'\n[tool.pytest.ini_options]\npythonpath = ['src']\n",
            ),
            ("src/shop/__init__.py", "from .cart import Cart\n"),
            ("src/shop/cart.py", "class Cart:\n    pass\n"),
            ("src/shop/pricing.py", "def tax(x):\n    return x\n"),
            ("src/shop/cli.py", "def main():\n    return 0\n"),
            (
                "tests/test_cart.py",
                "from shop.cart import Cart\n\ndef test_c():\n    assert Cart\n",
            ),
            (
                "tests/test_pkg.py",
                "from shop import Cart\n\ndef test_c():\n    assert Cart\n",
            ),
            (
                "tests/test_pricing.py",
                "from unittest.mock import patch\n\ndef test_p():\n    with patch('shop.pricing.tax') as t:\n        t.return_value = 1\n",
            ),
            (
                "tests/test_star.py",
                "from shop.pricing import *\n\ndef test_s():\n    assert tax(1) == 1\n",
            ),
            (
                "tests/test_plain.py",
                "def test_plain():\n    assert True\n",
            ),
        ],
        audited: &[
            "src/shop/cart.py",
            "src/shop/pricing.py",
            "src/shop/__init__.py",
        ],
    },
    Case {
        name: "tests in packages",
        root: "",
        files: &[
            ("shop/__init__.py", ""),
            ("shop/cart.py", "def total():\n    return 1\n"),
            ("shop/tax.py", "def rate():\n    return 2\n"),
            ("tests/__init__.py", ""),
            (
                "tests/helpers.py",
                "from shop.cart import total\n\ndef make():\n    return total()\n",
            ),
            ("tests/unit/__init__.py", ""),
            (
                "tests/unit/test_a.py",
                "from ..helpers import make\n\ndef test_a():\n    assert make() == 1\n",
            ),
            (
                "tests/unit/test_b.py",
                "from shop import tax\n\ndef test_b():\n    assert tax.rate() == 2\n",
            ),
            ("tests/unit/test_c.py", "def test_c():\n    assert True\n"),
        ],
        audited: &["shop/cart.py", "shop/tax.py", "tests/helpers.py"],
    },
    Case {
        name: "nested tests with helpers",
        root: "",
        files: &[
            ("app/__init__.py", ""),
            ("app/core.py", "def run():\n    return 1\n"),
            ("tests/conftest.py", "import sys, os\n"),
            (
                "tests/helpers.py",
                "from app.core import run\n\ndef go():\n    return run()\n",
            ),
            (
                "tests/unit/test_x.py",
                "import helpers\n\ndef test_x():\n    assert helpers.go() == 1\n",
            ),
            ("tests/tools/util2.py", "VALUE = 1\n"),
            (
                "tests/integration/test_y.py",
                "import os, sys\nsys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'tools'))\nimport util2\n\ndef test_y():\n    assert util2.VALUE\n",
            ),
            (
                "tests/integration/test_z.py",
                "def test_z():\n    assert True\n",
            ),
        ],
        audited: &["app/core.py", "tests/helpers.py", "tests/tools/util2.py"],
    },
    Case {
        name: "monorepo, root below the copy",
        root: "service",
        files: &[
            ("pytest.ini", "[pytest]\npythonpath = service libs\n"),
            ("conftest.py", "import shared\n"),
            ("libs/shared.py", "import app\n"),
            (
                "service/pyproject.toml",
                "[project]\nname = 'service'\nversion = '1'\n",
            ),
            ("service/app.py", "def run():\n    return 1\n"),
            ("service/other.py", "X = 1\n"),
            (
                "service/tests/test_app.py",
                "import app\n\ndef test_a():\n    assert app.run() == 1\n",
            ),
            (
                "service/tests/test_plain.py",
                "def test_p():\n    assert True\n",
            ),
        ],
        audited: &["service/app.py", "service/other.py", "libs/shared.py"],
    },
    Case {
        name: "plugins",
        root: "",
        files: &[
            ("pytest.ini", "[pytest]\naddopts = -p myplug\n"),
            ("myplug.py", "import shop.cart\n"),
            ("shop/__init__.py", ""),
            ("shop/cart.py", "X = 1\n"),
            ("shop/db.py", "Y = 1\n"),
            ("plugs/__init__.py", ""),
            ("plugs/dbplug.py", "import shop.db\n"),
            ("tests/conftest.py", "pytest_plugins = ['plugs.dbplug']\n"),
            ("tests/test_a.py", "def test_a():\n    assert True\n"),
            ("other/test_b.py", "def test_b():\n    assert True\n"),
        ],
        audited: &["shop/cart.py", "shop/db.py"],
    },
    Case {
        name: "strings and runtime imports",
        root: "",
        files: &[
            ("shop/__init__.py", ""),
            ("shop/cart.py", "def now():\n    return 1\n"),
            ("shop/lazy.py", "Z = 1\n"),
            ("shop/__main__.py", "print('main')\n"),
            ("scripts/run.py", "print('run')\n"),
            (
                "tests/test_patch.py",
                "from unittest.mock import patch\nimport shop.cart\n\ndef test_p():\n    with patch('shop.cart.now', return_value=2):\n        assert shop.cart.now() == 2\n",
            ),
            (
                "tests/test_lazy.py",
                "import importlib\n\ndef test_l():\n    assert importlib.import_module('shop.lazy').Z\n",
            ),
            (
                "tests/test_skip.py",
                "import pytest\n\ndef test_s():\n    pytest.importorskip('shop.cart')\n",
            ),
            (
                "tests/test_sub.py",
                "import subprocess, sys\n\ndef test_s():\n    subprocess.run([sys.executable, '-m', 'shop'], check=True, capture_output=True)\n    subprocess.run([sys.executable, 'scripts/run.py'], check=True, capture_output=True)\n",
            ),
            ("tests/test_plain.py", "def test_p():\n    assert True\n"),
        ],
        audited: &[
            "shop/cart.py",
            "shop/lazy.py",
            "shop/__main__.py",
            "scripts/run.py",
        ],
    },
    Case {
        name: "star imports and namespace folders",
        root: "",
        files: &[
            (
                "lib/shop/__init__.py",
                "from . import cart\n__all__ = cart.__all__ + ['extra']\nextra = 1\n",
            ),
            (
                "lib/shop/cart.py",
                "__all__ = ['total']\n\ndef total():\n    return 1\n",
            ),
            ("lib/shop/other.py", "O = 1\n"),
            ("ns/pkg/mod.py", "M = 1\n"),
            ("pytest.ini", "[pytest]\npythonpath = lib .\n"),
            (
                "tests/test_star.py",
                "from shop import *\n\ndef test_s():\n    assert extra\n",
            ),
            (
                "tests/test_ns.py",
                "from ns.pkg import mod\n\ndef test_n():\n    assert mod.M\n",
            ),
            ("tests/test_plain.py", "def test_p():\n    assert True\n"),
        ],
        audited: &["lib/shop/cart.py", "lib/shop/other.py", "ns/pkg/mod.py"],
    },
    Case {
        name: "init audited, tests in its package",
        root: "",
        files: &[
            ("shop/__init__.py", "X = 1\n"),
            ("shop/cart.py", "Y = 1\n"),
            ("shop/tests/__init__.py", ""),
            ("shop/tests/test_in.py", "def test_i():\n    assert True\n"),
            (
                "tests/test_out.py",
                "import shop\n\ndef test_o():\n    assert shop.X\n",
            ),
            ("tests/test_other.py", "def test_p():\n    assert True\n"),
        ],
        audited: &["shop/__init__.py", "shop/cart.py"],
    },
    Case {
        name: "folder named like the package",
        root: "",
        files: &[
            ("shop/src/shop/__init__.py", ""),
            ("shop/src/shop/cart.py", "Y = 1\n"),
            (
                "shop/tests/conftest.py",
                "import os, sys\nsys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', 'src'))\n",
            ),
            (
                "shop/tests/test_a.py",
                "from shop import cart\n\ndef test_a():\n    assert cart.Y\n",
            ),
            ("shop/tests/test_b.py", "def test_b():\n    assert True\n"),
        ],
        audited: &["shop/src/shop/cart.py"],
    },
    Case {
        name: "computed module names",
        root: "",
        files: &[
            ("shop/__init__.py", ""),
            (
                "shop/h/__init__.py",
                "import importlib, pkgutil\nfor m in pkgutil.iter_modules(__path__):\n    importlib.import_module(f\"{__name__}.{m.name}\")\n",
            ),
            ("shop/h/a.py", "A = 1\n"),
            ("shop/h/b.py", "B = 1\n"),
            (
                "shop/reg.py",
                "import importlib\nfor name in ['x', 'y']:\n    importlib.import_module(f\"shop.plug.{name}\")\n",
            ),
            ("shop/plug/__init__.py", ""),
            ("shop/plug/x.py", "X = 1\n"),
            ("shop/plug/y.py", "Y = 1\n"),
            (
                "tests/test_h.py",
                "import shop.h\n\ndef test_h():\n    assert True\n",
            ),
            (
                "tests/test_reg.py",
                "import shop.reg\n\ndef test_r():\n    assert True\n",
            ),
            ("tests/test_plain.py", "def test_p():\n    assert True\n"),
        ],
        audited: &["shop/h/a.py", "shop/plug/x.py"],
    },
    Case {
        name: "code in strings",
        root: "",
        files: &[
            ("shop/__init__.py", ""),
            ("shop/cart.py", "Y = 1\n"),
            (
                "tests/test_exec.py",
                "def test_e():\n    exec(\"import shop.cart\")\n",
            ),
            (
                "tests/test_c.py",
                "import subprocess, sys\n\ndef test_c():\n    subprocess.run([sys.executable, '-c', 'import shop.cart'], check=True)\n",
            ),
            (
                "tests/test_indented.py",
                "import subprocess, sys, textwrap\n\ndef test_i():\n    code = textwrap.dedent(\"\"\"\n        import shop.cart\n\n        if True:\n            print(shop.cart.Y)\n    \"\"\")\n    subprocess.run([sys.executable, '-c', code], check=True)\n",
            ),
            ("tests/test_plain.py", "def test_p():\n    assert True\n"),
        ],
        audited: &["shop/cart.py"],
    },
];

fn write_case(case: &Case) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    for (name, text) in case.files {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    (dir, repo)
}

fn test_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("test_") && n.ends_with(".py"))
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Runs one test file on its own, from `root`, and says for each file of `audited` whether
/// it was loaded.
fn loads_for_real(root: &Path, test: &Path, audited: &[PathBuf]) -> Vec<bool> {
    let script = "import os, sys, pytest\n\
        pytest.main(['-p', 'no:cacheprovider', '-q', sys.argv[1]])\n\
        loaded = {os.path.realpath(getattr(m, '__file__', None) or '') for m in list(sys.modules.values())}\n\
        print('LOADED', ' '.join('1' if os.path.realpath(a) in loaded else '0' for a in sys.argv[2:]))\n";
    let output = Command::new(common::python())
        .args(["-c", script])
        .arg(test)
        .args(audited)
        .current_dir(root)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("LOADED "))
        .unwrap_or_else(|| {
            panic!(
                "pytest did not run for {}: {}{}",
                test.display(),
                stdout,
                String::from_utf8_lossy(&output.stderr)
            )
        });
    line.split(' ').map(|flag| flag == "1").collect()
}

#[test]
fn every_test_file_that_really_loads_the_file_is_in_a_ring() {
    let mut table = String::from(
        "| project | audited file | tests | really load it | in the rings | fallback |\n|---|---|---|---|---|---|\n",
    );
    let mut problems = Vec::new();
    let projects: Vec<(TempDir, PathBuf)> = CASES.iter().map(write_case).collect();
    for (case, (_dir, repo)) in CASES.iter().zip(&projects) {
        let root = repo.join(case.root);
        let audited: Vec<PathBuf> = case.audited.iter().map(|a| repo.join(a)).collect();
        let tests = test_files(&root);
        // One pytest process per test file, side by side.
        let real: Vec<Vec<bool>> = std::thread::scope(|scope| {
            let handles: Vec<_> = tests
                .iter()
                .map(|test| {
                    let (root, audited) = (&root, &audited);
                    scope.spawn(move || loads_for_real(root, test, audited))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (n, name) in case.audited.iter().enumerate() {
            let project = Project {
                copy_root: repo.clone(),
                root: root.clone(),
                file: repo.join(name),
                python: common::python(),
                python_version: (3, 14),
                pytest_version: (9, 2),
                plugins: Vec::new(),
                notes: vec![],
            };
            let selection = select_tests(&project, &Settings::default()).unwrap();
            let chosen: Vec<&PathBuf> = selection.rings.iter().flatten().collect();
            let loading: Vec<&PathBuf> = tests
                .iter()
                .zip(&real)
                .filter(|(_, flags)| flags[n])
                .map(|(t, _)| t)
                .collect();
            let missed: Vec<String> = loading
                .iter()
                .filter(|t| !chosen.contains(t))
                .map(|t| t.strip_prefix(repo).unwrap().display().to_string())
                .collect();
            table.push_str(&format!(
                "| {} | `{}` | {} | {} | {} | {} |\n",
                case.name,
                name,
                tests.len(),
                loading.len(),
                chosen.len(),
                selection.fallback
            ));
            if !missed.is_empty() {
                problems.push(format!(
                    "{} / {}: missed {}",
                    case.name,
                    name,
                    missed.join(", ")
                ));
            }
        }
    }
    println!("{table}");
    assert!(problems.is_empty(), "{problems:#?}");
}

// PHP.

struct PhpProject {
    repo: PathBuf,
    _dir: TempDir,
}

impl PhpProject {
    fn new(files: &[(&str, &str)]) -> PhpProject {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap().join("repo");
        common::php::write(&repo, files);
        PhpProject { repo, _dir: dir }
    }

    fn select(&self, audited: &str, settings: &Settings) -> Result<Selection, SetupError> {
        let project = common::php::open(&self.repo.join(audited), &self.repo, settings);
        let runner = find_runner(&project, settings).unwrap();
        php::select::select_tests(&project, settings, &runner)
    }

    fn short(&self, files: &[PathBuf]) -> Vec<String> {
        let short = |file: &PathBuf| file.strip_prefix(&self.repo).unwrap().display().to_string();
        files.iter().map(short).collect()
    }

    /// In the project itself, which these tests do not change.
    fn phpunit(&self, arguments: &[&str]) -> String {
        let output = Command::new("php")
            .args(["-d", "auto_prepend_file="])
            .arg("vendor/phpunit/phpunit/phpunit")
            .arg("--do-not-cache-result")
            .args(arguments)
            .current_dir(&self.repo)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    }
}

/// A class with one test.
fn php_test(name: &str, body: &str) -> String {
    format!(
        "<?php\nnamespace Tests;\nuse PHPUnit\\Framework\\TestCase;\n\
         class {name} extends TestCase {{ {body} \
         public function testIt(): void {{ {} self::assertTrue(true); }} }}\n",
        if body.contains("function make") {
            "$this->make();"
        } else {
            ""
        }
    )
}

#[test]
fn every_php_test_file_that_loads_the_audited_file_is_chosen() {
    let make = |code: &str| format!("private function make(): void {{ {code} }}");
    let tests = [
        ("DirectTest", make("new \\App\\Price();")),
        ("CartTest", make("(new \\App\\Cart())->price();")),
        (
            "HelperTest",
            "use \\Tests\\MakesPrices;".to_string() + &make("$this->price();"),
        ),
        (
            "PathTest",
            make("require_once dirname(__DIR__) . '/src/Price.php';"),
        ),
        ("NameTest", make("$name = 'App\\\\Price'; new $name();")),
        ("StaticTest", make("\\App\\Shop::open();")),
        ("OtherTest", String::new()),
        (
            "HiddenTest",
            make("$name = 'App\\\\Pri' . 'ce'; new $name();"),
        ),
    ];
    let tests: Vec<(String, String)> = (tests.iter())
        .map(|(name, body)| (format!("tests/{name}.php"), php_test(name, body)))
        .collect();
    let config = common::php::config("", "");
    let mut files = vec![
        ("phpunit.xml", &*config),
        ("bootstrap.php", common::php::BOOTSTRAP),
        ("src/Price.php", "<?php\nnamespace App;\nclass Price {}\n"),
        (
            "src/Cart.php",
            "<?php\nnamespace App;\nclass Cart { function price(): Price { return new Price(); } }\n",
        ),
        (
            "src/Shop.php",
            "<?php\nnamespace App;\nclass Shop { static function open(): void { (new Cart())->price(); } }\n",
        ),
        (
            "tests/MakesPrices.php",
            "<?php\nnamespace Tests;\ntrait MakesPrices { function price() { return new \\App\\Price(); } }\n",
        ),
        // Runs with each test file, and tells whether it has loaded the audited one.
        (
            "tell.php",
            "<?php register_shutdown_function(static function () { echo \"\\nLOADED \", \
             (int) in_array(__DIR__ . '/src/Price.php', get_included_files(), true), \"\\n\"; });",
        ),
    ];
    files.extend(tests.iter().map(|(name, text)| (&**name, &**text)));
    let project = PhpProject::new(&files);
    let selection = project
        .select("src/Price.php", &Settings::default())
        .unwrap();
    let chosen: BTreeSet<String> = (selection.rings.iter())
        .flat_map(|ring| project.short(ring))
        .collect();
    let rest = project.short(&selection.rest);

    let mut loading = BTreeSet::new();
    // The bootstrap file of the config is the one that finds classes.
    let both = format!(
        "{}\nrequire __DIR__ . '/tell.php';\n",
        common::php::BOOTSTRAP
    );
    fs::write(project.repo.join("bootstrap.php"), both).unwrap();
    for (name, _) in &tests {
        let said = project.phpunit(&[name]);
        assert!(said.contains("OK (1 test"), "{name}: {said}");
        if said.contains("LOADED 1") {
            loading.insert(name.clone());
        }
    }
    // No text of the program has that name, so nothing says that it is needed.
    assert!(loading.remove("tests/HiddenTest.php"));
    assert_eq!(chosen, loading);
    assert_eq!(rest, ["tests/HiddenTest.php", "tests/OtherTest.php"]);
    assert!(!selection.fallback && !selection.fixed);
    let first = ["DirectTest", "NameTest", "PathTest"].map(|name| format!("tests/{name}.php"));
    assert_eq!(project.short(&selection.rings[0]), first);
}

/// Files with tests in several folders, of which each config takes others.
const SUITES: [(&str, &str); 7] = [
    ("tests/unit/ATest.php", "ATest"),
    ("tests/unit/deep/BTest.php", "BTest"),
    ("tests/unit/SkipTest.php", "SkipTest"),
    ("tests/slow/SlowTest.php", "SlowTest"),
    ("tests/odd/check_one.php", "check_one"),
    ("tests/odd/Two.spec.php", "Two"),
    ("more/OneTest.php", "OneTest"),
];

#[test]
fn the_php_test_files_are_those_that_phpunit_takes() {
    let tests: Vec<_> = SUITES
        .map(|(file, class)| (file, php_test(class, "")))
        .into();
    let mut files = vec![("src/a.php", "<?php\nfunction a() { return 1; }\n")];
    files.extend(tests.iter().map(|(file, text)| (*file, &**text)));
    let project = PhpProject::new(&files);
    let configs = [
        (
            "",
            "<testsuite name=\"a\"><directory>tests</directory></testsuite>",
        ),
        (
            "",
            "<testsuite name=\"a\"><directory>tests/unit</directory><exclude>tests/unit/SkipTest.php</exclude></testsuite>\
             <testsuite name=\"b\"><directory>./tests/slow</directory><file>more/OneTest.php</file></testsuite>",
        ),
        (
            "defaultTestSuite=\"b,c\"",
            "<testsuite name=\"a\"><directory>tests</directory></testsuite>\
             <testsuite name=\"b\"><directory suffix=\".php\" prefix=\"check_\">tests/odd</directory></testsuite>\
             <testsuite name=\"c\"><directory suffix=\".spec.php\">tests/odd</directory></testsuite>",
        ),
        (
            "",
            "<testsuite name=\"a\"><directory>tests/*/deep</directory>\
             <directory phpVersion=\"99.0\">tests/slow</directory>\
             <directory phpVersion=\"8.0\" phpVersionOperator=\">=\">more</directory></testsuite>",
        ),
        (
            "",
            "<testsuite name=\"a\"><directory>tests</directory><exclude>tests/unit</exclude></testsuite>\
             <testsuite name=\"b\"><directory>tests/slow</directory></testsuite>",
        ),
        // PHPUnit does not resolve the path of a file.
        (
            "",
            "<testsuite name=\"a\"><directory>more/../tests/slow</directory>\
             <file>tests/../more/OneTest.php</file></testsuite>",
        ),
    ];
    for (attributes, suites) in configs {
        // A folder of its own for the config makes its paths something else than those of the root.
        let config = format!("<phpunit {attributes}><testsuites>{suites}</testsuites></phpunit>");
        fs::write(project.repo.join("phpunit.xml"), config).unwrap();
        let listed = project.phpunit(&["--list-test-files"]);
        let listed: BTreeSet<String> = (listed.lines())
            .filter_map(|line| line.trim().strip_prefix("- "))
            .map(|file| project.short(&[fs::canonicalize(file).unwrap()]).remove(0))
            .collect();
        let selection = project.select("src/a.php", &Settings::default()).unwrap();
        assert!(selection.fallback);
        let chosen: BTreeSet<String> = project.short(&selection.rings[0]).into_iter().collect();
        assert!(
            !listed.is_empty() && chosen == listed,
            "{suites}\n{chosen:?}\n{listed:?}"
        );
    }

    // Without a config these are the names that PHPUnit takes in a folder that it is given.
    fs::remove_file(project.repo.join("phpunit.xml")).unwrap();
    let selection = project.select("src/a.php", &Settings::default()).unwrap();
    let chosen = project.short(&selection.rings[0]);
    let usual = [
        "more/OneTest.php",
        "tests/slow/SlowTest.php",
        "tests/unit/ATest.php",
        "tests/unit/SkipTest.php",
        "tests/unit/deep/BTest.php",
    ];
    assert_eq!(chosen, usual);
}

/// One outside of the project, which a link leads to as well, one that `exclude` leaves out of the copy, and none at all.
#[test]
fn php_test_files_that_cannot_be_used_are_named() {
    let test = php_test("ATest", "");
    let project = PhpProject::new(&[
        ("src/a.php", "<?php\nfunction a() { return 1; }\n"),
        ("tests/ATest.php", &test),
        ("old/OldTest.php", &php_test("OldTest", "")),
    ]);
    let away = tempfile::tempdir().unwrap();
    let away = away.path().canonicalize().unwrap().join("AwayTest.php");
    fs::write(&away, php_test("AwayTest", "")).unwrap();
    std::os::unix::fs::symlink(&away, project.repo.join("tests/LinkTest.php")).unwrap();
    let config = format!(
        "<phpunit><testsuites><testsuite name=\"a\"><directory>tests</directory>\
         <directory>old</directory><file>{}</file><file>gone/../GoneTest.php</file>\
         </testsuite></testsuites></phpunit>",
        away.display()
    );
    fs::write(project.repo.join("phpunit.xml"), config).unwrap();
    let settings = Settings {
        exclude: vec!["old".into()],
        ..Settings::default()
    };
    let selection = project.select("src/a.php", &settings).unwrap();
    assert_eq!(project.short(&selection.rings[0]), ["tests/ATest.php"]);
    let expected: BTreeSet<PathBuf> = [
        away,
        project.repo.join("gone/../GoneTest.php"),
        project.repo.join("old/OldTest.php"),
    ]
    .into();
    assert_eq!(BTreeSet::from_iter(selection.unusable), expected);
}

#[test]
fn the_setting_tests_names_php_test_files() {
    let tests: Vec<_> = SUITES
        .map(|(file, class)| (file, php_test(class, "")))
        .into();
    let mut files = vec![("src/a.php", "<?php\nfunction a() { return 1; }\n")];
    files.extend(tests.iter().map(|(file, text)| (*file, &**text)));
    let project = PhpProject::new(&files);
    let select = |entries: &[&str]| {
        let settings = Settings {
            tests: Some(entries.iter().map(|entry| entry.to_string()).collect()),
            ..Settings::default()
        };
        project.select("src/a.php", &settings)
    };
    let selection = select(&["more", "tests/odd/check_one.php", "tests/*/A*"]).unwrap();
    assert!(selection.fixed && selection.rest.is_empty());
    let expected = [
        "more/OneTest.php",
        "tests/odd/check_one.php",
        "tests/unit/ATest.php",
    ];
    assert_eq!(project.short(&selection.rings[0]), expected);
    let error = select(&["nowhere"]).unwrap_err().to_string();
    assert!(error.contains("`nowhere` matches nothing"), "{error}");
}

#[test]
fn a_php_project_without_tests_or_with_a_wrong_config_is_an_error() {
    let project = PhpProject::new(&[("src/a.php", "<?php\nfunction a() { return 1; }\n")]);
    let error = || {
        let error = project.select("src/a.php", &Settings::default());
        error.unwrap_err().to_string()
    };
    assert!(error().contains("no config for PHPUnit"), "{}", error());
    assert!(!error().contains("exclude"), "{}", error());
    let settings = Settings {
        exclude: vec!["tests".into(), "old".into()],
        ..Settings::default()
    };
    let said = project.select("src/a.php", &settings).unwrap_err();
    let said = said.to_string();
    assert!(
        said.contains("`exclude` in chaos.toml") && said.contains("tests, old"),
        "{said}"
    );
    fs::create_dir(project.repo.join("tests")).unwrap();
    let config = |text: &str| fs::write(project.repo.join("phpunit.xml"), text).unwrap();
    config(
        "<phpunit><testsuites><testsuite name=\"a\"><directory>tests</directory></testsuite></testsuites></phpunit>",
    );
    let said = error();
    assert!(
        said.contains("phpunit.xml") && said.contains("have none"),
        "{said}"
    );
    config("<phpunit><testsuites>");
    let said = error();
    assert!(
        said.contains("Cannot find out which tests PHPUnit runs with"),
        "{said}"
    );
    assert!(
        said.contains("phpunit.xml") && !said.contains("Stack trace"),
        "{said}"
    );
}
