//! One PHPUnit process: how it is started, what it tells and how it ended.
//!
//! PHP starts fast, so every run has a process of its own, and its mutant is on from the first
//! line of the project's bootstrap file. `php/chaos_prepend.php` runs before PHPUnit and loads the
//! helper and an extension, which write down what happens. The settings of the project stay as
//! they are, but for logs and coverage, which nobody reads in the copy, and the cache folder: each
//! run has an empty one, so what failed in one run does not come first in the next. opcache is off
//! as well, unless `Session::compile` has filled a folder for it. See `compiled`.

mod compiled;
mod events;
mod known;

pub use compiled::wait_to_compile;
pub use events::{Problem, TestResult, Unfinished};

use crate::limits::{Process, Starved};
use crate::php::instrument::RUNTIME;
use crate::php::runner::Runner;
use crate::process::{Signal, Started, put_file};
use crate::python::session;
use crate::sandbox::{Runtime, Sandbox, SessionFolder};
use crate::skips::SkippedGroup;
use compiled::Compiled;
use events::Events;
use known::{Chosen, Known, class_of};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const HELPER: &str = "chaos_runtime.php";
const PREPEND: &str = "chaos_prepend.php";
const FILES: [(&str, &str); 3] = [
    (HELPER, RUNTIME),
    (PREPEND, include_str!("php/chaos_prepend.php")),
    (
        "chaos_extension.php",
        include_str!("php/chaos_extension.php"),
    ),
];
/// Compiles files for later runs, see `compiled.rs`.
const COMPILE: (&str, &str) = ("chaos_compile.php", include_str!("php/chaos_compile.php"));
/// The class in `chaos_extension.php`.
const EXTENSION: &str = "ChaosExtension";
/// The file in the folder of a run that `chaos_runtime.php` writes to and looks for.
const EVENTS: &str = "events";
/// The file in the folder of a run by which the helper knows that it has to tell every file.
const TELL_FILES: &str = "tell_files";
/// The file in the folder of a run with `Job::each`, for the extension.
const EACH: &str = "each";
/// The folder in the folder of a run where PHPUnit keeps what it wants to know the next time.
const CACHE: &str = "cache";
/// How often to look whether others keep the run from going on.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The most bytes in a pattern for `--filter`. PHP refuses one that takes more than 64 KB when it
/// is compiled, which is up to three times its length, and PHPUnit then runs no test at all without
/// a word about the pattern.
const LONGEST_FILTER: usize = 20_000;

/// Several sessions can share one sandbox, and need different folders.
static NEXT_RUN: AtomicU32 = AtomicU32::new(1);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Job {
    /// The mutant that is on, `None` for none.
    pub mutant: Option<u32>,
    /// The test files, as paths in the original project or relative to `Runner::root`. Without
    /// any, PHPUnit runs what the config of the project names.
    pub files: Vec<PathBuf>,
    /// Only these, as `TestResult::method` has them, with all their data sets, and with the tests
    /// that they need, wherever those are. The session has to know them, from a run before this one
    /// or from `Session::know`. `Session::fits` tells whether there are too many for one run. With
    /// this PHPUnit passes over every `.phpt` file.
    pub methods: Option<Vec<String>>,
    /// Stop at the first failure. A test that only fails by a setting of the project, such as a
    /// risky one, stops the run when the session knows these settings: from a run before this one,
    /// or from `Session::know`.
    pub stop_on_defect: bool,
    /// Fill `JobEnd::files`.
    pub tells_files: bool,
    /// The mutant that is on while each of these methods runs, instead of `mutant`. Not one that the
    /// loading of a file reaches, and not in a process that the test starts.
    pub each: BTreeMap<String, u32>,
}

impl Job {
    pub fn has_no_mutant(&self) -> bool {
        self.mutant.is_none() && self.each.is_empty()
    }
}

/// How a run ended, and all that is known about it by then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEnd {
    pub end: End,
    /// Those that have ended, in the order in which they ran.
    pub tests: Vec<TestResult>,
    /// What was running when the process ended before PHPUnit was done. `None` when it did not get
    /// as far as the first test.
    pub unfinished: Option<Unfinished>,
    /// Failures that are not of one test.
    pub problems: Vec<Problem>,
    /// Classes that skipped themselves in `setUpBeforeClass`. Their tests are not in `tests`.
    pub skipped_classes: Vec<SkippedGroup>,
    /// Deprecations and notices outside of a test that do not count, because the project always has
    /// them.
    pub accepted: Vec<String>,
    /// The mutants whose effect can be in any test: reached before the first one, such as by a data
    /// provider or the constructor of a test class, or by the top of the audited file, which runs
    /// once for all tests, or where no test or class can be named. Only a run of all tests tells
    /// about these.
    pub loading: Vec<u32>,
    /// The tokens of the changed files that were loaded. Without the one of the audited file that
    /// file never ran, and no mutant in it can have survived.
    pub tokens: Vec<String>,
    /// Files that were loaded from outside of the sandbox, by PHPUnit and by the processes that it
    /// runs tests in. The original of the audited file is in here when a link leads back to it.
    /// `None` when that is not known: PHPUnit did not come to the end of the tests, or one of these
    /// processes was killed. What a test starts by itself does not tell this.
    pub outside: Option<Vec<PathBuf>>,
    /// With `Job::tells_files` the files in the copy that were loaded, by their place there.
    pub files: Vec<PathBuf>,
    /// The tests that should have run and did not, as in `TestResult::method`: those that were
    /// asked for by name, and those that wait for a test that has not passed. Without a mutant
    /// this has every test that never runs in this project, and later runs leave that one out
    /// unless it was asked for. When nothing has failed, a run with a name in here tells nothing
    /// about a mutant.
    pub not_run: Vec<String>,
    /// How long everything around the tests and their classes took: PHP, the bootstrap, loading
    /// all files with the data providers, and the end.
    pub startup_millis: u64,
    /// A process loaded the audited file and could not tell which mutant was on, or what it had to
    /// tell was lost.
    pub lost_process: bool,
    /// The mutants that such a process reached, which are not measured by this run. They are also
    /// with the test that ran.
    pub lost: Vec<u32>,
    /// PHPUnit has left tests out: it stopped at a failure or, by a setting of the project, at
    /// something else. When nothing has failed, this run tells nothing about a mutant.
    pub stopped_early: bool,
    /// The settings that can have made it stop, such as `stopOnSkipped`: those of the project, and
    /// with `Job::stop_on_defect` also those of Chaos.
    pub stopped_by: Vec<String>,
    /// No test ran and nothing went wrong, but the project does not accept a run without a test.
    /// Then `end` is `Failed`.
    pub is_empty: bool,
    /// What makes a run fail in this project, for `Session::know`.
    pub fails_on: Vec<String>,
    /// The end of what PHPUnit and the tests have printed. It can have secrets of the project in
    /// it, so it is never written to a file.
    pub output: String,
    /// How long other programs kept the run waiting, which was added to its limit.
    pub starved: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// PHPUnit came to its end, with this exit code. It is 0 when PHPUnit accepts the run.
    Finished { code: i32 },
    /// The process ended before that, by `exit`, a fatal error or a signal, or because PHPUnit
    /// could not load the project. Also when it ended in another way than PHPUnit had told.
    Died { status: String },
    /// It took longer than its limit.
    TimedOut,
    /// It was cancelled.
    Stopped,
    /// These processes of the tests could not be ended. They can change the next results.
    StillRunning { processes: Vec<Process> },
    /// The run says nothing about the tests: it could not be done.
    Failed { reason: String },
}

impl JobEnd {
    fn of(end: End) -> JobEnd {
        JobEnd {
            end,
            tests: Vec::new(),
            unfinished: None,
            problems: Vec::new(),
            skipped_classes: Vec::new(),
            accepted: Vec::new(),
            loading: Vec::new(),
            tokens: Vec::new(),
            outside: None,
            files: Vec::new(),
            not_run: Vec::new(),
            startup_millis: 0,
            lost_process: false,
            lost: Vec::new(),
            stopped_early: false,
            stopped_by: Vec::new(),
            is_empty: false,
            fails_on: Vec::new(),
            output: String::new(),
            starved: Duration::ZERO,
        }
    }

    /// Whether something has failed by which PHPUnit would not accept the run. Also true for a run
    /// that ended before it was done, when something had failed by then.
    pub fn has_failed(&self) -> bool {
        self.tests.iter().any(|test| !test.passed)
            || !self.problems.is_empty()
            || matches!(self.end, End::Finished { code } if code != 0)
    }

    /// Whether all tests that were asked for ran to their end, and nothing has failed. Only then
    /// can a mutant have survived, when it is not in `lost` and the token is there.
    pub fn is_clean(&self) -> bool {
        self.end == (End::Finished { code: 0 })
            && !self.has_failed()
            && !self.stopped_early
            && self.not_run.is_empty()
    }

    /// The deprecations and notices by which PHPUnit does not accept this run.
    pub fn gives(&self) -> BTreeSet<&str> {
        let tests = self.tests.iter().flat_map(|test| &test.gives);
        let problems = self.problems.iter().filter(|problem| problem.is_given);
        (tests.chain(problems.map(|problem| &problem.message)))
            .chain(&self.accepted)
            .map(String::as_str)
            .collect()
    }

    /// Makes a run without a mutant pass that only has these against it.
    pub fn accept_own(&mut self) {
        let given = self.gives().into_iter().map(String::from).collect();
        self.accept(&given);
    }

    /// Takes away what is wrong with these places, such as a data provider that always fails. PHPUnit
    /// tells of it in every run of the class, and the other tests in there can judge.
    fn without(&mut self, places: &BTreeSet<String>) {
        let before = self.problems.len();
        self.problems
            .retain(|problem| problem.is_given || !places.contains(&problem.place));
        let is_left = self.tests.iter().any(|test| !test.passed) || !self.problems.is_empty();
        let has_ended = matches!(self.end, End::Finished { .. });
        if self.problems.len() < before && !is_left && has_ended {
            self.end = End::Finished { code: 0 };
        }
    }

    /// Takes away what is only there because of deprecations and notices that the project always
    /// has.
    fn accept(&mut self, given: &BTreeSet<String>) {
        let mut has_accepted = false;
        for test in self.tests.iter_mut().filter(|test| test.only_gives) {
            match test.gives.iter().find(|text| !given.contains(*text)) {
                Some(new) => test.message.clone_from(new),
                None => {
                    test.passed = true;
                    test.message.clear();
                    has_accepted = true;
                }
            }
        }
        self.problems.retain(|problem| {
            let is_new = !problem.is_given || !given.contains(&problem.message);
            if !is_new {
                self.accepted.push(problem.message.clone());
                has_accepted = true;
            }
            is_new
        });
        // This is the exit code for everything but an error.
        let is_left = self.tests.iter().any(|test| !test.passed) || !self.problems.is_empty();
        if has_accepted && !is_left && self.end == (End::Finished { code: 1 }) {
            self.end = End::Finished { code: 0 };
        }
    }

    /// Whether this run and another one of the same tests have the same results in the same order.
    /// How long it took and what was printed does not matter.
    pub fn is_same(&self, other: &JobEnd) -> bool {
        let without_words = |end: &JobEnd| {
            let mut end = end.clone();
            for test in &mut end.tests {
                (test.millis, test.class_millis) = (0, 0);
                test.message.clear();
                test.why.clear();
            }
            for class in &mut end.skipped_classes {
                class.why.clear();
            }
            JobEnd {
                files: Vec::new(),
                startup_millis: 0,
                output: String::new(),
                starved: Duration::ZERO,
                ..end
            }
        };
        without_words(self) == without_words(other)
    }

    /// Every mutant that was reached, wherever that was.
    pub fn reached(&self) -> BTreeSet<u32> {
        let tests = self.tests.iter().flat_map(|test| &test.reached);
        let unfinished = self.unfinished.iter().flat_map(|test| &test.reached);
        let all = tests.chain(unfinished).chain(&self.loading);
        all.copied().collect()
    }

    /// The signal that ended the process, when it was one that Chaos did not send.
    pub fn signal(&self) -> Option<Signal> {
        match &self.end {
            End::Died { status } => session::signal_of(status),
            _ => None,
        }
    }
}

/// Where the changed file finds the helper, for `instrument`. A run puts it there.
pub fn runtime_path(sandbox: &Sandbox) -> io::Result<PathBuf> {
    Ok(sandbox.runtime_dir().canonicalize()?.join(HELPER))
}

/// Runs PHPUnit in one sandbox, one process at a time. The caller puts the changed file there.
pub struct Session {
    php: PathBuf,
    phpunit: PathBuf,
    config: Option<PathBuf>,
    /// Where the tests run, in the copy.
    root: PathBuf,
    original_root: PathBuf,
    /// The copy of the project, and the project.
    copy: PathBuf,
    original: PathBuf,
    runtime: Runtime,
    runtime_path: PathBuf,
    /// The name of the folder of the last run.
    folder: Option<String>,
    fails_on: Vec<String>,
    /// The deprecations and notices that the project has without a mutant too.
    given: BTreeSet<String>,
    /// What does not work without a mutant either and is no test, such as a data provider.
    broken: BTreeSet<String>,
    known: Known,
    /// opcache is there.
    can_compile: bool,
    compiled: Option<Compiled>,
    /// The last run had what is in `compiled`.
    used_compiled: bool,
    /// The next run goes without it.
    skips_compiled: bool,
}

impl Session {
    pub fn new(runner: &Runner, sandbox: &Sandbox) -> Session {
        // The highest folder that is in the copy.
        let is_copied = |folder: &&Path| sandbox.path_of(folder) != **folder;
        let original = runner.root.ancestors().take_while(is_copied).last();
        let original = original.unwrap_or(&runner.root);
        // As PHP names them, which resolves every link.
        let real = |path: PathBuf| path.canonicalize().unwrap_or(path);
        Session {
            php: runner.php.clone(),
            phpunit: sandbox.path_of(&runner.phpunit),
            config: (runner.config.as_ref()).map(|config| sandbox.path_of(config)),
            root: real(sandbox.path_of(&runner.root)),
            original_root: runner.root.clone(),
            copy: real(sandbox.path_of(original)),
            original: original.to_path_buf(),
            runtime: sandbox.runtime().clone(),
            runtime_path: real(sandbox.runtime_dir().to_path_buf()),
            folder: None,
            fails_on: Vec::new(),
            given: BTreeSet::new(),
            broken: BTreeSet::new(),
            known: Known::default(),
            can_compile: runner.has_extension(compiled::EXTENSION),
            compiled: None,
            used_compiled: false,
            skips_compiled: false,
        }
    }

    /// Whether `compile` can do anything.
    pub fn can_compile(&self) -> bool {
        self.can_compile
    }

    /// Compiles these files, which must be as they were copied, so that later runs start faster.
    /// Only runs of nothing but these test files use it. `audited` is left out, by its path in the
    /// copy. False when it cannot be done, and then later runs are as they were.
    pub async fn compile(
        &mut self,
        files: &[PathBuf],
        audited: &Path,
        tests: &[PathBuf],
        limit: Duration,
        stop: CancellationToken,
        started: impl FnOnce(libc::pid_t),
    ) -> bool {
        self.compiled = None;
        let job = Job {
            files: tests.to_vec(),
            ..Job::default()
        };
        let audited = audited.canonicalize();
        let Ok(audited) = audited else { return false };
        let files = files.iter().filter(|file| **file != audited);
        let files: Vec<PathBuf> = files.cloned().collect();
        let first = wait_to_compile(&files);
        let folder = self.runtime_path.join(compiled::FOLDER);
        let tests = self.whole(&job).files.into_iter().collect();
        let compiled = Compiled::new(folder, files, tests);
        if !self.can_compile || compiled.files().next().is_none() {
            return false;
        }
        tokio::select! {
            _ = stop.cancelled() => return false,
            _ = tokio::time::sleep(first) => {}
        }
        let Ok((mut php, _)) = self.start_compiling(&compiled) else {
            return false;
        };
        started(php.id());
        let (ended, _) = wait(&mut php, limit, &stop).await;
        let left = php.end().await;
        let output = php.output().await;
        let is_done = matches!(ended, Ended::ByItself(Ok(status)) if status.success())
            && left.is_empty()
            && output.trim_end().ends_with(compiled::DONE);
        if is_done {
            self.compiled = Some(compiled);
        }
        is_done
    }

    fn start_compiling(&mut self, compiled: &Compiled) -> io::Result<(Started, PathBuf)> {
        let (name, folder) = self.next_run()?;
        put_file(&self.runtime_path, COMPILE.0, COMPILE.1, &name)?;
        self.runtime.remove(compiled::FOLDER)?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(compiled.folder())?;
        let list = folder.path().join("files");
        let files: Vec<&[u8]> = compiled.files().map(|f| f.as_os_str().as_bytes()).collect();
        fs::write(&list, files.join(&0))?;
        let mut command = Command::new(&self.php);
        command
            .args(compiled::on(compiled.folder(), true))
            // Nothing of the user runs here.
            .args(["-d", "auto_prepend_file=", "-d", "auto_append_file="])
            .args(["-d", "memory_limit=-1"])
            .arg(self.runtime_path.join(COMPILE.0))
            .args([&list, compiled.folder()])
            .current_dir(&self.root)
            .env("TMPDIR", folder.temporary())
            .env("CHAOS_EVENTS", folder.path().join(EVENTS));
        let path = folder.path().to_path_buf();
        Ok((Started::start(command, &path)?, path))
    }

    /// From now on every run compiles all it needs by itself.
    pub fn stop_compiled(&mut self) {
        self.compiled = None;
    }

    /// The last run may have used what a file was before, so it says nothing. See `Compiled`.
    pub fn may_be_stale(&self) -> bool {
        let is_stale = |all: &Compiled| !all.is_whole() || all.may_have_moved();
        self.used_compiled && self.compiled.as_ref().is_some_and(is_stale)
    }

    /// The last run had compiled code.
    pub fn used_compiled(&self) -> bool {
        self.used_compiled
    }

    /// After a run that may be stale: the next one compiles all it needs. So do all others when the
    /// files are not what they were, or when this happens too often to win time.
    pub fn distrust_compiled(&mut self) {
        self.skips_compiled = true;
        if let Some(compiled) = &mut self.compiled {
            compiled.note_in_vain();
            if !compiled.is_whole() || !compiled.pays() {
                self.compiled = None;
            }
        }
    }

    /// Takes over what a run of another session, without a mutant, has told: which tests there
    /// are, what they need, how long they take, and what makes a run fail in this project. A
    /// session remembers this from its own runs. Only after this the deprecations and notices of
    /// that run do not count any more, in no test.
    pub fn know(&mut self, end: &JobEnd) {
        self.given.extend(end.gives().into_iter().map(String::from));
        let broken = end.problems.iter().filter(|problem| !problem.is_given);
        self.broken
            .extend(broken.map(|problem| problem.place.clone()));
        self.fails_on.clone_from(&end.fails_on);
        self.known.learn(end);
    }

    /// Whether one run can take all these methods, with what they need.
    pub fn fits(&self, methods: &[String]) -> bool {
        let job = Job {
            methods: Some(methods.to_vec()),
            ..Job::default()
        };
        // Without the answer `run` tells what is wrong.
        let chosen = self.known.choose(&job);
        chosen.map_or(true, |chosen| {
            filter(chosen.methods.as_deref().unwrap_or(methods)).len() <= LONGEST_FILTER
        })
    }

    /// How long `job` took without a mutant, in milliseconds. That is with everything around the
    /// tests: what they need, the fixtures of their classes, the bootstrap and loading all files.
    /// The limit of a run has to be built from this and not from the tests alone.
    pub fn millis(&self, job: &Job) -> Result<u64, String> {
        self.known.millis(&self.whole(job))
    }

    /// The same job, with files as `TestResult::file` has them.
    fn whole(&self, job: &Job) -> Job {
        let files = job.files.iter().map(|file| {
            let path = self.original_root.join(file);
            let real = path.canonicalize().ok();
            let real = real.filter(|real| real.starts_with(&self.original));
            real.unwrap_or(path)
        });
        Job {
            files: files.collect(),
            ..job.clone()
        }
    }

    /// Runs the tests of `job`. When that takes longer than `limit`, or `stop` is cancelled, or
    /// this future is dropped, PHPUnit and everything it started are killed. Time in which other
    /// programs had all processors does not count. Must run in a tokio runtime with IO and time
    /// enabled.
    pub async fn run(&mut self, job: &Job, limit: Duration, stop: CancellationToken) -> JobEnd {
        self.run_and_tell(job, limit, stop, |_| {}).await
    }

    /// As `run`. `started` gets the id of the process as soon as there is one.
    pub async fn run_and_tell(
        &mut self,
        job: &Job,
        limit: Duration,
        stop: CancellationToken,
        started: impl FnOnce(libc::pid_t),
    ) -> JobEnd {
        let began = Instant::now();
        let (mut phpunit, folder) = match self.start(job) {
            Ok(started) => started,
            Err(reason) => return JobEnd::of(End::Failed { reason }),
        };
        started(phpunit.id());
        let (ended, starved) = wait(&mut phpunit, limit, &stop).await;
        // What a test has left running could change the next run, or still write down something.
        let left = phpunit.end().await;
        let output = phpunit.output().await;
        let events = match fs::read(folder.join(EVENTS)) {
            Ok(text) => Events::read(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Events::default(),
            Err(error) => {
                let reason = format!("Cannot read what the tests have reached: {error}");
                return JobEnd::of(End::Failed { reason });
            }
        };
        if events.ready {
            self.fails_on.clone_from(&events.fails_on);
        }
        let end = if left.is_empty() {
            how(ended, &events, &output)
        } else {
            End::StillRunning { processes: left }
        };
        let mut end = self.job_end(end, events, output, starved);
        let elapsed = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        end.startup_millis = elapsed.saturating_sub(time_of_tests(&end.tests));
        end.not_run = self.not_run(job, &end.tests);
        if job.has_no_mutant() && matches!(end.end, End::Finished { .. }) {
            self.known.learn(&end);
        }
        end
    }

    fn not_run(&self, job: &Job, tests: &[TestResult]) -> Vec<String> {
        let mut ran: BTreeSet<&str> = BTreeSet::new();
        let mut missing: BTreeSet<&str> = BTreeSet::new();
        for test in tests {
            let name = test.method.as_deref().unwrap_or(&test.id);
            if !test.blocked {
                ran.insert(name);
            } else if !self.known.is_blocked(name) {
                missing.insert(name);
            }
        }
        let asked = job.methods.iter().flatten().map(String::as_str);
        missing.extend(asked.filter(|name| !ran.contains(name)));
        missing.into_iter().map(String::from).collect()
    }

    /// Makes the folder of the next run, in the place of that of the last one.
    fn next_run(&mut self) -> io::Result<(String, SessionFolder)> {
        // The helper looks for `w-` when it does not know the run.
        let run = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
        let name = format!("w-{run}");
        self.runtime.check()?;
        if let Some(before) = self.folder.take() {
            // One that stays costs only room, until the sandbox is deleted.
            let _ = self.runtime.remove(&before);
        }
        let made = self.runtime.session_folder(&name)?;
        self.folder = Some(name.clone());
        Ok((name, made))
    }

    fn start(&mut self, job: &Job) -> Result<(Started, PathBuf), String> {
        let prepare = |error: io::Error| format!("Cannot prepare the run of the tests: {error}");
        let chosen = self.chosen(job)?;
        let skips = std::mem::take(&mut self.skips_compiled);
        let compiled = self.compiled.as_mut();
        let compiled = compiled.filter(|compiled| !skips && compiled.is_for(&chosen.files));
        let settings = compiled.map(|compiled| {
            compiled.note_run();
            compiled::on(compiled.folder(), false)
        });
        self.used_compiled = settings.is_some();
        let settings = settings.unwrap_or_else(compiled::off);
        let (name, made) = self.next_run().map_err(prepare)?;
        let folder = self.runtime_path.join(&name);
        let arguments = self.arguments(job, chosen, settings, &folder.join(CACHE))?;
        for (file, text) in FILES {
            put_file(&self.runtime_path, file, text, &name).map_err(prepare)?;
        }
        if job.tells_files {
            fs::write(folder.join(TELL_FILES), "").map_err(prepare)?;
        }
        if !job.each.is_empty() {
            let each = serde_json::to_vec(&job.each).map_err(io::Error::from);
            fs::write(folder.join(EACH), each.map_err(prepare)?).map_err(prepare)?;
        }
        let mut command = Command::new(&self.php);
        command
            .args(arguments)
            .current_dir(&self.root)
            .env("PWD", &self.root)
            .env("TMPDIR", made.temporary())
            .env("CHAOS_MUTANT", job.mutant.unwrap_or(0).to_string())
            // Tests can read it.
            .env("CHAOS_WORKER", "0")
            .env("CHAOS_EVENTS", folder.join(EVENTS));
        // The helper also finds a run by this file.
        fs::write(folder.join(EVENTS), "").map_err(prepare)?;
        let phpunit = Started::start(command, &folder)
            .map_err(|error| format!("Cannot start PHP {}: {error}", self.php.display()))?;
        Ok((phpunit, folder))
    }

    /// What PHPUnit gets for `job`.
    fn chosen(&self, job: &Job) -> Result<Chosen, String> {
        if job.methods.as_ref().is_some_and(Vec::is_empty) {
            return Err("There is no test to run".to_string());
        }
        self.known.choose(&self.whole(job))
    }

    /// None of these may make PHPUnit warn about something that it is silent about in the project's
    /// own run: a project can refuse a run for that.
    fn arguments(
        &self,
        job: &Job,
        chosen: Chosen,
        settings: Vec<OsString>,
        cache: &Path,
    ) -> Result<Vec<OsString>, String> {
        let prepend = self.runtime_path.join(PREPEND);
        // In a setting of PHP these mean something else, and there is no way to write them.
        let special = |byte: &u8| b"\"\\$\n\r".contains(byte);
        if prepend.as_os_str().as_bytes().iter().any(special) {
            return Err(format!(
                "PHP cannot load a file by the path {}. Set XDG_CACHE_HOME to a folder without quotes, backslashes and dollar signs in its path.",
                prepend.display()
            ));
        }
        let mut setting = OsString::from("auto_prepend_file=");
        setting.push(prepend);
        let mut arguments: Vec<OsString> = vec!["-d".into(), setting];
        arguments.extend(settings);
        arguments.push(self.phpunit.clone().into());
        match &self.config {
            Some(config) => arguments.extend(["--configuration".into(), config.into()]),
            None => arguments.push("--no-configuration".into()),
        }
        arguments.extend(["--no-coverage", "--no-logging"].map(OsString::from));
        // Without any cache PHPUnit 13 warns about the order `defects`, which its own config has.
        arguments.extend(["--cache-directory".into(), cache.into()]);
        arguments.extend(["--extension", EXTENSION].map(OsString::from));
        if job.stop_on_defect {
            arguments.extend(stops(&self.fails_on, &self.given).map(OsString::from));
        }
        if let Some(methods) = &chosen.methods {
            let filter = filter(methods);
            if filter.len() > LONGEST_FILTER {
                return Err(format!(
                    "{} test methods are too many for one run of PHPUnit",
                    methods.len()
                ));
            }
            arguments.extend(["--filter".into(), filter.into()]);
        }
        arguments.extend(chosen.files.iter().map(|file| self.in_copy(file).into()));
        Ok(arguments)
    }

    /// Where a path of the original project, or one relative to where the tests run, is in the copy.
    fn in_copy(&self, file: &Path) -> PathBuf {
        let path = self.original_root.join(file);
        match path.strip_prefix(&self.original) {
            Ok(inside) => self.copy.join(inside),
            Err(_) => path,
        }
    }

    fn job_end(&self, end: End, events: Events, output: String, starved: Duration) -> JobEnd {
        let copy = self.copy.join("");
        let copy = copy.to_string_lossy();
        let name_in = |text: &mut String| *text = text.replace(&*copy, "");
        let mut tests = events.tests;
        for test in &mut tests {
            if let Ok(inside) = test.file.strip_prefix(&self.copy) {
                test.file = self.original.join(inside);
            }
            name_in(&mut test.id);
            name_in(&mut test.message);
            name_in(&mut test.why);
            test.gives.iter_mut().for_each(name_in);
        }
        let mut problems = events.problems;
        for problem in &mut problems {
            name_in(&mut problem.place);
            name_in(&mut problem.message);
        }
        let mut skipped_classes = events.skipped_classes;
        for class in &mut skipped_classes {
            name_in(&mut class.name);
            name_in(&mut class.why);
        }
        let mut unfinished = events.unfinished;
        if let Some(id) = unfinished.as_mut().and_then(|test| test.id.as_mut()) {
            name_in(id);
        }
        // Without the extension nobody knows whether PHPUnit got to the tests.
        let is_empty = matches!(end, End::Failed { .. })
            && events.ready
            && events.code == Some(1)
            && tests.is_empty()
            && problems.is_empty();
        let mut end = JobEnd {
            tests,
            unfinished,
            problems,
            skipped_classes,
            loading: events.loading.into_iter().collect(),
            tokens: events.tokens.into_iter().collect(),
            outside: events.outside,
            files: (events.files.into_iter())
                .filter(|file| file.starts_with(&self.copy))
                .collect(),
            lost_process: events.lost_process,
            lost: events.lost.into_iter().collect(),
            stopped_early: events.aborted,
            stopped_by: events.aborted_by,
            is_empty,
            fails_on: events.fails_on,
            output,
            starved,
            ..JobEnd::of(end)
        };
        end.without(&self.broken);
        end.accept(&self.given);
        end
    }
}

/// With what their classes took.
fn time_of_tests(tests: &[TestResult]) -> u64 {
    let classes: BTreeMap<&str, u64> = (tests.iter())
        .filter_map(|test| Some((class_of(test.method.as_deref()?), test.class_millis)))
        .collect();
    tests.iter().map(|test| test.millis).sum::<u64>() + classes.values().sum::<u64>()
}

/// What ended the wait for PHPUnit.
enum Ended {
    ByItself(io::Result<ExitStatus>),
    TimedOut,
    Stopped,
}

/// Also gives how long others kept it waiting.
async fn wait(
    phpunit: &mut Started,
    limit: Duration,
    stop: &CancellationToken,
) -> (Ended, Duration) {
    let began = Instant::now();
    let mut starved = Starved::new(&phpunit.pids());
    let mut waited = Duration::ZERO;
    loop {
        let left = (limit + waited).saturating_sub(began.elapsed());
        let ended = tokio::select! {
            biased;
            status = phpunit.wait() => Ended::ByItself(status),
            _ = stop.cancelled() => Ended::Stopped,
            _ = tokio::time::sleep(LOOK_EVERY.min(left)) => {
                waited = starved.so_far(&phpunit.pids());
                if began.elapsed() < limit + waited {
                    continue;
                }
                Ended::TimedOut
            }
        };
        return (ended, waited);
    }
}

fn how(ended: Ended, events: &Events, output: &str) -> End {
    let status = match ended {
        Ended::TimedOut => return End::TimedOut,
        Ended::Stopped => return End::Stopped,
        Ended::ByItself(Ok(status)) => status,
        Ended::ByItself(Err(error)) => {
            let reason = format!("Cannot tell how PHPUnit ended: {error}");
            return End::Failed { reason };
        }
    };
    // PHPUnit goes on without an extension that it cannot load.
    if !events.ready && output.contains(&format!("extension {EXTENSION}")) {
        let reason = format!("PHPUnit could not load the extension of Chaos:\n{output}");
        return End::Failed { reason };
    }
    let is_empty = events.tests.is_empty() && events.problems.is_empty();
    if is_empty && events.code.is_some_and(|code| code != 0) {
        // PHPUnit calls that a failure, and it must never look like a test that notices a mutant.
        let reason = format!("PHPUnit has run no test:\n{output}");
        return End::Failed { reason };
    }
    match events.code {
        // What the project does when PHP stops can still change how it ends.
        Some(code) if status.code() == Some(code) => End::Finished { code },
        _ => End::Died {
            status: status.to_string(),
        },
    }
}

/// The options that make PHPUnit stop at the first thing that makes the run fail. Its own
/// `--stop-on-defect` also stops at a risky test or a warning that the project accepts, and then
/// the tests after it would never run. Nor may it stop at one of `given`, which the project always
/// has.
fn stops(fails_on: &[String], given: &BTreeSet<String>) -> impl Iterator<Item = &'static str> {
    let by_setting = [
        ("warning", "--stop-on-warning"),
        ("risky", "--stop-on-risky"),
        ("notice", "--stop-on-notice"),
        ("deprecation", "--stop-on-deprecation"),
        ("incomplete", "--stop-on-incomplete"),
        ("skipped", "--stop-on-skipped"),
    ];
    let by_setting = by_setting.into_iter().filter_map(|(kind, option)| {
        let is_given = |text: &String| text.starts_with(&format!("{kind}: "));
        let fails = fails_on.iter().any(|on| on == kind) && !given.iter().any(is_given);
        fails.then_some(option)
    });
    ["--stop-on-error", "--stop-on-failure"]
        .into_iter()
        .chain(by_setting)
}

/// A pattern for exactly these methods, each with all its data sets.
fn filter(methods: &[String]) -> String {
    let mut classes: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for method in methods {
        let (class, name) = method.rsplit_once("::").unwrap_or(("", method));
        classes.entry(class).or_default().insert(name);
    }
    let classes: Vec<String> = (classes.iter())
        .map(|(class, names)| {
            let names: Vec<String> = names.iter().map(|name| quoted(name)).collect();
            format!("{}::(?:{})", quoted(class), names.join("|"))
        })
        .collect();
    format!("/^(?:{})(?: with data set .*)?$/sD", classes.join("|"))
}

fn quoted(name: &str) -> String {
    let mut quoted = String::new();
    for c in name.chars() {
        if c.is_ascii() && !c.is_ascii_alphanumeric() && c != '_' {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_names_each_class_once() {
        let methods = ["A\\B::c", "D::e", "A\\B::a", "A\\B::c"].map(String::from);
        assert_eq!(
            filter(&methods),
            r"/^(?:A\\B::(?:a|c)|D::(?:e))(?: with data set .*)?$/sD"
        );
    }

    #[test]
    fn a_run_stops_only_at_what_fails_it() {
        let stops = |on: &[&str]| -> Vec<&str> {
            let on: Vec<String> = on.iter().map(|on| on.to_string()).collect();
            let given = BTreeSet::from(["notice: old in a.php:3".to_string()]);
            super::stops(&on, &given).collect()
        };
        let always = ["--stop-on-error", "--stop-on-failure"];
        assert_eq!(stops(&["error", "phpunit_warning"]), always);
        assert_eq!(
            stops(&["error", "risky", "notice"])[2..],
            ["--stop-on-risky"]
        );
    }
}
