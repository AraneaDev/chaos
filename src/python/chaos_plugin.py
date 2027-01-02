"""The pytest plugin of Chaos.

pytest starts once and collects. Instead of running the tests it then waits for jobs from
Chaos. Every job runs in a forked child, which has everything loaded already and one mutant
switched on. Messages are lines of JSON over a Unix socket.
"""

import atexit
import contextlib
import errno
import fcntl
import json
import os
import resource
import select
import signal
import socket
import subprocess
import sys
import tempfile
import time
import traceback
import warnings
from pathlib import Path
from typing import NamedTuple

import chaos_imports
import chaos_runtime
import chaos_warm
import pytest

_HERE = os.path.dirname(os.path.abspath(__file__))
# The folder of this session. Taken out of the environment, where tests could trip over it.
_SESSION = os.environ.pop("CHAOS_SESSION")

_MESSAGE_LIMIT = 4000
_COLLECT_ERROR_LIMIT = 64 * 1024

_collect_errors = []
# Test files that skip themselves while they load, so that pytest never sees their tests.
_skipped_files = []


class _Connection:
    def __init__(self):
        # Python closes it on exec by itself, so a process started by a test never has it.
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.connect(_SESSION + ".sock")
        self._rest = b""

    def send(self, message):
        text = json.dumps(message, ensure_ascii=False)
        self.socket.sendall(_clean(text).encode() + b"\n")

    def receive(self):
        """The messages that have arrived, or None when Chaos has closed the connection."""
        data = self.socket.recv(65536)
        if not data:
            return None
        *lines, self._rest = (self._rest + data).split(b"\n")
        return [json.loads(line) for line in lines]


def _clean(text):
    """Text without the half characters Python allows in a string, which JSON refuses."""
    return text.encode("utf-8", "replace").decode("utf-8")


# --- Stopping -------------------------------------------------------------------------

# Process ids of the running jobs, with the number of each job.
_jobs = {}
# What was started while loading, and what that has started since: ids, with the start time
# of each. A job must leave these alone.
_own = {}
# Whether processes whose parent has ended come to this one. See `_adopt_processes`.
_adopts = False

# How long processes that were killed get to disappear. Chaos puts the project back after
# that, and one that is being killed can still finish a write. Chaos waits longer than this,
# see `JOB_END_TIME` in `session.rs`.
_END_TIME = 2


class _Process(NamedTuple):
    parent: int
    group: int
    start: object
    # It does nothing any more, but nobody has asked for its exit code. Those stay for ever
    # in a container without an init process.
    ended: bool


def _processes():
    """Every process on the system, by its id."""
    found = {}
    if os.path.isdir("/proc/self"):
        for name in os.listdir("/proc"):
            if name.isdigit():
                with contextlib.suppress(OSError, ValueError, IndexError):
                    found[int(name)] = _read_process(name)
        return found
    listing = subprocess.Popen(
        ["/bin/ps", "-A", "-o", "pid=,ppid=,pgid=,stat=,lstart="], stdout=subprocess.PIPE
    )
    for line in listing.communicate()[0].splitlines():
        pid, parent, group, state, start = line.split(None, 4)
        if int(pid) != listing.pid:
            ended = state.startswith(b"Z")
            found[int(pid)] = _Process(int(parent), int(group), start, ended)
    return found


def _read_process(pid):
    with open(f"/proc/{pid}/stat", "rb") as file:
        # The program name before the last bracket can hold anything.
        fields = file.read().rpartition(b")")[2].split()
    # The first thread of a process can have ended before the others.
    ended = fields[0] in (b"Z", b"X") and int(fields[17]) <= 1
    return _Process(int(fields[1]), int(fields[2]), int(fields[19]), ended)


def _below(processes, root, without=()):
    """The ids of all descendants of `root`, but not those in `without` and below them."""
    children = {}
    for pid, process in processes.items():
        children.setdefault(process.parent, []).append(pid)
    found = set()
    to_visit = [root]
    while to_visit:
        for child in children.get(to_visit.pop(), ()):
            if child != root and child not in found and child not in without:
                found.add(child)
                to_visit.append(child)
    return found


def _kill(kill, pid, number=signal.SIGKILL):
    with contextlib.suppress(ProcessLookupError, PermissionError):
        kill(pid, number)


def _signal(pid, process, number=signal.SIGKILL):
    """Signals this process, and never one that has got the same id since."""
    if not hasattr(os, "pidfd_open"):
        _kill(os.kill, pid, number)
        return
    try:
        handle = os.pidfd_open(pid)
    except OSError as error:
        if error.errno != errno.ESRCH:
            _kill(os.kill, pid, number)
        return
    try:
        with contextlib.suppress(OSError):
            if _read_process(pid).start == process.start:
                signal.pidfd_send_signal(handle, number)
    finally:
        os.close(handle)


def _adopt_processes():
    """Makes Linux give this process every descendant whose own parent has ended.

    Without this they go to process 1, and nothing tells where they came from.
    """
    global _adopts
    become_subreaper = 36
    _adopts = _prctl(become_subreaper, 1, 0, 0, 0) == 0


def _find_prctl():
    """The system call `prctl` of Linux, or something that fails where it is missing."""
    if sys.platform.startswith("linux"):
        with contextlib.suppress(ImportError, OSError, AttributeError):
            import ctypes

            return ctypes.CDLL(None).prctl
    return lambda *_: -1


# Looked up once, because a forked child may not be able to load a library.
_prctl = _find_prctl()


def _collect_ended(processes, spared=()):
    """Asks for the exit codes of child processes, as process 1 would. Tells whether any
    had ended.

    Then a new look is needed: such a process can have started another one just before its
    end, after the list was made.
    """
    me = os.getpid()
    found = False
    for pid, process in processes.items():
        if process.parent == me and process.ended and pid not in spared:
            with contextlib.suppress(ChildProcessError):
                found |= os.waitpid(pid, os.WNOHANG)[0] == pid
    return found


def _has_ended_child():
    with contextlib.suppress(ChildProcessError):
        return os.waitid(os.P_ALL, 0, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None
    return False


def _note_own(processes):
    """Notes everything below this process as its own. Only while no job runs."""
    _own.clear()
    _own.update((pid, processes[pid].start) for pid in _below(processes, os.getpid()))


def _left_by(group, number, processes):
    """The processes of a job that has ended."""
    spared = {
        pid for pid, start in _own.items() if pid in processes and processes[pid].start == start
    }
    spared.update(_jobs)
    if _jobs:
        # Those of another job can be here as well. What does not tell whose it is goes with
        # the last job.
        for pid, process in processes.items():
            if process.parent == os.getpid() and process.group != group:
                if not _is_started_by(pid, number):
                    spared.add(pid)
    found = _below(processes, os.getpid(), spared)
    # Where this process does not adopt, they are no longer below it.
    found.update(
        pid for pid, process in processes.items() if process.group == group and pid not in spared
    )
    return {pid: processes[pid] for pid in found if not processes[pid].ended}


def _is_started_by(pid, number):
    try:
        with open(f"/proc/{pid}/environ", "rb") as file:
            return os.fsencode(os.path.join(_SESSION, f"j{number}", "")) in file.read()
    except OSError:
        return False


def _end_group(group, number):
    """Ends what a job has left, also outside its group, after the job itself has ended.

    Returns the ids of what is still there after some time.
    """
    end = time.monotonic() + _END_TIME
    while True:
        processes = _processes()
        unsure = _adopts and _collect_ended(processes, {*_own, *_jobs})
        left = _left_by(group, number, processes)
        if not left and not unsure:
            if not _jobs:
                _note_own(processes)
            return []
        if time.monotonic() > end:
            return list(left)
        for pid, process in left.items():
            _signal(pid, process)
        if not unsure:
            time.sleep(0.002)


def _stop_job(pid):
    """Kills a running job. `_end_group` comes after it."""
    if not _adopts:
        # Once the job has ended nobody can find those in other groups any more.
        _stop_below(pid)
    _kill(os.killpg, pid)
    # A test can have moved it to another group. Its id stays its own until `waitpid`.
    _kill(os.kill, pid)


def _stop_below(root):
    """Ends all descendants of `root`, where those that lose their parent get lost.

    They all stand still first, so that none can start another one or leave its children.
    """
    stopped = {}
    while True:
        processes = _processes()
        new = {pid: processes[pid] for pid in _below(processes, root) if pid not in stopped}
        if not new:
            break
        for pid, process in new.items():
            _signal(pid, process, signal.SIGSTOP)
        stopped.update(new)
    for pid, process in stopped.items():
        _signal(pid, process)


def _kill_started():
    """Ends all that this process started. A later run deletes the sandbox."""
    me = os.getpid()
    if not _adopts:
        # Before anything is killed, or what loses its parent gets lost.
        with contextlib.suppress(Exception):
            _stop_below(me)
    for pid in _jobs:
        _kill(os.killpg, pid)
    with contextlib.suppress(Exception):
        end = time.monotonic() + _END_TIME
        while time.monotonic() < end:
            processes = _processes()
            unsure = _collect_ended(processes)
            left = [pid for pid in _below(processes, me) if not processes[pid].ended]
            if not left and not unsure:
                break
            for pid in left:
                _signal(pid, processes[pid])
            if not unsure:
                time.sleep(0.002)


def _stop_everything():
    """Ends this process and all it started, at once. Chaos is gone or has waited enough."""
    _kill_started()
    if os.getpgrp() == os.getpid():
        os.killpg(os.getpid(), signal.SIGKILL)
    os._exit(1)


def _on_connection_signal(*_):
    try:
        gone = not _connection.socket.recv(1, socket.MSG_PEEK | socket.MSG_DONTWAIT)
    except BlockingIOError:
        gone = False
    except OSError:
        gone = True
    if gone:
        _stop_everything()


def _kill_started_at_exit(pid):
    # A process that a test forks takes this along, and only may end what is its own.
    if os.getpid() == pid:
        _kill_started()


def _watch_connection():
    """Notices a lost connection while code of the project runs in this process.

    With a signal and not a thread: a thread would cause warnings in a project that forks.
    """
    signal.signal(signal.SIGIO, _on_connection_signal)
    file = _connection.socket.fileno()
    fcntl.fcntl(file, fcntl.F_SETOWN, os.getpid())
    fcntl.fcntl(file, fcntl.F_SETFL, fcntl.fcntl(file, fcntl.F_GETFL) | os.O_ASYNC)
    # For when it was lost before the signal was switched on.
    _on_connection_signal()


def _stop_watching():
    file = _connection.socket.fileno()
    fcntl.fcntl(file, fcntl.F_SETFL, fcntl.fcntl(file, fcntl.F_GETFL) & ~os.O_ASYNC)
    signal.signal(signal.SIGIO, signal.SIG_DFL)


def _die_with_parent():
    """Lets Linux kill this process when its parent ends."""
    set_parent_death_signal = 1
    _prctl(set_parent_death_signal, signal.SIGKILL, 0, 0, 0)


# --- Hooks in the waiting process -----------------------------------------------------


# Options of pytest and its plugins that a project may have in its settings, with the value
# that suits Chaos. They are set here and not with arguments, because an argument of a plugin
# that the project has switched off stops pytest.
_OPTIONS = {
    # pytest-xdist would run the tests in processes of its own.
    "numprocesses": 0,
    "dist": "no",
    "distload": False,
    "tx": [],
    "looponfail": False,
    # These choose or order tests by an earlier run. Every session needs the same tests.
    "lf": False,
    "failedfirst": False,
    "newfirst": False,
    "stepwise": False,
    "stepwise_skip": False,
    "stepwise_reset": False,
}


@pytest.hookimpl(wrapper=True)
def pytest_load_initial_conftests(early_config):
    # pytest-cov starts measuring in this hook. A wrapper comes before every other plugin.
    for options in (early_config.known_args_namespace, early_config.option):
        if hasattr(options, "no_cov"):
            options.no_cov = True
    return (yield)


@pytest.hookimpl(wrapper=True)
def pytest_cmdline_main(config):
    for name, value in _OPTIONS.items():
        if hasattr(config.option, name):
            setattr(config.option, name, value)
    # pytest-randomly picks a new seed for every start, or that of the last one. Two sessions
    # of one audit must run the same tests in the same way. A number from the project stays.
    if getattr(config.option, "randomly_seed", None) in ("default", "last"):
        config.option.randomly_seed = 1
    # Not with `-o cache_dir=`: in strict mode that stops a project without the cache plugin.
    config._inicache["cache_dir"] = os.path.join(_SESSION, "cache")
    # pytest deletes the folders of tests that pass, and an old `--basetemp`, and goes into
    # mounts for that. Chaos deletes them all and does not.
    config._inicache["tmp_path_retention_policy"] = "all"
    if hasattr(config.option, "basetemp"):
        config.option.basetemp = os.path.join(_SESSION, "b")
    return (yield)


def pytest_collectreport(report):
    if report.failed:
        _collect_errors.append((_clean(report.nodeid), report.longreprtext))
    elif report.skipped and report.nodeid:
        _skipped_files.append({"name": _clean(report.nodeid), "why": _why_skipped(report)})


def _why_skipped(report):
    """The reason, without the word that pytest puts before it."""
    place = report.longrepr
    text = place[2] if isinstance(place, tuple) and len(place) == 3 else report.longreprtext
    # Without a reason there is only that word.
    text = str(text)
    text = "" if text == "Skipped" else text.removeprefix("Skipped: ")
    return _clean(text)[:_MESSAGE_LIMIT]


@pytest.hookimpl(tryfirst=True)
def pytest_runtestloop(session):
    if _collect_errors:
        text = "\n\n".join(f"{place}\n{error}" for place, error in _collect_errors)
        places = [place for place, _ in _collect_errors]
        _connection.send(
            {"collect_error": {"text": text[-_COLLECT_ERROR_LIMIT:], "places": places}}
        )
        raise session.Interrupted("errors during collection")
    _stop_watching()
    _serve(session)
    # Now pytest ends in the usual way, so that the project can stop what it has started for
    # the session. Chaos closes the connection when that takes too long.
    _watch_connection()
    return True


def _serve(session):
    """Forks a child for every job, until Chaos asks to stop."""
    # With `-x` from the project, pytest would end the shared fixtures after every test that
    # follows a failure. When to stop is for each job to say.
    session.config.option.maxfail = 0
    items = {}
    for item in session.items:
        items.setdefault(_clean(item.nodeid), item)

    # A child that ends makes `woken` readable, so one `poll` waits for everything.
    woken, wake = os.pipe()
    os.set_blocking(woken, False)
    os.set_blocking(wake, False)
    usual_handler = signal.signal(signal.SIGCHLD, lambda *_: None)
    signal.set_wakeup_fd(wake, warn_on_full_buffer=False)

    def leave_parent():
        """What a child does first: let go of everything that belongs to this process."""
        chaos_warm.own_group()
        _die_with_parent()
        signal.set_wakeup_fd(-1)
        signal.signal(signal.SIGCHLD, usual_handler)
        os.close(woken)
        os.close(wake)
        _connection.socket.close()
        _jobs.clear()

    poll = select.poll()
    poll.register(_connection.socket, select.POLLIN)
    poll.register(woken, select.POLLIN)
    _note_own(_processes())
    # From here on only processes that have lost their parent are given to this one.
    _write(os.path.join(_HERE, "chaos-jobs", f"{os.getpid()}-adopts"), "")
    if _Helpers._active == 0:
        # What a waiting process can import ahead of the sessions that load the project with
        # a mutant. Without the list Chaos starts those in the usual way.
        with contextlib.suppress(Exception):
            path = os.path.join(_SESSION, "modules.json")
            chaos_warm.save(path, chaos_imports.in_project)
    _connection.send({"ready": {"tests": list(items), "skipped_files": _skipped_files}})
    while True:
        ready = {file for file, _ in poll.poll()}
        if woken in ready:
            with contextlib.suppress(BlockingIOError):
                os.read(woken, 4096)
            _report_ended_jobs()
            if _adopts and _has_ended_child():
                _collect_ended(_processes(), {*_own, *_jobs})
        if _connection.socket.fileno() in ready:
            try:
                messages = _connection.receive()
            except OSError:
                messages = None
            if messages is None:
                _stop_everything()
            for message in messages:
                if "close" in message:
                    for pid in _jobs:
                        _stop_job(pid)
                    signal.set_wakeup_fd(-1)
                    signal.signal(signal.SIGCHLD, usual_handler)
                    return
                if "cancel" in message:
                    for pid, number in _jobs.items():
                        if number == message["cancel"]:
                            _stop_job(pid)
                else:
                    _start_job(session, items, message, leave_parent)


def _start_job(session, items, job, leave_parent):
    parent = os.getpid()
    try:
        pid = _fork()
    except OSError as error:
        _send_exit(job["job"], f"could not be started, fork: {error}", [])
        return
    if pid == 0:
        _child(session, items, job, leave_parent, parent)
    # Both sides do this, so that the group exists whoever comes first. The child makes sure.
    with contextlib.suppress(OSError):
        os.setpgid(pid, pid)
    _jobs[pid] = job["job"]


def _fork():
    for stream in (sys.stdout, sys.stderr):
        # Text still in the buffer would be printed by the child as well.
        with contextlib.suppress(AttributeError, ValueError, OSError):
            stream.flush()
    with warnings.catch_warnings():
        # Python warns when the project has started threads while loading. The child only
        # has this thread, and nothing the project can do about it here.
        warnings.filterwarnings(
            "ignore", message=".*multi-threaded.*fork", category=DeprecationWarning
        )
        return os.fork()


def _report_ended_jobs():
    for pid, number in list(_jobs.items()):
        ended, status = os.waitpid(pid, os.WNOHANG)
        if not ended:
            continue
        del _jobs[pid]
        # Its id can be given to a process that has nothing to do with it.
        with contextlib.suppress(FileNotFoundError):
            os.unlink(os.path.join(_HERE, "chaos-jobs", str(pid)))
        # What the tests left running in the background.
        left = _end_group(pid, number)
        code = os.waitstatus_to_exitcode(status)
        if code < 0:
            name = ""
            with contextlib.suppress(ValueError):
                name = f" ({signal.Signals(-code).name})"
            _send_exit(number, f"stopped by signal {-code}{name}", left)
        else:
            _send_exit(number, f"ended early with exit code {code}{_why_ended(number)}", left)


def _note_why(number, text):
    """Keeps why a job could not go on. Its output can be that of a test already."""
    with contextlib.suppress(Exception):
        _write(os.path.join(_SESSION, f"why-{number}"), text[-_MESSAGE_LIMIT:])


def _why_ended(number):
    path = os.path.join(_SESSION, f"why-{number}")
    try:
        with open(path, encoding="utf-8") as file:
            text = file.read()
        os.unlink(path)
    except (OSError, ValueError):
        return ""
    return f":\n{text}"


def _send_exit(number, status, left):
    """`left` is what the job started and that still runs."""
    # A closed connection shows up in the loop, which then stops everything.
    with contextlib.suppress(OSError):
        _connection.send({"exit": {"job": number, "status": status, "left": left}})


# --- A job, in the forked child -------------------------------------------------------


def _child(session, items, job, leave_parent, parent):
    """Runs the tests of one job. Never returns."""
    try:
        leave_parent()
        if os.getppid() != parent:
            # The parent ended before this child asked to be told.
            _note_why(job["job"], "pytest was gone before the job had started")
            os._exit(1)
        me = os.getpid()
        chaos = _Chaos(job["job"])
        try:
            report = os.path.join(_own_folder(session.config, job["job"]), "reached")
            _own_capture(session.config)
            text = f"{job['active']}:{report}"
            os.environ["CHAOS_JOB"] = text
            # Where `chaos_runtime` looks for the job in a process that a test starts.
            _write(os.path.join(_HERE, "chaos-jobs", str(me)), text)
            answer = {"result": _run_job(session, items, job, report, chaos)}
        except BaseException:
            answer = {"failed": traceback.format_exc()[-_MESSAGE_LIMIT:]}
        if os.getpid() != me:
            # A process that a test forked has come back out of that test.
            os._exit(1)
        chaos.tell(answer)
        if not _adopts:
            _stop_below(me)
        os._exit(0)
    except BaseException:
        with contextlib.suppress(BaseException):
            _note_why(job["job"], traceback.format_exc())
            traceback.print_exc()
    finally:
        os._exit(70)


class _Chaos:
    """The connection of a job with Chaos."""

    def __init__(self, number):
        self._number = number
        self._connect()

    def _connect(self):
        self._connection = _Connection()
        self._connection.send({"job": self._number, "pid": os.getpid()})

    def tell(self, message):
        """Returns when Chaos has it, so that it is known however this process ends."""
        try:
            self._connection.send(message)
        except OSError:
            # A test can close every open file, for example to start a daemon. The number of
            # this one may belong to another file by now, so it is not closed again.
            self._connection.socket.detach()
            self._connect()
            self._connection.send(message)
        self._connection.socket.recv(1)


def _own_folder(config, number):
    """Gives the child temporary folders of its own."""
    folder = os.path.join(_SESSION, f"j{number}")
    os.mkdir(folder, 0o700)
    temporary = os.path.join(folder, "t")
    os.mkdir(temporary, 0o700)
    os.environ["TMPDIR"] = temporary
    tempfile.tempdir = None
    basetemp = os.path.join(folder, "b")
    config.option.basetemp = basetemp
    # Made when pytest was configured, so the option alone comes too late.
    factory = getattr(config, "_tmp_path_factory", None)
    if factory is not None:
        factory._given_basetemp = Path(basetemp)
        factory._basetemp = None
    cache = getattr(config, "cache", None)
    if cache is not None:
        # What one job keeps must not change the next.
        cache._cachedir = Path(folder, "c")
    return folder


def _own_capture(config):
    """Gives the child its own files for output. Children would share the position in them.

    The objects around the files stay. Loading the project has had one as `sys.stdout`, and
    code such as `def show(text, out=sys.stdout)` keeps it.
    """
    manager = config.pluginmanager.getplugin("capturemanager")
    capture = getattr(manager, "_global_capturing", None)
    for stream in (getattr(capture, "out", None), getattr(capture, "err", None)):
        try:
            file = stream.tmpfile.fileno()
        except (AttributeError, OSError):
            # Without capture, or with `--capture=sys`, which keeps the text in memory.
            continue
        with tempfile.TemporaryFile(buffering=0) as own:
            os.dup2(own.fileno(), file, inheritable=False)


def _write(path, text):
    with open(path, "w", encoding="utf-8") as file:
        file.write(text)


class _Helpers:
    """Processes that were started while loading, or could not find their job.

    They use the mutant of the session. When one runs during a job with another mutant, the
    job cannot know what it would have done with the right one.
    """

    _folder = os.path.join(_SESSION, "helpers")
    _active = int(os.environ["CHAOS_JOB"].partition(":")[0])

    def __init__(self, active):
        self._matter = active != self._active
        self._known = set(os.listdir(self._folder))
        self._running = any(_is_running(int(pid)) for pid in self._known)

    def used_another_mutant(self):
        if not self._matter:
            return False
        return self._running or bool(set(os.listdir(self._folder)) - self._known)


def _is_running(pid):
    try:
        os.kill(pid, 0)
        with open(f"/proc/{pid}/stat", "rb") as file:
            # Ended, but its parent has not asked for the exit code.
            return file.read().rpartition(b")")[2].split()[0] != b"Z"
    except (FileNotFoundError, PermissionError):
        # No /proc on macOS, or the process of another user.
        return True
    except ProcessLookupError:
        return False


class _Reports:
    """Reads what other processes have written that they reached."""

    def __init__(self, path):
        self._path = path
        self._position = 0

    def read(self):
        try:
            with open(self._path, "rb") as file:
                file.seek(self._position)
                data = file.read()
        except FileNotFoundError:
            return set()
        self._position += len(data)
        return {int(number) for number in data.split()}


class _Run:
    """What the hooks below note down about the current test."""

    reports = None
    # What fixtures of a module or session reached, and which fixtures they asked for. Only
    # the first test sets them up, but every test that uses them depends on it.
    by_fixture = {}
    asked_by_fixture = {}
    failed = False
    skipped = False
    # Why, when the test did not run. An expected failure is no such test.
    skip = None
    message = ""
    reached = set()


def _run_job(session, items, job, report, chaos):
    chaos_runtime.start_job(job["active"], report)
    _Run.reports = _Reports(report)
    helpers = _Helpers(job["active"])

    me = os.getpid()
    chosen = [items[name] for name in job["tests"]]
    results = []

    # Of this job, of the session while it loaded, and of a process that found no job.
    lost_markers = (
        os.path.join(os.path.dirname(report), "lost"),
        os.path.join(_SESSION, "lost"),
        os.path.join(_HERE, "chaos-lost"),
    )

    def lost_process():
        return helpers.used_another_mutant() or any(map(os.path.exists, lost_markers))

    for position, item in enumerate(chosen):
        previous = results[-1] if results else None
        chaos.tell({"test": {"previous": previous, "lost_process": lost_process()}})
        following = chosen[position + 1] if position + 1 < len(chosen) else None
        results.append(_run_test(session, item, following))
        if os.getpid() != me:
            os._exit(1)
        if job["stop"] and not results[-1]["passed"]:
            break
    _tear_down_all(session)

    # Read at the end, because such a process can still be running.
    started_while_loading = _Reports(os.path.join(_SESSION, "reached")).read()
    # Linux counts in kilobytes, macOS in bytes.
    unit = 1 if sys.platform == "darwin" else 1024
    copies = [{"path": path, "token": None} for path in chaos_imports.other_copies()]
    return {
        "tests": results,
        "loading": sorted(chaos_runtime.loading | started_while_loading),
        "loaded": [
            {"path": path, "token": token}
            for path, token in chaos_runtime.tokens.items()
        ]
        + copies,
        "peak_bytes": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * unit,
        "lost_process": lost_process(),
    }


def _run_test(session, item, following):
    _Run.failed = _Run.skipped = False
    _Run.skip = None
    _Run.message = ""
    _Run.reached = chaos_runtime.start_test()
    began = time.perf_counter()
    try:
        item.config.hook.pytest_runtest_protocol(item=item, nextitem=following)
    except BaseException as error:
        # `pytest.exit` and KeyboardInterrupt end a normal run. Here they fail one test.
        _Run.failed = True
        _Run.message = f"{type(error).__name__}: {error}"
        _tear_down_all(session)
    millis = int((time.perf_counter() - began) * 1000)
    reached = _Run.reached | _Run.reports.read()
    return {
        "id": _clean(item.nodeid),
        "passed": not _Run.failed,
        "skipped": _Run.skipped and not _Run.failed,
        "skip": _skip_of(item) if not _Run.failed else None,
        "message": _Run.message[-_MESSAGE_LIMIT:],
        "millis": millis,
        "reached": sorted(reached),
    }


def _skip_of(item):
    if _Run.skip is None:
        return None
    why, is_expected = _Run.skip
    # `skipif` looks at the machine, and so does a test that skips itself. `skip` does not, and
    # neither does `xfail(run=False)`.
    return {"why": why, "always": is_expected or _is_off(item)}


def _is_off(item):
    """Whether `skip` stands in the test file. A hook of the project that adds it while pytest
    collects can have looked at the machine first, and that mark is only on the item."""
    marks = list(getattr(getattr(item, "callspec", None), "marks", ()))
    for node in item.listchain():
        thing = getattr(node, "obj", None)
        for place in getattr(thing, "__mro__", (thing,)):
            found = getattr(place, "pytestmark", ())
            marks += found if isinstance(found, (list, tuple)) else [found]
    return any(getattr(mark, "name", None) == "skip" for mark in marks)


def _tear_down_all(session):
    """Ends the fixtures that are still open after the last test or a broken one."""
    with contextlib.suppress(BaseException):
        session._setupstate.teardown_exact(None)


def pytest_runtest_logreport(report):
    if report.skipped and getattr(report, "context", None) is not None:
        # Only a subtest was skipped, the test itself goes on.
        return
    if report.failed:
        _Run.failed = True
        _Run.message = _Run.message or report.longreprtext
    elif report.skipped:
        # Expected failures are reported as skipped too.
        _Run.skipped = True
        expected = getattr(report, "wasxfail", None)
        if report.when == "teardown":
            # The test itself did run.
            return
        if expected is None:
            _Run.skip = _why_skipped(report), False
        elif "[NOTRUN]" in expected:
            why = expected.partition("[NOTRUN]")[2].strip()
            _Run.skip = _clean(why)[:_MESSAGE_LIMIT], True


@pytest.hookimpl(wrapper=True)
def pytest_fixture_setup(fixturedef, request):
    if _Run.reports is None or fixturedef.scope == "function":
        return (yield)
    _note_asked(fixturedef, request)
    during = set()
    before = chaos_runtime.swap_reached(during)
    before |= _Run.reports.read()
    try:
        return (yield)
    finally:
        during |= _Run.reports.read()
        _Run.by_fixture[fixturedef] = during
        before |= during
        chaos_runtime.swap_reached(before)


def _note_asked(fixturedef, request):
    """Keeps which fixtures this one asks for with `getfixturevalue`, now or later.

    pytest does not know that for the next tests, which only see the outer fixture.
    """
    asked = _Run.asked_by_fixture[fixturedef] = set()
    usual = request.getfixturevalue

    def getfixturevalue(argname):
        try:
            return usual(argname)
        finally:
            inner = request._fixture_defs.get(argname)
            if inner is not None:
                asked.add(inner)

    request.getfixturevalue = getfixturevalue


@pytest.hookimpl(tryfirst=True)
def pytest_runtest_teardown(item):
    request = getattr(item, "_request", None)
    to_add = list(getattr(request, "_fixture_defs", {}).values())
    added = set()
    while to_add:
        fixturedef = to_add.pop()
        if fixturedef not in added:
            added.add(fixturedef)
            _Run.reached |= _Run.by_fixture.get(fixturedef, set())
            to_add.extend(_Run.asked_by_fixture.get(fixturedef, ()))


# Last, because from here on this process stops when Chaos does.
chaos_runtime.host()
os.mkdir(_Helpers._folder, 0o700)
_write(os.path.join(_HERE, "chaos-jobs", str(os.getpid())), os.environ["CHAOS_JOB"])
# The first one registered is the last to run, after those of the project.
atexit.register(_kill_started_at_exit, os.getpid())
_adopt_processes()
_connection = _Connection()
_watch_connection()
# Chaos asked Linux to kill this process at once if Chaos ended before this point. From here
# on a lost connection ends it, after it has ended what it started, which a kill would skip.
_prctl(1, 0, 0, 0, 0)
