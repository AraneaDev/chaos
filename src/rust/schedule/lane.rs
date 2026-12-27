//! One place in which one test process runs at a time. All lanes use the same copy of the project,
//! because the path of the package is compiled into the test programs.

use super::Work;
use super::first_run::Test;
use crate::process::Signal;
use crate::rust::cargo::Program;
use crate::rust::session::{End, Job, JobEnd, Session, Tests};
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::schedule::signals::{Judge, Verdict, sent_by_machines};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// A session has a limit of its own, so this only keeps the sums finite.
const NO_LIMIT: Duration = Duration::from_secs(2 * 86_400);

/// The change that is on, and how often all its runs together can still be done again after a
/// signal.
#[derive(Clone, Copy)]
pub struct Active<'t> {
    pub id: u32,
    pub reruns_left: &'t AtomicUsize,
}

pub struct Lane<'a> {
    work: &'a Work<'a>,
    session: Session,
}

pub struct Ran {
    pub end: JobEnd,
    /// The signal that stopped it, when it could not run again. Then `end` says nothing about a
    /// change or about the tests.
    pub stopped_by: Option<Signal>,
    /// Others were busy at the same time.
    pub others_ran: bool,
}

impl Ran {
    /// What it says about the tests.
    pub fn said(&self) -> Said {
        if self.stopped_by.is_some() {
            return Said::Nothing;
        }
        match &self.end.end {
            End::Passed { .. } => Said::Passes,
            End::Failed { .. } | End::Ended { .. } | End::Stopped(_) => Said::Fails,
            End::TimedOut => Said::Hangs,
            End::Ignored => Said::Ignored,
            // The last one is an error before it comes here.
            End::Unclear | End::NoSuchTest | End::NotDone { .. } | End::StillRunning { .. } => {
                Said::Nothing
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    Passes,
    Fails,
    Hangs,
    Ignored,
    /// Nobody can tell whether it passed.
    Nothing,
}

impl<'a> Lane<'a> {
    pub fn new(work: &'a Work<'a>, number: usize) -> Lane<'a> {
        let ctx = work.ctx;
        Lane {
            work,
            session: Session::new(ctx.sandbox.runtime_dir(), ctx.token, number),
        }
    }

    /// The names of the tests in a program. Not with a change on, so it can only be slow by itself.
    pub async fn list(&self, program: &Program) -> Result<Vec<String>, Failure> {
        let bounds = &self.work.bounds;
        tokio::select! {
            biased;
            _ = bounds.stop.cancelled() => Err(Failure::Cancelled),
            names = self.session.list(program) => names,
            _ = tokio::time::sleep(bounds.left()) => Err(super::too_slow()),
        }
    }

    /// For a run of which nobody knows how long it takes.
    pub fn half(&self) -> Duration {
        self.work.bounds.left() / 2
    }

    /// One test alone in its process.
    pub async fn run_one(
        &mut self,
        test: &Test,
        active: Option<Active<'_>>,
        memory: Option<u64>,
        limit: Duration,
    ) -> Result<Ran, Halt> {
        let program = &self.work.programs()[test.program];
        self.run(program, Tests::One(&test.name), active, memory, limit)
            .await
    }

    /// Runs tests in one process, for at most `limit`, and again after a signal that can have come
    /// from outside.
    pub async fn run(
        &mut self,
        program: &Program,
        tests: Tests<'_>,
        active: Option<Active<'_>>,
        memory: Option<u64>,
        limit: Duration,
    ) -> Result<Ran, Halt> {
        let job = Job {
            program,
            tests,
            mutant: active.map(|active| active.id),
            memory,
        };
        let mut judge = match active {
            Some(active) => Judge::of_a_mutant(active.reruns_left.load(Ordering::Relaxed)),
            None => Judge::of_one_step(),
        };
        let mut before = None;
        let mut others_ran = false;
        loop {
            let (end, beside) = self.run_once(&job, limit).await?;
            others_ran |= beside;
            let signal = match end.end {
                End::Stopped(signal) => Some(signal),
                _ => None,
            };
            let stopped_by = match judge.judge(signal) {
                Verdict::Stands => {
                    // Only a change that was reached can have done it.
                    let by_change = active.is_some_and(|active| end.reached.contains(&active.id));
                    if signal.is_none() || !by_change {
                        before.into_iter().for_each(|s| self.work.note_stop(s));
                    }
                    // Any other signal is the end of the test itself, such as that of an `abort`.
                    signal.filter(|&signal| !by_change && sent_by_machines(signal))
                }
                Verdict::NotMeasured { signal } => Some(signal),
                Verdict::RunAgain => {
                    before = signal;
                    if let Some(active) = active {
                        let left = *judge.reruns_left();
                        active.reruns_left.store(left, Ordering::Relaxed);
                    }
                    continue;
                }
            };
            return Ok(Ran {
                end,
                stopped_by,
                others_ran,
            });
        }
    }

    async fn run_once(&mut self, job: &Job<'_>, limit: Duration) -> Result<(JobEnd, bool), Halt> {
        self.work.before_a_run().await.map_err(Halt::Failed)?;
        let session = &mut self.session;
        let run = (self.work.bounds)
            .limited(NO_LIMIT, None, async |token, slot| {
                let started = |id| slot.set_pytest(id);
                session.run_and_tell(job, limit, token, started).await
            })
            .await?;
        self.work.note_lost(&run.result.lost);
        if let End::StillRunning { processes } = run.result.end {
            return Err(Halt::Failed(Failure::StillRunning { processes }));
        }
        if let Some(halt) = run.halt {
            return Err(halt);
        }
        if job.mutant.is_none() {
            let peak = run.used.max(run.result.peak);
            self.work.bounds.watch.note_peak(peak);
        }
        Ok((run.result, run.others_ran))
    }
}
