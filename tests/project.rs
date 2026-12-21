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
