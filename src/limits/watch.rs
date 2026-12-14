//! Watches the memory of everything that runs, and stops a job before the machine runs out.

use super::processes::{Info, Lister, Processes, below, exact_memory};
use super::{Machine, ceiling, must_stop_one};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How often the jobs are looked at. One that fills memory can take several GB per second.
const JOBS_EVERY: Duration = Duration::from_millis(50);
/// How often the machine is looked at, which also has other programs.
const MACHINE_EVERY: Duration = Duration::from_millis(500);

/// Knows what runs now, over all workers.
pub struct Watch<'a> {
    machine: &'a (dyn Fn() -> Machine + Sync),
    running: Mutex<Running>,
    /// The most that a job without a mutant has used.
    peak: AtomicU64,
}

#[derive(Default)]
struct Running {
    last: u64,
    jobs: BTreeMap<u64, Watched>,
    /// How many times the machine was in danger while several jobs ran.
    in_danger: usize,
}

struct Watched {
    /// The pytest process, `None` while it has not been started.
    pytest: Option<libc::pid_t>,
    /// What pytest used before this job.
    before: u64,
    ceiling: u64,
    /// There was already too little memory when it started.
    began_low: bool,
    used: u64,
    stop: CancellationToken,
    stopped: bool,
    others_ran: bool,
}

/// A place among what runs, until it is dropped.
pub struct Slot<'a> {
    running: &'a Mutex<Running>,
    number: u64,
}

impl<'a> Watch<'a> {
    pub fn new(machine: &'a (dyn Fn() -> Machine + Sync)) -> Watch<'a> {
        Watch {
            machine,
            running: Mutex::default(),
            peak: AtomicU64::new(0),
        }
    }

    pub fn machine(&self) -> Machine {
        (self.machine)()
    }

    /// Notes what a job without a mutant has used.
    pub fn note_peak(&self, bytes: u64) {
        self.peak.fetch_max(bytes, Ordering::Relaxed);
    }

    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    /// Something starts now that `stop` ends. `before` is what `pytest` uses without it.
    pub fn enter(
        &self,
        pytest: Option<libc::pid_t>,
        before: u64,
        stop: CancellationToken,
    ) -> Slot<'_> {
        let machine = self.machine();
        let mut running = lock(&self.running);
        for other in running.jobs.values_mut() {
            other.others_ran = true;
        }
        let others = running.jobs.len();
        running.last += 1;
        let number = running.last;
        running.jobs.insert(
            number,
            Watched {
                pytest,
                before,
                ceiling: ceiling(&machine, others + 1, self.peak()),
                began_low: must_stop_one(&machine),
                used: 0,
                stop,
                stopped: false,
                others_ran: others > 0,
            },
        );
        Slot {
            running: &self.running,
            number,
        }
    }

    /// How many workers should have stopped because the machine was in danger.
    pub fn in_danger(&self) -> usize {
        lock(&self.running).in_danger
    }

    /// Watches until it is dropped.
    pub async fn run(&self) {
        let mut lister = Lister::default();
        let mut looked_at_machine = Instant::now();
        loop {
            tokio::time::sleep(JOBS_EVERY).await;
            self.look_at_jobs(&mut lister);
            if looked_at_machine.elapsed() >= MACHINE_EVERY {
                looked_at_machine = Instant::now();
                self.look_at_machine();
            }
        }
    }

    fn look_at_jobs(&self, lister: &mut Lister) {
        let mut running = lock(&self.running);
        let roots: Vec<_> = running.jobs.values().filter_map(|job| job.pytest).collect();
        if roots.is_empty() {
            return;
        }
        let processes = lister.list(&roots);
        for job in running.jobs.values_mut() {
            let Some(pytest) = job.pytest else { continue };
            let pids = tree(processes, pytest);
            job.used = resident(processes, &pids).saturating_sub(job.before);
            if job.used > job.ceiling && !job.stopped {
                // Processes that a test has forked share most of their memory, and were
                // counted as if they did not.
                job.used = exact_memory(processes, &pids).saturating_sub(job.before);
                if job.used > job.ceiling {
                    job.end();
                }
            }
        }
    }

    fn look_at_machine(&self) {
        let machine = self.machine();
        let mut running = lock(&self.running);
        // What was stopped has to be gone before the memory says anything.
        if !must_stop_one(&machine) || running.jobs.values().any(|job| job.stopped) {
            return;
        }
        let alone = running.jobs.len() == 1;
        let largest = running.jobs.values_mut().max_by_key(|job| job.used);
        // One job may always start. Its ceiling holds in any case.
        let Some(job) = largest.filter(|job| !(alone && job.began_low)) else {
            return;
        };
        job.end();
        if !alone {
            running.in_danger += 1;
        }
    }
}

impl Watched {
    fn end(&mut self) {
        self.stopped = true;
        self.stop.cancel();
    }
}

impl Slot<'_> {
    pub fn set_pytest(&self, pid: libc::pid_t) {
        self.with(|job| job.pytest = Some(pid));
    }

    /// Whether it was stopped for its memory.
    pub fn stopped(&self) -> bool {
        self.with(|job| job.stopped)
    }

    /// Whether anything else ran in the meantime.
    pub fn others_ran(&self) -> bool {
        self.with(|job| job.others_ran)
    }

    fn with<T>(&self, use_job: impl FnOnce(&mut Watched) -> T) -> T {
        let mut running = lock(self.running);
        use_job(
            running
                .jobs
                .get_mut(&self.number)
                .expect("only `drop` removes it"),
        )
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        lock(self.running).jobs.remove(&self.number);
    }
}

fn lock(running: &Mutex<Running>) -> MutexGuard<'_, Running> {
    running.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `pytest` and everything below it use now. Blocking.
pub fn memory_of(pytest: libc::pid_t) -> u64 {
    let mut lister = Lister::default();
    let processes = lister.list(&[pytest]);
    resident(processes, &tree(processes, pytest))
}

fn tree(processes: &Processes, pytest: libc::pid_t) -> Vec<libc::pid_t> {
    let mut pids: Vec<_> = below(processes, pytest).into_iter().collect();
    pids.push(pytest);
    pids
}

fn resident(processes: &Processes, pids: &[libc::pid_t]) -> u64 {
    let infos = pids.iter().filter_map(|pid| processes.get(pid));
    infos
        .filter(|info: &&Info| !info.ended)
        .map(|info| info.resident)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    const MB: u64 = 1024 * 1024;

    fn machine(available: u64) -> Machine {
        Machine {
            cores: 8,
            total: 8192 * MB,
            available,
        }
    }

    fn set_used(slot: &Slot, used: u64) {
        slot.with(|job| job.used = used);
    }

    #[test]
    fn largest_job_stops_and_then_the_memory_is_awaited() {
        let available = AtomicU64::new(4000 * MB);
        let now = || machine(available.load(Ordering::Relaxed));
        let watch = Watch::new(&now);
        let small = watch.enter(None, 0, CancellationToken::new());
        assert!(!small.others_ran());
        let token = CancellationToken::new();
        let large = watch.enter(None, 0, token.clone());
        assert!(small.others_ran() && large.others_ran());
        set_used(&small, 10 * MB);
        set_used(&large, 20 * MB);
        watch.look_at_machine();
        assert!(!large.stopped());

        available.store(100 * MB, Ordering::Relaxed);
        watch.look_at_machine();
        assert!(large.stopped() && token.is_cancelled());
        watch.look_at_machine();
        assert!(!small.stopped(), "the other one is still ending");
        assert_eq!(watch.in_danger(), 1);

        // The memory did not come back, so the last one goes as well.
        drop(large);
        watch.look_at_machine();
        assert!(small.stopped());
        assert_eq!(watch.in_danger(), 1, "there is no worker to give up");
    }

    #[test]
    fn one_job_may_always_start() {
        let now = || machine(0);
        let watch = Watch::new(&now);
        let only = watch.enter(None, 0, CancellationToken::new());
        watch.look_at_machine();
        assert!(!only.stopped());
        let second = watch.enter(None, 0, CancellationToken::new());
        watch.look_at_machine();
        assert!(only.stopped() || second.stopped());
    }
}
