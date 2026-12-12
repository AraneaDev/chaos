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
    assert_eq!(settings.time_limit, Duration::from_secs(300));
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
    fs::create_dir_all(base.join("repo/.git")).unwrap();
    fs::create_dir_all(base.join("repo/sub")).unwrap();
    let user =
        load_user_settings_at(&base.join("repo/sub"), &base.join("absent.toml"), None).unwrap();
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
