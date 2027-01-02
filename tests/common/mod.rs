//! Helpers shared by the tests that run real Python.

use std::path::PathBuf;

#[allow(dead_code)]
pub mod covered;
#[allow(dead_code)]
pub mod expected;
#[allow(dead_code)]
pub mod php;
#[allow(dead_code)]
pub mod project;
#[allow(dead_code)]
pub mod sample;
#[allow(dead_code)]
pub mod told;

/// The interpreter to test with: `CHAOS_TEST_PYTHON`, else the local 3.14 environment,
/// else `python3` from the path.
pub fn python() -> PathBuf {
    if let Some(chosen) = std::env::var_os("CHAOS_TEST_PYTHON") {
        return chosen.into();
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".cache/chaos-dev/py3.14/bin/python"))
        .filter(|local| local.exists())
        .unwrap_or_else(|| "python3".into())
}

/// A port that nothing listens on now, for tests that all use the same one.
#[allow(dead_code)]
pub fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// For a runner config. Each session has a server of its own, which `ASKS_SERVER` looks for.
#[allow(dead_code)]
pub const NAMES_SERVER: &str = "process.env.SERVER = `OUTSIDE/s${process.pid}.${Date.now()}`;\n";

/// Puts that server in the background, and waits until it is there. `fs` and `execSync` have to be
/// there.
#[allow(dead_code)]
pub const STARTS_SERVER: &str = r#"
if (!fs.existsSync(process.env.SERVER)) {
  execSync(`"${process.execPath}" server.cjs "${process.env.SERVER}" > /dev/null 2>&1 &`);
  while (!fs.existsSync(process.env.SERVER)) execSync("sleep 0.05");
}
"#;

#[allow(dead_code)]
pub const SERVER: &str = "require('node:net').createServer().listen(process.argv[2]);\n";

/// Checks the limit of `discount` only when the server is there, as tests do that skip without one.
/// Another test hangs by one mutant, and the session after that is a new one.
#[allow(dead_code)]
pub const ASKS_SERVER: &str = r#"
import net from "node:net";
test("limit", async () => {
  discount(1);
  const isThere = await new Promise((done) => {
    const client = net.connect(process.env.SERVER!);
    client.on("connect", () => { client.destroy(); done(true); });
    client.on("error", () => done(false));
  });
  if (!isThere) return;
  expect(discount(100)).toBe(100);
  expect(discount(101)).toBe(91);
});
test("waits", () => { if (HANGS && total(1, 2) === -1) for (;;); });
"#;

/// Git for the test's own setup, free of the machine's configuration.
#[allow(dead_code)]
pub fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "init.defaultBranch=main",
            // Git cleans up in the background after a commit, and its files come and go while a
            // test reads the project.
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A `node_modules` with this major version of vitest.
#[allow(dead_code)]
pub fn vitest_modules(major: u32) -> PathBuf {
    installed(&format!("vitest{major}"))
}

/// A `node_modules` with this major version of jest, and with ts-jest, babel and swc.
#[allow(dead_code)]
pub fn jest_modules(major: u32) -> PathBuf {
    installed(&format!("jest{major}"))
}

/// The packages of the folder `from` in `tests/projects/typescript`, installed once from the lock
/// file in there into a cache outside the repository. `CHAOS_TEST_NODE_MODULES` names another
/// folder for the cache.
fn installed(from: &str) -> PathBuf {
    let files = ["package.json", "package-lock.json"];
    let folder = installed_once(
        &format!("typescript/{from}"),
        files,
        cache_folder("CHAOS_TEST_NODE_MODULES", "node"),
        std::process::Command::new("npm").args([
            "ci",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ]),
    );
    folder.join("node_modules")
}

/// A `vendor` with this major version of PHPUnit, from the lock file in `tests/projects/php`.
/// `CHAOS_TEST_VENDOR` names another folder for the cache. The lock file is for the PHP that this
/// PHPUnit needs, so an older one can install it and not run it.
#[allow(dead_code)]
pub fn phpunit_vendor(major: u32) -> PathBuf {
    let files = ["composer.json", "composer.lock"];
    let folder = installed_once(
        &format!("php/phpunit{major}"),
        files,
        cache_folder("CHAOS_TEST_VENDOR", "php"),
        std::process::Command::new("composer").args([
            "install",
            "--no-interaction",
            "--no-progress",
            "--no-plugins",
            "--no-scripts",
        ]),
    );
    folder.join("vendor")
}

fn cache_folder(variable: &str, name: &str) -> PathBuf {
    std::env::var_os(variable).map_or_else(
        || {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            home.join(".cache/chaos-dev").join(name)
        },
        PathBuf::from,
    )
}

/// The folder in `cache` where `install` has run on `files`, the last of which is the lock file,
/// of the folder `from` in `tests/projects`.
fn installed_once(
    from: &str,
    files: [&str; 2],
    cache: PathBuf,
    install: &mut std::process::Command,
) -> PathBuf {
    use std::hash::{Hash, Hasher};
    static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());

    let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects")
        .join(from);
    let name = from.file_name().unwrap().to_string_lossy().into_owned();
    let lock = std::fs::read(from.join(files[1])).unwrap();
    let mut hasher = std::hash::DefaultHasher::new();
    lock.hash(&mut hasher);
    let name = format!("{name}-{:016x}", hasher.finish());
    let folder = cache.join(&name);
    if !folder.exists() {
        // Renamed into place, so that another test program never sees half of it.
        let unfinished = cache.join(format!("{name}.{}", std::process::id()));
        std::fs::create_dir_all(&unfinished).unwrap();
        for file in files {
            std::fs::copy(from.join(file), unfinished.join(file)).unwrap();
        }
        let installed = install
            .current_dir(&unfinished)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("{install:?} is needed for these tests: {error}"));
        assert!(
            installed.status.success(),
            "{install:?}: {}",
            String::from_utf8_lossy(&installed.stderr)
        );
        if std::fs::rename(&unfinished, &folder).is_err() {
            let _ = std::fs::remove_dir_all(&unfinished);
        }
    }
    folder
}

/// Links the packages of `vitest_modules` into `node_modules`. What else is in there comes from a
/// vitest that somebody ran with that folder, and would be shared by every project.
#[allow(dead_code)]
pub fn link_vitest(major: u32, node_modules: &std::path::Path) {
    link_all(&vitest_modules(major), node_modules);
}

/// The same for jest.
#[allow(dead_code)]
pub fn link_jest(major: u32, node_modules: &std::path::Path) {
    link_all(&jest_modules(major), node_modules);
}

fn link_all(from: &std::path::Path, node_modules: &std::path::Path) {
    std::fs::create_dir_all(node_modules).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with(".vite") {
            continue;
        }
        std::os::unix::fs::symlink(entry.path(), node_modules.join(entry.file_name())).unwrap();
    }
}

/// An audit in which no test loads the file, because `file` fails with `error` before it can.
#[allow(dead_code)]
pub fn nothing_is_known(json: &serde_json::Value, file: &str, error: &str) {
    assert_eq!(json["not_reached"], 0, "{json}");
    assert_eq!(json["survived"], 0, "{json}");
    assert_eq!(json["possible"], json["mutants"], "{json}");
    assert_eq!(json["score"], serde_json::Value::Null, "{json}");
    assert_eq!(json["no_test_loads_file"], false, "{json}");
    for spot in json["possible_weak_spots"].as_array().unwrap() {
        assert_eq!(spot["left_out_tests_reach"], "maybe", "{spot}");
        let tests = spot["left_out_tests"].to_string();
        assert!(tests.contains(file), "{spot}");
    }
    let notes = json["notes"].to_string();
    assert!(notes.contains(file) && notes.contains(error), "{notes}");
}
