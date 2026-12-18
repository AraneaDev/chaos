//! How long a job was kept from running by other programs.

use super::processes::{ThreadTimes, thread_times};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The most that is added to a limit. Even a program at the lowest priority gets a processor
/// within seconds, as the system moves it to one that is less busy, so a mutant that needs
/// more than this most likely never ends. Without a maximum, a few of those on a busy
/// machine would use up the time of the whole audit.
const MOST: Duration = Duration::from_secs(60);

/// The times are read just after the clock, so they can be a little more than it says.
const SLACK: Duration = Duration::from_millis(50);

/// Measures how long one job had work to do while other programs had all processors.
pub struct Starved {
    began: Instant,
    account: Account,
}

impl Starved {
    /// From now on, for a job with the processes `pids`. What they did before does not count.
    pub fn new(pids: &[libc::pid_t]) -> Starved {
        let mut starved = Starved {
            began: Instant::now(),
            account: Account::default(),
        };
        starved.so_far(pids);
        starved
    }

    /// The time until now, for the processes that the job has now. Linux tells it only of
    /// those that are still there, so ask often.
    pub fn so_far(&mut self, pids: &[libc::pid_t]) -> Duration {
        let at = self.began.elapsed();
        let threads = pids.iter().flat_map(|&pid| thread_times(pid)).collect();
        self.account.add(at, threads).min(MOST)
    }
}

/// The sums, apart from the system and the clock.
///
/// A thread that waits for a processor says nothing about who had it. When the job itself
/// ran in the meantime, its own threads may have: a mutant that starts endless work in more
/// processes than there are processors would wait for itself for ever. So only time in which
/// nothing of the job ran can be time that others took. That is too strict for a job that
/// waits with one thread and works with another, which then just has its usual limit.
#[derive(Debug, Default)]
struct Account {
    /// The time of the last look, from the start.
    looked: Option<Duration>,
    threads: HashMap<libc::pid_t, Thread>,
    /// How long something of the job ran, at most.
    ran: Duration,
    /// How long threads waited that have ended, of each look the one that waited most.
    ended: Duration,
}

#[derive(Debug)]
struct Thread {
    last: ThreadTimes,
    /// What it had waited before the job.
    before: Duration,
    /// What it has waited since its last turn. The system adds that only when it gets one.
    still: Duration,
}

impl Thread {
    fn waited(&self) -> Duration {
        self.last.waited.saturating_sub(self.before) + self.still
    }
}

impl Account {
    /// Takes in what the threads of the job say `at` this time after its start, and gives how
    /// long others have kept it from running since then.
    fn add(&mut self, at: Duration, threads: Vec<(libc::pid_t, ThreadTimes)>) -> Duration {
        let step = self.looked.map(|looked| at.saturating_sub(looked));
        let mut gone = std::mem::take(&mut self.threads);
        let mut ran = Duration::ZERO;
        let mut replaced = Vec::new();
        for (id, now) in threads {
            let known = gone.remove(&id).and_then(|thread| {
                let last = thread.last;
                if last.ran <= now.ran && last.waited <= now.waited && last.turns <= now.turns {
                    return Some(thread);
                }
                // Less than before is another thread that got the same id.
                replaced.push(thread);
                None
            });
            let thread = if let Some(Thread {
                last,
                before,
                still,
            }) = known
            {
                ran += now.ran - last.ran;
                // It wanted to run at both looks and had no turn in between.
                let no_turn = now.ready && now == last;
                Thread {
                    last: now,
                    before,
                    still: if no_turn {
                        still + step.unwrap_or_default()
                    } else {
                        Duration::ZERO
                    },
                }
            } else {
                // A new thread cannot have more behind it than the job.
                let older = step.is_none() || now.ran + now.waited > at + SLACK;
                if !older {
                    ran += now.ran;
                }
                Thread {
                    last: now,
                    before: if older { now.waited } else { Duration::ZERO },
                    still: Duration::ZERO,
                }
            };
            self.threads.insert(id, thread);
        }
        let ended = gone.values().chain(&replaced).map(Thread::waited).max();
        self.ended += ended.unwrap_or_default();
        // On more processors at once it is still the same time.
        self.ran += ran.min(step.unwrap_or_default());
        self.looked = Some(at);
        let most = self.threads.values().map(Thread::waited).max();
        let waited = self.ended + most.unwrap_or_default();
        waited.min(at.saturating_sub(self.ran))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// A thread that has run and waited this long in so many turns, and wants to run.
    fn times(ran: u64, waited: u64, turns: u64) -> ThreadTimes {
        ThreadTimes {
            ran: ms(ran),
            waited: ms(waited),
            turns,
            ready: true,
        }
    }

    /// What is counted after looks at these times, the first one at the start.
    fn counted(looks: &[(u64, &[(libc::pid_t, ThreadTimes)])]) -> u64 {
        let mut account = Account::default();
        let mut last = Duration::ZERO;
        for (at, threads) in looks {
            last = account.add(ms(*at), threads.to_vec());
        }
        u64::try_from(last.as_millis()).unwrap()
    }

    #[test]
    fn a_long_wait_that_is_told_at_its_end_counts_in_full() {
        // Asleep behind others for 3 seconds, and only then the system says so.
        let waiting = times(10, 5, 3);
        let looks: &[(u64, &[_])] = &[
            (0, &[(1, waiting)]),
            (250, &[(1, waiting)]),
            (2750, &[(1, waiting)]),
            (3000, &[(1, times(15, 2995, 4))]),
        ];
        assert_eq!(counted(looks), 2990);
        // The same when the looks did not see that it was waiting.
        let unseen = ThreadTimes {
            ready: false,
            ..waiting
        };
        let looks: &[(u64, &[_])] = &[
            (0, &[(1, unseen)]),
            (2750, &[(1, unseen)]),
            (3000, &[(1, times(15, 2995, 4))]),
        ];
        assert_eq!(counted(looks), 2990);
    }

    #[test]
    fn a_wait_that_goes_on_counts_already() {
        let waiting = times(10, 5, 3);
        let looks: &[(u64, &[_])] = &[
            (0, &[(1, waiting)]),
            (250, &[(1, waiting)]),
            (2000, &[(1, waiting)]),
        ];
        assert_eq!(counted(looks), 2000);
        // Not when it sleeps: that is a mutant that hangs.
        let asleep = ThreadTimes {
            ready: false,
            ..waiting
        };
        let looks: &[(u64, &[_])] = &[
            (0, &[(1, asleep)]),
            (250, &[(1, asleep)]),
            (2000, &[(1, asleep)]),
        ];
        assert_eq!(counted(looks), 0);
    }

    #[test]
    fn waiting_for_the_job_itself_does_not_count() {
        // 16 threads share one processor and nothing else runs. Each look finds another one
        // that waited all the time, and in all they ran as long as the clock.
        let mut account = Account::default();
        let mut last = Duration::ZERO;
        let mut own = [(0, 0, 0); 16];
        for look in 0..=40_usize {
            if look > 0 {
                for (n, (ran, waited, turns)) in own.iter_mut().enumerate() {
                    if n == look % 16 {
                        (*ran, *turns) = (*ran + 250, *turns + 1);
                    } else {
                        *waited += 250;
                    }
                }
            }
            let threads = own.iter().enumerate();
            let threads = threads.map(|(n, &(ran, waited, turns))| {
                (libc::pid_t::try_from(n).unwrap(), times(ran, waited, turns))
            });
            last = account.add(ms(look as u64 * 250), threads.collect());
        }
        assert_eq!(last, Duration::ZERO);
    }

    #[test]
    fn work_on_many_processors_does_not_use_up_a_later_wait() {
        // Eight threads run for a second, then one is left and others have the processors.
        let start: Vec<_> = (0..8).map(|n| (n, times(0, 0, 1))).collect();
        let worked: Vec<_> = (0..8).map(|n| (n, times(1000, 0, 2))).collect();
        let looks: &[(u64, &[_])] = &[
            (0, &start),
            (1000, &worked),
            (4000, &[(0, times(1010, 2990, 3))]),
        ];
        assert_eq!(counted(looks), 2990);
    }

    #[test]
    fn processes_that_follow_each_other_all_count() {
        // A test that starts one program after the other sleeps meanwhile.
        let asleep = ThreadTimes {
            ready: false,
            ..times(5, 0, 1)
        };
        let looks: &[(u64, &[_])] = &[
            (0, &[(1, asleep)]),
            (1000, &[(1, asleep), (2, times(10, 900, 2))]),
            (2000, &[(1, asleep), (3, times(10, 900, 2))]),
        ];
        assert_eq!(counted(looks), 1800);
    }

    #[test]
    fn what_was_before_the_job_does_not_count() {
        // The second is found late, but is older than the job.
        let looks: &[(u64, &[_])] = &[
            (0, &[(1, times(500, 9000, 7))]),
            (
                1000,
                &[(1, times(900, 9600, 9)), (2, times(8000, 7000, 90))],
            ),
            (
                1250,
                &[(1, times(1150, 9600, 10)), (2, times(8000, 7000, 90))],
            ),
        ];
        assert!(counted(looks) <= 850, "{}", counted(looks));
    }
}
