//! The one rule for a process of the tests that a signal has ended.
//!
//! A program that guards the memory of the machine, or the kernel, can stop any of them with
//! SIGTERM or SIGKILL. A mutant can do the same to its own process. One such end does not tell
//! which of the two it was, so nothing is decided by it: the step is run once more. The same
//! signal twice in a row is taken for the work of the step itself, and counts as any other
//! end. When the step may not be run again, nothing was measured, and the reason names the
//! signal.
//!
//! Where a process can end, and who applies the rule:
//!
//! - the start of a session, new or forked from a waiting process, with a mutant that works
//!   while loading or with none: `Lane::start`;
//! - a job without a mutant, for the first run, the check of an order, the run in all lanes at
//!   once, the files of `rest` and the final check of one test: `Lane::run_plain`;
//! - a job without a mutant in a forked session, for the check of the waiting process:
//!   `warm::check`;
//! - a job with a mutant: `Trial::record`.
//!
//! In a job it can be the process of the job or pytest itself, which takes its jobs along.
//!
//! A waiting process decides nothing. Without it, also when it ends while it forks a session,
//! the sessions start anew, which runs the step again in another way. Neither does the final
//! check of all tests together: when it does not pass, each test is checked alone.

/// How many jobs of one mutant are run again after a signal stopped them. A mutant that stops
/// its process in every job would double its time otherwise.
const MOST_RERUNS: usize = 3;

/// The signals that a program that guards the memory sends, as the kernel does.
pub fn sent_by_machines(signal: i32) -> bool {
    matches!(signal, libc::SIGTERM | libc::SIGKILL)
}

/// What the end of a step says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// What it looks like: judge it as if no machine sends signals.
    Stands,
    /// Nothing. Run the same step again.
    RunAgain,
    /// Nothing, and the step may not be run again.
    NotMeasured { signal: i32 },
}

/// Judges the ends of steps, and counts how often one was run again.
#[derive(Debug)]
pub struct Judge {
    reruns_left: usize,
    /// The signal that ended the step that is now being run again.
    before: Option<i32>,
}

impl Judge {
    /// For one step.
    pub fn of_one_step() -> Judge {
        Judge {
            reruns_left: 1,
            before: None,
        }
    }

    /// For all jobs of one mutant.
    pub fn of_a_mutant() -> Judge {
        Judge {
            reruns_left: MOST_RERUNS,
            before: None,
        }
    }

    /// Judges a step by the signal that ended its process, if one did. After `RunAgain` the
    /// next call must be about the same step.
    pub fn judge(&mut self, signal: Option<i32>) -> Verdict {
        let before = self.before.take();
        let Some(signal) = signal.filter(|signal| sent_by_machines(*signal)) else {
            return Verdict::Stands;
        };
        if before == Some(signal) {
            return Verdict::Stands;
        }
        if self.reruns_left == 0 {
            return Verdict::NotMeasured { signal };
        }
        self.reruns_left -= 1;
        self.before = Some(signal);
        Verdict::RunAgain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libc::{SIGKILL, SIGSEGV, SIGTERM};

    const TERM: Option<i32> = Some(SIGTERM);

    #[test]
    fn the_same_signal_twice_in_a_row_stands() {
        for signal in [SIGTERM, SIGKILL] {
            for mut judge in [Judge::of_one_step(), Judge::of_a_mutant()] {
                assert_eq!(judge.judge(Some(signal)), Verdict::RunAgain);
                assert_eq!(judge.judge(Some(signal)), Verdict::Stands);
            }
        }
    }

    #[test]
    fn another_end_after_a_signal_stands_and_the_signal_is_forgotten() {
        let mut judge = Judge::of_a_mutant();
        assert_eq!(judge.judge(TERM), Verdict::RunAgain);
        assert_eq!(judge.judge(None), Verdict::Stands);
        assert_eq!(judge.judge(TERM), Verdict::RunAgain);
    }

    #[test]
    fn other_signals_stand_at_once() {
        for signal in [SIGSEGV, libc::SIGABRT, libc::SIGINT] {
            assert_eq!(Judge::of_one_step().judge(Some(signal)), Verdict::Stands);
        }
    }

    #[test]
    fn a_signal_without_a_rerun_left_is_never_the_step_itself() {
        let mut judge = Judge::of_a_mutant();
        for _ in 0..MOST_RERUNS {
            assert_eq!(judge.judge(TERM), Verdict::RunAgain);
            assert_eq!(judge.judge(None), Verdict::Stands);
        }
        let signal = SIGTERM;
        assert_eq!(judge.judge(TERM), Verdict::NotMeasured { signal });
        // Nor is another signal than the first time.
        let mut judge = Judge::of_one_step();
        assert_eq!(judge.judge(TERM), Verdict::RunAgain);
        let signal = SIGKILL;
        assert_eq!(judge.judge(Some(signal)), Verdict::NotMeasured { signal });
    }
}
