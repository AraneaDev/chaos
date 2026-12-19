use super::*;
use std::os::unix::fs::symlink;
use tempfile::TempDir;

struct Fixture {
    _tmp: TempDir,
    base: PathBuf,
}

const VITEST: &str = "{\"version\": \"4.1.12\"}";
const JEST: &str = "{\"version\": \"30.5.2\"}";

impl Fixture {
    /// A workspace `repo` with the package `repo/packages/a`, and a Node on the path.
    fn new() -> Fixture {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let f = Fixture { _tmp: tmp, base };
        f.write("repo/package.json", "{\"name\": \"all\"}");
        f.write("repo/packages/a/package.json", "{\"name\": \"a\"}");
        f.write("repo/packages/a/src/price.ts", "");
        f.node("bin", "v22.20.0");
        f
    }

    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.base.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn install(&self, folder: &str, kind: &str, package_json: &str) {
        self.write(
            &format!("{folder}/node_modules/{kind}/package.json"),
            package_json,
        );
    }

    /// A Node in `folder` that gives `version`, and says that it is `folder/real-node`.
    fn node(&self, folder: &str, version: &str) -> PathBuf {
        let real = self.write(&format!("{folder}/real-node"), "");
        let link = self.base.join(folder).join("node");
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_node.sh");
        symlink(script, &link).unwrap();
        self.write(
            &format!("{folder}/node.answer"),
            &format!("{version}\n{}\n", real.display()),
        );
        link
    }

    fn project(&self) -> Project {
        Project {
            copy_root: self.base.join("repo"),
            root: self.base.join("repo/packages/a"),
            file: self.base.join("repo/packages/a/src/price.ts"),
            python: PathBuf::new(),
            python_version: (0, 0),
            pytest_version: (0, 0),
            plugins: vec![],
            notes: vec![],
        }
    }

    fn path(&self, folders: &[&str]) -> NodeSource {
        let folders = folders.iter().map(|f| self.base.join(f));
        NodeSource {
            path: Some(std::env::join_paths(folders).unwrap()),
            configured: None,
        }
    }

    fn find_with(&self, runner: Option<RunnerKind>) -> Result<Runner, SetupError> {
        let settings = Settings {
            runner,
            ..Settings::default()
        };
        let node = self.path(&["bin"]);
        find_runner_with(&self.project(), &settings, &node, Duration::from_secs(20))
    }

    fn find(&self) -> Result<Runner, SetupError> {
        self.find_with(None)
    }

    fn error(&self) -> String {
        self.find().unwrap_err().to_string()
    }

    fn find_node(&self, node: &NodeSource) -> Result<PathBuf, SetupError> {
        find_node(&self.base.join("repo"), node, Duration::from_secs(20))
    }
}

#[test]
fn the_runner_of_the_package_itself_is_found() {
    let f = Fixture::new();
    f.install("repo/packages/a", "vitest", VITEST);
    let config = f.write("repo/packages/a/vitest.config.mts", "");
    f.write("repo/packages/a/vite.config.ts", "");
    let runner = f.find().unwrap();
    assert_eq!(runner.kind, RunnerKind::Vitest);
    assert_eq!(runner.version.to_string(), "4.1.12");
    assert_eq!(runner.config, Some(config));
    assert_eq!(runner.package_root, f.base.join("repo/packages/a"));
    assert_eq!(runner.node, f.base.join("bin/real-node"));
}

/// The tests of a workspace run from where its runner is set up.
#[test]
fn a_workspace_runs_from_the_folder_that_names_the_runner() {
    let f = Fixture::new();
    f.install("repo", "vitest", VITEST);
    let root = f.base.join("repo");
    // Nothing names it: the nearest package.
    assert_eq!(f.find().unwrap().package_root, root.join("packages/a"));
    // The package only depends on it, the config is at the top.
    f.write(
        "repo/packages/a/package.json",
        "{\"name\": \"a\", \"devDependencies\": {\"vitest\": \"^4\"}}",
    );
    assert_eq!(f.find().unwrap().package_root, root.join("packages/a"));
    let config = f.write("repo/vitest.config.ts", "");
    let runner = f.find().unwrap();
    assert_eq!(runner.package_root, root);
    assert_eq!(runner.config, Some(config));
    // The package has a script of its own.
    f.write(
        "repo/packages/a/package.json",
        "{\"name\": \"a\", \"scripts\": {\"test\": \"vitest run\"}}",
    );
    let runner = f.find().unwrap();
    assert_eq!(runner.package_root, root.join("packages/a"));
    assert_eq!(runner.config, None);
}

/// A `package.json` that only says how the files below it are read is no package.
#[test]
fn a_package_json_without_a_package_is_passed_over() {
    let f = Fixture::new();
    f.install("repo/packages/a", "vitest", VITEST);
    f.write(
        "repo/packages/a/src/package.json",
        "\u{feff}{\"type\": \"module\"}",
    );
    let project = Project {
        root: f.base.join("repo/packages/a/src"),
        ..f.project()
    };
    let node = f.path(&["bin"]);
    let settings = Settings::default();
    let runner = find_runner_with(&project, &settings, &node, Duration::from_secs(20)).unwrap();
    assert_eq!(runner.package_root, f.base.join("repo/packages/a"));
}

#[test]
fn with_both_runners_the_project_says_which() {
    let f = Fixture::new();
    f.install("repo", "vitest", VITEST);
    f.install("repo", "jest", JEST);
    let text = f.error();
    assert!(
        text.contains("has both vitest and jest installed"),
        "{text}"
    );
    assert!(
        text.contains("Set `runner` to \"vitest\" or \"jest\""),
        "{text}"
    );
    assert!(text.contains("packages/a/chaos.toml"), "{text}");
    for kind in [RunnerKind::Jest, RunnerKind::Vitest] {
        assert_eq!(f.find_with(Some(kind)).unwrap().kind, kind);
    }

    let package = |json: &str| f.write("repo/packages/a/package.json", json);
    package("{\"name\": \"a\", \"devDependencies\": {\"jest\": \"30\"}}");
    assert_eq!(f.find().unwrap().kind, RunnerKind::Jest);
    // A config of Vite alone does not say who runs the tests.
    f.write("repo/packages/a/vite.config.ts", "export default {}");
    assert_eq!(f.find().unwrap().kind, RunnerKind::Jest);
    package("{\"name\": \"a\"}");
    assert!(f.find().is_err());
    f.write(
        "repo/packages/a/vite.config.ts",
        "import { defineConfig } from 'vitest/config'",
    );
    assert_eq!(f.find().unwrap().kind, RunnerKind::Vitest);
    // The script is what runs, whatever config was left behind.
    for script in [
        "jest",
        "npx jest@30 --ci",
        "NODE_OPTIONS=--experimental-vm-modules jest",
        "node --experimental-vm-modules node_modules/jest/bin/jest.js",
        "tsc && \\\"./node_modules/.bin/jest\\\"; rm -rf .vitest",
    ] {
        package(&format!(
            "{{\"name\": \"a\", \"scripts\": {{\"test\": \"{script}\"}}}}"
        ));
        assert_eq!(f.find().unwrap().kind, RunnerKind::Jest, "{script}");
    }
    package(
        "{\"name\": \"a\", \"scripts\": {\"test\": \"npm run test:unit\", \"test:unit\": \"jest\"}}",
    );
    assert_eq!(f.find().unwrap().kind, RunnerKind::Jest);
}

#[test]
fn the_config_can_be_named_in_the_script_or_be_in_package_json() {
    let f = Fixture::new();
    f.install("repo", "jest", JEST);
    f.write("repo/packages/a/jest.config.js", "");
    let other = f.write("repo/config/jest.json", "{}");
    for option in ["--config ", "--config=", "-c "] {
        f.write(
            "repo/packages/a/package.json",
            &format!(
                "{{\"name\": \"a\", \"scripts\": {{\"test\": \"tsc -c x && jest {option}../../config/jest.json\"}}}}"
            ),
        );
        assert_eq!(f.find().unwrap().config.as_ref(), Some(&other), "{option}");
    }
    let outside = f.write("jest.json", "{}");
    f.write(
        "repo/packages/a/package.json",
        "{\"name\": \"a\", \"scripts\": {\"test\": \"jest -c ../../../jest.json\"}}",
    );
    let text = f.error();
    assert!(text.contains(&outside.display().to_string()), "{text}");
    assert!(text.contains("not inside"), "{text}");

    let f = Fixture::new();
    f.install("repo", "jest", JEST);
    let package = f.write(
        "repo/packages/a/package.json",
        "{\"name\": \"a\", \"jest\": {\"testEnvironment\": \"node\"}}",
    );
    assert_eq!(f.find().unwrap().config, Some(package));
}

#[test]
fn the_version_is_the_installed_one() {
    for (kind, version, good) in [
        ("vitest", "4.0.0", true),
        ("vitest", "5.1.2", true),
        ("vitest", "3.2.4", false),
        ("vitest", "6.0.0-beta.1", false),
        ("jest", "30.0.0", true),
        ("jest", "29.7.0", false),
        ("jest", "nonsense", false),
    ] {
        let f = Fixture::new();
        f.write(
            "repo/packages/a/package.json",
            "{\"name\": \"a\", \"devDependencies\": {\"vitest\": \"^4\", \"jest\": \"^30\"}}",
        );
        f.install("repo", kind, &format!("{{\"version\": \"{version}\"}}"));
        match f.find() {
            Ok(_) => assert!(good, "{kind} {version}"),
            Err(e) => {
                let text = e.to_string();
                assert!(!good, "{text}");
                assert!(text.contains(&format!("has {kind} {version}")), "{text}");
                assert!(text.contains("vitest 4 and 5, and jest 30"), "{text}");
            }
        }
    }
}

#[test]
fn a_missing_runner_is_named() {
    let f = Fixture::new();
    let text = f.error();
    assert!(
        text.contains("Neither vitest nor jest is installed"),
        "{text}"
    );
    assert!(text.contains("packages/a"), "{text}");
    // Above the copy, where the tests could not reach it.
    f.install(".", "vitest", VITEST);
    assert!(f.find().is_err());
    f.install("repo", "vitest", VITEST);
    let text = f.find_with(Some(RunnerKind::Jest)).unwrap_err().to_string();
    assert!(text.starts_with("jest is not installed"), "{text}");
    // What the script runs, not what another package happened to bring.
    f.write(
        "repo/packages/a/package.json",
        "{\"name\": \"a\", \"scripts\": {\"test\": \"jest\"}}",
    );
    let text = f.error();
    assert!(text.starts_with("jest is not installed"), "{text}");
}

/// A move from jest to vitest can leave the config of jest behind.
#[test]
fn a_config_of_a_runner_that_is_gone_says_nothing() {
    let f = Fixture::new();
    f.install("repo", "vitest", VITEST);
    f.write("repo/packages/a/jest.config.js", "");
    assert_eq!(f.find().unwrap().kind, RunnerKind::Vitest);
}

#[test]
fn plug_and_play_is_refused() {
    let f = Fixture::new();
    f.write("repo/.pnp.cjs", "");
    let text = f.error();
    assert!(text.contains("Plug'n'Play"), "{text}");
    assert!(text.contains("nodeLinker: node-modules"), "{text}");
    // With a node_modules folder that has the runner, it is not in use.
    f.install("repo", "vitest", VITEST);
    assert!(f.find().is_ok());
}

#[test]
fn a_broken_package_json_is_named() {
    let f = Fixture::new();
    f.write("repo/packages/a/package.json", "{ nope");
    let text = f.error();
    assert!(text.contains("packages/a/package.json"), "{text}");
}

/// A project whose folder comes first on the path, as `npx` does with `node_modules/.bin`,
/// would otherwise decide which program runs.
#[test]
fn a_node_in_the_project_is_never_used() {
    let f = Fixture::new();
    let planted = f.node("repo/node_modules/.bin", "v22.0.0");
    symlink(f.base.join("repo/node_modules/.bin"), f.base.join("alias")).unwrap();
    std::fs::create_dir_all(f.base.join("links")).unwrap();
    symlink(&planted, f.base.join("links/node")).unwrap();
    let path = f.path(&["repo/node_modules/.bin", "alias", "links", "bin"]);
    assert_eq!(f.find_node(&path).unwrap(), f.base.join("bin/real-node"));
    let args = planted.with_file_name("node.args");
    assert!(!args.exists(), "the planted program ran");
    let only = f.path(&["repo/node_modules/.bin", "alias", "links"]);
    let text = f.find_node(&only).unwrap_err().to_string();
    assert!(text.contains("Node was not found"), "{text}");
    assert!(text.contains("config.toml"), "{text}");
    // A relative entry depends on where Chaos was started.
    let relative = NodeSource {
        path: Some(".:bin:".into()),
        configured: None,
    };
    assert!(f.find_node(&relative).is_err());
    assert!(f.find_node(&NodeSource::default()).is_err());
}

#[test]
fn the_configured_node_comes_first() {
    let f = Fixture::new();
    let configured = f.node("mine", "v24.1.0");
    let source = NodeSource {
        configured: Some(configured),
        ..f.path(&["bin"])
    };
    assert_eq!(f.find_node(&source).unwrap(), f.base.join("mine/real-node"));
    let gone = NodeSource {
        configured: Some(f.base.join("gone")),
        ..f.path(&["bin"])
    };
    let text = f.find_node(&gone).unwrap_err().to_string();
    assert!(text.contains("gone"), "{text}");
}

#[test]
fn an_old_node_is_refused() {
    let f = Fixture::new();
    for (folder, version) in [("old", "v20.19.0"), ("older", "v8.0.0")] {
        f.node(folder, version);
        let text = f.find_node(&f.path(&[folder])).unwrap_err().to_string();
        assert!(
            text.contains(&format!("is Node {}", &version[1..])),
            "{text}"
        );
        assert!(text.contains("22 or newer"), "{text}");
    }
    f.node("odd", "hello");
    assert!(f.find_node(&f.path(&["odd"])).is_err());
}

/// Nothing of the project or of the caller's options loads while Node is asked.
#[test]
fn node_is_asked_outside_the_project() {
    let f = Fixture::new();
    f.find_node(&f.path(&["bin"])).unwrap();
    let args = std::fs::read_to_string(f.base.join("bin/node.args")).unwrap();
    let temp = std::env::temp_dir().canonicalize().unwrap();
    assert_eq!(args.trim(), format!("-p|{}|", temp.display()));
}

#[test]
fn a_node_that_does_not_answer_is_stopped() {
    let f = Fixture::new();
    f.write("bin/node.sleep", "");
    let error = find_node(
        &f.base.join("repo"),
        &f.path(&["bin"]),
        Duration::from_millis(300),
    );
    let text = error.unwrap_err().to_string();
    assert!(text.contains("did not answer"), "{text}");
}

#[test]
fn the_real_node_answers() {
    let source = NodeSource {
        path: std::env::var_os("PATH"),
        configured: None,
    };
    let node = find_node(Path::new("/nonexistent"), &source, Duration::from_secs(20)).unwrap();
    assert!(node.is_absolute() && node.is_file(), "{}", node.display());
}
