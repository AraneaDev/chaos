//! Rust projects that are built with all changes in them, and their programs.

#[path = "rust_toolchain.rs"]
mod toolchain;

use chaos::config::{Settings, UserSettings};
use chaos::find::{FindOptions, Found};
use chaos::host::HostCheck;
use chaos::limits::Machine;
use chaos::mutant::Mutant;
use chaos::project::{Project, SetupError, locate, open_project};
use chaos::rust::build::{Bounds, BuildContext, BuildError, BuildFolder, Built, build};
use chaos::rust::cargo::{Program, Workspace, find_workspace};
use chaos::rust::find::find_mutants;
use chaos::rust::helper::{self, ACTIVE, ANOTHER_BUILD, REACH, TOKEN, make_reach_file};
use chaos::sandbox::Sandbox;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use toolchain::asked_toolchain;

pub const GB: u64 = 1024 * 1024 * 1024;

/// A repository with Rust in it, beside a cache folder.
pub struct Repo {
    _tmp: TempDir,
    pub base: PathBuf,
}

impl Repo {
    pub fn new(files: &[(&str, &str)]) -> Repo {
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let repo = Repo {
            base: tmp.path().canonicalize().unwrap(),
            _tmp: tmp,
        };
        for (file, text) in files {
            repo.write(&format!("repo/{file}"), text);
        }
        repo
    }

    /// One package with the name `a`.
    pub fn package(files: &[(&str, &str)]) -> Repo {
        let repo = Repo::new(files);
        repo.write("repo/Cargo.toml", &manifest("a", ""));
        repo
    }

    pub fn write(&self, file: &str, text: &str) {
        let path = self.base.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn open(&self, file: &str, settings: &Settings) -> Opened {
        self.try_open(file, settings).unwrap()
    }

    /// The error says why a file is not audited.
    pub fn try_open(&self, file: &str, settings: &Settings) -> Result<Opened, SetupError> {
        let user = UserSettings {
            allowed_folders: vec![self.base.join("repo")],
            allow_project_commands: false,
            languages_off: vec![],
            host: HostCheck::default(),
        };
        let location = locate(&self.base.join("repo").join(file), &user)?;
        let project = open_project(location, settings, &user)?;
        let mut workspace = find_workspace(&project, settings)?;
        if let Some(toolchain) = asked_toolchain() {
            workspace.toolchain = toolchain;
        }
        let sandbox = Sandbox::create_in(&project, &[], &self.base.join("k")).unwrap();
        let source = fs::read_to_string(&project.file).unwrap();
        Ok(Opened {
            found: find_mutants(&source, &FindOptions::default()).unwrap(),
            source,
            project,
            workspace,
            sandbox,
            settings: settings.clone(),
            token: 1,
        })
    }

    pub fn folder(&self) -> BuildFolder {
        BuildFolder::create(&self.base.join("k")).unwrap()
    }
}

pub fn manifest(name: &str, more: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}")
}

pub struct Opened {
    pub project: Project,
    pub workspace: Workspace,
    pub sandbox: Sandbox,
    pub source: String,
    pub found: Found,
    pub settings: Settings,
    pub token: u32,
}

/// The helper is the same for all crates here.
pub async fn helper(workspace: &Workspace) -> (&'static Path, &'static Path) {
    static HELPER: OnceCell<(TempDir, PathBuf, PathBuf)> = OnceCell::const_new();
    let made = HELPER.get_or_init(|| async {
        let tmp = TempDir::new().unwrap();
        let lost = tmp.path().join("lost");
        let file = helper::compile(&workspace.toolchain, None, tmp.path(), &lost).await;
        make_reach_file(&lost, 1000).unwrap();
        (tmp, file.unwrap(), lost)
    });
    let (_, file, lost) = made.await;
    (file, lost)
}

pub fn machine() -> Machine {
    Machine {
        cores: 3,
        total: 8 * GB,
        available: 4 * GB,
    }
}

/// Whether it changes `original` into something that begins with `new`, brackets aside.
pub fn is_change(m: &Mutant, original: &str, new: &str) -> bool {
    m.original == original && m.replacement.replace(['(', ')'], "").starts_with(new)
}

impl Opened {
    /// Only these changes, as `original` and how the new code begins.
    pub fn only(mut self, changes: &[(&str, &str)]) -> Opened {
        let all = self.found.mutants.clone();
        self.found.mutants.retain(|m| {
            let mut changes = changes.iter();
            changes.any(|(original, new)| is_change(m, original, new))
        });
        let shown: Vec<_> = all.iter().map(|m| (&m.original, &m.replacement)).collect();
        assert!(
            self.found.mutants.len() >= changes.len(),
            "{changes:?} not all in {shown:#?}"
        );
        self
    }

    pub fn id(&self, original: &str, new: &str) -> u32 {
        let mut all = self.found.mutants.iter();
        let found = all.find(|m| is_change(m, original, new));
        found
            .unwrap_or_else(|| panic!("no {original} to {new} in {:#?}", self.found.mutants))
            .id
    }

    pub async fn with<T>(
        &self,
        folder: &BuildFolder,
        machine: &(dyn Fn() -> Machine + Sync),
        stop: CancellationToken,
        work: impl AsyncFnOnce(&BuildContext<'_>) -> T,
    ) -> T {
        // Far away, so that only the build itself can keep to its part of the time limit.
        let deadline = Instant::now() + Duration::from_secs(3600);
        let bounds = Bounds::new(deadline, machine, stop);
        let ctx = BuildContext {
            workspace: &self.workspace,
            sandbox: &self.sandbox,
            file: &self.project.file,
            source: &self.source,
            found: &self.found,
            token: self.token,
            folder,
            helper: helper(&self.workspace).await.0,
            bounds: &bounds,
            settings: &self.settings,
        };
        tokio::select! {
            result = work(&ctx) => result,
            () = bounds.watch.run() => unreachable!(),
        }
    }

    pub async fn build_in(&self, folder: &BuildFolder) -> Result<Built, BuildError> {
        let stop = CancellationToken::new();
        self.with(folder, &machine, stop, async |ctx| build(ctx).await)
            .await
    }

    /// The text of the file in the copy.
    pub fn in_copy(&self) -> String {
        fs::read_to_string(self.sandbox.path_of(&self.project.file)).unwrap()
    }
}

/// What a program did.
pub struct Ran {
    pub passed: bool,
    pub output: String,
    pub reached: BTreeSet<u32>,
    pub other_build: bool,
}

/// Starts all tests of a program, as an audit does.
pub async fn run(opened: &Opened, program: &Program, active: u32) -> Ran {
    let folder = TempDir::new().unwrap();
    let reach = folder.path().join("reach");
    let last = opened.found.mutants.iter().map(|m| m.id).max();
    make_reach_file(&reach, last.unwrap_or(0)).unwrap();
    let mut words = program
        .runner
        .iter()
        .chain([program.file.as_os_str().to_os_string()].iter())
        .cloned()
        .collect::<Vec<_>>()
        .into_iter();
    let output = Command::new(words.next().unwrap())
        .args(words)
        .current_dir(&program.folder)
        .envs(program.env.iter().map(|(name, value)| (name, value)))
        .env(ACTIVE, active.to_string())
        .env(TOKEN, opened.token.to_string())
        .env(REACH, &reach)
        .output()
        .unwrap();
    let bytes = fs::read(&reach).unwrap();
    let mut reached: BTreeSet<u32> = (0..)
        .zip(&bytes)
        .filter(|(_, b)| **b != 0)
        .map(|(at, _)| at)
        .collect();
    let other_build = reached.remove(&(ANOTHER_BUILD as u32));
    Ran {
        passed: output.status.success(),
        output: String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr),
        reached,
        other_build,
    }
}
