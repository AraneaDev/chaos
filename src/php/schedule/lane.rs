//! One copy of the project, in which one PHPUnit runs at a time. Before each run the files of the
//! project are as they were copied, but for the audited one.

use super::Work;
use super::known::Tests;
use crate::php::instrument::instrument;
use crate::php::session::{End, JobEnd, Session, runtime_path};
use crate::process::Signal;
use crate::sandbox::{CopyStates, Sandbox};
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::schedule::signals::{Judge, Verdict};
use crate::schedule::trial::limit;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A session has a limit of its own, so this only keeps the sums finite.
const NO_LIMIT: Duration = Duration::from_secs(2 * 86_400);

pub struct Lane<'a> {
    work: &'a Work<'a>,
    sandbox: &'a Sandbox,
    session: Session,
    /// The audited file with the switches, for this copy.
    changed: String,
    /// Others were busy at the same time as the last run.
    pub others_ran: bool,
    /// The same for any run since this was last set to false.
    pub has_been_beside: bool,
    /// How long the last run took, with the start of PHP.
    pub took: Duration,
}

pub struct Ran {
    pub end: JobEnd,
    /// The signal that stopped it, when it could not run again. Then `end` says nothing about a
    /// mutant or about the tests.
    pub stopped_by: Option<Signal>,
}

/// What the audited file is in a run.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// As it is in the project.
    Original,
    /// With the switches, and this mutant on.
    Changed(Option<u32>),
}

impl<'a> Lane<'a> {
    /// `number` is 0 for the one that the audit begins with.
    pub fn new(
        work: &'a Work<'a>,
        number: usize,
        sandbox: &'a Sandbox,
    ) -> Result<Lane<'a>, Failure> {
        let ctx = work.ctx;
        let runtime = runtime_path(sandbox).map_err(|error| Failure::Runner {
            text: format!("Cannot prepare the copy of the project: {error}"),
        })?;
        Ok(Lane {
            work,
            sandbox,
            session: Session::new(ctx.runner, sandbox, number),
            changed: instrument(ctx.source, ctx.found, ctx.token, &runtime).source,
            others_ran: false,
            has_been_beside: false,
            took: Duration::ZERO,
        })
    }

    /// Takes over what a run without a mutant has told of the tests in it.
    pub fn know(&mut self, end: &JobEnd) {
        self.session.know(end);
    }

    /// Whether one run can take all of these.
    pub fn fits(&self, tests: &Tests) -> bool {
        (tests.methods.as_ref()).is_none_or(|methods| self.session.fits(methods))
    }

    /// How long these take without a mutant, `None` when nobody knows.
    pub fn millis(&self, tests: &Tests) -> Option<u64> {
        self.session.millis(&tests.job(None)).ok()
    }

    /// Runs tests that ran before without a mutant, up to the first defect. `reruns` is how often
    /// all runs of the mutant together can still be done again after a signal.
    pub async fn run_known(
        &mut self,
        tests: &Tests,
        mutant: Option<(u32, &AtomicUsize)>,
    ) -> Result<Ran, Halt> {
        let id = mutant.map(|(id, _)| id);
        // Too long a limit costs time, and too short a one would count as a mutant that hangs.
        let half = || self.work.bounds.left() / 2;
        let limit = self.millis(tests).map_or_else(half, limit);
        let mut job = tests.job(id);
        job.stop_on_defect = true;
        let mut judge = match mutant {
            Some((_, left)) => Judge::of_a_mutant(left.load(Ordering::Relaxed)),
            None => Judge::of_one_step(),
        };
        let mut before = None;
        self.others_ran = false;
        loop {
            let end = self.run_once(&job, Source::Changed(id), limit).await?;
            let signal = end.signal();
            match judge.judge(signal) {
                Verdict::Stands => {
                    // Only a mutant that was reached can have done it.
                    let by_mutant = id.is_some_and(|id| end.reached().contains(&id));
                    let stopped_by = signal.filter(|_| !by_mutant);
                    if signal.is_none() || !by_mutant {
                        before.into_iter().for_each(|s| self.work.note_stop(s));
                    }
                    return Ok(Ran { end, stopped_by });
                }
                Verdict::NotMeasured { signal } => {
                    let stopped_by = Some(signal);
                    return Ok(Ran { end, stopped_by });
                }
                Verdict::RunAgain => {
                    before = signal;
                    if let Some((_, left)) = mutant {
                        left.store(*judge.reruns_left(), Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// Runs all tests of these files without a mutant, for at most `limit`. When a signal stops it,
    /// it runs again, and the answer has that signal.
    pub async fn run_all(
        &mut self,
        tests: &Tests,
        source: Source,
        limit: Duration,
    ) -> Result<(Ran, Option<Signal>), Halt> {
        let mut judge = Judge::of_one_step();
        let mut before = None;
        loop {
            let end = self.run_once(&tests.job(None), source, limit).await?;
            let signal = end.signal();
            let stopped_by = match judge.judge(signal) {
                Verdict::RunAgain => {
                    before = signal;
                    continue;
                }
                Verdict::Stands => signal,
                Verdict::NotMeasured { signal } => Some(signal),
            };
            return Ok((Ran { end, stopped_by }, before));
        }
    }

    async fn run_once(
        &mut self,
        job: &crate::php::session::Job,
        source: Source,
        limit: Duration,
    ) -> Result<JobEnd, Halt> {
        self.prepare(source).await?;
        let session = &mut self.session;
        let began = Instant::now();
        let run = (self.work.bounds)
            .limited(NO_LIMIT, None, async |token, slot| {
                let started = |id| slot.set_pytest(id);
                session.run_and_tell(job, limit, token, started).await
            })
            .await?;
        self.took = began.elapsed();
        self.others_ran |= run.others_ran;
        self.has_been_beside |= run.others_ran;
        if let End::StillRunning { processes } = run.result.end {
            return Err(Halt::Failed(Failure::StillRunning { processes }));
        }
        if let Some(halt) = run.halt {
            return Err(halt);
        }
        if job.mutant.is_none() {
            self.work.bounds.watch.note_peak(run.used);
        }
        Ok(run.result)
    }

    async fn prepare(&self, source: Source) -> Result<(), Halt> {
        let states: CopyStates = self.sandbox.states();
        match tokio::task::spawn_blocking(move || states.put_back_copied()).await {
            Ok(result) => result.map_err(|error| Halt::Failed(error.into()))?,
            Err(error) => std::panic::resume_unwind(error.into_panic()),
        }
        if let Source::Changed(_) = source {
            let file = &self.work.ctx.project.file;
            (self.sandbox.replace_file(file, &self.changed)).map_err(|error| {
                Halt::Failed(Failure::CannotPutBack {
                    text: error.to_string(),
                })
            })?;
        }
        Ok(())
    }
}
