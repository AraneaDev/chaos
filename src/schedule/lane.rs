//! Runs jobs: one pytest session at a time, with a limit on everything that can take long.

use super::Context;
use super::trial::Ended;
use crate::python::instrument::Instrumented;
use crate::python::session::{Job, JobEnd, Session, SessionError};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Why something was stopped before its own limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    Cancelled,
    /// The time of the whole audit is up.
    Deadline,
}

/// What every part of the schedule needs.
pub struct Env<'a> {
    pub ctx: &'a Context<'a>,
    pub stop: CancellationToken,
}

/// How starting a session went.
pub enum Start {
    Ready(Box<Session>),
    /// The project could not be loaded, or ended the process. `places` as in `SessionError`,
    /// empty when pytest did not say.
    Broken {
        text: String,
        places: Vec<String>,
    },
    TimedOut,
    /// Not the fault of the project.
    Failed(String),
}

impl Env<'_> {
    /// The time until the deadline.
    pub fn left(&self) -> Duration {
        self.ctx.deadline.saturating_duration_since(Instant::now())
    }

    /// Runs `work`, which must end soon after its token is cancelled. Also tells what to
    /// call it when it was cancelled: `None` for its own limit.
    async fn limited<T>(
        &self,
        limit: Duration,
        work: impl AsyncFnOnce(CancellationToken) -> T,
    ) -> Result<(T, Option<Halt>), Halt> {
        if self.stop.is_cancelled() {
            return Err(Halt::Cancelled);
        }
        let left = self.left();
        if left.is_zero() {
            return Err(Halt::Deadline);
        }
        let token = self.stop.child_token();
        let work = work(token.clone());
        tokio::pin!(work);
        let result = tokio::select! {
            biased;
            result = &mut work => result,
            _ = tokio::time::sleep(limit.min(left)) => {
                token.cancel();
                work.await
            }
        };
        let halt = if self.stop.is_cancelled() {
            Some(Halt::Cancelled)
        } else if limit >= left {
            Some(Halt::Deadline)
        } else {
            None
        };
        Ok((result, halt))
    }

    pub async fn start(
        &self,
        source: &Instrumented,
        test_files: &[PathBuf],
        active: u32,
        limit: Duration,
    ) -> Result<Start, Halt> {
        let (project, sandbox) = (self.ctx.project, self.ctx.sandbox);
        let (result, halt) = self
            .limited(limit, async |token| {
                Session::start(project, sandbox, source, test_files, active, token).await
            })
            .await?;
        Ok(match result {
            Ok(session) => Start::Ready(Box::new(session)),
            Err(SessionError::Stopped { .. }) => match halt {
                Some(halt) => return Err(halt),
                None => Start::TimedOut,
            },
            Err(SessionError::Collect { text, places }) => Start::Broken { text, places },
            Err(error @ SessionError::Ended { .. }) => Start::Broken {
                text: error.to_string(),
                places: Vec::new(),
            },
            Err(error) => Start::Failed(error.to_string()),
        })
    }

    pub async fn run(&self, session: &Session, job: Job, limit: Duration) -> Result<Ended, Halt> {
        let (end, halt) = self
            .limited(limit, async |token| session.run(job, token).await)
            .await?;
        Ok(match end {
            JobEnd::Done(result) => Ended::Done(result),
            JobEnd::Died { at, .. } => Ended::Died(at),
            JobEnd::Failed { .. } => Ended::Failed,
            JobEnd::Stopped { at } => match halt {
                Some(halt) => return Err(halt),
                None => Ended::TimedOut(at),
            },
        })
    }
}

/// A place where jobs run one after the other, with the session they share. Opening a new
/// session closes the last one, because each takes the memory of the whole project.
pub struct Lane<'a> {
    env: &'a Env<'a>,
    /// What the audited file is in the sandbox: with switches, or as it was.
    source: &'a Instrumented,
    session: Option<Box<Session>>,
    /// What the session was started with, to start it again when pytest is gone.
    files: Vec<PathBuf>,
    /// The tests pytest collected from `files`, in its order.
    tests: Vec<String>,
    /// A session has ended without cleaning up, most often while it started, and no other
    /// one has started since. It can have left something behind, such as a lock, that stops
    /// the next one.
    after_broken_session: bool,
    /// The same for a job of which the process was ended halfway: a test that did not clean
    /// up can make the next one fail. The second is how it was before the last job.
    after_broken_job: bool,
    last_job_was_after_one: bool,
}

/// How opening a session for a group of files went.
pub enum Open {
    /// With the files that were skipped because they cannot be loaded.
    Ready {
        skipped: Vec<PathBuf>,
    },
    Broken {
        text: String,
    },
    TimedOut,
}

impl<'a> Lane<'a> {
    pub fn new(env: &'a Env<'a>, source: &'a Instrumented) -> Lane<'a> {
        Lane {
            env,
            source,
            session: None,
            files: Vec::new(),
            tests: Vec::new(),
            after_broken_session: false,
            after_broken_job: false,
            last_job_was_after_one: false,
        }
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn tests(&self) -> &[String] {
        &self.tests
    }

    /// Starts a session with nothing active, all attempts together within `limit`. With
    /// `skip_broken` it tries again without the files pytest names as broken. Unless it is
    /// `Ready`, the lane keeps the files it had.
    pub async fn open(
        &mut self,
        files: &[PathBuf],
        limit: Duration,
        skip_broken: bool,
    ) -> Result<Open, Halt> {
        self.close().await;
        let began = Instant::now();
        let mut kept = files.to_vec();
        let mut skipped = Vec::new();
        loop {
            let limit = limit.saturating_sub(began.elapsed());
            let (text, places) = match self.env.start(self.source, &kept, 0, limit).await? {
                Start::Ready(session) => {
                    self.tests = session.tests().to_vec();
                    self.session = Some(session);
                    self.files = kept;
                    self.after_broken_session = false;
                    return Ok(Open::Ready { skipped });
                }
                Start::TimedOut => return Ok(Open::TimedOut),
                Start::Failed(text) => return Ok(Open::Broken { text }),
                Start::Broken { text, places } => (text, places),
            };
            let (broken, rest): (Vec<_>, Vec<_>) = kept.into_iter().partition(|file| {
                places.iter().any(|place| {
                    self.env
                        .in_sandbox(file)
                        .starts_with(self.env.file_of(place))
                })
            });
            // Without any file pytest would choose for itself.
            if !skip_broken || broken.is_empty() || rest.is_empty() {
                return Ok(Open::Broken { text });
            }
            skipped.extend(broken);
            kept = rest;
        }
    }

    /// The session, started again when pytest is gone. `None` when that does not work.
    async fn session(&mut self) -> Result<Option<&Session>, Halt> {
        if self.session.as_ref().is_none_or(|session| session.ended()) {
            let files = self.files.clone();
            match self.open(&files, self.env.left(), false).await? {
                Open::Ready { .. } => {}
                Open::Broken { .. } | Open::TimedOut => return Ok(None),
            }
        }
        Ok(self.session.as_deref())
    }

    /// Starts a session of its own for a mutant, on the files of this lane. These have
    /// loaded with nothing active, so when they now do not, that is the work of the mutant.
    /// `None` when it can also be what an earlier mutant has left behind.
    pub async fn start_with(
        &mut self,
        mutant: u32,
        limit: Duration,
    ) -> Result<Option<Start>, Halt> {
        // Two sessions can be in each other's way, such as with a fixed port.
        self.close().await;
        let start = self
            .env
            .start(self.source, &self.files, mutant, limit)
            .await?;
        match start {
            Start::Ready(_) => self.after_broken_session = false,
            Start::Failed(_) => {}
            Start::Broken { .. } | Start::TimedOut if self.after_broken_session => {
                if self.session().await?.is_none() {
                    return Ok(None);
                }
                self.close().await;
            }
            Start::Broken { .. } | Start::TimedOut => self.after_broken_session = true,
        }
        Ok(Some(start))
    }

    /// Runs one job in the shared session.
    pub async fn run(&mut self, job: Job, limit: Duration) -> Result<Ended, Halt> {
        let env = self.env;
        let end = match self.session().await? {
            Some(session) => env.run(session, job, limit).await?,
            None => Ended::Failed,
        };
        self.note_end(&end);
        Ok(end)
    }

    /// For every job that has run, also when that was in another session than this lane's.
    pub fn note_end(&mut self, end: &Ended) {
        self.last_job_was_after_one = self.after_broken_job;
        self.after_broken_job |= matches!(end, Ended::Died(_) | Ended::TimedOut(_));
    }

    /// Whether it was the mutant that made `test` go wrong in the last job. After a job that
    /// ended halfway the test has to show first that it still passes with nothing active.
    pub async fn is_sure_of(&mut self, test: &str, limit: Duration) -> Result<bool, Halt> {
        if !self.last_job_was_after_one {
            return Ok(true);
        }
        let job = Job {
            active: 0,
            tests: vec![test.to_string()],
            stop_at_first_failure: true,
        };
        let end = self.run(job, limit).await?;
        let passes = matches!(&end, Ended::Done(result) if result.tests.iter().all(|t| t.passed));
        self.after_broken_job = !passes;
        Ok(passes)
    }

    pub async fn close(&mut self) {
        if let Some(session) = self.session.take() {
            self.close_own(session).await;
        }
    }

    /// Closes a session that `start_with` gave.
    pub async fn close_own(&mut self, session: Box<Session>) {
        self.after_broken_session |= !session.close_or_stop(&self.env.stop).await;
    }
}

impl Env<'_> {
    pub fn in_sandbox(&self, file: &std::path::Path) -> PathBuf {
        self.ctx.sandbox.path_of(&self.ctx.project.root.join(file))
    }

    /// The file or folder in the sandbox that a test id starts with.
    pub fn file_of(&self, test: &str) -> PathBuf {
        let place = test.split("::").next().unwrap_or(test);
        self.ctx.sandbox.root().join(place)
    }
}
