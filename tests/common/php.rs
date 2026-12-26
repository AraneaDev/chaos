//! A small PHP project with the real PHPUnit.

use chaos::config::{Settings, UserSettings};
use chaos::project::{Project, locate, open_project};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// An autoloader as Composer makes one: `App\` is in `src`, and `Tests\` in `tests`.
pub const BOOTSTRAP: &str = r#"<?php
spl_autoload_register(static function (string $class): void {
    foreach (['App\\' => 'src/', 'Tests\\' => 'tests/'] as $begin => $folder) {
        $file = __DIR__ . '/' . $folder . str_replace('\\', '/', substr($class, strlen($begin))) . '.php';
        if (str_starts_with($class, $begin) && is_file($file)) {
            require $file;
        }
    }
});
"#;

/// Which PHPUnit to test with: 12, or what `CHAOS_TEST_PHPUNIT` says.
pub fn major() -> u32 {
    std::env::var("CHAOS_TEST_PHPUNIT").map_or(12, |major| major.parse().unwrap())
}

/// Writes these files into `repo`, with a `composer.json` and PHPUnit in `vendor`.
pub fn write(repo: &Path, files: &[(&str, &str)]) {
    for (name, text) in [("composer.json", "{}")].iter().chain(files) {
        let path = repo.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    if repo.join("vendor").exists() {
        return;
    }
    let mut copy = Command::new("cp");
    copy.arg("-R").arg(super::phpunit_vendor(major()));
    assert!(copy.arg(repo.join("vendor")).status().unwrap().success());
}

/// `phpunit.xml` for the tests in `tests`, with `BOOTSTRAP` as `bootstrap.php`. The limit keeps a
/// test that goes wrong from taking all memory of the machine.
pub fn config(attributes: &str, more: &str) -> String {
    format!(
        "<phpunit bootstrap=\"bootstrap.php\" {attributes}><testsuites><testsuite name=\"all\">\
         <directory>tests</directory></testsuite></testsuites>\
         <php><ini name=\"memory_limit\" value=\"256M\"/></php>{more}</phpunit>"
    )
}

/// The project of `file`, a whole path below `allowed`.
pub fn open(file: &Path, allowed: &Path, settings: &Settings) -> Project {
    let user = user(allowed);
    let location = locate(file, &user).unwrap();
    open_project(location, settings, &user).unwrap()
}

pub fn user(allowed: &Path) -> UserSettings {
    UserSettings {
        allowed_folders: vec![PathBuf::from(allowed)],
        allow_project_commands: false,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    }
}
