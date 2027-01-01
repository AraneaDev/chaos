//! Every test once without a change, each in a process of its own: which changes it reaches, how
//! long it takes and how much memory. And what is the matter with those that do not pass.

use super::lane::{Lane, Said};
use super::{Work, too_slow};
use crate::left_out::LeftOutTests;
use crate::process::Signal;
use crate::rust::cargo::Program;
use crate::rust::session::{End, JobEnd, Tests, memory_for};
use crate::schedule::bounds::Halt;
use crate::schedule::queue::drain;
use crate::schedule::{Failure, reason};
use crate::skips::{Skip, Skips};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Instant;

const TESTS_CLASH: &str = "the tests fail or take too long when they run side by side";
pub const TESTS_WRITE: &str =
    "the tests change files in the project, so the copy is put back before each of them";
pub const TESTS_WRITE_BESIDE: &str = "the tests change files in `CARGO_TARGET_TMPDIR`, so that folder is put back before each of them";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test {
    /// Its place in `Work::programs`.
    pub program: usize,
    /// As the program lists it.
    pub name: String,
    /// The same for people, with the program when another one has a test with this name.
    pub shown: String,
}

/// What a test that passes alone did in the first run.
#[derive(Debug, Clone)]
pub struct Known {
    pub millis: u64,
    /// How much memory it may take, with a change and without one.
    pub memory: u64,
    pub reached: BTreeSet<u32>,
}

/// Why a test decides nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// It fails alone, on the file of the project too, and passes with its whole program.
    NeedsOthers,
    /// It fails on the changed file and passes on that of the project.
    SeesSwitches,
    /// It failed and passed, and nothing explains that, or nobody can tell how it ends.
    Unsteady,
    /// It fails on the file of the project, also with its whole program.
    Fails,
}

#[derive(Default)]
pub struct Seen {
    /// Without the ignored ones.
    pub tests: Vec<Test>,
    /// By place in `tests`.
    pub known: BTreeMap<usize, Known>,
    /// With what each was seen to reach before it failed.
    pub left_out: BTreeMap<usize, (LeftOut, BTreeSet<u32>)>,
    /// What to say when no other test works than these, so without a doc test that does.
    pub failure: Option<Failure>,
    /// The tests that got no turn, or had no time to end.
    pub not_run: BTreeSet<usize>,
    /// The one that was still running when the time for this was up.
    pub still_running: Option<usize>,
    /// Those of `left_out` that can have ended before they reached all that they do.
    pub unfinished: BTreeSet<usize>,
    /// Why there can be only one lane, when the tests are the reason.
    pub one_lane: Option<&'static str>,
    pub skips: Skips,
}

impl Seen {
    /// The tests that decide about a change, the quickest first.
    pub fn reaching(&self, id: u32) -> Vec<usize> {
        let known = self.known.iter();
        let mut tests: Vec<(u64, usize)> = known
            .filter(|(_, known)| known.reached.contains(&id))
            .map(|(&test, known)| (known.millis, test))
            .collect();
        tests.sort_unstable();
        tests.into_iter().map(|(_, test)| test).collect()
    }

    pub fn reached(&self) -> BTreeSet<u32> {
        let all = self.known.values().flat_map(|known| &known.reached);
        all.copied().collect()
    }

    /// Whether a test reached it that decides nothing.
    pub fn is_reached_by_left_out(&self, id: u32) -> bool {
        let mut left_out = self.left_out.values();
        left_out.any(|(_, reached)| reached.contains(&id))
    }

    /// Those of `ids` that no other test reached.
    pub fn only_left_out(&self, ids: impl Iterator<Item = u32>) -> Vec<u32> {
        let reached = self.reached();
        let is_only = |id: &u32| !reached.contains(id) && self.is_reached_by_left_out(*id);
        ids.filter(is_only).collect()
    }

    /// Why nothing is known of a change that no test reached, `None` when no test does.
    pub fn why_unreached(&self, id: u32) -> Option<&'static str> {
        if self.is_reached_by_left_out(id) {
            Some(reason::UNRELIABLE)
        } else if !self.not_run.is_empty() {
            Some(reason::RINGS_LEFT_OUT)
        } else if !self.unfinished.is_empty() {
            Some(reason::UNFINISHED)
        } else {
            None
        }
    }

    /// The tests that were left out, for the outcomes.
    pub fn left_out_tests(&self) -> LeftOutTests {
        let mut all = LeftOutTests::default();
        for (test, (_, reached)) in &self.left_out {
            let is_unfinished = self.unfinished.contains(test);
            let reached = reached.iter().copied();
            all.add(&self.tests[*test].shown, reached, is_unfinished);
        }
        all
    }

    /// How many tests the program with the most of them has, without the ignored ones.
    pub fn most_in_a_program(&self) -> usize {
        let run = self.known.keys().chain(self.left_out.keys());
        let run = run.chain(&self.not_run).copied().collect();
        let all = by_program(&self.tests, run);
        all.iter().map(Vec::len).max().unwrap_or(0)
    }

    pub fn names(&self, tests: impl Iterator<Item = usize>) -> Vec<String> {
        tests.map(|test| self.tests[test].shown.clone()).collect()
    }
}

/// Lists all tests. A name that more programs have gets the name of its program too.
pub async fn list(work: &Work<'_>, lane: &Lane<'_>) -> Result<Vec<Test>, Failure> {
    let programs = work.programs();
    let mut tests = Vec::new();
    for (program, of) in programs.iter().enumerate() {
        for name in lane.list(of).await? {
            let shown = name.clone();
            tests.push(Test {
                program,
                name,
                shown,
            });
        }
    }
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for test in &tests {
        *count.entry(test.name.clone()).or_default() += 1;
    }
    for test in tests.iter_mut().filter(|test| count[&test.name] > 1) {
        test.shown = format!("{} ({})", test.name, programs[test.program].target);
    }
    Ok(tests)
}

/// How one run of all tests, or of some, went.
#[derive(Default)]
pub struct Pass {
    pub passed: BTreeMap<usize, JobEnd>,
    /// Those that did not, with the signal that stopped them when that is why.
    pub failed: BTreeMap<usize, (JobEnd, Option<Signal>)>,
    /// With the reason that `#[ignore]` gives.
    pub ignored: BTreeMap<usize, String>,
    pub not_run: BTreeSet<usize>,
    pub still_running: Option<usize>,
    /// They were stopped for the memory of the machine.
    pub short: Vec<usize>,
}

/// Runs all tests, several at once, for at most half of the time that is left.
pub async fn first_run<'a>(
    work: &'a Work<'a>,
    lanes: &mut [Lane<'a>],
    tests: Vec<Test>,
    notes: &mut Vec<String>,
) -> Result<Seen, Failure> {
    let until = Instant::now() + work.bounds.left() / 2;
    let all: Vec<usize> = (0..tests.len()).collect();
    let mut one_lane = None;
    let mut pass = run_all(work, lanes, &tests, all.clone(), until).await?;
    if let Some(why) = work.has_changed().await? {
        // What one leaves behind can keep the next from reaching something.
        work.put_back_from_now_on().await?;
        one_lane = Some(why);
    } else if lanes.len() > 1 && !pass.failed.is_empty() {
        let failed: Vec<usize> = pass.failed.keys().copied().collect();
        let alone = run_all(work, &mut lanes[..1], &tests, failed, until).await?;
        if !alone.passed.is_empty() {
            one_lane = Some(TESTS_CLASH);
        }
        pass.failed.extend(alone.failed);
    }
    if one_lane.is_some() {
        pass = run_all(work, &mut lanes[..1], &tests, all, until).await?;
    }
    if pass.passed.is_empty() && pass.failed.is_empty() && !pass.not_run.is_empty() {
        let running = pass.still_running.map(|test| tests[test].shown.clone());
        return Err(Failure::TooSlow {
            running: Some(running.unwrap_or_else(|| "the first test".to_string())),
            finished: 0,
            total: tests.len(),
        });
    }
    let mut skips = Skips::default();
    for &test in pass.passed.keys().chain(pass.failed.keys()) {
        skips.add(tests[test].shown.clone(), None);
    }
    for (test, why) in pass.ignored {
        // The same on every machine, unless `cfg_attr` puts it there, which nothing here tells.
        skips.add(tests[test].shown.clone(), Some(Skip { why, always: true }));
    }
    let mut seen = Seen {
        skips,
        known: known(work, pass.passed),
        not_run: pass.not_run,
        still_running: pass.still_running,
        one_lane,
        ..Seen::default()
    };
    if !pass.failed.is_empty() {
        settle(work, &mut lanes[0], &tests, &mut seen, pass.failed, notes).await?;
    }
    seen.tests = tests;
    Ok(seen)
}

pub fn known(work: &Work<'_>, passed: BTreeMap<usize, JobEnd>) -> BTreeMap<usize, Known> {
    let limit = work.ctx.settings.memory_limit_mb;
    let known = passed.into_iter().map(|(test, end)| {
        let known = Known {
            millis: u64::try_from(end.took.as_millis()).unwrap_or(u64::MAX),
            memory: memory_for(end.peak, end.writable, limit),
            reached: end.reached,
        };
        (test, known)
    });
    known.collect()
}

/// These tests, in parts of one program each. Only such tests run side by side: `cargo test` runs one
/// program after the other too.
pub fn by_program(tests: &[Test], which: Vec<usize>) -> Vec<Vec<usize>> {
    let mut parts: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for test in which {
        parts.entry(tests[test].program).or_default().push(test);
    }
    parts.into_values().collect()
}

pub async fn run_all<'a>(
    work: &'a Work<'a>,
    lanes: &mut [Lane<'a>],
    tests: &[Test],
    which: Vec<usize>,
    until: Instant,
) -> Result<Pass, Failure> {
    let pass = Mutex::new(Pass::default());
    let count = lanes.len();
    let stays = |number: usize| number == 0 || number + work.bounds.watch.too_many() < count;
    for which in by_program(tests, which) {
        drain(lanes, which, stays, |lane, test: usize| {
            let pass = &pass;
            async move {
                run_into(lane, tests, test, until, pass).await?;
                Ok::<_, Failure>(lane)
            }
        })
        .await?;
    }
    // With nothing beside them.
    let short = std::mem::take(&mut pass.lock().unwrap().short);
    for test in short {
        run_into(&mut lanes[0], tests, test, until, &pass).await?;
        if !pass.lock().unwrap().short.is_empty() {
            let running = Some(tests[test].shown.clone());
            return Err(Failure::NotEnoughMemory { running });
        }
    }
    Ok(pass.into_inner().unwrap())
}

async fn run_into(
    lane: &mut Lane<'_>,
    tests: &[Test],
    test: usize,
    until: Instant,
    pass: &Mutex<Pass>,
) -> Result<(), Failure> {
    let limit = until.saturating_duration_since(Instant::now());
    if limit.is_zero() {
        pass.lock().unwrap().not_run.insert(test);
        return Ok(());
    }
    let ran = lane.run_one(&tests[test], None, None, limit).await;
    let mut pass = pass.lock().unwrap();
    let ran = match ran {
        Ok(ran) => ran,
        Err(Halt::Failed(failure)) => return Err(failure),
        Err(Halt::Memory) => {
            pass.short.push(test);
            return Ok(());
        }
        Err(Halt::Deadline) => {
            pass.not_run.insert(test);
            return Ok(());
        }
    };
    if let End::NotDone { why } = &ran.end.end
        && !ran.end.other_build
    {
        // Without a change that is no matter of the tests.
        return Err(Failure::Runner { text: why.clone() });
    }
    match ran.said() {
        Said::Passes => {
            pass.passed.insert(test, ran.end);
        }
        Said::Ignored => {
            let why = ran.end.why_ignored(&tests[test].name).to_string();
            pass.ignored.insert(test, why);
        }
        Said::Hangs => {
            pass.not_run.insert(test);
            pass.still_running.get_or_insert(test);
        }
        Said::Fails | Said::Nothing => {
            pass.failed.insert(test, (ran.end, ran.stopped_by));
        }
    }
    Ok(())
}

/// These fail alone on the changed file. Finds out why, with the file of the project in its place.
async fn settle<'a>(
    work: &'a Work<'a>,
    lane: &mut Lane<'a>,
    tests: &[Test],
    seen: &mut Seen,
    failed: BTreeMap<usize, (JobEnd, Option<Signal>)>,
    notes: &mut Vec<String>,
) -> Result<(), Failure> {
    // One that passes now does not fail because of what it reads.
    let mut failing = BTreeMap::new();
    for (test, (end, stopped_by)) in failed {
        let again = run(lane, tests, test).await?;
        let passes = again.said() == Said::Passes;
        if passes || matches!(end.end, End::Unclear) {
            if !passes {
                seen.unfinished.insert(test);
            }
            let reached = end.reached.union(&again.end.reached).copied().collect();
            seen.left_out.insert(test, (LeftOut::Unsteady, reached));
        } else {
            let mut now = again.end;
            now.reached.extend(end.reached);
            failing.insert(test, (now, again.stopped_by.or(stopped_by)));
        }
    }
    if !failing.is_empty() {
        let original = work.original_programs().await?;
        work.use_original(true).await?;
        let sorted = sort_out(work, lane, tests, seen, failing, &original).await;
        work.use_original(false).await?;
        sorted?;
    }
    let of = |kind: LeftOut| {
        let left_out = seen.left_out.iter();
        left_out
            .filter(move |(_, (of, _))| *of == kind)
            .map(|(&test, _)| test)
    };
    let see: Vec<usize> = of(LeftOut::SeesSwitches).collect();
    let names: Vec<String> = see.iter().map(|&test| tests[test].shown.clone()).collect();
    if seen.known.is_empty() && !names.is_empty() {
        return Err(Failure::BrokenBySwitches { names });
    }
    if !names.is_empty() {
        let (these, they) = match names.len() {
            1 => ("This test passes", "it reads"),
            _ => ("These tests pass", "they read"),
        };
        notes.push(format!(
            "{these} on the original file and not on the one with the changes of Chaos in it, for \
             example because {they} the source, so no change is judged by that: {}.",
            names.join(", ")
        ));
    }
    let others: Vec<usize> = of(LeftOut::NeedsOthers).collect();
    look_at_whole(work, lane, tests, seen, others).await
}

pub async fn run(
    lane: &mut Lane<'_>,
    tests: &[Test],
    test: usize,
) -> Result<super::lane::Ran, Failure> {
    let limit = lane.half();
    let ran = lane.run_one(&tests[test], None, None, limit).await;
    ran.map_err(|halt| stopped(halt, &tests[test].shown))
}

fn stopped(halt: Halt, running: &str) -> Failure {
    match halt {
        Halt::Failed(failure) => failure,
        Halt::Deadline => too_slow(),
        Halt::Memory => Failure::NotEnoughMemory {
            running: Some(running.to_string()),
        },
    }
}

/// Runs each of these on the file of the project, alone and then with its whole program.
async fn sort_out<'a>(
    work: &'a Work<'a>,
    lane: &mut Lane<'a>,
    tests: &[Test],
    seen: &mut Seen,
    failing: BTreeMap<usize, (JobEnd, Option<Signal>)>,
    original: &[Program],
) -> Result<(), Failure> {
    let mut whole: BTreeMap<usize, End> = BTreeMap::new();
    let (mut names, mut output) = (Vec::new(), String::new());
    let mut fails = BTreeMap::new();
    for (test, (end, stopped_by)) in failing {
        let (of, shown) = (&tests[test], &tests[test].shown);
        let own = &work.programs()[of.program];
        let same = |other: &&Program| {
            (&other.target, other.kind) == (&own.target, own.kind) && other.folder == own.folder
        };
        let Some(program) = original.iter().find(same) else {
            let text = format!("Cargo no longer builds the test program {}", own.target);
            return Err(Failure::Runner { text });
        };
        let limit = lane.half();
        let alone = lane.run(program, Tests::One(&of.name), None, None, limit);
        let alone = alone.await.map_err(|halt| stopped(halt, shown))?;
        if alone.said() == Said::Passes {
            if let Some(signal) = stopped_by {
                let test = Some(shown.clone());
                return Err(Failure::Stopped { signal, test });
            }
            seen.unfinished.insert(test);
            seen.left_out
                .insert(test, (LeftOut::SeesSwitches, end.reached));
            continue;
        }
        let whole = match whole.entry(of.program) {
            Entry::Occupied(ended) => ended.into_mut(),
            Entry::Vacant(place) => {
                let limit = lane.half();
                let ran = lane.run(program, Tests::Whole, None, None, limit).await;
                let ran = ran.map_err(|halt| stopped(halt, shown))?;
                place.insert(ran.end.end)
            }
        };
        if passes_in(whole, &of.name) {
            seen.left_out
                .insert(test, (LeftOut::NeedsOthers, end.reached));
        } else {
            names.push(shown.clone());
            output.push_str(&alone.end.output);
            output.push('\n');
            fails.insert(test, (LeftOut::Fails, end.reached));
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    // The others can still judge, and else perhaps a doc test.
    seen.unfinished.extend(fails.keys());
    seen.left_out.extend(fails);
    let is_in_git = work.ctx.workspace.is_in_git();
    seen.failure = seen.known.is_empty().then_some(Failure::CargoTestsFail {
        names,
        output,
        is_in_git,
    });
    Ok(())
}

/// Whether a test passed in a run of its whole program.
fn passes_in(whole: &End, name: &String) -> bool {
    match whole {
        End::Passed { .. } => true,
        End::Failed { names } => !names.contains(name),
        _ => false,
    }
}

/// A test that needs its neighbours can have failed before it reached all that it does beside
/// them. So what only its whole program reaches counts for it.
async fn look_at_whole<'a>(
    work: &'a Work<'a>,
    lane: &mut Lane<'a>,
    tests: &[Test],
    seen: &mut Seen,
    others: Vec<usize>,
) -> Result<(), Failure> {
    let programs: BTreeSet<usize> = others.iter().map(|&test| tests[test].program).collect();
    for program in programs {
        let limit = lane.half();
        let of = &work.programs()[program];
        let ran = lane.run(of, Tests::Whole, None, None, limit).await;
        let ran = ran.map_err(|halt| stopped(halt, &of.target))?;
        let alone = seen.reached();
        let more = ran.end.reached.difference(&alone);
        for &test in others
            .iter()
            .filter(|&&test| tests[test].program == program)
        {
            if !passes_in(&ran.end.end, &tests[test].name) {
                seen.unfinished.insert(test);
            }
            if let Some((_, reached)) = seen.left_out.get_mut(&test) {
                reached.extend(more.clone());
            }
        }
    }
    Ok(())
}
