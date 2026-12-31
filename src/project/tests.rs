use super::*;
use crate::host::{HostCheck, LanguageCheck, Off};
use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;
use tempfile::TempDir;

/// The committed script every fake interpreter links to.
fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_python.sh")
}

/// A link to the fixed script, with its answers in a file beside the link.
fn fake_python(dir: &Path, name: &str, python: &str, pytest: &str, plugins: &[&str]) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let link = dir.join(name);
    if !link.exists() {
        symlink(script(), &link).unwrap();
    }
    let mut answer = format!("{python}\n{pytest}\n");
    for plugin in plugins {
        answer.push_str(&format!("plugin {plugin}\n"));
    }
    fs::write(flag(&link, "answer"), answer).unwrap();
    link
}

/// A marker file beside the link that changes what the script does.
fn flag(link: &Path, name: &str) -> PathBuf {
    let mut path = link.as_os_str().to_owned();
    path.push(format!(".{name}"));
    PathBuf::from(path)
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
            languages_off: vec![],
            host: crate::host::HostCheck::default(),
        }
    }

    fn open(&self, file: &Path, user: &UserSettings) -> Result<Project, SetupError> {
        self.open_with(
            file,
            &Settings::default(),
            user,
            &self.fallback(),
            Duration::from_secs(20),
        )
    }

    fn open_with(
        &self,
        file: &Path,
        settings: &Settings,
        user: &UserSettings,
        env: &Environment,
        timeout: Duration,
    ) -> Result<Project, SetupError> {
        open_project_with(locate(file, user)?, settings, user, env, timeout)
    }
}

fn message(result: Result<Project, SetupError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn finds_root_by_project_file_and_copy_root_by_git() {
    let f = Fixture::new();
    f.write("repo/service/pyproject.toml", "");
    let file = f.write("repo/service/pkg/mod.py", "x = 1\n");
    git::commit_everything(&f.base.join("repo"));
    let project = f.open(&file, &f.allow("repo")).unwrap();
    assert_eq!(project.root, f.base.join("repo/service"));
    assert_eq!(project.copy_root, f.base.join("repo"));
    assert_eq!(project.file, file);
    assert_eq!(project.python_version, (3, 14));
    assert_eq!(project.pytest_version, (9, 2));
    assert_eq!(project.plugins, ["xdist"]);
}

#[test]
fn a_worktree_counts_as_a_git_root() {
    let f = Fixture::new();
    f.write("main/svc/setup.py", "");
    f.write("main/svc/a.py", "");
    git::commit_everything(&f.base.join("main"));
    git::test_git(&f.base.join("main"), &["worktree", "add", "-q", "../wt"]);
    let file = f.base.join("wt/svc/a.py");
    let project = f.open(&file, &f.allow("wt")).unwrap();
    assert_eq!(project.root, f.base.join("wt/svc"));
    assert_eq!(project.copy_root, f.base.join("wt"));
}

#[test]
fn a_gitdir_file_that_points_nowhere_is_no_git_root() {
    let f = Fixture::new();
    f.write("wt/.git", "gitdir: /nonexistent\n");
    f.write("wt/svc/setup.py", "");
    let file = f.write("wt/svc/a.py", "");
    let project = f.open(&file, &f.allow("wt")).unwrap();
    assert_eq!(project.copy_root, f.base.join("wt/svc"));
}

#[test]
fn both_home_folders_are_wide() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("home/code")).unwrap();
    fs::create_dir_all(f.base.join("real/code")).unwrap();
    let wide = WideFolders::with_homes(&[&f.base.join("home"), &f.base.join("real")]);
    assert!(wide.why(&f.base.join("home")).is_some());
    assert!(wide.why(&f.base.join("real")).is_some());
    assert_eq!(wide.why(&f.base.join("real/code")), None);
}

#[test]
fn every_kind_of_project_file_alone_makes_a_root() {
    for name in [
        "pyproject.toml",
        "pytest.ini",
        "setup.cfg",
        "setup.py",
        "tox.ini",
    ] {
        // Without the file the answer would be the git root, so only the file explains it.
        let f = Fixture::new();
        f.write(&format!("repo/svc/{name}"), "");
        let file = f.write("repo/svc/deep/er/a.py", "");
        git::commit_everything(&f.base.join("repo"));
        let project = f.open(&file, &f.allow("repo")).unwrap();
        assert_eq!(project.root, f.base.join("repo/svc"), "{name}");
        assert_eq!(project.copy_root, f.base.join("repo"), "{name}");
    }
}

#[test]
fn nearest_project_file_wins() {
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
fn a_narrower_allowed_folder_does_not_change_the_root() {
    let f = Fixture::new();
    f.write("repo/service/pyproject.toml", "");
    let file = f.write("repo/service/pkg/a.py", "");
    git::commit_everything(&f.base.join("repo"));
    let wide = f.open(&file, &f.allow("repo")).unwrap();
    let both = UserSettings {
        allowed_folders: vec![f.base.join("repo/service/pkg"), f.base.join("repo")],
        allow_project_commands: false,
        languages_off: vec![],
        host: crate::host::HostCheck::default(),
    };
    let with_narrow = f.open(&file, &both).unwrap();
    assert_eq!(wide.root, f.base.join("repo/service"));
    assert_eq!(with_narrow.root, wide.root);
    assert_eq!(with_narrow.copy_root, wide.copy_root);
}

#[test]
fn without_a_project_file_root_is_the_git_root() {
    let f = Fixture::new();
    let file = f.write("repo/pkg/a.py", "");
    git::commit_everything(&f.base.join("repo"));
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
    f.write("repo/service/pyproject.toml", "");
    let file = f.write("repo/service/a.py", "");
    git::commit_everything(&f.base.join("repo"));
    let project = f.open(&file, &f.allow("repo/service")).unwrap();
    assert_eq!(project.copy_root, f.base.join("repo/service"));
    assert_eq!(project.root, f.base.join("repo/service"));
}

#[test]
fn a_project_file_above_the_allowed_folder_is_not_used() {
    let f = Fixture::new();
    f.write("pyproject.toml", "");
    let file = f.write("repo/pkg/a.py", "");
    git::commit_everything(&f.base.join("repo"));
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
fn the_extension_chooses_the_language() {
    let of = |name: &str| Language::of(Path::new(name));
    assert_eq!(of("a/price.py"), Some(Language::Python));
    for ext in ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"] {
        assert_eq!(of(&format!("a.b/price.{ext}")), Some(Language::TypeScript));
        assert_eq!(of(&format!("price.d.x.{ext}")), Some(Language::TypeScript));
    }
    assert_eq!(of("a/Price.php"), Some(Language::Php));
    for name in [
        "a.d.ts", "a.d.mts", "a.d.cts", "a.pyi", "a.json", "a", "ts", ".ts", "a.d",
    ] {
        assert_eq!(of(name), None, "{name}");
    }
}

#[test]
fn a_php_project_is_the_folder_with_its_composer_json() {
    let f = Fixture::new();
    f.write("project/composer.json", "{}");
    f.write("project/src/package.json", "{}");
    let file = f.write("project/src/Price.php", "");
    let user = f.allow("project");
    let location = locate(&file, &user).unwrap();
    assert_eq!(location.language, Language::Php);
    assert_eq!(location.root, f.base.join("project"));
    for (name, is_test) in [
        ("PriceTest.php", true),
        ("PriceTests.php", false),
        ("Test.php", true),
        ("test_price.php", false),
    ] {
        let is_it = Language::Php.is_test_file(Path::new(name));
        assert_eq!(is_it, is_test, "{name}");
    }
}

#[test]
fn a_typescript_project_is_the_folder_with_its_package_json() {
    let f = Fixture::new();
    f.write("project/package.json", "{}");
    f.write("project/src/pyproject.toml", "");
    let file = f.write("project/src/price.ts", "");
    let user = f.allow("project");
    let location = locate(&file, &user).unwrap();
    assert_eq!(location.language, Language::TypeScript);
    assert_eq!(location.root, f.base.join("project"));
    for name in ["price.test.ts", "price.spec.tsx"] {
        let test = f.write(&format!("project/src/{name}"), "");
        let text = locate(&test, &user).unwrap_err().to_string();
        assert!(text.contains("is a test file"), "{text}");
    }
    let types = f.write("project/src/price.d.ts", "");
    let text = locate(&types, &user).unwrap_err().to_string();
    assert!(text.contains("no .d.ts files"), "{text}");
    assert!(
        text.contains(".ts, .tsx, .mts, .cts, .js, .jsx, .mjs, .cjs, .php or .rs"),
        "{text}"
    );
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
    f.write("repo/service/pyproject.toml", "");
    let venv = fake_python(
        &f.base.join("repo/.venv/bin"),
        "python",
        "3 13",
        "9.0.1",
        &[],
    );
    let file = f.write("repo/service/a.py", "");
    git::commit_everything(&f.base.join("repo"));
    let project = f.open(&file, &f.allow("repo")).unwrap();
    assert_eq!(project.python, venv);
    assert_eq!(project.python_version, (3, 13));
}

#[test]
fn venv_in_root_beats_venv_in_copy_root() {
    let f = Fixture::new();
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
    git::commit_everything(&f.base.join("repo"));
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
        f.open_with(
            &file,
            &Settings::default(),
            &f.allow("project"),
            env,
            Duration::from_secs(20),
        )
    };
    assert_eq!(run(&env).unwrap().python, active);
    let relative = Environment {
        virtual_env: Some(PathBuf::from("active")),
        fallback_python: Some(active.clone()),
    };
    assert_eq!(run(&relative).unwrap().python, active);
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
    let link = fake_python(
        &f.base.join("project/.venv/bin"),
        "python",
        "3 14",
        "9.0.0",
        &[],
    );
    let file = f.write("project/a.py", "");
    let found = f.open(&file, &f.allow("project")).unwrap().python;
    assert_eq!(found, link);
    assert_ne!(found, script());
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
        f.open_with(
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
    let text = message(f.open_with(
        &file,
        &Settings::default(),
        &f.allow("project"),
        &env,
        Duration::from_secs(20),
    ));
    assert!(text.contains("no/such/python"), "{text}");
}

fn short_probe(f: &Fixture, flags: &[&str]) -> (Result<Project, SetupError>, PathBuf, Duration) {
    probe_within(f, flags, Duration::from_millis(500))
}

fn probe_within(
    f: &Fixture,
    flags: &[&str],
    limit: Duration,
) -> (Result<Project, SetupError>, PathBuf, Duration) {
    f.write("project/pyproject.toml", "");
    let python = fake_python(
        &f.base.join("project/.venv/bin"),
        "python",
        "3 14",
        "9.0.0",
        &[],
    );
    for name in flags {
        fs::write(flag(&python, name), "").unwrap();
    }
    let file = f.write("project/a.py", "");
    let started = std::time::Instant::now();
    let result = f.open_with(
        &file,
        &Settings::default(),
        &f.allow("project"),
        &f.fallback(),
        limit,
    );
    (result, python, started.elapsed())
}

/// True once the process is gone or only a zombie that nobody has collected yet.
fn is_gone(pid: &str) -> bool {
    for _ in 0..50 {
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&out.stdout);
        if state.trim().is_empty() || state.trim().starts_with('Z') {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn slow_interpreter_is_stopped_after_the_time_limit() {
    let f = Fixture::new();
    let (result, _, took) = short_probe(&f, &["sleep"]);
    let text = result.unwrap_err().to_string();
    assert!(text.contains("did not answer"), "{text}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn endless_output_is_stopped_after_the_time_limit() {
    let f = Fixture::new();
    let (result, _, took) = short_probe(&f, &["flood"]);
    let text = result.unwrap_err().to_string();
    assert!(text.contains("did not answer"), "{text}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn background_child_holding_the_pipe_is_stopped_and_gone() {
    let f = Fixture::new();
    let (result, python, took) = short_probe(&f, &["background"]);
    // The interpreter itself answered, so the setup works.
    result.unwrap();
    assert!(took < Duration::from_secs(10), "{took:?}");
    let pid = fs::read_to_string(flag(&python, "pid")).unwrap();
    assert!(is_gone(pid.trim()), "child {pid} still runs");
}

#[test]
fn interpreter_too_old_to_read_its_packages_is_unsupported() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let python = fake_python(&f.base.join("project/.venv/bin"), "python", "3 7", "", &[]);
    fs::write(flag(&python, "fail"), "").unwrap();
    let file = f.write("project/a.py", "");
    let text = message(f.open(&file, &f.allow("project")));
    assert!(text.contains("3.7"), "{text}");
    assert!(text.contains("not supported"), "{text}");
    assert!(text.contains("3.11") && text.contains("3.15"), "{text}");
}

#[test]
fn interpreter_that_does_not_know_the_isolated_flag_is_unsupported() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let python = fake_python(&f.base.join("project/.venv/bin"), "python", "", "", &[]);
    fs::write(flag(&python, "oldpython"), "").unwrap();
    let file = f.write("project/a.py", "");
    let text = message(f.open(&file, &f.allow("project")));
    assert!(text.contains("not supported"), "{text}");
    assert!(text.contains("3.11") && text.contains("3.15"), "{text}");
}

#[test]
fn interpreter_runs_isolated_and_outside_the_project() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let spy = fake_python(
        &f.base.join("project/.venv/bin"),
        "python",
        "3 14",
        "9.0.0",
        &[],
    );
    let file = f.write("project/a.py", "");
    f.open(&file, &f.allow("project")).unwrap();
    let seen = fs::read_to_string(flag(&spy, "args")).unwrap();
    let mut parts = seen.trim().splitn(3, ' ');
    let (first, second, cwd) = (
        parts.next().unwrap(),
        parts.next().unwrap(),
        parts.next().unwrap(),
    );
    assert_eq!(first, "-I");
    // Without -B the probe could write __pycache__ into the project's own environment.
    assert_eq!(second, "-B");
    assert!(!Path::new(cwd).starts_with(&f.base), "{cwd}");
}

#[test]
fn allowed_folders_that_cannot_be_resolved_never_match() {
    let f = Fixture::new();
    let file = f.write("project/a.py", "");
    for entry in [
        PathBuf::new(),
        PathBuf::from("project"),
        f.base.join("gone"),
    ] {
        let user = UserSettings {
            allowed_folders: vec![entry.clone()],
            allow_project_commands: false,
            languages_off: vec![],
            host: crate::host::HostCheck::default(),
        };
        assert!(f.open(&file, &user).is_err(), "{entry:?}");
    }
}

#[test]
fn no_allowed_folder_says_why_and_where_to_set_it() {
    let f = Fixture::new();
    let file = f.write("project/a.py", "");
    let user = UserSettings {
        allowed_folders: vec![],
        allow_project_commands: false,
        languages_off: vec![],
        host: crate::host::HostCheck::default(),
    };
    let text = message(f.open(&file, &user));
    assert!(text.contains("allowed_folders"), "{text}");
    assert!(text.contains("config.toml"), "{text}");
    assert!(text.contains("home"), "{text}");
}

#[test]
fn a_fifo_named_like_python_is_refused() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("project")).unwrap();
    let fifo = f.base.join("project/x.py");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let text = message(f.open(&fifo, &f.allow("project")));
    assert!(text.contains("regular file"), "{text}");
}

#[test]
fn locate_checks_before_any_interpreter_runs() {
    let f = Fixture::new();
    f.write("project/pyproject.toml", "");
    let file = f.write("project/tests/test_a.py", "");
    let location = locate(&f.write("project/a.py", ""), &f.allow("project")).unwrap();
    assert_eq!(location.root, f.base.join("project"));
    assert_eq!(location.copy_root, f.base.join("project"));
    assert_eq!(location.file, f.base.join("project/a.py"));
    let text = locate(&file, &f.allow("project")).unwrap_err().to_string();
    assert!(text.contains("is a test file"), "{text}");
}

#[test]
fn interpreter_that_leaves_its_process_group_is_still_stopped() {
    let f = Fixture::new();
    let (result, _, took) = short_probe(&f, &["regroup"]);
    let text = result.unwrap_err().to_string();
    assert!(text.contains("did not answer"), "{text}");
    // The limit is 500 ms.
    assert!(took < Duration::from_millis(1500), "{took:?}");
}

#[test]
fn output_beyond_the_cap_is_an_error() {
    let f = Fixture::new();
    // A generous limit: the cap must be what ends it, however busy the machine is.
    let (result, _, _) = probe_within(&f, &["big"], Duration::from_secs(20));
    let text = result.unwrap_err().to_string();
    assert!(text.contains("too much output"), "{text}");
}

#[test]
fn a_stray_project_file_above_the_git_root_is_not_used() {
    let f = Fixture::new();
    f.write("code/pyproject.toml", "");
    let file = f.write("code/repo/pkg/a.py", "");
    git::commit_everything(&f.base.join("code/repo"));
    let project = f.open(&file, &f.allow("code")).unwrap();
    assert_eq!(project.root, f.base.join("code/repo"));
    assert_eq!(project.copy_root, f.base.join("code/repo"));
}

#[test]
fn a_project_file_in_the_home_folder_copies_only_the_file_folder() {
    let f = Fixture::new();
    f.write("home/pyproject.toml", "");
    let file = f.write("home/scripts/tool.py", "x = 1\n");
    let wide = WideFolders::with_homes(&[&f.base.join("home")]);
    let location = locate_with(&file, &f.allow("home"), &wide).unwrap();
    assert_eq!(location.copy_root, f.base.join("home/scripts"));
    assert_eq!(location.root, f.base.join("home/scripts"));
    let notes = location.notes.join("\n");
    assert!(notes.contains("Only "), "{notes}");
    assert!(notes.contains("your home folder"), "{notes}");
}

#[test]
fn a_file_directly_in_the_home_folder_is_refused() {
    let f = Fixture::new();
    let file = f.write("home/tool.py", "x = 1\n");
    let wide = WideFolders::with_homes(&[&f.base.join("home")]);
    let text = locate_with(&file, &f.allow("home"), &wide)
        .unwrap_err()
        .to_string();
    assert!(text.contains("Chaos never copies that folder"), "{text}");
}

#[test]
fn a_git_repository_that_is_the_home_folder_is_not_the_copy_root() {
    let f = Fixture::new();
    f.write("home/code/proj/pyproject.toml", "");
    let file = f.write("home/code/proj/mod.py", "x = 1\n");
    git::commit_everything(&f.base.join("home"));
    let wide = WideFolders::with_homes(&[&f.base.join("home")]);
    let location = locate_with(&file, &f.allow("home"), &wide).unwrap();
    assert_eq!(location.copy_root, f.base.join("home/code/proj"));
    let notes = location.notes.join("\n");
    assert!(notes.contains("is not used as the project"), "{notes}");
}

#[test]
fn a_stray_git_folder_is_named_in_the_notes() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("outer/.git")).unwrap();
    f.write("outer/proj/pyproject.toml", "");
    let file = f.write("outer/proj/mod.py", "x = 1\n");
    let location = locate(&file, &f.allow("outer")).unwrap();
    assert_eq!(location.copy_root, f.base.join("outer/proj"));
    let notes = location.notes.join("\n");
    assert!(
        notes.contains("is not a repository that git accepts"),
        "{notes}"
    );
}

#[test]
fn wide_folders_are_root_home_parents_and_temp() {
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("home/code")).unwrap();
    let wide = WideFolders::with_homes(&[&f.base.join("home")]);
    assert!(wide.why(Path::new("/")).is_some());
    assert!(wide.why(&f.base.join("home")).is_some());
    assert!(wide.why(&f.base).is_some());
    let tmp = Path::new("/tmp").canonicalize().unwrap();
    assert!(wide.why(&tmp).is_some());
    assert_eq!(wide.why(&f.base.join("home/code")), None);
    // Unknown home: nothing can be called safe.
    let blind = WideFolders::with_homes(&[]);
    assert!(blind.why(&f.base.join("home/code")).is_some());
}

#[test]
fn a_folder_of_another_user_is_wide() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let f = Fixture::new();
    fs::create_dir_all(f.base.join("home")).unwrap();
    let wide = WideFolders::with_homes(&[&f.base.join("home")]);
    // /usr belongs to root on Linux and macOS, and is no parent of the test's home.
    assert_eq!(
        wide.why(Path::new("/usr")),
        Some("it belongs to another user")
    );
}

/// Opens `file` in a folder that is in no repository. `declared` is a file at its top and
/// the text of it.
fn open_in_workspace(declared: (&str, &str), file: &str) -> (Fixture, Project) {
    let f = Fixture::new();
    f.write("top/package.json", r#"{"name": "all"}"#);
    f.write(&format!("top/{}", declared.0), declared.1);
    f.write("top/packages/a/package.json", r#"{"name": "a"}"#);
    f.write("top/other/b/package.json", r#"{"name": "b"}"#);
    let file = f.write(&format!("top/{file}"), "");
    let user = f.allow("top");
    let location = locate(&file, &user).unwrap();
    let project = open_project(location, &Settings::default(), &user).unwrap();
    (f, project)
}

/// The packages of a workspace use each other and one `node_modules` at its top.
#[test]
fn outside_git_the_whole_workspace_is_copied() {
    for declared in [
        ("package.json", r#"{"workspaces": ["packages/*"]}"#),
        (
            "package.json",
            r#"{"workspaces": {"packages": ["./packages/a/"]}}"#,
        ),
        ("package.json", r#"{"workspaces": ["**", "!other/**"]}"#),
        (
            "pnpm-workspace.yaml",
            "packages:\n  # ours\n  - 'packages/*' # all\n\ncatalog:\n  - 'other/*'\n",
        ),
        (
            "pnpm-workspace.yaml",
            "a: 1\npackages: [\"x\", \"packages/**\"]\n",
        ),
    ] {
        let (f, project) = open_in_workspace(declared, "packages/a/src/x.ts");
        let top = f.base.join("top");
        assert_eq!(project.copy_root, top, "{declared:?}");
        assert_eq!(project.root, top.join("packages/a"));
        let notes = project.notes.join("\n");
        assert!(notes.contains("is part of the workspace"), "{notes}");
        // Nothing widens for a package that the workspace does not name.
        let (f, project) = open_in_workspace(declared, "other/b/x.ts");
        assert_eq!(
            project.copy_root,
            f.base.join("top/other/b"),
            "{declared:?}"
        );
        assert!(project.notes.is_empty(), "{:?}", project.notes);
    }
}

#[test]
fn a_workspace_outside_the_allowed_folders_is_not_copied() {
    let f = Fixture::new();
    f.write("top/package.json", r#"{"workspaces": ["packages/*"]}"#);
    f.write("top/packages/a/package.json", r#"{"name": "a"}"#);
    let file = f.write("top/packages/a/x.ts", "");
    let user = f.allow("top/packages");
    let location = locate(&file, &user).unwrap();
    let project = open_project(location, &Settings::default(), &user).unwrap();
    assert_eq!(project.copy_root, f.base.join("top/packages/a"));
}

/// A `package.json` that only sets the module type is no package, so the one above it is
/// what has to be copied.
#[test]
fn outside_git_the_whole_package_is_copied() {
    let declared = ("packages/a/src/package.json", r#"{"type": "module"}"#);
    let (f, project) = open_in_workspace(declared, "packages/a/src/x.ts");
    assert_eq!(project.copy_root, f.base.join("top/packages/a"));
}

/// What the host check found, for one language.
fn host_with(language: Language, off: Off) -> HostCheck {
    HostCheck {
        languages: vec![LanguageCheck {
            language,
            program: None,
            version: None,
            off: Some(off),
        }],
    }
}

#[test]
fn a_language_turned_off_is_refused_after_the_folder_check() {
    let f = Fixture::new();
    f.write("project/package.json", "{}");
    let file = f.write("project/price.ts", "");
    let user = UserSettings {
        languages_off: vec![Language::TypeScript],
        ..f.allow("project")
    };
    let text = locate(&file, &user).unwrap_err().to_string();
    assert!(text.contains("price.ts"), "{text}");
    assert!(text.contains("TypeScript and JavaScript"), "{text}");
    assert!(text.contains("languages_off"), "{text}");
    // The folder check comes first: a file outside is told that, not that it is off.
    let outside = f.write("elsewhere/price.ts", "");
    let text = locate(&outside, &user).unwrap_err().to_string();
    assert!(text.contains("not inside a folder Chaos may use"), "{text}");
    // Python is not touched by it.
    let python = f.write("project/price.py", "");
    assert!(locate(&python, &user).is_ok());
}

/// The host check looks at the first `python3` on the path. A project with an interpreter of
/// its own is audited with that one, so it is refused only when that one fails.
#[test]
fn a_missing_python3_on_the_path_does_not_refuse_a_project_with_its_own() {
    let f = Fixture::new();
    f.write("repo/pyproject.toml", "");
    let venv = fake_python(
        &f.base.join("repo/.venv/bin"),
        "python",
        "3 13",
        "9.0.1",
        &[],
    );
    let file = f.write("repo/a.py", "");
    for off in [
        Off::Missing,
        Off::TooOld {
            found: "3.9.2".to_string(),
            needs: "3.11",
        },
    ] {
        let user = UserSettings {
            host: host_with(Language::Python, off),
            ..f.allow("repo")
        };
        let project = f
            .open_with(
                &file,
                &Settings::default(),
                &user,
                &Environment::default(),
                Duration::from_secs(20),
            )
            .unwrap();
        assert_eq!(project.python, venv);
    }
    // Without one, the audit would use the first `python3` on the path, which the host check
    // found missing: that is refused with what to do.
    fs::remove_dir_all(f.base.join("repo/.venv")).unwrap();
    let user = UserSettings {
        host: host_with(Language::Python, Off::Missing),
        ..f.allow("repo")
    };
    let text = message(f.open_with(
        &file,
        &Settings::default(),
        &user,
        &Environment::default(),
        Duration::from_secs(20),
    ));
    assert!(text.contains("a.py"), "{text}");
    assert!(text.contains("Python 3.11 to 3.15"), "{text}");
    assert!(text.contains(".venv"), "{text}");
}

#[test]
fn a_missing_node_refuses_a_typescript_project_before_anything_runs() {
    let f = Fixture::new();
    f.write("project/package.json", "{}");
    let file = f.write("project/price.ts", "");
    let user = UserSettings {
        host: host_with(Language::TypeScript, Off::Missing),
        ..f.allow("project")
    };
    // Listing reads the file alone, so the place is still found.
    assert!(locate(&file, &user).is_ok());
    let text = message(f.open(&file, &user));
    assert!(text.contains("price.ts"), "{text}");
    assert!(text.contains("Node 22 or newer"), "{text}");
    assert!(text.contains("`node`"), "{text}");
}

#[test]
fn many_files_at_once_are_located_as_each_alone() {
    let f = Fixture::new();
    let files = [
        f.write("top/pyproject.toml", "").with_file_name("a.py"),
        f.write("top/src/deep/b.py", ""),
        f.write("top/src/new.py", ""),
        f.write("top/inner/lib/c.py", ""),
        f.write("stray/package/d.py", ""),
        f.write("none/e/f.py", ""),
    ];
    f.write("top/a.py", "");
    for top in ["top", "top/inner", "stray"] {
        git::test_git(&f.base.join(top), &["init", "-q"]);
    }
    git::test_git(
        &f.base.join("top"),
        &["add", "a.py", "pyproject.toml", "src/deep"],
    );
    git::test_git(&f.base.join("top/inner"), &["add", "."]);
    for allowed in ["", "top/src", "top/inner"] {
        let user = f.allow(allowed);
        let mut locator = Locator::new();
        // Twice, so that everything has been asked before.
        for file in files.iter().chain(&files) {
            let alone = format!("{:?}", locate(file, &user));
            assert_eq!(format!("{:?}", locator.locate(file, &user)), alone);
        }
    }
}
