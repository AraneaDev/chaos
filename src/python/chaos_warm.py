"""Starts pytest sessions from a process that has already imported the installed packages.

A mutant that is reached while the project loads needs a pytest of its own. Nearly all the
time of such a start goes to importing modules from outside the project, which are the same
for every mutant. One process imports them once and waits; Chaos asks it for each session,
and it forks one.

Two parts. `record` and `save` run in a pytest session with nothing active: which modules
were imported from where, and in which environment. `serve` is the waiting process, started
as `python -m chaos_warm SOCKET MODULES`.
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
    """
    if _start is None:
        return
    kept = set()
    modules = []
    for name, module in list(sys.modules.items()):
        parent = name.rpartition(".")[0]
        if parent and parent not in kept:
            continue
        place = _place(name, module)
        if place is None or any(map(in_project, _paths(place))):
            continue
        if name not in _state_of or (_before_audited is not None and name not in _before_audited):
            continue
        kept.add(name)
        modules.append({"name": name, "place": place, "state": _state_of[name]})
    with open(path, "w", encoding="utf-8") as file:
        json.dump({"states": _states, "modules": modules}, file)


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
_AUDITED = "audited"


class _NoProject:
    """Refuses every module of the project: those belong to the session, which has a mutant."""

    in_project = None
    # The finder of `chaos_imports` asks every other finder, this one too.
    _asking = False

    @classmethod
    def find_spec(cls, name, path=None, target=None):
        if cls._asking:
            return None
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
                    raise ImportError(f"{name} is part of the project", name=name)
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


def _import_all(listing):
    """Imports each module in the environment it had in the session. Returns the count.

    What a module itself changes in the environment while it is imported stays, as it would
    in a session; the rest is put back.
    """
    import importlib
    import importlib.util

    base = dict(os.environ)
    own_changes = {}
    count = 0
    for entry in listing["modules"]:
        name = entry["name"]
        parent = name.rpartition(".")[0]
        if name in sys.modules or (parent and parent not in sys.modules):
            continue
        wanted = _changed(_changed(base, listing["states"][entry["state"]]), own_changes)
        _set_environment(wanted)
        try:
            spec = importlib.util.find_spec(name)
            if spec is None or _place_of(spec) != entry["place"]:
                continue
            importlib.import_module(name)
            count += 1
        except BaseException as error:
            if isinstance(error, KeyboardInterrupt):
                raise
            continue
        finally:
            after = dict(os.environ)
            for variable in set(after) | set(wanted):
                if after.get(variable) != wanted.get(variable):
                    own_changes[variable] = after.get(variable)
    _set_environment(_changed(base, own_changes))
    return count


def _thread_count():
    try:
        return len(os.listdir("/proc/self/task"))
    except OSError:
        import threading

        return threading.active_count()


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


def serve(socket_path, modules_path):
    """Imports, then forks a session for every request. Returns the request in the child,
    and never in this process."""
    global _prctl
    import select
    import signal

    import chaos_imports
    import chaos_runtime

    waiting = _Waiting(socket_path)
    with open(modules_path, encoding="utf-8") as file:
        listing = json.load(file)
    _NoProject.in_project = chaos_imports.in_project
    sys.meta_path.insert(0, _NoProject)
    count = _import_all(listing)
    if chaos_runtime.tokens:
        waiting.send({"unusable": _AUDITED})
        os._exit(0)
    if _thread_count() > 1:
        # A fork would take only this thread along, and what the others held stays held.
        waiting.send({"unusable": _THREADS})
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
    waiting.send({"ready": count})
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
    parent = os.getpid()
    try:
        pid = os.fork()
    except OSError as error:
        os.close(output)
        waiting.send({"failed": str(error)})
        return None
    if pid == 0:
        try:
            os.setpgid(0, 0)
            _die_with(parent)
            os.dup2(output, 1)
            os.dup2(output, 2)
            os.close(output)
            for handle in waiting.handles:
                os.close(handle)
            waiting.socket.close()
        except BaseException:
            os._exit(70)
        return 0
    # Both sides do this, so that the group exists whoever comes first.
    try:
        os.setpgid(pid, pid)
    except OSError:
        pass
    os.close(output)
    waiting.sessions.add(pid)
    waiting.send({"started": pid})
    return pid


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


def _die_with(parent):
    """As Chaos asks for its own children: ended by Linux when this parent ends. The plugin
    clears it once it has its connection."""
    set_parent_death_signal = 1
    _prctl(set_parent_death_signal, 9, 0, 0, 0)
    if os.getppid() != parent:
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
        except ChildProcessError:
            ended, status = pid, 0
        if ended:
            waiting.sessions.discard(pid)
            waiting.send(
                {"ended": {"pid": pid, "status": _status(os.waitstatus_to_exitcode(status))}}
            )


def _stop(waiting):
    """Chaos is gone or done. Ends what is left of the sessions, then this process."""
    import signal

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
    _request = serve(sys.argv[1], sys.argv[2])
    try:
        become_session(_request)
    except SystemExit:
        raise
    except BaseException:
        import traceback

        traceback.print_exc()
        sys.exit(70)
