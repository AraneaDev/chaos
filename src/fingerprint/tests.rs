use super::*;
use crate::mutant::Mutator;
use crate::runs::{Limit, SavedMutant, VERSION};
use crate::rust::cargo::{Features, Workspace};
use std::os::unix::fs::symlink;

fn key(number: u32) -> MutantKey {
    MutantKey {
        function: "f".into(),
        statement: "return a+b".into(),
        mutator: Mutator::Arithmetic,
        original: "a+b".into(),
        replacement: "a-b".into(),
        occurrence: number,
        of: 9,
    }
}

fn every_result() -> Vec<SavedResult> {
    vec![
        SavedResult::Killed { test: "t".into() },
        SavedResult::Survived { tests_run: 2 },
        SavedResult::NotReached,
        SavedResult::TimedOut,
        SavedResult::NotMeasured { reason: "a".into() },
        SavedResult::NotRun { reason: "b".into() },
        SavedResult::CouldNotBeSwitched { reason: "c".into() },
        SavedResult::Ignored { reason: "d".into() },
    ]
}

fn run(id: &str, results: Vec<SavedResult>) -> SavedRun {
    let mutants = results
        .into_iter()
        .zip(1..)
        .map(|(result, number)| SavedMutant {
            number,
            key: key(number),
            line: 1,
            result,
            measured_in: None,
        });
    SavedRun {
        version: VERSION,
        source: None,
        covered: 0,
        id: id.parse().unwrap(),
        saved_at: 0,
        root: "/p".into(),
        file: "/p/a.py".into(),
        strings: false,
        mutations_off: Vec::new(),
        partial: false,
        left_tests_out: false,
        complete: true,
        limit: Limit::default(),
        fingerprint: Some("f".into()),
        notes: Vec::new(),
        test_files_left_out: 0,
        test_files_not_tried: 0,
        no_test_loads_file: false,
        failing_tests: Vec::new(),
        unreliable_tests: Vec::new(),
        still_running: None,
        mutants: mutants.collect(),
        skipped: None,
    }
}

/// The numbers of the changes that `runs` give a result for.
fn numbers(runs: &[SavedRun]) -> Vec<u32> {
    let mut numbers: Vec<u32> = reusable(runs).keys().map(|k| k.occurrence).collect();
    numbers.sort_unstable();
    numbers
}

#[test]
fn a_partial_run_gives_only_its_kills() {
    let mut partial = run("aaaaaa", every_result());
    partial.partial = true;
    // Killed, and could not be switched, which is no test result.
    assert_eq!(numbers(&[partial]), [1, 7]);
    let mut left_out = run("aaaaaa", every_result());
    left_out.left_tests_out = true;
    assert_eq!(numbers(&[left_out]), [1, 7]);
    // A whole run gives what it missed too, and never a time-out or what said nothing.
    assert_eq!(numbers(&[run("aaaaaa", every_result())]), [1, 2, 3, 7]);
}

/// Also from a run that stopped early: the build was over then.
#[test]
fn what_the_build_says_is_used_again_unless_the_time_was_up() {
    use crate::rust::build as reasons;
    let of_this_run = crate::rust::schedule::OF_THIS_RUN.map(|reason| (reason, false));
    let others = [
        (reasons::NOT_WITH_OTHERS, true),
        (reasons::NOT_TRIED, true),
        (reasons::NO_SWITCH_HERE, true),
        (reasons::NOT_COMPILED_HERE, true),
        ("a failed assert shows its code", true),
        ("in an assert with too much code in it", true),
        ("in the head of something with too much code in it", true),
        ("a switch would change a copy here", true),
        (
            "in code that would be there too many times, once for each change in it",
            true,
        ),
        (reasons::CAN_BE_REFUSED, false),
        (reasons::NO_TIME_TO_TRY, false),
        (reasons::NO_EDIT_SEEN, false),
        (crate::schedule::reason::LOST_PROCESS, false),
        (crate::schedule::reason::TIME_UP, false),
        (crate::schedule::reason::FAILED_ONCE, false),
        (crate::schedule::reason::OTHER_CAUSE, false),
        (crate::schedule::reason::UNRELIABLE, false),
        (crate::schedule::reason::ALSO_UNRELIABLE, false),
        (crate::schedule::reason::NO_MEMORY, false),
        (crate::schedule::reason::UNFINISHED, false),
        (crate::schedule::reason::RINGS_LEFT_OUT, false),
    ];
    for (reason, is_used) in others.into_iter().chain(of_this_run) {
        let result = SavedResult::NotMeasured {
            reason: reason.into(),
        };
        let mut run = run("aaaaaa", vec![result]);
        for partial in [false, true] {
            run.partial = partial;
            let expected: &[u32] = if is_used { &[1] } else { &[] };
            assert_eq!(numbers(std::slice::from_ref(&run)), expected, "{reason}");
        }
    }
}

#[test]
fn the_newest_result_that_may_be_used_counts_and_names_the_run_that_measured_it() {
    let killed = || vec![SavedResult::Killed { test: "t".into() }];
    let survived = || vec![SavedResult::Survived { tests_run: 1 }];
    // Run 1 caught it, run 2 (`--fresh`) did not, and run 3 had that miss from run 2.
    let first = run("aaaaaa", killed());
    let second = run("bbbbbb", survived());
    let mut third = run("cccccc", survived());
    third.mutants[0].measured_in = Some("bbbbbb".parse().unwrap());
    for runs in [
        vec![second.clone(), first.clone()],
        vec![third, second.clone(), first.clone()],
    ] {
        let earlier = &reusable(&runs)[&key(1)];
        assert_eq!(earlier.result, SavedResult::Survived { tests_run: 1 });
        assert_eq!(earlier.run.to_string(), "bbbbbb");
    }
    // A newer miss that may not be used leaves the catch before it.
    let mut partial = second;
    partial.partial = true;
    let earlier = &reusable(&[partial, first])[&key(1)];
    assert_eq!(earlier.result, SavedResult::Killed { test: "t".into() });
    assert_eq!(earlier.run.to_string(), "aaaaaa");
}

#[test]
fn a_reason_is_kept_once() {
    let first = reason("cannot be written here");
    let again = reason(&String::from("cannot be written here"));
    assert!(std::ptr::eq(first, again));
}

fn of_environment(vars: &[(&str, &str)]) -> String {
    let mut print = Print::new();
    let vars = vars
        .iter()
        .map(|(n, v)| (OsString::from(n), OsString::from(v)));
    print.environment(vars);
    print.finish()
}

#[test]
fn only_variables_of_the_terminal_do_not_count() {
    let base = of_environment(&[("PATH", "/bin"), ("HOME", "/h")]);
    assert_eq!(base, of_environment(&[("HOME", "/h"), ("PATH", "/bin")]));
    let terminal = [
        ("PATH", "/bin"),
        ("HOME", "/h"),
        ("TERM_PROGRAM", "x"),
        ("COLUMNS", "80"),
        ("SSH_TTY", "/dev/pts/1"),
        ("CLAUDECODE", "1"),
        ("PWD", "/somewhere"),
        ("INVOCATION_ID", "4043233c95494d748093e10ddc4fd92a"),
    ];
    assert_eq!(base, of_environment(&terminal));
    for other in [
        ("PATH", "/usr/bin"),
        ("PYTHONHASHSEED", "0"),
        ("TZ", "UTC"),
        ("RUSTFLAGS", "-C opt-level=1"),
        ("RUSTDOCFLAGS", "--test-threads=1"),
        ("CARGO_ENCODED_RUSTFLAGS", "--cfg=a"),
        ("CARGO_PROFILE_DEV_OPT_LEVEL", "1"),
        ("CARGO_BUILD_TARGET", "x"),
        ("CARGO_BUILD_RUSTFLAGS", "--cfg=a"),
    ] {
        let vars = [("PATH", "/bin"), ("HOME", "/h"), other];
        assert_ne!(base, of_environment(&vars), "{other:?}");
    }
}

struct Folder {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Folder {
    fn new() -> Folder {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("p");
        fs::create_dir_all(root.join("tests")).unwrap();
        fs::write(root.join("a.py"), "x = 1\n").unwrap();
        fs::write(root.join("tests/test_a.py"), "def test(): pass\n").unwrap();
        Folder { _tmp: tmp, root }
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// The part of the files, or `None`.
    fn files(&self, node: bool) -> Option<String> {
        let project = Project {
            copy_root: self.root.clone(),
            root: self.root.clone(),
            file: self.root.join("a.py"),
            python: PathBuf::new(),
            python_version: (0, 0),
            pytest_version: (0, 0),
            plugins: Vec::new(),
            notes: Vec::new(),
        };
        let mut print = Print::new();
        print.files(&project, &self.root, &Settings::default(), node, None)?;
        Some(print.finish())
    }
}

#[test]
fn every_file_of_the_copy_counts_and_nothing_else() {
    let folder = Folder::new();
    let before = folder.files(false).unwrap();
    for (rel, text) in [
        (".chaos/ignored.json", "{}"),
        ("__pycache__/a.pyc", "x"),
        (".git/HEAD", "ref: refs/heads/main\n"),
        ("node_modules/x/index.js", "x"),
    ] {
        folder.write(rel, text);
        assert_eq!(folder.files(false).unwrap(), before, "{rel}");
    }
    folder.write("tests/conftest.py", "X = 1\n");
    let with_helper = folder.files(false).unwrap();
    assert_ne!(with_helper, before);
    folder.write("tests/conftest.py", "X = 2\n");
    assert_ne!(folder.files(false).unwrap(), with_helper);
}

#[test]
fn what_cannot_be_read_gives_no_fingerprint() {
    let folder = Folder::new();
    let outside = folder.root.with_file_name("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("data.txt"), "1").unwrap();
    // A file outside counts by its content.
    symlink(outside.join("data.txt"), folder.root.join("data.txt")).unwrap();
    let before = folder.files(false).unwrap();
    fs::write(outside.join("data.txt"), "2").unwrap();
    assert_ne!(folder.files(false).unwrap(), before);
    // A folder outside would be too much to read.
    symlink(&outside, folder.root.join("data")).unwrap();
    assert_eq!(folder.files(false), None);
    fs::remove_file(folder.root.join("data")).unwrap();
    // A file that cannot be opened.
    use std::os::unix::fs::PermissionsExt;
    let secret = folder.root.join("secret.txt");
    fs::write(&secret, "s").unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&secret).is_err() {
        assert_eq!(folder.files(false), None);
    }
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(folder.files(false).is_some());
}

#[test]
fn above_the_limit_there_is_no_fingerprint() {
    let folder = Folder::new();
    let mut print = Print::new();
    let mut total = MOST_BYTES;
    assert_eq!(print.content(&folder.root.join("a.py"), &mut total), None);
    let mut total = 0;
    assert_eq!(
        print.content(&folder.root.join("a.py"), &mut total),
        Some(())
    );
    assert_eq!(total, 6);
}

#[test]
fn a_node_package_counts_by_its_version() {
    let folder = Folder::new();
    folder.write("package.json", "{}");
    let package = |version: &str| {
        let text = format!(r#"{{"name": "fake", "version": "{version}"}}"#);
        folder.write("node_modules/fake/package.json", &text);
        folder.write("node_modules/@scope/other/package.json", "{}");
        folder.files(true).unwrap()
    };
    let before = package("1.0.0");
    assert_eq!(package("1.0.0"), before);
    assert_ne!(package("1.0.1"), before);
    // A cache in there is no package.
    folder.write("node_modules/.vite/deps/x.js", "x");
    assert_eq!(package("1.0.1"), package("1.0.1"));
    folder.write("node_modules/.package-lock.json", "{\"a\": 1}");
    assert_ne!(package("1.0.1"), before);
}

#[test]
fn a_node_package_outside_the_copy_is_not_seen() {
    let folder = Folder::new();
    folder.write("package.json", "{}");
    let modules = folder.root.join("node_modules");
    fs::create_dir_all(&modules).unwrap();
    // Installed elsewhere, as the packages of a shared cache are: seen by its version.
    let installed = folder.root.with_file_name("cache/node_modules/fake");
    fs::create_dir_all(&installed).unwrap();
    fs::write(installed.join("package.json"), r#"{"version": "1.0.0"}"#).unwrap();
    symlink(&installed, modules.join("fake")).unwrap();
    // Of the project itself, as a workspace package.
    folder.write("packages/own/package.json", "{}");
    symlink("../packages/own", modules.join("own")).unwrap();
    assert!(folder.files(true).is_some());
    // A `file:` dependency or `npm link`: code whose edits no version shows.
    let outside = folder.root.with_file_name("lib");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("package.json"), r#"{"version": "1.0.0"}"#).unwrap();
    symlink(&outside, modules.join("lib")).unwrap();
    assert_eq!(folder.files(true), None);
    fs::remove_file(modules.join("lib")).unwrap();
    // The same in a scope.
    fs::create_dir_all(modules.join("@scope")).unwrap();
    symlink(&outside, modules.join("@scope/lib")).unwrap();
    assert_eq!(folder.files(true), None);
}

#[test]
fn a_package_is_installed_only_directly_in_node_modules_or_the_pnpm_store() {
    let folder = Folder::new();
    folder.write("package.json", "{}");
    let modules = folder.root.join("node_modules");
    fs::create_dir_all(&modules).unwrap();
    let shared = folder.root.with_file_name("shared");
    let place = |rel: &str| {
        let path = shared.join(rel);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("package.json"), r#"{"version": "1.0.0"}"#).unwrap();
        path
    };
    // Directly in a `node_modules`, in a scope there, and in the store of pnpm.
    symlink(place("node_modules/a"), modules.join("a")).unwrap();
    fs::create_dir_all(modules.join("@scope")).unwrap();
    symlink(place("node_modules/@scope/b"), modules.join("@scope/b")).unwrap();
    symlink(place("store/.pnpm/c@1.0.0/c"), modules.join("c")).unwrap();
    assert!(folder.files(true).is_some());
    // A `file:` dependency that only happens to sit below a folder of that name.
    symlink(place("node_modules/tools/lib"), modules.join("lib")).unwrap();
    assert_eq!(folder.files(true), None);
}

#[test]
fn python_loads_code_only_from_where_it_is_seen() {
    let folder = Folder::new();
    let base = folder.root.parent().unwrap();
    let prefix = base.join("prefix");
    for rel in ["prefix/lib/python3.14", "env/lib/site-packages", "src"] {
        fs::create_dir_all(base.join(rel)).unwrap();
    }
    let prefixes = [prefix.clone(), prefix.clone()];
    let places = Places {
        copy_root: &folder.root,
        prefixes: &prefixes,
    };
    assert_eq!(places.of(&prefix.join("lib/python3.14")), Place::Seen);
    assert_eq!(
        places.of(&base.join("env/lib/site-packages")),
        Place::Packages
    );
    assert_eq!(places.of(&folder.root), Place::Seen);
    assert_eq!(places.of(&base.join("nothing")), Place::Seen);
    assert_eq!(places.of(&base.join("src")), Place::Unseen);
}

#[test]
fn an_editable_install_outside_the_copy_is_not_seen() {
    let folder = Folder::new();
    let site = folder.root.with_file_name("site-packages");
    let info = site.join("own-1.0.dist-info");
    fs::create_dir_all(&info).unwrap();
    let mut print = Print::new();
    assert_eq!(print.packages(&site, &folder.root), Some(()));
    let url = |place: &Path| {
        let text = format!(
            r#"{{"url": "file://{}", "dir_info": {{"editable": true}}}}"#,
            place.display()
        );
        fs::write(info.join("direct_url.json"), text).unwrap();
    };
    url(&folder.root);
    assert_eq!(print.packages(&site, &folder.root), Some(()));
    url(&folder.root.with_file_name("other"));
    assert_eq!(print.packages(&site, &folder.root), None);
}

/// A PHP project with a package linked from outside, and a PHP that answers from a file.
struct PhpFolder {
    folder: Folder,
    base: PathBuf,
}

impl PhpFolder {
    fn new() -> PhpFolder {
        let folder = Folder::new();
        let base = folder.root.parent().unwrap().to_path_buf();
        let f = PhpFolder { folder, base };
        f.write("p/composer.json", "{}");
        f.write("p/composer.lock", "1");
        f.write("p/vendor/composer/installed.json", "{}");
        f.write("p/src/Price.php", "<?php\n");
        f.write("out/src/B.php", "<?php\n");
        fs::create_dir_all(f.base.join("p/vendor/acme")).unwrap();
        std::os::unix::fs::symlink("../../../out", f.base.join("p/vendor/acme/out")).unwrap();
        fs::create_dir_all(f.base.join("bin")).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_php.sh");
        std::os::unix::fs::symlink(script, f.base.join("bin/php")).unwrap();
        f.write("php.ini", "memory_limit=1G\n");
        f.answer("8.3.6", "6.0");
        f
    }

    fn write(&self, rel: &str, text: &str) {
        self.folder.write(&format!("../{rel}"), text);
    }

    fn answer(&self, version: &str, redis: &str) {
        self.answer_with(version, redis, "a");
    }

    fn answer_with(&self, version: &str, redis: &str, settings: &str) {
        let (php, ini) = (self.base.join("bin/php"), self.base.join("php.ini"));
        let answer = format!(
            "chaos-php\n{version}\n{{\"binary\": \"{}\", \"ini\": \"{}\", \"more\": \"\", \"around\": [\"{}\", \"after.php\"], \"include\": \".:{}\", \"settings\": \"{settings}\", \"extensions\": {{\"redis\": \"{redis}\"}}}}\n",
            php.display(),
            ini.display(),
            self.base.join("before.php").display(),
            self.base.join("lib").display()
        );
        self.write("bin/php.answer", &answer);
    }

    fn take(&self, exclude: &[&str]) -> Result<String, String> {
        let root = self.folder.root.clone();
        let project = Project {
            file: root.join("src/Price.php"),
            copy_root: root.clone(),
            root: root.clone(),
            python: PathBuf::new(),
            python_version: (0, 0),
            pytest_version: (0, 0),
            plugins: Vec::new(),
            notes: Vec::new(),
        };
        let runner = php::runner::Runner {
            php: self.base.join("bin/php"),
            php_version: (8, 3),
            phpunit: root.join("vendor/phpunit/phpunit/phpunit"),
            phpunit_version: (12, 5, 51),
            config: Some(root.join("phpunit.xml")).filter(|config| config.is_file()),
            root,
            said: php::runner::ask_php(&self.base.join("bin/php"), Duration::from_secs(20))
                .unwrap(),
        };
        let settings = Settings {
            exclude: exclude.iter().map(|e| e.to_string()).collect(),
            ..Settings::default()
        };
        fingerprint_php(&project, &settings, &runner)
    }
}

#[test]
fn what_php_runs_with_counts() {
    let f = PhpFolder::new();
    let mut last = f.take(&[]).unwrap();
    assert_eq!(f.take(&[]).unwrap(), last);
    let mut differs = |what: &str| {
        let now = f.take(&[]).unwrap();
        assert_ne!(now, last, "{what}");
        last = now;
    };
    f.answer("8.3.7", "6.0");
    differs("the version of PHP");
    f.answer("8.3.7", "6.1");
    differs("an extension");
    f.answer_with("8.3.7", "6.1", "b");
    differs("a setting that a wrapper gives");
    f.write("php.ini", "memory_limit=2G\n");
    differs("the php.ini");
    f.write("p/composer.lock", "2");
    differs("composer.lock");
    f.write("out/src/B.php", "<?php // new\n");
    differs("a package from outside, which is copied");
    // The copy does not have this.
    f.write("out/vendor/composer/installed.json", "{}");
    f.write("out/vendor/x.php", "<?php\n");
    assert_eq!(f.take(&[]).unwrap(), last);
}

#[test]
fn a_composer_lock_that_is_not_copied_counts_too() {
    let f = PhpFolder::new();
    let before = f.take(&["composer.lock"]).unwrap();
    f.write("p/composer.lock", "2");
    assert_ne!(f.take(&["composer.lock"]).unwrap(), before);
}

#[test]
fn what_php_runs_before_and_after_every_file_counts() {
    let f = PhpFolder::new();
    let mut last = f.take(&[]).unwrap();
    // The second one is found by the `include_path`.
    for file in ["before.php", "lib/after.php"] {
        for text in ["<?php // 1\n", "<?php // 2\n"] {
            f.write(file, text);
            let now = f.take(&[]).unwrap();
            assert_ne!(now, last, "{file}");
            last = now;
        }
    }
}

#[test]
fn what_phpunit_remembers_does_not_count() {
    let f = PhpFolder::new();
    let config = |text: &str| f.write("p/phpunit.xml", text);
    let check = |own: &[&str], others: &[&str]| {
        let before = f.take(&[]).unwrap();
        for file in own {
            f.write(&format!("p/{file}"), "1");
            assert_eq!(f.take(&[]).unwrap(), before, "{file}");
        }
        let mut last = before;
        for file in others {
            f.write(&format!("p/{file}"), "1");
            let now = f.take(&[]).unwrap();
            assert_ne!(now, last, "{file}");
            last = now;
        }
    };
    check(
        &[
            ".phpunit.result.cache",
            ".phpunit.cache/test-results",
            ".phpunit.cache/test-run-history",
            ".phpunit.cache/code-coverage/a",
        ],
        &[
            "tests/.phpunit.result.cache",
            "tests/.phpunit.cache/test-results",
            ".phpunit.cache/own.php",
            "cache/test-results",
        ],
    );
    config(
        "<!-- <phpunit cacheDirectory=\"no\"> -->\n<phpunit colors='true'\n cacheDirectory = './var/../store'>",
    );
    check(
        &["store/test-results", "store/code-coverage/a"],
        &["no/test-results", "store/data.php"],
    );
    // Also when it is a folder of the project.
    config("<phpunit cacheDirectory=\"src\"></phpunit>");
    check(&["src/test-results"], &["src/New.php"]);
}

/// A workspace of two packages, with a toolchain that only has to be there.
struct RustFolder {
    folder: Folder,
    base: PathBuf,
}

impl RustFolder {
    fn new() -> RustFolder {
        let folder = Folder::new();
        let base = folder.root.parent().unwrap().to_path_buf();
        let f = RustFolder { folder, base };
        for file in [
            "p/Cargo.toml",
            "p/Cargo.lock",
            "p/a/Cargo.toml",
            "p/a/src/lib.rs",
            "p/b/Cargo.toml",
            "p/b/src/lib.rs",
            "bin/cargo",
            "bin/rustc",
        ] {
            f.write(file, "");
        }
        f
    }

    fn write(&self, rel: &str, text: &str) {
        self.folder.write(&format!("../{rel}"), text);
    }

    fn take_with(&self, verbose: &str, features: &[&str]) -> Result<String, String> {
        let root = self.folder.root.clone();
        let project = Project {
            file: root.join("a/src/lib.rs"),
            copy_root: root.clone(),
            root: root.join("a"),
            python: PathBuf::new(),
            python_version: (0, 0),
            pytest_version: (0, 0),
            plugins: Vec::new(),
            notes: Vec::new(),
        };
        let features: Vec<String> = features.iter().map(|f| f.to_string()).collect();
        let settings = Settings {
            features: Features::Named(features),
            ..Settings::default()
        };
        let mut workspace = Workspace::for_tests(&root);
        workspace.toolchain.cargo = self.base.join("bin/cargo");
        workspace.toolchain.rustc = self.base.join("bin/rustc");
        workspace.toolchain.verbose = verbose.to_string();
        workspace.folder = root.join("a");
        workspace.members = vec![root.join("a"), root.join("b")];
        workspace.features = settings.features.clone();
        workspace.configs_above_cache = vec![self.base.join("k/.cargo/config.toml")];
        fingerprint_rust(&project, &workspace, &settings)
    }

    fn take(&self) -> Result<String, String> {
        self.take_with("rustc 1.94.1", &[])
    }
}

#[test]
fn what_is_ignored_in_any_package_of_the_workspace_does_not_count() {
    let f = RustFolder::new();
    let first = f.take().unwrap();
    f.write("p/a/.chaos/ignored.json", "[]");
    f.write("p/b/.chaos/ignored.json", "[]");
    assert_eq!(f.take().unwrap(), first);
    // One that is in no package is as any other file.
    f.write("p/c/.chaos/ignored.json", "[]");
    assert_ne!(f.take().unwrap(), first);
}

const FROM_ELSEWHERE: &str =
    "[[package]]\nname = \"d\"\nversion = \"1.0.0\"\nsource = \"registry+x\"\n";

#[test]
fn a_lock_without_packages_from_elsewhere_does_not_count() {
    let f = RustFolder::new();
    let first = f.take().unwrap();
    std::fs::remove_file(f.base.join("p/Cargo.lock")).unwrap();
    assert_eq!(f.take().unwrap(), first);
    f.write("p/Cargo.lock", "version = 4\n[[package]]\nname = \"a\"\n");
    assert_eq!(f.take().unwrap(), first);
    for text in [FROM_ELSEWHERE, "[[package"] {
        f.write("p/Cargo.lock", text);
        assert_ne!(f.take().unwrap(), first, "{text}");
    }
}

#[test]
fn a_program_that_a_config_file_names_counts() {
    let f = RustFolder::new();
    f.write("p/a/args", "");
    for (config, file) in [
        ("[target.x]\nrunner = \"tools/run a\"", "tools/run"),
        ("[target.x]\nrunner = [\"tools/run\"]", "tools/run"),
        (
            "[target.'cfg(unix)']\nrunner = \"tools/run a\"",
            "tools/run",
        ),
        (
            "[target.'cfg(unix)']\nrunner = [\"tools/run\"]",
            "tools/run",
        ),
        ("[target.x]\nlinker = \"tools/run\"", "tools/run"),
        ("[target.x]\nrunner = \"sh ../../tools/args\"", "tools/args"),
        (
            "[target.x]\nrunner = [\"sh\", \"-c=../../tools/args\"]",
            "tools/args",
        ),
    ] {
        f.write(file, "1");
        f.write(".cargo/config.toml", config);
        let first = f.take().unwrap();
        assert_eq!(f.take().unwrap(), first, "{config}");
        f.write(file, "more");
        assert_ne!(f.take().unwrap(), first, "{config}");
    }
}

#[test]
fn a_program_that_a_variable_names_counts() {
    use crate::rust::cargo::programs_of_variables;
    let f = RustFolder::new();
    f.write("tools/run", "");
    f.write("tools/args", "");
    let folder = f.base.join("p");
    let files = |name: &str, value: &str| {
        let variables = [(name.into(), value.into())].into_iter();
        let files = programs_of_variables(variables, &folder);
        let files = files.iter().map(|file| file.canonicalize().unwrap());
        files.collect::<Vec<_>>()
    };
    let (run, args) = (f.base.join("tools/run"), f.base.join("tools/args"));
    let both = [run.clone(), args];
    let line = format!("{} ../tools/args", run.display());
    assert_eq!(files("CARGO_TARGET_X_RUNNER", &line), both);
    assert_eq!(files("CARGO_TARGET_X_LINKER", "../tools/run"), both[..1]);
    assert_eq!(files("CARGO_TARGET_DIR", "../tools/run"), both[..0]);
    assert_eq!(files("CARGO_TARGET_X_LINKER", "sh").len(), 1);
}

#[test]
fn what_cargo_builds_with_counts() {
    let f = RustFolder::new();
    let first = f.take().unwrap();
    assert_eq!(f.take().unwrap(), first);
    assert_ne!(f.take_with("rustc 1.94.2", &[]).unwrap(), first);
    assert_ne!(f.take_with("rustc 1.94.1", &["x"]).unwrap(), first);
    let mut last = first;
    for (file, text) in [
        ("p/a/src/lib.rs", "// 1"),
        ("p/b/src/lib.rs", "// 1"),
        ("p/b/src/deep/new.rs", ""),
        ("p/Cargo.toml", "# 1"),
        ("p/b/Cargo.toml", "# 1"),
        ("p/Cargo.lock", FROM_ELSEWHERE),
        ("p/.cargo/config.toml", "# 1"),
        ("p/rust-toolchain.toml", "# 1"),
        // Above the project, and what it includes.
        (".cargo/config.toml", "include = [\"more.toml\"]"),
        (".cargo/more.toml", "# 1"),
        (".cargo/more.toml", "# 2"),
        // Above the copy alone, and what it includes.
        ("k/.cargo/config.toml", "include = [\"more.toml\"]"),
        ("k/.cargo/more.toml", "# 1"),
        ("bin/rustc", "1"),
        ("bin/cargo", "1"),
        // Without the mark of cargo it is a folder like another.
        ("p/a/src/target/mod.rs", ""),
    ] {
        f.write(file, text);
        let now = f.take().unwrap();
        assert_ne!(now, last, "{file}");
        last = now;
    }
    for file in ["p/target/CACHEDIR.TAG", "p/target/debug/a", "other/a.rs"] {
        f.write(file, "1");
        assert_eq!(f.take().unwrap(), last, "{file}");
    }
}

#[test]
fn a_package_that_a_config_file_takes_from_outside_is_not_seen() {
    let f = RustFolder::new();
    f.write("out/Cargo.toml", "");
    for (text, is_seen) in [
        ("paths = [\"p/b\"]", true),
        ("paths = [\"p/b\", \"out\"]", false),
        ("[patch.crates-io]\nb = { path = \"p/b\" }", true),
        ("[patch.crates-io]\nb = { path = \"p/../out\" }", false),
        ("[patch.crates-io]\nb = { git = \"https://x\" }", true),
        ("[source.v]\ndirectory = \"p/vendor\"", true),
        ("[source.v]\ndirectory = \"out\"", false),
        ("[source.v]\nlocal-registry = \"out\"", false),
        (
            "[source.crates-io]\nreplace-with = \"v\"\n[source.v]\nregistry = \"https://x\"",
            true,
        ),
    ] {
        f.write(".cargo/config.toml", text);
        let taken = f.take();
        assert_eq!(taken.is_ok(), is_seen, "{text}");
        if let Err(why) = taken {
            assert!(why.contains("outside the project"), "{why}");
        }
    }
}
