use super::*;
use std::fs;
use tempfile::TempDir;

fn project_with(toml: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("chaos.toml"), toml).unwrap();
    dir
}

fn error_of(toml: &str) -> String {
    let dir = project_with(toml);
    load_settings(dir.path()).unwrap_err().to_string()
}

#[test]
fn no_file_gives_the_defaults() {
    let dir = TempDir::new().unwrap();
    let settings = load_settings(dir.path()).unwrap();
    assert_eq!(settings, Settings::default());
    assert_eq!(settings.time_limit, Duration::from_secs(900));
    assert_eq!(settings.max_survivors, 20);
    assert!(!settings.strings);
}

#[test]
fn every_key_is_read() {
    let dir = project_with(
        r#"
exclude = ["migrations/*"]
tests = ["tests/unit"]
strings = true
mutations_off = ["number", "string"]
time_limit = 60
workers = 3
memory_limit = 2048
max_survivors = 0
runner = "pytest"
python = "tools/python"
"#,
    );
    let s = load_settings(dir.path()).unwrap();
    assert_eq!(s.exclude, ["migrations/*"]);
    assert_eq!(s.tests, Some(vec!["tests/unit".to_string()]));
    assert!(s.strings);
    assert_eq!(s.mutations_off, [Mutator::Number, Mutator::String]);
    assert_eq!(s.time_limit, Duration::from_secs(60));
    assert_eq!(s.workers, Some(3));
    assert_eq!(s.memory_limit_mb, Some(2048));
    assert_eq!(s.max_survivors, 0);
    assert_eq!(s.python, Some(PathBuf::from("tools/python")));
}

#[test]
fn unknown_setting_is_an_error() {
    let message = error_of("worker = 4\n");
    assert!(message.contains("worker"), "{message}");
    assert!(message.contains("chaos.toml"), "{message}");
}

#[test]
fn project_cannot_set_allowed_folders() {
    for key in ["allowed_folders = [\"/\"]", "allow_project_commands = true"] {
        let message = error_of(&format!("{key}\n"));
        let name = key.split(' ').next().unwrap();
        assert!(message.contains(name), "{message}");
        assert!(message.contains("config.toml"), "{message}");
        assert!(message.contains("chaos.toml"), "{message}");
    }
}

#[test]
fn values_must_make_sense() {
    for (toml, key) in [
        ("workers = 0", "workers"),
        ("workers = -2", "workers"),
        ("time_limit = 0", "time_limit"),
        ("time_limit = -5", "time_limit"),
        ("max_survivors = -1", "max_survivors"),
        ("memory_limit = 0", "memory_limit"),
        ("runner = \"unittest\"", "runner"),
    ] {
        let message = error_of(toml);
        assert!(message.contains("chaos.toml"), "{toml}: {message}");
        assert!(message.contains(key), "{toml}: {message}");
    }
    let message = error_of("workers = 0");
    assert!(message.contains("at least 1"), "{message}");
}

#[test]
fn wrong_type_names_the_file() {
    let message = error_of("strings = \"yes\"\n");
    assert!(message.contains("chaos.toml"), "{message}");
    assert!(message.contains("strings"), "{message}");
}

#[test]
fn unknown_mutator_is_an_error() {
    let message = error_of("mutations_off = [\"magic\"]\n");
    assert!(message.contains("magic"), "{message}");
}

#[test]
fn broken_toml_is_an_error() {
    let message = error_of("exclude = [\n");
    assert!(message.contains("chaos.toml"), "{message}");
}

fn user_file(dir: &Path, text: &str) -> PathBuf {
    let file = dir.join("config.toml");
    fs::write(&file, text).unwrap();
    file
}

#[test]
fn without_a_user_file_only_the_git_root_is_allowed() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("repo/sub")).unwrap();
    crate::project::git::commit_everything(&base.join("repo"));
    fs::create_dir_all(base.join("home")).unwrap();
    let user = load_user_settings_at(
        &base.join("repo/sub"),
        &base.join("absent.toml"),
        Some(&base.join("home")),
    )
    .unwrap();
    assert_eq!(user.allowed_folders, [base.join("repo")]);
    assert!(!user.allow_project_commands);
}

#[test]
fn outside_git_only_the_working_directory_is_allowed() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("plain")).unwrap();
    let user = load_user_settings_at(&base.join("plain"), &base.join("absent.toml"), None).unwrap();
    assert_eq!(user.allowed_folders, [base.join("plain")]);
}

#[test]
fn allowed_folders_expand_the_home_folder() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("home/code")).unwrap();
    fs::create_dir_all(base.join("other")).unwrap();
    let file = user_file(
        &base,
        &format!(
            "allowed_folders = [\"~/code\", \"{}\"]\nallow_project_commands = true\n",
            base.join("other").display()
        ),
    );
    let user = load_user_settings_at(&base, &file, Some(&base.join("home"))).unwrap();
    assert_eq!(
        user.allowed_folders,
        [base.join("home/code"), base.join("other")]
    );
    assert!(user.allow_project_commands);
}

#[test]
fn allowed_folders_are_real_paths() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("real")).unwrap();
    std::os::unix::fs::symlink(base.join("real"), base.join("alias")).unwrap();
    let file = user_file(
        &base,
        &format!("allowed_folders = [\"{}\"]\n", base.join("alias").display()),
    );
    let user = load_user_settings_at(&base, &file, None).unwrap();
    assert_eq!(user.allowed_folders, [base.join("real")]);
}

#[test]
fn relative_allowed_folder_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let file = user_file(tmp.path(), "allowed_folders = [\"code\"]\n");
    let message = load_user_settings_at(tmp.path(), &file, None)
        .unwrap_err()
        .to_string();
    assert!(message.contains("code"), "{message}");
    assert!(message.contains("absolute"), "{message}");
}

#[test]
fn tilde_without_a_home_folder_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let file = user_file(tmp.path(), "allowed_folders = [\"~/code\"]\n");
    assert!(load_user_settings_at(tmp.path(), &file, None).is_err());
}

#[test]
fn missing_allowed_folder_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let gone = tmp.path().join("gone");
    let file = user_file(
        tmp.path(),
        &format!("allowed_folders = [\"{}\"]\n", gone.display()),
    );
    let message = load_user_settings_at(tmp.path(), &file, None)
        .unwrap_err()
        .to_string();
    assert!(message.contains("gone"), "{message}");
}

#[test]
fn unknown_key_in_the_user_file_is_an_error() {
    let tmp = TempDir::new().unwrap();
    let file = user_file(tmp.path(), "allow_everything = true\n");
    let message = load_user_settings_at(tmp.path(), &file, None)
        .unwrap_err()
        .to_string();
    assert!(message.contains("allow_everything"), "{message}");
}

#[test]
fn limits_have_an_upper_bound() {
    for (toml, key) in [
        ("time_limit = 86401", "time_limit"),
        ("workers = 1025", "workers"),
        ("memory_limit = 16777217", "memory_limit"),
    ] {
        assert!(error_of(toml).contains(key), "{toml}");
    }
    let ok = project_with("time_limit = 86400\nworkers = 1024\nmemory_limit = 16777216\n");
    assert!(load_settings(ok.path()).is_ok());
}

#[test]
fn tests_and_exclude_entries_must_stay_inside_the_project() {
    for key in ["tests", "exclude"] {
        for bad in ["", "/etc", "../x", "a/../../x", "-k", "--rootdir=/"] {
            let message = error_of(&format!("{key} = [\"ok\", \"{bad}\"]\n"));
            assert!(message.contains(key), "{key} {bad}: {message}");
            assert!(message.contains("chaos.toml"), "{key} {bad}: {message}");
        }
        let dir = project_with(&format!("{key} = [\"tests/unit\", \"a*.py\", \"..x\"]\n"));
        assert!(load_settings(dir.path()).is_ok(), "{key}");
    }
}

#[test]
fn project_file_that_links_outside_does_not_leak_its_content() {
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("secret.toml"), "token = \"hunter2\"\n").unwrap();
    let project = TempDir::new().unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.toml"),
        project.path().join("chaos.toml"),
    )
    .unwrap();
    let message = load_settings(project.path()).unwrap_err().to_string();
    assert!(!message.contains("hunter2"), "{message}");
    assert!(!message.contains("token"), "{message}");
    assert!(message.contains("chaos.toml"), "{message}");
}

#[test]
fn project_file_may_link_to_a_file_inside_the_project() {
    let project = TempDir::new().unwrap();
    fs::write(project.path().join("real.toml"), "workers = 2\n").unwrap();
    std::os::unix::fs::symlink(
        project.path().join("real.toml"),
        project.path().join("chaos.toml"),
    )
    .unwrap();
    assert_eq!(load_settings(project.path()).unwrap().workers, Some(2));
}

#[test]
fn project_file_must_be_a_small_regular_file() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("chaos.toml")).unwrap();
    assert!(load_settings(dir.path()).is_err());
    let big = project_with(&format!("# {}\n", "x".repeat(70_000)));
    let message = load_settings(big.path()).unwrap_err().to_string();
    assert!(message.contains("64"), "{message}");
}

#[test]
fn user_file_may_be_a_link() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("work")).unwrap();
    fs::write(
        base.join("real.toml"),
        "allow_project_commands = true\nallowed_folders = []\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(base.join("real.toml"), base.join("config.toml")).unwrap();
    let user = load_user_settings_at(&base.join("work"), &base.join("config.toml"), None).unwrap();
    assert!(user.allow_project_commands);
}

/// A home folder with a work folder beside it, all real paths.
fn home_layout() -> (TempDir, PathBuf, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let home = base.join("home");
    fs::create_dir_all(home.join("notes")).unwrap();
    (tmp, base, home)
}

#[test]
fn the_default_is_never_the_root_folder() {
    let (_tmp, base, home) = home_layout();
    let user =
        load_user_settings_at(Path::new("/"), &base.join("absent.toml"), Some(&home)).unwrap();
    assert!(user.allowed_folders.is_empty());
}

#[test]
fn the_default_is_never_the_home_folder() {
    let (_tmp, base, home) = home_layout();
    let user = load_user_settings_at(&home, &base.join("absent.toml"), Some(&home)).unwrap();
    assert!(user.allowed_folders.is_empty());
}

#[test]
fn a_git_root_that_is_the_home_folder_gives_way_to_the_working_folder() {
    let (_tmp, base, home) = home_layout();
    crate::project::git::commit_everything(&home);
    let user =
        load_user_settings_at(&home.join("notes"), &base.join("absent.toml"), Some(&home)).unwrap();
    assert_eq!(user.allowed_folders, [home.join("notes")]);
}

#[test]
fn an_empty_git_folder_is_no_repository() {
    let (_tmp, base, home) = home_layout();
    fs::create_dir_all(home.join("code/.git")).unwrap();
    fs::create_dir_all(home.join("code/proj")).unwrap();
    let user = load_user_settings_at(
        &home.join("code/proj"),
        &base.join("absent.toml"),
        Some(&home),
    )
    .unwrap();
    assert_eq!(user.allowed_folders, [home.join("code/proj")]);
}

#[test]
fn a_gitdir_file_that_points_nowhere_is_no_repository() {
    let (_tmp, base, home) = home_layout();
    fs::create_dir_all(home.join("wt/sub")).unwrap();
    fs::write(home.join("wt/.git"), "gitdir: /nonexistent\n").unwrap();
    let user = load_user_settings_at(&home.join("wt/sub"), &base.join("absent.toml"), Some(&home))
        .unwrap();
    assert_eq!(user.allowed_folders, [home.join("wt/sub")]);
}

/// `HOME` can point elsewhere; a repository at the home in the user database is still
/// never the default.
#[test]
fn a_repository_at_the_database_home_is_not_the_default_when_home_points_elsewhere() {
    let (_tmp, base, home) = home_layout();
    crate::project::git::commit_everything(&home);
    fs::create_dir_all(base.join("other-home")).unwrap();
    let user =
        super::default_user_settings(&home.join("notes"), Some(&base.join("other-home")), || {
            Some(home.clone())
        })
        .unwrap();
    assert_eq!(user.allowed_folders, [home.join("notes")]);
}

#[test]
fn a_git_file_without_gitdir_is_no_repository() {
    let (_tmp, base, home) = home_layout();
    fs::create_dir_all(home.join("wt/sub")).unwrap();
    fs::write(home.join("wt/.git"), "not a worktree\n").unwrap();
    let user = load_user_settings_at(&home.join("wt/sub"), &base.join("absent.toml"), Some(&home))
        .unwrap();
    assert_eq!(user.allowed_folders, [home.join("wt/sub")]);
}

#[test]
fn the_default_is_never_a_parent_of_the_home_folder() {
    let (_tmp, base, home) = home_layout();
    let user = load_user_settings_at(&base, &base.join("absent.toml"), Some(&home)).unwrap();
    assert!(user.allowed_folders.is_empty());
}

#[test]
fn a_folder_inside_home_is_still_the_default() {
    let (_tmp, base, home) = home_layout();
    let user =
        load_user_settings_at(&home.join("notes"), &base.join("absent.toml"), Some(&home)).unwrap();
    assert_eq!(user.allowed_folders, [home.join("notes")]);
}

#[test]
fn an_explicit_home_entry_stays_valid() {
    let (_tmp, base, home) = home_layout();
    let file = user_file(
        &base,
        &format!("allowed_folders = [\"{}\"]\n", home.display()),
    );
    let user = load_user_settings_at(&home, &file, Some(&home)).unwrap();
    assert_eq!(user.allowed_folders, [home]);
}

#[test]
fn a_fifo_named_chaos_toml_does_not_hang() {
    let dir = TempDir::new().unwrap();
    let fifo = dir.path().join("chaos.toml");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let root = dir.path().to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(load_settings(&root)).ok());
    let result = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("load_settings hangs on a FIFO");
    assert!(result.unwrap_err().to_string().contains("regular file"));
}

#[test]
fn tests_entries_must_not_read_arguments_from_a_file() {
    let message = error_of("tests = [\"@args.txt\"]\n");
    assert!(message.contains("tests"), "{message}");
    assert!(message.contains("@"), "{message}");
}

fn no_lookup() -> Option<PathBuf> {
    None
}

#[test]
fn an_unknown_home_folder_allows_nothing_by_default() {
    let (_tmp, base, home) = home_layout();
    let file = base.join("absent.toml");
    for given in [None, Some(base.join("gone"))] {
        let user = load_user_settings_with(&home.join("notes"), &file, given.as_deref(), no_lookup)
            .unwrap();
        assert!(user.allowed_folders.is_empty(), "{given:?}");
    }
}

#[test]
fn an_unknown_home_folder_is_looked_up_elsewhere() {
    let (_tmp, base, home) = home_layout();
    let file = base.join("absent.toml");
    let found = || Some(home.clone());
    let user = load_user_settings_with(&base, &file, None, found).unwrap();
    assert!(
        user.allowed_folders.is_empty(),
        "the lookup says base is a parent of home"
    );
    let user = load_user_settings_with(&home.join("notes"), &file, None, found).unwrap();
    assert_eq!(user.allowed_folders, [home.join("notes")]);
}

#[test]
fn the_user_database_knows_a_home_folder() {
    assert!(passwd_home().is_some_and(|home| home.is_absolute()));
}

#[test]
fn the_user_file_is_found_when_home_is_not_set() {
    let from_database = || Some(PathBuf::from("/home/someone"));
    assert_eq!(
        config_path_from(None, None, from_database),
        Some(PathBuf::from("/home/someone/.config/chaos/config.toml"))
    );
    // HOME wins over the database, and XDG_CONFIG_HOME over both.
    let unused = || panic!("not asked");
    assert_eq!(
        config_path_from(None, Some("/h".into()), unused),
        Some(PathBuf::from("/h/.config/chaos/config.toml"))
    );
    assert_eq!(
        config_path_from(Some("/x".into()), Some("/h".into()), unused),
        Some(PathBuf::from("/x/chaos/config.toml"))
    );
    assert_eq!(config_path_from(None, None, || None), None);
}

#[test]
fn a_relative_home_is_not_used_for_the_user_file() {
    let from_database = || Some(PathBuf::from("/home/someone"));
    assert_eq!(
        config_path_from(None, Some("relative/home".into()), from_database),
        Some(PathBuf::from("/home/someone/.config/chaos/config.toml"))
    );
}

#[test]
fn the_runner_can_be_chosen() {
    for (name, expected) in [
        ("pytest", None),
        ("phpunit", None),
        ("vitest", Some(RunnerKind::Vitest)),
        ("jest", Some(RunnerKind::Jest)),
    ] {
        let dir = project_with(&format!("runner = \"{name}\"\n"));
        assert_eq!(load_settings(dir.path()).unwrap().runner, expected);
    }
    let message = error_of("runner = \"mocha\"\n");
    assert!(
        message.contains("\"pytest\", \"vitest\", \"jest\" or \"phpunit\""),
        "{message}"
    );
}

#[test]
fn a_project_cannot_choose_node() {
    let message = error_of("node = \"tools/node\"\n");
    assert!(
        message.contains("`node` cannot be set in a project"),
        "{message}"
    );
}

#[test]
fn the_user_file_can_name_node() {
    let tmp = TempDir::new().unwrap();
    let home = Path::new("/home/someone");
    let file = user_file(tmp.path(), "node = \"~/.nvm/bin/node\"\n");
    assert_eq!(
        load_user_node_at(&file, Some(home)).unwrap(),
        Some(home.join(".nvm/bin/node"))
    );
    // The other settings of that file are still read.
    assert!(load_user_settings_at(tmp.path(), &file, None).is_ok());
    let file = user_file(tmp.path(), "node = \"/opt/node\"\n");
    assert_eq!(
        load_user_node_at(&file, None).unwrap(),
        Some(PathBuf::from("/opt/node"))
    );
    for relative in ["node", "bin/node", ""] {
        let file = user_file(tmp.path(), &format!("node = \"{relative}\"\n"));
        let message = load_user_node_at(&file, None).unwrap_err().to_string();
        assert!(message.contains("`node` must be an absolute"), "{message}");
    }
    let absent = tmp.path().join("absent.toml");
    assert_eq!(load_user_node_at(&absent, None).unwrap(), None);
}

#[test]
fn the_config_of_the_runner_can_be_set() {
    let dir = project_with("runner_config = \"../config/vitest.ts\"\n");
    let settings = load_settings(dir.path()).unwrap();
    let config = PathBuf::from("../config/vitest.ts");
    assert_eq!(settings.runner_config, Some(config));
    for wrong in ["", "/etc/vitest.ts"] {
        let message = error_of(&format!("runner_config = \"{wrong}\"\n"));
        assert!(
            message.contains("`runner_config` must be a path"),
            "{message}"
        );
    }
}

#[test]
fn a_project_cannot_turn_languages_off() {
    let message = error_of("languages_off = [\"typescript\"]\n");
    assert!(
        message.contains("`languages_off` cannot be set in a project"),
        "{message}"
    );
    assert!(message.contains("config.toml"), "{message}");
}

#[test]
fn the_user_file_can_turn_languages_off() {
    let tmp = TempDir::new().unwrap();
    let file = user_file(tmp.path(), "languages_off = [\"typescript\"]\n");
    let user = load_user_settings_at(tmp.path(), &file, None).unwrap();
    assert_eq!(user.languages_off, [Language::TypeScript]);
    let file = user_file(tmp.path(), "languages_off = [\"python\", \"typescript\"]\n");
    let user = load_user_settings_at(tmp.path(), &file, None).unwrap();
    assert_eq!(user.languages_off, [Language::Python, Language::TypeScript]);
    let file = user_file(tmp.path(), "allow_project_commands = true\n");
    let user = load_user_settings_at(tmp.path(), &file, None).unwrap();
    assert!(user.languages_off.is_empty());
}

#[test]
fn an_unknown_language_names_those_there_are() {
    let tmp = TempDir::new().unwrap();
    for name in ["javascript", "ruby", "Python"] {
        let file = user_file(tmp.path(), &format!("languages_off = [\"{name}\"]\n"));
        let message = load_user_settings_at(tmp.path(), &file, None)
            .unwrap_err()
            .to_string();
        assert!(message.contains("languages_off"), "{message}");
        assert!(message.contains(&format!("`{name}`")), "{message}");
        assert!(
            message.contains("`python`") && message.contains("`typescript`"),
            "{message}"
        );
    }
}

#[test]
fn only_the_user_file_can_name_php() {
    let message = error_of("php = \"tools/php\"\n");
    assert!(
        message.contains("`php` cannot be set in a project"),
        "{message}"
    );
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let file = user_file(
        tmp.path(),
        "php = \"~/bin/php\"\nlanguages_off = [\"php\"]\n",
    );
    let php = load_user_php_at(&file, Some(home)).unwrap();
    assert_eq!(php, Some(home.join("bin/php")));
    let user = load_user_settings_at(tmp.path(), &file, None).unwrap();
    assert_eq!(user.languages_off, [Language::Php]);
    let file = user_file(tmp.path(), "php = \"bin/php\"\n");
    let message = load_user_php_at(&file, None).unwrap_err().to_string();
    assert!(message.contains("`php` must be an absolute"), "{message}");
}

#[test]
fn features_are_names_or_all_of_them() {
    let read = |text: &str| load_settings(project_with(text).path()).unwrap().features;
    assert_eq!(read(""), Features::Default);
    assert_eq!(read("features = \"all\"\n"), Features::All);
    let named = ["x", "dep/y"].map(String::from).to_vec();
    assert_eq!(
        read("features = [\"x\", \"dep/y\"]\n"),
        Features::Named(named)
    );
    for wrong in [
        "\"x\"",
        "true",
        "[1]",
        "[\"\"]",
        "[\"--release\"]",
        "[\"x,y\"]",
        "[\"x y\"]",
    ] {
        let message = error_of(&format!("features = {wrong}\n"));
        assert!(
            message.contains(
                "`features` must be a list of the names of features, or the text \"all\""
            ),
            "{message}"
        );
    }
}

#[test]
fn only_the_user_file_can_name_cargo() {
    let message = error_of("cargo = \"tools/cargo\"\n");
    assert!(
        message.contains("`cargo` cannot be set in a project"),
        "{message}"
    );
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let text = "cargo = \"~/.cargo/bin/cargo\"\nlanguages_off = [\"rust\"]\n";
    let file = user_file(home, text);
    let cargo = load_user_cargo_at(&file, Some(home)).unwrap();
    assert_eq!(cargo, Some(home.join(".cargo/bin/cargo")));
    let user = load_user_settings_at(home, &file, None).unwrap();
    assert_eq!(user.languages_off, [Language::Rust]);
}
