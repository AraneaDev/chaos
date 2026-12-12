use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use tempfile::TempDir;

/// A shell script that answers the probe like an interpreter would.
fn fake_python(dir: &Path, name: &str, python: &str, pytest: &str, plugins: &[&str]) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let mut body = format!("#!/bin/sh\necho {python}\necho '{pytest}'\n");
    for plugin in plugins {
        body.push_str(&format!("echo 'plugin {plugin}'\n"));
    }
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Fixture {
    _tmp: TempDir,
    base: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        Fixture { _tmp: tmp, base }
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.base.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn fallback(&self) -> Environment {
        Environment {
            virtual_env: None,
            fallback_python: Some(fake_python(
                &self.base.join("fallback"),
                "python3",
                "3 14",
                "9.2.0",
                &["xdist"],
            )),
        }
    }

    fn allow(&self, folder: &str) -> UserSettings {
        UserSettings {
            allowed_folders: vec![self.base.join(folder)],
            allow_project_commands: false,
        }
    }

    fn open(&self, file: &Path, user: &UserSettings) -> Result<Project, SetupError> {
        open_project_with(
            file,
            &Settings::default(),
            user,
            &self.fallback(),
            Duration::from_secs(20),
        )
    }
}

fn message(result: Result<Project, SetupError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn finds_root_by_project_file_and_copy_root_by_git() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("repo/.git")).unwrap();
    f.write("repo/service/pyproject.toml", "");
    let file = f.write("repo/service/pkg/mod.py", "x = 1\n");
    let project = f.open(&file, &f.allow("repo")).unwrap();
    assert_eq!(project.root, f.base.join("repo/service"));
    assert_eq!(project.copy_root, f.base.join("repo"));
    assert_eq!(project.file, file);
    assert_eq!(project.python_version, (3, 14));
    assert_eq!(project.pytest_version, (9, 2));
    assert_eq!(project.plugins, ["xdist"]);
}

#[test]
fn git_file_in_a_worktree_counts_as_a_git_root() {
    let f = Fixture::new();
    f.write("wt/.git", "gitdir: /elsewhere\n");
    f.write("wt/setup.py", "");
    let file = f.write("wt/a.py", "");
    let project = f.open(&file, &f.allow("wt")).unwrap();
    assert_eq!(project.copy_root, f.base.join("wt"));
}

#[test]
fn nearest_project_file_wins_and_every_kind_counts() {
    for name in [
        "pyproject.toml",
        "pytest.ini",
        "setup.cfg",
        "setup.py",
        "tox.ini",
    ] {
        let f = Fixture::new();
        f.write(&format!("p/{name}"), "");
        f.write("p/pyproject.toml", "");
        let file = f.write("p/deep/er/a.py", "");
        let project = f.open(&file, &f.allow("p")).unwrap();
        assert_eq!(project.root, f.base.join("p"), "{name}");
    }
    let f = Fixture::new();
    f.write("p/pyproject.toml", "");
    f.write("p/inner/tox.ini", "");
    let file = f.write("p/inner/a.py", "");
    assert_eq!(
        f.open(&file, &f.allow("p")).unwrap().root,
        f.base.join("p/inner")
    );
}

#[test]
fn without_a_project_file_root_is_the_git_root() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("repo/.git")).unwrap();
    let file = f.write("repo/pkg/a.py", "");
    let project = f.open(&file, &f.allow("repo")).unwrap();
    assert_eq!(project.root, f.base.join("repo"));
    assert_eq!(project.copy_root, f.base.join("repo"));
}

#[test]
fn without_a_project_file_or_git_root_is_the_files_folder() {
    let f = Fixture::new();
    let file = f.write("loose/pkg/a.py", "");
    let project = f.open(&file, &f.allow("loose")).unwrap();
    assert_eq!(project.root, f.base.join("loose/pkg"));
    assert_eq!(project.copy_root, f.base.join("loose/pkg"));
}

#[test]
fn copy_root_is_never_wider_than_an_allowed_folder() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("repo/.git")).unwrap();
    f.write("repo/service/pyproject.toml", "");
    let file = f.write("repo/service/a.py", "");
    let project = f.open(&file, &f.allow("repo/service")).unwrap();
    assert_eq!(project.copy_root, f.base.join("repo/service"));
    assert_eq!(project.root, f.base.join("repo/service"));
}

#[test]
fn a_project_file_above_the_allowed_folder_is_not_used() {
    let f = Fixture::new();
    f.write("pyproject.toml", "");
    fs::create_dir_all(f.base.join("repo/.git")).unwrap();
    let file = f.write("repo/pkg/a.py", "");
    let project = f.open(&file, &f.allow("repo/pkg")).unwrap();
    assert_eq!(project.root, f.base.join("repo/pkg"));
    assert_eq!(project.copy_root, f.base.join("repo/pkg"));
}

#[test]
fn file_outside_allowed_folders_is_refused() {
    let f = Fixture::new();
    let file = f.write("elsewhere/a.py", "");
    fs::create_dir_all(f.base.join("repo")).unwrap();
    let text = message(f.open(&file, &f.allow("repo")));
    assert!(text.contains("elsewhere/a.py"), "{text}");
    assert!(text.contains("allowed_folders"), "{text}");
}

#[test]
fn a_folder_with_the_same_prefix_is_not_inside() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("project")).unwrap();
    let file = f.write("project-2/a.py", "");
    assert!(f.open(&file, &f.allow("project")).is_err());
}

#[test]
fn link_that_leaves_the_folder_is_refused() {
    let f = Fixture::new();
    let secret = f.write("outside/secret.py", "");
    fs::create_dir_all(f.base.join("project")).unwrap();
    symlink(&secret, f.base.join("project/innocent.py")).unwrap();
    let text = message(f.open(&f.base.join("project/innocent.py"), &f.allow("project")));
    assert!(text.contains("outside"), "{text}");
}

#[test]
fn missing_file_folder_and_broken_link_each_have_a_message() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("project/pkg")).unwrap();
    let user = f.allow("project");
    let missing = message(f.open(&f.base.join("project/none.py"), &user));
    assert!(missing.contains("does not exist"), "{missing}");
    let folder = message(f.open(&f.base.join("project/pkg"), &user));
    assert!(folder.contains("folder"), "{folder}");
    symlink(f.base.join("gone.py"), f.base.join("project/broken.py")).unwrap();
    let broken = message(f.open(&f.base.join("project/broken.py"), &user));
    assert!(broken.contains("broken link"), "{broken}");
}

#[test]
fn not_python_is_refused() {
    let f = Fixture::new();
    let file = f.write("project/notes.txt", "");
    let text = message(f.open(&file, &f.allow("project")));
    assert!(text.contains("not a Python file"), "{text}");
}

#[test]
fn test_file_is_refused() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    for name in ["test_a.py", "a_test.py"] {
        let file = f.write(&format!("project/tests/{name}"), "");
        let text = message(f.open(&file, &f.allow("project")));
        assert_eq!(
            text,
            format!("tests/{name} is a test file. Audit the code it tests instead.")
        );
    }
}

#[test]
fn conftest_is_refused() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let file = f.write("project/tests/conftest.py", "");
    let text = message(f.open(&file, &f.allow("project")));
    assert!(text.contains("tests/conftest.py is a test file"), "{text}");
}

#[test]
fn finds_venv_below_the_git_root() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("repo/.git")).unwrap();
    f.write("repo/service/pyproject.toml", "");
    let venv = fake_python(
        &f.base.join("repo/.venv/bin"),
        "python",
        "3 13",
        "9.0.1",
        &[],
    );
    let file = f.write("repo/service/a.py", "");
    let project = f.open(&file, &f.allow("repo")).unwrap();
    assert_eq!(project.python, venv);
    assert_eq!(project.python_version, (3, 13));
}

#[test]
fn venv_in_root_beats_venv_in_copy_root() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("repo/.git")).unwrap();
    f.write("repo/service/pyproject.toml", "");
    fake_python(
        &f.base.join("repo/.venv/bin"),
        "python",
        "3 13",
        "9.0.1",
        &[],
    );
    let inner = fake_python(
        &f.base.join("repo/service/venv/bin"),
        "python",
        "3 12",
        "9.0.1",
        &[],
    );
    let file = f.write("repo/service/a.py", "");
    assert_eq!(f.open(&file, &f.allow("repo")).unwrap().python, inner);
}

#[test]
fn virtual_env_variable_comes_after_the_project_venvs() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let active = fake_python(&f.base.join("active/bin"), "python", "3 11", "9.0.0", &[]);
    let file = f.write("project/a.py", "");
    let env = Environment {
        virtual_env: Some(f.base.join("active")),
        fallback_python: None,
    };
    let run = |env: &Environment| {
        open_project_with(
            &file,
            &Settings::default(),
            &f.allow("project"),
            env,
            Duration::from_secs(20),
        )
    };
    assert_eq!(run(&env).unwrap().python, active);
    let own = fake_python(
        &f.base.join("project/.venv/bin"),
        "python",
        "3 14",
        "9.0.0",
        &[],
    );
    assert_eq!(run(&env).unwrap().python, own);
}

#[test]
fn interpreter_path_keeps_its_links() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let real = fake_python(&f.base.join("real"), "python3.14", "3 14", "9.0.0", &[]);
    fs::create_dir_all(f.base.join("project/.venv/bin")).unwrap();
    let link = f.base.join("project/.venv/bin/python");
    symlink(&real, &link).unwrap();
    let file = f.write("project/a.py", "");
    assert_eq!(f.open(&file, &f.allow("project")).unwrap().python, link);
}

#[test]
fn project_python_needs_permission() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let tool = fake_python(&f.base.join("project/tools"), "py", "3 14", "9.0.0", &[]);
    let file = f.write("project/a.py", "");
    let settings = Settings {
        python: Some(PathBuf::from("tools/py")),
        ..Settings::default()
    };
    let mut user = f.allow("project");
    let run = |user: &UserSettings| {
        open_project_with(
            &file,
            &settings,
            user,
            &f.fallback(),
            Duration::from_secs(20),
        )
    };
    let text = message(run(&user));
    assert!(text.contains("allow_project_commands"), "{text}");
    assert!(text.contains("config.toml"), "{text}");
    user.allow_project_commands = true;
    assert_eq!(run(&user).unwrap().python, tool);
}

#[test]
fn missing_pytest_names_the_interpreter() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let venv = fake_python(&f.base.join("project/.venv/bin"), "python", "3 14", "", &[]);
    let file = f.write("project/a.py", "");
    let text = message(f.open(&file, &f.allow("project")));
    assert!(text.contains(&venv.display().to_string()), "{text}");
    assert!(text.contains("pytest"), "{text}");
}

#[test]
fn unsupported_pytest_lists_supported_versions() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    fake_python(
        &f.base.join("project/.venv/bin"),
        "python",
        "3 14",
        "8.4.2",
        &[],
    );
    let file = f.write("project/a.py", "");
    let text = message(f.open(&file, &f.allow("project")));
    assert!(text.contains("pytest 9"), "{text}");
    assert!(text.contains("8.4.2"), "{text}");
}

#[test]
fn unsupported_python_lists_supported_versions() {
    for version in ["3 10", "3 16"] {
        let f = Fixture::new();
        f.write("project/pyproject.toml", "");
        fake_python(
            &f.base.join("project/.venv/bin"),
            "python",
            version,
            "9.0.0",
            &[],
        );
        let file = f.write("project/a.py", "");
        let text = message(f.open(&file, &f.allow("project")));
        assert!(text.contains("3.11"), "{text}");
        assert!(text.contains("3.15"), "{text}");
    }
}

#[test]
fn interpreter_that_does_not_exist_is_reported() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let file = f.write("project/a.py", "");
    let env = Environment {
        virtual_env: None,
        fallback_python: Some(f.base.join("no/such/python")),
    };
    let text = message(open_project_with(
        &file,
        &Settings::default(),
        &f.allow("project"),
        &env,
        Duration::from_secs(20),
    ));
    assert!(text.contains("no/such/python"), "{text}");
}

#[test]
fn slow_interpreter_is_stopped_after_the_time_limit() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let slow = f.base.join("project/.venv/bin/python");
    fs::create_dir_all(slow.parent().unwrap()).unwrap();
    fs::write(&slow, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&slow, fs::Permissions::from_mode(0o755)).unwrap();
    let file = f.write("project/a.py", "");
    let started = std::time::Instant::now();
    let text = message(open_project_with(
        &file,
        &Settings::default(),
        &f.allow("project"),
        &f.fallback(),
        Duration::from_millis(300),
    ));
    assert!(text.contains("did not answer"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn interpreter_runs_isolated_and_outside_the_project() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let spy = f.base.join("project/.venv/bin/python");
    fs::create_dir_all(spy.parent().unwrap()).unwrap();
    let record = f.base.join("record.txt");
    fs::write(
        &spy,
        format!(
            "#!/bin/sh\necho \"$1 $PWD\" > {}\necho 3 14\necho 9.0.0\n",
            record.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&spy, fs::Permissions::from_mode(0o755)).unwrap();
    let file = f.write("project/a.py", "");
    f.open(&file, &f.allow("project")).unwrap();
    let seen = fs::read_to_string(record).unwrap();
    let (flag, cwd) = seen.trim().split_once(' ').unwrap();
    assert_eq!(flag, "-I");
    assert!(!Path::new(cwd).starts_with(&f.base), "{cwd}");
}
