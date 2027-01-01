//! One copy of the project, in which one PHPUnit runs at a time. Before each run the files of the
//! project are as they were copied, but for the audited one.

use super::Work;
use super::known::Tests;
use crate::php::instrument::instrument;
use crate::php::session::{End, Job, JobEnd, Session, runtime_path};
use crate::process::Signal;
use crate::sandbox::{CopyStates, PutBackError, Sandbox};
use crate::schedule::Failure;
use crate::schedule::bounds::Halt;
use crate::schedule::signals::{Judge, Verdict};
use crate::schedule::trial::limit;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// A session has a limit of its own, so this only keeps the sums finite.
const NO_LIMIT: Duration = Duration::from_secs(2 * 86_400);

/// Compiling takes a second or two. It only saves time, so it is not worth a long wait.
const COMPILE_LIMIT: Duration = Duration::from_secs(60);

pub struct Lane<'a> {
    work: &'a Work<'a>,
    sandbox: &'a Sandbox,
    session: Session,
    /// The audited file with the switches, for this copy.
    changed: String,
    /// The loaded state of the copy is the one with that file in it.
    has_noted: bool,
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
    pub fn new(work: &'a Work<'a>, sandbox: &'a Sandbox) -> Result<Lane<'a>, Failure> {
        let ctx = work.ctx;
        let runtime = runtime_path(sandbox).map_err(|error| Failure::Runner {
            text: format!("Cannot prepare the copy of the project: {error}"),
        })?;
        Ok(Lane {
            work,
            sandbox,
            session: Session::new(ctx.runner, sandbox),
            changed: instrument(ctx.source, ctx.found, ctx.token, &runtime).source,
            has_noted: false,
        })
    }

    /// Whether the code that PHP compiles can be kept for later runs.
    pub fn can_compile(&self) -> bool {
        self.session.can_compile()
    }

    /// Compiles these files of the copy for the runs of these test files, see `Session::compile`.
    pub async fn compile(&mut self, files: &[PathBuf], tests: &[PathBuf]) -> Result<bool, Halt> {
        self.prepare(Source::Changed(None)).await?;
        let audited = self.sandbox.path_of(&self.work.ctx.project.file);
        let limit = self.half_of_the_time().min(COMPILE_LIMIT);
        let session = &mut self.session;
        let run = (self.work.bounds)
            .limited(NO_LIMIT, None, async |token, slot| {
                let started = |id| slot.set_pytest(id);
                (session.compile(files, &audited, tests, limit, token, started)).await
            })
            .await?;
        run.halt.map_or(Ok(run.result), Err)
    }

    /// Whether the last run had compiled code, and did not have to be done again without.
    pub fn used_compiled(&self) -> bool {
        self.session.used_compiled()
    }

    /// From now on every run compiles all it needs.
    pub fn stop_compiled(&mut self) {
        self.session.stop_compiled();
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

    pub fn half_of_the_time(&self) -> Duration {
        self.work.bounds.left() / 2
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
        let limit = (self.millis(tests)).map_or_else(|| self.half_of_the_time(), limit);
        let mut job = tests.job(id);
        job.stop_on_defect = true;
        let mut judge = match mutant {
            Some((_, left)) => Judge::of_a_mutant(left.load(Ordering::Relaxed)),
            None => Judge::of_one_step(),
        };
        let mut before = None;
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

    /// Runs tests that are chosen by name, each with a mutant of its own. They all run, also when one
    /// fails.
    pub async fn run_each(
        &mut self,
        tests: &Tests,
        each: &BTreeMap<String, u32>,
    ) -> Result<JobEnd, Halt> {
        let limit = (self.millis(tests)).map_or_else(|| self.half_of_the_time(), limit);
        let mut job = tests.job(None);
        job.each.clone_from(each);
        self.run_once(&job, Source::Changed(None), limit).await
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
            let mut job = tests.job(None);
            job.tells_files = true;
            let end = self.run_once(&job, source, limit).await?;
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
        job: &Job,
        source: Source,
        limit: Duration,
    ) -> Result<JobEnd, Halt> {
        let end = self.run_as_it_is(job, source, limit).await?;
        if !self.session.may_be_stale() {
            return Ok(end);
        }
        // A test, or the mutant, changes files that were compiled before, or moves their folder.
        self.session.distrust_compiled();
        self.run_as_it_is(job, source, limit).await
    }

    async fn run_as_it_is(
        &mut self,
        job: &Job,
        source: Source,
        limit: Duration,
    ) -> Result<JobEnd, Halt> {
        self.prepare(source).await?;
        let session = &mut self.session;
        let run = (self.work.bounds)
            .limited(NO_LIMIT, None, async |token, slot| {
                let started = |id| slot.set_pytest(id);
                session.run_and_tell(job, limit, token, started).await
            })
            .await?;
        if let End::StillRunning { processes } = run.result.end {
            return Err(Halt::Failed(Failure::StillRunning { processes }));
        }
        if let Some(halt) = run.halt {
            return Err(halt);
        }
        if job.has_no_mutant() {
            self.work.bounds.watch.note_peak(run.used);
        }
        Ok(run.result)
    }

    /// Puts the copy back, with the changed file in it unless the original is asked for. Once that
    /// file is there it belongs to the state that the copy goes back to, so it is only written again
    /// when something has happened to it.
    async fn prepare(&mut self, source: Source) -> Result<(), Halt> {
        let is_changed = matches!(source, Source::Changed(_));
        if is_changed && self.has_noted {
            return self.copy_states(CopyStates::put_back_loaded).await;
        }
        self.has_noted = false;
        self.copy_states(CopyStates::put_back_copied).await?;
        if is_changed {
            let file = &self.work.ctx.project.file;
            (self.sandbox.replace_file(file, &self.changed)).map_err(|error| {
                Halt::Failed(Failure::CannotPutBack {
                    text: error.to_string(),
                })
            })?;
            self.copy_states(CopyStates::note_loaded).await?;
            self.has_noted = true;
        }
        Ok(())
    }

    async fn copy_states(
        &self,
        change: fn(&CopyStates) -> Result<(), PutBackError>,
    ) -> Result<(), Halt> {
        let states = self.sandbox.states();
        match tokio::task::spawn_blocking(move || change(&states)).await {
            Ok(result) => result.map_err(|error| Halt::Failed(error.into())),
            Err(error) => std::panic::resume_unwind(error.into_panic()),
        }
    }
}
