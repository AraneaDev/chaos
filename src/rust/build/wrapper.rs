//! Starts cargo on the copy, so that it builds with the helper and changes nothing else, and asks it
//! how it starts the test programs.

use super::errors::Diagnostic;
use super::lints::LINTS;
use super::{BuildContext, BuildError};
use crate::limits::{Slot, worker_count};
use crate::process::{Started, private_folder};
use crate::rust::cargo::{Configs, Features, Homes, Program, Target, TargetKind};
use crate::rust::cargo::{config_in, package_ids, real, without_included};
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::typescript::runner::without_dots;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use toml::Value;

const GB: u64 = 1024 * 1024 * 1024;
/// How long to wait for the rest of the output when cargo has ended.
const LAST_LINES: Duration = Duration::from_secs(10);

/// What cargo gets from us, and a test program does not get from cargo. The wrapper itself is
/// passed on: a test that starts cargo on the package needs it to build the switches.
const NOT_FOR_TESTS: [&str; 12] = [
    MARK,
    DOC_FOLDER,
    "RUSTC",
    "RUSTDOC",
    // Of the one that builds the doc tests. The user's own one comes back by itself.
    "RUST_TEST_THREADS",
    "RUSTC_WRAPPER",
    "CARGO_INCREMENTAL",
    "CARGO_TERM_QUIET",
    // Those are of the script that wrote the environment down.
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
];
/// Only for `Started`, which finds by its value what a build has started.
const MARK: &str = "CHAOS_BUILD";
/// Where the doc tests of one start of rustdoc are kept, see `doc_tests`.
pub(super) const DOC_FOLDER: &str = "CHAOS_DOC";

/// One line that cargo prints with `--message-format json`.
#[derive(Debug, Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
enum Line {
    CompilerMessage {
        message: Diagnostic,
    },
    CompilerArtifact(Artifact),
    #[serde(other)]
    Other,
}

/// Something that cargo has built, now or before.
#[derive(Debug, Deserialize)]
pub(super) struct Artifact {
    #[serde(default)]
    package_id: String,
    target: ArtifactTarget,
    profile: ArtifactProfile,
    filenames: Vec<PathBuf>,
    executable: Option<PathBuf>,
}

/// Kinds of what runs during the build.
const SCRIPT: &str = "custom-build";
const MACRO: &str = "proc-macro";

impl Artifact {
    fn is(&self, kind: &str) -> bool {
        self.target.kind == [kind]
    }
}

#[derive(Debug, Deserialize)]
struct ArtifactTarget {
    name: String,
    kind: Vec<String>,
    src_path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct ArtifactProfile {
    test: bool,
}

/// What came of one start of cargo.
#[derive(Debug, Default)]
pub(super) struct Round {
    pub is_built: bool,
    pub said: Vec<Diagnostic>,
    pub artifacts: Vec<Artifact>,
    /// Lines of cargo that could not be read, so that nobody knows what they said.
    pub unread: usize,
    /// The lines that are not of cargo.
    pub printed: Vec<String>,
    /// The end of what cargo says besides.
    pub text: String,
}

/// In which programs the audited file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Holds {
    Nowhere,
    OnlyTests,
    Program,
}

pub(super) struct Cargo<'a> {
    ctx: &'a BuildContext<'a>,
    /// With the scripts and what they write, below the runtime folder.
    scripts: PathBuf,
    target_dir: PathBuf,
    target: Option<String>,
    /// What cargo calls the packages in the copy, by their names.
    ids: BTreeMap<String, String>,
    /// To give with `--config`, the last one counts most.
    configs: Vec<PathBuf>,
    /// The number of jobs comes from the user.
    has_jobs: bool,
    one_job: bool,
    /// The test programs that cargo has refused, because they need a feature that is off.
    refused: Refused,
    end: Instant,
    /// For cargo itself, on top of what it always gets.
    env: Vec<(OsString, OsString)>,
    /// What comes after `--`.
    after: Vec<OsString>,
}

impl<'a> Cargo<'a> {
    pub async fn new(
        ctx: &'a BuildContext<'a>,
        target_dir: PathBuf,
        end: Instant,
    ) -> io::Result<Self> {
        let scripts = ctx.sandbox.runtime_dir().join("build");
        private_folder(&scripts)?;
        let configs = configs_around(ctx);
        let has_jobs = std::env::var_os("CARGO_BUILD_JOBS").is_some() || configs.sets_jobs();
        // The folder without a link in it, as cargo finds it when it starts there.
        let folder = real(&ctx.sandbox.path_of(&ctx.workspace.folder));
        let toolchain = ctx.workspace.toolchain.clone();
        let asking = tokio::task::spawn_blocking(move || package_ids(&toolchain, &folder));
        let ids = asking.await.map_err(io::Error::other)?;
        let cargo = Cargo {
            ctx,
            scripts,
            target_dir,
            target: target_of_build(ctx.workspace),
            // It has worked in the project. When it does not here, the build says why.
            ids: ids.unwrap_or_default(),
            configs: configs_for_copy(ctx)?,
            has_jobs,
            one_job: false,
            refused: Refused::default(),
            end,
            env: vec![],
            after: vec![],
        };
        cargo.use_levels_of_project(false)?;
        cargo.write_script("runner.sh", &recorder(&cargo.recorded()))?;
        Ok(cargo)
    }

    /// Whether the next builds take the levels of lints that the project sets, see `lints`.
    pub fn use_levels_of_project(&self, is_so: bool) -> io::Result<()> {
        self.write_script("wrapper.sh", &wrapper(self.ctx.helper, is_so))
    }

    pub(super) fn write_script(&self, name: &str, text: &[u8]) -> io::Result<()> {
        let path = self.scripts.join(name);
        // A test that starts cargo can be using it.
        if fs::read(&path).is_ok_and(|old| old == text) {
            return Ok(());
        }
        fs::write(&path, text)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }

    pub(super) fn script(&self, name: &str) -> PathBuf {
        self.scripts.join(name)
    }

    pub(super) fn give(&mut self, env: Vec<(OsString, OsString)>, after: Vec<OsString>) {
        (self.env, self.after) = (env, after);
    }

    /// The environment by which everything that comes of a start is found again.
    pub(super) fn for_all(&self) -> (&'static str, PathBuf) {
        (MARK, self.mark().join("x"))
    }

    pub(super) fn rustdoc(&self) -> PathBuf {
        let rustc = &self.ctx.workspace.toolchain.rustc;
        rustc.with_file_name("rustdoc")
    }

    /// How many compilers may run at the same time.
    pub(super) fn compilers(&self) -> usize {
        let machine = self.ctx.bounds.watch.machine();
        if self.one_job {
            1
        } else {
            worker_count(&machine, GB, self.ctx.settings)
        }
    }

    fn recorded(&self) -> PathBuf {
        self.scripts.join("programs")
    }

    /// Builds the programs and the tests. Only errors in the code end in a `Round` that is not
    /// built.
    pub async fn build(&mut self) -> Result<Round, BuildError> {
        let workspace = self.ctx.workspace;
        let mut args = self.common("build");
        args.extend(["--keep-going", "--message-format", "json"].map(OsString::from));
        // As in `cargo test`, or that would build all of it again.
        args.extend(["--profile", "test"].map(OsString::from));
        // Without tests too: what is only in a test build cannot be missed by a test.
        let is_lib = |t: &Target| matches!(t.kind, TargetKind::Lib | TargetKind::ProcMacro);
        if workspace.targets.iter().any(is_lib) {
            args.push("--lib".into());
        }
        args.push("--bins".into());
        let [usual, mut by_name] = self.picked();
        let mut round = self.run(&[&args[..], &usual].concat()).await?;
        // It says so before it builds anything, of one at a time.
        while !round.is_built && self.refused.is_new(&round.text) {
            let [usual, _] = self.picked();
            round = self.run(&[&args[..], &usual].concat()).await?;
        }
        // `cargo build` passes over what has `test = false`.
        while round.is_built && !by_name.is_empty() {
            let mut args = self.common("test");
            args.extend(["--no-run", "--message-format", "json"].map(OsString::from));
            args.extend(by_name.iter().cloned());
            let more = self.run(&args).await?;
            if !more.is_built && self.refused.is_new(&more.text) {
                let [_, left] = self.picked();
                if left != by_name {
                    by_name = left;
                    continue;
                }
            }
            round.is_built = more.is_built;
            round.said.extend(more.said);
            round.artifacts.extend(more.artifacts);
            round.unread += more.unread;
            round.text = more.text;
            break;
        }
        if !round.is_built
            && let Some(said) = missing_crate(&round.text)
        {
            let folder = workspace.root.clone();
            return Err(BuildError::MissingCrate { said, folder });
        }
        Ok(round)
    }

    /// The arguments that pick the chosen test programs, and those that pick the ones that
    /// `cargo test` only runs when it is asked for them by name.
    ///
    /// The first ones can pick more than was chosen. A name is an error when it needs a feature that
    /// is off, in any of the packages, so one that cargo has refused is left out. `--tests` passes over
    /// such a target, as `cargo test` does, but it also builds the test files that were not chosen, so
    /// it is only for when a name that was refused in one package is chosen in another one.
    fn picked(&self) -> [Vec<OsString>; 2] {
        let run = self.ctx.workspace.chosen.iter().filter(|t| t.test);
        let run = run.filter(|t| !self.refused.has(t));
        let (by_name, usual): (Vec<&Target>, Vec<&Target>) = run.partition(|t| t.passed_over);
        let needs_all = |t: &&Target| t.kind != TargetKind::Test || self.refused.has_name(&t.name);
        let is_chosen = self.ctx.settings.tests.is_some();
        let usual = if usual.iter().any(needs_all) || (!is_chosen && !usual.is_empty()) {
            vec!["--tests".into()]
        } else {
            picking(&usual)
        };
        [usual, picking(&by_name)]
    }

    /// The chosen test programs in the order of cargo, and how it starts them, which it tells by
    /// starting a script in their place. For after a build. Also the names of those that are not in
    /// the build, because they need a feature that is off.
    pub async fn programs(
        &mut self,
        artifacts: &[Artifact],
    ) -> Result<(Vec<Program>, Vec<String>), BuildError> {
        let recorded = self.recorded();
        let made = fs::remove_dir_all(&recorded).or_else(|error| match error.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(error),
        });
        (made.and_then(|()| private_folder(&recorded))).map_err(cannot_prepare)?;
        let triple = (self.target.as_ref()).unwrap_or(&self.ctx.workspace.toolchain.host);
        let script = self.scripts.join("runner.sh");
        let script = if Configs::of_audit(self.ctx.workspace).has_text_runner(triple) {
            // Cargo splits it at the spaces, and only the full path can have some.
            let folder = self.ctx.sandbox.path_of(&self.ctx.workspace.folder);
            toml_text(&relative(&real(&folder), &real(&script)))
        } else {
            format!("[{}]", toml_text(&script))
        };
        // Last, so that it goes before a runner in a config file.
        let runner = [
            OsString::from("--config"),
            format!("target.{triple}.runner={script}").into(),
        ];
        let mut shown = String::new();
        for picked in self.picked().into_iter().filter(|it| !it.is_empty()) {
            let mut args = self.common("test");
            args.extend(["--no-run", "-v", "--message-format", "short"].map(OsString::from));
            args.extend(picked.iter().cloned());
            shown.push_str(&self.run_well(&args).await?.text);
            shown.push('\n');
            let mut args = runner.to_vec();
            args.extend(self.common("test"));
            args.extend(picked);
            self.run_well(&args).await?;
        }
        let starts = read_starts(&recorded).map_err(cannot_prepare)?;

        let (mut programs, mut not_built) = (vec![], vec![]);
        let own = &self.ctx.workspace.package;
        let has_others = self.ctx.workspace.chosen.iter().any(|t| t.package != *own);
        let missing = |what: String| cannot_prepare(io::Error::other(what));
        for target in self.ctx.workspace.chosen.iter().filter(|t| t.test) {
            let source = real(&self.ctx.sandbox.path_of(&target.source));
            let built = artifacts.iter().find(|artifact| {
                artifact.profile.test
                    && artifact.target.name == target.name
                    && real(&artifact.target.src_path) == source
                    && is_kind(target.kind, &artifact.target.kind)
            });
            let Some(file) = built.and_then(|artifact| artifact.executable.as_ref()) else {
                if target.needs_features {
                    not_built.push(match has_others {
                        true => format!("{} ({})", target.name, target.package),
                        false => target.name.clone(),
                    });
                    continue;
                }
                return Err(missing(format!("cargo does not build {}", target.name)));
            };
            let start = starts.iter().find(|start| start.file == *file).cloned();
            let (Some(Start { folder, env, .. }), Some((place, runner))) =
                (start, runner_of(&shown, file))
            else {
                return Err(missing(format!("cargo does not start {}", file.display())));
            };
            let program = Program {
                target: target.name.clone(),
                kind: target.kind,
                runner,
                file: file.clone(),
                folder,
                env,
                harness: target.harness,
                must_panic: false,
            };
            programs.push((place, program));
        }
        programs.sort_by_key(|(place, _)| *place);
        Ok((programs.into_iter().map(|(_, it)| it).collect(), not_built))
    }

    /// For what has to work after a build that did.
    async fn run_well(&mut self, args: &[OsString]) -> Result<Round, BuildError> {
        let round = self.run(args).await?;
        if round.is_built {
            return Ok(round);
        }
        let text = format!(
            "cargo does not tell how it starts the tests: {}",
            round.text
        );
        Err(cannot_prepare(io::Error::other(text)))
    }

    /// Which programs have the audited file in them, by the lists of files that the compiler writes.
    pub fn holds_file(&self, artifacts: &[Artifact]) -> Holds {
        let programs = artifacts.iter().filter(|artifact| !artifact.is(SCRIPT));
        let found = programs.filter_map(|artifact| {
            let files = artifact.filenames.iter().chain(&artifact.executable);
            let lists: BTreeSet<PathBuf> = files.filter_map(|built| list_of(built)).collect();
            let is_in = lists.iter().any(|list| self.names_file(list));
            is_in.then_some(if artifact.profile.test {
                Holds::OnlyTests
            } else {
                Holds::Program
            })
        });
        found.max().unwrap_or(Holds::Nowhere)
    }

    /// Whether the compiler has read the audited file for what this list is of.
    fn names_file(&self, list: &Path) -> bool {
        let file = real(&self.ctx.sandbox.path_of(self.ctx.file));
        let top = self.ctx.sandbox.path_of(&self.ctx.workspace.root);
        let text = fs::read_to_string(list).unwrap_or_default();
        let mut named = listed(&text).into_iter();
        named.any(|named| named.file_name() == file.file_name() && real(&top.join(named)) == file)
    }

    /// Whether the audited file can run while cargo builds: in a macro or a build script, of this
    /// package or of one that uses it.
    pub fn runs_file(&self, artifacts: &[Artifact]) -> bool {
        let runs = |artifact: &&Artifact| artifact.is(SCRIPT) || artifact.is(MACRO);
        artifacts.iter().filter(runs).any(|artifact| {
            // A script has another name than its list, in the same folder.
            let folders = artifact.filenames.iter().filter_map(|built| built.parent());
            let beside = folders.flat_map(entries);
            let mut lists = (artifact.filenames.iter().filter_map(|built| list_of(built))).chain(
                beside.filter(|file| artifact.is(SCRIPT) && file.extension() == Some("d".as_ref())),
            );
            let mut dependents = self.ctx.workspace.dependents.iter();
            dependents.any(|name| *self.id_of(name) == artifact.package_id)
                || lists.any(|list| self.names_file(&list))
        })
    }

    /// Whether a name that the compiler gives is that of the audited file. A relative one counts
    /// from the top of the workspace.
    pub fn is_audited_file(&self) -> impl Fn(&str) -> bool + use<> {
        let file = real(&self.ctx.sandbox.path_of(self.ctx.file));
        let top = self.ctx.sandbox.path_of(&self.ctx.workspace.root);
        let known = std::cell::RefCell::new(BTreeMap::<String, bool>::new());
        move |name| {
            let mut known = known.borrow_mut();
            if let Some(answer) = known.get(name) {
                return *answer;
            }
            let answer = real(&top.join(name)) == file;
            known.insert(name.to_string(), answer);
            answer
        }
    }

    fn id_of<'s>(&'s self, name: &'s String) -> &'s String {
        self.ids.get(name).unwrap_or(name)
    }

    /// The command with what it has in every start, but for the number of jobs. It always has all
    /// packages, also when it is for one of them, because they share their features.
    pub(super) fn common(&self, command: &str) -> Vec<OsString> {
        let workspace = self.ctx.workspace;
        let mut packages = vec![&workspace.package];
        packages.extend(workspace.chosen.iter().map(|target| &target.package));
        packages.sort();
        packages.dedup();
        let mut args: Vec<OsString> = vec![command.into(), "--target-dir".into()];
        args.push(self.target_dir.clone().into());
        if let Some(target) = &self.target {
            args.extend(["--target".into(), target.into()]);
        }
        for package in packages {
            args.extend(["-p".into(), self.id_of(package).into()]);
        }
        match &workspace.features {
            Features::Default => {}
            Features::All => args.push("--all-features".into()),
            Features::Named(names) => {
                args.extend(["--features".into(), names.join(",").into()]);
            }
        }
        args
    }

    fn command(&self, args: &[OsString]) -> Command {
        let toolchain = &self.ctx.workspace.toolchain;
        let mut command = toolchain.command(&toolchain.cargo);
        command
            .current_dir(self.ctx.sandbox.path_of(&self.ctx.workspace.folder))
            .env("RUSTC", &toolchain.rustc)
            // One that answers from a store could give the program of another build.
            .env("RUSTC_WRAPPER", "")
            .env("RUSTC_WORKSPACE_WRAPPER", self.scripts.join("wrapper.sh"))
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_TERM_QUIET", "false")
            .env(self.for_all().0, self.for_all().1)
            .args(["--offline", "--color", "never"]);
        for config in &self.configs {
            command.arg("--config").arg(config);
        }
        let folder = toml_text(&self.target_dir);
        for setting in [
            "profile.dev.debug=false",
            "profile.test.debug=false",
            // It can be apart from the target folder, and then shared with other copies.
            &format!("build.build-dir={folder}"),
        ] {
            command.args(["--config", setting]);
        }
        command.args(args);
        if let Some(jobs) = self.jobs() {
            command.args(["-j", &jobs.to_string()]);
        }
        command.envs(self.env.iter().map(|(name, value)| (name, value)));
        if !self.after.is_empty() {
            command.arg("--").args(&self.after);
        }
        command.into()
    }

    fn jobs(&self) -> Option<usize> {
        if self.one_job {
            return Some(1);
        }
        (!self.has_jobs).then(|| self.compilers())
    }

    fn mark(&self) -> PathBuf {
        self.scripts.join("mark")
    }

    /// Starts cargo, and once more with one job when the memory runs short.
    pub(super) async fn run(&mut self, args: &[OsString]) -> Result<Round, BuildError> {
        self.run_this(|cargo| cargo.command(args)).await
    }

    /// As `run`, for a command that `make` gives anew for each start.
    pub(super) async fn run_this(
        &mut self,
        make: impl Fn(&Self) -> Command,
    ) -> Result<Round, BuildError> {
        let bounds = self.ctx.bounds;
        loop {
            let left = self.end.saturating_duration_since(Instant::now());
            let (command, mark) = (make(self), self.mark());
            let run = bounds
                .limited(left, None, async |stop, slot| {
                    run_once(command, &mark, stop, slot, |processes| {
                        bounds.note_left(processes);
                    })
                    .await
                })
                .await
                .map_err(halted)?;
            let is_short = match run.halt {
                Some(Halt::Memory) => true,
                Some(halt) => return Err(halted(halt)),
                None => false,
            };
            let round = run.result.map_err(cannot_prepare)?;
            match round {
                // The kernel ends a compiler too, and then cargo says so.
                Some(round) if !is_short && !was_killed(&round) => return Ok(round),
                None if !is_short => return Err(BuildError::TooSlow),
                _ if self.one_job => return Err(BuildError::NoMemory),
                _ => self.one_job = true,
            }
        }
    }
}

fn was_killed(round: &Round) -> bool {
    !round.is_built && round.text.contains("(signal: 9, SIGKILL")
}

fn halted(halt: Halt) -> BuildError {
    match halt {
        Halt::Deadline => BuildError::TooSlow,
        Halt::Memory => BuildError::NoMemory,
        halt => BuildError::Halt(halt),
    }
}

pub(super) fn cannot_prepare(error: io::Error) -> BuildError {
    let text = format!("Chaos cannot build the copy of the project: {error}");
    BuildError::Halt(Halt::Failed(Failure::Runner { text }))
}

/// `None` when it was stopped.
async fn run_once(
    command: Command,
    mark: &Path,
    stop: CancellationToken,
    slot: &Slot<'_>,
    note_left: impl Fn(Vec<crate::limits::Process>),
) -> io::Result<Option<Round>> {
    let (mut started, mut lines) = Started::start_and_read(command, mark)?;
    slot.set_pytest(started.id());
    let mut round = Round::default();
    let mut is_open = true;
    let status = loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break None,
            line = lines.recv(), if is_open => match line {
                Some(line) => round.read(&line),
                None => is_open = false,
            },
            status = started.wait() => break Some(status?),
        }
    };
    // Also what a build script has left behind.
    note_left(started.end().await);
    let Some(status) = status else {
        return Ok(None);
    };
    round.read_rest(&mut lines).await?;
    round.is_built = status.success();
    round.text = started.output().await;
    Ok(Some(round))
}

impl Round {
    async fn read_rest(&mut self, lines: &mut mpsc::Receiver<Vec<u8>>) -> io::Result<()> {
        while let Some(line) = tokio::time::timeout(LAST_LINES, lines.recv()).await? {
            self.read(&line);
        }
        Ok(())
    }

    fn read(&mut self, line: &[u8]) {
        match serde_json::from_slice(line) {
            Ok(Line::CompilerMessage { mut message }) => {
                if message.level == "warning" {
                    // There is one for each switch.
                    message.rendered = None;
                }
                self.said.push(message);
            }
            Ok(Line::CompilerArtifact(artifact)) => self.artifacts.push(artifact),
            Ok(Line::Other) => {}
            // What a build script prints does not come here, so other lines are not from cargo.
            Err(_) if line.starts_with(b"{\"reason\"") => self.unread += 1,
            Err(_) => (self.printed).push(String::from_utf8_lossy(line).trim_end().to_string()),
        }
    }
}

// What cargo is given.

/// `rustc` for the packages of the workspace. The path of the real one is the first argument.
///
/// What cargo only asks goes on as it is: where a kind of library cannot be made, as on musl, cargo
/// reads that in a warning. A build has `--emit` too, and can have a `--print` of the user.
fn wrapper(helper: &Path, has_own_levels: bool) -> Vec<u8> {
    let mut text = br#"#!/bin/sh
asks=
for word do
    case $word in
        -vV) asks=1; break ;;
        --print | --print=*) asks=1 ;;
        --emit | --emit=*) asks=; break ;;
    esac
done
[ -n "$asks" ] && exec "$@"
exec "$@""#
        .to_vec();
    text.extend(with_helper(helper));
    // The project can forbid warnings. The switches ask something deprecated, so the compiler names
    // each one that it has compiled.
    if !has_own_levels {
        text.extend(b" --cap-lints warn");
        for lint in LINTS {
            text.extend(format!(" --force-warn {lint}").as_bytes());
        }
    }
    text.extend(b" -A warnings --force-warn deprecated\n");
    text
}

/// The arguments with which the compiler finds the helper.
pub(super) fn with_helper(helper: &Path) -> Vec<u8> {
    let folder = helper.parent().unwrap_or(helper);
    let mut text = b" --extern chaos_rt=".to_vec();
    text.extend(for_shell(helper.as_os_str()));
    text.extend(b" -L dependency=");
    text.extend(for_shell(folder.as_os_str()));
    text
}

/// Writes down how it is started, in a new folder in `into`.
fn recorder(into: &Path) -> Vec<u8> {
    recorder_in(&for_shell(into.join("XXXXXX").as_os_str()))
}

/// The same for a folder that is given as the shell reads it.
pub(super) fn recorder_in(template: &[u8]) -> Vec<u8> {
    let mut text = b"#!/bin/sh\nfolder=$(mktemp -d ".to_vec();
    text.extend(template);
    text.extend(
        br#") || exit 1
pwd > "$folder/folder"
printf '%s\0' "$@" > "$folder/arguments"
env -0 > "$folder/env" 2>/dev/null ||
    perl -e 'print map {"$_=$ENV{$_}\0"} keys %ENV' > "$folder/env"
"#,
    );
    text
}

pub(super) fn for_shell(text: &OsStr) -> Vec<u8> {
    let mut quoted = vec![b'\''];
    for &byte in text.as_bytes() {
        match byte {
            b'\'' => quoted.extend(b"'\\''"),
            byte => quoted.push(byte),
        }
    }
    quoted.push(b'\'');
    quoted
}

fn toml_text(path: &Path) -> String {
    Value::String(path.display().to_string()).to_string()
}

/// The way from a folder to a file.
fn relative(from: &Path, to: &Path) -> PathBuf {
    let shared = from.components().zip(to.components());
    let shared = shared.take_while(|(one, other)| one == other).count();
    let up = from.components().skip(shared).map(|_| Component::ParentDir);
    up.chain(to.components().skip(shared)).collect()
}

/// What cargo does not build by its name, because it needs a feature that is off.
#[derive(Default)]
struct Refused {
    /// By package and name.
    targets: BTreeSet<(String, String)>,
    /// Cargo did not say which one in a way that is known here.
    can_be_any: bool,
}

impl Refused {
    /// Whether cargo refuses one in this text that is not known yet.
    fn is_new(&mut self, text: &str) -> bool {
        // error: target `name` in package `package` requires the features: `feature`
        let Some(line) = (text.lines()).find(|line| line.contains("requires the features")) else {
            return false;
        };
        let quoted: Vec<&str> = line.split('`').skip(1).step_by(2).collect();
        if let [name, package, _, ..] = quoted[..]
            && (self.targets).insert((package.to_string(), name.to_string()))
        {
            return true;
        }
        !std::mem::replace(&mut self.can_be_any, true)
    }

    /// Only for test programs, since a name can be that of an example too.
    fn has(&self, target: &Target) -> bool {
        let is_it =
            |(package, name): &(String, String)| *package == target.package && *name == target.name;
        target.kind == TargetKind::Test && self.targets.iter().any(is_it)
    }

    fn has_name(&self, wanted: &str) -> bool {
        self.can_be_any || self.targets.iter().any(|(_, name)| name == wanted)
    }
}

/// What picks these targets alone in `cargo test`. Two packages can have one of the same name.
fn picking(targets: &[&Target]) -> Vec<OsString> {
    let each = targets.iter().map(|target| match target.kind {
        TargetKind::Lib | TargetKind::ProcMacro => ("--lib", None),
        TargetKind::Bin => ("--bin", Some(&target.name)),
        TargetKind::Test => ("--test", Some(&target.name)),
        TargetKind::Bench => ("--bench", Some(&target.name)),
        TargetKind::Example => ("--example", Some(&target.name)),
    });
    let each: BTreeSet<(&str, Option<&String>)> = each.collect();
    let args = each.into_iter().flat_map(|(option, name)| {
        let name = name.map(OsString::from);
        [Some(OsString::from(option)), name]
    });
    args.flatten().collect()
}

/// The list of source files that the compiler has written for something that it built. Cargo puts
/// some of that also under a plain name, with a list of its own beside it: that one has the files of
/// the build script too, so it does not say what is in the program.
fn list_of(built: &Path) -> Option<PathBuf> {
    let beside = |built: &Path| {
        let name = built.file_stem()?.to_str()?;
        let names = [name, name.strip_prefix("lib").unwrap_or(name)];
        let mut lists = names
            .map(|name| built.with_file_name(format!("{name}.d")))
            .into_iter();
        lists.find(|list| list.exists())
    };
    let folder = built.parent()?;
    if ["deps", "out"].iter().any(|name| folder.ends_with(name)) {
        return beside(built);
    }
    let own = fs::metadata(built).ok()?;
    let is_same = |file: &Path| {
        fs::metadata(file).is_ok_and(|meta| (meta.dev(), meta.ino()) == (own.dev(), own.ino()))
    };
    // From cargo 1.100 on each package has folders of its own.
    let mut folders = vec![folder.join("deps")];
    for package in entries(&folder.join("build")) {
        folders.extend(entries(&package).into_iter().map(|unit| unit.join("out")));
    }
    let files: Vec<PathBuf> = folders.iter().flat_map(|folder| entries(folder)).collect();
    // On macOS, and where no second name can be made, cargo copies the file.
    let first = (files.iter().find(|file| is_same(file)))
        .or_else(|| files.iter().find(|file| is_copy(built, file)));
    // Without the file that it comes from, only the list of cargo is left.
    (first.and_then(|file| beside(file))).or_else(|| beside(built))
}

/// Whether cargo can have copied this file, with or without a hash in its name, to the plain name.
/// That keeps the hyphens of the package, which the compiler writes as underscores.
fn is_copy(plain: &Path, file: &Path) -> bool {
    let stem = |path: &Path| Some(path.file_stem()?.to_str()?.replace('-', "_"));
    let (Some(name), Some(of)) = (stem(plain), stem(file)) else {
        return false;
    };
    let rest = of.strip_prefix(&name);
    let length = |path: &Path| fs::metadata(path).ok().map(|meta| meta.len());
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
        && plain.extension() == file.extension()
        && length(plain) == length(file)
        && matches!((fs::read(plain), fs::read(file)), (Ok(one), Ok(other)) if one == other)
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

fn is_kind(kind: TargetKind, said: &[String]) -> bool {
    let first = said.first().map_or("", String::as_str);
    match kind {
        TargetKind::Bin => first == "bin",
        TargetKind::Test => first == "test",
        TargetKind::Bench => first == "bench",
        TargetKind::Example => first == "example",
        TargetKind::Lib | TargetKind::ProcMacro => {
            !["bin", "test", "bench", "example"].contains(&first)
        }
    }
}

fn configs_around(ctx: &BuildContext<'_>) -> Configs {
    let cargo_home = Homes::of_this_process().of_cargo();
    Configs::around(&ctx.workspace.folder, cargo_home.as_deref())
}

/// What the project is built for when that is not simply this machine: the helper has to be built
/// for the same.
pub fn target_of_build(workspace: &crate::rust::cargo::Workspace) -> Option<String> {
    let set = std::env::var("CARGO_BUILD_TARGET").ok();
    let cargo_home = Homes::of_this_process().of_cargo();
    let configs = Configs::around(&workspace.folder, cargo_home.as_deref());
    let target = set.or_else(|| Some(configs.build("target")?.1.to_string()));
    let target = target.filter(|target| !target.is_empty())?;
    // Only cargo knows this one.
    let is_host = target == "host-tuple";
    Some(if is_host {
        workspace.toolchain.host.clone()
    } else {
        target
    })
}

/// Puts the config files from above the project above the copy, where cargo finds them by itself, and
/// below everything that is in the copy. Given with `--config` they would win over that, and with
/// those of the copy after them cargo 1.94 has the lists in there twice, such as a runner for
/// `cfg(..)`. That is only for a file with the old name `config`, which cannot be included.
fn configs_for_copy(ctx: &BuildContext<'_>) -> io::Result<Vec<PathBuf>> {
    let above = without_included(&ctx.workspace.configs_above);
    if above.is_empty() {
        return Ok(vec![]);
    }
    let has_new_name = |file: &PathBuf| file.extension().is_some_and(|end| end == "toml");
    if above.iter().all(has_new_name)
        && let Some(folder) = ctx.sandbox.copy().parent()
    {
        // Of these the last one counts most.
        let paths: Vec<String> = above.iter().rev().map(|file| toml_text(file)).collect();
        let folder = folder.join(".cargo");
        fs::create_dir_all(&folder)?;
        let text = format!("include = [{}]\n", paths.join(", "));
        fs::write(folder.join("config.toml"), text)?;
        return Ok(vec![]);
    }
    let folder = ctx.sandbox.path_of(&ctx.workspace.folder);
    let inside = folder.ancestors();
    let inside = inside.take_while(|folder| folder.starts_with(ctx.sandbox.copy()));
    let nearest_first = inside.filter_map(config_in).chain(above.iter().cloned());
    let mut configs: Vec<PathBuf> = nearest_first.collect();
    configs.reverse();
    Ok(configs)
}

/// Names what the config file includes from outside the copy by its full path, in the copy: a
/// relative one leads nowhere from there. `config` is the file in the project.
pub(super) fn name_outside(ctx: &BuildContext<'_>, config: &Path) -> io::Result<()> {
    let text = fs::read_to_string(ctx.sandbox.path_of(config))?;
    let Ok(mut table) = text.parse::<toml_edit::DocumentMut>() else {
        return Ok(());
    };
    let outside = &ctx.workspace.includes_outside;
    let folder = config.parent().unwrap_or(config);
    let full = |path: Option<&str>| {
        let path = without_dots(&folder.join(path?));
        let is_outside = outside
            .iter()
            .any(|(own, other)| own == config && *other == path);
        is_outside.then(|| path.display().to_string())
    };
    match table.get_mut("include") {
        Some(toml_edit::Item::Value(toml_edit::Value::Array(entries))) => {
            for entry in entries.iter_mut() {
                if let Some(path) = full(entry.as_str()) {
                    *entry = path.into();
                } else if let Some(entry) = entry.as_inline_table_mut()
                    && let Some(path) = full(entry.get("path").and_then(|path| path.as_str()))
                {
                    entry.insert("path", path.into());
                }
            }
        }
        Some(toml_edit::Item::ArrayOfTables(entries)) => {
            for entry in entries.iter_mut() {
                if let Some(path) = full(entry.get("path").and_then(|path| path.as_str())) {
                    entry.insert("path", toml_edit::value(path));
                }
            }
        }
        _ => return Ok(()),
    }
    ctx.sandbox.replace_file(config, &table.to_string())
}

// What cargo and the script tell.

/// The sentence of cargo about a crate that it would have to download.
fn missing_crate(text: &str) -> Option<String> {
    const SIGNS: [&str; 4] = [
        "no matching package named",
        "failed to download",
        "but --offline was specified",
        "failed to select a version for the requirement",
    ];
    if !text.contains("offline") {
        return None;
    }
    let mut lines = text.lines().map(str::trim);
    let line = lines.find(|line| SIGNS.iter().any(|sign| line.contains(sign)))?;
    Some(line.trim_start_matches("error:").trim().to_string())
}

/// The files in a list that the compiler or cargo has written for make.
fn listed(text: &str) -> Vec<PathBuf> {
    let lines = text.lines().filter(|line| !line.starts_with('#'));
    let files = lines.filter_map(|line| line.split_once(": "));
    let names = files.flat_map(|(_, files)| {
        // A space in a name has a `\` before it.
        let whole = files.replace("\\ ", "\0");
        let names = whole.split(' ').filter(|name| !name.is_empty());
        let names = names.map(|name| PathBuf::from(name.replace('\0', " ")));
        names.collect::<Vec<_>>()
    });
    names.collect()
}

#[derive(Debug, Clone)]
pub(super) struct Start {
    pub file: PathBuf,
    pub folder: PathBuf,
    pub env: Vec<(OsString, OsString)>,
}

/// What `recorder` has written.
fn read_starts(recorded: &Path) -> io::Result<Vec<Start>> {
    let written = fs::read_dir(recorded)?;
    written.map(|entry| read_start(&entry?.path())).collect()
}

pub(super) fn read_start(written: &Path) -> io::Result<Start> {
    let own: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    let read = |name: &str| fs::read(written.join(name));
    let first = |bytes: Vec<u8>, end: u8| {
        let mut parts = bytes.split(|&byte| byte == end);
        PathBuf::from(OsString::from_vec(parts.next().unwrap_or(b"").to_vec()))
    };
    Ok(Start {
        file: first(read("arguments")?, 0),
        folder: first(read("folder")?, b'\n'),
        env: changed_variables(&read("env")?, &own),
    })
}

/// The variables that differ from those of Chaos, which a program gets anyway.
fn changed_variables(
    written: &[u8],
    own: &BTreeMap<OsString, OsString>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<_> = written
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let at = entry.iter().position(|&byte| byte == b'=')?;
            let text = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
            Some((text(&entry[..at]), text(&entry[at + 1..])))
        })
        .filter(|(name, value)| own.get(name) != Some(value))
        .filter(|(name, _)| !NOT_FOR_TESTS.iter().any(|not| name == not))
        .collect();
    env.sort();
    env
}

/// What the project has in front of a test program, from the commands that cargo shows with
/// `--no-run -v`, and which one of them it is.
fn runner_of(shown: &str, file: &Path) -> Option<(usize, Vec<OsString>)> {
    let commands = shown.lines().filter_map(|line| {
        let command = line.trim().strip_prefix("Executable `")?;
        command.strip_suffix('`')
    });
    let mut runners = commands.map(|command| runner_in(command, file)).enumerate();
    runners.find_map(|(place, runner)| Some((place, runner?)))
}

/// `None` when the command starts something else than this file.
///
/// Cargo quotes the arguments and not the first word, so nothing says where a path with a space in
/// it ends. It ends where there is such a file.
fn runner_in(command: &str, file: &Path) -> Option<Vec<OsString>> {
    if command == file.to_string_lossy() {
        return Some(vec![]);
    }
    let mut first = None;
    for (end, _) in command.match_indices(' ') {
        let (runner, rest) = command.split_at(end);
        let mut words = shell_words(rest);
        let Some(at) = words.iter().position(|word| word == file.as_os_str()) else {
            continue;
        };
        words.truncate(at);
        words.insert(0, runner.into());
        if !runner.contains('/') || Path::new(runner).is_file() {
            return Some(words);
        }
        first.get_or_insert(words);
    }
    first
}

/// The words of a command as cargo shows it: quoted with `'`, and a `\` before what is left.
fn shell_words(command: &str) -> Vec<OsString> {
    let mut words = vec![];
    let mut word: Option<String> = None;
    let mut is_quoted = false;
    let mut signs = command.chars();
    while let Some(sign) = signs.next() {
        match sign {
            '\'' => {
                is_quoted = !is_quoted;
                word.get_or_insert_default();
            }
            '\\' if !is_quoted => word.get_or_insert_default().extend(signs.next()),
            ' ' if !is_quoted => words.extend(word.take()),
            sign => word.get_or_insert_default().push(sign),
        }
    }
    words.extend(word);
    words.into_iter().map(OsString::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_that_cannot_be_read_is_counted() {
        let mut round = Round::default();
        round.read(b"{\"reason\":\"build-finished\",\"success\":true}\n");
        round.read(b"warning: something\n");
        assert_eq!(round.unread, 0);
        round.read(b"{\"reason\":\"compiler-message\",\"message\":{\"spans\":7}}\n");
        assert_eq!(round.unread, 1);
        assert!(round.said.is_empty());
    }

    #[test]
    fn the_list_of_the_compiler_goes_before_that_of_cargo() {
        let tmp = tempfile::tempdir().unwrap();
        let debug = tmp.path();
        for folder in ["deps", "build/a/01/out"] {
            fs::create_dir_all(debug.join(folder)).unwrap();
        }
        for list in ["a.d", "liba.d", "deps/a-01.d", "build/a/01/out/b.d"] {
            fs::write(debug.join(list), "").unwrap();
        }
        fs::write(debug.join("deps/liba-01.rlib"), "").unwrap();
        fs::hard_link(debug.join("deps/liba-01.rlib"), debug.join("liba.rlib")).unwrap();
        fs::write(debug.join("build/a/01/out/b"), "").unwrap();
        fs::hard_link(debug.join("build/a/01/out/b"), debug.join("b")).unwrap();
        let list = |built: &str| {
            list_of(&debug.join(built))
                .map(|list| list.strip_prefix(debug).unwrap().display().to_string())
        };
        assert_eq!(list("deps/liba-01.rmeta").as_deref(), Some("deps/a-01.d"));
        assert_eq!(list("liba.rlib").as_deref(), Some("deps/a-01.d"));
        assert_eq!(list("b").as_deref(), Some("build/a/01/out/b.d"));
        // Copied and not linked, as on macOS.
        fs::write(debug.join("deps/a-01"), "one").unwrap();
        fs::write(debug.join("a"), "one").unwrap();
        assert_eq!(list("a").as_deref(), Some("deps/a-01.d"));
        fs::remove_file(debug.join("liba.rlib")).unwrap();
        fs::write(debug.join("liba.rlib"), "").unwrap();
        assert_eq!(list("liba.rlib").as_deref(), Some("deps/a-01.d"));
        fs::write(debug.join("deps/my_tool-02"), "three").unwrap();
        fs::write(debug.join("deps/my_tool-02.d"), "").unwrap();
        for list in ["my-tool.d", "my-tool"] {
            fs::write(debug.join(list), "three").unwrap();
        }
        assert_eq!(list("my-tool").as_deref(), Some("deps/my_tool-02.d"));
        // Of another build.
        fs::write(debug.join("a"), "two").unwrap();
        assert_eq!(list("a").as_deref(), Some("a.d"));
        assert_eq!(list("c"), None);
    }

    #[test]
    fn the_scripts_take_any_path() {
        let text = wrapper(Path::new("/a b/it's/libchaos_rt.rlib"), false);
        let text = String::from_utf8(text).unwrap();
        assert!(
            text.contains("--extern chaos_rt='/a b/it'\\''s/libchaos_rt.rlib' -L"),
            "{text}"
        );
        assert!(
            text.contains("-L dependency='/a b/it'\\''s' --cap"),
            "{text}"
        );
    }

    #[test]
    fn what_cargo_asks_the_compiler_is_passed_on_as_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("wrapper.sh");
        let helper = Path::new("/h/libchaos_rt.rlib");
        let given = |has_own_levels: bool, args: &str| {
            fs::write(&script, wrapper(helper, has_own_levels)).unwrap();
            let args = args.split(' ').map(OsStr::new);
            let started = std::process::Command::new("sh")
                .arg(&script)
                .args(["printf", "%s\n"])
                .args(args)
                .output()
                .unwrap();
            let said = String::from_utf8(started.stdout).unwrap();
            said.lines().collect::<Vec<_>>().join(" ")
        };
        for has_own_levels in [false, true] {
            let given = |args: &str| given(has_own_levels, args);
            // On musl the answer is partly in a warning.
            for question in [
                "-vV",
                "- --crate-name ___ --print=file-names --crate-type dylib",
                "--print cfg",
            ] {
                assert_eq!(given(question), question);
            }
            // The user can ask for something to be printed in `RUSTFLAGS`, and that is a build.
            for build in [
                "--crate-name a --emit=link a.rs",
                "--print=native-static-libs --crate-name a --emit=link a.rs",
                "--print native-static-libs --crate-name a --emit link a.rs",
            ] {
                let given = given(build);
                assert!(given.starts_with(build), "{given}");
                assert!(given.contains("--extern chaos_rt=/h/libchaos_rt.rlib"));
                assert!(given.contains("-A warnings"), "{given}");
            }
        }
    }

    #[test]
    fn the_script_writes_down_how_it_was_started() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let recorded = base.join("it's here");
        fs::create_dir(&recorded).unwrap();
        let script = base.join("runner.sh");
        fs::write(&script, recorder(&recorded)).unwrap();
        let status = std::process::Command::new("sh")
            .args([
                script.as_os_str(),
                OsStr::new("/x y/a-1"),
                OsStr::new("arg"),
            ])
            .current_dir(&base)
            .env("TWO_LINES", "one\ntwo=3")
            .status();
        assert!(status.unwrap().success());
        let starts = read_starts(&recorded).unwrap();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].file, Path::new("/x y/a-1"));
        assert_eq!(starts[0].folder, base);
        assert_eq!(starts[0].env, [("TWO_LINES".into(), "one\ntwo=3".into())]);
    }

    #[test]
    fn the_runner_is_what_stands_before_the_program() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("it's a").join("run it.sh");
        fs::create_dir(script.parent().unwrap()).unwrap();
        fs::write(&script, "").unwrap();
        let script = script.display();
        let shown = format!(
            "   Compiling a\n  Executable `env 'A=b c' /t/deps/a-1`\n  Executable `/t/d e/b-2`\n  \
             Executable `{script} -x '/t/it'\\''s/c-3'`\n  Executable `/no/file -y /t/d-4`\n"
        );
        let runner = |file: &str| runner_of(&shown, Path::new(file));
        let words = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(runner("/t/deps/a-1"), Some((0, words(&["env", "A=b c"]))));
        assert_eq!(runner("/t/d e/b-2"), Some((1, vec![])));
        let script = script.to_string();
        assert_eq!(runner("/t/it's/c-3"), Some((2, words(&[&script, "-x"]))));
        assert_eq!(runner("/t/d-4"), Some((3, words(&["/no/file", "-y"]))));
        assert_eq!(runner("/t/other"), None);
    }

    #[test]
    fn a_list_of_files_is_read() {
        let text = "/t/liba.rlib: src/lib.rs src/a\\ b.rs\n\nsrc/lib.rs:\n# env-dep:X=a: b\n";
        assert_eq!(
            listed(text),
            [Path::new("src/lib.rs"), Path::new("src/a b.rs")]
        );
    }
}
