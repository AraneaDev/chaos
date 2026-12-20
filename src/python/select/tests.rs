use super::*;
use std::fs;
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (name, text) in files {
        write(&root, name, text);
    }
    Fixture { _dir: dir, root }
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

impl Fixture {
    fn project(&self, file: &str) -> Project {
        Project {
            copy_root: self.root.clone(),
            root: self.root.clone(),
            file: self.root.join(file),
            python: PathBuf::from("python3"),
            python_version: (3, 14),
            pytest_version: (9, 2),
            plugins: Vec::new(),
            notes: vec![],
        }
    }

    /// The project as Chaos opens it when the settings file sits below the repository root.
    fn project_in(&self, root: &str, file: &str) -> Project {
        Project {
            root: self.root.join(root),
            ..self.project(file)
        }
    }

    fn selection(&self, file: &str) -> Selection {
        select_tests(&self.project(file), &Settings::default()).unwrap()
    }

    fn select(&self, file: &str) -> Vec<Vec<String>> {
        self.select_with(file, &Settings::default())
    }

    fn select_with(&self, file: &str, settings: &Settings) -> Vec<Vec<String>> {
        let selection = select_tests(&self.project(file), settings).unwrap();
        self.names(&selection)
    }

    fn names(&self, selection: &Selection) -> Vec<Vec<String>> {
        selection
            .rings
            .iter()
            .map(|ring| {
                ring.iter()
                    .map(|p| p.strip_prefix(&self.root).unwrap().display().to_string())
                    .collect()
            })
            .collect()
    }
}

fn rings(rings: &[&[&str]]) -> Vec<Vec<String>> {
    rings
        .iter()
        .map(|r| r.iter().map(|s| s.to_string()).collect())
        .collect()
}

const CART: (&str, &str) = ("shop/cart.py", "def total(): pass\n");

#[test]
fn direct_import_is_ring_zero() {
    let f = fixture(&[
        CART,
        ("shop/__init__.py", ""),
        ("tests/test_cart.py", "from shop.cart import total\n"),
        ("tests/test_other.py", "import os\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_cart.py"]]));
}

#[test]
fn import_through_another_file_is_ring_one() {
    let f = fixture(&[
        CART,
        ("shop/__init__.py", ""),
        ("shop/checkout.py", "import shop.cart\n"),
        ("tests/test_cart.py", "import shop.cart\n"),
        ("tests/test_checkout.py", "from shop import checkout\n"),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_cart.py"], &["tests/test_checkout.py"]])
    );
}

#[test]
fn a_file_belongs_to_its_closest_ring_only() {
    let f = fixture(&[
        CART,
        ("shop/checkout.py", "import shop.cart\n"),
        (
            "tests/test_both.py",
            "import shop.cart\nimport shop.checkout\n",
        ),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_both.py"]]));
}

#[test]
fn empty_rings_between_are_left_out() {
    // helper -> helper2 -> cart is distance 3 from cart, with nothing at distance 2.
    let f = fixture(&[
        CART,
        ("shop/a.py", "import shop.cart\n"),
        ("shop/b.py", "import shop.a\n"),
        ("tests/test_b.py", "import shop.b\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_b.py"]]));
}

#[test]
fn relative_imports() {
    let f = fixture(&[
        ("pkg/__init__.py", ""),
        ("pkg/util.py", "X = 1\n"),
        ("pkg/sub/__init__.py", ""),
        ("pkg/sub/a.py", "from .. import util\n"),
        ("pkg/sub/b.py", "from ..util import X\n"),
        ("pkg/sub/c.py", "from . import a\n"),
        ("tests/test_a.py", "import pkg.sub.a\n"),
        ("tests/test_b.py", "import pkg.sub.b\n"),
        ("tests/test_c.py", "import pkg.sub.c\n"),
    ]);
    assert_eq!(
        f.select("pkg/util.py"),
        rings(&[
            &["tests/test_a.py", "tests/test_b.py"],
            &["tests/test_c.py"]
        ])
    );
}

#[test]
fn indented_code_in_a_string_counts() {
    let f = fixture(&[
        CART,
        (
            "tests/test_a.py",
            "import textwrap\nC = textwrap.dedent('''\n    import shop.cart\n''')\n",
        ),
        (
            "tests/test_b.py",
            "C = '''\n\t\tif 1:\n\t\t\tfrom shop.cart import total\n\n  \n\t\tx = 1\n\t'''\n",
        ),
        // No indent in common, so this is not code that Python can run.
        (
            "tests/test_c.py",
            "C = '''\n\timport shop.cart\n    x = 1\n'''\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
}

#[test]
fn import_inside_a_function_counts() {
    let f = fixture(&[
        CART,
        (
            "tests/test_a.py",
            "def test_x():\n    from shop import cart\n",
        ),
        (
            "tests/test_b.py",
            "try:\n    import shop.cart\nexcept ImportError:\n    pass\n",
        ),
        (
            "tests/test_c.py",
            "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from shop.cart import total\n",
        ),
        (
            "tests/test_d.py",
            "import importlib\nm = importlib.import_module('shop.cart')\n",
        ),
        (
            "tests/test_e.py",
            "from importlib import import_module\nm = import_module('shop')\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&[
            "tests/test_a.py",
            "tests/test_b.py",
            "tests/test_c.py",
            "tests/test_d.py"
        ]])
    );
}

#[test]
fn patch_target_counts() {
    let f = fixture(&[
        CART,
        (
            "tests/test_a.py",
            "from unittest.mock import patch\n\ndef test_x():\n    with patch(\"shop.cart.now\"):\n        pass\n",
        ),
        ("tests/test_b.py", "NAME = 'shop is a word'\nX = 'shop'\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn strings_with_a_colon_and_after_dash_m() {
    let f = fixture(&[
        ("shop/__init__.py", ""),
        ("shop/cli.py", "def main(): pass\n"),
        ("tests/test_a.py", "ENTRY = 'shop.cli:main'\n"),
        (
            "tests/test_b.py",
            "import subprocess\nsubprocess.run(['python', '-m', 'shop.cli'])\n",
        ),
        ("tests/test_c.py", "ARGS = ['python', '-m', 'shop']\n"),
        ("tests/test_d.py", "ARGS = ['python', 'shop']\n"),
    ]);
    assert_eq!(
        f.select("shop/cli.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
    // A bare top-level name counts after -m, and not without it.
    assert_eq!(
        f.select("shop/__init__.py")[0],
        vec!["tests/test_a.py", "tests/test_b.py", "tests/test_c.py"]
    );
}

#[test]
fn script_names_count_as_imports_of_their_module() {
    let f = fixture(&[
        (
            "pyproject.toml",
            "[project]\nname = 'shop'\n[project.scripts]\nshopctl = 'shop.cli:main'\n",
        ),
        ("shop/__init__.py", ""),
        ("shop/cli.py", "def main(): pass\n"),
        (
            "tests/test_a.py",
            "import subprocess\nsubprocess.run(['shopctl', '--help'])\n",
        ),
        ("tests/test_b.py", "X = ['--help', 'shopctl']\n"),
    ]);
    assert_eq!(f.select("shop/cli.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn package_import_through_init() {
    let f = fixture(&[
        ("shop/__init__.py", "from .cart import Cart\n"),
        ("shop/cart.py", "class Cart: pass\n"),
        ("tests/test_a.py", "from shop import Cart\n"),
        ("tests/test_b.py", "from shop.cart import Cart\n"),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_b.py"], &["tests/test_a.py"]])
    );
    // Auditing the package file itself: every import below it counts.
    assert_eq!(
        f.select("shop/__init__.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
}

#[test]
fn from_import_follows_the_module_and_the_package() {
    let f = fixture(&[
        ("shop/__init__.py", ""),
        ("shop/cart.py", ""),
        ("tests/test_a.py", "from shop import cart\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
    assert_eq!(f.select("shop/__init__.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn namespace_packages_work() {
    let f = fixture(&[
        ("src/shop/cart.py", ""),
        ("tests/test_a.py", "from shop import cart\n"),
        ("tests/test_b.py", "import shop.cart\n"),
    ]);
    assert_eq!(
        f.select("src/shop/cart.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
}

#[test]
fn src_layout() {
    let f = fixture(&[
        ("src/shop/__init__.py", ""),
        ("src/shop/cart.py", ""),
        ("tests/test_cart.py", "from shop.cart import total\n"),
    ]);
    assert_eq!(
        f.select("src/shop/cart.py"),
        rings(&[&["tests/test_cart.py"]])
    );
}

#[test]
fn every_match_counts_when_a_name_fits_more_than_one_file() {
    let f = fixture(&[
        ("util.py", ""),
        ("src/util.py", ""),
        ("tests/test_a.py", "import util\n"),
    ]);
    assert_eq!(f.select("util.py"), rings(&[&["tests/test_a.py"]]));
    assert_eq!(f.select("src/util.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn a_name_is_looked_up_next_to_a_file_that_is_not_in_a_package() {
    let f = fixture(&[
        ("a/util.py", ""),
        ("a/tests/helper.py", "import util\n"),
        ("a/tests/test_a.py", "import helper\n"),
        ("a/tests/util.py", ""),
        ("b/tests/test_b.py", "import util\n"),
    ]);
    // `helper` is found next to test_a, and `util` next to helper: a/tests/util.py.
    // For test_b the name is found nowhere on its path, and every `util.py` fits.
    let selection = f.selection("a/tests/util.py");
    assert!(!selection.fallback);
    assert_eq!(
        f.names(&selection),
        rings(&[&["b/tests/test_b.py"], &["a/tests/test_a.py"]])
    );
}

#[test]
fn pythonpath_from_pytest_settings() {
    let f = fixture(&[
        ("lib/shop/__init__.py", ""),
        ("lib/shop/cart.py", ""),
        ("old/shop/__init__.py", ""),
        ("old/shop/cart.py", ""),
        ("tests/test_a.py", "import shop.cart\n"),
        ("pytest.ini", "[pytest]\npythonpath = lib\n"),
    ]);
    // The name is found in `lib` only, so the copy in `old` is not what the test loads.
    let lib = f.selection("lib/shop/cart.py");
    assert!(!lib.fallback);
    assert_eq!(f.names(&lib), rings(&[&["tests/test_a.py"]]));
    let old = f.selection("old/shop/cart.py");
    assert!(old.fallback);
    // Without the setting the name is found nowhere, and every copy fits.
    fs::remove_file(f.root.join("pytest.ini")).unwrap();
    assert!(!f.selection("old/shop/cart.py").fallback);
}

#[test]
fn pythonpath_in_pyproject_as_a_list() {
    let f = fixture(&[
        ("lib/shop/cart.py", ""),
        ("other/x.py", ""),
        ("tests/test_a.py", "import shop.cart\n"),
        (
            "pyproject.toml",
            "[tool.pytest.ini_options]\npythonpath = ['other', 'lib']\n",
        ),
    ]);
    assert_eq!(f.select("lib/shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn conftest_import_adds_its_folder_one_ring_further() {
    let f = fixture(&[
        CART,
        ("tests/conftest.py", "import shop.cart\n"),
        ("tests/test_a.py", "def test_a(): pass\n"),
        ("tests/sub/test_b.py", "def test_b(): pass\n"),
        ("tests/sub/test_c.py", "import shop.cart\n"),
        ("other/test_d.py", "def test_d(): pass\n"),
    ]);
    // As a test file the conftest would be ring 0, so the files it serves are ring 1.
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[
            &["tests/sub/test_c.py"],
            &["tests/sub/test_b.py", "tests/test_a.py"]
        ])
    );
}

#[test]
fn conftest_reached_through_another_file_is_one_further_again() {
    let f = fixture(&[
        CART,
        ("shop/helper.py", "import shop.cart\n"),
        ("tests/conftest.py", "import shop.helper\n"),
        ("tests/test_a.py", ""),
    ]);
    // conftest is two steps away (helper in between), so the test it serves is ring 2.
    write(&f.root, "tests/test_b.py", "import shop.helper\n");
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_b.py"], &["tests/test_a.py"]])
    );
}

#[test]
fn pytest_plugins_count_as_imports() {
    let f = fixture(&[
        ("plugins/__init__.py", ""),
        ("plugins/db.py", ""),
        ("plugins/web.py", ""),
        ("tests/conftest.py", "pytest_plugins = ['plugins.db']\n"),
        ("tests/test_a.py", ""),
        ("tests2/test_b.py", "pytest_plugins = 'plugins.web'\n"),
        ("tests3/test_c.py", "pytest_plugins: list = ['plugins']\n"),
    ]);
    assert_eq!(f.select("plugins/db.py"), rings(&[&["tests/test_a.py"]]));
    assert_eq!(f.select("plugins/web.py"), rings(&[&["tests2/test_b.py"]]));
    assert_eq!(
        f.select("plugins/__init__.py"),
        rings(&[
            &["tests2/test_b.py", "tests3/test_c.py"],
            &["tests/test_a.py"]
        ])
    );
}

#[test]
fn import_loops_end() {
    let f = fixture(&[
        ("a.py", "import b\n"),
        ("b.py", "import a\nimport c\n"),
        ("c.py", "import a\n"),
        ("tests/test_a.py", "import a\n"),
    ]);
    assert_eq!(f.select("c.py"), rings(&[&["tests/test_a.py"]]));
    assert_eq!(f.select("a.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn no_test_imports_it_falls_back_to_all_test_files() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import os\n"),
        ("tests/test_b.py", "import sys\n"),
        ("tests/test_broken.py", "def broken(:\n"),
    ]);
    let selection = f.selection("shop/cart.py");
    assert!(selection.fallback);
    assert!(!selection.fixed);
    assert_eq!(
        f.names(&selection),
        rings(&[&["tests/test_a.py", "tests/test_b.py", "tests/test_broken.py"]])
    );
    assert_eq!(selection.total(), 3);
}

#[test]
fn no_test_files_at_all_is_an_error() {
    let f = fixture(&[CART, ("shop/other.py", "import os\n")]);
    let found = select_tests(&f.project("shop/cart.py"), &Settings::default());
    assert!(matches!(found, Err(SetupError::NoTestFile { .. })));
}

#[test]
fn a_found_test_means_no_fallback() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("tests/test_b.py", ""),
    ]);
    assert!(!f.selection("shop/cart.py").fallback);
}

#[test]
fn python_files_and_testpaths_are_respected() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("tests/check_b.py", "import shop.cart\n"),
        ("tests/b_check.py", "import shop.cart\n"),
        ("elsewhere/test_c.py", "import shop.cart\n"),
        (
            "pytest.ini",
            "[pytest]\ntestpaths = tests\npython_files =\n    check_*.py\n    *_check.py\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/b_check.py", "tests/check_b.py"]])
    );
}

#[test]
fn testpaths_that_match_nothing_fall_back_to_the_whole_project() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("pytest.ini", "[pytest]\ntestpaths = nothing_here\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn testpaths_take_globs_and_files() {
    let f = fixture(&[
        CART,
        ("unit/a/test_x.py", "import shop.cart\n"),
        ("unit/b/test_y.py", "import shop.cart\n"),
        ("integration/test_z.py", "import shop.cart\n"),
        ("loose.py", "import shop.cart\n"),
        ("tests_other/test_w.py", "import shop.cart\n"),
        (
            "pyproject.toml",
            "[tool.pytest]\ntestpaths = ['unit/*', 'loose.py']\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["loose.py", "unit/a/test_x.py", "unit/b/test_y.py"]])
    );
}

#[test]
fn the_pytest_file_is_chosen_in_pytests_order() {
    // pytest.ini beats pyproject.toml and tox.ini in the same folder.
    let f = fixture(&[
        CART,
        ("one/test_a.py", "import shop.cart\n"),
        ("two/test_b.py", "import shop.cart\n"),
        ("three/test_c.py", "import shop.cart\n"),
        (
            "pyproject.toml",
            "[tool.pytest.ini_options]\ntestpaths = ['two']\n",
        ),
        ("tox.ini", "[pytest]\ntestpaths = three\n"),
        ("pytest.ini", "[pytest]\ntestpaths = one\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["one/test_a.py"]]));
    fs::remove_file(f.root.join("pytest.ini")).unwrap();
    assert_eq!(f.select("shop/cart.py"), rings(&[&["two/test_b.py"]]));
    fs::remove_file(f.root.join("pyproject.toml")).unwrap();
    assert_eq!(f.select("shop/cart.py"), rings(&[&["three/test_c.py"]]));
    fs::remove_file(f.root.join("tox.ini")).unwrap();
    write(&f.root, "setup.cfg", "[tool:pytest]\ntestpaths = one two\n");
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["one/test_a.py", "two/test_b.py"]])
    );
}

#[test]
fn a_pyproject_without_pytest_settings_does_not_stop_the_search() {
    let f = fixture(&[
        CART,
        ("one/test_a.py", "import shop.cart\n"),
        ("two/test_b.py", "import shop.cart\n"),
        ("pyproject.toml", "[project]\nname = 'x'\n"),
        ("tox.ini", "[pytest]\ntestpaths = 'one'\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["one/test_a.py"]]));
}

#[test]
fn an_unreadable_pytest_file_is_an_error() {
    let f = fixture(&[CART, ("pytest.toml", "[pytest\n")]);
    assert!(select_tests(&f.project("shop/cart.py"), &Settings::default()).is_err());
}

#[test]
fn tests_setting_replaces_everything() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("tests/test_b.py", "import os\n"),
        ("tests/sub/test_c.py", ""),
        ("tests/helper.py", ""),
        ("extra/check.py", ""),
        ("pytest.ini", "[pytest]\ntestpaths = nothing\n"),
    ]);
    let settings = Settings {
        tests: Some(vec![
            "tests".to_string(),
            "extra/check.py".to_string(),
            "tests/test_a.py".to_string(),
        ]),
        ..Settings::default()
    };
    let selection = select_tests(&f.project("shop/cart.py"), &settings).unwrap();
    assert!(selection.fixed);
    assert_eq!(
        f.names(&selection),
        rings(&[&[
            "extra/check.py",
            "tests/sub/test_c.py",
            "tests/test_a.py",
            "tests/test_b.py"
        ]])
    );
    assert_eq!(selection.total(), 4);
}

#[test]
fn tests_setting_takes_globs() {
    let f = fixture(&[
        CART,
        ("a/test_1.py", ""),
        ("b/test_2.py", ""),
        ("c/test_3.py", ""),
    ]);
    let settings = Settings {
        tests: Some(vec!["[ab]/test_*.py".to_string()]),
        ..Settings::default()
    };
    assert_eq!(
        f.select_with("shop/cart.py", &settings),
        rings(&[&["a/test_1.py", "b/test_2.py"]])
    );
}

#[test]
fn a_tests_entry_that_matches_nothing_is_an_error_that_names_it() {
    let f = fixture(&[CART, ("tests/test_a.py", ""), ("empty/readme.py", "")]);
    for bad in ["nope", "tests/missing_*.py", "empty"] {
        let settings = Settings {
            tests: Some(vec!["tests".to_string(), bad.to_string()]),
            ..Settings::default()
        };
        let error = select_tests(&f.project("shop/cart.py"), &settings).unwrap_err();
        let text = error.to_string();
        assert!(text.contains(&format!("`{bad}`")), "{text}");
        assert!(text.contains("tests"), "{text}");
    }
}

#[test]
fn a_test_file_that_cannot_be_parsed_goes_in_the_last_ring() {
    let f = fixture(&[
        CART,
        ("shop/other.py", "import shop.cart\n"),
        ("tests/test_a.py", "import shop.cart\n"),
        ("tests/test_b.py", "import shop.other\n"),
        ("tests/test_broken.py", "def broken(:\n"),
        ("tests/test_binary.py", ""),
        ("shop/broken_helper.py", "def (\n"),
    ]);
    fs::write(f.root.join("tests/test_binary.py"), [0xff, 0xfe, 0x00]).unwrap();
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[
            &["tests/test_a.py"],
            &[
                "tests/test_b.py",
                "tests/test_binary.py",
                "tests/test_broken.py"
            ]
        ])
    );
}

#[test]
fn only_unparsable_tests_make_a_ring_of_their_own() {
    let f = fixture(&[CART, ("tests/test_broken.py", "def broken(:\n")]);
    let selection = f.selection("shop/cart.py");
    assert!(selection.fallback);
    assert_eq!(f.names(&selection), rings(&[&["tests/test_broken.py"]]));
}

#[test]
fn unparsable_tests_behind_a_conftest_keep_their_ring() {
    let f = fixture(&[
        CART,
        ("shop/a.py", "import shop.cart\n"),
        ("shop/b.py", "import shop.a\n"),
        ("tests/test_direct.py", "import shop.cart\n"),
        ("tests/conftest.py", "import shop.cart\n"),
        ("tests/test_broken.py", "def broken(:\n"),
        ("far/test_far.py", "import shop.b\n"),
        ("elsewhere/test_broken2.py", "def broken(:\n"),
    ]);
    // The conftest is one step away, so what it serves is ring 1, also when the file
    // cannot be read. test_far is ring 2, and the file that no conftest serves and that
    // cannot be read joins the last ring.
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[
            &["tests/test_direct.py"],
            &["tests/test_broken.py"],
            &["elsewhere/test_broken2.py", "far/test_far.py"]
        ])
    );
}

#[test]
fn skipped_folders_are_not_read() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        (".git/test_x.py", "import shop.cart\n"),
        ("node_modules/pkg/test_y.py", "import shop.cart\n"),
        (".tox/test_z.py", "import shop.cart\n"),
        ("env/pyvenv.cfg", ""),
        ("env/lib/test_v.py", "import shop.cart\n"),
        ("generated/test_g.py", "import shop.cart\n"),
    ]);
    let settings = Settings {
        exclude: vec!["generated".to_string()],
        ..Settings::default()
    };
    assert_eq!(
        f.select_with("shop/cart.py", &settings),
        rings(&[&["tests/test_a.py"]])
    );
}

#[test]
fn links_to_folders_are_not_followed() {
    let f = fixture(&[CART, ("tests/test_a.py", "import shop.cart\n")]);
    std::os::unix::fs::symlink(&f.root, f.root.join("tests/loop")).unwrap();
    std::os::unix::fs::symlink(f.root.join("tests"), f.root.join("alias")).unwrap();
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn a_link_to_a_file_outside_the_project_is_ignored() {
    let f = fixture(&[CART]);
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("test_out.py"), "import shop.cart\n").unwrap();
    fs::create_dir(f.root.join("tests")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("test_out.py"),
        f.root.join("tests/test_out.py"),
    )
    .unwrap();
    let found = select_tests(&f.project("shop/cart.py"), &Settings::default());
    assert!(matches!(found, Err(SetupError::NoTestFile { .. })));
}

#[test]
fn the_test_files_of_a_package_with_an_init_that_imports_are_loaded_with_it() {
    let f = fixture(&[
        CART,
        ("tests/__init__.py", "import shop.cart\n"),
        ("tests/test_a.py", ""),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn import_cycles_between_test_files_give_each_file_one_ring() {
    let f = fixture(&[
        ("tests/__init__.py", ""),
        ("tests/test_a.py", "import tests.test_b\nimport shop.cart\n"),
        ("tests/test_b.py", "import tests.test_a\n"),
        CART,
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_a.py"], &["tests/test_b.py"]])
    );
}

#[test]
fn fnmatch_and_glob_follow_python() {
    assert!(pattern::fnmatch("test_*.py", "test_a.py"));
    assert!(!pattern::fnmatch("test_*.py", "atest_a.py"));
    assert!(pattern::fnmatch("*/tests/*_t.py", "/x/tests/a_t.py"));
    assert!(pattern::fnmatch("[!a]b", "cb"));
    assert!(!pattern::fnmatch("[!a]b", "ab"));
    assert!(pattern::fnmatch("a[]]b", "a]b"));
    assert!(pattern::fnmatch("a[b", "a[b"));
    assert!(pattern::glob_match(
        &["**", "test_*.py"],
        &["a", "b", "test_x.py"]
    ));
    assert!(pattern::glob_match(&["**", "test_*.py"], &["test_x.py"]));
    assert!(!pattern::glob_match(&["*", "x.py"], &["a", "b", "x.py"]));
    assert!(!pattern::glob_match(&["*"], &[".hidden"]));
    assert_eq!(
        pattern::shlex_split("a 'b c' \"d\\\"e\" f\\ g\nh"),
        vec!["a", "b c", "d\"e", "f g", "h"]
    );
}

#[test]
fn a_string_with_a_call_after_the_name_counts() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "ENTRY = 'shop.cart:make()'\n"),
        ("tests/test_b.py", "ENTRY = 'shop.cart.make()'\n"),
        ("tests/test_c.py", "TEXT = 'shop is a word'\n"),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
}

#[test]
fn import_module_with_a_package_counts() {
    let f = fixture(&[
        ("shop/__init__.py", ""),
        ("shop/cart.py", ""),
        ("tests/__init__.py", ""),
        ("tests/helper.py", ""),
        (
            "tests/test_a.py",
            "import importlib\nm = importlib.import_module('.cart', 'shop')\n",
        ),
        (
            "tests/test_b.py",
            "from importlib import import_module\nm = import_module('.cart', package='shop')\n",
        ),
        (
            "tests/test_c.py",
            "from importlib import import_module\nm = import_module('.helper', __package__)\n",
        ),
        (
            "tests/test_d.py",
            "from importlib import import_module\nm = import_module('.helper', __name__)\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
    assert_eq!(
        f.select("tests/helper.py"),
        rings(&[&["tests/test_c.py", "tests/test_d.py"]])
    );
}

#[test]
fn importorskip_counts_also_for_a_top_level_name() {
    let f = fixture(&[
        ("cart.py", ""),
        (
            "tests/test_a.py",
            "import pytest\ncart = pytest.importorskip('cart')\n",
        ),
        (
            "tests/test_b.py",
            "from pytest import importorskip\nimportorskip('cart')\n",
        ),
        ("tests/test_c.py", "X = 'cart'\n"),
    ]);
    assert_eq!(
        f.select("cart.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py"]])
    );
}

#[test]
fn the_start_of_an_f_string_counts() {
    let f = fixture(&[
        CART,
        (
            "tests/test_a.py",
            "from unittest.mock import patch\nn = 'now'\npatch(f\"shop.cart.{n}\")\n",
        ),
        ("tests/test_b.py", "n = 'x'\nT = f\"{n}shop.cart\"\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn star_import_follows_all_of_the_package() {
    let f = fixture(&[
        ("shop/__init__.py", "__all__ = ['cart']\n"),
        ("shop/cart.py", ""),
        ("shop/other.py", ""),
        ("tests/test_a.py", "from shop import *\n"),
    ]);
    let cart = f.selection("shop/cart.py");
    assert!(!cart.fallback);
    assert_eq!(f.names(&cart), rings(&[&["tests/test_a.py"]]));
    // `other` is not in `__all__`, so nothing loads it.
    assert!(f.selection("shop/other.py").fallback);
}

#[test]
fn star_import_without_a_plain_list_follows_every_module() {
    let f = fixture(&[
        (
            "shop/__init__.py",
            "from . import cart\n__all__ = cart.__all__ + ['x']\n",
        ),
        ("shop/cart.py", "__all__ = []\n"),
        ("shop/other.py", ""),
        ("shop/sub/__init__.py", ""),
        ("tests/test_a.py", "from shop import *\n"),
    ]);
    for file in ["shop/cart.py", "shop/other.py", "shop/sub/__init__.py"] {
        let selection = f.selection(file);
        assert!(!selection.fallback, "{file}");
        assert_eq!(f.names(&selection)[0], vec!["tests/test_a.py"], "{file}");
    }
}

#[test]
fn a_star_import_without_all_follows_nothing_extra() {
    let f = fixture(&[
        ("shop/__init__.py", "X = 1\n"),
        ("shop/other.py", ""),
        ("tests/test_a.py", "from shop import *\n"),
    ]);
    assert!(f.selection("shop/other.py").fallback);
}

#[test]
fn names_are_also_looked_up_from_a_conftest_folder() {
    let f = fixture(&[
        ("tests/conftest.py", ""),
        ("tests/helpers.py", ""),
        ("tests/unit/test_a.py", "import helpers\n"),
        ("other/helpers.py", ""),
    ]);
    let found = f.selection("tests/helpers.py");
    assert!(!found.fallback);
    assert_eq!(f.names(&found), rings(&[&["tests/unit/test_a.py"]]));
    // The copy elsewhere is not on the path of the test, and the name resolves, so no fit.
    assert!(f.selection("other/helpers.py").fallback);
}

#[test]
fn a_name_found_nowhere_fits_every_file_with_that_path() {
    let f = fixture(&[
        ("tools/scripts/util.py", ""),
        (
            "tests/test_a.py",
            "import sys\nsys.path.insert(0, 'tools/scripts')\nimport util\n",
        ),
        ("a/pkg/mod.py", ""),
        ("b/pkg/mod.py", ""),
        ("tests/test_b.py", "from pkg import mod\n"),
    ]);
    assert_eq!(
        f.select("tools/scripts/util.py"),
        rings(&[&["tests/test_a.py"]])
    );
    assert_eq!(f.select("a/pkg/mod.py"), rings(&[&["tests/test_b.py"]]));
    assert_eq!(f.select("b/pkg/mod.py"), rings(&[&["tests/test_b.py"]]));
}

#[test]
fn files_outside_root_take_part_but_tests_come_from_root() {
    let f = fixture(&[
        ("service/app.py", ""),
        ("service/tests/test_a.py", "import bridge\n"),
        ("service/tests/test_b.py", "import service.app\n"),
        ("libs/bridge.py", "import service.app\n"),
        ("other/test_c.py", "import service.app\n"),
    ]);
    let selection = select_tests(
        &f.project_in("service", "service/app.py"),
        &Settings::default(),
    )
    .unwrap();
    assert!(!selection.fallback);
    assert_eq!(
        f.names(&selection),
        rings(&[&["service/tests/test_b.py"], &["service/tests/test_a.py"]])
    );
}

#[test]
fn a_conftest_above_root_counts() {
    let f = fixture(&[
        ("service/app.py", ""),
        ("service/tests/test_a.py", ""),
        ("conftest.py", "import service.app\n"),
        ("other/test_c.py", ""),
    ]);
    let selection = select_tests(
        &f.project_in("service", "service/app.py"),
        &Settings::default(),
    )
    .unwrap();
    assert!(!selection.fallback);
    assert_eq!(f.names(&selection), rings(&[&["service/tests/test_a.py"]]));
}

#[test]
fn pytest_settings_are_read_between_root_and_the_copy_root() {
    let f = fixture(&[
        ("service/app.py", ""),
        ("service/tests/test_a.py", "import app\n"),
        ("service/check/check_b.py", "import app\n"),
        ("pytest.ini", "[pytest]\npython_files = check_*.py\n"),
    ]);
    let selection = select_tests(
        &f.project_in("service", "service/app.py"),
        &Settings::default(),
    )
    .unwrap();
    assert_eq!(f.names(&selection), rings(&[&["service/check/check_b.py"]]));
}

#[test]
fn plugins_from_addopts_count_like_a_conftest_at_root() {
    for addopts in ["-p myplug", "-pmyplug", "-q -p myplug -x"] {
        let f = fixture(&[
            CART,
            ("myplug.py", "import shop.cart\n"),
            ("tests/test_a.py", ""),
            ("pytest.ini", &format!("[pytest]\naddopts = {addopts}\n")),
        ]);
        let selection = f.selection("shop/cart.py");
        assert!(!selection.fallback, "{addopts}");
        assert_eq!(
            f.names(&selection),
            rings(&[&["tests/test_a.py"]]),
            "{addopts}"
        );
    }
}

#[test]
fn entry_point_plugins_count_like_a_conftest_at_root() {
    let f = fixture(&[
        CART,
        ("plugs/__init__.py", ""),
        ("plugs/mine.py", "import shop.cart\n"),
        ("tests/test_a.py", ""),
        (
            "pyproject.toml",
            "[project]\nname = 'x'\n[project.entry-points.pytest11]\nmine = 'plugs.mine'\nother = 'plugs.nothing:attr'\n",
        ),
    ]);
    let selection = f.selection("shop/cart.py");
    assert!(!selection.fallback);
    assert_eq!(f.names(&selection), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn a_link_to_a_file_is_the_same_file() {
    let f = fixture(&[
        ("real/cart.py", ""),
        ("shop/__init__.py", ""),
        ("tests/test_a.py", "import shop.cart\n"),
        ("tests/test_b.py", "import shop.helper\n"),
        ("shop/helper.py", "import shop.cart\n"),
    ]);
    std::os::unix::fs::symlink(f.root.join("real/cart.py"), f.root.join("shop/cart.py")).unwrap();
    // Ring 0 as for a direct import, not one step further for the link in between.
    assert_eq!(
        f.select("real/cart.py"),
        rings(&[&["tests/test_a.py"], &["tests/test_b.py"]])
    );
}

#[test]
fn norecursedirs_default_leaves_out_build_copies() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("build/lib/tests/test_b.py", "import shop.cart\n"),
        ("dist/test_c.py", "import shop.cart\n"),
        (".hidden/test_d.py", "import shop.cart\n"),
        ("pkg.egg/test_e.py", "import shop.cart\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn norecursedirs_setting_replaces_the_default() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("build/test_b.py", "import shop.cart\n"),
        ("docs/test_c.py", "import shop.cart\n"),
        ("pytest.ini", "[pytest]\nnorecursedirs = docs\n"),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["build/test_b.py", "tests/test_a.py"]])
    );
}

#[test]
fn a_folder_that_is_named_directly_is_entered_whatever_it_is_called() {
    let f = fixture(&[
        CART,
        ("build/test_b.py", "import shop.cart\n"),
        ("pytest.ini", "[pytest]\ntestpaths = build\n"),
    ]);
    assert_eq!(f.select("shop/cart.py"), rings(&[&["build/test_b.py"]]));
}

#[test]
fn dash_m_with_a_package_counts_its_main_file() {
    let f = fixture(&[
        ("shop/__init__.py", ""),
        ("shop/__main__.py", ""),
        ("tests/test_a.py", "ARGS = ['python', '-m', 'shop']\n"),
        ("tests/test_b.py", "X = ['shop']\n"),
    ]);
    assert_eq!(f.select("shop/__main__.py"), rings(&[&["tests/test_a.py"]]));
    assert_eq!(f.select("shop/__init__.py"), rings(&[&["tests/test_a.py"]]));
}

#[test]
fn an_init_file_is_a_test_file_when_a_pattern_matches_it() {
    let f = fixture(&[
        CART,
        ("tests/__init__.py", "import shop.cart\n"),
        ("tests/test_a.py", ""),
        (
            "pytest.ini",
            "[pytest]\npython_files = __init__.py test_*.py\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/__init__.py", "tests/test_a.py"]])
    );
}

#[test]
fn a_file_is_decoded_by_its_coding_line_and_otherwise_read_lossily() {
    let f = fixture(&[
        CART,
        ("shop/other.py", "import shop.cart\n"),
        ("tests/test_b.py", "import shop.other\n"),
        ("tests/test_binary.py", ""),
    ]);
    let mut latin = b"# -*- coding: latin-1 -*-\nNAME = '".to_vec();
    latin.push(0xe9);
    latin.extend_from_slice(b"'\nimport shop.cart\n");
    fs::write(f.root.join("tests/test_latin.py"), latin).unwrap();
    let mut bad = b"NAME = '".to_vec();
    bad.push(0xff);
    bad.extend_from_slice(b"'\nimport shop.cart\n");
    fs::write(f.root.join("tests/test_bad_utf8.py"), bad).unwrap();
    fs::write(f.root.join("tests/test_binary.py"), [0xff, 0xfe, 0x00]).unwrap();
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[
            &["tests/test_bad_utf8.py", "tests/test_latin.py"],
            &["tests/test_b.py", "tests/test_binary.py"]
        ])
    );
}

#[test]
fn a_string_with_the_path_of_a_python_file_counts() {
    let f = fixture(&[
        ("scripts/run.py", ""),
        ("tests/data/loader.py", ""),
        (
            "tests/test_a.py",
            "import sys\nCMD = [sys.executable, 'scripts/run.py']\n",
        ),
        ("tests/test_b.py", "PATH = 'data/loader.py'\n"),
        ("tests/test_c.py", "PATH = 'scripts/missing.py'\n"),
    ]);
    assert_eq!(f.select("scripts/run.py"), rings(&[&["tests/test_a.py"]]));
    assert_eq!(
        f.select("tests/data/loader.py"),
        rings(&[&["tests/test_b.py"]])
    );
}

#[test]
fn a_glob_in_tests_selects_only_test_files_and_a_named_file_always() {
    let f = fixture(&[
        CART,
        ("a/test_1.py", ""),
        ("a/helper.py", ""),
        ("b/conftest.py", ""),
    ]);
    let glob = Settings {
        tests: Some(vec!["a/*.py".to_string()]),
        ..Settings::default()
    };
    assert_eq!(
        f.select_with("shop/cart.py", &glob),
        rings(&[&["a/test_1.py"]])
    );
    let named = Settings {
        tests: Some(vec!["a/*.py".to_string(), "a/helper.py".to_string()]),
        ..Settings::default()
    };
    assert_eq!(
        f.select_with("shop/cart.py", &named),
        rings(&[&["a/helper.py", "a/test_1.py"]])
    );
    // A pattern that only matches files that are not test files matches nothing.
    let none = Settings {
        tests: Some(vec!["b/*".to_string()]),
        ..Settings::default()
    };
    assert!(select_tests(&f.project("shop/cart.py"), &none).is_err());
}

#[test]
fn a_file_nested_too_deep_is_unparsable_and_not_fatal() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        (
            "tests/test_deep.py",
            &format!("x = {}1{}\n", "[".repeat(1200), "]".repeat(1200)),
        ),
        (
            "tests/test_chain.py",
            &format!("import shop.cart\nx = 1{}\n", "+1".repeat(30_000)),
        ),
        (
            "tests/test_calls.py",
            &format!("x = f{}\n", "()".repeat(30_000)),
        ),
    ]);
    // Unreadable files share the last ring, which here is ring 0.
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&[
            "tests/test_a.py",
            "tests/test_calls.py",
            "tests/test_chain.py",
            "tests/test_deep.py"
        ]])
    );
}

#[test]
fn auditing_an_init_keeps_the_test_files_inside_its_package() {
    let f = fixture(&[
        ("shop/__init__.py", ""),
        ("shop/cart.py", ""),
        ("shop/tests/__init__.py", ""),
        ("shop/tests/test_in.py", "import os\n"),
        ("tests/test_out.py", "import shop\n"),
    ]);
    assert_eq!(
        f.select("shop/__init__.py"),
        rings(&[&["shop/tests/test_in.py", "tests/test_out.py"]])
    );
}

#[test]
fn a_folder_with_the_same_name_and_no_init_does_not_block_the_wider_lookup() {
    let f = fixture(&[
        ("shop/src/shop/__init__.py", ""),
        ("shop/src/shop/cart.py", ""),
        ("shop/tests/test_a.py", "from shop import cart\n"),
        ("shop/tests/test_b.py", "def test_b(): pass\n"),
    ]);
    let selection = f.selection("shop/src/shop/cart.py");
    assert!(!selection.fallback);
    assert_eq!(f.names(&selection), rings(&[&["shop/tests/test_a.py"]]));
}

#[test]
fn a_computed_module_name_takes_the_modules_below_the_literal_start() {
    let f = fixture(&[
        ("shop/__init__.py", ""),
        (
            "shop/reg.py",
            "import importlib\nfor name in ['x', 'y']:\n    importlib.import_module(f\"shop.plug.{name}\")\n",
        ),
        ("shop/plug/__init__.py", ""),
        ("shop/plug/x.py", ""),
        ("shop/plug/deep/y.py", ""),
        ("shop/other.py", ""),
        ("tests/test_a.py", "import shop.reg\n"),
    ]);
    for file in ["shop/plug/x.py", "shop/plug/deep/y.py"] {
        let selection = f.selection(file);
        assert!(!selection.fallback, "{file}");
        assert_eq!(
            f.names(&selection),
            rings(&[&["tests/test_a.py"]]),
            "{file}"
        );
    }
    assert!(f.selection("shop/other.py").fallback);
}

#[test]
fn a_computed_name_without_a_start_takes_the_modules_of_the_own_package() {
    let f = fixture(&[
        (
            "shop/h/__init__.py",
            "import importlib, pkgutil\nfor m in pkgutil.iter_modules(__path__):\n    importlib.import_module(f\"{__name__}.{m.name}\")\n",
        ),
        ("shop/h/a.py", ""),
        ("shop/h/b.py", ""),
        ("shop/elsewhere.py", ""),
        ("tests/test_h.py", "import shop.h\n"),
    ]);
    for file in ["shop/h/a.py", "shop/h/b.py"] {
        let selection = f.selection(file);
        assert!(!selection.fallback, "{file}");
        assert_eq!(
            f.names(&selection),
            rings(&[&["tests/test_h.py"]]),
            "{file}"
        );
    }
    assert!(f.selection("shop/elsewhere.py").fallback);
}

#[test]
fn test_files_in_no_ring_are_the_rest() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "import shop.cart\n"),
        ("tests/test_b.py", "import os\n"),
        ("tests/sub/test_c.py", "import os\n"),
    ]);
    let selection = f.selection("shop/cart.py");
    assert_eq!(f.names(&selection), rings(&[&["tests/test_a.py"]]));
    let rest: Vec<String> = selection
        .rest
        .iter()
        .map(|p| p.strip_prefix(&f.root).unwrap().display().to_string())
        .collect();
    assert_eq!(rest, vec!["tests/sub/test_c.py", "tests/test_b.py"]);
    // Only what can load the file is counted.
    assert_eq!(selection.total(), 1);
}

#[test]
fn there_is_no_rest_after_a_fallback_or_with_the_tests_setting() {
    let f = fixture(&[CART, ("tests/test_a.py", ""), ("tests/test_b.py", "")]);
    let selection = f.selection("shop/cart.py");
    assert!(selection.fallback);
    assert!(selection.rest.is_empty());
    let fixed = Settings {
        tests: Some(vec!["tests/test_a.py".to_string()]),
        ..Settings::default()
    };
    let selection = select_tests(&f.project("shop/cart.py"), &fixed).unwrap();
    assert!(selection.rest.is_empty());
}

#[test]
fn a_level_is_complete_before_the_next_one_starts() {
    // `shop/a.py` sorts before `tests/__init__.py`, so a walk that follows imports first
    // reaches test_x through the import (one step further) before the package link.
    let f = fixture(&[
        CART,
        ("shop/a.py", "import shop.cart\n"),
        ("tests/__init__.py", "import shop.cart\n"),
        ("tests/test_x.py", "import shop.a\n"),
        ("tests/test_direct.py", "import shop.cart\n"),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_direct.py", "tests/test_x.py"]])
    );
}

#[test]
fn imports_inside_a_string_of_code_count() {
    let f = fixture(&[
        CART,
        ("tests/test_a.py", "exec(\"import shop.cart\")\n"),
        (
            "tests/test_b.py",
            "import sys\nCMD = [sys.executable, '-c', 'import shop.cart; print(1)']\n",
        ),
        (
            "tests/test_c.py",
            "CODE = '''\nfrom shop import cart\nx = 1\n'''\n",
        ),
        ("tests/test_d.py", "TEXT = 'we import shop all day'\n"),
        (
            "tests/test_e.py",
            "TEXT = 'import shop.cart is not valid python here ('\n",
        ),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_a.py", "tests/test_b.py", "tests/test_c.py"]])
    );
}

#[test]
fn deep_and_wide_shapes_that_python_accepts_are_read() {
    let mut ladder = String::from("import shop.cart\nif a:\n    pass\n");
    for i in 0..4000 {
        ladder.push_str(&format!("elif a == {i}:\n    pass\n"));
    }
    let small_functions: String = (0..2500)
        .map(|i| format!("def f{i}(a):\n    if a:\n        return 1\n    elif a == 2:\n        return 2\n    elif a == 3:\n        return 3\n"))
        .collect();
    let f = fixture(&[
        CART,
        (
            "tests/test_sum.py",
            &format!("import shop.cart\nx = 1{}\n", "+1".repeat(5000)),
        ),
        (
            "tests/test_calls.py",
            &format!("import shop.cart\nx = f{}\n", "()".repeat(2000)),
        ),
        (
            "tests/test_or.py",
            &format!(
                "import shop.cart\nx = 1{}\nmatch x:\n    case 1{}:\n        pass\n",
                "|1".repeat(2100),
                "|1".repeat(2100)
            ),
        ),
        ("tests/test_ladder.py", &ladder),
        (
            "tests/test_small.py",
            &format!("import shop.cart\n{small_functions}"),
        ),
        ("tests/test_plain.py", "import os\n"),
    ]);
    // All of them are read, so none is only in a ring for being unreadable: the plain one
    // is in no ring at all.
    let selection = f.selection("shop/cart.py");
    assert!(!selection.fallback);
    assert_eq!(
        f.names(&selection),
        rings(&[&[
            "tests/test_calls.py",
            "tests/test_ladder.py",
            "tests/test_or.py",
            "tests/test_small.py",
            "tests/test_sum.py"
        ]])
    );
    assert_eq!(selection.rest.len(), 1);
}

#[test]
fn a_small_caller_stack_does_not_matter() {
    let f = std::sync::Arc::new(fixture(&[
        CART,
        (
            "tests/test_a.py",
            &format!("import shop.cart\nx = 1{}\n", "+1".repeat(5000)),
        ),
    ]));
    let again = f.clone();
    let names = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || again.select("shop/cart.py"))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(names, rings(&[&["tests/test_a.py"]]));
}
