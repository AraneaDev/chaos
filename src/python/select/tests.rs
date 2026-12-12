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
        }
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
        ("b/tests/test_b.py", "import util\n"),
    ]);
    // Only a/tests is on the path for test_a, and `util` is not in it. test_b finds nothing.
    assert!(f.select("a/util.py").is_empty());
    write(&f.root, "a/tests/util.py", "");
    assert_eq!(
        f.select("a/tests/util.py"),
        rings(&[&["a/tests/test_a.py"]])
    );
}

#[test]
fn pythonpath_from_pytest_settings() {
    let f = fixture(&[
        ("lib/shop/__init__.py", ""),
        ("lib/shop/cart.py", ""),
        ("tests/test_a.py", "import shop.cart\n"),
        ("pytest.ini", "[pytest]\npythonpath = lib\n"),
    ]);
    assert_eq!(f.select("lib/shop/cart.py"), rings(&[&["tests/test_a.py"]]));
    fs::remove_file(f.root.join("pytest.ini")).unwrap();
    assert!(f.select("lib/shop/cart.py").is_empty());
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
fn no_test_imports_it_gives_no_rings() {
    let f = fixture(&[CART, ("tests/test_a.py", "import os\n")]);
    let selection = select_tests(&f.project("shop/cart.py"), &Settings::default()).unwrap();
    assert!(selection.rings.is_empty());
    assert!(!selection.fixed);
    assert_eq!(selection.total(), 0);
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
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["tests/test_broken.py"]])
    );
}

#[test]
fn unparsable_tests_behind_a_conftest_keep_their_ring() {
    let f = fixture(&[
        CART,
        ("tests/conftest.py", "import shop.cart\n"),
        ("tests/test_broken.py", "def broken(:\n"),
        ("elsewhere/test_broken2.py", "def broken(:\n"),
    ]);
    assert_eq!(
        f.select("shop/cart.py"),
        rings(&[&["elsewhere/test_broken2.py", "tests/test_broken.py"]])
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
    assert!(f.select("shop/cart.py").is_empty());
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
fn the_audited_file_is_never_a_test_and_a_test_file_is_never_ring_member_twice() {
    let f = fixture(&[
        ("tests/test_a.py", "import tests.test_b\n"),
        ("tests/test_b.py", "import tests.test_a\n"),
        ("tests/__init__.py", ""),
        CART,
    ]);
    assert!(f.select("shop/cart.py").is_empty());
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
