use super::*;
use crate::config::UserSettings;
use crate::host::HostCheck;
use crate::project::{Language, locate, open_project};
use std::fs;
use std::os::unix::fs::symlink;
use tempfile::TempDir;

struct Fixture {
    _tmp: TempDir,
    base: PathBuf,
}

const PHPUNIT: &str = "12.5.51";

impl Fixture {
    /// The project `repo` with PHPUnit and the package `repo/packages/pkg`, and a PHP on the path.
    fn new() -> Fixture {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let f = Fixture { _tmp: tmp, base };
        f.write("repo/composer.json", "{}");
        f.install("repo/vendor", PHPUNIT);
        f.write("repo/src/Price.php", "<?php\n");
        f.write("repo/packages/pkg/composer.json", "{}");
        f.write("repo/packages/pkg/src/A.php", "<?php\n");
        f.php("bin", "8.3.6");
        f
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.base.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn install(&self, vendor: &str, version: &str) -> PathBuf {
        let packages = format!("{{\"name\": \"phpunit/phpunit\", \"version\": \"{version}\"}}");
        self.installed(vendor, &format!("{{\"packages\": [{packages}]}}"));
        self.write(&format!("{vendor}/phpunit/phpunit/phpunit"), "<?php\n")
    }

    fn installed(&self, vendor: &str, json: &str) {
        self.write(&format!("{vendor}/composer/installed.json"), json);
    }

    /// A PHP in `folder` that says that it is itself.
    fn php(&self, folder: &str, version: &str) -> PathBuf {
        let link = self.base.join(folder).join("php");
        self.php_that_is(folder, "fake_php.sh", version, &link, "[]")
    }

    fn php_that_is(
        &self,
        folder: &str,
        script: &str,
        version: &str,
        binary: &Path,
        extensions: &str,
    ) -> PathBuf {
        let dir = self.base.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let link = dir.join("php");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        symlink(fixtures.join(script), &link).unwrap();
        let answer = format!(
            "Warning: from an extension\n\nchaos-php\n{version}\n{{\"binary\": \"{}\", \"ini\": \"/etc/php.ini\", \"more\": \"/etc/a.ini,\\n/etc/b.ini\\n\", \"extensions\": {extensions}}}\n",
            binary.display()
        );
        fs::write(dir.join("php.answer"), answer).unwrap();
        link
    }

    fn project(&self, root: &str, file: &str) -> Project {
        Project {
            copy_root: self.base.join("repo"),
            root: self.base.join(root),
            file: self.base.join(file),
            python: PathBuf::new(),
            python_version: (0, 0),
            pytest_version: (0, 0),
            plugins: vec![],
            notes: vec![],
        }
    }

    fn path(&self, folders: &[&str]) -> PhpSource {
        let folders = folders.iter().map(|f| self.base.join(f));
        PhpSource {
            path: Some(std::env::join_paths(folders).unwrap()),
            configured: None,
        }
    }

    fn find_from(&self, source: &PhpSource) -> Result<Runner, SetupError> {
        let project = self.project("repo", "repo/src/Price.php");
        find_runner_with(
            &project,
            &Settings::default(),
            source,
            Duration::from_secs(20),
        )
    }

    fn find(&self) -> Result<Runner, SetupError> {
        self.find_from(&self.path(&["bin"]))
    }

    fn error(&self) -> String {
        self.find().unwrap_err().to_string()
    }

    /// For the file in the package.
    fn find_package(&self) -> Result<Runner, SetupError> {
        let project = self.project("repo/packages/pkg", "repo/packages/pkg/src/A.php");
        let source = self.path(&["bin"]);
        find_runner_with(
            &project,
            &Settings::default(),
            &source,
            Duration::from_secs(20),
        )
    }

    fn open(&self, file: &str, allowed: &[&str]) -> Result<Project, SetupError> {
        let user = UserSettings {
            allowed_folders: allowed.iter().map(|f| self.base.join(f)).collect(),
            allow_project_commands: false,
            languages_off: vec![],
            host: HostCheck::default(),
        };
        let location = locate(&self.base.join(file), &user)?;
        assert_eq!(location.language, Language::Php);
        open_project(location, &Settings::default(), &user)
    }
}

#[test]
fn the_runner_of_a_project_is_found() {
    let f = Fixture::new();
    let runner = f.find().unwrap();
    let repo = f.base.join("repo");
    assert_eq!(
        runner,
        Runner {
            php: f.base.join("bin/php"),
            php_version: (8, 3),
            phpunit: repo.join("vendor/phpunit/phpunit/phpunit"),
            phpunit_version: (12, 5, 51),
            config: None,
            root: repo.clone(),
            said: runner.said.clone(),
        }
    );
    // One process, started outside the project.
    let starts = fs::read_to_string(f.base.join("bin/php.starts")).unwrap();
    assert_eq!(starts.lines().count(), 1, "{starts}");
    assert!(!starts.contains(repo.to_str().unwrap()), "{starts}");
}

#[test]
fn the_config_is_the_first_that_phpunit_would_take() {
    let f = Fixture::new();
    for name in ["phpunit.xml.dist", "phpunit.dist.xml", "phpunit.xml"] {
        let file = f.write(&format!("repo/{name}"), "<phpunit/>");
        assert_eq!(f.find().unwrap().config, Some(file));
    }
    let set = |config: &str| {
        let settings = Settings {
            runner_config: Some(PathBuf::from(config)),
            ..Settings::default()
        };
        let project = f.project("repo", "repo/src/Price.php");
        find_runner_with(
            &project,
            &settings,
            &f.path(&["bin"]),
            Duration::from_secs(20),
        )
    };
    let file = f.write("repo/build/unit.xml", "<phpunit/>");
    assert_eq!(set("build/unit.xml").unwrap().config, Some(file));
    f.write("outside.xml", "<phpunit/>");
    for bad in ["build/none.xml", "../outside.xml"] {
        let error = set(bad).unwrap_err().to_string();
        assert!(error.contains("`runner_config` must be a file"), "{error}");
        assert!(error.contains(bad), "{error}");
    }
}

/// The tests of a package run from the folder that is set up for them.
#[test]
fn a_package_uses_the_phpunit_of_a_folder_above() {
    let f = Fixture::new();
    let repo = f.base.join("repo");
    let top = f.write("repo/phpunit.xml", "<phpunit/>");
    let runner = f.find_package().unwrap();
    assert_eq!((runner.root, runner.config), (repo.clone(), Some(top)));
    // Its own config, and still the PHPUnit above.
    let own = f.write("repo/packages/pkg/phpunit.xml.dist", "<phpunit/>");
    let runner = f.find_package().unwrap();
    let package = repo.join("packages/pkg");
    assert_eq!((runner.root, runner.config), (package.clone(), Some(own)));
    assert_eq!(runner.phpunit, repo.join("vendor/phpunit/phpunit/phpunit"));
    assert_eq!(runner.phpunit_version, (12, 5, 51));
    // Its own PHPUnit.
    let script = f.install("repo/packages/pkg/vendor", "13.0.0-RC1");
    let error = f.find_package().unwrap_err().to_string();
    assert!(error.contains("needs PHP 8.4 or newer"), "{error}");
    assert!(error.contains("13.0.0-RC1"), "{error}");
    f.php("newer", "8.4.1");
    let project = f.project("repo/packages/pkg", "repo/packages/pkg/src/A.php");
    let settings = Settings::default();
    let source = f.path(&["newer"]);
    let runner = find_runner_with(&project, &settings, &source, Duration::from_secs(20)).unwrap();
    assert_eq!((runner.root, runner.phpunit), (package, script));
    assert_eq!(runner.phpunit_version, (13, 0, 0));
}

#[test]
fn composer_can_install_in_another_folder() {
    let f = Fixture::new();
    fs::remove_dir_all(f.base.join("repo/vendor")).unwrap();
    f.write(
        "repo/composer.json",
        "{\"config\": {\"vendor-dir\": \"./lib/packages\"}}",
    );
    let script = f.install("repo/lib/packages", PHPUNIT);
    assert_eq!(f.find().unwrap().phpunit, script);
    f.write(
        "repo/composer.json",
        "{\"config\": {\"vendor-dir\": \"../shared\"}}",
    );
    f.install("shared", PHPUNIT);
    let error = f.error();
    assert!(error.contains("outside"), "{error}");
    // A `vendor` that is a link leads there too.
    f.write("repo/composer.json", "{}");
    symlink("../shared", f.base.join("repo/vendor")).unwrap();
    let error = f.error();
    let shared = f.base.join("shared").display().to_string();
    assert!(error.contains(&shared), "{error}");
}

#[test]
fn a_project_without_phpunit_says_how_to_install_it() {
    let f = Fixture::new();
    fs::remove_dir_all(f.base.join("repo/vendor")).unwrap();
    let error = f.error();
    assert!(error.contains("PHPUnit is not installed"), "{error}");
    assert!(error.contains("composer install"), "{error}");
    fs::remove_file(f.base.join("repo/composer.json")).unwrap();
    let error = f.error();
    assert!(error.contains("no composer.json"), "{error}");
    f.write("repo/composer.json", "{");
    let error = f.error();
    assert!(error.contains("repo/composer.json"), "{error}");
}

#[test]
fn another_version_of_phpunit_is_refused() {
    let f = Fixture::new();
    for found in ["11.5.2", "14.0.0", "dev-main", ""] {
        f.install("repo/vendor", found);
        let error = f.error();
        let shown = if found.is_empty() { "without" } else { found };
        assert!(error.contains(shown), "{error}");
        assert!(error.contains("PHPUnit 12 and 13"), "{error}");
        assert!(error.contains("PHP 8.3 to 8.6"), "{error}");
    }
    let error = f.error();
    assert!(
        error.contains("composer require --dev phpunit/phpunit:^12 --with-all-dependencies"),
        "{error}"
    );
    assert!(error.contains(&f.base.join("repo").display().to_string()));
    f.install("repo/vendor", "v12.5.x-dev");
    assert_eq!(f.find().unwrap().phpunit_version, (12, 5, 0));
    for branch in ["12.x-dev", "12"] {
        f.install("repo/vendor", branch);
        assert_eq!(f.find().unwrap().phpunit_version, (12, 0, 0), "{branch}");
    }
    // As the first Composer wrote it.
    f.installed(
        "repo/vendor",
        "[{\"name\": \"phpunit/phpunit\", \"version\": \"12.1.2\"}]",
    );
    assert_eq!(f.find().unwrap().phpunit_version, (12, 1, 2));
}

#[test]
fn runners_on_top_of_phpunit_are_refused_by_name() {
    let f = Fixture::new();
    for (package, name) in [
        ("pestphp/pest", "Pest"),
        ("codeception/codeception", "Codeception"),
    ] {
        f.installed(
            "repo/vendor",
            &format!(
                "{{\"packages\": [{{\"name\": \"phpunit/phpunit\", \"version\": \"12.5.1\"}}, {{\"name\": \"{package}\", \"version\": \"4.0.0\"}}]}}"
            ),
        );
        let error = f.error();
        assert!(error.contains(&format!("has {name} installed")), "{error}");
        let remove = format!("composer remove --dev {package}");
        assert!(error.contains(&remove), "{error}");
    }
}

#[test]
fn another_version_of_php_is_refused() {
    let f = Fixture::new();
    for (version, is_fine) in [
        ("5.6.40", false),
        ("8.2.30", false),
        ("8.3.0", true),
        ("8.6.0RC1", true),
        ("8.7.0-dev", false),
        ("9.0.0", false),
    ] {
        f.php(version, version);
        let found = f.find_from(&f.path(&[version]));
        if is_fine {
            assert!(found.is_ok(), "{version}: {found:?}");
            continue;
        }
        let error = found.unwrap_err().to_string();
        assert!(error.contains(&format!("is PHP {version},")), "{error}");
        assert!(error.contains("PHP 8.3 to 8.6"), "{error}");
        assert!(error.contains("`php`"), "{error}");
    }
}

#[test]
fn a_php_in_the_project_is_not_used() {
    let f = Fixture::new();
    f.php("repo/tools", "8.4.0");
    f.php("elsewhere/vendor/bin", "8.4.0");
    let own = ["repo/tools", "elsewhere/vendor/bin"];
    let error = f.find_from(&f.path(&own)).unwrap_err().to_string();
    assert!(error.contains("PHP was not found"), "{error}");
    assert!(error.contains("Install PHP 8.3 to 8.6"), "{error}");
    // Nor through a link from outside.
    fs::create_dir_all(f.base.join("linked")).unwrap();
    symlink(f.base.join("repo/tools/php"), f.base.join("linked/php")).unwrap();
    assert!(f.find_from(&f.path(&["linked"])).is_err());
    let runner = f
        .find_from(&f.path(&["repo/tools", "linked", "bin"]))
        .unwrap();
    assert_eq!(runner.php, f.base.join("bin/php"));
    // The user's own setting goes before the path.
    let chosen = f.php("chosen", "8.5.0");
    let source = PhpSource {
        configured: Some(chosen.clone()),
        ..f.path(&["bin"])
    };
    assert_eq!(f.find_from(&source).unwrap().php, chosen);
}

#[test]
fn what_stands_in_front_of_php_is_passed_over_unless_php_needs_it() {
    let f = Fixture::new();
    let real = f.php("real", "8.3.6");
    f.php_that_is("shims", "fake_node.sh", "8.3.6", &real, "[]");
    assert_eq!(f.find_from(&f.path(&["shims"])).unwrap().php, real);
    let more = "{\"redis\": \"6.0\"}";
    let wrapper = f.php_that_is("wrapper", "fake_node.sh", "8.3.6", &real, more);
    assert_eq!(f.find_from(&f.path(&["wrapper"])).unwrap().php, wrapper);
    let set = "[], \"settings\": \"another memory_limit\"";
    let wrapper = f.php_that_is("sets", "fake_node.sh", "8.3.6", &real, set);
    assert_eq!(f.find_from(&f.path(&["sets"])).unwrap().php, wrapper);
    // One that runs PHP in a container.
    let nowhere = Path::new("/nowhere/bin/php");
    f.php_that_is("docker", "fake_node.sh", "8.3.6", nowhere, "[]");
    let error = f.find_from(&f.path(&["docker"])).unwrap_err().to_string();
    assert!(error.contains("/nowhere/bin/php"), "{error}");
}

/// With the real PHP: `-d memory_limit=77M` shows in nothing but that setting.
#[test]
fn a_real_php_keeps_the_settings_that_a_wrapper_gives_it() {
    let f = Fixture::new();
    let wrapper = f.base.join("wrapper/php");
    fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    let script = "tests/fixtures/php_with_settings.sh";
    symlink(Path::new(env!("CARGO_MANIFEST_DIR")).join(script), &wrapper).unwrap();
    assert_eq!(f.find_from(&f.path(&["wrapper"])).unwrap().php, wrapper);
}

#[test]
fn a_php_that_does_not_answer_is_an_error() {
    let f = Fixture::new();
    f.write("bin/php.sleep", "");
    let project = f.project("repo", "repo/src/Price.php");
    let (settings, source) = (Settings::default(), f.path(&["bin"]));
    let error = find_runner_with(&project, &settings, &source, Duration::from_millis(300));
    let error = error.unwrap_err().to_string();
    assert!(error.contains("did not answer"), "{error}");
}

#[test]
fn the_real_php_tells_all_of_it_at_once() {
    let path = std::env::var_os("PATH");
    let program = php_on_path(path.as_deref(), &[]).expect("PHP is needed for this test");
    let php = ask_php(&program, Duration::from_secs(20)).unwrap();
    assert!(php.version >= (8, 3));
    assert!(php.extensions.contains_key("json"), "{php:?}");
    assert!(php.ini_files.iter().all(|file| file.is_file()), "{php:?}");
}

/// Outside git the copy is only the folder of the package.
#[test]
fn a_phpunit_above_the_copy_widens_it_when_allowed() {
    let f = Fixture::new();
    let file = "repo/packages/pkg/src/A.php";
    let repo = f.base.join("repo");
    let project = f.open(file, &["repo"]).unwrap();
    assert_eq!(project.copy_root, repo);
    assert_eq!(project.root, repo.join("packages/pkg"));
    let notes = project.notes.join("\n");
    assert!(
        notes.contains(&format!("{} is copied, because", repo.display())),
        "{notes}"
    );
    assert!(
        find_runner_with(
            &project,
            &Settings::default(),
            &f.path(&["bin"]),
            Duration::from_secs(20)
        )
        .is_ok()
    );

    let error = f.open(file, &["repo/packages"]).unwrap_err().to_string();
    assert!(
        error.contains(&format!("Add {} to allowed_folders", repo.display())),
        "{error}"
    );
    // With its own nothing is needed from above.
    f.install("repo/packages/pkg/vendor", PHPUNIT);
    let project = f.open(file, &["repo/packages"]).unwrap();
    assert_eq!(project.copy_root, repo.join("packages/pkg"));
    assert!(project.notes.is_empty(), "{:?}", project.notes);
}

#[test]
fn what_exclude_keeps_out_of_the_copy_is_named() {
    let f = Fixture::new();
    f.write("repo/build/phpunit.xml", "<phpunit/>");
    let find = |exclude: &str, config: Option<&str>| {
        let settings = Settings {
            exclude: vec![exclude.to_string()],
            runner_config: config.map(PathBuf::from),
            ..Settings::default()
        };
        let project = f.project("repo", "repo/src/Price.php");
        let source = f.path(&["bin"]);
        find_runner_with(&project, &settings, &source, Duration::from_secs(20))
    };
    let set = Some("build/phpunit.xml");
    for (exclude, config, named) in [
        ("vendor", None, "repo/vendor/phpunit/phpunit/phpunit"),
        (
            "phpunit/phpunit",
            None,
            "repo/vendor/phpunit/phpunit/phpunit",
        ),
        ("composer", None, "repo/vendor/composer"),
        ("build", set, "repo/build/phpunit.xml"),
    ] {
        let error = find(exclude, config).unwrap_err().to_string();
        assert!(error.contains(named), "{exclude}: {error}");
        assert!(error.contains("`exclude`"), "{error}");
        assert!(error.contains("repo/chaos.toml"), "{error}");
        assert!(error.contains(&format!("[{exclude}]")), "{error}");
    }
    assert!(find("build", None).is_ok());
    f.write("repo/phpunit.xml", "<phpunit/>");
    let error = find("phpunit.xml", None).unwrap_err().to_string();
    assert!(error.contains("repo/phpunit.xml"), "{error}");
}
