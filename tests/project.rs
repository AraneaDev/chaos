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
