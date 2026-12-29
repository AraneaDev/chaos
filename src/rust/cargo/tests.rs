use super::toolchain::{name_for_rustup, toolchain_by_path_with};
use super::*;
use crate::config::{UserSettings, home_folder};
use crate::host::HostCheck;
use crate::project::{locate, open_project};
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::process::Command;
use tempfile::TempDir;

struct Fixture {
    _tmp: TempDir,
    base: PathBuf,
}

impl Fixture {
    /// The workspace `repo` with the packages `a` and `b`, of which `b` needs `a`.
    fn new() -> Fixture {
        let f = Fixture::empty();
        f.write(
            "repo/Cargo.toml",
            "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n",
        );
        f.package("repo/a", "");
        f.package("repo/b", "[dependencies]\na = { path = \"../a\" }\n");
        f
    }

    fn empty() -> Fixture {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("repo")).unwrap();
        Fixture { _tmp: tmp, base }
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.base.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    /// A package of edition 2021, named after its folder, with `more` in its manifest.
    fn package(&self, folder: &str, more: &str) {
        let name = Path::new(folder).file_name().unwrap().to_str().unwrap();
        self.write(
            &format!("{folder}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}"
            ),
        );
        self.write(&format!("{folder}/src/lib.rs"), "pub fn f() {}\n");
    }

    /// The project that the file in the package `root` belongs to, with all of `repo` copied.
    fn project(&self, root: &str, file: &str) -> Project {
        Project {
            copy_root: self.base.join("repo"),
            root: self.base.join(root),
            file: self.base.join(root).join(file),
            python: PathBuf::new(),
            python_version: (0, 0),
            pytest_version: (0, 0),
            plugins: vec![],
            notes: vec![],
        }
    }

    /// The real cargo of this machine.
    fn source(&self) -> Source {
        Source {
            path: std::env::var_os("PATH"),
            configured: None,
            home: Homes {
                cargo: Some(self.base.join("cargo-home")),
                user: home_folder(),
                rustup: None,
            },
            is_chosen: false,
            cache: Some(self.base.join("cache")),
            workspace_wrapper: None,
        }
    }

    fn find(&self, project: &Project, settings: &Settings) -> Result<Workspace, String> {
        find_workspace_with(project, settings, &self.source(), TIMEOUT).map_err(|e| e.to_string())
    }

    fn find_in(&self, root: &str) -> Result<Workspace, String> {
        self.find(&self.project(root, "src/lib.rs"), &Settings::default())
    }

    /// A rustup in `tools` with these toolchains, the last of them the default.
    fn rustup(&self, versions: &[&str]) -> Source {
        for version in versions {
            self.stand_in(&format!("tools/toolchains/{version}/bin"));
            self.write("tools/default", version);
        }
        self.stand_in("tools/bin");
        Source {
            path: Some(self.base.join("tools/bin").into_os_string()),
            home: Homes {
                rustup: Some(self.base.join("tools")),
                ..Homes::default()
            },
            ..Source::default()
        }
    }

    fn stand_in(&self, folder: &str) {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fs::create_dir_all(self.base.join(folder)).unwrap();
        for name in ["cargo", "rustc", "rustup"] {
            let link = self.base.join(folder).join(name);
            symlink(fixtures.join("fake_rustup.sh"), link).unwrap();
        }
    }

    fn toolchain(&self, source: &Source) -> Result<Toolchain, String> {
        find_toolchain(&self.project("repo/a", "src/lib.rs"), source, TIMEOUT)
            .map_err(|e| e.to_string())
    }
}

/// Every entry below `folder` with what a write would change.
fn entries(folder: &Path) -> Vec<(PathBuf, i64, i64, i64, i64, u64)> {
    let mut found = vec![];
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            found.extend(entries(&path));
        }
        let changed = (meta.ctime(), meta.ctime_nsec());
        found.push((
            path,
            meta.mtime(),
            meta.mtime_nsec(),
            changed.0,
            changed.1,
            meta.len(),
        ));
    }
    found.sort();
    found
}

#[test]
fn asking_cargo_changes_nothing() {
    let f = Fixture::new();
    // One that only the network has, so that there is something to write down.
    f.package("repo/a", "[dependencies]\nserde = \"1\"\n");
    let repo = f.base.join("repo");
    let before = entries(&repo);
    f.find_in("repo/b").unwrap();
    assert_eq!(entries(&repo), before);
    assert!(!repo.join("Cargo.lock").exists());
    // An outdated one is kept as it is too.
    f.write("repo/Cargo.lock", "version = 3\n");
    let before = entries(&repo);
    f.find_in("repo/b").unwrap();
    assert_eq!(entries(&repo), before);
}

#[test]
fn the_toolchain_is_that_of_the_project() {
    let f = Fixture::new();
    let source = f.rustup(&["1.94.1", "1.100.1"]);
    f.write("repo/rust-toolchain", "1.94.1");
    let found = f.toolchain(&source).unwrap();
    assert_eq!(found.version, (1, 94, 1));
    let bin = f.base.join("tools/toolchains/1.94.1/bin");
    assert_eq!(
        (found.cargo.clone(), found.rustc.clone()),
        (bin.join("cargo"), bin.join("rustc"))
    );
    assert_eq!(found.name.as_deref(), Some("1.94.1"));
    assert_eq!(found.host, "x86_64-unknown-linux-gnu");
    assert!(
        found.verbose.contains("release: 1.94.1"),
        "{}",
        found.verbose
    );
    let starts = fs::read_to_string(f.base.join("tools/starts")).unwrap();
    let folder = f.base.join("repo/a");
    let asked = format!("rustc --print sysroot|{}|install=0|", folder.display());
    assert!(starts.contains(&asked), "{starts}");

    // What is started elsewhere, such as in the copy, keeps to it.
    let command = found.command(&found.cargo);
    let set: Vec<_> = command.get_envs().collect();
    let expected = [("RUSTUP_AUTO_INSTALL", "0"), ("RUSTUP_TOOLCHAIN", "1.94.1")];
    assert_eq!(
        set,
        expected.map(|(k, v)| (OsStr::new(k), Some(OsStr::new(v))))
    );

    fs::remove_file(f.base.join("repo/rust-toolchain")).unwrap();
    assert_eq!(
        f.toolchain(&source).unwrap().version,
        (1, 100, 1),
        "the default one"
    );
}

#[test]
fn versions() {
    for (version, expected) in [
        ("1.94.0", Ok((1, 94, 0))),
        ("1.95.0-beta.3", Ok((1, 95, 0))),
        ("1.100.1", Ok((1, 100, 1))),
        ("1.250.0", Ok((1, 250, 0))),
        ("1.101.0-nightly", Ok((1, 101, 0))),
        (
            "1.93.0",
            Err("Rust 1.93.0 was found. Chaos supports Rust 1.94 and newer"),
        ),
        ("1.9.0", Err("Rust 1.9.0 was found")),
    ] {
        let f = Fixture::new();
        let found = f.toolchain(&f.rustup(&[version]));
        match expected {
            Ok(numbers) => assert_eq!(found.unwrap().version, numbers),
            Err(text) => {
                let message = found.unwrap_err();
                assert!(message.contains(text), "{message}");
                assert!(message.contains("repo/a"), "{message}");
            }
        }
    }
}

#[test]
fn a_toolchain_that_is_missing_is_named_and_not_downloaded() {
    let f = Fixture::new();
    let source = f.rustup(&["1.100.1"]);
    f.write("repo/rust-toolchain", "1.97.0");
    let message = f.toolchain(&source).unwrap_err();
    assert!(
        message.contains("toolchain '1.97.0' is not installed"),
        "{message}"
    );
    assert!(message.contains("`rustup toolchain install`"), "{message}");
    fs::remove_file(f.base.join("repo/rust-toolchain")).unwrap();
    f.write("tools/default", "");
    let message = f.toolchain(&source).unwrap_err();
    assert!(message.contains("Rust was not found"), "{message}");
    assert!(message.contains("https://rustup.rs"), "{message}");
}

#[test]
fn cargo_is_found_with_a_short_path_too() {
    let f = Fixture::new();
    let on_path = f.rustup(&["1.94.1"]).path;
    f.stand_in("home/.cargo/bin");
    f.stand_in("cargo-home/bin");
    f.stand_in("own/bin");
    f.stand_in("repo/tools");
    let short = Some(f.base.join("nothing").into_os_string());
    let homes = |cargo: Option<&str>| Homes {
        cargo: cargo.map(|folder| f.base.join(folder)),
        user: Some(f.base.join("home")),
        rustup: None,
    };
    let project = [f.base.join("repo")];
    let find = |path: &Option<OsString>, home: &Homes| {
        let found = cargo_in(path.as_deref(), home, &project)?;
        Some(
            found
                .strip_prefix(&f.base)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string(),
        )
    };
    let found = |text: &str| Some(text.to_string());
    assert_eq!(
        find(&on_path, &homes(Some("cargo-home"))),
        found("tools/bin/cargo")
    );
    assert_eq!(
        find(&short, &homes(Some("cargo-home"))),
        found("cargo-home/bin/cargo")
    );
    assert_eq!(find(&short, &homes(None)), found("home/.cargo/bin/cargo"));
    assert_eq!(find(&None, &Homes::default()), None);
    // Never one that the project has a say in.
    let inside = Some(f.base.join("repo/tools").into_os_string());
    assert_eq!(find(&inside, &Homes::default()), None);
}

#[test]
fn the_cargo_of_the_settings_comes_first() {
    let f = Fixture::new();
    let source = f.rustup(&["1.94.1"]);
    f.stand_in("own/bin");
    f.stand_in("own/toolchains/1.100.1/bin");
    f.write("own/default", "1.100.1");
    let configured = Source {
        configured: Some(f.base.join("own/bin/cargo")),
        ..source.clone()
    };
    assert_eq!(f.toolchain(&configured).unwrap().version, (1, 100, 1));
    let gone = Source {
        configured: Some(f.base.join("nowhere/cargo")),
        ..source
    };
    let message = f.toolchain(&gone).unwrap_err();
    assert!(message.contains("nowhere/cargo"), "{message}");
}

#[test]
fn only_what_rustup_installed_is_known_by_its_name() {
    let f = Fixture::new();
    let home = f.rustup(&["1.94.1"]).home;
    let name = |sysroot: &str, asked: &str| {
        name_for_rustup(&f.base.join(sysroot), &f.base.join(asked), &home)
    };
    let path = |folder: &str| Some(f.base.join(folder).to_str().unwrap().to_string());
    let own = "tools/toolchains/1.94.1";
    assert_eq!(name(own, "tools/bin/rustc").as_deref(), Some("1.94.1"));
    // Linked with `rustup toolchain link`, also from a folder with the usual name.
    for folder in ["usr", "work/toolchains/mine"] {
        fs::create_dir_all(f.base.join(folder).join("bin")).unwrap();
        fs::write(f.base.join(folder).join("bin/rustc"), "a program").unwrap();
        assert_eq!(name(folder, "tools/bin/rustc"), path(folder));
        // And without rustup there is no name.
        assert_eq!(name(folder, &format!("{folder}/bin/rustc")), None);
    }
}

#[test]
fn an_old_rustup_is_refused_before_it_downloads_anything() {
    for (version, is_old) in [
        ("1.24.3", true),
        ("1.27.1", true),
        ("1.28.0", false),
        ("1.29.3", false),
    ] {
        let f = Fixture::new();
        let source = f.rustup(&["1.94.1"]);
        f.write("tools/rustup-version", version);
        f.write("tools/default", "stable");
        f.write("repo/rust-toolchain", "1.97.0");
        let message = f.toolchain(&source).unwrap_err();
        let asked = toolchain_by_path_with(&f.base.join("repo/a"), &source, TIMEOUT);
        if is_old {
            for message in [message, asked.unwrap_err().to_string()] {
                assert!(
                    message.contains(&format!("rustup {version} was found")),
                    "{message}"
                );
                assert!(message.contains("rustup 1.28 or newer"), "{message}");
                assert!(message.contains("`rustup self update`"), "{message}");
            }
        } else {
            assert!(message.contains("'1.97.0' is not installed"), "{message}");
            assert_eq!(asked.unwrap(), None);
        }
        assert!(!f.base.join("tools/downloads").exists(), "{version}");
    }
}

#[test]
fn a_toolchain_that_the_project_names_by_its_path_is_found_before_it_runs() {
    let f = Fixture::new();
    let source = f.rustup(&["1.94.1"]);
    let own = f.base.join("repo/toolchains/1.99.0");
    f.stand_in("repo/toolchains/1.99.0/bin");
    let asked =
        |source: &Source| toolchain_by_path_with(&f.base.join("repo/a"), source, TIMEOUT).unwrap();
    assert_eq!(asked(&source), None, "the default one");
    f.write("repo/rust-toolchain", "1.94.1");
    assert_eq!(asked(&source), None, "one that has a name");
    f.write("repo/rust-toolchain", own.to_str().unwrap());
    assert_eq!(asked(&source), Some(own.clone()));
    assert!(!own.join("starts").exists());
    let chosen = Source {
        is_chosen: true,
        ..source.clone()
    };
    assert_eq!(asked(&chosen), None, "the user has chosen another one");
    // With permission it is used.
    let found = f.toolchain(&source).unwrap();
    assert_eq!(
        (found.version, found.rustc),
        ((1, 99, 0), own.join("bin/rustc"))
    );
    assert_eq!(found.name.as_deref(), own.to_str());
}

#[test]
fn edition_2015_is_refused() {
    for edition in ["edition = \"2015\"\n", ""] {
        let f = Fixture::empty();
        let manifest = format!("[package]\nname = \"a\"\nversion = \"0.1.0\"\n{edition}");
        f.write("repo/Cargo.toml", &manifest);
        f.write("repo/src/lib.rs", "");
        let message = f.find_in("repo").unwrap_err();
        assert!(
            message.contains("repo/Cargo.toml has edition 2015"),
            "{message}"
        );
        assert!(message.contains("2018, 2021 and 2024"), "{message}");
    }
    for (text, edition) in [
        ("2018", Edition::E2018),
        ("2021", Edition::E2021),
        ("2024", Edition::E2024),
    ] {
        let f = Fixture::empty();
        let manifest = format!("[package]\nname = \"a\"\nedition = \"{text}\"\n");
        f.write("repo/Cargo.toml", &manifest);
        f.write("repo/src/lib.rs", "");
        assert_eq!(f.find_in("repo").unwrap().edition, edition);
    }
}

#[test]
fn the_package_is_the_nearest_one() {
    let f = Fixture::new();
    // It needs `a` through `b`.
    f.write(
        "repo/Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"c\", \"d\"]\n",
    );
    f.package("repo/c", "[dev-dependencies]\nb = { path = \"../b\" }\n");
    f.package("repo/d", "");
    let b = f.find_in("repo/b").unwrap();
    assert_eq!((b.package.as_str(), b.folder), ("b", f.base.join("repo/b")));
    assert_eq!(b.root, f.base.join("repo"));
    assert_eq!(b.dependents, ["c"]);
    let a = f.find_in("repo/a").unwrap();
    assert_eq!(a.dependents, ["b", "c"]);
    let members = ["a", "b", "c", "d"].map(|name| f.base.join("repo").join(name));
    assert_eq!(a.members, members);
    assert_eq!(f.find_in("repo/d").unwrap().dependents, [""; 0]);
}

#[test]
fn harness_and_doctest_come_from_the_manifest() {
    let f = Fixture::empty();
    f.package(
        "repo",
        "[lib]\ndoctest = false\n[[test]]\nname = \"own\"\nharness = false\n[[bin]]\nname = \"tool\"\npath = \"src/tool.rs\"\ntest = false\n",
    );
    for file in [
        "tests/own.rs",
        "tests/usual.rs",
        "src/tool.rs",
        "examples/e.rs",
        "build.rs",
    ] {
        f.write(&format!("repo/{file}"), "fn main() {}\n");
    }
    let found = f.find_in("repo").unwrap();
    let shown: Vec<_> = (found.targets.iter())
        .map(|t| (t.name.as_str(), t.kind, t.harness, t.test, t.doctest))
        .collect();
    let expected = [
        ("repo", TargetKind::Lib, true, true, false),
        ("tool", TargetKind::Bin, true, false, false),
        ("e", TargetKind::Example, true, false, false),
        ("own", TargetKind::Test, false, true, false),
        ("usual", TargetKind::Test, true, true, false),
    ];
    assert_eq!(shown, expected);
    assert_eq!(found.targets[1].source, f.base.join("repo/src/tool.rs"));
    let names: Vec<_> = found.chosen.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["repo", "own", "usual"],
        "not what `cargo test` passes over"
    );
}

#[test]
fn a_procedural_macro_is_told_apart() {
    let f = Fixture::empty();
    f.package("repo", "[lib]\nproc-macro = true\nharness = false\n");
    let targets = f.find_in("repo").unwrap().targets;
    assert_eq!(
        (targets[0].kind, targets[0].harness),
        (TargetKind::ProcMacro, false)
    );
}

#[test]
fn tests_picks_programs_and_packages() {
    let f = Fixture::new();
    f.write("repo/a/tests/it.rs", "");
    f.write("repo/a/tests/other.rs", "");
    f.write("repo/a/src/main.rs", "fn main() {}\n");
    f.write("repo/b/tests/far.rs", "");
    let pick = |entries: &[&str]| {
        let settings = Settings {
            tests: Some(entries.iter().map(|e| e.to_string()).collect()),
            ..Settings::default()
        };
        let found = f.find(&f.project("repo/a", "src/lib.rs"), &settings)?;
        let shown = found
            .chosen
            .iter()
            .map(|t| format!("{}/{}", t.package, t.name));
        Ok::<_, String>(shown.collect::<Vec<_>>().join(" "))
    };
    assert_eq!(pick(&["tests/it.rs"]).unwrap(), "a/it");
    assert_eq!(pick(&["tests"]).unwrap(), "a/it a/other");
    assert_eq!(pick(&["."]).unwrap(), "a/a a/a a/it a/other");
    assert_eq!(
        pick(&["b"]).unwrap(),
        "b/b b/far",
        "from the top of the workspace"
    );
    assert_eq!(
        pick(&["src/lib.rs", "b/tests/far.rs", "tests/it.rs", "tests"]).unwrap(),
        "a/a b/far a/it a/other"
    );
    let message = pick(&["tests/it.rs", "tests/gone.rs"]).unwrap_err();
    assert!(
        message.contains("a/chaos.toml: `tests` must be"),
        "{message}"
    );
    assert!(message.contains("`tests/gone.rs`"), "{message}");
}

#[test]
fn each_package_gets_the_features_that_it_has() {
    let f = Fixture::new();
    f.package("repo/a", "[features]\none = []\nboth = []\n");
    f.package(
        "repo/b",
        "[features]\ntwo = []\nboth = []\n[dependencies]\nother = { package = \"a\", path = \"../a\" }\n",
    );
    let give = |tests: Option<&[&str]>, names: &[&str]| {
        let own = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        let settings = Settings {
            tests: tests.map(own),
            features: Features::Named(own(names)),
            ..Settings::default()
        };
        let found = f.find(&f.project("repo/a", "src/lib.rs"), &settings)?;
        let Features::Named(given) = found.features else {
            panic!("{:?}", found.features);
        };
        Ok::<_, String>(given.join(" "))
    };
    let both = Some(&[".", "b"][..]);
    assert_eq!(give(None, &["one", "both"]).unwrap(), "one both");
    assert_eq!(give(both, &["one", "two"]).unwrap(), "one b/two");
    assert_eq!(give(both, &["both"]).unwrap(), "both b/both");
    // The name of a package, and what a package calls its dependency.
    assert_eq!(give(both, &["b/two"]).unwrap(), "b/two");
    assert_eq!(give(both, &["other/one"]).unwrap(), "other/one");
    assert_eq!(give(both, &["other?/one"]).unwrap(), "other?/one");
    for (tests, name, packages) in [
        (None, "two", "a"),
        (None, "b/two", "a"),
        (both, "three", "a or b"),
        (both, "b/one", "a or b"),
        (both, "dep:other", "a or b"),
    ] {
        let message = give(tests, &["one", name]).unwrap_err();
        assert!(
            message.contains("a/chaos.toml: `features` must be"),
            "{message}"
        );
        let end = format!("(`{name}` is no feature of {packages}).");
        assert!(message.ends_with(&end), "{message}");
    }
}

#[test]
fn files_that_no_test_runs_are_refused_wherever_they_are() {
    let f = Fixture::empty();
    f.package(
        "repo",
        "build = \"src/make.rs\"\n[[bench]]\nname = \"speed\"\npath = \"src/speed.rs\"\n[[example]]\nname = \"show\"\npath = \"src/show.rs\"\n[[test]]\nname = \"check\"\npath = \"src/check.rs\"\n",
    );
    for (file, text) in [
        ("src/make.rs", "src/make.rs is a build script"),
        ("src/speed.rs", "src/speed.rs is a benchmark"),
        ("src/show.rs", "src/show.rs is an example"),
        ("src/check.rs", "src/check.rs is a test file"),
    ] {
        f.write(&format!("repo/{file}"), "fn main() {}\n");
        let message = f
            .find(&f.project("repo", file), &Settings::default())
            .unwrap_err();
        assert!(message.contains(text), "{message}");
    }
}

#[test]
fn a_path_dependency_outside_of_the_repository_is_refused() {
    let f = Fixture::empty();
    f.package(
        "repo/app",
        "[dependencies]\nnear = { path = \"../near\" }\n",
    );
    f.package(
        "repo/near",
        "[dependencies]\nfar = { path = \"../../far\" }\n",
    );
    f.package("far", "");
    let message = f.find_in("repo/app").unwrap_err();
    let far = f.base.join("far").display().to_string();
    assert!(
        message.contains(&format!("needs the package in {far}")),
        "{message}"
    );
    assert!(message.contains("repo/near needs"), "{message}");

    // Inside the repository it is copied, also when it is of no workspace.
    f.package(
        "repo/near",
        "[dev-dependencies]\nfar = { path = \"../../far\" }\n",
    );
    let found = f.find_in("repo/app").unwrap();
    assert_eq!(found.members, [f.base.join("repo/app")]);

    // One that takes the place of a package from elsewhere counts too, and so does a link.
    f.package(
        "repo/app",
        "[patch.crates-io]\nfar = { path = \"../../far\" }\n",
    );
    assert!(f.find_in("repo/app").unwrap_err().contains(&far));
    symlink(f.base.join("far"), f.base.join("repo/link")).unwrap();
    f.package("repo/app", "[dependencies]\nfar = { path = \"../link\" }\n");
    let message = f.find_in("repo/app").unwrap_err();
    assert!(message.contains("repo/link"), "{message}");
}

#[test]
fn what_the_build_needs_has_to_be_copied() {
    let f = Fixture::new();
    let mut project = f.project("repo/a", "src/lib.rs");
    let settings = Settings {
        exclude: vec!["b".to_string()],
        ..Settings::default()
    };
    let message = f.find(&project, &settings).unwrap_err();
    assert!(message.contains("repo/b is needed"), "{message}");
    assert!(message.contains("`exclude`"), "{message}");
    project.copy_root = f.base.join("repo/a");
    let message = f.find(&project, &Settings::default()).unwrap_err();
    assert!(message.contains("is part of the workspace in"), "{message}");
}

#[test]
fn a_file_without_a_package_is_refused() {
    let f = Fixture::new();
    let message = f.find_in("repo").unwrap_err();
    assert!(message.contains("belongs to no package"), "{message}");
    let f = Fixture::empty();
    let message = f.find_in("repo").unwrap_err();
    assert!(message.contains("There is no Cargo.toml in"), "{message}");
    f.write("repo/Cargo.toml", "[package\n");
    let message = f.find_in("repo").unwrap_err();
    assert!(
        message.contains("Cargo cannot read the project"),
        "{message}"
    );
}

#[test]
fn config_above_the_project_counts() {
    let f = Fixture::new();
    let above = f.write(
        ".cargo/config.toml",
        "[build]\nrustflags = [\"--cfg=above\"]\n",
    );
    f.write("repo/.cargo/config.toml", "[build]\n");
    let project = f.project("repo/a", "src/lib.rs");
    let configs = |source: &Source| {
        find_workspace_with(&project, &Settings::default(), source, TIMEOUT)
            .unwrap()
            .configs_above
    };
    // The cache is somewhere else.
    let away = Source {
        cache: Some(PathBuf::from("/nowhere/cache")),
        ..f.source()
    };
    assert_eq!(
        configs(&away),
        [above],
        "the one in the repository is copied"
    );
    // From the copy cargo finds these itself.
    assert_eq!(configs(&f.source()), [""; 0].map(PathBuf::from));
    let of_cargo = Source {
        home: Homes {
            cargo: Some(f.base.join(".cargo")),
            ..Homes::default()
        },
        ..away
    };
    assert_eq!(configs(&of_cargo), [""; 0].map(PathBuf::from));
}

#[test]
fn a_rustc_workspace_wrapper_of_the_project_is_refused() {
    let set = "[build]\nrustc-workspace-wrapper = \"tools/wrap\"\n";
    for place in [
        "repo/a/.cargo/config.toml",
        "repo/.cargo/config",
        ".cargo/config.toml",
        "cargo-home/config.toml",
    ] {
        let f = Fixture::new();
        f.write(place, set);
        let message = f.find_in("repo/a").unwrap_err();
        assert!(
            message.contains("`rustc-workspace-wrapper` to `tools/wrap`"),
            "{message}"
        );
        assert!(message.contains(place), "{message}");
    }
    // The nearest one counts, and nothing in it turns it off.
    let f = Fixture::new();
    f.write(".cargo/config.toml", set);
    f.write(
        "repo/.cargo/config.toml",
        "[build]\nrustc-workspace-wrapper = \"\"\n",
    );
    assert!(f.find_in("repo/a").is_ok());
}

#[test]
fn features_come_from_the_settings() {
    let f = Fixture::new();
    f.package("repo/a", "[features]\nx = []\n");
    let settings = Settings {
        features: Features::Named(vec!["x".to_string()]),
        ..Settings::default()
    };
    let found = f
        .find(&f.project("repo/a", "src/lib.rs"), &settings)
        .unwrap();
    assert_eq!(found.features, settings.features);
}

#[test]
fn names_that_say_what_a_file_is() {
    for name in [
        "tests.rs",
        "src/a/tests.rs",
        "src/a_test.rs",
        "src/a_tests.rs",
        "tests/common/mod.rs",
        "src/tests/a.rs",
        "benches/b.rs",
        "examples/e/main.rs",
    ] {
        assert!(is_test_file(Path::new(name)), "{name}");
    }
    for name in [
        "src/lib.rs",
        "src/test.rs",
        "src/latest.rs",
        "src/contests.rs",
        "src/build.rs",
        "src/examples.rs",
    ] {
        assert!(!is_test_file(Path::new(name)), "{name}");
        assert!(refused(Path::new(name)).is_none(), "{name}");
    }
}

/// Outside git the whole workspace is copied, as far as Chaos may.
#[test]
fn a_package_outside_git_comes_with_its_workspace() {
    let f = Fixture::new();
    f.package("repo/alone", "[workspace]\n");
    let user = |allowed: &str| UserSettings {
        allowed_folders: vec![f.base.join(allowed)],
        allow_project_commands: false,
        languages_off: vec![],
        host: HostCheck::default(),
    };
    let open = |file: &str, allowed: &str| {
        let user = user(allowed);
        let location = locate(&f.base.join(file), &user).unwrap();
        open_project(location, &Settings::default(), &user).unwrap()
    };
    let project = open("repo/b/src/lib.rs", "repo");
    assert_eq!(
        (project.root, project.copy_root),
        (f.base.join("repo/b"), f.base.join("repo"))
    );
    assert!(
        project.notes[0].contains("is part of the workspace"),
        "{:?}",
        project.notes
    );
    assert_eq!(
        open("repo/b/src/lib.rs", "repo/b").copy_root,
        f.base.join("repo/b")
    );
    let alone = f.base.join("repo/alone");
    assert_eq!(open("repo/alone/src/lib.rs", "repo").copy_root, alone);
}

#[test]
fn a_rustup_is_known_however_its_programs_lead_to_it() {
    let f = Fixture::new();
    let usual = f.rustup(&["1.94.1"]);
    let own = f.base.join("repo/own");
    f.stand_in("repo/own/bin");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_rustup.sh");
    for way in ["hard links", "copies"] {
        let bin = f.base.join("tools/bin");
        // Another process writes them. Linux starts no file that this one still has open.
        let copy = |to: &Path| {
            let status = Command::new("cp").arg(&script).arg(to).status().unwrap();
            assert!(status.success());
        };
        for name in ["rustup", "cargo", "rustc"] {
            fs::remove_file(bin.join(name)).unwrap();
            match (way, name) {
                ("copies", _) | (_, "rustup") => copy(&bin.join(name)),
                _ => fs::hard_link(bin.join("rustup"), bin.join(name)).unwrap(),
            }
        }
        for folder in ["tools/bin", "links"] {
            let folder = f.base.join(folder);
            if folder != bin {
                let _ = fs::remove_dir_all(&folder);
                fs::create_dir_all(&folder).unwrap();
                for name in ["cargo", "rustc"] {
                    symlink(bin.join(name), folder.join(name)).unwrap();
                }
            }
            let source = Source {
                path: Some(folder.clone().into_os_string()),
                ..usual.clone()
            };
            let asked = || toolchain_by_path_with(&f.base.join("repo/a"), &source, TIMEOUT);
            let shown = format!("{way} in {}", folder.display());
            f.write("tools/rustup-version", "1.27.1");
            f.write("repo/rust-toolchain", "1.97.0");
            let message = f.toolchain(&source).expect_err(&shown);
            assert!(message.contains("rustup 1.27.1 was found"), "{message}");
            assert!(asked().is_err(), "{shown}");
            assert!(!f.base.join("tools/downloads").exists(), "{shown}");
            f.write("tools/rustup-version", "1.29.3");
            f.write("repo/rust-toolchain", own.to_str().unwrap());
            assert_eq!(asked().unwrap(), Some(own.clone()), "{shown}");
            assert!(!own.join("starts").exists(), "{shown}");
        }
    }
}

#[test]
fn behind_an_unknown_program_the_toolchain_file_is_read() {
    let f = Fixture::new();
    let usual = f.rustup(&["1.94.1"]);
    f.stand_in("repo/own/bin");
    let own = f.base.join("repo/own");
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_shim.sh");
    fs::create_dir_all(f.base.join("shims")).unwrap();
    for name in ["cargo", "rustc"] {
        symlink(&shim, f.base.join("shims").join(name)).unwrap();
    }
    let source = Source {
        path: Some(f.base.join("shims").into_os_string()),
        ..usual
    };
    let asked =
        |source: &Source| toolchain_by_path_with(&f.base.join("repo/a"), source, TIMEOUT).unwrap();
    assert_eq!(f.toolchain(&source).unwrap().version, (1, 94, 1));
    assert_eq!(asked(&source), None);
    let by_path = format!("[toolchain]\npath = \"{}\"\n", own.display());
    let by_name = "[toolchain]\nchannel = \"1.94.1\"\n";
    for (file, text) in [
        ("rust-toolchain.toml", by_path.as_str()),
        ("rust-toolchain", by_path.as_str()),
        ("rust-toolchain", own.to_str().unwrap()),
        ("rust-toolchain.toml", "[toolchain]\npath = \"own\"\n"),
    ] {
        let path = f.write(&format!("repo/{file}"), text);
        assert_eq!(asked(&source), Some(own.clone()), "{file}: {text}");
        let chosen = Source {
            is_chosen: true,
            ..source.clone()
        };
        assert_eq!(asked(&chosen), None);
        // The nearest one counts.
        let near = f.write("repo/a/rust-toolchain.toml", by_name);
        assert_eq!(asked(&source), None);
        fs::remove_file(near).unwrap();
        fs::remove_file(path).unwrap();
    }
    for (file, text) in [
        ("rust-toolchain.toml", by_name),
        ("rust-toolchain", "1.94.1\n"),
    ] {
        let path = f.write(&format!("repo/{file}"), text);
        assert_eq!(asked(&source), None, "{file}: {text}");
        fs::remove_file(path).unwrap();
    }
    assert!(!own.join("starts").exists());
}

#[test]
fn a_package_behind_a_soft_link_is_read_too() {
    let f = Fixture::new();
    f.write(
        "repo/Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\"]\nexclude = [\"x\", \"deep\"]\n",
    );
    f.package("repo/b", "[dependencies]\nx = { path = \"../x\" }\n");
    // Cargo takes the path from the link, not from where it leads.
    f.package(
        "repo/deep/er/x",
        "[dependencies]\na = { path = \"../a\" }\n",
    );
    symlink("deep/er/x", f.base.join("repo/x")).unwrap();
    assert_eq!(f.find_in("repo/a").unwrap().dependents, ["b"]);
    // The same folder by another name.
    symlink("a", f.base.join("repo/same")).unwrap();
    f.package(
        "repo/deep/er/x",
        "[dependencies]\na = { path = \"../same\" }\n",
    );
    assert_eq!(f.find_in("repo/a").unwrap().dependents, ["b"]);

    f.package("out/y", "");
    f.package(
        "repo/deep/er/x",
        "[dependencies]\ny = { path = \"../../out/y\" }\n",
    );
    let message = f.find_in("repo/a").unwrap_err();
    assert!(message.contains("out/y"), "{message}");
}

#[test]
fn dependents_are_found_through_a_package_outside_the_workspace() {
    let f = Fixture::new();
    f.write(
        "repo/Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\nexclude = [\"x\", \"y\"]\n",
    );
    f.package("repo/b", "[dependencies]\nx = { path = \"../x\" }\n");
    f.package("repo/x", "[dependencies]\na = { path = \"../a\" }\n");
    // Its tests are not run, so what only they need leads nowhere.
    f.package("repo/c", "[dependencies]\ny = { path = \"../y\" }\n");
    f.package("repo/y", "[dev-dependencies]\na = { path = \"../a\" }\n");
    assert_eq!(f.find_in("repo/a").unwrap().dependents, ["b"]);
}

#[test]
fn a_program_that_two_entries_pick_runs_once() {
    let f = Fixture::empty();
    f.package("repo", "[lib]\ntest = false\n");
    for entries in [["src/lib.rs", "."], [".", "src/lib.rs"]] {
        let settings = Settings {
            tests: Some(entries.map(String::from).to_vec()),
            ..Settings::default()
        };
        let found = f.find(&f.project("repo", "src/lib.rs"), &settings).unwrap();
        let shown: Vec<_> = found.chosen.iter().map(|t| (t.test, t.doctest)).collect();
        assert_eq!(shown, [(true, true)], "{entries:?}");
    }
}

#[test]
fn included_config_files_count() {
    let wrapper = "[build]\nrustc-workspace-wrapper = \"wrap\"\n";
    let refused = |config: &str, other: &str| {
        let f = Fixture::new();
        f.write("repo/.cargo/config.toml", config);
        f.write("repo/.cargo/more.toml", other);
        f.write("shared/wrap.toml", wrapper);
        f.write(
            "shared/off.toml",
            "[build]\nrustc-workspace-wrapper = \"\"\n",
        );
        f.find_in("repo/a").err()
    };
    // Every form, and through another file.
    for (config, other) in [
        ("include = [\"more.toml\"]\n", wrapper),
        ("include = [{ path = \"more.toml\" }]\n", wrapper),
        (
            "include = [{ path = \"gone.toml\", optional = true }, { path = \"more.toml\", optional = true }]\n",
            wrapper,
        ),
        ("include = [\"../../shared/wrap.toml\"]\n", ""),
        (
            "include = [\"more.toml\"]\n",
            "include = [\"../../shared/wrap.toml\"]\n",
        ),
        // The last one wins.
        (
            "include = [\"../../shared/off.toml\", \"more.toml\"]\n",
            wrapper,
        ),
    ] {
        let message = refused(config, other).expect(config);
        assert!(
            message.contains("`rustc-workspace-wrapper` to `wrap`"),
            "{message}"
        );
        assert!(
            message.contains("more.toml") || message.contains("shared/wrap.toml"),
            "{message}"
        );
    }
    let off = "include = [\"more.toml\", \"../../shared/off.toml\"]\n";
    assert_eq!(refused(off, wrapper), None);
    let own = "include = [\"more.toml\"]\n[build]\nrustc-workspace-wrapper = \"\"\n";
    assert_eq!(refused(own, wrapper), None);
    // Cargo refuses a circle. It must not keep us busy.
    let circle = refused(
        "include = [\"more.toml\"]\n",
        "include = [\"config.toml\"]\n",
    );
    assert!(circle.unwrap().contains("Cargo cannot read the project"));
}

#[test]
fn cargo_tells_the_folder_of_the_build() {
    let f = Fixture::new();
    let project = f.project("repo/a", "src/lib.rs");
    let folder = || target_folder_with(&project, &f.source());
    // The usual one is known by what is in it.
    assert_eq!(folder(), None);
    f.write(
        "repo/.cargo/config.toml",
        "include = [\"../conf/build.toml\"]\n",
    );
    f.write("repo/conf/build.toml", "[build]\ntarget-dir = \"out\"\n");
    assert_eq!(folder(), Some(f.base.join("repo/out")));
    // Never the one with the file in it.
    f.write("repo/conf/build.toml", "[build]\ntarget-dir = \"a\"\n");
    assert_eq!(folder(), None);
}

#[test]
fn of_two_configs_above_only_the_one_right_before_makes_another_one_needless() {
    let folder = tempfile::tempdir().unwrap();
    let write = |name: &str, includes: &[&str]| {
        let file = folder.path().join(name);
        fs::write(&file, format!("include = {includes:?}\n")).unwrap();
        file
    };
    // The nearest first.
    let (a, b) = (
        write("a.toml", &["more.toml"]),
        write("b.toml", &["./c.toml"]),
    );
    write("more.toml", &["b.toml"]);
    let c = write("c.toml", &[]);
    let all = |files: &[&PathBuf]| -> Vec<PathBuf> { files.iter().copied().cloned().collect() };
    let left = |files: &[&PathBuf]| without_included(&all(files));
    assert_eq!(left(&[&a, &b, &c]), all(&[&a]));
    let d = write("d.toml", &["a.toml"]);
    assert_eq!(left(&[&a, &d, &c]), all(&[&a, &d]));
    // `d` would lose to `c` when only `a` brings that.
    let d = write("d.toml", &[]);
    assert_eq!(left(&[&a, &d, &c]), all(&[&a, &d, &c]));
    // `c` would lose to `b` when only that one brings it.
    assert_eq!(left(&[&c, &b]), all(&[&c, &b]));
}

#[test]
fn an_included_config_is_named_without_dots() {
    let f = Fixture::new();
    let shared = "[build]\nrustc-workspace-wrapper = \"wrap\"\n";
    f.write("repo/shared.toml", shared);
    f.write(
        "repo/.cargo/config.toml",
        "include = [\"../shared.toml\"]\n",
    );
    let message = f.find_in("repo/a").unwrap_err();
    let file = f.base.join("repo/shared.toml");
    assert!(message.contains(file.to_str().unwrap()), "{message}");
}

#[test]
fn a_wrapper_from_the_environment_is_refused() {
    let f = Fixture::new();
    let source = Source {
        workspace_wrapper: Some(("RUSTC_WORKSPACE_WRAPPER", "wrap".to_string())),
        ..f.source()
    };
    let project = f.project("repo/a", "src/lib.rs");
    let found = find_workspace_with(&project, &Settings::default(), &source, TIMEOUT);
    let message = found.unwrap_err().to_string();
    assert!(
        message.contains("RUSTC_WORKSPACE_WRAPPER is set to `wrap`"),
        "{message}"
    );
}

#[test]
fn an_included_config_outside_of_the_copy_is_told() {
    let f = Fixture::new();
    let near = f.write(
        "repo/.cargo/near.toml",
        "include = [\"../../shared/far.toml\"]\n",
    );
    f.write(
        "repo/.cargo/config.toml",
        "include = [\"near.toml\", { path = \"../../gone.toml\", optional = true }]\n",
    );
    let far = f.write("shared/far.toml", "");
    // One above is given to cargo from where it is.
    f.write(".cargo/config.toml", "include = [\"../shared/far.toml\"]\n");
    assert_eq!(f.find_in("repo/a").unwrap().includes_outside, [(near, far)]);
}
