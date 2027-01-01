"""The switches inside the audited file, and the record of which ones were reached.

The audited file imports this module, in pytest and in every Python process that a test
starts. Which mutant is active is kept here in memory. It is looked up once, on import, so a
test that empties the environment does not switch the mutant off.
"""

import os

_HERE = os.path.dirname(os.path.abspath(__file__))
# A file for pytest and for every running job, named after its process id. It holds the same
# text as `CHAOS_JOB` does there.
_JOBS = os.path.join(_HERE, "chaos-jobs")

# Path of every audited file this process has loaded, with the token its header carries.
tokens = {}
# Ids reached while the audited file was being loaded, over the life of the process.
loading = set()

_active = 0
# Ids reached outside loading go here. The plugin puts in a new set for every test.
_reached = set()
# More than 0 between `begin` and `end`.
_loading_depth = 0

# The file of the current job where processes started by a test write what they reach.
_job_report = None
# The same path in a process that has to write there, None in pytest itself.
_report = None
_reported = set()
# Whether it only knows the job of the session: no mutant, or the one that is active while
# the project loads.
_tied_to_loading = False
_registered = False
# Called once, at the first line of the audited file. `chaos_warm` notes there which modules
# had been imported before any code of the file ran.
at_first_load = None


class NeverRaised(Exception):
    """What a mutated `except` catches instead of its own type. Nothing raises it, so the
    handler never runs."""


class _NoItems:
    """An `async for` over this runs zero times."""

    def __aiter__(self):
        return self

    async def __anext__(self):
        raise StopAsyncIteration


NO_ITEMS = _NoItems()


def itself(value):
    """Hides a constant from the compiler, which warns about `is` next to one."""
    return value


def read_job():
    """Finds the job of a started process. Also called in a session that was forked from the
    waiting process of `chaos_warm`, which had no job.

    The process id of a job is the group of everything it starts, and the parent of what it
    starts in another group. That goes before the environment, which a test can have saved
    while pytest was still loading.
    """
    global _active, _job_report, _report, _tied_to_loading
    text = _job_above() or os.environ.get("CHAOS_JOB", "")
    active, _, report = text.partition(":")
    if report:
        _active = int(active)
        _job_report = _report = report
        # `s-1/reached` belongs to the session, `s-1/j4/reached` to a job.
        _tied_to_loading = os.path.basename(os.path.dirname(report)).startswith("s-")


def _job_above():
    places = [os.getpgrp()]
    parent = os.getppid()
    # The waiting pytest process is also the parent of what has lost its own, and then says
    # nothing about the job.
    if not os.path.exists(os.path.join(_JOBS, f"{parent}-adopts")):
        places.append(parent)
    for pid in places:
        try:
            with open(os.path.join(_JOBS, str(pid)), encoding="utf-8") as file:
                return file.read()
        except OSError:
            continue
    return None


def on(number):
    """Notes that mutant `number` is reached, and tells whether it is the active one."""
    return not none(number, number)


def none(first, last):
    """Notes that the mutants `first` to `last`, which are all at one place, are reached, and
    tells whether none of them is the active one."""
    # They are always noted together, so the first one tells whether that was done.
    seen = loading if _loading_depth else _reached
    if first not in seen:
        seen.update(range(first, last + 1))
    if _report is not None and first not in _reported:
        _write_report(range(first, last + 1))
    return not first <= _active <= last


def begin(token, path):
    """The first line of the audited file."""
    global _loading_depth, at_first_load
    if at_first_load is not None:
        first, at_first_load = at_first_load, None
        first()
    tokens[path] = token
    _loading_depth += 1
    if _job_report is None:
        mark_lost()
    if _report is not None:
        _register()


def end(token):
    """The last line of the audited file."""
    global _loading_depth
    # Never below 0: a load that failed has no `end`, and `start_test` has reset the count.
    _loading_depth = max(0, _loading_depth - 1)


def host():
    """Called in the pytest process, which reports over its connection, not in a file."""
    global _report
    _report = None


def start_job(active, report):
    """Called in a forked child of pytest, before its first test."""
    global _active, _job_report, _tied_to_loading
    _active = active
    _job_report = report
    _tied_to_loading = False
    # Reached while pytest collected: by the top of a test file or a list of parameters.
    loading.update(swap_reached(set()))
    host()


def switch(active):
    """Makes another mutant the active one, in this process only."""
    global _active
    _active = active


def start_test():
    """Begins a new record, and returns the set that fills up from now on."""
    global _loading_depth
    # A load that failed halfway never came to `end`.
    _loading_depth = 0
    new = set()
    swap_reached(new)
    return new


def swap_reached(new):
    """Records in the set `new` from now on, and returns the one used until now."""
    global _reached
    old, _reached = _reached, new
    return old


def _write_report(numbers):
    # Written at once and not at exit, because tests often kill the processes they start.
    # One small append is never mixed with that of another process.
    _reported.update(numbers)
    _register()
    try:
        file = os.open(_report, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        try:
            os.write(file, b"".join(b"%d\n" % number for number in numbers))
        finally:
            os.close(file)
    except OSError:
        # The job is over and its folder is gone. The tested program must not notice.
        pass


def _register():
    """Leaves the id of a process that keeps the mutant of the session.

    While it runs, the jobs of the session cannot trust what it does.
    """
    global _registered
    if _registered or not _tied_to_loading:
        return
    _registered = True
    try:
        with open(
            os.path.join(os.path.dirname(_report), "helpers", str(os.getpid())), "w"
        ):
            pass
    except OSError:
        pass


def mark_lost():
    """Tells the job that a process may not have used its mutant."""
    if _job_report is None:
        # It can belong to any job, so all of them get to know.
        marker = os.path.join(_HERE, "chaos-lost")
    else:
        marker = os.path.join(os.path.dirname(_job_report), "lost")
    try:
        with open(marker, "w"):
            pass
    except OSError:
        pass


def _after_fork():
    # A process that a test forks has its own copy of the sets, so it writes a report too.
    global _report, _reported, _registered
    _report = _job_report
    _reported = set()
    _registered = False


read_job()
os.register_at_fork(after_in_child=_after_fork)
