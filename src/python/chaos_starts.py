"""Notices when the project starts a Python that could load the original project.

With an editable install every Python can import the project from its original place.
`chaos_imports` prevents that, but only in a process that gets PYTHONPATH and reads it. In
any other process the tests would silently run the original code, without a mutant.

A command for a shell is judged by its text. What stays invisible is what a file does that
the command runs: a shell script, Makefile or other program that changes the variables
itself, or starts `python -I`. The same goes for a Python that the command names through a
shell variable.
"""

import os
import re
import sys

import chaos_runtime

_HERE = os.path.dirname(os.path.abspath(__file__))
_EVENTS = frozenset(("subprocess.Popen", "os.exec", "os.posix_spawn", "os.system"))
_PYTHON = re.compile(r"python[\d.]*t?$")
_SHELL = re.compile(r"(ba|da|a|z|k|fi|c|tc)?sh$")
# Programs that start the program in their arguments.
_WRAPPERS = frozenset(("env", "nice", "nohup", "timeout", "xargs"))
# Programs that often start Python without naming it.
_RUNNERS = frozenset(("make", "just", "uv"))

# A call of Python in a command, with the words after it. Also inside quotes.
_CALL = re.compile(r"(?<![\w.-])python[\d.]*t?(?![\w./-])[\"']?((?:[ \t]+[^\s;&|]+)*)")
_EMPTY_VARIABLES = re.compile(r"\benv\s+(-\S+\s+)*(-\w*i|--ignore-environment|-\s)")
_BETWEEN_WORDS = re.compile(r"[\s;&|()<>`\"']+")


def watch():
    """From now on a job is marked when it, or a process it forks, starts such a Python."""
    sys.addaudithook(_on_event)


def _on_event(event, arguments):
    # Python calls this for every import and every opened file, so nothing comes first.
    if event in _EVENTS:
        try:
            if event == "os.system":
                lost = _command_escapes(os.fsdecode(arguments[0]), os.environ)
            else:
                # These start with the program and its arguments, and end with the variables.
                program, words, variables = arguments[0], arguments[1], arguments[-1]
                lost = _program_escapes(
                    os.fsdecode(program),
                    [os.fsdecode(word) for word in words[1:]],
                    dict(os.environ if variables is None else variables),
                )
            if lost:
                chaos_runtime.mark_lost()
        except Exception:
            # An error here would stop the start. Wrong arguments are for Python to refuse.
            pass


def _program_escapes(program, words, variables):
    name = os.path.basename(program)
    if _PYTHON.match(name):
        return _is_cut_off(variables) or _ignores_path(words)
    if name in _WRAPPERS or name in _RUNNERS:
        return _command_escapes(" ".join([name, *words]), variables)
    if not _SHELL.match(name):
        interpreter, options = _interpreter(program, variables)
        if interpreter == "python":
            return _is_cut_off(variables) or _ignores_path(options)
        # A script for a shell can start anything. Other programs do not start Python.
        return interpreter == "sh" and _is_cut_off(variables)
    command = _shell_command(words)
    if command is None:
        return _is_cut_off(variables)
    return _command_escapes(command, variables)


def _shell_command(words):
    """The text after `-c`, None when the shell reads its commands from a file."""
    words = iter(words)
    for word in words:
        if not word.startswith("-"):
            return None
        if "c" in word and not word.startswith("--"):
            return next((word for word in words if not word.startswith("-")), None)
    return None


def _command_escapes(command, variables):
    """Whether a Python that this command starts could load the original project."""
    starts_python = False
    for call in _CALL.finditer(command):
        starts_python = True
        if _ignores_path([word.strip("\"'") for word in call[1].split()]):
            return True
    for word in _BETWEEN_WORDS.split(command):
        interpreter, options = _interpreter(word, variables)
        if interpreter == "python" and _ignores_path(options):
            return True
        if interpreter or word.endswith(".sh") or os.path.basename(word) in _RUNNERS:
            starts_python = True
    return starts_python and (
        _is_cut_off(variables)
        or "PYTHONPATH" in command
        or _EMPTY_VARIABLES.search(command) is not None
    )


def _is_cut_off(variables):
    """Whether a Python with these variables does not find `chaos_imports`."""
    path = variables.get("PYTHONPATH")
    if path is None and variables is not os.environ:
        # `os.environ` refuses to be asked for bytes.
        path = variables.get(b"PYTHONPATH")
    return _HERE not in os.fsdecode(path or "").split(os.pathsep)


def _interpreter(word, variables):
    """`python` or `sh` when the word is a command that is a script for it, else None.

    With the options its first line has for Python. An installed command is such a script.
    """
    if not word or word.startswith("-") or "=" in word:
        return None, []
    path = variables.get("PATH") or os.environ.get("PATH", os.defpath)
    folders = [""] if os.sep in word else path.split(os.pathsep)
    for folder in folders:
        file = os.path.join(folder, word)
        if os.path.isfile(file) and os.access(file, os.X_OK):
            break
    else:
        return None, []
    with open(file, "rb") as script:
        start = script.read(512)
    if not start.startswith(b"#!"):
        return None, []
    # Two lines, because for a long path to Python the first one is `#!/bin/sh`.
    first, *rest = start.split(b"\n")[:2]
    if b"python" in first + b"".join(rest):
        words = [os.fsdecode(word) for word in first.split()[1:]]
        return "python", [word for word in words if word.startswith("-")]
    return ("sh" if re.search(rb"sh\b", first) else None), []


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
