//! Checks the choice of test files against what Python really does: each test file of a
//! project runs on its own under real pytest, and the audited file counts as loaded when it
//! is in `sys.modules` afterwards. Every test file that loads it must be in a ring.

mod common;

use chaos::config::Settings;
use chaos::project::Project;
use chaos::python::select::select_tests;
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

/// Runs one test file on its own, from `root`, and says whether `audited` was loaded.
fn loads_for_real(root: &Path, test: &Path, audited: &Path) -> bool {
    let script = "import os, sys, pytest\n\
        pytest.main(['-p', 'no:cacheprovider', '-q', sys.argv[1]])\n\
        target = os.path.realpath(sys.argv[2])\n\
        loaded = any(os.path.realpath(getattr(m, '__file__', None) or '') == target for m in list(sys.modules.values()))\n\
        print('LOADED' if loaded else 'NOT')\n";
    let output = Command::new(common::python())
        .args(["-c", script])
        .arg(test)
        .arg(audited)
        .current_dir(root)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("LOADED") || stdout.contains("NOT"),
        "pytest did not run for {}: {}{}",
        test.display(),
        stdout,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.lines().last() == Some("LOADED")
}

#[test]
fn every_test_file_that_really_loads_the_file_is_in_a_ring() {
    let mut table = String::from(
        "| project | audited file | tests | really load it | in the rings | fallback |\n|---|---|---|---|---|---|\n",
    );
    let mut problems = Vec::new();
    // One pytest process per test file and audited file, side by side.
    let jobs: Vec<(usize, &str)> = CASES
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.audited.iter().map(move |a| (i, *a)))
        .collect();
    let projects: Vec<(TempDir, PathBuf)> = CASES.iter().map(write_case).collect();
    let results: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .iter()
            .map(|&(i, audited)| {
                let case = &CASES[i];
                let repo = &projects[i].1;
                scope.spawn(move || {
                    let root = repo.join(case.root);
                    let project = Project {
                        copy_root: repo.clone(),
                        root: root.clone(),
                        file: repo.join(audited),
                        python: common::python(),
                        python_version: (3, 14),
                        pytest_version: (9, 2),
                        plugins: Vec::new(),
                    };
                    let selection = select_tests(&project, &Settings::default()).unwrap();
                    let chosen: Vec<&PathBuf> = selection.rings.iter().flatten().collect();
                    let tests = test_files(&root);
                    let real: Vec<&PathBuf> = tests
                        .iter()
                        .filter(|t| loads_for_real(&root, t, &repo.join(audited)))
                        .collect();
                    let missed: Vec<String> = real
                        .iter()
                        .filter(|t| !chosen.contains(t))
                        .map(|t| t.strip_prefix(repo).unwrap().display().to_string())
                        .collect();
                    format!(
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        case.name,
                        audited,
                        tests.len(),
                        real.len(),
                        chosen.len(),
                        selection.fallback,
                        missed.join(", ")
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for line in results {
        let cells: Vec<&str> = line.split('\t').collect();
        table.push_str(&format!(
            "| {} | `{}` | {} | {} | {} | {} |\n",
            cells[0], cells[1], cells[2], cells[3], cells[4], cells[5]
        ));
        if !cells[6].is_empty() {
            problems.push(format!("{} / {}: missed {}", cells[0], cells[1], cells[6]));
        }
    }
    println!("{table}");
    assert!(problems.is_empty(), "{problems:#?}");
}
