//! Runs a real audit of a sample project and gives the outcome of every mutant, which
//! `chaos audit` itself does not list. The steps are those of `chaos::audit::audit`.

use super::expected::{Rows, rows_of};
use chaos::config::{Settings, UserSettings};
use chaos::limits::Machine;
use chaos::project::{locate, open_project};
use chaos::python::find::{FindOptions, find_mutants};
use chaos::python::instrument::{decode_source, instrument};
use chaos::python::select::select_tests;
use chaos::sandbox::Sandbox;
use chaos::schedule::{Context, Progress, Results, test_mutants};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";

/// One audit at a time: a few samples measure time, and the machine may be busy.
static ONE_AT_A_TIME: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// A copy of a project in a short temporary folder (socket paths are limited to about 100
/// bytes on macOS), so the sample itself is never touched.
pub struct Copy {
    tmp: TempDir,
    pub repo: PathBuf,
}

pub fn sample_folder(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/python")
        .join(name)
}

pub fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Copy {
    /// An empty project folder named `repo_name`, under a short temporary folder.
    pub fn empty_named(repo_name: &str) -> Copy {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let repo = tmp.path().canonicalize().unwrap().join(repo_name);
        fs::create_dir_all(&repo).unwrap();
        Copy { tmp, repo }
    }

    pub fn of(name: &str) -> Copy {
        Copy::of_named(name, "repo")
    }

    pub fn of_named(name: &str, repo_name: &str) -> Copy {
        let copy = Copy::empty_named(repo_name);
        copy_folder(&sample_folder(name), &copy.repo);
        copy
    }

    pub fn write(&self, rel: &str, text: &str) {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Every audit of this copy keeps its sandboxes here.
    pub fn cache(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join(".cache")
    }

    /// The sandboxes that are left in the cache of this copy.
    pub fn sandboxes(&self) -> usize {
        let folder = self.cache().join("chaos/sandboxes");
        match fs::read_dir(folder) {
            Ok(entries) => entries
                .filter(|e| e.as_ref().unwrap().path().is_dir())
                .count(),
            Err(_) => 0,
        }
    }

    /// The whole content of the project as `(path, bytes)`, to see that nothing changed.
    pub fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    walk(&path, out);
                } else {
                    let bytes = fs::read(&path);
                    // A link can go to a folder, or to nothing. A file that cannot be read is no
                    // empty one, or it would look like a change.
                    let bytes = match bytes {
                        Err(error) if !path.is_symlink() => panic!("{}: {error}", path.display()),
                        bytes => bytes.unwrap_or_default(),
                    };
                    out.push((path, bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.repo, &mut out);
        out
    }
}

/// Runs the `chaos` binary in the copy, which may use only the copy, with a cache of its own.
/// An audit tests everything again. Gives the exit code, stdout and stderr.
pub fn chaos(copy: &Copy, args: &[&str]) -> (i32, String, String) {
    let fresh: Vec<&str>;
    let args = match args {
        ["audit", rest @ ..] if !rest.contains(&"--list") => {
            fresh = [&["audit", "--fresh"], rest].concat();
            &fresh[..]
        }
        _ => args,
    };
    let base = copy.tmp.path().canonicalize().unwrap();
    let config = base.join("cfg/chaos");
    fs::create_dir_all(&config).unwrap();
    let allowed = format!(
        "allowed_folders = [{:?}]\nallow_project_commands = true\n",
        copy.repo.display().to_string()
    );
    fs::write(config.join("config.toml"), allowed).unwrap();
    let output = assert_cmd::cargo::cargo_bin_cmd!("chaos")
        .args(args)
        .current_dir(&copy.repo)
        .env("XDG_CONFIG_HOME", base.join("cfg"))
        .env("XDG_CACHE_HOME", copy.cache())
        .env_remove("VIRTUAL_ENV")
        .timeout(Duration::from_secs(1800))
        .output()
        .unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let code = output.status.code().unwrap_or(-1);
    (code, text(output.stdout), text(output.stderr))
}

/// Audits `file`, adds `tests` to the test file `to`, and checks the run again. Every change that
/// the audit had missed is then either caught or still missed, and gives the list it is in.
pub fn verified(copy: &Copy, file: &str, to: &str, tests: &str) -> serde_json::Value {
    let json = |(code, out, err): (i32, String, String)| -> serde_json::Value {
        assert_eq!(code, 0, "{err}");
        serde_json::from_str(&out).unwrap()
    };
    let report = json(chaos(copy, &["audit", file, "--json"]));
    let missed = report["survived"].as_u64().unwrap() + report["not_reached"].as_u64().unwrap();
    assert!(missed > 0, "{report}");
    let before = fs::read_to_string(copy.repo.join(to)).unwrap();
    copy.write(to, &format!("{before}{tests}"));
    let run = report["run"].as_str().unwrap();
    let verified = json(chaos(copy, &["verify", run, "--json"]));
    let count = |list: &str| verified[list].as_array().unwrap().len() as u64;
    assert_eq!(
        count("now_caught") + count("still_missed"),
        missed,
        "{verified}"
    );
    assert_eq!(copy.sandboxes(), 0);
    verified
}

/// The list in which the change into `replacement` is.
pub fn list_of(verified: &serde_json::Value, replacement: &str) -> &'static str {
    let lists = ["now_caught", "still_missed", "gone", "unknown"];
    let has = |list: &&str| {
        let mut changes = verified[*list].as_array().unwrap().iter();
        changes.any(|m| m["replacement"] == replacement)
    };
    lists.into_iter().find(has).unwrap_or("none")
}

/// What an audit gave.
pub struct Audited {
    pub rows: Rows,
    pub results: Results,
}

/// Audits `file` (relative to the project) with the settings of the project's `chaos.toml`,
/// then with `change` applied to them.
pub async fn audit_with(
    copy: &Copy,
    file: &str,
    change: impl FnOnce(&mut Settings),
) -> Result<Audited, String> {
    let _turn = ONE_AT_A_TIME.acquire().await.unwrap();
    let user = UserSettings {
        allowed_folders: vec![copy.repo.clone()],
        allow_project_commands: true,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    let mut settings = chaos::config::load_settings(&copy.repo).map_err(|e| e.to_string())?;
    settings.python = Some(super::python());
    settings.workers = Some(1);
    // Far more than any of them needs, also on a busy machine.
    settings.time_limit = Duration::from_secs(1800);
    change(&mut settings);
    let location = locate(&copy.repo.join(file), &user).map_err(|e| e.to_string())?;
    let project = open_project(location, &settings, &user).map_err(|e| e.to_string())?;
    let source = decode_source(&fs::read(&project.file).unwrap()).unwrap();
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        ..FindOptions::default()
    };
    let found = find_mutants(&source, &options).map_err(|e| format!("{e:?}"))?;
    let sandbox = Sandbox::create_in(&project, &settings.exclude, &copy.cache())
        .map_err(|e| e.to_string())?;
    let instrumented = instrument(&source, &found.mutants, TOKEN, sandbox.runtime_dir())
        .map_err(|e| format!("{e:?}"))?;
    let selection = select_tests(&project, &settings).map_err(|e| e.to_string())?;
    let began = Instant::now();
    let context = Context {
        project: &project,
        sandbox: &sandbox,
        source: &source,
        instrumented: &instrumented,
        token: TOKEN,
        mutants: &found.mutants,
        selection: &selection,
        settings: &settings,
        deadline: began + settings.time_limit,
        machine: &Machine::now,
        said_when_lost: None,
    };
    let results = test_mutants(&context, CancellationToken::new(), |_: Progress| {})
        .await
        .map_err(|e| e.to_string())?;
    let rows = rows_of(file, &found.mutants, &results.outcomes, &found.skipped);
    drop(sandbox);
    Ok(Audited { rows, results })
}

pub async fn audit(copy: &Copy, file: &str) -> Audited {
    match audit_with(copy, file, |_| {}).await {
        Ok(audited) => audited,
        Err(error) => panic!("the audit of {file} failed: {error}"),
    }
}
