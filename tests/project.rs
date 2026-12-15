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
