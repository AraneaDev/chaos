//! One process of a test program that cargo has built: how it is started, how it ended, and what it
//! reached.
//!
//! A program ends with code 0 in many ways that are no pass: a test calls `exit(0)`, or no test has
//! the name that was asked for. So a pass needs the closing line of the harness with the number of
//! tests that were asked for, and just above it their names. The harness writes these with
//! `--show-output`, which every supported Rust has. The names matter: a test that starts another
//! test program can let it print a closing line of its own, and end after that.
//!
//! What tests and their children print to stdout can end up between the parts that the harness
//! writes there. That must not look like `exit(0)`, which a test can notice a change by. With
//! `--show-output` the harness always writes `AT_ITS_END` when all tests are done, in one write
//! that nothing can come between. Without that text the program ended early. With it, and without a
//! closing part that is whole, nobody can tell. Neither can anybody when stdout could not be read to
//! its end, because something that a test has left behind still had it open.

use crate::limits::{KEEPS_MEMORY_LIMIT, Process, Starved, most_ever, usage, with_memory_limit};
use crate::process::{Signal, Started, Text};
use crate::rust::cargo::Program;
use crate::rust::helper::{ACTIVE, ANOTHER_BUILD, REACH, TOKEN, make_reach_file};
use crate::sandbox::Runtime;
use crate::schedule::Failure;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// The last bytes of what the harness and the tests print that are kept for the verdict.
const KEPT: usize = 1024 * 1024;

const MB: u64 = 1024 * 1024;
/// A test may use this much more than without a change, and always `LEAST_MEMORY`.
const MEMORY_FACTOR: u64 = 4;
const LEAST_MEMORY: u64 = 512 * MB;

/// The names of files in the runtime folder and in the folder of a run.
const LOST: &str = "lost";
const REACHED: &str = "reached";

/// How the harness begins its last part, whether tests passed or not.
const AT_ITS_END: &str = "\nsuccesses:\n";

/// When to look for the first time how much memory a process uses and whether others keep it from
/// running, and how often after that. Most tests are done before the first look. In the time
/// between two looks a program gets some 200 MB at most, which `MEMORY_FACTOR` makes up for.
const FIRST_LOOK: Duration = Duration::from_millis(10);
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// For a program that only has to name its tests.
const LIST_LIMIT: Duration = Duration::from_secs(60);
/// The most bytes of names. With more than this the list would not be complete.
const LIST_OUTPUT: usize = 32 * 1024 * 1024;

/// Several sessions can share one runtime folder, and need different folders.
static NEXT_RUN: AtomicU32 = AtomicU32::new(1);

/// Which tests of a program run.
#[derive(Debug, Clone, Copy)]
pub enum Tests<'a> {
    /// The full name, as `Session::list` gives it.
    One(&'a str),
    Several(&'a [String]),
    Whole,
}

pub struct Job<'a> {
    pub program: &'a Program,
    pub tests: Tests<'a>,
    /// The change that is on, `None` for none.
    pub mutant: Option<u32>,
    /// The most memory for each process, see `memory_for`. `None` for no limit.
    pub memory: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// All tests that were asked for, and nothing went wrong.
    Passed {
        tests: usize,
    },
    /// The harness says that these failed. A program without a harness has the name of its target.
    Failed {
        names: Vec<String>,
    },
    /// Ended without the closing line: abort, a signal of its own, `exit`. Also when the exit code
    /// is not 0 and does not go with that line. Without a code it was a signal.
    Ended {
        code: Option<i32>,
    },
    /// It ended with code 0, and what the harness wrote at the end is damaged or not there, because
    /// something else printed at the same moment. Also after a second run. It can have been a pass,
    /// so this says nothing about a change.
    Unclear,
    /// The program does not have all tests that were asked for.
    NoSuchTest,
    /// One that was asked for is marked with `#[ignore]`.
    Ignored,
    TimedOut,
    /// SIGKILL, SIGTERM, SIGINT or SIGHUP, which come from outside, or `stop` was cancelled. Two
    /// more can come from outside and count as `Ended`: SIGQUIT, and a signal that a runner turns
    /// into an exit code, such as 143.
    Stopped(Signal),
    /// These processes of the tests could not be ended. They can change the next results.
    StillRunning {
        processes: Vec<Process>,
    },
    /// This says nothing about the tests: the run could not be done, or what it measured is lost.
    NotDone {
        why: String,
    },
}

/// How a process ended, and all that is known about it by then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEnd {
    pub end: End,
    /// The changes that it came to, with those of the programs it started.
    pub reached: BTreeSet<u32>,
    /// The changes that any process of this audit came to so far without knowing which one is on,
    /// because a test started it with another environment. All sessions share the file for this, so
    /// they are not of this run alone.
    pub lost: BTreeSet<u32>,
    /// A switch of another build was asked, so this is not the right program. Then `end` is
    /// `NotDone`.
    pub other_build: bool,
    pub took: Duration,
    /// The most memory that it was seen to use, with all that it started. 0 when it was done before
    /// the first look.
    pub peak: u64,
    /// The most that one of its processes was seen to have set aside, used or not. More than `peak`
    /// for a test with large stacks or a large buffer that it hardly touches. 0 as with `peak`, and
    /// on macOS.
    pub writable: u64,
    /// How long other programs kept it waiting, which was added to its limit.
    pub starved: Duration,
    /// The end of what it printed, first stdout and then stderr. It can have secrets of the project
    /// in it, so it is never written to a file.
    pub output: String,
}

impl JobEnd {
    /// The reason in `#[ignore = "..."]` of a test that was passed over. Empty when it has none.
    pub fn why_ignored(&self, name: &str) -> &str {
        let mut ignored = ignored_in(&self.output);
        let found = ignored.find(|(ignored, _)| *ignored == name);
        found.map_or("", |(_, why)| why)
    }

    fn not_done(why: String) -> JobEnd {
        JobEnd {
            end: End::NotDone { why },
            reached: BTreeSet::new(),
            lost: BTreeSet::new(),
            other_build: false,
            took: Duration::ZERO,
            peak: 0,
            writable: 0,
            starved: Duration::ZERO,
            output: String::new(),
        }
    }
}

/// Makes the file for what processes reach that were not told anything, for changes up to the
/// number `last`. Its path is for `helper::compile`. This comes before the first session.
pub fn make_lost_file(runtime: &Path, last: u32) -> io::Result<PathBuf> {
    let path = runtime.canonicalize()?.join(LOST);
    make_reach_file(&path, last)?;
    Ok(path)
}

/// How much memory a test may take with a change on, by `JobEnd::peak` and `JobEnd::writable` of
/// its run without one. `limit` is `Settings::memory_limit_mb`.
///
/// A test that was done before the first look can have set aside more than this. It then fails,
/// with a change and without one. So the run that confirms a failure needs the same limit.
pub fn memory_for(peak: u64, writable: u64, limit: Option<u64>) -> u64 {
    let most = limit.map_or(u64::MAX, |mb| mb.saturating_mul(MB));
    let used = peak.saturating_mul(MEMORY_FACTOR).max(LEAST_MEMORY);
    // What it does not use counts for the system, and there is no need for a multiple of that.
    let unused = writable.saturating_sub(peak);
    used.saturating_add(unused).min(most)
}

/// Runs test programs, one process at a time.
pub struct Session {
    /// As it was before any test ran, or what is wrong with it.
    place: Result<Place, String>,
    token: u32,
    worker: usize,
    /// The name of the folder of the last run.
    folder: Option<String>,
}

struct Place {
    runtime: Runtime,
    path: PathBuf,
    /// How long a file with what was reached is.
    reach_len: u64,
}

impl Place {
    fn open(runtime: &Path) -> io::Result<Place> {
        let path = runtime.canonicalize()?;
        Ok(Place {
            runtime: Runtime::open(&path)?,
            reach_len: std::fs::metadata(path.join(LOST))?.len(),
            path,
        })
    }

    fn last(&self) -> u32 {
        u32::try_from(self.reach_len.saturating_sub(1)).unwrap_or(u32::MAX)
    }

    /// The bytes that are set, by number. An error when the file is not as it was made.
    fn read(&self, file: &Path) -> Result<BTreeSet<usize>, String> {
        let cannot = |why: String| format!("Cannot read what the tests have reached: {why}");
        let bytes = std::fs::read(file).map_err(|error| cannot(error.to_string()))?;
        if bytes.len() as u64 != self.reach_len {
            return Err(cannot(format!("{} has another size", file.display())));
        }
        let set = bytes.iter().enumerate().filter(|(_, byte)| **byte != 0);
        Ok(set.map(|(at, _)| at).collect())
    }
}

/// What a process gets, apart from what cargo gives it.
struct Start<'a> {
    arguments: Vec<&'a str>,
    mutant: Option<u32>,
    memory: Option<u64>,
    /// How many bytes of its stdout are kept.
    keep: usize,
}

impl Session {
    /// `runtime` is a folder of Chaos in which `make_lost_file` has run, and `token` the build.
    /// `worker` is different for sessions that run at the same time. What is wrong with the folder
    /// comes out at the first run.
    pub fn new(runtime: &Path, token: u32, worker: usize) -> Session {
        let place = Place::open(runtime)
            .map_err(|error| format!("Cannot use the folder {}: {error}", runtime.display()));
        Session {
            place,
            token,
            worker,
            folder: None,
        }
    }

    /// The full names of all tests in the program, the ignored ones too. Runs none of them.
    pub async fn list(&self, program: &Program) -> Result<Vec<String>, Failure> {
        if !program.harness {
            return Ok(vec![program.target.clone()]);
        }
        let failed = |text: String| Failure::Runner { text };
        let start = Start {
            arguments: vec!["--list"],
            mutant: None,
            memory: None,
            keep: LIST_OUTPUT,
        };
        let name = self.name();
        let mut process = self.start(program, start, &name).map_err(failed)?;
        let waited = wait(&mut process, LIST_LIMIT, None, &CancellationToken::new()).await;
        let left = process.end().await;
        let (output, errors) = (process.output().await, process.errors().await);
        if let Ok(place) = &self.place {
            // One that stays costs only room, until the runtime folder is deleted.
            let _ = place.runtime.remove(&name);
        }
        if !left.is_empty() {
            return Err(Failure::StillRunning { processes: left });
        }
        let what = format!("The test program {}", program.file.display());
        match waited.ended {
            Ended::ByItself(Ok(status)) if status.success() => {}
            Ended::ByItself(Ok(status)) => {
                let all = message(&output, &errors);
                let text = format!("{what} cannot name its tests ({status}):\n{all}");
                return Err(failed(text));
            }
            Ended::ByItself(Err(error)) => {
                return Err(failed(format!("{what} cannot name its tests: {error}")));
            }
            Ended::TimedOut | Ended::Stopped | Ended::TookTooMuch | Ended::OneBelowTookTooMuch => {
                let seconds = LIST_LIMIT.as_secs();
                let text = format!("{what} did not name its tests within {seconds} seconds");
                return Err(failed(text));
            }
        }
        if output.len() >= LIST_OUTPUT {
            return Err(failed(format!(
                "{what} prints too much when it names its tests"
            )));
        }
        names(&output).map_err(|line| {
            failed(format!(
                "{what} does not list its tests as expected: {line}"
            ))
        })
    }

    /// Runs the tests of `job` in one process and one thread, and once more in what is left of
    /// `limit` when the end is `Unclear`. What is told is then of the second run, or of the first
    /// with the time of both when the second one was too slow. When a run takes longer than `limit`,
    /// or `stop` is cancelled, or this future is dropped, the process and everything it started are
    /// killed. Time in which other programs had all processors does not
    /// count. Must run in a tokio runtime with IO and time enabled.
    pub async fn run(&mut self, job: &Job<'_>, limit: Duration, stop: CancellationToken) -> JobEnd {
        self.run_and_tell(job, limit, stop, |_| {}).await
    }

    /// As `run`. `started` gets the id of the process as soon as there is one, for `limits::Watch`,
    /// and that of the second one when there is one.
    pub async fn run_and_tell(
        &mut self,
        job: &Job<'_>,
        limit: Duration,
        stop: CancellationToken,
        mut started: impl FnMut(libc::pid_t),
    ) -> JobEnd {
        let first = self.run_once(job, limit, &stop, &mut started).await;
        let left = (limit + first.starved).saturating_sub(first.took);
        if first.end != End::Unclear || left.is_zero() {
            return first;
        }
        let second = self.run_once(job, left, &stop, &mut started).await;
        // It only had what the first one left.
        if second.end == End::TimedOut {
            return JobEnd {
                // That file only grows.
                lost: second.lost,
                took: first.took + second.took,
                starved: first.starved + second.starved,
                ..first
            };
        }
        second
    }

    async fn run_once(
        &mut self,
        job: &Job<'_>,
        limit: Duration,
        stop: &CancellationToken,
        started: &mut impl FnMut(libc::pid_t),
    ) -> JobEnd {
        if matches!(job.tests, Tests::Several([])) {
            // The harness would take that for all tests.
            return JobEnd::not_done("No test was asked for".to_string());
        }
        let name = self.name();
        let before = self.folder.replace(name.clone());
        let place = match &self.place {
            Ok(place) => place,
            Err(why) => return JobEnd::not_done(why.clone()),
        };
        if let Some(before) = before {
            // As in `list`.
            let _ = place.runtime.remove(&before);
        }
        let start = Start {
            arguments: arguments(job),
            mutant: job.mutant,
            memory: job.memory,
            keep: KEPT,
        };
        let began = Instant::now();
        let mut process = match self.start(job.program, start, &name) {
            Ok(process) => process,
            Err(why) => return JobEnd::not_done(why),
        };
        started(process.id());
        let waited = wait(&mut process, limit, job.memory, stop).await;
        let took = began.elapsed();
        // What a test has left running could change the next run, or still reach something.
        let left = process.end().await;
        let (output, errors) = (process.whole_output().await, process.errors().await);
        let mut end = JobEnd {
            took,
            peak: waited.peak,
            writable: waited.writable,
            starved: waited.starved,
            ..JobEnd::not_done(String::new())
        };
        let reached = place.read(&place.path.join(&name).join(REACHED));
        let both = reached.and_then(|here| Ok((here, place.read(&place.path.join(LOST))?)));
        let changes = |set: BTreeSet<usize>| -> BTreeSet<u32> {
            let numbers = set.into_iter().filter(|&at| at != ANOTHER_BUILD);
            numbers.filter_map(|at| u32::try_from(at).ok()).collect()
        };
        end.end = match both {
            _ if !left.is_empty() => End::StillRunning { processes: left },
            Err(why) => End::NotDone { why },
            Ok((reached, lost)) => {
                end.other_build = reached.contains(&ANOTHER_BUILD);
                end.reached = changes(reached);
                end.lost = changes(lost);
                if end.other_build {
                    let file = job.program.file.display();
                    let why = format!("The test program {file} is of another build");
                    End::NotDone { why }
                } else {
                    let end = how(waited.ended, job, &output);
                    if KEEPS_MEMORY_LIMIT {
                        end
                    } else {
                        within_limit(end, job.memory, waited.own, aborted(job))
                    }
                }
            }
        };
        end.output = message(&output.text, &errors);
        end
    }

    /// For the folder of a run.
    fn name(&self) -> String {
        let run = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
        format!("w-{}-{run}", self.worker)
    }

    /// Starts the program as cargo does, with the folder `name` for what it reaches and for its
    /// temporary files.
    fn start(&self, program: &Program, start: Start, name: &str) -> Result<Started, String> {
        let prepare = |error: io::Error| format!("Cannot prepare the run of the tests: {error}");
        let place = self.place.as_ref().map_err(String::clone)?;
        let made = place.runtime.session_folder(name).map_err(prepare)?;
        let folder = place.path.join(name);
        let reached = folder.join(REACHED);
        make_reach_file(&reached, place.last()).map_err(prepare)?;
        let mut words = program.runner.iter().map(|word| word.as_os_str());
        let first = words.next().unwrap_or(program.file.as_os_str());
        let mut command = Command::new(first);
        command.args(words);
        if !program.runner.is_empty() {
            command.arg(&program.file);
        }
        command
            .args(&start.arguments)
            .current_dir(&program.folder)
            .envs(program.env.iter().map(|(name, value)| (name, value)))
            // Otherwise this names the folder of the user in which Chaos was started.
            .env("PWD", &program.folder)
            .env("TMPDIR", made.temporary())
            .env(ACTIVE, start.mutant.unwrap_or(0).to_string())
            .env(TOKEN, self.token.to_string())
            .env(REACH, &reached);
        if let Some(bytes) = start.memory {
            with_memory_limit(&mut command, bytes);
        }
        Started::start_apart(command, &folder, start.keep)
            .map_err(|error| format!("Cannot start {}: {error}", Path::new(first).display()))
    }
}

/// The names in a list of tests, which ends with how many there are. An error, with the line that
/// is not as expected, when something else is in between: it could be a part of a name.
fn names(output: &str) -> Result<Vec<String>, String> {
    let (mut tests, mut benchmarks) = (Vec::new(), 0);
    let mut lines = output.lines().filter(|line| !line.is_empty());
    for line in lines.by_ref() {
        let test = line.strip_suffix(": test");
        let name = test.or_else(|| line.strip_suffix(": benchmark"));
        if let Some(name) = name.filter(|name| !name.contains(char::is_whitespace)) {
            benchmarks += usize::from(test.is_none());
            tests.push(name.to_string());
            continue;
        }
        let count = |count: usize, what: &str| {
            format!("{count} {what}{}", if count == 1 { "" } else { "s" })
        };
        let only_tests = count(tests.len() - benchmarks, "test");
        let is_last = line == format!("{only_tests}, {}", count(benchmarks, "benchmark"));
        return match lines.next() {
            None if is_last => Ok(tests),
            Some(more) if is_last => Err(more.to_string()),
            _ => Err(line.to_string()),
        };
    }
    Err("it has no end".to_string())
}

/// The end of what a program printed, for people.
fn message(output: &str, errors: &str) -> String {
    const MOST: usize = 64 * 1024;
    let end = |text: &str| {
        let from = text.ceil_char_boundary(text.len().saturating_sub(MOST));
        text[from..].trim().to_string()
    };
    format!("{}\n{}", end(output), end(errors))
        .trim()
        .to_string()
}

/// A program without a harness gets none: nobody knows what it would make of them.
fn arguments<'a>(job: &Job<'a>) -> Vec<&'a str> {
    if !job.program.harness {
        return Vec::new();
    }
    let names: Vec<&str> = match job.tests {
        Tests::One(name) => vec![name],
        Tests::Several(names) => names.iter().map(String::as_str).collect(),
        Tests::Whole => Vec::new(),
    };
    let exact = (!names.is_empty()).then_some("--exact");
    let rest = ["--test-threads", "1", "--show-output"];
    exact.into_iter().chain(names).chain(rest).collect()
}

/// What ended the wait for a process.
enum Ended {
    ByItself(io::Result<ExitStatus>),
    TimedOut,
    Stopped,
    /// It took more memory than it may, where the system does not keep that limit.
    TookTooMuch,
    /// One that it has started was seen with more than that.
    OneBelowTookTooMuch,
}

struct Waited {
    ended: Ended,
    /// How long others kept it waiting.
    starved: Duration,
    peak: u64,
    writable: u64,
    /// The most that it has used itself at any moment, when the system tells.
    own: Option<u64>,
}

/// Waits for the end, and asks before it is gone what the most memory was that it used.
async fn end_and_memory(process: &mut Started) -> (io::Result<ExitStatus>, Option<u64>) {
    let mut own = None;
    if !KEEPS_MEMORY_LIMIT {
        if let Err(error) = process.leave_until_ended().await {
            return (Err(error), None);
        }
        own = most_ever(process.id());
    }
    (process.wait().await, own)
}

async fn wait(
    process: &mut Started,
    limit: Duration,
    memory: Option<u64>,
    stop: &CancellationToken,
) -> Waited {
    let began = Instant::now();
    // It has just started, so it has no others yet.
    let mut account = Starved::new(&[process.id()]);
    let (mut starved, mut peak, mut writable) = (Duration::ZERO, 0, 0);
    let mut own = None;
    let mut pause = FIRST_LOOK;
    let ended = loop {
        let left = (limit + starved).saturating_sub(began.elapsed());
        tokio::select! {
            biased;
            (status, most) = end_and_memory(process) => {
                own = most;
                break Ended::ByItself(status);
            }
            _ = stop.cancelled() => break Ended::Stopped,
            _ = tokio::time::sleep(pause.min(left)) => {}
        }
        pause = LOOK_EVERY;
        let now = usage(process.id());
        starved = account.so_far(&now.pids);
        peak = peak.max(now.memory);
        writable = writable.max(now.writable);
        if !KEEPS_MEMORY_LIMIT && let Some(most) = memory {
            own = most_ever(process.id());
            if own.is_some_and(|own| own > most) {
                break Ended::TookTooMuch;
            }
            if now.largest_below > most {
                break Ended::OneBelowTookTooMuch;
            }
        }
        if began.elapsed() >= limit + starved {
            break Ended::TimedOut;
        }
    };
    Waited {
        ended,
        starved,
        peak: peak.max(own.unwrap_or(0)),
        writable,
        own,
    }
}

/// How tests that passed ended, where Chaos has to keep the memory limit itself. `own` is the most
/// that the process has used at any moment, not only when Chaos looked. So a short peak above the
/// limit counts in each run, and a test that always has one fails without a change too, as where the
/// system keeps the limit. Without `own` nobody knows whether it would have passed there.
fn within_limit(end: End, limit: Option<u64>, own: Option<u64>, over: End) -> End {
    match (limit, own) {
        (Some(limit), Some(own)) if own > limit && matches!(end, End::Passed { .. }) => over,
        (Some(_), None) if matches!(end, End::Passed { .. }) => End::Unclear,
        _ => end,
    }
}

fn how(ended: Ended, job: &Job, output: &Text) -> End {
    let status = match ended {
        Ended::TimedOut => return End::TimedOut,
        // That is what Chaos sends.
        Ended::Stopped => return End::Stopped(Signal::Number(libc::SIGKILL)),
        // As when the system gives it no more, which aborts it.
        Ended::TookTooMuch => return aborted(job),
        // The system does not keep what was the most of that one, so without a change the same could
        // go unseen. It says nothing.
        Ended::OneBelowTookTooMuch => return End::Unclear,
        Ended::ByItself(Ok(status)) => status,
        Ended::ByItself(Err(error)) => {
            let why = format!("Cannot tell how the tests ended: {error}");
            return End::NotDone { why };
        }
    };
    if let Some(number) = std::os::unix::process::ExitStatusExt::signal(&status) {
        // A crash or an abort comes from the program. These are what a user, or a machine that is
        // short of memory, sends.
        let outside = [libc::SIGKILL, libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
        return if outside.contains(&number) {
            End::Stopped(Signal::Number(number))
        } else {
            aborted(job)
        };
    }
    let code = status.code();
    if job.program.harness {
        verdict(code, job.tests, output)
    } else {
        without_harness(code, job)
    }
}

/// It ended by a signal that comes from the program.
fn aborted(job: &Job) -> End {
    if job.program.must_panic {
        End::Unclear
    } else {
        End::Ended { code: None }
    }
}

fn without_harness(code: Option<i32>, job: &Job) -> End {
    let target = &job.program.target;
    let is_there = match job.tests {
        Tests::One(name) => name == target,
        Tests::Several(names) => names.iter().all(|name| name == target),
        Tests::Whole => true,
    };
    match code {
        _ if !is_there => End::NoSuchTest,
        // The code of a panic in `main`. By another one nobody can tell what rustdoc would say.
        Some(101) if job.program.must_panic => End::Passed { tests: 1 },
        Some(code) if job.program.must_panic && code != 0 => End::Unclear,
        Some(0) if !job.program.must_panic => End::Passed { tests: 1 },
        _ => End::Failed {
            names: vec![target.clone()],
        },
    }
}

/// What the harness says at the end.
#[derive(Debug, PartialEq, Eq)]
struct Closing<'a> {
    is_ok: bool,
    passed: usize,
    ignored: usize,
    /// Of all tests that were chosen.
    total: usize,
    /// The ones just above it: those that passed, or when any failed those.
    names: Vec<&'a str>,
}

/// Looks for the last closing line. What comes after it is not of the harness: a program that a
/// test left behind can still print something, and so can a runner such as valgrind.
fn closing(output: &str) -> Option<Closing<'_>> {
    let lines: Vec<&str> = output.lines().collect();
    let at = (lines.iter()).rposition(|line| line.starts_with("test result: "))?;
    let (status, numbers) = lines[at].strip_prefix("test result: ")?.split_once(". ")?;
    let is_ok = match status {
        "ok" => true,
        "FAILED" => false,
        _ => return None,
    };
    let mut numbers = numbers.split("; ");
    let mut number = |what: &str| -> Option<usize> {
        let count = numbers.next()?.strip_suffix(what)?.strip_suffix(' ')?;
        count.parse().ok()
    };
    let (passed, failed) = (number("passed")?, number("failed")?);
    let (ignored, measured) = (number("ignored")?, number("measured")?);
    number("filtered out")?;
    let above = lines[..at].strip_suffix(&[""]).unwrap_or(&[]);
    let mut names: Vec<&str> = (above.iter().rev())
        .map_while(|line| line.strip_prefix("    "))
        .collect();
    let head = if is_ok { "successes:" } else { "failures:" };
    // Only the end of a long output is kept, and it can begin halfway a line.
    let is_cut = output.len() >= KEPT;
    match above.len().checked_sub(names.len() + 1) {
        Some(at) if above[at] == head || (at == 0 && is_cut) => {}
        None if is_cut => {
            names.pop();
        }
        _ => names.clear(),
    }
    names.reverse();
    Some(Closing {
        is_ok,
        passed,
        ignored,
        total: passed + failed + ignored + measured,
        names,
    })
}

/// A program that closes its own stdout and ends with code 0 has no text at its end either. That is
/// taken for an early exit too: only a change can make a test do so, since it passed without one.
fn verdict(code: Option<i32>, tests: Tests, output: &Text) -> End {
    let Text { text, is_whole } = output;
    let output = text.as_str();
    // See the top of this file.
    let can_lack_the_end = !is_whole || output.len() >= KEPT;
    let is_unclear = code == Some(0) && (can_lack_the_end || output.contains(AT_ITS_END));
    let ended = if is_unclear {
        End::Unclear
    } else {
        End::Ended { code }
    };
    let Some(closing) = closing(output) else {
        return ended;
    };
    let asked: Option<BTreeSet<&str>> = match tests {
        Tests::One(name) => Some(BTreeSet::from([name])),
        Tests::Several(names) => Some(names.iter().map(String::as_str).collect()),
        Tests::Whole => None,
    };
    // Otherwise it is the line of another program, which a test has started.
    let is_own = !closing.names.is_empty()
        && (asked.as_ref())
            .is_none_or(|asked| closing.names.iter().all(|name| asked.contains(name)));
    if !closing.is_ok {
        return if is_own && code != Some(0) {
            End::Failed {
                names: closing.names.into_iter().map(String::from).collect(),
            }
        } else {
            ended
        };
    }
    if code != Some(0) || (closing.passed > 0 && !is_own) {
        return ended;
    }
    // Without names above it, something else has to show that the line is of this program.
    if closing.passed == 0 {
        return if closing.ignored > 0 && says_ignored(output, asked.as_ref()) {
            End::Ignored
        } else if closing.total == 0 && output.lines().find(is_beginning) == Some(NOTHING) {
            End::NoSuchTest
        } else {
            ended
        };
    }
    match asked {
        Some(asked) if closing.total < asked.len() => End::NoSuchTest,
        Some(_) if closing.ignored > 0 => End::Ignored,
        Some(asked) if closing.passed != asked.len() => ended,
        _ => End::Passed {
            tests: closing.passed,
        },
    }
}

/// How a harness begins when no test has a name that was asked for.
const NOTHING: &str = "running 0 tests";

fn is_beginning(line: &&str) -> bool {
    let count = line.strip_prefix("running ");
    let count = count.and_then(|rest| rest.strip_suffix(" tests").or(rest.strip_suffix(" test")));
    count.is_some_and(|count| count.parse::<usize>().is_ok())
}

/// Whether the harness has passed over a test, of those in `asked` when there are any.
fn says_ignored(output: &str, asked: Option<&BTreeSet<&str>>) -> bool {
    let mut ignored = ignored_in(output);
    ignored.any(|(name, _)| asked.is_none_or(|asked| asked.contains(name)))
}

/// The tests that the harness says it has passed over, with the reason, which can be empty.
fn ignored_in(output: &str) -> impl Iterator<Item = (&str, &str)> {
    output.lines().filter_map(|line| {
        let (name, rest) = line.strip_prefix("test ")?.split_once(" ... ")?;
        let name = name.strip_suffix(" - should panic").unwrap_or(name);
        let why = rest.strip_prefix("ignored")?;
        Some((name, why.trim_start_matches(',').trim()))
    })
}

#[cfg(test)]
mod tests;
