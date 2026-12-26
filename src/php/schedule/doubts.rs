//! The last look at the tests that noticed nothing: whether they do the same once more. The top of
//! `schedule.rs` tells why.

use super::lane::{Lane, Source};
use super::{Round, Without};
use crate::mutant::Outcome;
use crate::php::session::End;
use crate::schedule::bounds::Halt;
use crate::schedule::{Failure, Progress, reason, trial};
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// What the last look at the tests that noticed nothing has shown.
#[derive(Default)]
pub struct Doubts {
    /// Tests that do not do the same in every run without a mutant.
    pub unsteady: BTreeSet<String>,
    /// The mutants that these can notice.
    reached: BTreeSet<u32>,
    /// Those that a test can notice which was skipped or incomplete, and did not run again.
    skipped_once: BTreeSet<u32>,
}

impl Doubts {
    /// Why a mutant with this outcome is not measured after all.
    pub fn about(&self, id: u32, outcome: &Outcome) -> Option<&'static str> {
        let is_reached = self.reached.contains(&id);
        match outcome {
            Outcome::Survived { .. } | Outcome::NotReached if is_reached => Some(reason::UNSTEADY),
            // That it does less then is not because fewer tests run.
            outcome if does_less(outcome) && is_reached => Some(reason::UNSTEADY),
            Outcome::Survived { .. } if self.skipped_once.contains(&id) => {
                Some(reason::SKIPPED_ONCE)
            }
            _ => None,
        }
    }

    pub fn note(&self) -> Option<String> {
        let names: Vec<&str> = self.unsteady.iter().map(String::as_str).collect();
        let (n, names) = (names.len(), names.join(", "));
        let (word, does) = match n {
            0 => return None,
            1 => ("test", "does"),
            _ => ("tests", "do"),
        };
        Some(format!(
            "{n} {word} {does} not do the same in every run without a change: {names}"
        ))
    }
}

impl<'a, P: Fn(Progress)> Round<'a, P> {
    /// Does the first runs once more that have tests of the mutants which nothing noticed, now that
    /// nothing else runs. Adds to `doubts` what the runs without a mutant do not agree about. False
    /// when not all of it could be done.
    pub async fn look_again(
        &self,
        lane: &mut Lane<'a>,
        doubts: &mut Doubts,
    ) -> Result<bool, Failure> {
        // Those that rest on what the tests do without a mutant.
        let open_when = |is_open: &dyn Fn(&Outcome) -> bool| -> BTreeSet<u32> {
            let tally = self.tally.lock().unwrap();
            let ids = self.work.ctx.mutants.iter().map(|mutant| mutant.id);
            ids.filter(|&id| tally.get(id).is_some_and(is_open))
                .collect()
        };
        let is_unnoticed =
            |outcome: &Outcome| matches!(outcome, Outcome::Survived { .. }) || does_less(outcome);
        let open = open_when(&is_unnoticed);
        let mut not_repeated = BTreeSet::new();
        for tests in self.known.first_runs_of(&open) {
            if (self.steady.lock().unwrap()).is_repeated(&self.known, &tests) {
                continue;
            }
            let half = || self.work.bounds.left() / 2;
            let limit = lane.millis(&tests).map_or_else(half, trial::limit);
            // One that fails now does not keep the others from telling what they do.
            match lane.run_all(&tests, Source::Changed(None), limit).await {
                Ok((mut ran, _)) if matches!(ran.end.end, End::Finished { .. }) => {
                    let is_clean = ran.end.is_clean();
                    ran.end.accept_own();
                    let shown = self.learn(&tests, &ran, false);
                    if is_clean {
                        let passes = Arc::new(OnceCell::from(Without::Pass(shown)));
                        self.checks.lock().unwrap().insert(tests, passes);
                    }
                }
                Err(Halt::Failed(failure)) => return Err(failure),
                Ok(_) | Err(Halt::Memory | Halt::Deadline) => {
                    not_repeated.insert(tests);
                }
            }
        }
        let mut is_done = not_repeated.is_empty();
        let open =
            open_when(&|outcome| is_unnoticed(outcome) || matches!(outcome, Outcome::NotReached));
        let in_doubt = self.steady.lock().unwrap().in_doubt(&self.known, &open);
        match self.look_at_numbers(lane, &in_doubt).await {
            Err(Halt::Failed(failure)) => return Err(failure),
            looked => is_done &= looked.is_ok(),
        }
        let (unsteady, reached) = self.steady.lock().unwrap().unsteady(&self.known, &open);
        doubts.unsteady.extend(unsteady);
        doubts.reached.extend(reached);
        for group in self.known.skipped_in(&not_repeated) {
            doubts.skipped_once.extend(self.known.noticed_by(group));
        }
        Ok(is_done)
    }
}

fn does_less(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::NotMeasured { reason } if *reason == reason::DOES_LESS)
}
