//! Whether later runs can load compiled code. Only a trial tells: with it, all tests have to do the same
//! as they did without it.

use super::known::{Tests, Usable};
use super::lane::{Lane, Source};
use crate::php::session::wait_to_compile;
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::schedule::trial::limit;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Of the time around the tests, the part that a run saves at least: one in this many.
const SAVES: u64 = 4;
/// How many times the trial has to be won back.
const WORTH: u64 = 2;

/// Compiles what the first runs have loaded, and does those runs once more with it. Only the test
/// files of these runs use it from then on. Nothing that goes wrong here is an error, unless
/// something is left running.
pub async fn try_compiled(
    lane: &mut Lane<'_>,
    first: &[Usable],
    changes: usize,
) -> Result<(), Failure> {
    let whole: Vec<&Usable> = first.iter().filter(|run| run.is_repeatable).collect();
    let files: BTreeSet<&PathBuf> = whole.iter().flat_map(|run| &run.end.files).collect();
    let files: Vec<PathBuf> = files.into_iter().cloned().collect();
    let wait = wait_to_compile(&files).as_millis() as u64;
    if !lane.can_compile() || !is_worth_it(&whole, wait, changes) {
        return Ok(());
    }
    match try_with(lane, &whole, &files).await {
        Ok(true) => Ok(()),
        Ok(false) | Err(Halt::Memory | Halt::Deadline) => {
            lane.stop_compiled();
            Ok(())
        }
        Err(Halt::Failed(failure)) => Err(failure),
    }
}

fn startup(run: &Usable) -> u64 {
    run.end.startup_millis
}

/// The trial takes as long as the first runs and a little for compiling, and each change has at
/// least one run after it. `wait` is what `Session::compile` waits first.
fn is_worth_it(whole: &[&Usable], wait: u64, changes: usize) -> bool {
    let millis = |run: &&Usable| {
        let tests = run.end.tests.iter().map(|test| test.millis);
        startup(run) + tests.sum::<u64>()
    };
    let longest = whole.iter().map(|run| startup(run)).max().unwrap_or(0);
    let cost = wait + whole.iter().map(millis).sum::<u64>() + longest;
    changes as u64 * longest / SAVES > WORTH * cost
}

async fn try_with(lane: &mut Lane<'_>, whole: &[&Usable], files: &[PathBuf]) -> Result<bool, Halt> {
    let tests: Vec<PathBuf> = whole.iter().flat_map(|run| run.files.clone()).collect();
    if !lane.compile(files, &tests).await? {
        return Ok(false);
    }
    for run in whole {
        let tests = Tests::all_in(&run.files);
        let limit = lane
            .millis(&tests)
            .map_or_else(|| lane.half_of_the_time(), limit);
        let (ran, _) = lane.run_all(&tests, Source::Changed(None), limit).await?;
        // Without it the run was no trial.
        if ran.stopped_by.is_some() || !lane.used_compiled() || !ran.end.is_same(&run.end) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::super::known::tests::{end, test};
    use super::*;

    #[test]
    fn a_trial_has_to_be_won_back() {
        let mut end = end(vec![test("A::a", &[1], 100)], &[]);
        end.startup_millis = 100;
        let run = Usable {
            files: vec![],
            end,
            is_whole: true,
            is_repeatable: true,
        };
        // It takes 300 ms, and a run is 25 ms shorter.
        assert!(!is_worth_it(&[&run], 0, 24));
        assert!(is_worth_it(&[&run], 0, 25));
        assert!(!is_worth_it(&[&run], 1000, 104));
        assert!(is_worth_it(&[&run], 1000, 105));
        assert!(!is_worth_it(&[], 0, 1000));
    }
}
