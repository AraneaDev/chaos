//! How many jobs can run at once, and what ends them when memory runs out.

mod processes;
mod watch;

pub use processes::{Process, stop_tree};
pub(crate) use processes::{end_strays, end_tree};
pub use watch::{Slot, Watch, memory_of};

use crate::config::Settings;

const MB: u64 = 1024 * 1024;

/// What the machine has, or the container when that has less.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Machine {
    pub cores: usize,
    pub total: u64,
    /// What programs can still get, also by giving up caches.
    pub available: u64,
}

impl Machine {
    /// As it is now.
    pub fn now() -> Machine {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let (total, available) = memory::now();
        Machine {
            cores,
            total,
            available,
        }
    }

    /// Below this much available memory a job has to stop.
    fn threshold(&self) -> u64 {
        (512 * MB).max(self.total / 20)
    }
}

/// How many jobs can run at once when each needs `peak_per_job`.
pub fn worker_count(m: &Machine, peak_per_job: u64, settings: &Settings) -> usize {
    if let Some(chosen) = settings.workers {
        return chosen.max(1);
    }
    let limit = settings
        .memory_limit_mb
        .map_or(u64::MAX, |mb| mb.saturating_mul(MB));
    let memory = (m.available / 10 * 7).min(limit);
    let fitting = usize::try_from(memory / peak_per_job.max(1)).unwrap_or(usize::MAX);
    fitting.min(m.cores.saturating_sub(1)).max(1)
}

/// Whether there is so little memory left that the machine is in danger.
pub fn must_stop_one(m: &Machine) -> bool {
    m.available < m.threshold()
}

/// How much one job may use when `running` jobs share what there is. `peak` is the most that
/// a job without a mutant has used, 0 when that is not known yet.
fn ceiling(m: &Machine, running: usize, peak: u64) -> u64 {
    /// One job may always start, also when there is hardly any memory left.
    const LEAST: u64 = 256 * MB;
    let share = m.available.saturating_sub(m.threshold()) / running.max(1) as u64;
    share
        .max(peak.saturating_mul(2))
        .max(if peak == 0 { LEAST } else { 0 })
}

#[cfg(target_os = "linux")]
mod memory {
    use std::fs;
    use std::path::Path;

    /// The total and the available memory. Without an answer nothing is ever stopped, and
    /// there is no reason to believe that the machine is in danger.
    pub fn now() -> (u64, u64) {
        let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let (total, available) = machine(&text).unwrap_or((u64::MAX, u64::MAX));
        let group = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        let (limit, left) = container(Path::new("/sys/fs/cgroup"), &group);
        (total.min(limit), available.min(left))
    }

    fn machine(meminfo: &str) -> Option<(u64, u64)> {
        let field = |name: &str| -> Option<u64> {
            let line = meminfo.lines().find_map(|line| line.strip_prefix(name))?;
            let kilobytes: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
            Some(kilobytes * 1024)
        };
        Some((field("MemTotal:")?, field("MemAvailable:")?))
    }

    /// The lowest limit of the groups this process is in, and the least that is left below
    /// any of them.
    fn container(root: &Path, group: &str) -> (u64, u64) {
        // `0::/path` is version 2, `5:memory:/path` version 1.
        let paths = group.lines().filter_map(|line| {
            let mut parts = line.splitn(3, ':').skip(1);
            let (controllers, path) = (parts.next()?, parts.next()?.trim_start_matches('/'));
            if controllers.is_empty() {
                Some((
                    root.to_path_buf(),
                    path,
                    ["memory.max", "memory.current", "inactive_file "],
                ))
            } else if controllers.split(',').any(|name| name == "memory") {
                let names = [
                    "memory.limit_in_bytes",
                    "memory.usage_in_bytes",
                    "total_inactive_file ",
                ];
                Some((root.join("memory"), path, names))
            } else {
                None
            }
        });
        let (mut limit, mut left) = (u64::MAX, u64::MAX);
        for (top, path, [max, current, inactive]) in paths {
            let mut folder = top.join(path);
            loop {
                let read = |name: &str| fs::read_to_string(folder.join(name)).ok();
                let number = |name: &str| -> Option<u64> { read(name)?.trim().parse().ok() };
                if let (Some(max), Some(used)) = (number(max), number(current)) {
                    // Files in the cache go away when a program needs the room.
                    let cache: u64 = read("memory.stat")
                        .and_then(|all| {
                            let line = all.lines().find_map(|line| line.strip_prefix(inactive));
                            line?.trim().parse().ok()
                        })
                        .unwrap_or(0);
                    limit = limit.min(max);
                    left = left.min(max.saturating_sub(used.saturating_sub(cache)));
                }
                // Inside a container the path can be one that is only there outside it, and
                // then the first folder that exists is the container itself.
                if folder == top || !folder.pop() || !folder.starts_with(&top) {
                    break;
                }
            }
        }
        (limit, left)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn available_memory_is_read_and_not_free_memory() {
            let text =
                "MemTotal:       8000 kB\nMemFree:          10 kB\nMemAvailable:   3000 kB\n";
            assert_eq!(machine(text), Some((8000 * 1024, 3000 * 1024)));
        }

        #[test]
        fn lowest_limit_of_the_container_counts() {
            let tmp = tempfile::tempdir().unwrap();
            let write = |path: &str, text: &str| {
                let path = tmp.path().join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            };
            assert_eq!(container(tmp.path(), "0::/a/b\n"), (u64::MAX, u64::MAX));
            write("a/memory.max", "1000\n");
            write("a/memory.current", "900\n");
            write("a/memory.stat", "anon 1\ninactive_file 300\n");
            write("a/b/memory.max", "max\n");
            write("a/b/memory.current", "900\n");
            assert_eq!(container(tmp.path(), "0::/a/b\n"), (1000, 400));
            write("memory/c/memory.limit_in_bytes", "500\n");
            write("memory/c/memory.usage_in_bytes", "100\n");
            let both = container(tmp.path(), "3:cpu,memory:/c\n0::/a/b\n");
            assert_eq!(both, (500, 400));
        }
    }
}

#[cfg(target_os = "macos")]
mod memory {
    /// As on Linux. Memory that was not used lately counts as available.
    #[allow(deprecated)] // `libc` points to another crate for the same functions.
    pub fn now() -> (u64, u64) {
        let mut total: u64 = 0;
        let mut size = std::mem::size_of::<u64>();
        // SAFETY: the name is a C string, and the buffer has the size that is given.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                std::ptr::from_mut(&mut total).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if status != 0 {
            return (u64::MAX, u64::MAX);
        }
        // SAFETY: zeroes are valid for this plain structure.
        let mut pages: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: the buffer has the size that is given.
        let status = unsafe {
            libc::host_statistics64(
                libc::mach_host_self(),
                libc::HOST_VM_INFO64,
                std::ptr::from_mut(&mut pages).cast(),
                &mut count,
            )
        };
        if status != libc::KERN_SUCCESS {
            return (total, u64::MAX);
        }
        // SAFETY: a plain system call with a number.
        let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(16384);
        let free = u64::from(pages.free_count) + u64::from(pages.inactive_count);
        (total, free * page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024 * MB;

    fn machine(available: u64) -> Machine {
        Machine {
            cores: 8,
            total: 16 * GB,
            available,
        }
    }

    #[test]
    fn eight_cores_and_room_gives_seven() {
        assert_eq!(
            worker_count(&machine(12 * GB), 100 * MB, &Settings::default()),
            7
        );
    }

    #[test]
    fn little_memory_gives_one() {
        let count = |available, peak| worker_count(&machine(available), peak, &Settings::default());
        assert_eq!(count(GB, 300 * MB), 2);
        assert_eq!(count(GB, 2 * GB), 1);
        assert_eq!(count(0, 100 * MB), 1);
        let one_core = Machine {
            cores: 1,
            ..machine(GB)
        };
        assert_eq!(worker_count(&one_core, MB, &Settings::default()), 1);
        assert_eq!(count(12 * GB, 0), 7);
    }

    #[test]
    fn setting_wins() {
        let settings = |workers| Settings {
            workers: Some(workers),
            ..Settings::default()
        };
        assert_eq!(worker_count(&machine(GB), 2 * GB, &settings(12)), 12);
        assert_eq!(worker_count(&machine(12 * GB), MB, &settings(0)), 1);
    }

    #[test]
    fn memory_limit_lowers_the_count() {
        let count = |mb| {
            let settings = Settings {
                memory_limit_mb: Some(mb),
                ..Settings::default()
            };
            worker_count(&machine(12 * GB), 100 * MB, &settings)
        };
        assert_eq!(count(350), 3);
        assert_eq!(count(50), 1);
        assert_eq!(count(100_000), 7);
        assert_eq!(count(u64::MAX), 7);
    }

    #[test]
    fn stops_below_the_higher_threshold() {
        // 5% of 16 GB is more than 512 MB, and 5% of 4 GB is less.
        assert!(must_stop_one(&machine(819 * MB)));
        assert!(!must_stop_one(&machine(820 * MB)));
        let small = |available| Machine {
            total: 4 * GB,
            ..machine(available)
        };
        assert!(must_stop_one(&small(511 * MB)));
        assert!(!must_stop_one(&small(512 * MB)));
    }

    #[test]
    fn ceiling_shares_what_is_left() {
        let small = |available| Machine {
            total: 4 * GB,
            ..machine(available)
        };
        assert_eq!(ceiling(&small(1512 * MB), 2, 100 * MB), 500 * MB);
        // A job may always use twice what it needs without a mutant.
        assert_eq!(ceiling(&small(1512 * MB), 2, 400 * MB), 800 * MB);
        assert_eq!(ceiling(&small(0), 1, 100 * MB), 200 * MB);
        assert_eq!(ceiling(&small(0), 1, 0), 256 * MB);
    }
}
