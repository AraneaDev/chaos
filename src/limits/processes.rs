//! Finds and ends processes. Process ids are used again, so a process is always known by its
//! id together with the moment it started.

use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long processes that were killed get to disappear.
const END_TIME: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Process {
    pub pid: libc::pid_t,
    /// In a unit of the system, only to compare.
    pub start: u64,
}

impl Process {
    /// The process that has this id now.
    pub fn with_id(pid: libc::pid_t) -> Option<Process> {
        let start = system::info(pid)?.start;
        Some(Process { pid, start })
    }

    /// Whether it is there and has not ended.
    pub fn runs(self) -> bool {
        system::info(self.pid).is_some_and(|info| info.start == self.start && !info.ended)
    }

    pub(super) fn kill(self) {
        self.signal(libc::SIGKILL);
    }

    fn signal(self, number: libc::c_int) {
        // 0 and below would be whole groups, and 1 belongs to the system.
        if self.pid > 1 && self.pid != own_id() {
            system::signal(self, number);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Info {
    pub parent: libc::pid_t,
    pub group: libc::pid_t,
    pub start: u64,
    /// It does nothing any more, but nobody has asked for its exit code.
    pub ended: bool,
    /// Memory in use, with what it shares with others.
    pub resident: u64,
}

pub(super) type Processes = HashMap<libc::pid_t, Info>;

fn own_id() -> libc::pid_t {
    // SAFETY: no arguments, no failure.
    unsafe { libc::getpid() }
}

fn list() -> Processes {
    let ids = system::ids().into_iter();
    ids.filter_map(|pid| Some((pid, system::info(pid)?)))
        .collect()
}

/// Lists the processes again and again at little cost: only those that are new or that
/// `keep` names are looked at each time.
#[derive(Default)]
pub(super) struct Lister {
    known: Processes,
    complete_at: Option<Instant>,
}

impl Lister {
    /// As `list` gave it the last time.
    pub fn known(&self) -> &Processes {
        &self.known
    }

    /// How long an id that was given to another process can go unnoticed.
    const COMPLETE_EVERY: Duration = Duration::from_millis(500);

    pub fn list(&mut self, roots: &[libc::pid_t]) -> &Processes {
        if (self.complete_at).is_none_or(|at| at.elapsed() >= Self::COMPLETE_EVERY) {
            self.known = list();
            self.complete_at = Some(Instant::now());
            return &self.known;
        }
        let mut look_at: HashSet<libc::pid_t> = roots.iter().copied().collect();
        for &root in roots {
            look_at.extend(below(&self.known, root));
        }
        let ids: HashSet<libc::pid_t> = system::ids().into_iter().collect();
        self.known.retain(|pid, _| ids.contains(pid));
        for pid in ids {
            if look_at.contains(&pid) || !self.known.contains_key(&pid) {
                match system::info(pid) {
                    Some(info) => self.known.insert(pid, info),
                    None => self.known.remove(&pid),
                };
            }
        }
        &self.known
    }
}

/// `root` and all its descendants, as they are now.
pub(crate) fn tree(root: libc::pid_t) -> Vec<libc::pid_t> {
    below(&list(), root).into_iter().chain([root]).collect()
}

/// What a process and all its descendants use now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub pids: Vec<libc::pid_t>,
    /// The memory of all of them.
    pub memory: u64,
    /// The most memory that one of its descendants uses, without itself.
    pub largest_below: u64,
    /// The most that one of them could write to, used or not, which is what a memory limit counts.
    /// 0 when the system does not tell.
    pub writable: u64,
}

pub(crate) fn usage(root: libc::pid_t) -> Usage {
    let all = list();
    let pids: Vec<libc::pid_t> = below(&all, root).into_iter().chain([root]).collect();
    let used = |pid: &libc::pid_t| all.get(pid).map_or(0, |info| info.resident);
    let memory = pids.iter().map(used).sum();
    let descendants = pids.iter().filter(|pid| **pid != root);
    let largest_below = descendants.map(used).max().unwrap_or(0);
    let writable = pids.iter().filter_map(|&pid| system::writable(pid)).max();
    Usage {
        memory,
        largest_below,
        writable: writable.unwrap_or(0),
        pids,
    }
}

/// The most memory that the process has used at any moment, as the system has kept it, also after it
/// has ended and until somebody asks for its exit code. Only macOS tells it.
pub(crate) fn most_ever(pid: libc::pid_t) -> Option<u64> {
    system::most_ever(pid).filter(|most| *most > 0)
}

/// All descendants of `root`, without itself.
pub(super) fn below(processes: &Processes, root: libc::pid_t) -> HashSet<libc::pid_t> {
    below_without(processes, root, &HashSet::new())
}

/// As `below`, but not those in `without` and below them.
pub(super) fn below_without(
    processes: &Processes,
    root: libc::pid_t,
    without: &HashSet<libc::pid_t>,
) -> HashSet<libc::pid_t> {
    let mut children: HashMap<libc::pid_t, Vec<libc::pid_t>> = HashMap::new();
    for (&pid, info) in processes {
        children.entry(info.parent).or_default().push(pid);
    }
    let mut found = HashSet::new();
    let mut to_visit = vec![root];
    while let Some(pid) = to_visit.pop() {
        for &child in children.get(&pid).into_iter().flatten() {
            if child != root && !without.contains(&child) && found.insert(child) {
                to_visit.push(child);
            }
        }
    }
    found
}

/// What these processes use, with what they share counted once as far as the system can
/// tell. Takes much longer than adding up `Info::resident`.
pub(super) fn exact_memory(processes: &Processes, pids: &[libc::pid_t]) -> u64 {
    let one = |pid: &libc::pid_t| {
        system::own_share(*pid)
            .or_else(|| processes.get(pid).map(|info| info.resident))
            .unwrap_or(0)
    };
    pids.iter().map(one).sum()
}

/// What the system has counted for a thread since it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ThreadTimes {
    pub ran: Duration,
    /// How long it was ready to run and did not, up to its last turn.
    pub waited: Duration,
    /// How often it was given a processor.
    pub turns: u64,
    /// Whether it runs or is ready to.
    pub ready: bool,
}

/// The times of each thread of the process, none when the system does not tell.
pub(super) fn thread_times(pid: libc::pid_t) -> Vec<(libc::pid_t, ThreadTimes)> {
    system::thread_times(pid)
}

/// Ends the process, its group and all its descendants, and waits until they are gone.
/// Blocking, but not for longer than about 2 seconds.
///
/// The process must not have been waited for yet, or its id can belong to another one. A
/// descendant whose own parent ended before this call, and that has a group of its own, is
/// only found when the process is a subreaper, which macOS does not have.
pub fn stop_tree(pid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        end_tree(pid);
    }
}

/// As `stop_tree`, and returns what is still there.
pub(crate) fn end_tree(root: libc::pid_t) -> Vec<Process> {
    if root <= 1 || root == own_id() {
        return Vec::new();
    }
    let Some(first) = Process::with_id(root) else {
        return Vec::new();
    };
    let end = Instant::now() + END_TIME;
    let mut found = HashSet::from([first]);
    // Everything stands still first. A process that goes on could start another one, or end
    // and leave its children to a parent where nobody looks.
    first.signal(libc::SIGSTOP);
    loop {
        let new = add_tree(&mut found, first, &list());
        for process in &new {
            process.signal(libc::SIGSTOP);
        }
        if new.is_empty() || Instant::now() > end {
            break;
        }
    }
    end_all(found, |found, processes| {
        add_tree(found, first, processes);
    })
}

/// Adds the processes that belong to the tree of `first`, and returns them.
fn add_tree(found: &mut HashSet<Process>, first: Process, processes: &Processes) -> Vec<Process> {
    let is_there = |process: &Process| {
        (processes.get(&process.pid)).is_some_and(|info| info.start == process.start)
    };
    let mut pids: HashSet<libc::pid_t> = HashSet::new();
    for process in found.iter().filter(|process| is_there(process)) {
        pids.extend(below(processes, process.pid));
    }
    // While its first process or a member is there, nobody else gets the number.
    let of_group = |info: &Info| info.group == first.pid;
    if found.iter().any(is_there) {
        pids.extend(
            processes
                .iter()
                .filter(|(_, i)| of_group(i))
                .map(|(p, _)| p),
        );
    }
    let new: Vec<Process> = pids
        .into_iter()
        .filter(|&pid| pid > 1 && pid != own_id())
        .map(|pid| Process {
            pid,
            start: processes[&pid].start,
        })
        .filter(|process| !found.contains(process))
        .collect();
    found.extend(&new);
    new
}

/// Kills them until they are gone, for at most `END_TIME`. Returns what is left.
fn end_all(
    mut found: HashSet<Process>,
    mut add: impl FnMut(&mut HashSet<Process>, &Processes),
) -> Vec<Process> {
    let end = Instant::now() + END_TIME;
    loop {
        for process in &found {
            process.signal(libc::SIGKILL);
        }
        let processes = list();
        add(&mut found, &processes);
        let left: Vec<Process> = (found.iter().copied())
            .filter(|process| runs(&processes, *process))
            .collect();
        if left.is_empty() || Instant::now() > end {
            return left;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Whether something in this folder is named in an environment.
fn names(environment: &[u8], folder: &Path) -> bool {
    let mut inside = folder.as_os_str().as_bytes().to_vec();
    inside.push(b'/');
    let mut parts = environment.windows(inside.len());
    parts.any(|part| part == inside)
}

/// The environment in what macOS gives of a process: the number of arguments, the path of the
/// program with zeros after it, the arguments, and then the environment, each with a zero at its
/// end. Empty when it is not like that.
#[cfg(any(test, target_os = "macos"))]
fn after_arguments(all: &[u8]) -> &[u8] {
    let after = || {
        let (count, rest) = all.split_first_chunk()?;
        let path = rest.iter().position(|byte| *byte == 0)?;
        let rest = &rest[path..];
        let mut rest = &rest[rest.iter().position(|byte| *byte != 0)?..];
        for _ in 0..i32::from_ne_bytes(*count) {
            rest = &rest[rest.iter().position(|byte| *byte == 0)? + 1..];
        }
        Some(rest)
    };
    after().unwrap_or_default()
}

fn runs(processes: &Processes, process: Process) -> bool {
    (processes.get(&process.pid)).is_some_and(|info| info.start == process.start && !info.ended)
}

/// Ends these processes, everything in the groups of `leaders`, and everything that was
/// started with `folder` in its environment. For when the process that kept track of them is
/// gone. Returns what is still there. Blocking.
///
/// `warm` is for a process that was forked from a waiting one: its folder, which what was
/// forked below it still has in its environment, and the waiting process, which stays.
pub(crate) fn end_strays(
    processes: &[Process],
    leaders: &[Process],
    folder: &Path,
    warm: Option<(&Path, Process)>,
) -> Vec<Process> {
    let of_group = |info: &Info, all: &Processes| {
        leaders.iter().any(|leader| {
            // When the first process is another one now, the group is as well.
            let same = (all.get(&leader.pid)).is_none_or(|info| info.start == leader.start);
            info.group == leader.pid && same
        })
    };
    let add = |found: &mut HashSet<Process>, all: &Processes| {
        for (&pid, info) in all {
            let forked = || {
                warm.is_some_and(|(folder, waiting)| {
                    pid != waiting.pid && system::has_in_environment(pid, folder)
                })
            };
            let named = || system::has_in_environment(pid, folder) || forked();
            if pid > 1 && pid != own_id() && !info.ended && (of_group(info, all) || named()) {
                let start = info.start;
                found.insert(Process { pid, start });
            }
        }
    };
    let mut found: HashSet<Process> = processes.iter().copied().collect();
    if !system::TELLS_EACH_ENVIRONMENT {
        // While they still run, they lead to what they have started in another group.
        for leader in leaders.iter().filter(|leader| leader.runs()) {
            found.extend(end_tree(leader.pid));
        }
    }
    add(&mut found, &list());
    end_all(found, add)
}

/// What was started with `folder` in its environment and has lost the process that started it,
/// while `root`, which all of it comes from, goes on.
pub(crate) fn orphans(root: libc::pid_t, folder: &Path) -> HashSet<Process> {
    orphans_in(&list(), root, folder)
}

fn orphans_in(all: &Processes, root: libc::pid_t, folder: &Path) -> HashSet<Process> {
    let tree = below(all, root);
    all.iter()
        .filter(|&(&pid, info)| pid > 1 && pid != root && pid != own_id() && !info.ended)
        .filter(|(pid, _)| !tree.contains(pid) && system::has_in_environment(**pid, folder))
        .map(|(&pid, info)| Process {
            pid,
            start: info.start,
        })
        .collect()
}

/// Everything that was started with `folder` in its environment since `root` was, with what still
/// has the process that started it. What an earlier process with the same folder has left is older.
pub(crate) fn started_by(root: libc::pid_t, folder: &Path) -> HashSet<Process> {
    let all = list();
    let Some(began) = all.get(&root).map(|info| info.start) else {
        return HashSet::new();
    };
    all.iter()
        .filter(|&(&pid, info)| pid > 1 && pid != root && !info.ended && info.start >= began)
        .filter(|(pid, _)| system::has_in_environment(**pid, folder))
        .map(|(&pid, info)| Process {
            pid,
            start: info.start,
        })
        .collect()
}

/// Ends the `orphans` that are not in `keep`. Returns what is still there. Blocking.
pub(crate) fn end_orphans(
    root: libc::pid_t,
    folder: &Path,
    keep: &HashSet<Process>,
) -> Vec<Process> {
    let new = |all: &Processes| -> HashSet<Process> {
        let found = orphans_in(all, root, folder).into_iter();
        found.filter(|process| !keep.contains(process)).collect()
    };
    let found = new(&list());
    if found.is_empty() {
        return Vec::new();
    }
    end_all(found, |found, all| found.extend(new(all)))
}

#[cfg(target_os = "linux")]
mod system {
    use super::{Info, Process, ThreadTimes};
    use std::fs;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;
    use std::time::Duration;

    pub fn ids() -> Vec<libc::pid_t> {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }

    pub fn info(pid: libc::pid_t) -> Option<Info> {
        let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
        // The program name before the last bracket can hold anything.
        let bracket = stat.iter().rposition(|&byte| byte == b')')?;
        let rest = std::str::from_utf8(&stat[bracket + 1..]).ok()?;
        let fields: Vec<&str> = rest.split_ascii_whitespace().collect();
        let threads: u64 = fields.get(17)?.parse().ok()?;
        let pages: u64 = fields.get(21)?.parse().ok()?;
        Some(Info {
            parent: fields.get(1)?.parse().ok()?,
            group: fields.get(2)?.parse().ok()?,
            start: fields.get(19)?.parse().ok()?,
            // The first thread of a process can have ended before the others.
            ended: matches!(fields[0], "Z" | "X") && threads <= 1,
            resident: pages * page_size(),
        })
    }

    pub fn thread_times(pid: libc::pid_t) -> Vec<(libc::pid_t, ThreadTimes)> {
        let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
            return Vec::new();
        };
        let one = |entry: std::io::Result<fs::DirEntry>| {
            let entry = entry.ok()?;
            let state = fs::read_to_string(entry.path().join("stat")).ok()?;
            let text = fs::read_to_string(entry.path().join("schedstat")).ok()?;
            let mut numbers = text.split_ascii_whitespace().map(str::parse);
            let times = ThreadTimes {
                ran: Duration::from_nanos(numbers.next()?.ok()?),
                waited: Duration::from_nanos(numbers.next()?.ok()?),
                turns: numbers.next()?.ok()?,
                // The name before it can hold anything, a parenthesis too.
                ready: state.rsplit_once(") ")?.1.starts_with('R'),
            };
            Some((entry.file_name().to_str()?.parse().ok()?, times))
        };
        threads.filter_map(one).collect()
    }

    fn page_size() -> u64 {
        // SAFETY: a plain system call with a number.
        u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096)
    }

    pub fn writable(pid: libc::pid_t) -> Option<u64> {
        let text = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let pages: u64 = text.split_ascii_whitespace().nth(5)?.parse().ok()?;
        Some(pages * page_size())
    }

    pub fn most_ever(_: libc::pid_t) -> Option<u64> {
        None
    }

    /// Memory that others share counts for its part.
    pub fn own_share(pid: libc::pid_t) -> Option<u64> {
        let text = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
        let line = text.lines().find_map(|line| line.strip_prefix("Pss:"))?;
        let kilobytes: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kilobytes * 1024)
    }

    pub const TELLS_EACH_ENVIRONMENT: bool = true;

    pub fn has_in_environment(pid: libc::pid_t, folder: &Path) -> bool {
        fs::read(format!("/proc/{pid}/environ")).is_ok_and(|all| super::names(&all, folder))
    }

    /// Through a handle, so that it can never reach a process that got the same id.
    pub fn signal(process: Process, number: libc::c_int) {
        // SAFETY: plain system calls with numbers. The handle is owned from here on.
        let handle = unsafe { libc::syscall(libc::SYS_pidfd_open, process.pid, 0) };
        if handle < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) && is_still(process) {
                // SAFETY: a plain system call.
                unsafe { libc::kill(process.pid, number) };
            }
            return;
        }
        // SAFETY: as above.
        let handle = unsafe { OwnedFd::from_raw_fd(handle as libc::c_int) };
        if is_still(process) {
            let none = std::ptr::null::<libc::siginfo_t>();
            // SAFETY: the handle is open, and no information goes with the signal.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    handle.as_raw_fd(),
                    number,
                    none,
                    0,
                )
            };
        }
    }

    fn is_still(process: Process) -> bool {
        info(process.pid).is_some_and(|info| info.start == process.start)
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::{Info, Process, ThreadTimes};
    use std::path::Path;

    pub fn ids() -> Vec<libc::pid_t> {
        // SAFETY: without a buffer it only answers how many there are.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        // Room for those that start meanwhile.
        let mut ids = vec![0; usize::try_from(count).unwrap_or(0) + 64];
        let size = std::mem::size_of_val(ids.as_slice()) as libc::c_int;
        // SAFETY: the buffer has the size that is given.
        let count = unsafe { libc::proc_listallpids(ids.as_mut_ptr().cast(), size) };
        ids.truncate(usize::try_from(count).unwrap_or(0));
        ids
    }

    /// `also` is of `what`. For `PROC_PIDTBSDINFO` 1 asks for one that has ended as well.
    fn ask<T>(pid: libc::pid_t, what: libc::c_int, also: u64) -> Option<T> {
        // SAFETY: only used for the plain structures below, for which zeroes are valid.
        let mut answer: T = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<T>() as libc::c_int;
        // SAFETY: the buffer has the size that is given.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                what,
                also,
                std::ptr::from_mut(&mut answer).cast(),
                size,
            )
        };
        (got == size).then_some(answer)
    }

    pub fn info(pid: libc::pid_t) -> Option<Info> {
        // One that has ended keeps its group together until somebody asks for its exit code.
        let basic: libc::proc_bsdinfo = ask(pid, libc::PROC_PIDTBSDINFO, 1)?;
        let memory: Option<libc::proc_taskinfo> = ask(pid, libc::PROC_PIDTASKINFO, 0);
        Some(Info {
            parent: basic.pbi_ppid as libc::pid_t,
            group: basic.pbi_pgid as libc::pid_t,
            start: basic.pbi_start_tvsec * 1_000_000 + basic.pbi_start_tvusec,
            ended: basic.pbi_status == libc::SZOMB,
            resident: memory.map_or(0, |memory| memory.pti_resident_size),
        })
    }

    pub fn writable(_: libc::pid_t) -> Option<u64> {
        None
    }

    pub fn most_ever(pid: libc::pid_t) -> Option<u64> {
        // SAFETY: zeroes are valid for this plain structure.
        let mut used: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer is the structure that this version of the call fills.
        let status = unsafe {
            let buffer = std::ptr::from_mut(&mut used).cast();
            libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, buffer)
        };
        (status == 0).then_some(used.ri_lifetime_max_phys_footprint)
    }

    pub fn own_share(_: libc::pid_t) -> Option<u64> {
        None
    }

    /// Not looked up here, so on macOS the time of a busy machine counts.
    pub fn thread_times(_: libc::pid_t) -> Vec<(libc::pid_t, ThreadTimes)> {
        Vec::new()
    }

    /// Not that of the programs of macOS itself, such as `sleep`, unless its protection is off.
    pub const TELLS_EACH_ENVIRONMENT: bool = false;

    pub fn has_in_environment(pid: libc::pid_t, folder: &Path) -> bool {
        // The most that the system gives.
        let mut all = vec![0u8; 1024 * 1024];
        let mut size = all.len();
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: the name and the buffer have the sizes that are given.
        let status = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                name.len() as libc::c_uint,
                all.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        status == 0 && super::names(super::after_arguments(&all[..size.min(all.len())]), folder)
    }

    pub fn signal(process: Process, number: libc::c_int) {
        if info(process.pid).is_some_and(|info| info.start == process.start) {
            // SAFETY: a plain system call with numbers only.
            unsafe { libc::kill(process.pid, number) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_comes_after_the_arguments() {
        let all = |count: i32| {
            let mut all = count.to_ne_bytes().to_vec();
            all.extend(b"/bin/a\0\0\0a\0\0/t/x\0A=1\0TMPDIR=/t/y/tmp\0");
            all
        };
        let of = |count| after_arguments(&all(count)).to_vec();
        assert_eq!(of(3), b"A=1\0TMPDIR=/t/y/tmp\0");
        assert!(names(&of(3), Path::new("/t/y")));
        assert!(!names(&of(3), Path::new("/t/x")), "an argument");
        assert!(!names(&of(3), Path::new("/t/y/tmp")), "the folder itself");
        assert!(of(9).is_empty());
        assert!(after_arguments(b"ab").is_empty());
    }
}
