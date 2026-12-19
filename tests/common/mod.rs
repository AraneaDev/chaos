//! Helpers shared by the tests that run real Python.

use std::path::PathBuf;

#[allow(dead_code)]
pub mod expected;
#[allow(dead_code)]
pub mod project;
#[allow(dead_code)]
pub mod sample;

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

/// A `node_modules` with this major version of vitest, installed once from the lock file in
/// `tests/projects/typescript` into a cache outside the repository. `CHAOS_TEST_NODE_MODULES`
/// names another folder for the cache.
#[allow(dead_code)]
pub fn vitest_modules(major: u32) -> PathBuf {
    use std::hash::{Hash, Hasher};
    use std::process::{Command, Stdio};
    static INSTALLING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = INSTALLING.lock().unwrap_or_else(|e| e.into_inner());

    let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/projects/typescript/vitest{major}"));
    let lock = std::fs::read(from.join("package-lock.json")).unwrap();
    let mut hasher = std::hash::DefaultHasher::new();
    lock.hash(&mut hasher);
    let cache = std::env::var_os("CHAOS_TEST_NODE_MODULES").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/chaos-dev/node"),
        PathBuf::from,
    );
    let name = format!("vitest{major}-{:016x}", hasher.finish());
    let folder = cache.join(&name);
    if !folder.exists() {
        // Renamed into place, so that another test program never sees half of it.
        let unfinished = cache.join(format!("{name}.{}", std::process::id()));
        std::fs::create_dir_all(&unfinished).unwrap();
        for file in ["package.json", "package-lock.json"] {
            std::fs::copy(from.join(file), unfinished.join(file)).unwrap();
        }
        let installed = Command::new("npm")
            .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .current_dir(&unfinished)
            .stdin(Stdio::null())
            .output()
            .expect("npm is needed for the tests with real vitest");
        assert!(
            installed.status.success(),
            "npm ci: {}",
            String::from_utf8_lossy(&installed.stderr)
        );
        if std::fs::rename(&unfinished, &folder).is_err() {
            let _ = std::fs::remove_dir_all(&unfinished);
        }
    }
    folder.join("node_modules")
}

/// Links the packages of `vitest_modules` into `node_modules`. What else is in there comes from a
/// vitest that somebody ran with that folder, and would be shared by every project.
#[allow(dead_code)]
pub fn link_vitest(major: u32, node_modules: &std::path::Path) {
    std::fs::create_dir_all(node_modules).unwrap();
    for entry in std::fs::read_dir(vitest_modules(major)).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with(".vite") {
            continue;
        }
        std::os::unix::fs::symlink(entry.path(), node_modules.join(entry.file_name())).unwrap();
    }
}
