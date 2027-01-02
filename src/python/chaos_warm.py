"""Starts pytest sessions from a process that has already imported the installed packages.

A mutant that is reached while the project loads needs a pytest of its own. Nearly all the
time of such a start goes to importing modules from outside the project, which are the same
for every mutant. One process imports them once and waits; Chaos asks it for each session,
and it forks one.

Two parts. `record` and `save` run in a pytest session with nothing active: which modules
were imported from where, and in which environment. `serve` is the waiting process, started
as `python -m chaos_warm SOCKET MODULES [LEFT_OUT]`.
"""

import json
import os
import sys

# --- In a session: what was imported, and in which environment ------------------------

# The changes of the environment since the start, one entry for each state that was seen
# when a module was imported. Variables of Chaos itself are left out.
_states = [{}]
# The index in `_states` at the import of each module.
_state_of = {}
_start = None
_last = None
# The modules that had been imported completely when the audited file began to load; None
# while it has not. A mutant can change what any later import sees.
_before_audited = None


def _plain(environment):
    return {
        os.fsdecode(name): os.fsdecode(value)
        for name, value in environment.items()
        if not os.fsdecode(name).startswith("CHAOS_")
    }


def _raw():
    # The bytes behind `os.environ`: comparing them costs nearly nothing, and this runs on
    # every import.
    return getattr(os.environ, "_data", os.environ)


def _state_now():
    global _last
    raw = _raw()
    if raw == _last:
        return len(_states) - 1
    _last = dict(raw)
    now = _plain(_last)
    changes = {name: value for name, value in now.items() if _start.get(name) != value}
    changes.update({name: None for name in _start if name not in now})
    if changes != _states[-1]:
        _states.append(changes)
    return len(_states) - 1


class _Recorder:
    """Notes the environment at the first import of every module. Finds nothing itself."""

    @staticmethod
    def find_spec(name, path=None, target=None):
        if name not in _state_of:
            _state_of[name] = _state_now()
        return None

    @staticmethod
    def invalidate_caches():
        pass


def _finished(module):
    return not getattr(getattr(module, "__spec__", None), "_initializing", False)


def _at_audited():
    global _before_audited
    _before_audited = {name for name, module in list(sys.modules.items()) if _finished(module)}


def record():
    """Called before anything of pytest or the project is imported."""
    global _start, _last
    import chaos_runtime

    _last = dict(_raw())
    _start = _plain(_last)
    for name in sys.modules:
        _state_of[name] = 0
    sys.meta_path.insert(0, _Recorder)
    chaos_runtime.at_first_load = _at_audited


def save(path, in_project):
    """Writes the modules from outside the project, in the order they were imported.

    Only those that had been imported completely before the audited file began to load.
    A module goes along only when its parent package does, and only under its own name: an
    entry that a package put in `sys.modules` under another name is no module to import.
    `early` tells whether it came before the first module of the project, which is what
    pytest loads first of the project, before any conftest.
    """
    import types

    if _start is None:
        return
    kept = set()
    modules = []
    # What a test or conftest put in `sys.modules` in place of a module.
    stubs = []
    early = True
    for name, module in list(sys.modules.items()):
        if not isinstance(module, types.ModuleType):
            stubs.append(name)
            continue
        place = _place(name, module)
        if place is None:
            continue
        if any(map(in_project, _paths(place))):
            early = False
            continue
        parent = name.rpartition(".")[0]
        if parent and parent not in kept:
            continue
        if name not in _state_of or (_before_audited is not None and name not in _before_audited):
            continue
        kept.add(name)
        modules.append(
            {"name": name, "place": place, "state": _state_of[name], "early": early}
        )
    with open(path, "w", encoding="utf-8") as file:
        json.dump({"states": _states, "modules": modules, "stubs": stubs}, file)


def _place(name, module):
    """Where a module was found: its file or kind, and its folders for a package."""
    if name in ("__main__", "__mp_main__") or getattr(module, "__name__", None) != name:
        return None
    spec = getattr(module, "__spec__", None)
    if spec is None or spec.name != name:
        return None
    return _place_of(spec)


def _place_of(spec):
    folders = spec.submodule_search_locations
    return {
        "origin": spec.origin,
        "folders": None if folders is None else [str(folder) for folder in folders],
    }


def _paths(place):
    paths = list(place["folders"] or ())
    if place["origin"] and os.path.isabs(place["origin"]):
        paths.append(place["origin"])
    return paths


# --- The waiting process --------------------------------------------------------------

# Reasons that Chaos knows, for when the process cannot be used.
_THREADS = "threads"
_FILES = "files"
_AUDITED = "audited"
_AGAIN = "again"

# Why a package is left out, for the report. Chaos shows the names only.
_STARTS_A_THREAD = "thread"
_KEEPS_A_FILE = "file"
_NATIVE = "native"
_NEEDS_ANOTHER = "needs"


class _LeftOut(BaseException):
    """Stops the import of a package that has to be left out, and of every package that
    imports it. Not an ImportError, which a package could catch to go on without it."""

    def __init__(self, name, why):
        super().__init__(name)
        self.why = why


class _NoProject:
    """Refuses every module of the project, which belongs to the session that has the
    mutant, and the packages that are left out."""

    in_project = None
    left_out = set()
    # The finder of `chaos_imports` asks every other finder, this one too.
    _asking = False

    @classmethod
    def find_spec(cls, name, path=None, target=None):
        if cls._asking:
            return None
        if name.partition(".")[0] in cls.left_out or name in cls.left_out:
            raise _LeftOut(name, _NEEDS_ANOTHER)
        cls._asking = True
        try:
            for finder in list(sys.meta_path):
                find_spec = getattr(finder, "find_spec", None)
                if finder is cls or find_spec is None:
                    continue
                spec = find_spec(name, path, target)
                if spec is None:
                    continue
                if any(map(cls.in_project, _paths(_place_of(spec)))):
                    raise _LeftOut(name, _NEEDS_ANOTHER)
                return spec
            return None
        finally:
            cls._asking = False

    @staticmethod
    def invalidate_caches():
        pass


def _set_environment(wanted):
    for name in [name for name in os.environ if name not in wanted]:
        del os.environ[name]
    for name, value in wanted.items():
        if os.environ.get(name) != value:
            os.environ[name] = value


def _changed(environment, changes):
    """`environment` with `changes`, in which None means that a variable is gone."""
    result = dict(environment)
    for name, value in changes.items():
        if value is None:
            result.pop(name, None)
        else:
            result[name] = value
    return result


class _Traces:
    """What a process has that a fork shares or loses: threads, open files, files in its
    temporary folder and, where threads of native code cannot be seen, native code."""

    def __init__(self, temporary):
        import importlib.machinery
        import sysconfig

        self.temporary = temporary
        self.linux = sys.platform.startswith("linux")
        self.native_suffixes = tuple(importlib.machinery.EXTENSION_SUFFIXES)
        self.standard = tuple(
            os.path.join(os.path.realpath(folder), "")
            for folder in {sysconfig.get_path("stdlib"), sysconfig.get_path("platstdlib")}
            if folder
        )
        self.now = self.look()

    def look(self):
        return (_threads(self.linux), _open_files(self.linux), _listing(self.temporary))

    def new_since(self, modules_before):
        """Why what happened since the last look cannot be forked, or None."""
        threads, files, listing = self.now
        self.now = self.look()
        if self.now[0] - threads:
            return _STARTS_A_THREAD
        if self.now[1] - files or self.now[2] != listing:
            return _KEEPS_A_FILE
        if not self.linux:
            for name in set(sys.modules) - modules_before:
                origin = getattr(getattr(sys.modules[name], "__spec__", None), "origin", None)
                if (
                    isinstance(origin, str)
                    and origin.endswith(self.native_suffixes)
                    and not os.path.realpath(origin).startswith(self.standard)
                ):
                    return _NATIVE
        return None


def _threads(linux):
    if linux:
        try:
            return set(os.listdir("/proc/self/task"))
        except OSError:
            pass
    import threading

    return {thread.ident for thread in threading.enumerate()}


def _open_files(linux):
    found = set()
    try:
        numbers = os.listdir("/proc/self/fd" if linux else "/dev/fd")
    except OSError:
        return found
    for number in numbers:
        try:
            status = os.fstat(int(number))
        except (OSError, ValueError):
            # The folder that was listed, closed by now.
            continue
        found.add((number, status.st_dev, status.st_ino))
    return found


def _listing(folder):
    try:
        return sorted(os.listdir(folder))
    except OSError:
        return None


def _forget(modules_before):
    for name in set(sys.modules) - modules_before:
        del sys.modules[name]


def _import_all(listing, temporary):
    """Imports the packages one by one, each module in the environment it had in the
    session. Gives the packages left out with the reason.

    A package that starts a thread, keeps a file open or writes to the temporary folder
    while it is imported is left out, and so is every package that imports one. Its modules
    are forgotten again, but what it started stays. What the earliest modules change in the
    environment stays, as pytest has it before it loads the project; the rest is put back.
    """
    import importlib
    import importlib.util

    base = dict(os.environ)
    early_changes = {}
    traces = _Traces(temporary)
    left_out = {}
    for entry in listing["modules"]:
        name = entry["name"]
        parent = name.rpartition(".")[0]
        if name.partition(".")[0] in _NoProject.left_out:
            continue
        if name in sys.modules or (parent and parent not in sys.modules):
            continue
        wanted = _changed(base, listing["states"][entry["state"]])
        _set_environment(wanted)
        modules_before = set(sys.modules)
        why = None
        try:
            spec = importlib.util.find_spec(name)
            if spec is None or _place_of(spec) != entry["place"]:
                continue
            importlib.import_module(name)
        except _LeftOut as left:
            why = left.why
        except KeyboardInterrupt:
            raise
        except BaseException:
            pass
        finally:
            after = dict(os.environ)
            if entry.get("early"):
                for variable in set(after) | set(wanted):
                    if after.get(variable) != wanted.get(variable):
                        early_changes[variable] = after.get(variable)
        why = why or traces.new_since(modules_before)
        if why is not None:
            top = name.partition(".")[0]
            _forget(modules_before)
            _NoProject.left_out.add(top)
            left_out[top] = why
    _set_environment(_changed(base, early_changes))
    return left_out


class _Waiting:
    def __init__(self, path):
        import socket

        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.connect(path)
        self.rest = b""
        self.handles = []
        self.sessions = set()

    def send(self, message):
        self.socket.sendall(json.dumps(message).encode() + b"\n")

    def receive(self):
        """The requests that have arrived, or None when Chaos has closed the connection."""
        import socket

        data, handles, _, _ = socket.recv_fds(self.socket, 65536, 4)
        self.handles.extend(handles)
        if not data:
            return None
        *lines, self.rest = (self.rest + data).split(b"\n")
        return [json.loads(line) for line in lines]



def _close_inherited():
    """Chaos gives only 0 to 2. A file that a left-out package opened without closing it on
    `execve` would otherwise be shared by every forked session. Python opens its own files
    so that they do not survive `execve`, and those stay."""
    try:
        numbers = os.listdir("/proc/self/fd" if sys.platform.startswith("linux") else "/dev/fd")
    except OSError:
        return
    for number in map(int, numbers):
        if number < 3:
            continue
        try:
            if os.get_inheritable(number):
                os.close(number)
        except OSError:
            # The folder that was listed, closed by now.
            pass


def serve(socket_path, modules_path, given=None):
    """Imports, then forks a session for every request. Returns the request in the child,
    and never in this process.

    When a package has to be left out, what it started stays in this process, so it starts
    anew without that package, once: `given` holds what is known to be left out by then.
    """
    global _prctl
    import select
    import signal
    import time

    import chaos_imports
    import chaos_runtime

    _close_inherited()
    given = json.loads(given) if given else {"left_out": {}, "last": False}
    known = dict(given["left_out"])
    first_pass = given.get("first_pass", 0.0)
    base = dict(os.environ)
    temporary = base.get("TMPDIR")
    with open(modules_path, encoding="utf-8") as file:
        listing = json.load(file)
    _NoProject.in_project = chaos_imports.in_project
    _NoProject.left_out = set(known) | set(listing.get("stubs", ()))
    sys.meta_path.insert(0, _NoProject)
    began = time.perf_counter()
    found = _import_all(listing, temporary)
    seconds = time.perf_counter() - began
    if found and not given["last"]:
        known.update(found)
        again = json.dumps({"left_out": known, "last": True, "first_pass": first_pass + seconds})
        arguments = [sys.executable, "-m", "chaos_warm", socket_path, modules_path, again]
        os.execve(sys.executable, arguments, base)
    try:
        # It can hold values from a `.env` file of the project.
        os.unlink(modules_path)
    except OSError:
        pass
    waiting = _Waiting(socket_path)
    if found:
        # A package did something else the second time.
        unusable = _AGAIN
    elif chaos_runtime.tokens:
        unusable = _AUDITED
    elif len(_threads(sys.platform.startswith("linux"))) > 1:
        # A fork would take only this thread along, and what the others held stays held.
        unusable = _THREADS
    else:
        unusable = None
    if unusable is not None:
        waiting.send({"unusable": unusable})
        os._exit(0)

    _prctl = _find_prctl()
    woken, wake = os.pipe()
    os.set_blocking(woken, False)
    os.set_blocking(wake, False)
    signal.signal(signal.SIGCHLD, lambda *_: None)
    signal.set_wakeup_fd(wake, warn_on_full_buffer=False)
    poll = select.poll()
    poll.register(waiting.socket, select.POLLIN)
    poll.register(woken, select.POLLIN)
    # A forked session gets a temporary folder of its own, but a module may have kept the
    # path of this one. What one session leaves there, the next would see.
    temporary_files = _listing(temporary)
    ready = {"seconds": seconds, "first_pass": first_pass, "left_out": known}
    waiting.send({"ready": ready})
    while True:
        ready = {file for file, _ in poll.poll()}
        if woken in ready:
            try:
                os.read(woken, 4096)
            except BlockingIOError:
                pass
            _report_ended(waiting)
        if waiting.socket.fileno() not in ready:
            continue
        try:
            requests = waiting.receive()
        except OSError:
            requests = None
        if requests is None:
            _stop(waiting)
        for request in requests:
            if _listing(temporary) != temporary_files:
                if waiting.handles:
                    # The output of the session that will not be: no later one may get it.
                    os.close(waiting.handles.pop(0))
                waiting.send({"unusable": _FILES})
                continue
            pid = _fork(waiting, request)
            if pid == 0:
                signal.set_wakeup_fd(-1)
                signal.signal(signal.SIGCHLD, signal.SIG_DFL)
                os.close(woken)
                os.close(wake)
                return request["start"]


def _fork(waiting, request):
    if not waiting.handles:
        waiting.send({"failed": "no output was given"})
        return None
    output = waiting.handles.pop(0)
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.flush()
        except (AttributeError, ValueError, OSError):
            pass
    # Python seeds `random` anew in a forked child. A package may have seeded it on import.
    random = sys.modules.get("random")
    seeded = random.getstate() if random is not None else None
    parent = os.getpid()
    try:
        pid = os.fork()
    except OSError as error:
        os.close(output)
        waiting.send({"failed": f"fork: {error}"})
        return None
    if pid == 0:
        try:
            own_group()
            _die_with(parent, output)
            if seeded is not None:
                random.setstate(seeded)
            os.dup2(output, 1)
            os.dup2(output, 2)
            os.close(output)
            for handle in waiting.handles:
                os.close(handle)
            waiting.socket.close()
        except BaseException:
            import traceback

            _say_to(output, traceback.format_exc())
            os._exit(70)
        return 0
    # Both sides do this, so that the group exists whoever comes first. The child makes sure.
    try:
        os.setpgid(pid, pid)
    except OSError:
        pass
    os.close(output)
    waiting.sessions.add(pid)
    waiting.send({"started": pid})
    return pid


def own_group():
    """Gives this forked child a process group of its own, which is killed as a whole later.

    The parent asks for the same at the same moment. macOS then refuses one of the two now and
    then. That is no error when the group is there, and otherwise it may be there a moment later.
    A child that stays in the group of its parent may not go on.
    """
    import time

    for wait in (0.001, 0.01, 0.1, None):
        try:
            os.setpgid(0, 0)
            return
        except PermissionError:
            if os.getpgrp() == os.getpid():
                return
            if wait is None:
                raise
        time.sleep(wait)


def _find_prctl():
    """The system call `prctl` of Linux, or something that does nothing where it is missing."""
    if sys.platform.startswith("linux"):
        try:
            import ctypes

            return ctypes.CDLL(None).prctl
        except (ImportError, OSError, AttributeError):
            pass
    return lambda *_: -1


# Looked up before any fork, because a forked child may not be able to load a library.
_prctl = None


def _say_to(output, text):
    """Writes to the output of a session, which has become that of the process or not yet."""
    for file in (output, 2):
        try:
            os.write(file, text.encode("utf-8", "replace"))
            return
        except OSError:
            pass


def _die_with(parent, output):
    """As Chaos asks for its own children: ended by Linux when this parent ends. The plugin
    clears it once it has its connection."""
    set_parent_death_signal = 1
    _prctl(set_parent_death_signal, 9, 0, 0, 0)
    if os.getppid() != parent:
        _say_to(output, "the waiting process was gone before the session had started\n")
        os._exit(1)


def _status(code):
    if code < 0:
        import signal

        try:
            return f"signal: {-code} ({signal.Signals(-code).name})"
        except ValueError:
            return f"signal: {-code}"
    return f"exit status: {code}"


def _report_ended(waiting):
    for pid in list(waiting.sessions):
        try:
            ended, status = os.waitpid(pid, os.WNOHANG)
            text = ended and _status(os.waitstatus_to_exitcode(status))
        except ChildProcessError:
            # `session.rs` knows this text.
            ended, text = pid, "not known"
        if ended:
            waiting.sessions.discard(pid)
            waiting.send({"ended": {"pid": pid, "status": text}})


# More than `_END_TIME` of the plugin, in which a session ends what it has started.
_SESSION_END_TIME = 4


def _stop(waiting):
    """Chaos is gone or done. Ends what is left of the sessions, then this process."""
    import signal
    import time

    # It gets here at the same moment as a session notices that Chaos is gone, and only the session
    # can find what its jobs have started. Linux ends this process together with Chaos, but closes
    # the connections before that, so there too it can come here first.
    end = time.monotonic() + _SESSION_END_TIME
    while waiting.sessions and time.monotonic() < end:
        for pid in list(waiting.sessions):
            try:
                if os.waitpid(pid, os.WNOHANG)[0]:
                    waiting.sessions.discard(pid)
            except ChildProcessError:
                waiting.sessions.discard(pid)
        time.sleep(0.01)
    for pid in waiting.sessions:
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass
    os._exit(0)


def become_session(request):
    """Turns the forked child into `python -m pytest ...` as Chaos would have started it."""
    import importlib
    import runpy
    import types

    import chaos_runtime

    sys.meta_path.remove(_NoProject)
    for name, value in request["environment"]:
        os.environ[name] = os.fsdecode(bytes(value))
    os.chdir(bytes(request["folder"]))
    importlib.invalidate_caches()
    tempfile = sys.modules.get("tempfile")
    if tempfile is not None:
        # It keeps the folder of the first call, which was that of this process.
        tempfile.tempdir = None
    chaos_runtime.read_job()
    sys.argv = ["-m", *(os.fsdecode(bytes(argument)) for argument in request["arguments"])]
    sys.modules["__main__"] = types.ModuleType("__main__")
    runpy._run_module_as_main("pytest")


if __name__ == "__main__":
    _request = serve(*sys.argv[1:4])
    try:
        become_session(_request)
    except SystemExit:
        raise
    except BaseException:
        import traceback

        traceback.print_exc()
        sys.exit(70)
