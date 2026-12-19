//! The limits that hold for everything an audit runs, in every language: the time of the
//! audit, the memory of the machine, and the person who stops it.

use super::Failure;
use crate::limits::{Machine, Process, Slot, Starved, Waiting, Watch};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Why something was stopped before its own limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Halt {
    /// The time of the whole audit is up.
    Deadline,
    /// There was not enough memory for it.
    Memory,
    /// The audit cannot go on.
    Failed(Failure),
}

pub struct Bounds<'a> {
    pub stop: CancellationToken,
    pub watch: Watch<'a>,
    deadline: Instant,
    /// Milliseconds at the end that are kept for the final checks.
    kept_free: AtomicU64,
    /// What could not be ended when a session was closed.
    left: Mutex<Vec<Process>>,
}

impl<'a> Bounds<'a> {
    pub fn new(
        deadline: Instant,
        machine: &'a (dyn Fn() -> Machine + Sync),
        stop: CancellationToken,
    ) -> Bounds<'a> {
        Bounds {
            stop,
            watch: Watch::new(machine),
            deadline,
            kept_free: AtomicU64::new(0),
            left: Mutex::default(),
        }
    }

    /// From now on the time is up this long before the deadline.
    pub fn keep_free(&self, time: Duration) {
        let millis = u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        self.kept_free.store(millis, Ordering::Relaxed);
    }

    /// The time until the deadline, without what is kept free.
    pub fn left(&self) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(Duration::from_millis(
                self.kept_free.load(Ordering::Relaxed),
            ))
    }

    /// These processes of the tests could not be ended.
    pub fn note_left(&self, processes: Vec<Process>) {
        self.left.lock().unwrap().extend(processes);
    }

    /// The failure when a process of the tests could not be ended.
    pub fn check_left(&self) -> Result<(), Failure> {
        let processes = self.left.lock().unwrap().clone();
        if processes.is_empty() {
            Ok(())
        } else {
            Err(Failure::StillRunning { processes })
        }
    }

    /// Runs `work`, which must end soon after its token is cancelled. `Run::halt` tells when
    /// that was not at its own limit. `waits` is the process that it runs in, if there is one,
    /// and what that did before.
    pub async fn limited<T>(
        &self,
        limit: Duration,
        waits: Option<(libc::pid_t, Waiting)>,
        work: impl AsyncFnOnce(CancellationToken, &Slot<'_>) -> T,
    ) -> Result<Run<T>, Halt> {
        let cancelled = || Halt::Failed(Failure::Cancelled);
        if self.stop.is_cancelled() {
            return Err(cancelled());
        }
        if self.left().is_zero() {
            return Err(Halt::Deadline);
        }
        let token = self.stop.child_token();
        let (root, waiting) = waits.map_or_else(
            || (None, Waiting::default()),
            |(root, waiting)| (Some(root), waiting),
        );
        let slot = self.watch.enter(root, waiting, token.clone());
        let mut halt = None;
        let result = {
            let work = work(token.clone(), &slot);
            tokio::pin!(work);
            tokio::select! {
                biased;
                result = &mut work => result,
                at_end = self.time_up(limit, &slot) => {
                    halt = at_end;
                    token.cancel();
                    work.await
                }
            }
        };
        if self.stop.is_cancelled() {
            halt = Some(cancelled());
        } else if slot.stopped() {
            halt = Some(Halt::Memory);
        }
        Ok(Run {
            result,
            halt,
            others_ran: slot.others_ran(),
            used: slot.most_used(),
        })
    }

    /// Waits for `limit` or the deadline. What is kept free can grow while other workers go
    /// on, so it looks again now and then. Time in which other programs kept the work from
    /// running does not count for `limit`: a mutant that is slow only because of them would be
    /// taken for one that never ends, and so a weak spot for one that the tests notice.
    async fn time_up(&self, limit: Duration, slot: &Slot<'_>) -> Option<Halt> {
        let began = Instant::now();
        let mut starved = Starved::new(&slot.pids());
        loop {
            let limit = limit + starved.so_far(&slot.pids());
            let (rest, left) = (limit.saturating_sub(began.elapsed()), self.left());
            if left.is_zero() {
                return Some(Halt::Deadline);
            }
            if rest.is_zero() {
                return None;
            }
            tokio::time::sleep(rest.min(left).min(Duration::from_millis(250))).await;
        }
    }
}

/// What came of `Bounds::limited`.
pub struct Run<T> {
    pub result: T,
    /// Why it was stopped, `None` also when that was at its own limit.
    pub halt: Option<Halt>,
    pub others_ran: bool,
    /// The most memory it was seen to use, above what its process had used before.
    pub used: u64,
}
