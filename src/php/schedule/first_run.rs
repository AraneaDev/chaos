//! The runs without a mutant: which tests can be used, which mutants they reach, and who is at
//! fault when something fails in them.

use super::Work;
use super::known::{Tests, Usable};
use super::lane::{Lane, Ran, Source};
use crate::left_out::LeftOutTests;
use crate::mutant::Outcome;
use crate::php::session::{End, JobEnd, TestResult};
use crate::process::Signal;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, STOPPED_BY_SETTING, reason, stopped_note};
use crate::skips::{Skip, Skips};
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How many characters of a message go behind a name.
const MESSAGE: usize = 200;
/// How many deprecations and notices a note names.
const GIVEN: usize = 3;
const RUNNER: &str = "PHPUnit";

/// What the runs without a mutant have shown.
#[derive(Default)]
pub struct Seen {
    /// Those with tests that can be used.
    pub runs: Vec<Usable>,
    /// Tests that failed once and passed when they ran again.
    pub unreliable: BTreeSet<String>,
    /// Tests of `Selection::rest` that fail.
    failing: BTreeSet<String>,
    /// Tests that fail on the original file too.
    pub broken: BTreeSet<String>,
    /// All of these, with what they reach.
    pub left_out: LeftOutTests,
    /// What to say of the first in `broken` when there is no test that can be used.
    pub failure: Option<Failure>,
    /// Why test files cannot be used that end the process, with the name of each.
    pub why_broken: Vec<String>,
    /// What only tests that cannot be used have reached.
    unusably_reached: BTreeSet<u32>,
    /// What such tests have reached, also when others did too. These cannot survive, since a test
    /// that could have noticed them has given no answer.
    pub no_answer: BTreeSet<u32>,
    /// The audited file was loaded.
    pub loaded: bool,
    /// A process could not be measured, so there may be more that was reached.
    lost: bool,
    /// A test of a later ring that was running when its time was up.
    pub still_running: Option<String>,
    pub files_used: usize,
    all_rings_ran: bool,
    /// Test files of `Selection::rest` that were not run, or not completely.
    pub files_not_tried: usize,
    /// One of these took too long, or there was no time for it.
    files_cut_short: bool,
    /// One of these was stopped, with the reason for a mutant that nothing has reached.
    files_stopped: Option<&'static str>,
    /// What to tell when PHPUnit stopped before the end by a setting of the project.
    pub stopped: BTreeSet<String>,
    /// The tests of the rings, and those of other files that reach a mutant.
    pub skips: Skips,
}

impl Seen {
    /// The names of tests that decide nothing.
    pub fn unusable(&self) -> BTreeSet<String> {
        let all = self.unreliable.iter().chain(&self.failing);
        all.chain(&self.broken).cloned().collect()
    }

    /// Whether a mutant that no test has reached is really not reached.
    pub fn knows_all(&self) -> bool {
        self.unknown().is_none()
    }

    /// Something was not run because of the time.
    pub fn is_cut_short(&self) -> bool {
        self.files_cut_short
    }

    fn unknown(&self) -> Option<&'static str> {
        if self.lost {
            Some(reason::LOST_PROCESS)
        } else if !self.all_rings_ran || self.files_cut_short {
            Some(reason::RINGS_LEFT_OUT)
        } else {
            self.files_stopped
        }
    }

    /// The outcome of a mutant that no test that can be used has reached.
    pub fn unreached(&self, mutant: u32) -> Outcome {
        let reason = if self.unusably_reached.contains(&mutant) {
            Some(reason::UNRELIABLE)
        } else {
            self.unknown()
        };
        reason.map_or(Outcome::NotReached, |reason| Outcome::NotMeasured {
            reason,
        })
    }

    /// What tests that can be used have reached.
    fn reached(&self) -> BTreeSet<u32> {
        let unusable = self.unusable();
        let is_usable = |test: &&TestResult| test.passed && !unusable.contains(name_of(test));
        let ends = self.runs.iter().map(|run| &run.end);
        let reached = ends.flat_map(|end| {
            let tests = end.tests.iter().filter(is_usable);
            tests.flat_map(|test| &test.reached).chain(&end.loading)
        });
        reached.copied().collect()
    }

    /// Takes a run over. What does not pass in it cannot be used.
    fn take(&mut self, work: &Work<'_>, files: &[PathBuf], end: JobEnd) -> Result<(), Failure> {
        self.note(work, &end)?;
        let unusable = self.unusable();
        let is_usable = |test: &&TestResult| test.passed && !unusable.contains(name_of(test));
        let (usable, not) = (end.tests.iter()).partition::<Vec<_>, _>(is_usable);
        let not: Vec<_> = not.into_iter().filter(|test| !test.blocked).collect();
        let reached = not.iter().flat_map(|test| &test.reached);
        self.unusably_reached.extend(reached.clone());
        self.no_answer.extend(reached);
        for test in &not {
            let reached = test.reached.iter().chain(&end.loading).copied();
            // One of a file that does not load the audited file may never get to it.
            let is_near = reached.clone().next().is_some() || self.broken.contains(name_of(test));
            let is_unfinished = !test.passed && is_near;
            self.left_out.add(name_of(test), reached, is_unfinished);
        }
        if !not.is_empty() {
            // Any test can notice these.
            self.no_answer.extend(&end.loading);
        }
        let usable = !usable.is_empty();
        if usable {
            let is_whole = end.end == (End::Finished { code: 0 })
                && !end.has_failed()
                && !end.stopped_early
                && end.tests.iter().all(|test| is_usable(&test));
            let always_fails = |test: &&TestResult| {
                !test.passed && (test.blocked || self.broken.contains(name_of(test)))
            };
            let is_same_again = |test: &TestResult| is_usable(&test) || always_fails(&test);
            self.runs.push(Usable {
                files: files.to_vec(),
                is_whole,
                is_repeatable: is_whole
                    || !self.broken.is_empty()
                        && matches!(end.end, End::Finished { .. })
                        && !end.stopped_early
                        && end.tests.iter().all(is_same_again),
                end,
            });
        } else {
            self.unusably_reached.extend(end.reached());
        }
        Ok(())
    }

    /// Notes which of these tests were skipped.
    fn note_skips<'a>(&mut self, tests: impl Iterator<Item = &'a TestResult>) {
        for test in tests {
            self.skips.add(test.id.clone(), skip_of(test));
        }
    }

    /// The same for a run of a ring, with the classes that skipped themselves.
    fn note_skips_of_ring(&mut self, end: &JobEnd) {
        self.note_skips(end.tests.iter());
        for class in &end.skipped_classes {
            self.skips.add_group(class.clone());
        }
    }

    /// What a run says about the audited file and not about a test.
    fn note(&mut self, work: &Work<'_>, end: &JobEnd) -> Result<(), Failure> {
        let file = &work.ctx.project.file;
        // Whatever else was loaded: a test that uses this one cannot notice a mutant.
        if end.outside.iter().flatten().any(|path| path == file) {
            return Err(Failure::OtherCopyLoaded { path: file.clone() });
        }
        self.loaded |= end.tokens.iter().any(|token| token == work.ctx.token);
        self.lost |= end.lost_process;
        if end.stopped_early {
            self.stopped.extend(stopped_by_setting(end));
        }
        Ok(())
    }
}

/// Runs ring after ring while there are mutants in `wanted` that nothing has reached, for at most
/// half of the time.
pub async fn first_run(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    wanted: &BTreeSet<u32>,
    notes: &mut Vec<String>,
) -> Result<Seen, Failure> {
    let mut seen = Seen::default();
    let until = Instant::now() + work.bounds.left().min(work.ctx.settings.time_limit) / 2;
    let is_late = || Instant::now() >= until;
    let mut before: Vec<PathBuf> = Vec::new();
    let mut has_test = false;
    let mut no_test = None;
    for (number, ring) in work.ctx.selection.rings.iter().enumerate() {
        if wanted.is_subset(&seen.reached()) || (number > 0 && is_late()) {
            return Ok(seen);
        }
        let mut ring = ring.clone();
        let mut run = run(lane, &ring, Source::Changed(None), until, notes).await?;
        while run.has_died() && !is_late() {
            let broken = find_broken(lane, &ring, until, notes).await?;
            if broken.is_empty() {
                break;
            }
            for broken in broken {
                ring.retain(|other| *other != broken.file);
                leave_out_broken(work, lane, &mut seen, &broken, until).await?;
            }
            if ring.is_empty() {
                break;
            }
            run = self::run(lane, &ring, Source::Changed(None), until, notes).await?;
        }
        if ring.is_empty() {
            continue;
        }
        let mut files = ring.clone();
        // The next ring can have one.
        if run.end.is_empty {
            no_test = no_test.or(Some(run.end.output.clone()));
        }
        if number > 0 && run.end.end != End::TimedOut && !failing(&run.end).is_empty() && !is_late()
        {
            // These can need a test of an earlier ring.
            files = [before.as_slice(), &ring].concat();
            run = self::run(lane, &files, Source::Changed(None), until, notes).await?;
        }
        if run.end.end == End::TimedOut {
            if number == 0 {
                return Err(Failure::TooSlowFor { runner: RUNNER });
            }
            let running = run.end.unfinished.as_ref();
            seen.still_running = running.and_then(|test| test.id.clone());
            let of_running = keep_finished(&mut run.end);
            if let Some(running) = &seen.still_running {
                let reached = of_running.iter().copied();
                seen.left_out.add(running, reached, false);
            }
            seen.no_answer.extend(of_running);
            lane.know(&run.end);
            seen.note_skips_of_ring(&run.end);
            seen.take(work, &files, run.end)?;
            return Ok(seen);
        }
        let mut end = run.end.clone();
        if !failing(&end).is_empty() {
            end = settle(lane, &mut seen, &files, run, until, notes).await?;
        }
        has_test |= !end.tests.is_empty();
        lane.know(&end);
        seen.note_skips_of_ring(&end);
        seen.take(work, &files, end)?;
        seen.files_used += ring.len();
        before.extend(ring.iter().cloned());
    }
    if let Some(output) = no_test.filter(|_| !has_test && seen.failure.is_none()) {
        let text = format!("PHPUnit has run no test:\n{output}");
        return Err(Failure::Runner { text });
    }
    seen.all_rings_ran = true;
    Ok(seen)
}

impl Ran {
    /// Whether the process ended before PHPUnit was done, and not by a signal: a test file cannot be
    /// loaded, or a test ends the process.
    fn has_died(&self) -> bool {
        matches!(self.end.end, End::Died { .. }) && self.stopped_by.is_none()
    }
}

/// When this many test files cannot be run and no other can, the project itself does not work.
const MOST_BROKEN: usize = 20;

/// A test file that ends the process.
struct Broken {
    file: PathBuf,
    why: String,
    output: String,
}

/// The test files that cannot be run on the file of the project either, alone, with the reason of
/// each. None when the first `MOST_BROKEN` are all like that.
async fn find_broken(
    lane: &mut Lane<'_>,
    files: &[PathBuf],
    until: Instant,
    notes: &mut Vec<String>,
) -> Result<Vec<Broken>, Failure> {
    let (mut broken, mut works) = (Vec::new(), false);
    let mut groups = VecDeque::from([files.to_vec()]);
    while let Some(group) = groups.pop_front() {
        let is_hopeless = !works && broken.len() == MOST_BROKEN;
        if is_hopeless || Instant::now() >= until {
            return Ok(Vec::new());
        }
        let ran = run(lane, &group, Source::Original, until, notes).await?;
        if !ran.has_died() {
            works = true;
        } else if let [file] = &group[..] {
            broken.push(Broken {
                file: file.clone(),
                why: why_died(&ran.end),
                output: ran.end.output.trim().to_string(),
            });
        } else {
            let (one, other) = group.split_at(group.len() / 2);
            groups.push_front(other.to_vec());
            groups.push_front(one.to_vec());
        }
    }
    Ok(broken)
}

/// Nothing for a run without enough time or memory, when that is no reason to stop.
fn without_time<T>(ran: Result<T, Failure>) -> Result<Option<T>, Failure> {
    match ran {
        Ok(ran) => Ok(Some(ran)),
        Err(Failure::TooSlowFor { .. } | Failure::NotEnoughMemory { .. }) => Ok(None),
        Err(failure) => Err(failure),
    }
}

/// What PHPUnit says about a run that ended too early.
fn why_died(end: &JobEnd) -> String {
    let lines = || end.output.lines().map(str::trim);
    // This is how it tells of an error that it does not catch itself.
    let said = lines().find_map(|line| line.strip_prefix("Message:"));
    let is_banner = |line: &&str| !line.starts_with(RUNNER) && !line.is_empty();
    let said = said
        .or_else(|| lines().find(is_banner))
        .and_then(first_line);
    let status = || match &end.end {
        End::Died { status } => status.clone(),
        _ => String::new(),
    };
    let why = said.unwrap_or_else(status);
    let running = end.unfinished.as_ref().and_then(|test| test.id.as_ref());
    match running {
        Some(test) => format!("ends the process in {test}: {why}"),
        None => why,
    }
}

/// Leaves a test file out that ends the process. What it gets to until then is known.
async fn leave_out_broken(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    broken: &Broken,
    until: Instant,
) -> Result<(), Failure> {
    let Broken { file, why, output } = broken;
    let files = [file.clone()];
    let ran = run(lane, &files, Source::Changed(None), until, &mut Vec::new()).await;
    let end = without_time(ran)?.map(|ran| ran.end);
    if let Some(end) = &end {
        seen.note(work, end)?;
    }
    let name = file.strip_prefix(&work.ctx.project.root).unwrap_or(file);
    let name = name.to_string_lossy().into_owned();
    seen.failure.get_or_insert_with(|| Failure::Runner {
        text: format!("{RUNNER} cannot run the tests:\n{name}: {why}\n{output}"),
    });
    let running = end.iter().flat_map(|end| &end.unfinished);
    let reached: BTreeSet<u32> = (running.flat_map(|test| test.reached.iter().copied()))
        .chain(end.iter().flat_map(JobEnd::reached))
        .collect();
    seen.unusably_reached.extend(&reached);
    seen.no_answer.extend(&reached);
    seen.left_out.add(&name, reached, true);
    seen.why_broken.push(format!("{name} ({why})"));
    seen.broken.insert(name);
    Ok(())
}

/// What to tell of a run that PHPUnit has stopped, when a setting of the project did that.
fn stopped_by_setting(end: &JobEnd) -> Option<String> {
    let last = &end.tests.last()?.id;
    let settings: Vec<String> = end.stopped_by.iter().map(|s| format!("`{s}`")).collect();
    let settings = (!settings.is_empty()).then(|| settings.join(" or "))?;
    Some(format!(
        "{STOPPED_BY_SETTING} {last} because of {settings}, so the tests after it did not run."
    ))
}

/// Leaves out the tests of the class that did not come to its end. Gives what they reached.
fn keep_finished(end: &mut JobEnd) -> BTreeSet<u32> {
    let class = |id: &str| id.rsplit_once("::").map(|(class, _)| class.to_string());
    let running = end.unfinished.as_ref().and_then(|test| test.id.as_ref());
    let running = running.and_then(|id| class(id.split('#').next()?));
    let mut reached: BTreeSet<u32> = (end.unfinished.iter())
        .flat_map(|test| test.reached.iter().copied())
        .chain(end.loading.iter().copied())
        .collect();
    end.tests.retain(|test| {
        let own = test.method.as_deref().and_then(class);
        let is_kept = test.passed && (own.is_none() || own != running);
        if !is_kept {
            reached.extend(&test.reached);
        }
        is_kept
    });
    reached
}

/// Runs these files without a mutant, up to `until`. What the project always has of deprecations
/// and notices does not count, with a note.
async fn run(
    lane: &mut Lane<'_>,
    files: &[PathBuf],
    source: Source,
    until: Instant,
    notes: &mut Vec<String>,
) -> Result<Ran, Failure> {
    let limit = until.saturating_duration_since(Instant::now());
    let limit = limit.max(Duration::from_millis(1));
    let (mut ran, signal) = match lane.run_all(&Tests::all_in(files), source, limit).await {
        Ok(ran) => ran,
        Err(Halt::Deadline) => return Err(Failure::TooSlowFor { runner: RUNNER }),
        Err(Halt::Memory) => return Err(Failure::NotEnoughMemory { running: None }),
        Err(Halt::Failed(failure)) => return Err(failure),
    };
    if ran.end.is_empty {
        ran.end.end = End::Finished { code: 0 };
    }
    if let End::Failed { reason } = ran.end.end {
        return Err(Failure::Runner { text: reason });
    }
    let mut add = |note: String| {
        if !notes.contains(&note) {
            notes.push(note);
        }
    };
    if let Some(signal) = signal {
        add(stopped_note(signal));
    }
    let given: Vec<String> = ran.end.gives().into_iter().map(String::from).collect();
    if !given.is_empty() {
        ran.end.accept_own();
        let more = given.len().saturating_sub(GIVEN);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        let named = given[..given.len().min(GIVEN)].join(", ");
        add(format!(
            "The settings of PHPUnit do not accept these, which are there without any change to \
             the code, so they are not counted: {named}{more}."
        ));
    }
    Ok(ran)
}

/// What does not pass, each with what PHPUnit says about it.
fn failing(end: &JobEnd) -> Vec<(String, String)> {
    let failed = end.tests.iter().filter(|test| !test.passed);
    let (blocked, failed): (Vec<_>, Vec<_>) = failed.partition(|test| test.blocked);
    let named = |tests: Vec<&TestResult>| -> Vec<(String, String)> {
        let named = tests.iter();
        named
            .map(|test| (test.id.clone(), test.message.clone()))
            .collect()
    };
    let mut all = named(failed);
    let problems = end.problems.iter();
    all.extend(problems.map(|p| (p.place.clone(), p.message.clone())));
    if all.is_empty() {
        all = named(blocked);
    }
    if all.is_empty() && end.end != (End::Finished { code: 0 }) {
        let running = end.unfinished.as_ref().and_then(|test| test.id.clone());
        let place = running.unwrap_or_else(|| RUNNER.to_string());
        all.push((place, end.output.trim().to_string()));
    }
    all
}

fn first_line(message: &str) -> Option<String> {
    let line = message.lines().map(str::trim).find(|line| !line.is_empty());
    line.map(|line| line.chars().take(MESSAGE).collect())
}

/// Each name once, with the first line of what PHPUnit says about it.
fn described(failing: &[(String, String)]) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for (name, message) in failing {
        let text =
            first_line(message).map_or_else(|| name.clone(), |line| format!("{name} ({line})"));
        if !all.contains(&text) {
            all.push(text);
        }
    }
    all
}

/// Something does not pass. When tests do not on the file of the project either, they are left out.
/// That is the error when PHPUnit cannot run the tests there. When others still do not pass on the
/// changed file, Chaos is at fault. Else those cannot be used either, and this gives the last run.
async fn settle(
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    files: &[PathBuf],
    first: Ran,
    until: Instant,
    notes: &mut Vec<String>,
) -> Result<JobEnd, Failure> {
    let too_slow = Failure::TooSlowFor { runner: RUNNER };
    let suspects = failing(&first.end);
    let original = run(lane, files, Source::Original, until, notes).await?;
    if original.end.end == End::TimedOut {
        return Err(too_slow);
    }
    let own = failing(&original.end);
    let is_own = |name: &String| own.iter().any(|(own, _)| own == name);
    if !own.is_empty() {
        if original.end.tests.is_empty() {
            let mut text = format!("{RUNNER} cannot run the tests:");
            for (place, message) in &own {
                text.push_str(&format!("\n{place}: {message}"));
            }
            if original.stopped_by.is_some() {
                text.push_str("\nThis often means the machine was short of memory.");
            }
            return Err(Failure::Runner { text });
        }
        let said = own.iter().map(|(_, message)| message.as_str());
        let said: Vec<&str> = said.chain([original.end.output.as_str()]).collect();
        let failure = Failure::TestsFail {
            names: described(&own),
            output: said.join("\n"),
        };
        // Without its end nobody knows what the other tests do.
        let has_ended = matches!(original.end.end, End::Finished { .. });
        if !has_ended {
            return Err(failure);
        }
        seen.failure.get_or_insert(failure);
    }
    let again = run(lane, files, Source::Changed(None), until, notes).await?;
    if again.end.end == End::TimedOut {
        return Err(too_slow);
    }
    let still = failing(&again.end);
    let is_suspect = |(name, _): &&(String, String)| suspects.iter().any(|(s, _)| s == name);
    let broken = still.iter().filter(is_suspect);
    let broken: Vec<_> = broken.filter(|(name, _)| !is_own(name)).cloned().collect();
    let has_ended = matches!(again.end.end, End::Finished { .. });
    let is_chance = has_ended
        && again.stopped_by.is_none()
        && is_chance(lane, files, &broken, until, notes).await?;
    if !is_chance {
        return Err(match again.stopped_by {
            Some(signal) => Failure::Stopped {
                signal,
                test: broken.first().map(|(name, _)| name.clone()),
            },
            None => Failure::BrokenBySwitches {
                names: described(if broken.is_empty() { &still } else { &broken }),
            },
        });
    }
    // A class or a data provider that failed takes all its tests along.
    for (name, _) in suspects.iter().chain(&still).chain(&own) {
        let tests = again.end.tests.iter().filter(|test| {
            let method = name_of(test);
            let class = method.rsplit_once("::").map(|(class, _)| class);
            test.id == *name || method == name || class == Some(name)
        });
        let mut names: BTreeSet<String> = tests.map(|test| name_of(test).clone()).collect();
        if !is_own(name) || !suspects.iter().any(|(suspect, _)| suspect == name) {
            seen.unreliable.extend(names);
            continue;
        }
        if names.is_empty() {
            names.insert(name.clone());
        }
        for name in &names {
            seen.left_out.add(name, [], true);
        }
        seen.broken.extend(names);
    }
    seen.unreliable.retain(|name| !seen.broken.contains(name));
    let is_out = |test: &&TestResult| {
        let name = name_of(test);
        seen.unreliable.contains(name) || seen.broken.contains(name)
    };
    let not_used = first.end.tests.iter().filter(is_out);
    for test in not_used.clone() {
        let reached = test.reached.iter().copied();
        seen.left_out.add(name_of(test), reached, false);
    }
    if let Some((test, id)) = (first.end.unfinished.iter()).find_map(|t| Some((t, t.id.as_ref()?)))
    {
        seen.left_out.add(id, test.reached.iter().copied(), false);
    }
    let running = first.end.unfinished.iter().flat_map(|test| &test.reached);
    let by_them: BTreeSet<u32> = (not_used.flat_map(|test| &test.reached))
        .chain(running)
        .copied()
        .collect();
    seen.no_answer.extend(by_them);
    let by_first = first.end.reached();
    seen.unusably_reached.extend(by_first);
    Ok(again.end)
}

/// How often to look once more whether it is the copy that makes a test fail, or chance.
const LOOKS: usize = 2;

/// Whether none of `broken`, which fail on the changed file and not on that of the project, keeps
/// doing so.
async fn is_chance(
    lane: &mut Lane<'_>,
    files: &[PathBuf],
    broken: &[(String, String)],
    until: Instant,
    notes: &mut Vec<String>,
) -> Result<bool, Failure> {
    let mut left: BTreeSet<&String> = broken.iter().map(|(name, _)| name).collect();
    for _ in 0..LOOKS {
        if left.is_empty() {
            break;
        }
        let original = run(lane, files, Source::Original, until, notes).await?;
        let changed = run(lane, files, Source::Changed(None), until, notes).await?;
        let has_ended = |ran: &Ran| matches!(ran.end.end, End::Finished { .. });
        if !has_ended(&original) || !has_ended(&changed) {
            return Ok(false);
        }
        let (own, still) = (failing(&original.end), failing(&changed.end));
        let is_in = |all: &[(String, String)], name: &String| all.iter().any(|(n, _)| n == name);
        left.retain(|name| is_in(&still, name) && !is_in(&own, name));
    }
    Ok(left.is_empty())
}

/// Uses the time that is left on the test files that do not seem to load the audited file, for the
/// mutants that nothing has reached. Nothing that goes wrong here is an error.
pub async fn try_rest(
    work: &Work<'_>,
    lane: &mut Lane<'_>,
    seen: &mut Seen,
    mut unreached: BTreeSet<u32>,
) -> Result<(), Failure> {
    let mut groups: VecDeque<Vec<PathBuf>> = VecDeque::new();
    if !work.ctx.selection.rest.is_empty() {
        groups.push_back(work.ctx.selection.rest.clone());
    }
    while let Some(files) = groups.pop_front() {
        if unreached.is_empty() || work.bounds.left().is_zero() {
            seen.files_cut_short |= !unreached.is_empty();
            seen.files_not_tried += files.len();
            continue;
        }
        // Half of the time, so that one that hangs leaves some for the others.
        let limit = work.bounds.left() / 2;
        let tests = Tests::all_in(&files);
        let ran = lane
            .run_all(&tests, Source::Changed(None), limit)
            .await
            .map(|(ran, _)| ran);
        let mut reached = BTreeSet::new();
        let why_not = match ran {
            Ok(Ran {
                mut end,
                stopped_by: None,
            }) if matches!(end.end, End::Finished { .. }) => {
                end.accept_own();
                lane.know(&end);
                unreached = take_rest(work, seen, &files, end, unreached)?;
                continue;
            }
            Err(Halt::Failed(failure)) => return Err(failure),
            Err(Halt::Deadline) => WhyNot::Slow,
            Err(Halt::Memory) => WhyNot::Stopped(reason::OTHERS_NO_MEMORY),
            Ok(ran) => {
                seen.note(work, &ran.end)?;
                reached = ran.end.reached();
                seen.unusably_reached.extend(&reached);
                WhyNot::of(&ran.end, ran.stopped_by)
            }
        };
        // Nobody knows which file it is, so look for it in each half.
        if files.len() > 1 {
            let (one, other) = files.split_at(files.len() / 2);
            groups.push_front(other.to_vec());
            groups.push_front(one.to_vec());
            continue;
        }
        if matches!(why_not, WhyNot::Fails) {
            let until = Instant::now() + limit;
            let notes = &mut Vec::new();
            let found = find_broken(lane, &files, until, notes).await;
            let found = without_time(found)?.and_then(|mut found| found.pop());
            if let Some(broken) = found {
                leave_out_broken(work, lane, seen, &broken, until).await?;
                continue;
            }
        }
        seen.files_not_tried += 1;
        if let Some(file) = files.first().filter(|_| !reached.is_empty()) {
            let name = file.strip_prefix(&work.ctx.project.root).unwrap_or(file);
            let reached = reached.iter().copied();
            (seen.left_out).add(&name.to_string_lossy(), reached, true);
        }
        seen.no_answer.append(&mut reached);
        match why_not {
            WhyNot::Slow => seen.files_cut_short = true,
            WhyNot::Stopped(reason) => seen.files_stopped = Some(reason),
            WhyNot::Fails => {}
        }
    }
    Ok(())
}

/// As a person calls it: every data set of a method has the same name.
fn name_of(test: &TestResult) -> &String {
    test.method.as_ref().unwrap_or(&test.id)
}

/// PHPUnit calls a test incomplete that is not written yet, so that one is the same everywhere.
fn skip_of(test: &TestResult) -> Option<Skip> {
    test.skipped.then(|| Skip {
        why: test.why.clone(),
        always: test.issues.iter().any(|issue| issue == "incomplete"),
    })
}

/// Why a file gave nothing to use.
enum WhyNot {
    Fails,
    Slow,
    Stopped(&'static str),
}

impl WhyNot {
    fn of(end: &JobEnd, signal: Option<Signal>) -> WhyNot {
        match signal {
            Some(signal) => WhyNot::Stopped(reason::others_stopped(signal)),
            None if end.end == End::TimedOut => WhyNot::Slow,
            None => WhyNot::Fails,
        }
    }
}

/// Takes over what can be used of a run of files that do not seem to load the audited file. Gives
/// the mutants that are still not reached.
fn take_rest(
    work: &Work<'_>,
    seen: &mut Seen,
    files: &[PathBuf],
    end: JobEnd,
    unreached: BTreeSet<u32>,
) -> Result<BTreeSet<u32>, Failure> {
    let not_used = end.tests.iter().filter(|test| !test.passed || test.blocked);
    let mut bad: BTreeSet<&PathBuf> = not_used.clone().map(|test| &test.file).collect();
    if !end.problems.is_empty() {
        let has_tests = |file: &PathBuf| end.tests.iter().any(|test| test.file == *file);
        bad.extend(files.iter().filter(|file| !has_tests(file)));
    }
    seen.files_not_tried += bad.len();
    let names = not_used.map(|test| name_of(test).clone());
    seen.failing.extend(names);
    let reaching = end.tests.iter().filter(|test| !test.reached.is_empty());
    let reaching: BTreeSet<&PathBuf> = reaching.map(|test| &test.file).collect();
    seen.note_skips((end.tests.iter()).filter(|test| reaching.contains(&test.file)));
    let is_of_other =
        |test: &&TestResult| !reaching.contains(&test.file) && !bad.contains(&test.file);
    for test in end.tests.iter().filter(is_of_other) {
        seen.skips.add_other(test.id.clone(), skip_of(test));
    }
    for class in &end.skipped_classes {
        seen.skips.add_other_group(class.clone());
    }
    seen.take(work, files, end)?;
    let reached = seen.reached();
    Ok(unreached.difference(&reached).copied().collect())
}
