"""Notices when the project starts a Python that could load the original project.

With an editable install every Python can import the project from its original place.
`chaos_imports` prevents that, but only in a process that gets PYTHONPATH and reads it. In
any other process the tests would silently run the original code, without a mutant.
"""

import os
import re
import shutil
import sys

import chaos_runtime

_HERE = os.path.dirname(os.path.abspath(__file__))
_EVENTS = frozenset(("subprocess.Popen", "os.exec", "os.posix_spawn"))
_PYTHON = re.compile(r"python[\d.]*t?$")


def watch():
    """From now on a job is marked when it, or a process it forks, starts such a Python."""
    sys.addaudithook(_on_event)


def _on_event(event, arguments):
    # Python calls this for every import and every opened file, so nothing comes first.
    if event in _EVENTS:
        try:
            # All three start with the program and its arguments, and end with the variables.
            if _escapes(arguments[0], arguments[1], arguments[-1]):
                chaos_runtime.mark_lost()
        except Exception:
            # An error here would stop the start. Wrong arguments are for Python to refuse.
            pass


def _escapes(program, arguments, variables):
    options = _python_options(os.fsdecode(program), arguments)
    if options is None:
        return False
    variables = dict(os.environ if variables is None else variables)
    path = variables.get("PYTHONPATH", variables.get(b"PYTHONPATH", ""))
    return _HERE not in os.fsdecode(path).split(os.pathsep) or _ignores_path(options)


def _python_options(program, arguments):
    """What comes after the name of the interpreter, None when the program is not Python."""
    if _PYTHON.match(os.path.basename(program)):
        return [os.fsdecode(argument) for argument in arguments[1:]]
    # A command of an installed package is a script that names its interpreter.
    script = shutil.which(program)
    if script is None:
        return None
    with open(script, "rb") as file:
        start = file.read(512)
    # Two lines, because for a long path the first one is `#!/bin/sh`.
    lines = start.split(b"\n")[:2]
    if not start.startswith(b"#!") or b"python" not in b"".join(lines):
        return None
    return [
        os.fsdecode(word) for word in lines[0].split()[1:] if word.startswith(b"-")
    ]


def _ignores_path(options):
    """Whether these options keep Python from reading PYTHONPATH or `sitecustomize`."""
    options = iter(options)
    for option in options:
        if not option.startswith("-") or option in ("-", "--"):
            return False
        if option.startswith("--"):
            if option == "--check-hash-based-pycs":
                next(options, None)
            continue
        for position, letter in enumerate(option[1:], 2):
            if letter in "IES":
                return True
            if letter in "cm":
                # The rest is the program and its own arguments.
                return False
            if letter in "WX":
                # Takes the rest of this word, else the next one.
                if position == len(option):
                    next(options, None)
                break
    return False
