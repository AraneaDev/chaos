//! Opens a project with the real interpreter and real pytest.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::project::{locate, open_project};
use chaos::rust::cargo::{Workspace, find_workspace};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

#[test]
fn real_interpreter_reports_versions_and_plugins() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("repo/.git")).unwrap();
    fs::write(base.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(base.join("repo/pyproject.toml"), "").unwrap();
    fs::write(base.join("repo/mod.py"), "x = 1\n").unwrap();
    // The project may only name its own interpreter with permission, so give it.
    let settings = Settings {
        python: Some(common::python()),
        ..Settings::default()
    };
    let user = UserSettings {
        allowed_folders: vec![base.join("repo")],
        allow_project_commands: true,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    let location = locate(&base.join("repo/mod.py"), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    assert_eq!(project.python, common::python());
    assert!((11..=15).contains(&project.python_version.1));
    assert_eq!(project.python_version.0, 3);
    assert_eq!(project.pytest_version.0, 9);
    for plugin in ["xdist", "pytest_cov", "randomly"] {
        assert!(project.plugins.iter().any(|p| p == plugin), "{plugin}");
    }
    assert_eq!(project.root, base.join("repo"));
}

/// Builds `outer/mid/proj` with a sibling `outer/someone-else/.aws/credentials`, lets
/// `make_git` put something at `outer`, and audits `proj/mod.py` with the default user
/// settings. Gives the project and the files copied, relative to the sandbox copy of
/// `outer`.
fn copy_below_outer(
    make_git: impl FnOnce(&std::path::Path),
) -> (chaos::project::Project, Vec<String>) {
    let tmp = tempfile::Builder::new()
        .prefix("c")
        .tempdir_in("/tmp")
        .unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let outer = base.join("outer");
    fs::create_dir_all(outer.join("someone-else/.aws")).unwrap();
    fs::write(outer.join("someone-else/.aws/credentials"), "[default]\n").unwrap();
    let project_dir = outer.join("mid/proj");
    fs::create_dir_all(&project_dir).unwrap();
    fs::write(project_dir.join("pyproject.toml"), "").unwrap();
    fs::write(project_dir.join("mod.py"), "x = 1\n").unwrap();
    fs::create_dir_all(base.join("home")).unwrap();
    make_git(&outer);

    // No settings file of the user: the defaults decide what is allowed.
    let user = chaos::config::load_user_settings_at(
        &project_dir,
        &base.join("absent.toml"),
        Some(&base.join("home")),
    )
    .unwrap();
    let location = locate(&project_dir.join("mod.py"), &user).unwrap();
    let settings = Settings {
        python: Some(common::python()),
        ..Settings::default()
    };
    let user = UserSettings {
        allow_project_commands: true,
        ..user
    };
    let project = open_project(location, &settings, &user).unwrap();
    let sandbox = chaos::sandbox::Sandbox::create_in(&project, &[], &base.join("k")).unwrap();
    let files = files_below(&base.join("k"));
    drop(sandbox);
    (project, files)
}

fn assert_only_the_project(project: &chaos::project::Project, files: &[String]) {
    assert!(
        !files.iter().any(|f| f.ends_with("credentials")),
        "the sandbox holds files outside the project: {files:?}"
    );
    assert!(files.iter().any(|f| f.ends_with("mod.py")), "{files:?}");
    assert!(project.copy_root.ends_with("outer/mid/proj"), "{project:?}");
}

/// A stray `.git` two folders up, which is no repository, once made that folder the copy
/// root, so a sibling folder with someone's credentials was copied next to the tests.
#[test]
fn a_stray_git_folder_above_the_project_widens_nothing() {
    let (project, files) =
        copy_below_outer(|outer| fs::create_dir_all(outer.join(".git")).unwrap());
    assert_only_the_project(&project, &files);
}

#[test]
fn a_git_folder_with_only_head_above_the_project_widens_nothing() {
    let (project, files) = copy_below_outer(|outer| {
        fs::create_dir_all(outer.join(".git")).unwrap();
        fs::write(outer.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    });
    assert_only_the_project(&project, &files);
}

#[test]
fn a_gitdir_file_that_points_nowhere_widens_nothing() {
    let (project, files) =
        copy_below_outer(|outer| fs::write(outer.join(".git"), "gitdir: /nonexistent\n").unwrap());
    assert_only_the_project(&project, &files);
}

/// A real repository that tracks nothing of the project is not the project's repository.
#[test]
fn a_stray_git_init_above_the_project_widens_nothing() {
    let (project, files) = copy_below_outer(|outer| common::git(outer, &["init", "-q"]));
    assert_only_the_project(&project, &files);
    let notes = project.notes.join("\n");
    assert!(notes.contains("it does not track this project"), "{notes}");
}

#[test]
fn a_project_tracked_in_a_repository_gets_the_whole_repository() {
    let (project, files) = copy_below_outer(|outer| {
        fs::create_dir_all(outer.join("shared")).unwrap();
        fs::write(outer.join("shared/util.py"), "u = 1\n").unwrap();
        fs::write(outer.join(".gitignore"), "someone-else/\n").unwrap();
        common::git(outer, &["init", "-q"]);
        common::git(outer, &["add", "-A"]);
        common::git(outer, &["commit", "-q", "-m", "start"]);
    });
    assert!(project.copy_root.ends_with("outer"), "{project:?}");
    assert!(project.root.ends_with("outer/mid/proj"), "{project:?}");
    assert!(
        files.iter().any(|f| f.ends_with("shared/util.py")),
        "{files:?}"
    );
    assert!(
        files.iter().any(|f| f.ends_with("mid/proj/mod.py")),
        "{files:?}"
    );
    // Inside the repository that tracks the project, ignored files are part of the copy.
    assert!(
        files
            .iter()
            .any(|f| f.ends_with("someone-else/.aws/credentials")),
        "{files:?}"
    );
}

/// Every file below `dir`, relative to it, sorted.
fn files_below(dir: &std::path::Path) -> Vec<String> {
    let mut found = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                found.push(path.strip_prefix(dir).unwrap().display().to_string());
            }
        }
    }
    found.sort();
    found
}

struct GitWorld {
    _tmp: TempDir,
    base: std::path::PathBuf,
}

impl GitWorld {
    fn new() -> GitWorld {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        GitWorld { _tmp: tmp, base }
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.base.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Opens `repo/mod.py` with the settings given and copies it; the copied files.
    fn copy(&self, settings: Settings) -> (chaos::project::Project, Vec<String>) {
        let settings = Settings {
            python: Some(common::python()),
            ..settings
        };
        let user = UserSettings {
            allowed_folders: vec![self.base.join("repo")],
            allow_project_commands: true,
            languages_off: vec![],
            host: chaos::host::HostCheck::default(),
        };
        let location = locate(&self.base.join("repo/mod.py"), &user).unwrap();
        let project = open_project(location, &settings, &user).unwrap();
        let sandbox =
            chaos::sandbox::Sandbox::create_in(&project, &settings.exclude, &self.base.join("k"))
                .unwrap();
        let copy = sandbox.path_of(&self.base.join("repo"));
        let files = files_below(&copy);
        drop(sandbox);
        (project, files)
    }
}

/// A local `.env` or fixture that git ignores is part of the project: without it, tests
/// would run against other settings without any sign.
#[test]
fn in_git_the_ignored_files_of_the_project_are_copied_too() {
    let w = GitWorld::new();
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    w.write("repo/.gitignore", "secret.env\nbuild/\ndata/\n");
    w.write("repo/secret.env", "TOKEN=1\n");
    w.write("repo/build/out.py", "y = 2\n");
    w.write("repo/data/rate.txt", "3\n");
    w.write("repo/data/other.txt", "4\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(
        &w.base.join("repo"),
        &["add", "pyproject.toml", "mod.py", ".gitignore"],
    );
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);
    // Untracked and not ignored.
    w.write("repo/new_test.py", "def test_x(): pass\n");

    let (_, files) = w.copy(Settings::default());
    assert_eq!(
        files,
        [
            ".gitignore",
            "build/out.py",
            "data/other.txt",
            "data/rate.txt",
            "mod.py",
            "new_test.py",
            "pyproject.toml",
            "secret.env"
        ]
    );

    // `exclude` still leaves out what the person names, ignored or not.
    let (_, files) = w.copy(Settings {
        exclude: vec!["data".to_string(), "secret.env".to_string()],
        ..Settings::default()
    });
    assert_eq!(
        files,
        [
            ".gitignore",
            "build/out.py",
            "mod.py",
            "new_test.py",
            "pyproject.toml"
        ]
    );
}

/// What Chaos always leaves out stays out, ignored by git or not.
#[test]
fn in_git_the_folders_chaos_always_leaves_out_stay_out() {
    let w = GitWorld::new();
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    w.write("repo/.gitignore", "node_modules/\n.venv/\n");
    w.write("repo/node_modules/pkg/index.js", "1\n");
    w.write("repo/.venv/pyvenv.cfg", "home = /usr/bin\n");
    w.write("repo/.venv/lib/site.py", "s = 1\n");
    w.write("repo/.env", "TOKEN=1\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(&w.base.join("repo"), &["add", "-A"]);
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);

    let (_, files) = w.copy(Settings::default());
    assert_eq!(files, [".env", ".gitignore", "mod.py", "pyproject.toml"]);
}

#[test]
fn the_files_of_a_submodule_are_copied_ignored_ones_included() {
    let w = GitWorld::new();
    w.write("lib/helper.py", "z = 3\n");
    w.write("lib/.gitignore", "cache.bin\n");
    w.write("lib/cache.bin", "x");
    common::git(&w.base.join("lib"), &["init", "-q"]);
    common::git(&w.base.join("lib"), &["add", "-A"]);
    common::git(&w.base.join("lib"), &["commit", "-q", "-m", "lib"]);
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(
        &w.base.join("repo"),
        &["submodule", "add", "-q", "../lib", "vendor/lib"],
    );
    common::git(&w.base.join("repo"), &["add", "-A"]);
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);
    // Ignored in the submodule, present in its checkout.
    fs::write(w.base.join("repo/vendor/lib/cache.bin"), "x").unwrap();

    let (_, files) = w.copy(Settings::default());
    assert!(
        files.contains(&"vendor/lib/helper.py".to_string()),
        "{files:?}"
    );
    assert!(
        files.contains(&"vendor/lib/cache.bin".to_string()),
        "{files:?}"
    );
}

/// When git finds the repository but cannot list it, only the project's own folder is
/// copied, never everything below the repository.
#[test]
fn a_repository_git_cannot_list_narrows_to_the_project_and_says_so() {
    let w = GitWorld::new();
    w.write("repo/svc/pyproject.toml", "");
    w.write("repo/svc/mod.py", "x = 1\n");
    w.write("repo/other/.env", "TOKEN=1\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(&w.base.join("repo"), &["add", "-A"]);
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);
    // rev-parse still finds the repository; ls-files cannot read the index.
    fs::write(w.base.join("repo/.git/index"), "broken").unwrap();

    let user = UserSettings {
        allowed_folders: vec![w.base.join("repo")],
        allow_project_commands: true,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    let location = locate(&w.base.join("repo/svc/mod.py"), &user).unwrap();
    let settings = Settings {
        python: Some(common::python()),
        ..Settings::default()
    };
    let project = open_project(location, &settings, &user).unwrap();
    assert_eq!(project.copy_root, w.base.join("repo/svc"));
    let notes = project.notes.join("\n");
    assert!(
        notes.contains("is not used as the project, because git failed"),
        "{notes}"
    );
}

/// Git names an untracked repository inside the copy as one folder; all of it is copied,
/// and the person is told.
#[test]
fn an_untracked_nested_repository_is_copied_whole_and_named() {
    let w = GitWorld::new();
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(&w.base.join("repo"), &["add", "-A"]);
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);
    w.write("repo/vendor/lib/helper.py", "z = 3\n");
    w.write("repo/vendor/lib/deep/more.py", "m = 4\n");
    common::git(&w.base.join("repo/vendor/lib"), &["init", "-q"]);

    let (project, files) = w.copy(Settings::default());
    assert!(
        files.contains(&"vendor/lib/helper.py".to_string()),
        "{files:?}"
    );
    assert!(
        files.contains(&"vendor/lib/deep/more.py".to_string()),
        "{files:?}"
    );
    let notes = project.notes.join("\n");
    assert!(
        notes.contains("vendor/lib is a git repository that"),
        "{notes}"
    );
}

/// A folder the copy cannot read, ignored by git or not, stops the audit, and the message
/// names it and says how to leave it out. Skipping it silently would bring back the
/// missing file nobody notices.
#[test]
fn an_unreadable_folder_is_named_with_the_way_to_leave_it_out() {
    use std::os::unix::fs::PermissionsExt;
    let w = GitWorld::new();
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    w.write("repo/.gitignore", "dump/\n");
    w.write("repo/dump/a.bin", "1\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(&w.base.join("repo"), &["add", "-A"]);
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);
    let dump = w.base.join("repo/dump");
    fs::set_permissions(&dump, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = fs::read_dir(&dump).is_ok();

    let user = UserSettings {
        allowed_folders: vec![w.base.join("repo")],
        allow_project_commands: true,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    let settings = Settings {
        python: Some(common::python()),
        ..Settings::default()
    };
    let location = locate(&w.base.join("repo/mod.py"), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    let failed = chaos::sandbox::Sandbox::create_in(&project, &[], &w.base.join("k"));
    let skipped =
        chaos::sandbox::Sandbox::create_in(&project, &["dump".to_string()], &w.base.join("k2"));
    fs::set_permissions(&dump, fs::Permissions::from_mode(0o755)).unwrap();
    if readable {
        return; // running as root: nothing is unreadable
    }
    let message = failed.err().expect("the copy must fail").to_string();
    assert!(message.contains("dump"), "{message}");
    assert!(message.contains("`exclude`"), "{message}");
    assert!(
        skipped.is_ok(),
        "excluding the folder lets the copy through"
    );
}

/// The copy counts its bytes per top folder, so a large one can be named. The limit is
/// lowered here instead of writing 500 MB.
#[test]
fn a_large_copy_is_named_after_its_biggest_folders() {
    let w = GitWorld::new();
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    w.write("repo/data/big.bin", &"x".repeat(3 * 1024 * 1024));
    w.write("repo/small/a.txt", "1\n");
    let user = UserSettings {
        allowed_folders: vec![w.base.join("repo")],
        allow_project_commands: true,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    let settings = Settings {
        python: Some(common::python()),
        ..Settings::default()
    };
    let location = locate(&w.base.join("repo/mod.py"), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    let sandbox = chaos::sandbox::Sandbox::create_in(&project, &[], &w.base.join("k")).unwrap();
    assert_eq!(sandbox.large_copy_note(), None);
    let note = sandbox
        .copy_note_over(1024 * 1024)
        .expect("a note above the limit");
    assert!(note.contains("data (3 MB)"), "{note}");
    assert!(note.contains("small ("), "{note}");
}

/// Every file below `dir` with its content or the text of a link, sorted.
fn contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_symlink() {
                let text = fs::read_link(&path).unwrap();
                found.push((path, text.into_os_string().into_encoded_bytes()));
            } else if path.is_dir() {
                stack.push(path);
            } else {
                let content = fs::read(&path).unwrap();
                found.push((path, content));
            }
        }
    }
    found.sort();
    found
}

fn php_user(allowed: PathBuf) -> UserSettings {
    UserSettings {
        allowed_folders: vec![allowed],
        allow_project_commands: false,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    }
}

const LOAD: &str = r#"
require 'vendor/autoload.php';
echo (new Acme\Pkg\Price())->isHigh(11) ? 'high' : 'low', "\n";
echo Acme\Out\Rate::NOW, "\n";
// As a test of the package itself does. A second copy of it would be declared twice.
require_once 'packages/pkg/src/helpers.php';
echo pkg_help(), "\n";
echo json_encode(ChaosRuntime::tokens()), "\n";
echo json_encode(ChaosRuntime::reached()), "\n";
echo implode("\n", get_included_files()), "\n";
"#;

/// With what Composer really makes of path repositories, one in the project and one next to it.
#[test]
fn php_loads_the_changed_class_of_a_linked_package_from_the_copy() {
    let w = GitWorld::new();
    w.write(
        "repo/composer.json",
        r#"{
            "name": "acme/app",
            "repositories": [
                {"type": "path", "url": "packages/*"},
                {"type": "path", "url": "../out"},
                {"packagist.org": false}
            ],
            "require": {"acme/pkg": "*", "acme/out": "*"}
        }"#,
    );
    let price = "<?php\nnamespace Acme\\Pkg;\nclass Price\n{\n    public function isHigh(int $price): bool\n    {\n        return $price > 10;\n    }\n}\n";
    w.write(
        "repo/packages/pkg/composer.json",
        r#"{"name": "acme/pkg", "version": "1.0.0",
            "autoload": {"psr-4": {"Acme\\Pkg\\": "src/"}, "files": ["src/helpers.php"]}}"#,
    );
    w.write("repo/packages/pkg/src/Price.php", price);
    w.write(
        "repo/packages/pkg/src/helpers.php",
        "<?php\nfunction pkg_help(): string { return 'help'; }\n",
    );
    w.write(
        "out/composer.json",
        r#"{"name": "acme/out", "version": "1.0.0",
            "autoload": {"psr-4": {"Acme\\Out\\": "src/"}}}"#,
    );
    w.write(
        "out/src/Rate.php",
        "<?php\nnamespace Acme\\Out;\nclass Rate { const NOW = 'rate'; }\n",
    );
    let repo = w.base.join("repo");
    let composer = Command::new("composer")
        .args(["install", "--no-interaction", "--no-progress"])
        .current_dir(&repo)
        .env("COMPOSER_HOME", w.base.join("home"))
        .env("COMPOSER_CACHE_DIR", w.base.join("home/cache"))
        .output()
        .expect("composer is needed for this test");
    assert!(
        composer.status.success(),
        "{}",
        String::from_utf8_lossy(&composer.stderr)
    );
    for package in ["pkg", "out"] {
        assert!(repo.join("vendor/acme").join(package).is_symlink());
    }
    // PHPUnit does not run here, so its own package is enough.
    let phpunit = "phpunit/phpunit/phpunit";
    let vendor = common::phpunit_vendor(12);
    fs::create_dir_all(repo.join("vendor/phpunit/phpunit")).unwrap();
    fs::copy(vendor.join(phpunit), repo.join("vendor").join(phpunit)).unwrap();
    let read = |vendor: &Path| -> serde_json::Value {
        let file = vendor.join("composer/installed.json");
        serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
    };
    let mut installed = read(&repo.join("vendor"));
    let packages = read(&vendor)["packages"].as_array().unwrap().clone();
    let package = packages
        .into_iter()
        .find(|p| p["name"] == "phpunit/phpunit");
    let list = installed["packages"].as_array_mut().unwrap();
    list.push(package.unwrap());
    w.write(
        "repo/vendor/composer/installed.json",
        &installed.to_string(),
    );
    let before = (contents(&repo), contents(&w.base.join("out")));

    // The widest folder that is needed: the package alone has no PHPUnit.
    let user = UserSettings {
        allowed_folders: vec![repo.clone(), w.base.join("out")],
        ..php_user(repo.clone())
    };
    let file = repo.join("packages/pkg/src/Price.php");
    let settings = Settings::default();
    let project = open_project(locate(&file, &user).unwrap(), &settings, &user).unwrap();
    let runner = chaos::php::runner::find_runner(&project, &settings).unwrap();
    assert_eq!(runner.root, repo);
    assert_eq!(runner.phpunit_version.0, 12);
    let sandbox = chaos::sandbox::Sandbox::create_in(&project, &[], &w.base.join("k")).unwrap();
    let options = chaos::find::FindOptions::default();
    let found = chaos::php::find::find_mutants(price, &file, &options).unwrap();
    let runtime = sandbox.runtime_dir().join("chaos_runtime.php");
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/php/php/chaos_runtime.php");
    fs::copy(helper, &runtime).unwrap();
    let changed =
        chaos::php::instrument::instrument(price, &found, "the-token-of-the-copy", &runtime);
    assert!(!changed.switched.is_empty());
    sandbox.replace_file(&file, &changed.source).unwrap();

    let output = Command::new(&runner.php)
        .args(["-r", LOAD])
        .current_dir(sandbox.path_of(&runner.root))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let shown = format!("{text}{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{shown}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[..3], ["high", "rate", "help"], "{shown}");
    assert_eq!(lines[3], "[\"the-token-of-the-copy\"]", "{shown}");
    assert_ne!(lines[4], "[]", "{shown}");
    let place = w.base.join("k/chaos/sandboxes");
    let loaded = &lines[5..];
    assert!(loaded.iter().any(|f| f.ends_with("pkg/src/Price.php")));
    assert!(loaded.iter().any(|f| f.ends_with("out/src/Rate.php")));
    for file in loaded.iter().filter(|file| file.starts_with('/')) {
        assert!(Path::new(file).starts_with(&place), "{shown}");
    }
    let after = (contents(&repo), contents(&w.base.join("out")));
    assert!(before == after, "the project has changed");
}

/// A repository is what is copied. A PHPUnit above it stays out, and the person hears where it is.
#[test]
fn a_phpunit_above_the_git_repository_is_named_and_not_copied() {
    let w = GitWorld::new();
    w.write("repo/composer.json", "{}");
    w.write("repo/vendor/phpunit/phpunit/phpunit", "<?php\n");
    w.write("repo/pkg/composer.json", "{}");
    w.write("repo/pkg/src/A.php", "<?php\n");
    let pkg = w.base.join("repo/pkg");
    common::git(&pkg, &["init", "-q"]);
    common::git(&pkg, &["add", "-A"]);
    common::git(&pkg, &["commit", "-q", "-m", "start"]);
    let user = php_user(w.base.join("repo"));
    let location = locate(&pkg.join("src/A.php"), &user).unwrap();
    let error = open_project(location, &Settings::default(), &user);
    let error = error.unwrap_err().to_string();
    let above = w.base.join("repo").display().to_string();
    assert!(
        error.contains(&format!("is installed in {above}, which is not copied")),
        "{error}"
    );
    assert!(error.contains("git repository"), "{error}");
    assert!(error.contains("composer require --dev"), "{error}");
}

/// A package next to the repository, linked in `vendor`, and what opening the project says.
fn open_with_outside_package(
    allowed: impl Fn(&GitWorld) -> UserSettings,
) -> (GitWorld, Result<chaos::project::Project, String>) {
    let w = GitWorld::new();
    w.write("repo/composer.json", "{}");
    w.write("repo/src/A.php", "<?php\n");
    w.write("repo/vendor/composer/installed.json", "{}");
    w.write("repo/vendor/phpunit/phpunit/phpunit", "<?php\n");
    w.write("out/composer.json", "{}");
    let repo = w.base.join("repo");
    fs::create_dir_all(repo.join("vendor/acme")).unwrap();
    std::os::unix::fs::symlink("../../../out", repo.join("vendor/acme/out")).unwrap();
    common::git(&repo, &["init", "-q"]);
    common::git(&repo, &["add", "-A"]);
    common::git(&repo, &["commit", "-q", "-m", "start"]);
    let user = allowed(&w);
    let location = locate(&repo.join("src/A.php"), &user).unwrap();
    let opened = open_project(location, &Settings::default(), &user);
    let opened = opened.map_err(|error| error.to_string());
    (w, opened)
}

#[test]
fn a_php_package_from_a_folder_that_is_not_allowed_is_refused() {
    // Set to the repository alone, and not set at all, which allows its git root.
    let set = |w: &GitWorld| php_user(w.base.join("repo"));
    let not_set = |w: &GitWorld| {
        let (start, home) = (w.base.join("repo/src"), w.base.join("home"));
        chaos::config::load_user_settings_at(&start, &w.base.join("absent"), Some(&home)).unwrap()
    };
    for allowed in [&set as &dyn Fn(&GitWorld) -> UserSettings, &not_set] {
        let (w, opened) = open_with_outside_package(allowed);
        let error = opened.unwrap_err();
        let place = |name: &str| w.base.join(name).display().to_string();
        assert!(error.contains(&place("repo/vendor/acme/out")), "{error}");
        // The whole line, so that the repository stays allowed.
        let line = format!(
            "allowed_folders = [\"{}\", \"{}\"]",
            place("repo"),
            place("out")
        );
        assert!(error.contains(&line), "{error}");
        assert!(error.contains("your own settings file"), "{error}");

        // Written as it says, it works.
        w.write("config.toml", &line);
        let config = w.base.join("config.toml");
        let user = chaos::config::load_user_settings_at(&w.base, &config, None).unwrap();
        let location = locate(&w.base.join("repo/src/A.php"), &user).unwrap();
        assert!(open_project(location, &Settings::default(), &user).is_ok());
    }
}

#[test]
fn a_php_package_that_is_copied_from_elsewhere_is_told() {
    let (w, opened) = open_with_outside_package(|w| php_user(w.base.clone()));
    let notes = opened.unwrap().notes.join("\n");
    let place = |name: &str| w.base.join(name).display().to_string();
    assert!(
        notes.contains(&place("repo/vendor/acme/out")) && notes.contains(&place("out")),
        "{notes}"
    );
}

fn rust_package(w: &GitWorld, folder: &str, more: &str) {
    let name = folder.rsplit('/').next().unwrap();
    let manifest = format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n{more}");
    w.write(&format!("{folder}/Cargo.toml"), &manifest);
    w.write(&format!("{folder}/src/lib.rs"), "pub fn f() {}\n");
}

fn rust_user(w: &GitWorld) -> UserSettings {
    php_user(w.base.join("repo"))
}

/// The real cargo, in a repository with a workspace of two packages.
fn rust_workspace(w: &GitWorld, file: &str) -> Result<Workspace, String> {
    let user = rust_user(w);
    let location = locate(&w.base.join("repo").join(file), &user).map_err(|e| e.to_string())?;
    let settings = Settings::default();
    let project = open_project(location, &settings, &user).map_err(|e| e.to_string())?;
    find_workspace(&project, &settings).map_err(|e| e.to_string())
}

fn rust_repository() -> GitWorld {
    let w = GitWorld::new();
    w.write(
        "repo/Cargo.toml",
        "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n",
    );
    rust_package(&w, "repo/a", "");
    rust_package(&w, "repo/b", "[dependencies]\na = { path = \"../a\" }\n");
    common::git(&w.base.join("repo"), &["init", "-q"]);
    common::git(&w.base.join("repo"), &["add", "-A"]);
    common::git(&w.base.join("repo"), &["commit", "-q", "-m", "start"]);
    w
}

#[test]
fn a_rust_file_leads_to_its_package_and_a_toolchain() {
    let w = rust_repository();
    let found = rust_workspace(&w, "a/src/lib.rs").unwrap();
    assert_eq!(found.package, "a");
    assert_eq!(found.dependents, ["b"]);
    assert_eq!(found.root, w.base.join("repo"));
    assert!(found.toolchain.version >= (1, 94, 0));
    assert!(found.toolchain.cargo.is_file() && found.toolchain.rustc.is_file());
    assert!(!w.base.join("repo/Cargo.lock").exists());
}

#[test]
fn these_are_no_files_to_audit() {
    let w = rust_repository();
    for (file, text) in [
        ("a/build.rs", "build.rs is a build script"),
        ("a/tests/it.rs", "tests/it.rs is a test file"),
        ("a/src/tests.rs", "src/tests.rs is a test file"),
        ("a/benches/speed.rs", "benches/speed.rs is a benchmark"),
        (
            "a/examples/show/main.rs",
            "examples/show/main.rs is an example",
        ),
    ] {
        w.write(&format!("repo/{file}"), "fn main() {}\n");
        let message = rust_workspace(&w, file).unwrap_err();
        assert!(message.contains(text), "{message}");
    }
    // Only below the folder of the package: this one is called so itself.
    rust_package(&w, "repo/tests", "[workspace]\n");
    assert_eq!(
        rust_workspace(&w, "tests/src/lib.rs").unwrap().package,
        "tests"
    );
}

/// Cargo marks a `target` that it makes itself, but not one that was there before.
#[test]
fn the_folder_that_rust_is_built_in_is_not_copied() {
    let w = rust_repository();
    w.write(
        "repo/.cargo/config.toml",
        "[build]\ntarget-dir = \"out/rust\"\n",
    );
    w.write("repo/out/rust/debug/a", "a program");
    w.write("repo/out/kept.txt", "");
    w.write("repo/a/target/CACHEDIR.TAG", "");
    w.write("repo/a/out/rust/kept.txt", "");
    let user = rust_user(&w);
    let settings = Settings::default();
    let location = locate(&w.base.join("repo/a/src/lib.rs"), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    let cache = w.base.join("k");
    let sandbox = chaos::sandbox::Sandbox::create_in(&project, &[], &cache).unwrap();
    let files = files_below(&cache);
    drop(sandbox);
    let has = |end: &str| files.iter().any(|file| file.ends_with(end));
    assert!(!has("debug/a") && !has("CACHEDIR.TAG"), "{files:?}");
    assert!(
        has("p/out/kept.txt") && has("a/out/rust/kept.txt"),
        "{files:?}"
    );
    assert!(
        has(".cargo/config.toml") && has("p/b/src/lib.rs"),
        "{files:?}"
    );
}
