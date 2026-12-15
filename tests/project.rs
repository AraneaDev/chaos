//! Opens a project with the real interpreter and real pytest.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::project::{locate, open_project};
use std::fs;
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

/// A stray `.git` two folders up, which is no repository, once made that folder the copy
/// root, so a sibling folder with someone's credentials was copied next to the tests.
#[test]
fn a_stray_git_folder_above_the_project_widens_nothing() {
    let tmp = tempfile::Builder::new()
        .prefix("c")
        .tempdir_in("/tmp")
        .unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("outer/.git")).unwrap();
    fs::create_dir_all(base.join("outer/someone-else/.aws")).unwrap();
    fs::write(
        base.join("outer/someone-else/.aws/credentials"),
        "[default]\n",
    )
    .unwrap();
    let project_dir = base.join("outer/mid/proj");
    fs::create_dir_all(&project_dir).unwrap();
    fs::write(project_dir.join("pyproject.toml"), "").unwrap();
    fs::write(project_dir.join("mod.py"), "x = 1\n").unwrap();
    fs::create_dir_all(base.join("home")).unwrap();

    // No settings file of the user: the defaults decide what is allowed.
    let user = chaos::config::load_user_settings_at(
        &project_dir,
        &base.join("absent.toml"),
        Some(&base.join("home")),
    )
    .unwrap();
    assert_eq!(user.allowed_folders, std::slice::from_ref(&project_dir));
    let location = locate(&project_dir.join("mod.py"), &user).unwrap();
    assert_eq!(location.copy_root, project_dir);

    let project = chaos::project::Project {
        copy_root: location.copy_root,
        root: location.root,
        file: location.file,
        python: std::path::PathBuf::from("python3"),
        python_version: (3, 14),
        pytest_version: (9, 0),
        plugins: vec![],
        kept: None,
        notes: vec![],
    };
    let sandbox = chaos::sandbox::Sandbox::create_in(&project, &[], &base.join("k")).unwrap();
    let mut found = vec![];
    let mut stack = vec![base.join("k")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            found.push(path);
        }
    }
    assert!(
        !found.iter().any(|p| p.ends_with("credentials")),
        "the sandbox holds files outside the project: {found:?}"
    );
    assert!(found.iter().any(|p| p.ends_with("mod.py")), "{found:?}");
    drop(sandbox);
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
        };
        let location = locate(&self.base.join("repo/mod.py"), &user).unwrap();
        let project = open_project(location, &settings, &user).unwrap();
        let sandbox =
            chaos::sandbox::Sandbox::create_in(&project, &[], &self.base.join("k")).unwrap();
        let copy = sandbox.path_of(&self.base.join("repo"));
        let files = files_below(&copy);
        drop(sandbox);
        (project, files)
    }
}

#[test]
fn in_git_only_the_files_git_keeps_are_copied() {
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
    // Untracked and not ignored: still copied.
    w.write("repo/new_test.py", "def test_x(): pass\n");

    let (project, files) = w.copy(Settings::default());
    assert!(project.kept.is_some());
    assert_eq!(
        files,
        [".gitignore", "mod.py", "new_test.py", "pyproject.toml"]
    );

    let (_, files) = w.copy(Settings {
        copy_also: vec!["data/rate.txt".to_string(), "secret.env".to_string()],
        ..Settings::default()
    });
    assert_eq!(
        files,
        [
            ".gitignore",
            "data/rate.txt",
            "mod.py",
            "new_test.py",
            "pyproject.toml",
            "secret.env"
        ]
    );
}

#[test]
fn the_tracked_files_of_a_submodule_are_copied() {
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
        !files.contains(&"vendor/lib/cache.bin".to_string()),
        "{files:?}"
    );
}

#[test]
fn a_repository_git_cannot_read_is_copied_whole_and_said_so() {
    let w = GitWorld::new();
    // HEAD makes it a repository for Chaos, but git finds nothing it can use.
    w.write("repo/.git/HEAD", "ref: refs/heads/main\n");
    w.write("repo/pyproject.toml", "");
    w.write("repo/mod.py", "x = 1\n");
    w.write("repo/.gitignore", "secret.env\n");
    w.write("repo/secret.env", "TOKEN=1\n");

    let (project, files) = w.copy(Settings::default());
    assert!(project.kept.is_none());
    assert!(files.contains(&"secret.env".to_string()), "{files:?}");
    let notes = project.notes.join("\n");
    assert!(
        notes.contains("not only the files git keeps, because git failed"),
        "{notes}"
    );
}
