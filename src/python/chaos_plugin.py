"""The pytest plugin of Chaos.

pytest starts once and collects. Instead of running the tests it then waits for jobs from
Chaos. Every job runs in a forked child, which has everything loaded already and one mutant
switched on. Messages are lines of JSON over a Unix socket.
"""

import atexit
import contextlib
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

import chaos_imports
import chaos_runtime
import pytest

_HERE = os.path.dirname(os.path.abspath(__file__))
# The folder of this session. Taken out of the environment, where tests could trip over it.
_SESSION = os.environ.pop("CHAOS_SESSION")

_MESSAGE_LIMIT = 4000
_COLLECT_ERROR_LIMIT = 64 * 1024

_collect_errors = []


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


def _parents():
    """Every process on the system with its parent."""
    found = {}
    if os.path.isdir("/proc/self"):
        for name in os.listdir("/proc"):
            if name.isdigit():
                with contextlib.suppress(OSError, ValueError, IndexError):
                    with open(f"/proc/{name}/stat", "rb") as file:
                        # The program name before the last bracket can hold anything.
                        found[int(name)] = int(file.read().rpartition(b")")[2].split()[1])
    else:
        listing = subprocess.run(
            ["/bin/ps", "-A", "-o", "pid=,ppid="], stdout=subprocess.PIPE, check=False
        )
        for line in listing.stdout.splitlines():
            pid, parent = line.split()
            found[int(pid)] = int(parent)
    return found


def _kill(kill, pid):
    with contextlib.suppress(ProcessLookupError, PermissionError):
        kill(pid, signal.SIGKILL)


def _end_group(group):
    """Kills a process group and tells whether it is gone, after at most 2 seconds."""
    _kill(os.killpg, group)
    # Chaos puts the project back after this, and a process that is being killed can still
    # finish a write. Chaos waits longer than this, see `JOB_END_TIME` in `session.rs`.
    end = time.monotonic() + 2
    while True:
        try:
            os.killpg(group, 0)
        except (ProcessLookupError, PermissionError):
            # macOS gives the second one when only ended processes are left.
            return True
        if time.monotonic() > end:
            return not _has_running(group)
        time.sleep(0.002)


def _has_running(group):
    """Whether a group has more than ended processes that nobody has asked the exit code of.

    Those stay for ever in a container without an init process, and write nothing.
    """
    if not os.path.isdir("/proc/self/task"):
        return True
    for pid in filter(str.isdigit, os.listdir("/proc")):
        with contextlib.suppress(OSError, ValueError):
            with open(f"/proc/{pid}/stat", "rb") as file:
                state, _, member_of = file.read().rpartition(b")")[2].split()[:3]
            # The first thread of a process can have ended before the others.
            ended = state in b"ZX" and len(os.listdir(f"/proc/{pid}/task")) <= 1
            if int(member_of) == group and not ended:
                return True
    return False


def _kill_started():
    """Ends all that this process started. A later run deletes the sandbox."""
    below = {os.getpid()}
    with contextlib.suppress(Exception):
        parents = _parents()
        size = 0
        while size != len(below):
            size = len(below)
            below.update(pid for pid, parent in parents.items() if parent in below)
    for pid in _jobs:
        _kill(os.killpg, pid)
    for pid in below - {os.getpid()}:
        _kill(os.kill, pid)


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


def _parent_death_signal():
    """A function that lets Linux kill the calling process when its parent ends."""
    if not sys.platform.startswith("linux"):
        return lambda: None
    try:
        import ctypes

        prctl = ctypes.CDLL(None).prctl
    except (ImportError, OSError, AttributeError):
        return lambda: None
    set_parent_death_signal = 1
    return lambda: prctl(set_parent_death_signal, signal.SIGKILL, 0, 0, 0)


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
    die_with_parent = _parent_death_signal()

    def leave_parent():
        """What a child does first: let go of everything that belongs to this process."""
        os.setpgid(0, 0)
        die_with_parent()
        signal.set_wakeup_fd(-1)
        signal.signal(signal.SIGCHLD, usual_handler)
        os.close(woken)
        os.close(wake)
        _connection.socket.close()
        _jobs.clear()

    poll = select.poll()
    poll.register(_connection.socket, select.POLLIN)
    poll.register(woken, select.POLLIN)
    _connection.send({"ready": list(items)})
    while True:
        ready = {file for file, _ in poll.poll()}
        if woken in ready:
            with contextlib.suppress(BlockingIOError):
                os.read(woken, 4096)
            _report_ended_jobs()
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
                        _kill(os.killpg, pid)
                    signal.set_wakeup_fd(-1)
                    signal.signal(signal.SIGCHLD, usual_handler)
                    return
                if "cancel" in message:
                    for pid, number in _jobs.items():
                        if number == message["cancel"]:
                            _kill(os.killpg, pid)
                else:
                    _start_job(session, items, message, leave_parent)


def _start_job(session, items, job, leave_parent):
    parent = os.getpid()
    try:
        pid = _fork()
    except OSError as error:
        _send_exit(job["job"], f"could not be started: {error}", True)
        return
    if pid == 0:
        _child(session, items, job, leave_parent, parent)
    # Both sides do this, so that the group exists whoever comes first.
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
        gone = _end_group(pid)
        code = os.waitstatus_to_exitcode(status)
        if code < 0:
            with contextlib.suppress(ValueError):
                code = signal.Signals(-code).name
            _send_exit(number, f"stopped by signal {code}", gone)
        else:
            _send_exit(number, f"ended early with exit code {code}", gone)


def _send_exit(number, status, gone):
    """`gone` is false when something that the job started still runs."""
    # A closed connection shows up in the loop, which then stops everything.
    with contextlib.suppress(OSError):
        _connection.send({"exit": {"job": number, "status": status, "gone": gone}})


# --- A job, in the forked child -------------------------------------------------------


def _child(session, items, job, leave_parent, parent):
    """Runs the tests of one job. Never returns."""
    try:
        leave_parent()
        if os.getppid() != parent:
            # The parent ended before this child asked to be told.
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
        os._exit(0)
    except BaseException:
        with contextlib.suppress(BaseException):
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
        "message": _Run.message[-_MESSAGE_LIMIT:],
        "millis": millis,
        "reached": sorted(reached),
    }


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
_connection = _Connection()
_watch_connection()
