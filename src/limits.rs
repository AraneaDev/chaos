//! How many jobs can run at once, and what ends them when memory runs out.

mod processes;
mod starved;
mod watch;

pub use processes::{Process, stop_tree};
pub(crate) use processes::{
    end_orphans, end_strays, end_tree, most_ever, orphans, started_by, tree, usage,
};
pub use starved::Starved;
pub use watch::{Slot, Waiting, Watch};

use crate::config::Settings;
use std::io;
use tokio::process::Command;

const MB: u64 = 1024 * 1024;

/// Keeps this process, and all that it starts, from writing a dump of its memory when it
/// crashes, since a mutant can crash a process that runs tests each time. Only the soft limit
/// changes, so a test that wants a dump can still raise it.
///
/// Linux can give a dump to a program instead of writing a file, as WSL and systemd do, and then
/// 0 does not count. The kernel makes one exception: with exactly 1 it gives nothing to that
/// program either.
pub(crate) fn without_dumps(command: &mut Command) {
    // SAFETY: between fork and exec the closure only makes the two async-signal-safe calls, and
    // allocates nothing.
    unsafe {
        command.pre_exec(|| {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_CORE, &mut limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            limit.rlim_cur = if cfg!(target_os = "linux") {
                limit.rlim_max.min(1)
            } else {
                0
            };
            if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Whether the system itself keeps what `with_memory_limit` sets.
pub(crate) const KEEPS_MEMORY_LIMIT: bool = !cfg!(target_os = "macos");

/// Lets this process, and each one that it starts, take no more than this much memory. After that
/// it gets none, which ends most programs.
///
/// Tried on Linux with 512 MB, `RLIMIT_DATA` beside `RLIMIT_AS`. Both stop a `Vec` that keeps
/// growing. Only the first leaves 8 GB alone that are set aside and cannot be written to yet, and
/// 64 usual threads, for which the C library sets aside 4 GB. Neither allows 2 GB of zeros or of
/// stacks that nobody touches, since a program can write there. So the limit for a program that has
/// those must be above them, see `Usage::writable`.
///
/// Not on macOS: it counts all addresses of a process here, also the many GB that the system itself
/// sets aside in each one, and refuses a limit below that. Then the process would not start. So
/// there the one that started it has to look, see `KEEPS_MEMORY_LIMIT`.
#[cfg(target_os = "macos")]
pub(crate) fn with_memory_limit(_: &mut Command, _: u64) {}

#[cfg(not(target_os = "macos"))]
pub(crate) fn with_memory_limit(command: &mut Command, bytes: u64) {
    let bytes = libc::rlim_t::try_from(bytes).unwrap_or(libc::RLIM_INFINITY);
    // SAFETY: as in `without_dumps`.
    unsafe {
        command.pre_exec(move || {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_DATA, &mut limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            limit.rlim_cur = limit.rlim_cur.min(bytes);
            if libc::setrlimit(libc::RLIMIT_DATA, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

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

    /// Half of what has to stay free is gone.
    fn is_critical(self) -> bool {
        self.available < self.threshold() / 2
    }

    /// What jobs can still get before one has to stop.
    fn to_give_away(self) -> u64 {
        self.available.saturating_sub(self.threshold())
    }
}

/// How many jobs can run at once when each needs `peak_per_job`. `workers` from
/// `chaos.toml` can only lower the count: a repository must not size the user's machine.
pub fn worker_count(m: &Machine, peak_per_job: u64, settings: &Settings) -> usize {
    let limit = settings
        .memory_limit_mb
        .map_or(u64::MAX, |mb| mb.saturating_mul(MB));
    let memory = (m.available / 10 * 7).min(limit);
    let fitting = usize::try_from(memory / peak_per_job.max(1)).unwrap_or(usize::MAX);
    let fitting = fitting.min(m.cores.saturating_sub(1)).max(1);
    settings
        .workers
        .map_or(fitting, |chosen| chosen.clamp(1, fitting))
}

/// Whether there is so little memory left that the machine is in danger.
pub fn must_stop_one(m: &Machine) -> bool {
    m.available < m.threshold()
}

/// How much a job that runs alone may always use. `peak` is the most that a job without a
/// mutant has used, 0 when that is not known yet.
fn least_ceiling(peak: u64) -> u64 {
    if peak == 0 {
        256 * MB
    } else {
        let twice = peak.saturating_mul(2);
        if cfg!(target_os = "macos") {
            twice.max(LEAST_CEILING_ON_A_MAC)
        } else {
            twice
        }
    }
}

/// On macOS a test that is done before the first look can seem to need next to nothing, and the
/// pages of the libraries that all share count there as memory of each process. Then twice the peak
/// can be less than any test uses, and when the machine is short each one would be stopped. To stop
/// one that uses less than this does not help a machine anyway.
const LEAST_CEILING_ON_A_MAC: u64 = 32 * MB;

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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_peak_that_was_hardly_seen_gives_no_ceiling_that_every_test_exceeds_on_a_mac() {
        assert_eq!(least_ceiling(0), 256 * MB);
        assert_eq!(least_ceiling(100 * MB), 200 * MB);
        let small = if cfg!(target_os = "macos") { 32 } else { 2 };
        assert_eq!(least_ceiling(MB), small * MB);
    }

    #[test]
    fn what_was_there_before_a_process_was_not_started_by_it() {
        let folder = std::env::temp_dir().join(format!("chaos-started-{}", std::process::id()));
        let sleep = |folder: &std::path::Path| {
            let mut command = std::process::Command::new("sleep");
            let child = command.arg("60").env("TMPDIR", folder.join("t")).spawn();
            // The system counts starts in steps of 10 ms.
            std::thread::sleep(std::time::Duration::from_millis(50));
            child.unwrap()
        };
        let elsewhere = folder.with_extension("2");
        let mut all = [&folder, &folder, &folder, &elsewhere].map(|folder| sleep(folder));
        let ids = all.each_ref().map(|child| child.id() as libc::pid_t);
        let found = started_by(ids[1], &folder);
        for child in &mut all {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let found: Vec<_> = found.iter().map(|process| process.pid).collect();
        assert_eq!(found, [ids[2]]);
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
    fn setting_is_an_upper_bound() {
        let settings = |workers| Settings {
            workers: Some(workers),
            ..Settings::default()
        };
        // A repository must not size the user's machine: memory and cores still decide.
        assert_eq!(worker_count(&machine(GB), 2 * GB, &settings(12)), 1);
        assert_eq!(worker_count(&machine(12 * GB), 100 * MB, &settings(12)), 7);
        assert_eq!(worker_count(&machine(12 * GB), 100 * MB, &settings(3)), 3);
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
}
