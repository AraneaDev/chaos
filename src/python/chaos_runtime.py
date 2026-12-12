"""The switches inside the audited file, and the record of which ones were reached.

The audited file imports this module, in pytest and in every Python process that a test
starts. Which mutant is active is kept here in memory. `CHAOS_JOB` is read once, on import,
so a test that empties the environment does not switch the mutant off.
"""

import os

_HERE = os.path.dirname(os.path.abspath(__file__))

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


def _read_job():
    global _active, _job_report, _report
    active, _, report = os.environ.get("CHAOS_JOB", "").partition(":")
    if report:
        _active = int(active)
        _job_report = _report = report


def on(number):
    """Notes that mutant `number` is reached, and tells whether it is the active one."""
    (loading if _loading_depth else _reached).add(number)
    if _report is not None and number not in _reported:
        _write_report(number)
    return number == _active


def begin(token, path):
    """The first line of the audited file."""
    global _loading_depth
    tokens[path] = token
    _loading_depth += 1
    if _job_report is None:
        _mark_lost()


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
    global _active, _job_report
    _active = active
    _job_report = report
    host()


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


def _write_report(number):
    # Written at once and not at exit, because tests often kill the processes they start.
    # One small append is never mixed with that of another process.
    _reported.add(number)
    try:
        file = os.open(_report, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        try:
            os.write(file, b"%d\n" % number)
        finally:
            os.close(file)
    except OSError:
        # The job is over and its folder is gone. The tested program must not notice.
        pass


def _mark_lost():
    """This process cannot know which mutant is active, so its job must be told.

    The job is recognised by its process id, which is the group of everything it starts.
    A process in a group of its own still has the job as its parent.
    """
    owner = "unknown"
    for pid in (os.getpgrp(), os.getppid()):
        if os.path.exists(os.path.join(_HERE, "chaos-jobs", str(pid))):
            owner = str(pid)
            break
    try:
        with open(os.path.join(_HERE, "chaos-lost", owner), "w"):
            pass
    except OSError:
        pass


def _after_fork():
    # A process that a test forks has its own copy of the sets, so it writes a report too.
    global _report, _reported
    _report = _job_report
    _reported = set()


_read_job()
os.register_at_fork(after_in_child=_after_fork)
