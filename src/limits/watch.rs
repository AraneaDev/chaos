//! Watches the memory of everything that runs, and stops a job before the machine runs out.

use super::processes::{Info, Lister, Process, Processes, below, below_without, exact_memory};
use super::{Machine, end_tree, least_ceiling, must_stop_one};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// How often the jobs and the machine are looked at. Four jobs that each take 3 GB per
/// second get 600 MB in this time, more than what has to stay free.
const USUAL_PAUSE: Duration = Duration::from_millis(50);
/// The same once there is less than `NEAR` left to give away. Then they get 120 MB.
const SHORT_PAUSE: Duration = Duration::from_millis(10);
const NEAR: u64 = 2 * 1024 * 1024 * 1024;

/// How long to wait before another job is stopped that needs no more than usual.
const STOP_USUAL_EVERY: Duration = Duration::from_millis(500);

fn pause(machine: &Machine) -> Duration {
    if machine.to_give_away() < NEAR {
        SHORT_PAUSE
    } else {
        USUAL_PAUSE
    }
}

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
    /// How many times there was too little memory for jobs that need no more than usual, or
    /// for the whole machine, while several ran.
    too_many: usize,
    /// When a job was last stopped that needed no more than usual.
    usual_stopped: Option<Instant>,
}

struct Watched {
    /// The pytest process, `None` while it has not been started.
    pytest: Option<libc::pid_t>,
    /// The same, for when its id can have been given to another one.
    loading: Option<Process>,
    waiting: Waiting,
    /// The machine was critical when it started, and has been since. One job may always
    /// start, so that alone is no reason to stop it.
    began_critical: bool,
    /// In how many looks in a row the machine was critical while this ran alone.
    critical_alone: u32,
    used: u64,
    /// The highest that `used` has been.
    most: u64,
    /// `used` was measured in the exact way.
    exact: bool,
    /// What is below pytest and did not wait there before this job.
    processes: Vec<Process>,
    stop: CancellationToken,
    stopped: bool,
    others_ran: bool,
    /// `Some` for an import in the background, which is watched for its memory and is no
    /// job. True while it still imports: that is load, as another job is.
    importing: Option<Arc<AtomicBool>>,
}

/// A session that waits for a job.
#[derive(Debug, Clone, Default)]
pub struct Waiting {
    /// What pytest and everything it started use.
    memory: u64,
    /// What it started while loading, which a job must leave alone. `None` while it still
    /// loads.
    helpers: Option<HashSet<libc::pid_t>>,
}

impl Waiting {
    /// Blocking.
    pub fn look(pytest: libc::pid_t) -> Waiting {
        let mut lister = Lister::default();
        let processes = lister.list(&[pytest]);
        let helpers = below(processes, pytest);
        Waiting {
            memory: resident(processes, helpers.iter().chain([&pytest])),
            helpers: Some(helpers),
        }
    }

    pub fn memory(&self) -> u64 {
        self.memory
    }

    /// How many processes it had started and kept running.
    pub fn helpers(&self) -> usize {
        self.helpers.as_ref().map_or(0, HashSet::len)
    }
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

    /// Something starts now that `stop` ends, in a session that was `waiting`.
    pub fn enter(
        &self,
        pytest: Option<libc::pid_t>,
        waiting: Waiting,
        stop: CancellationToken,
    ) -> Slot<'_> {
        self.add(pytest, waiting, stop, None)
    }

    /// An import in the background that `stop` ends. It is watched for its memory as a job
    /// is, and stopped before any job, since it only saves time. It counts as another job
    /// only while `importing`: a job that ran beside another is tried again, and something
    /// that stays for a whole phase would then make every job of that phase uncertain.
    pub fn enter_for_memory(
        &self,
        stop: CancellationToken,
        importing: Arc<AtomicBool>,
    ) -> Slot<'_> {
        self.add(None, Waiting::default(), stop, Some(importing))
    }

    fn add(
        &self,
        pytest: Option<libc::pid_t>,
        waiting: Waiting,
        stop: CancellationToken,
        importing: Option<Arc<AtomicBool>>,
    ) -> Slot<'_> {
        let began_critical = self.machine().is_critical();
        let mut running = lock(&self.running);
        let is_load = importing
            .as_ref()
            .is_none_or(|flag| flag.load(Ordering::Relaxed));
        let mut others = 0;
        for other in running.jobs.values_mut().filter(|job| job.is_load()) {
            other.others_ran |= is_load;
            others += 1;
        }
        running.last += 1;
        let number = running.last;
        running.jobs.insert(
            number,
            Watched {
                pytest,
                loading: None,
                waiting,
                began_critical,
                critical_alone: 0,
                used: 0,
                most: 0,
                exact: false,
                processes: Vec::new(),
                stop,
                stopped: false,
                others_ran: importing.is_none() && others > 0,
                importing,
            },
        );
        Slot {
            running: &self.running,
            number,
        }
    }

    /// How many workers should have stopped because there is no memory for so many.
    pub fn too_many(&self) -> usize {
        lock(&self.running).too_many
    }

    /// Watches until it is dropped.
    pub async fn run(&self) {
        let mut lister = Lister::default();
        let mut measured = Instant::now();
        loop {
            let machine = self.machine();
            // Asking for the memory of the machine is cheap, listing the processes less so.
            if measured.elapsed() >= USUAL_PAUSE || must_stop_one(&machine) {
                measured = Instant::now();
                self.measure(&mut lister);
            }
            self.decide(&machine, |job| job.measure_exactly(&mut lister));
            tokio::time::sleep(pause(&machine)).await;
        }
    }

    fn measure(&self, lister: &mut Lister) {
        let mut running = lock(&self.running);
        let roots: Vec<_> = running.jobs.values().filter_map(|job| job.pytest).collect();
        if roots.is_empty() {
            return;
        }
        let processes = lister.list(&roots);
        for job in running.jobs.values_mut() {
            job.measure(processes);
        }
    }

    /// Stops jobs, with what is known about them now. All together they may use what they
    /// have and what the machine can still give away, and each an equal part of that. The
    /// parts follow what the other jobs and other programs do.
    fn decide(&self, machine: &Machine, mut measure_exactly: impl FnMut(&mut Watched)) {
        let usual = least_ceiling(self.peak());
        let mut running = lock(&self.running);
        let Running {
            jobs,
            usual_stopped,
            too_many,
            ..
        } = &mut *running;
        let used: u64 = jobs.values().map(|job| job.used).sum();
        // Below what has to stay free this is less than they use now.
        let budget = (machine.available.saturating_add(used)).saturating_sub(machine.threshold());
        // Nobody knows how soon the memory of stopped jobs comes back. When half of what has
        // to stay free is gone, waiting for that takes too long. Then everything stops that
        // does not run alone.
        let critical = machine.is_critical();

        // Also when the others are still ending, but not a stopped import: it is no worker.
        let together = jobs.values().filter(|job| !job.stopped_import()).count() > 1;
        // Until its memory is back.
        let mut some_stopped = jobs.values().any(|job| job.stopped && job.used > 0);
        let mut one_less = false;
        let mut left: Vec<&mut Watched> = jobs.values_mut().filter(|job| !job.stopped).collect();
        left.sort_by_key(|job| job.used);
        for job in &mut left {
            job.began_critical &= critical;
            let counts = critical && !together && !job.began_critical;
            job.critical_alone = if counts { job.critical_alone + 1 } else { 0 };
        }
        while let Some(largest) = left.pop() {
            if largest.critical_alone >= 2 {
                // The machine comes first, whatever this job normally needs. Once can be a
                // short dip.
                largest.end();
                break;
            }
            let count = left.len() + 1;
            let part = budget / count as u64;
            if critical && together {
                if stop_import_instead(&mut left, largest) {
                    break;
                }
                // Also those that still use little: four of them together can take what is
                // left before any of them looks suspicious.
                largest.end();
                some_stopped = true;
                one_less |= largest.importing.is_none();
                continue;
            }
            if largest.used <= usual {
                // Stopping a job that needs no more than the tests do hardly helps, and it
                // can be another program that takes the memory for a moment. So only one at
                // a time, and the last one only when the machine is critical.
                let wait = usual_stopped.is_some_and(|at| at.elapsed() < STOP_USUAL_EVERY);
                if largest.used > part && count > 1 && !some_stopped && !wait {
                    if stop_import_instead(&mut left, largest) {
                        break;
                    }
                    *usual_stopped = Some(Instant::now());
                    largest.end();
                    one_less |= largest.importing.is_none();
                }
                break;
            }
            let ceiling = match count {
                1 if critical => usual,
                1 => part.max(usual),
                _ => part,
            };
            if largest.used <= ceiling {
                break;
            }
            if !critical && !largest.exact {
                measure_exactly(largest);
                if largest.used <= ceiling {
                    continue;
                }
            }
            if stop_import_instead(&mut left, largest) {
                break;
            }
            largest.end();
            some_stopped = true;
            one_less |= count > 1 && must_stop_one(machine) && largest.importing.is_none();
        }
        *too_many += usize::from(one_less);
    }
}

/// Stops an import of `left` in place of `job`, when there is one: that costs only time,
/// and stopping the job would give it another outcome than without the import. Its memory
/// is then awaited before anything else is stopped.
fn stop_import_instead(left: &mut Vec<&mut Watched>, job: &Watched) -> bool {
    if job.importing.is_some() {
        return false;
    }
    let Some(at) = left.iter().position(|other| other.importing.is_some()) else {
        return false;
    };
    left.remove(at).end();
    true
}

impl Watched {
    /// Whether it is load beside the jobs, for which a job is tried again.
    fn is_load(&self) -> bool {
        (self.importing.as_ref()).is_none_or(|flag| flag.load(Ordering::Relaxed))
    }

    fn stopped_import(&self) -> bool {
        self.importing.is_some() && self.stopped
    }

    fn measure(&mut self, processes: &Processes) {
        let Some(pytest) = self.pytest else { return };
        let all = below(processes, pytest);
        let used = resident(processes, all.iter().chain([&pytest]));
        self.used = used.saturating_sub(self.waiting.memory);
        self.most = self.most.max(self.used);
        self.exact = false;
        if let Some(helpers) = &self.waiting.helpers {
            let own = below_without(processes, pytest, helpers).into_iter();
            let process = |pid| {
                let start = processes[&pid].start;
                Process { pid, start }
            };
            self.processes = own.map(process).collect();
        }
    }

    /// Processes that a test has forked share most of their memory, and are first counted as
    /// if they did not.
    fn measure_exactly(&mut self, lister: &mut Lister) {
        let Some(pytest) = self.pytest else { return };
        let processes = lister.known();
        let mut pids: Vec<_> = below(processes, pytest).into_iter().collect();
        pids.push(pytest);
        self.used = exact_memory(processes, &pids).saturating_sub(self.waiting.memory);
        self.exact = true;
    }

    fn end(&mut self) {
        self.stopped = true;
        self.stop.cancel();
        // pytest ends the rest of the job, but it may take a while before it gets to that.
        for process in &self.processes {
            process.kill();
        }
        if let Some(pytest) = self.loading {
            // It may not react for seconds. This can take a moment.
            std::thread::spawn(move || {
                if Process::with_id(pytest.pid) == Some(pytest) {
                    end_tree(pytest.pid);
                }
            });
        }
    }
}

impl Slot<'_> {
    /// A session that is loading has got its process.
    pub fn set_pytest(&self, pid: libc::pid_t) {
        self.with(|job| {
            job.pytest = Some(pid);
            job.loading = Process::with_id(pid);
        });
    }

    /// Whether it was stopped for its memory.
    pub fn stopped(&self) -> bool {
        self.with(|job| job.stopped)
    }

    /// The most memory it was seen to use, as far as the watch has looked.
    pub fn most_used(&self) -> u64 {
        self.with(|job| job.most)
    }

    /// The same since this was last called.
    pub fn take_most_used(&self) -> u64 {
        self.with(|job| std::mem::take(&mut job.most))
    }

    /// The processes of the job as last listed, a moment ago, and pytest itself.
    pub fn pids(&self) -> Vec<libc::pid_t> {
        self.with(|job| {
            let own = job.processes.iter().map(|process| process.pid);
            own.chain(job.pytest).collect()
        })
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

fn resident<'a>(processes: &Processes, pids: impl Iterator<Item = &'a libc::pid_t>) -> u64 {
    let infos = pids.filter_map(|pid| processes.get(pid));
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
        let small = watch.enter(None, Waiting::default(), CancellationToken::new());
        assert!(!small.others_ran());
        let token = CancellationToken::new();
        let large = watch.enter(None, Waiting::default(), token.clone());
        assert!(small.others_ran() && large.others_ran());
        set_used(&small, 10 * MB);
        set_used(&large, 900 * MB);
        watch.decide(&watch.machine(), |_| {});
        assert!(!large.stopped());

        available.store(400 * MB, Ordering::Relaxed);
        watch.decide(&watch.machine(), |_| {});
        assert!(large.stopped() && token.is_cancelled());
        watch.decide(&watch.machine(), |_| {});
        assert!(!small.stopped(), "the other one is still ending");
        assert_eq!(watch.too_many(), 1);

        // The memory did not come back. The last one goes on while it needs no more than the
        // tests themselves, because stopping it would not help.
        drop(large);
        watch.decide(&watch.machine(), |_| {});
        assert!(!small.stopped());
        set_used(&small, 300 * MB);
        watch.decide(&watch.machine(), |_| {});
        assert!(small.stopped());
        assert_eq!(watch.too_many(), 1, "there is no worker to give up");
    }

    #[test]
    fn import_counts_as_another_job_only_while_it_imports_and_is_still_stopped() {
        let now = || machine(4000 * MB);
        let watch = Watch::new(&now);
        let token = CancellationToken::new();
        let importing = Arc::new(AtomicBool::new(true));
        let import = watch.enter_for_memory(token.clone(), importing.clone());
        let job = watch.enter(None, Waiting::default(), CancellationToken::new());
        assert!(job.others_ran(), "while it imports it is load");
        drop(job);
        let job = watch.enter(None, Waiting::default(), CancellationToken::new());
        drop(watch.enter_for_memory(CancellationToken::new(), importing.clone()));
        assert!(job.others_ran(), "also when it comes after the job");
        drop(job);

        importing.store(false, Ordering::Relaxed);
        let job = watch.enter(None, Waiting::default(), CancellationToken::new());
        assert!(
            !job.others_ran(),
            "once it waits a job beside it runs alone"
        );
        drop(job);
        let job = watch.enter(None, Waiting::default(), CancellationToken::new());
        let idle = Arc::new(AtomicBool::new(false));
        drop(watch.enter_for_memory(CancellationToken::new(), idle));
        assert!(!job.others_ran(), "nor when it comes after the job");
        let second = watch.enter(None, Waiting::default(), CancellationToken::new());
        assert!(
            job.others_ran() && second.others_ran(),
            "two jobs still count"
        );
        drop((job, second));

        set_used(&import, 900 * MB);
        watch.decide(&machine(400 * MB), |_| {});
        assert!(import.stopped() && token.is_cancelled());
    }

    #[test]
    fn import_is_stopped_before_a_job_that_needs_more() {
        // Each fits, together they do not.
        let now = || machine(462 * MB);
        let watch = Watch::new(&now);
        let token = CancellationToken::new();
        let import = watch.enter_for_memory(token.clone(), Arc::new(AtomicBool::new(true)));
        let job = watch.enter(None, Waiting::default(), CancellationToken::new());
        set_used(&import, 100 * MB);
        set_used(&job, 200 * MB);
        watch.decide(&watch.machine(), |_| {});
        assert!(import.stopped() && token.is_cancelled());
        assert!(!job.stopped());
        assert_eq!(watch.too_many(), 0, "the import is no worker");
        watch.decide(&watch.machine(), |_| {});
        assert!(!job.stopped(), "its memory is awaited");

        // Its process has ended, and a stopped import does not make the job one of several.
        set_used(&import, 0);
        watch.decide(&machine(200 * MB), |_| {});
        assert!(!job.stopped(), "alone, once critical is a short dip");
        assert_eq!(watch.too_many(), 0);
    }

    #[test]
    fn one_job_may_always_start() {
        let now = || machine(0);
        let watch = Watch::new(&now);
        let only = watch.enter(None, Waiting::default(), CancellationToken::new());
        watch.decide(&watch.machine(), |_| {});
        assert!(!only.stopped());
        let second = watch.enter(None, Waiting::default(), CancellationToken::new());
        set_used(&only, MB);
        set_used(&second, MB);
        watch.decide(&machine(400 * MB), |_| {});
        assert!(only.stopped() != second.stopped());
    }

    #[test]
    fn ceilings_follow_what_is_available() {
        let now = || machine(0);
        let watch = Watch::new(&now);
        watch.note_peak(100 * MB);
        let enter = || watch.enter(None, Waiting::default(), CancellationToken::new());
        let (one, two) = (enter(), enter());
        set_used(&one, 900 * MB);
        set_used(&two, 100 * MB);
        // 1000 MB to give away and 1000 MB in use: 1000 MB for each.
        watch.decide(&machine(1512 * MB), |_| {});
        assert!(!one.stopped());
        // Another program has taken 900 MB. Nothing was stopped for using too much before.
        watch.decide(&machine(612 * MB), |_| {});
        assert!(one.stopped() && !two.stopped());
        assert_eq!(watch.too_many(), 0, "it used more than the tests need");
    }

    #[test]
    fn four_jobs_never_get_more_than_there_is_together() {
        let now = || machine(0);
        let watch = Watch::new(&now);
        // Twice the peak for each would be 800 MB, and there are 500 MB.
        watch.note_peak(100 * MB);
        let slots: Vec<Slot> = (0..4)
            .map(|_| watch.enter(None, Waiting::default(), CancellationToken::new()))
            .collect();
        for slot in &slots {
            set_used(slot, 90 * MB);
        }
        set_used(&slots[0], 130 * MB);
        watch.decide(&machine(612 * MB), |_| {});
        let stopped: Vec<bool> = slots.iter().map(Slot::stopped).collect();
        assert_eq!(stopped, [true, false, false, false]);
        assert_eq!(watch.too_many(), 1, "there is no room for so many");
    }

    /// Whether a job that uses little and runs alone is stopped at each of these looks, with
    /// so much available when it starts and then.
    fn small_job_alone(at_start: u64, looks: &[u64]) -> Vec<bool> {
        let now = || machine(at_start * MB);
        let watch = Watch::new(&now);
        watch.note_peak(100 * MB);
        let only = watch.enter(None, Waiting::default(), CancellationToken::new());
        set_used(&only, 50 * MB);
        let look = |available: &u64| {
            watch.decide(&machine(available * MB), |_| {});
            only.stopped()
        };
        looks.iter().map(look).collect()
    }

    #[test]
    fn job_alone_stops_when_the_machine_is_critical_twice() {
        assert_eq!(small_job_alone(4000, &[255, 255]), [false, true]);
        // A short dip, more than once.
        assert_eq!(small_job_alone(4000, &[0, 300, 0, 300]), [false; 4]);
        // Too little, but not critical.
        assert_eq!(small_job_alone(4000, &[256, 256, 256]), [false; 3]);
    }

    #[test]
    fn job_that_starts_on_a_critical_machine_goes_on_until_it_was_better() {
        assert_eq!(small_job_alone(0, &[0, 0, 0]), [false; 3]);
        assert_eq!(
            small_job_alone(0, &[0, 300, 0, 0]),
            [false, false, false, true]
        );
    }

    #[test]
    fn single_job_that_grows_is_stopped() {
        let now = || machine(0);
        let watch = Watch::new(&now);
        watch.note_peak(100 * MB);
        let only = watch.enter(None, Waiting::default(), CancellationToken::new());
        for (used, stopped) in [(1000, false), (1500, false), (1501, true)] {
            set_used(&only, used * MB);
            watch.decide(&machine((2012 - used) * MB), |_| {});
            assert_eq!(only.stopped(), stopped, "{used}");
        }
    }

    #[test]
    fn memory_that_processes_share_does_not_stop_a_job() {
        let now = || machine(0);
        let watch = Watch::new(&now);
        watch.note_peak(100 * MB);
        let only = watch.enter(None, Waiting::default(), CancellationToken::new());
        set_used(&only, 900 * MB);
        watch.decide(&machine(500 * MB), |job| job.used = 300 * MB);
        assert!(!only.stopped());
    }

    /// What is left at the lowest point when four jobs take 3 GB per second each, from the
    /// moment that `free` bytes are available. What stopped jobs had never comes back.
    fn lowest_with_four_fast_jobs(free: u64) -> u64 {
        /// How long it takes to look and to kill.
        const DELAY: Duration = Duration::from_millis(3);
        let now = || machine(free);
        let watch = Watch::new(&now);
        watch.note_peak(100 * MB);
        let slots: Vec<Slot> = (0..4)
            .map(|_| watch.enter(None, Waiting::default(), CancellationToken::new()))
            .collect();
        let per_ms = 3 * 1024 * MB / 1000;
        let mut used = [0; 4];
        let mut left = free;
        let mut time = Duration::ZERO;
        let mut next = pause(&machine(free));
        // Half a second after the last one was stopped nothing changes any more.
        while !slots.iter().all(Slot::stopped) && left > 0 {
            time += Duration::from_millis(1);
            let takes = |slot: &Slot| !slot.stopped();
            for (slot, used) in slots.iter().zip(&mut used) {
                if takes(slot) {
                    let more = per_ms.min(left);
                    left -= more;
                    *used += more;
                    set_used(slot, *used);
                }
            }
            if time >= next {
                let before: Vec<bool> = slots.iter().map(Slot::stopped).collect();
                let machine = machine(left);
                watch.decide(&machine, |_| {});
                next = time + pause(&machine) + DELAY;
                for (slot, before) in slots.iter().zip(before) {
                    if slot.stopped() && !before {
                        left = left.saturating_sub(per_ms * DELAY.as_millis() as u64);
                    }
                }
            }
        }
        left
    }

    #[test]
    fn four_fast_jobs_never_take_everything() {
        let lowest = (0..8192)
            .step_by(64)
            .map(|more| lowest_with_four_fast_jobs((512 + more) * MB))
            .min();
        let lowest = lowest.unwrap() / MB;
        println!("{lowest} MB left at the lowest");
        assert!(lowest > 64, "{lowest}");
    }
}
