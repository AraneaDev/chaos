#!/usr/bin/env python3
"""Compare Chaos with cosmic-ray on one Python file: does Chaos find every weak spot that
cosmic-ray finds, and how much faster is it per tested mutant?

Standard library only. One audit at a time, tools alternate, and the middle run by total
time counts. The project given is never written to: each tool works on its own copy in a
short temporary folder, which is removed afterwards, also on Ctrl-C and on errors. A
project with a link to a place outside of it is refused, because the tools could write there
through it. The tools do not get the environment variables that name the project. When a file of
the project has changed all the same, the result does not count and says which one.

    python3 bench/compare_python.py PROJECT FILE --tests TEST [TEST ...] \\
        --python PYTHON --chaos CHAOS --cosmic-ray COMMAND --out FOLDER [--runs 3]
"""

import argparse
import ast
import contextlib
import datetime
import io
import json
import os
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import tokenize
from collections import Counter

# Chaos keeps its socket path in its sandbox, which has to stay under 100 bytes.
MAX_TMP_BASE = 24
BASELINE_TIMEOUT = 1800
# The design allows at most this share of skipped places.
SKIPPED_LIMIT = 0.10
SURVIVOR_LIMIT = 1_000_000
NOT_COPIED_DIRS = {
    "__pycache__", ".git", ".hg", ".svn", ".pytest_cache", ".mypy_cache", ".ruff_cache",
    ".tox", ".nox", ".venv", "venv", "node_modules", ".eggs", ".hypothesis",
}  # fmt: skip

class SetupError(Exception):
    """The comparison cannot run at all."""


# ---------------------------------------------------------------------------------------
# Pure parts: reading results, matching lines, ratio, middle run. Tested in
# bench/test_compare_python.py.
# ---------------------------------------------------------------------------------------


def middle_run(runs):
    """The run with the middle total time. With an even number, the lower middle."""
    ordered = sorted(runs, key=lambda run: run["seconds"])
    return ordered[(len(ordered) - 1) // 2]


def per_mutant(seconds, tested):
    return seconds / tested if tested else None


def ratio(cosmic_per_mutant, chaos_per_mutant):
    """How many times faster Chaos is per tested mutant, `None` when either is unknown."""
    if not cosmic_per_mutant or not chaos_per_mutant:
        return None
    return cosmic_per_mutant / chaos_per_mutant


def strip_diff_header(diff):
    """The hunks of a cosmic-ray diff without the lines that name the copy's path."""
    lines = (diff or "").splitlines()
    return "\n".join(l for l in lines if not l.startswith(("--- ", "+++ ")))


def cosmic_verdict(item, result):
    """One word for what cosmic-ray found for one mutant."""
    if result is None:
        return "missing"
    if result["worker_outcome"] != "normal":
        return "other:" + str(result["worker_outcome"])
    outcome = result["test_outcome"]
    if outcome == "killed":
        # cosmic-ray reports a timeout as a kill with this exact output.
        return "timed_out" if result.get("output") == "timeout" else "killed"
    if outcome in ("survived", "incompetent"):
        return outcome
    return "other:" + str(outcome)


def parse_cosmic_dump(text):
    """Mutants from the lines of `cosmic-ray dump`: `[work item, result or null]`."""
    mutants = []
    for line in text.splitlines():
        if not line.strip():
            continue
        item, result = json.loads(line)
        mutations = item["mutations"]
        if len(mutations) != 1:
            raise ValueError(f"work item {item['job_id']} has {len(mutations)} mutations")
        mutation = mutations[0]
        verdict = cosmic_verdict(item, result)
        mutants.append(
            {
                "key": f"{mutation['operator_name']}#{mutation['occurrence']}",
                "operator": mutation["operator_name"],
                "line": mutation["start_pos"][0],
                "end_line": mutation["end_pos"][0],
                "function": mutation.get("definition_name"),
                "verdict": verdict,
                "diff": strip_diff_header(result["diff"]) if result else "",
            }
        )
        if verdict not in ("killed", "timed_out", "survived"):
            # Mutants without a verdict must not vanish: keep what cosmic-ray said.
            mutants[-1]["note"] = ((result or {}).get("output") or "")[-300:]
    return mutants


def undecided(mutants):
    """Mutants that are not killed, survived or timed out, by kind: `incompetent` ones
    could not run (for example invalid Python), the others are cosmic-ray failing."""
    kinds = {}
    for m in mutants:
        if m["verdict"] not in ("killed", "timed_out", "survived"):
            kinds.setdefault(m["verdict"], []).append(m)
    return kinds


def cosmic_counts(mutants):
    counts = Counter(m["verdict"] for m in mutants)
    caught = counts["killed"] + counts["timed_out"]
    survived = counts["survived"]
    return {
        "mutants": len(mutants),
        "tested": caught + survived,
        "caught": caught,
        "timed_out": counts["timed_out"],
        "survived": survived,
        "other": len(mutants) - caught - survived,
        "undecided": {k: len(v) for k, v in sorted(undecided(mutants).items())},
        "no_result": counts["missing"],
        "other_verdicts": {k: v for k, v in sorted(counts.items()) if k not in ("killed", "timed_out", "survived")},
    }  # fmt: skip


def chaos_counts(report):
    caught = report["killed"] + report["timed_out"]
    survived = report["survived"] + report["not_reached"]
    skipped = report["not_scored"]["total"]
    return {
        "mutants": report["mutants"],
        # No test ran for a not reached mutant, so it is not a tested one.
        "tested": caught + report["survived"],
        "tested_with_not_reached": caught + survived,
        "caught": caught,
        "timed_out": report["timed_out"],
        "survived": survived,
        "survived_with_line": report["survived"],
        "not_reached": report["not_reached"],
        "other": skipped,
        "skipped": skipped,
        "skipped_share": skipped / report["mutants"] if report["mutants"] else 0.0,
        "skipped_reasons": report["not_scored"]["reasons"],
    }


def chaos_problems(report, expected_test_files, workers=1):
    """Everything that makes a Chaos run not count."""
    found = []
    if report["partial"]:
        found.append("Chaos reports the audit as partial (not every result is in)")
    if report["stopped_at_time_limit"]:
        found.append("Chaos stopped at its time limit")
    if report["test_files_not_tried"]:
        found.append(f"{report['test_files_not_tried']} test files were not tried")
    if report["test_files_left_out"]:
        found.append(f"{report['test_files_left_out']} test files were left out")
    if report["no_test_loads_file"]:
        found.append("no test file loads the audited file")
    if report["test_files_used"] != expected_test_files:
        found.append(
            f"Chaos used {report['test_files_used']} test files, {expected_test_files} were given"
        )
    # It may use fewer than it is allowed.
    if not 1 <= report["workers"] <= workers:
        found.append(f"Chaos used {report['workers']} workers, and at most {workers} were given")
    if report["strings"]:
        found.append("Chaos mutated strings")
    if report["survivors_hidden"]:
        found.append(f"{report['survivors_hidden']} survivors are hidden by a limit")
    if report["sandbox_left_behind"]:
        found.append(f"Chaos left a sandbox behind: {report['sandbox_left_behind']}")
    if len(each_survivor(report)) != report["survived"]:
        found.append("the survivors listed are not as many as the survived count")
    if len(report.get("not_reached_mutants", [])) != report["not_reached"]:
        found.append("the not reached mutants listed are not as many as the not reached count")
    added = (
        report["killed"] + report["timed_out"] + report["survived"] + report["not_reached"]
        + report["not_scored"]["total"]
    )  # fmt: skip
    if added != report["mutants"]:
        found.append(f"Chaos's counts add up to {added}, its mutants are {report['mutants']}")
    if report["killed"] + report["timed_out"] == 0:
        found.append("nothing was caught: the tests may not load the changed copy")
    return found


def cosmic_problems(mutants):
    found = []
    missing = sum(1 for m in mutants if m["verdict"] == "missing")
    if missing:
        found.append(f"{missing} cosmic-ray mutants have no result")
    if not mutants:
        found.append("cosmic-ray made no mutants")
    elif not any(m["verdict"] in ("killed", "timed_out") for m in mutants):
        found.append("nothing was caught: the tests may not load the changed copy")
    return found


def each_survivor(report):
    """The survivors of a Chaos report one by one. An entry there holds every change that
    survived at one place."""
    return [
        {**{k: v for k, v in entry.items() if k != "replacements"}, "replacement": replacement}
        for entry in report["survivors"]
        for replacement in entry["replacements"]
    ]


def chaos_survivor_id(survivor):
    return (survivor["line"], survivor["mutator"], survivor["original"], survivor["replacement"])


def line_groups(cosmic_survivors, chaos_survivors, chaos_not_reached=()):
    """Lines with a survivor in cosmic-ray only (Chaos reported nothing there), in both,
    in Chaos only, and where cosmic-ray has a survivor that Chaos calls not reached."""
    cosmic_lines = {m["line"] for m in cosmic_survivors}
    chaos_lines = {s["line"] for s in chaos_survivors}
    unreached_lines = {m["line"] for m in chaos_not_reached}
    return {
        "only_cosmic_ray": sorted(cosmic_lines - chaos_lines - unreached_lines),
        "cosmic_ray_survivor_chaos_not_reached": sorted((cosmic_lines & unreached_lines) - chaos_lines),
        "both": sorted(cosmic_lines & chaos_lines),
        "only_chaos": sorted(chaos_lines - cosmic_lines),
    }


def diff_change(diff):
    """The changed lines of a cosmic-ray diff as `old  =>  new`, stripped of indentation."""
    old = [l[1:].strip() for l in diff.splitlines() if l.startswith("-")]
    new = [l[1:].strip() for l in diff.splitlines() if l.startswith("+")]
    return "  ".join(old) + "  =>  " + "  ".join(new)


def side_by_side(left, right, width=None):
    """Two lists of text as two columns, so different changes can be seen next to each other."""
    width = width or max([len(x) for x in left] + [0])
    rows = []
    for i in range(max(len(left), len(right))):
        a = left[i] if i < len(left) else ""
        b = right[i] if i < len(right) else ""
        rows.append(f"{a.ljust(width)}  |  {b}".rstrip())
    return rows


def numprocesses_values(words):
    """The values given to `-n` / `--numprocesses`, in any spelling: `-n 4`, `-n4`, `-n=4`,
    `--numprocesses 4`, `--numprocesses=4`. A value is `0` when xdist is switched off."""
    values = []
    for i, w in enumerate(words):
        nxt = words[i + 1] if i + 1 < len(words) else ""
        if w in ("-n", "--numprocesses"):
            values.append(nxt or "?")
        elif w.startswith("--numprocesses="):
            values.append(w.split("=", 1)[1] or "?")
        elif w.startswith("-n") and not w.startswith("--") and len(w) > 2:
            values.append(w[2:].lstrip("=") or "?")
    return values


def pytest_option_warnings(tokens, env_addopts=""):
    """What in the pytest options makes the times of the two tools not comparable."""
    words = list(tokens) + shlex.split(env_addopts or "")
    found = []
    if any(w.startswith("--cov") for w in words):
        found.append("the pytest options turn on coverage (--cov)")
    if any(value not in ("0", "") for value in numprocesses_values(words)):
        found.append("the pytest options run tests in parallel (xdist)")
    return found


def cosmic_differences(runs):
    """Mutants whose verdict is not the same in every run: key, line and verdicts."""
    seen = {}
    for number, mutants in enumerate(runs, 1):
        for m in mutants:
            seen.setdefault((m["key"], m["line"]), {})[number] = m["verdict"]
    out = []
    for (key, line), verdicts in sorted(seen.items(), key=lambda kv: (kv[0][1], kv[0][0])):
        full = [verdicts.get(n, "absent") for n in range(1, len(runs) + 1)]
        if len(set(full)) > 1:
            out.append({"key": key, "line": line, "verdicts": full})
    return out


def chaos_differences(runs):
    """Survivors that are not in every run, and which runs had them."""
    counters = [Counter(chaos_survivor_id(s) for s in survivors) for survivors in runs]
    every = set().union(*counters) if counters else set()
    out = []
    for ident in sorted(every, key=lambda i: (i[0], i[1], i[2], i[3])):
        counts = [c[ident] for c in counters]
        if len(set(counts)) > 1:
            out.append(
                {
                    "line": ident[0],
                    "mutator": ident[1],
                    "original": ident[2],
                    "replacement": ident[3],
                    "survivor_in_run": counts,
                }
            )
    return out


# ---------------------------------------------------------------------------------------
# Leaving out tests (--keep-every). Both tools get the same rewritten file.
# ---------------------------------------------------------------------------------------

BOM = b"\xef\xbb\xbf"
# Lines as Python counts them: \r\n, \r and \n end a line. `str.splitlines` would also split on
# form feeds and other characters, and shift every line number after them.
LINE = re.compile(r"[^\r\n]*(?:\r\n|\r|\n)|[^\r\n]+")
CASE_TYPES = tuple(t for t in (ast.ExceptHandler, getattr(ast, "match_case", None)) if t)


def blocks_in(node):
    """The statement lists directly inside a node: bodies, else branches, handlers, cases."""
    for _, value in ast.iter_fields(node):
        if not isinstance(value, list):
            continue
        if value and all(isinstance(v, ast.stmt) for v in value):
            yield value
        else:
            for item in value:
                if isinstance(item, CASE_TYPES):
                    yield from blocks_in(item)


def scan_tests(stmts, prefix, tests, blocks, nested):
    if nested:
        blocks.append(stmts)
    for stmt in stmts:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            # What is inside a function is never a test, whatever it is called.
            if stmt.name.startswith("test"):
                tests.append((prefix + stmt.name, stmt))
        elif isinstance(stmt, ast.ClassDef):
            scan_tests(stmt.body, f"{prefix}{stmt.name}.", tests, blocks, True)
        else:
            for inner in blocks_in(stmt):
                scan_tests(inner, prefix, tests, blocks, True)


def find_tests(tree):
    """`[(name, node)]` of the test functions in file order: `test*` functions and methods,
    sync and async, also under `if` or `try` and inside classes."""
    tests = []
    scan_tests(tree.body, "", tests, [], False)
    return sorted(tests, key=lambda t: t[1].lineno)


def kept_indexes(count, keep_every):
    """Positions of the tests that stay: the 1st, then every N after that."""
    return set(range(0, count, keep_every))


def function_span(node, lines):
    """First and last line (1-based) of a function with its decorators, after checking that
    nothing else shares those lines."""
    first = min([node.lineno] + [d.lineno for d in node.decorator_list])
    last = node.end_lineno
    head, tail = lines[first - 1], lines[last - 1]
    start_col = (node.decorator_list[0].col_offset - 1) if node.decorator_list else node.col_offset
    before = head.encode()[:start_col].decode(errors="replace")
    after = tail.encode()[node.end_col_offset:].decode(errors="replace")
    rest = after.strip()
    if before.strip(" \t") or (rest and not rest.startswith("#")):
        raise SetupError(f"line {first}: another statement shares the lines of `{node.name}`")
    if node.decorator_list and not head.lstrip(" \t").startswith("@"):
        raise SetupError(f"line {first}: the decorator of `{node.name}` does not start its line")
    return first, last


def thin_source(data, keep_every):
    """`(new bytes, kept names, left out names)`: the file without the test functions that
    do not stay. Raises SetupError instead of guessing when the file cannot be rewritten
    safely. Everything but the removed lines stays byte for byte."""
    bom = data.startswith(BOM)
    body = data[len(BOM):] if bom else data
    try:
        encoding = tokenize.detect_encoding(io.BytesIO(body).readline)[0]
        text = body.decode("utf-8")
        tree = ast.parse(text)
    except (SyntaxError, ValueError, UnicodeDecodeError) as error:
        raise SetupError(f"a test file cannot be read as UTF-8 Python: {type(error).__name__}: {error}")
    if encoding != "utf-8":
        raise SetupError(f"a test file declares the encoding {encoding}, only UTF-8 is rewritten")
    lines = LINE.findall(text)
    tests = find_tests(tree)
    keep = kept_indexes(len(tests), keep_every)
    kept = [name for i, (name, _) in enumerate(tests) if i in keep]
    left = [name for i, (name, _) in enumerate(tests) if i not in keep]
    if keep_every == 1 or not left:
        return data, kept, left
    removed = {id(node): function_span(node, lines) for i, (_, node) in enumerate(tests) if i not in keep}
    # A block that loses every statement needs `pass` where its first removed function was.
    blocks = []
    scan_tests(tree.body, "", [], blocks, False)
    pass_at = {}
    for block in blocks:
        if all(id(stmt) in removed for stmt in block):
            first, last = removed[id(block[0])]
            indent = re.match(r"[ \t]*", lines[first - 1]).group()
            ending = re.search(r"(\r\n|\r|\n)?$", lines[last - 1]).group()
            pass_at[first] = f"{indent}pass{ending or chr(10)}"
    skip = set()
    for first, last in removed.values():
        skip.update(range(first, last + 1))
    out = []
    for number, line in enumerate(lines, 1):
        if number in pass_at:
            out.append(pass_at[number])
        if number not in skip:
            out.append(line)
    new_text = "".join(out)
    try:
        again = [name for name, _ in find_tests(ast.parse(new_text))]
    except (SyntaxError, ValueError) as error:
        raise SetupError(f"the rewritten test file does not parse: {error}")
    if again != kept:
        raise SetupError("the rewritten test file does not hold exactly the tests that should stay")
    return (BOM if bom else b"") + new_text.encode("utf-8"), kept, left


def thin_tests(root, tests, keep_every, write):
    """Per file given in `tests`: `{total, kept, left_out}`, counted per file. With `write`
    the files under `root` are rewritten (never the given project: only copies)."""
    selection = {}
    real_root = os.path.realpath(root)
    for entry in tests:
        path = os.path.join(root, entry)
        if os.path.isdir(path):
            raise SetupError(
                f"`{entry}` is a folder: --keep-every above 1 needs the test files named one by one"
            )
        if not os.path.isfile(path):
            raise SetupError(f"test entry `{entry}` is not a file in {root}")
        if entry in selection:
            continue
        with open(path, "rb") as f:
            data = f.read()
        try:
            new, kept, left = thin_source(data, keep_every)
        except SetupError as error:
            raise SetupError(f"{entry}: {error}")
        selection[entry] = {"total": len(kept) + len(left), "kept": kept, "left_out": left}
        if write and new != data:
            # A link would lead out of the copy, into the project.
            if os.path.islink(path) or not os.path.realpath(path).startswith(real_root + os.sep):
                raise SetupError(f"`{entry}` is a link, it is not rewritten")
            mode = os.stat(path).st_mode
            os.unlink(path)
            with open(path, "wb") as f:
                f.write(new)
            os.chmod(path, mode)
    return selection


def selection_header(keep_every, selection):
    """The header lines that say how many tests were kept, empty when all of them are."""
    if keep_every <= 1:
        return {}
    return {
        "keep every": keep_every,
        "test functions kept": "; ".join(f"{f} {len(s['kept'])} of {s['total']}" for f, s in selection.items()),
        "test functions left out": "; ".join(
            f"{f}: {', '.join(s['left_out']) or 'none'}" for f, s in selection.items()
        ),
    }


def keep_fields(keep_every, selection):
    """What the result carries about left out tests. The line groups still count, only the
    speed ratio does not."""
    fields = {"keep_every": keep_every, "speed_counts": keep_every == 1}
    if keep_every > 1:
        fields["test_selection"] = selection
    return fields


def result_base(out, file, stamp, keep_every):
    keep = f"-keep{keep_every}" if keep_every > 1 else ""
    return os.path.join(out, f"compare-{os.path.basename(file)[:-3]}{keep}-{stamp}")


# ---------------------------------------------------------------------------------------
# Copies and processes.
# ---------------------------------------------------------------------------------------


def is_git_project(project):
    done = subprocess.run(
        ["git", "-C", project, "rev-parse", "--is-inside-work-tree"],
        capture_output=True, text=True, env=git_env(),
    )  # fmt: skip
    return done.returncode == 0 and done.stdout.strip() == "true"


def inside(work, path):
    """`path`, when it really is in the folder `work`. To be asked right before something there
    is written, changed or deleted: a folder above it or the file itself can be a link."""
    real = os.path.realpath(path)
    if not (real + os.sep).startswith(os.path.realpath(work) + os.sep):
        raise SetupError(f"{path} is really {real}, so it is not written to")
    return path


def write_file(work, path, text):
    """Writes a file of the script itself, in the place of what is there."""
    inside(work, path)
    if os.path.lexists(path):
        os.unlink(path)
    with open(path, "x", encoding="utf-8", newline="") as f:
        f.write(text)


def refuse_links(dest):
    """A copy has no link to a place outside of it. The tools, the tests and this script write in
    the copy, and through such a link they would write in the project or somewhere else."""
    real = os.path.realpath(dest)
    for folder, names, files in os.walk(dest):
        for path in (os.path.join(folder, name) for name in names + files):
            if not os.path.islink(path):
                continue
            target = os.path.realpath(path)
            if not (target + os.sep).startswith(real + os.sep):
                raise SetupError(
                    f"`{os.path.relpath(path, dest)}` is a link to {os.readlink(path)}, which leads out of the "
                    "copy of the project: what the tools write there would not stay in the copy"
                )


GIT_PLACES = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY")


def git_env():
    """Without what makes git use another repository than the one of the folder it is started in."""
    return {name: value for name, value in os.environ.items() if name not in GIT_PLACES}


def tool_env(names, folder, environ=None):
    """`(environment, what was left out)` for a program that runs in `folder`, a place in a copy of
    the project with these `names`. Nothing in it leads back to the project: `PWD` is the folder
    itself, what npm, git and virtual environments set for where the script was started is gone, and
    so is every variable that has the path of the project in it. A list of folders such as `PATH`
    only loses those of the project: without a `PATH` nothing runs."""
    real = [os.path.realpath(name) for name in names]
    path = re.compile("|".join(rf"{re.escape(name)}(?![\w.-])" for name in {*names, *real}))

    def leads_back(value):
        if path.search(value):
            return True
        return os.path.isabs(value) and any(
            (os.path.realpath(value) + os.sep).startswith(name + os.sep) for name in real
        )

    env, left_out = {}, []
    for name, value in (os.environ if environ is None else environ).items():
        if name == "PWD":
            continue
        if name in ("OLDPWD", "INIT_CWD", "VIRTUAL_ENV", *GIT_PLACES) or name.lower().startswith("npm_"):
            left_out.append(name)
            continue
        parts = value.split(os.pathsep) if name.endswith("PATH") else [value]
        kept = [part for part in parts if not leads_back(part)]
        if len(kept) < len(parts):
            left_out.append(name)
        if kept:
            env[name] = os.pathsep.join(kept)
    env["PWD"] = folder
    return env, sorted(left_out)


def listing(project, skip=()):
    """Everything in the project but its `.git`, with what changes when somebody writes to it. The
    folders in `skip` are those that this script itself writes to."""
    found, folders = {}, [project]
    while folders:
        folder = folders.pop()
        try:
            info = os.lstat(folder)
            entries = list(os.scandir(folder))
        except OSError as error:
            found[os.path.relpath(folder, project)] = ("unreadable", error.errno)
            continue
        found[os.path.relpath(folder, project)] = ("folder", info.st_mode, info.st_mtime_ns)
        for entry in entries:
            if entry.name == ".git" or entry.path in skip:
                continue
            if entry.is_dir(follow_symlinks=False):
                folders.append(entry.path)
                continue
            try:
                info = os.lstat(entry.path)
                target = os.readlink(entry.path) if stat.S_ISLNK(info.st_mode) else None
            except OSError as error:
                found[os.path.relpath(entry.path, project)] = ("unreadable", error.errno)
                continue
            # The last one also moves when the time was set back.
            times = (info.st_mtime_ns, info.st_ctime_ns)
            found[os.path.relpath(entry.path, project)] = (info.st_mode, info.st_size, *times, target)
    return found


def changed(before, after):
    """The names that differ. A folder only when nothing in it says why."""
    names = sorted(name for name in {*before, *after} if before.get(name) != after.get(name))
    explained = {os.path.dirname(name) or "." for name in names if name != "."}
    return [name for name in names if name not in explained]


def change_of_project(args):
    """What to say when the project is no longer what it was at the start."""
    names = changed(args.before, listing(args.project, args.skip))
    if not names:
        return None
    more = f" and {len(names) - 50} more" if len(names) > 50 else ""
    return f"the project was changed: {', '.join(names[:50])}{more}"


def note_change(args, result):
    """A result from a time in which the project changed does not count."""
    if told := change_of_project(args):
        others = [p for p in result.get("setup_problems", []) if not p.startswith("the project was changed")]
        result.update(counts=False, setup_problems=[*others, told])


def remove(path):
    """Removes a copy, also when something in it made folders that cannot be written to."""
    shutil.rmtree(path, ignore_errors=True)
    if not os.path.lexists(path):
        return
    with contextlib.suppress(OSError):
        os.chmod(path, 0o700)
    for folder, names, _ in os.walk(path):
        for each in (os.path.join(folder, name) for name in names):
            if not os.path.islink(each):
                with contextlib.suppress(OSError):
                    os.chmod(each, 0o700)
    shutil.rmtree(path, ignore_errors=True)
    if os.path.lexists(path):
        print(f"{path} could not be removed, please do that yourself", file=sys.stderr)


@contextlib.contextmanager
def working_folder(args):
    """A temporary folder for the copies, and the state of the project before anything runs."""
    os.makedirs(args.out, exist_ok=True)
    work = tempfile.mkdtemp(prefix="cmp", dir=os.path.realpath(args.tmp_base))
    try:
        args.skip = [os.path.realpath(args.out), work]
        args.before = listing(args.project, args.skip)
        try:
            yield work
        except SetupError as error:
            if told := change_of_project(args):
                raise SetupError(f"{error}; {told}") from error
            raise
        except BaseException:
            if told := change_of_project(args):
                print(told, file=sys.stderr)
            raise
    finally:
        remove(work)


def copy_project(project, dest, use_git):
    """A git project is copied from `git ls-files` (tracked files, current state), so no
    ignored files such as .env or databases come along. Another project is copied whole,
    without caches, what cargo has built and virtual environments."""
    if use_git:
        listed = subprocess.run(
            ["git", "-C", project, "ls-files", "-z"], capture_output=True, check=True, env=git_env()
        ).stdout
        os.makedirs(dest)
        for raw in filter(None, listed.split(b"\0")):
            rel = os.fsdecode(raw)
            src = os.path.join(project, rel)
            # A tracked file that was deleted, or a submodule folder, is not copied.
            if not os.path.lexists(src) or (os.path.isdir(src) and not os.path.islink(src)):
                continue
            target = os.path.join(dest, rel)
            os.makedirs(os.path.dirname(inside(dest, target)), exist_ok=True)
            shutil.copy2(src, target, follow_symlinks=False)
        # Chaos finds the project folder by `.git`. The copy has none of the history.
        os.makedirs(os.path.join(dest, ".git"), exist_ok=True)
    else:

        def ignore(folder, names):
            skip = {n for n in names if n in NOT_COPIED_DIRS or n.endswith((".pyc", ".pyo"))}
            skip |= {n for n in names if os.path.exists(os.path.join(folder, n, "CACHEDIR.TAG"))}
            skip |= {
                n for n in names
                if os.path.isdir(os.path.join(folder, n))
                and os.path.exists(os.path.join(folder, n, "pyvenv.cfg"))
            }  # fmt: skip
            return skip

        shutil.copytree(project, dest, symlinks=True, ignore=ignore)


def stop_group(proc, grace):
    """SIGTERM to the process group, SIGKILL when it is still there after `grace` seconds."""
    for sig, wait in ((signal.SIGTERM, grace), (signal.SIGKILL, 10)):
        try:
            os.killpg(proc.pid, sig)
        except ProcessLookupError:
            return
        try:
            proc.wait(timeout=wait)
            return
        except subprocess.TimeoutExpired:
            continue


def run_process(cmd, cwd, env, grace=60):
    """Runs one command in its own session and returns (code, stdout, stderr, seconds).
    On Ctrl-C or any other error it stops the command's group first and then re-raises."""
    env = {**env, "PWD": cwd}
    started = time.monotonic()
    proc = subprocess.Popen(
        cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
    )  # fmt: skip
    try:
        out, err = proc.communicate()
    except BaseException:
        stop_group(proc, grace)
        raise
    seconds = time.monotonic() - started
    return proc.returncode, out.decode("utf-8", "replace"), err.decode("utf-8", "replace"), seconds


def toml_string(value):
    return json.dumps(value)


def toml_list(values):
    return "[" + ", ".join(toml_string(v) for v in values) + "]"


def expected_test_files(root, tests):
    """How many test files the `tests` entries stand for."""
    found = set()
    for entry in tests:
        path = os.path.join(root, entry)
        if os.path.isdir(path):
            for folder, _, names in os.walk(path):
                for name in names:
                    if name.endswith(".py") and (name.startswith("test_") or name.endswith("_test.py")):
                        found.add(os.path.join(folder, name))
        elif os.path.isfile(path):
            found.add(path)
        else:
            raise SetupError(f"test entry `{entry}` is not in the copy of the project (is it tracked in git?)")
    return len(found)


def has_plugin(python, package):
    code = (
        "import sys; from importlib import metadata\n"
        f"try: metadata.version({package!r})\n"
        "except metadata.PackageNotFoundError: sys.exit(1)\n"
    )
    return subprocess.run([python, "-I", "-B", "-c", code], cwd="/", capture_output=True).returncode == 0


# ---------------------------------------------------------------------------------------
# One run of each tool.
# ---------------------------------------------------------------------------------------


def new_copy(args, work, name, use_git):
    dest = os.path.join(work, name)
    if os.path.lexists(dest):
        raise SetupError(f"{dest} is still there from the run before")
    copy_project(args.project, dest, use_git)
    refuse_links(dest)
    for needed in [args.file, *args.tests]:
        if not os.path.exists(os.path.join(dest, needed)):
            raise SetupError(f"`{needed}` is not in the copy of the project (is it tracked in git?)")
    if getattr(args, "keep_every", 1) > 1:
        # One place for both tools, and for the extra per-line runs: the same file everywhere.
        thin_tests(dest, args.tests, args.keep_every, write=True)
    return dest


def child_env(args, **extra):
    """The same fixed conditions for both tools. Chaos sets PYTHONHASHSEED=0 itself unless it
    is already set, so cosmic-ray gets the same."""
    env, _ = tool_env(args.names, args.project)
    env["PYTHONHASHSEED"] = "0"
    # cosmic-ray sets this itself for its test runs, Chaos too. Set for every child so
    # that the header is true.
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env.update(extra)
    return env


def prepare_chaos(args, work, use_git):
    """A copy of the project with its own chaos.toml, and the environment for the child."""
    dest = new_copy(args, work, "k", use_git)
    # The user's own configuration is left alone: this one lives in the temporary folder
    # and reaches only the child process.
    config_home = os.path.join(work, "cfg")
    os.makedirs(os.path.join(config_home, "chaos"), exist_ok=True)
    with open(os.path.join(config_home, "chaos", "config.toml"), "w") as f:
        f.write(f"allowed_folders = {toml_list([os.path.realpath(dest)])}\n")
        f.write("allow_project_commands = true\n")
    settings = (
        f"tests = {toml_list(args.tests)}\n"
        "workers = 1\nstrings = false\ntime_limit = 86400\n"
        f"max_survivors = {SURVIVOR_LIMIT}\n"
        f"python = {toml_string(os.path.abspath(args.python))}\n"
    )
    write_file(work, os.path.join(dest, "chaos.toml"), settings)
    env = child_env(args, XDG_CONFIG_HOME=config_home, XDG_CACHE_HOME=os.path.join(work, "c"))
    return dest, env


def run_chaos(args, work, use_git):
    dest, env = prepare_chaos(args, work, use_git)
    try:
        expected = expected_test_files(dest, args.tests)
        code, out, err, seconds = run_process([args.chaos, "audit", args.file, "--json", "--fresh"], dest, env)
        run = {"seconds": seconds, "problems": [], "stderr": err.strip()[-2000:]}
        if code != 0:
            run["problems"].append(f"chaos exited with {code}: {err.strip()[-500:]}")
            return run
        try:
            report = json.loads(out)
        except ValueError as error:
            run["problems"].append(f"the output of chaos is not JSON: {error}")
            return run
        run["report"] = report
        run["counts"] = chaos_counts(report)
        run["survivors"] = each_survivor(report)
        run["not_reached_mutants"] = report.get("not_reached_mutants", [])
        run["problems"] += chaos_problems(report, expected)
        return run
    finally:
        remove(dest)
        remove(os.path.join(work, "c"))


def summarize_probe(report):
    """What one `--lines N-N` audit says. A report that is partial or lacks a key is an error."""
    if report["partial"] or report["stopped_at_time_limit"]:
        raise ValueError("Chaos reported the audit as partial")
    return {
        "mutants": report["mutants"],
        "killed": report["killed"],
        "timed_out": report["timed_out"],
        "survived": report["survived"],
        "not_reached": report["not_reached"],
        "skipped": report["not_scored"]["total"],
        "skipped_reasons": report["not_scored"]["reasons"],
        "survivors": each_survivor(report),
        "not_reached_mutants": report.get("not_reached_mutants", []),
    }


def guarded_probe(probe):
    """Runs `probe()`. Whatever goes wrong becomes an error for that line and never costs
    the result of the timed runs. Ctrl-C is not swallowed."""
    try:
        return probe()
    except Exception as error:  # noqa: BLE001
        return {"error": f"{type(error).__name__}: {error}"}


def probe_failures(probes):
    return sorted(int(line) for line, probe in (probes or {}).items() if "error" in probe)


def one_probe(args, dest, env, line):
    code, out, err, _ = run_process(
        [args.chaos, "audit", args.file, "--lines", f"{line}-{line}", "--json", "--fresh"], dest, env
    )
    if code != 0:
        raise RuntimeError(f"chaos exited with {code}: {err.strip()[-300:]}")
    return summarize_probe(json.loads(out))


def probe_lines(args, work, use_git, lines):
    """Chaos once per line with `--lines N-N`, outside the timed runs: how many mutants it
    made on that line and what became of them."""
    if not lines:
        return {}
    found = {}
    dest = None
    try:
        dest, env = prepare_chaos(args, work, use_git)
    except Exception as error:  # noqa: BLE001
        return {line: {"error": f"{type(error).__name__}: {error}"} for line in lines}
    try:
        for line in lines:
            found[line] = guarded_probe(lambda line=line: one_probe(args, dest, env, line))
        return found
    finally:
        remove(dest)
        remove(os.path.join(work, "c"))


def probe_pytest(args, work, use_git):
    """What the project's own pytest options are, read by pytest itself in a copy."""
    dest = new_copy(args, work, "p", use_git)
    code = (
        "import json, os\n"
        "from _pytest.config import _prepareconfig\n"
        "c = _prepareconfig([])\n"
        "ini = c.getini('addopts')\n"
        "print(json.dumps({'addopts': ini if isinstance(ini, list) else ini.split(),"
        " 'inifile': str(c.inipath) if c.inipath else None,"
        " 'env_addopts': os.environ.get('PYTEST_ADDOPTS', '')}))\n"
    )
    try:
        env = child_env(args)
        done, out, err, _ = run_process([args.python, "-c", code], dest, env)
        info = {"addopts": [], "inifile": None, "env_addopts": "", "error": None}
        if done != 0:
            info["error"] = err.strip()[-300:]
        else:
            info.update(json.loads(out.strip().splitlines()[-1]))
        info["plugins"] = {
            name: has_plugin(args.python, package)
            for name, package in (("cov", "pytest-cov"), ("xdist", "pytest-xdist"), ("randomly", "pytest-randomly"))
        }
        info["warnings"] = pytest_option_warnings(info["addopts"], info["env_addopts"])
        return info
    finally:
        remove(dest)


def cosmic_config(module, command, timeout):
    return (
        "[cosmic-ray]\n"
        f"module-path = {toml_string(module)}\n"
        f"timeout = {float(timeout)!r}\n"
        "excluded-modules = []\n"
        f"test-command = {toml_string(command)}\n"
        "\n[cosmic-ray.distributor]\n"
        'name = "local"\n'
    )


def run_cosmic(args, work, use_git, randomly):
    dest = new_copy(args, work, "r", use_git)
    try:
        command = [args.python, "-m", "pytest", "-x", "-q"]
        if randomly:
            # Chaos fixes the seed too, so a shuffled order is the same for both.
            command.append("--randomly-seed=1")
        command += args.tests
        test_command = shlex.join(command)
        module = os.path.join(dest, args.file)
        config = os.path.join(work, "cr.toml")
        session = os.path.join(work, "cr.sqlite")
        cosmic = shlex.split(args.cosmic_ray)
        env = child_env(args)
        run = {"seconds": 0.0, "problems": [], "stderr": ""}

        # Baseline first: its time is the plain test time, and the timeout per mutant is
        # three times that plus two seconds, as Chaos does.
        with open(config, "w") as f:
            f.write(cosmic_config(module, test_command, BASELINE_TIMEOUT))
        code, out, err, t_base = run_process([*cosmic, "baseline", config], dest, env)
        run["baseline_seconds"] = t_base
        if code != 0:
            run["seconds"] = t_base
            run["problems"].append(f"the cosmic-ray baseline failed ({code}): {(err or out).strip()[-500:]}")
            return run
        timeout = 3 * t_base + 2
        run["timeout_per_mutant"] = timeout
        with open(config, "w") as f:
            f.write(cosmic_config(module, test_command, timeout))
        code, out, err, t_init = run_process([*cosmic, "init", config, session], dest, env)
        if code != 0:
            run["seconds"] = t_base + t_init
            run["problems"].append(f"cosmic-ray init failed ({code}): {(err or out).strip()[-500:]}")
            return run
        code, out, err, t_exec = run_process([*cosmic, "exec", config, session], dest, env)
        run["seconds"] = t_base + t_init + t_exec
        run["phases"] = {"baseline": t_base, "init": t_init, "exec": t_exec}
        if code != 0:
            run["problems"].append(f"cosmic-ray exec failed ({code}): {(err or out).strip()[-500:]}")
            return run
        code, out, err, _ = run_process([*cosmic, "dump", session], dest, env)
        if code != 0:
            run["problems"].append(f"cosmic-ray dump failed ({code}): {(err or out).strip()[-500:]}")
            return run
        mutants = parse_cosmic_dump(out)
        run["mutants"] = mutants
        run["counts"] = cosmic_counts(mutants)
        run["problems"] += cosmic_problems(mutants)
        run["survivors"] = [m for m in mutants if m["verdict"] == "survived"]
        return run
    finally:
        remove(dest)
        for name in ("cr.toml", "cr.sqlite"):
            try:
                os.remove(os.path.join(work, name))
            except FileNotFoundError:
                pass


# ---------------------------------------------------------------------------------------
# The comparison and its output.
# ---------------------------------------------------------------------------------------


def summarize_tool(runs):
    valid = [r for r in runs if not r["problems"]]
    middle = middle_run(valid) if valid else None
    return {
        "seconds_per_run": [r["seconds"] for r in runs],
        "valid_runs": len(valid),
        "middle_seconds": middle["seconds"] if middle else None,
        "middle": middle,
    }


def compare(chaos_runs, cosmic_runs):
    chaos = summarize_tool(chaos_runs)
    cosmic = summarize_tool(cosmic_runs)
    counts = lambda s: s["middle"]["counts"] if s["middle"] else None  # noqa: E731
    cc, rc = counts(chaos), counts(cosmic)
    result = {
        "counts": not any(r["problems"] for r in [*chaos_runs, *cosmic_runs]),
        "chaos": chaos,
        "cosmic_ray": cosmic,
    }
    if cc and rc:
        # The headline counts only mutants for which a test ran. Chaos settles the not
        # reached ones from coverage alone, so counting them would flatter it.
        chaos_pm = per_mutant(chaos["middle_seconds"], cc["tested"])
        cosmic_pm = per_mutant(cosmic["middle_seconds"], rc["tested"])
        chaos["per_mutant"], cosmic["per_mutant"] = chaos_pm, cosmic_pm
        result["speed_ratio_middle"] = ratio(cosmic_pm, chaos_pm)
        result["speed_ratio_middle_counting_not_reached"] = ratio(
            cosmic_pm, per_mutant(chaos["middle_seconds"], cc["tested_with_not_reached"])
        )
        first_c, first_r = chaos_runs[0], cosmic_runs[0]
        if "counts" in first_c and "counts" in first_r:
            result["speed_ratio_first_run"] = ratio(
                per_mutant(first_r["seconds"], first_r["counts"]["tested"]),
                per_mutant(first_c["seconds"], first_c["counts"]["tested"]),
            )
        result["groups"] = line_groups(
            cosmic["middle"]["survivors"],
            chaos["middle"]["survivors"],
            chaos["middle"].get("not_reached_mutants", []),
        )
        result["skipped_over_limit"] = cc["skipped_share"] > SKIPPED_LIMIT
        result["undecided_cosmic_ray"] = sum(rc["undecided"].values())
    result["cosmic_ray_differences"] = cosmic_differences(
        [r["mutants"] for r in cosmic_runs if "mutants" in r]
    )
    result["chaos_differences"] = chaos_differences([r["survivors"] for r in chaos_runs if "survivors" in r])
    return result


def probe_targets(result):
    """The lines where cosmic-ray has a survivor and Chaos reported no survivor."""
    groups = result.get("groups") or {}
    return sorted(groups.get("only_cosmic_ray", []) + groups.get("cosmic_ray_survivor_chaos_not_reached", []))


def fmt_seconds(value):
    return "n/a" if value is None else f"{value:.2f}s"


def fmt_ratio(value):
    return "n/a" if value is None else f"{value:.1f}x"


def indent(text, prefix="      "):
    return "\n".join(prefix + line for line in str(text).splitlines())


def chaos_change(s):
    return f"- {s['original']}\n+ {s['replacement']}"


def banner(out, lines):
    out.append("!" * 72)
    out.extend(lines)
    out.append("!" * 72)
    out.append("")


def write_results(base, header, result, chaos_runs, cosmic_runs):
    text = render_text(header, result, chaos_runs, cosmic_runs)
    with open(base + ".txt", "w") as f:
        f.write(text)
    with open(base + ".json", "w") as f:
        json.dump(json_ready(result, header, chaos_runs, cosmic_runs), f, indent=1)
        f.write("\n")
    return text


def render_probe(add, probe):
    if probe is None:
        return
    if "error" in probe:
        add(f"    Chaos on this line alone: {probe['error']}")
        return
    add(
        f"    Chaos on this line alone (--lines): {probe['mutants']} mutants, {probe['killed']} killed, "
        f"{probe['timed_out']} timed out, {probe['survived']} survived, {probe['not_reached']} not reached, "
        f"{probe['skipped']} skipped"
    )
    for r in probe["skipped_reasons"]:
        add(f"      {r['count']} x {r['kind']}: {r['reason']}")
    for m in probe["not_reached_mutants"]:
        add(f"      not reached: {m['mutator']}  {m['original']}  ->  {m['replacement']}")
    for m in probe["survivors"]:
        add(f"      survived: {m['mutator']}  {m['original']}  ->  {m['replacement']}")


def render_text(header, result, chaos_runs, cosmic_runs):
    out = []
    add = out.append
    add("Comparison of Chaos and cosmic-ray")
    for key, value in header.items():
        add(f"  {key}: {value}")
    add("")
    if not result["counts"]:
        problems = list(result.get("setup_problems", []))
        for name, runs in (("chaos", chaos_runs), ("cosmic-ray", cosmic_runs)):
            for number, run in enumerate(runs, 1):
                problems += [f"{name} run {number}: {p}" for p in run["problems"]]
        banner(out, ["THIS RESULT DOES NOT COUNT. Problems:", *[f"  {p}" for p in problems]])
    if result.get("keep_every", 1) > 1:
        banner(
            out,
            [
                f"tests were left out on purpose (--keep-every {result['keep_every']}).",
                "The times do not count for the speed target, the groups of lines do.",
                "The lines still count as a valid result.",
            ],
        )
    if result.get("incomplete"):
        banner(out, [f"INCOMPLETE: {result['incomplete']}. Only the finished runs are shown."])
    failed = probe_failures(result.get("line_probes"))
    if failed:
        banner(
            out,
            [
                f"line {n} could not be judged: the extra Chaos run on it failed (see the line below)."
                for n in failed
            ]
            + ["The timed runs above are not affected by this."],
        )
    if result.get("skipped_over_limit"):
        share = result["chaos"]["middle"]["counts"]["skipped_share"]
        banner(
            out,
            [
                f"THE LIMIT OF THE DESIGN IS PASSED: Chaos skipped {share * 100:.1f}% of its places,"
                f" at most {SKIPPED_LIMIT * 100:.0f}% is allowed."
            ],
        )
    cosmic_mid = result["cosmic_ray"]["middle"]
    if cosmic_mid:
        kinds = undecided(cosmic_mid["mutants"])
        if kinds:
            total = sum(len(v) for v in kinds.values())
            detail = ", ".join(f"{len(v)} {k}" for k, v in sorted(kinds.items()))
            banner(
                out,
                [
                    f"{total} cosmic-ray mutants have no killed, survived or timeout verdict ({detail}).",
                    "They are listed below. `incompetent` means the mutant could not run (for example invalid",
                    "Python) and is no gap in the tests. Any other kind is cosmic-ray itself failing.",
                ],
            )
    for name, tool, runs in (("Chaos", result["chaos"], chaos_runs), ("cosmic-ray", result["cosmic_ray"], cosmic_runs)):
        add(f"{name}")
        times = ", ".join(fmt_seconds(s) for s in tool["seconds_per_run"])
        add(f"  total time per run: {times}")
        add(f"  middle run: {fmt_seconds(tool['middle_seconds'])}  ({tool['valid_runs']} of {len(runs)} runs usable)")
        middle = tool["middle"]
        if middle:
            c = middle["counts"]
            extra = f" (+{c['not_reached']} not reached, no test ran for them)" if name == "Chaos" else ""
            add(f"  mutants: {c['mutants']}, tested: {c['tested']}{extra}, time per tested mutant: {fmt_seconds(tool.get('per_mutant'))}")
            add(f"  caught: {c['caught']} (of which timed out: {c['timed_out']}), survived: {c['survived']}, other: {c['other']}")
            if name == "Chaos":
                add(f"  survived includes {c['not_reached']} not reached, listed with lines in the JSON")
                add(f"  places skipped: {c['skipped']} ({c['skipped_share'] * 100:.1f}% of {c['mutants']})")
                for reason in c["skipped_reasons"]:
                    add(f"    {reason['count']} x {reason['kind']}: {reason['reason']}")
            else:
                add(f"  mutants without a result: {c['no_result']}")
                if c["undecided"]:
                    add(f"  undecided: {c['undecided']}")
                phases = middle.get("phases")
                if phases:
                    add("  time split: " + ", ".join(f"{k} {fmt_seconds(v)}" for k, v in phases.items()))
                add(f"  timeout per mutant: {fmt_seconds(middle.get('timeout_per_mutant'))}")
            lines = sorted({s["line"] for s in middle["survivors"]})
            add(f"  lines with survivors ({len(lines)}): {', '.join(map(str, lines)) or 'none'}")
        add("")
    add("Speed (cosmic-ray time per tested mutant divided by Chaos, tested = a test ran for it)")
    add(f"  middle runs: {fmt_ratio(result.get('speed_ratio_middle'))}")
    add(f"  first runs (cold): {fmt_ratio(result.get('speed_ratio_first_run'))}")
    add(f"  extra, middle runs with Chaos's not reached mutants counted as tested: {fmt_ratio(result.get('speed_ratio_middle_counting_not_reached'))}")
    add("")
    groups = result.get("groups")
    if groups:
        chaos_mid = result["chaos"]["middle"]
        probes = result.get("line_probes", {})
        add("Lines with survivors, from the middle runs")
        add("  cosmic-ray mutants that span several lines are matched by the line they start on.")
        add("  `Only cosmic-ray` means Chaos reported nothing on that line: no survivor and no not reached mutant.")
        titles = (
            ("only_cosmic_ray", "Only cosmic-ray has a survivor"),
            ("cosmic_ray_survivor_chaos_not_reached", "cosmic-ray survivor, Chaos: not reached by any test"),
            ("both", "Both have a survivor"),
            ("only_chaos", "Only Chaos has a survivor"),
        )
        for group, title in titles:
            lines = groups[group]
            add("")
            add(f"{title}: {len(lines)} lines")
            for line in lines:
                add(f"  line {line}")
                cosmic_here = [m for m in cosmic_mid["survivors"] if m["line"] == line]
                chaos_here = [s for s in chaos_mid["survivors"] if s["line"] == line]
                if group == "both":
                    left = [f"cosmic-ray {m['operator']}: {diff_change(m['diff'])}" for m in cosmic_here]
                    right = [f"Chaos {s['mutator']}: {s['original']}  =>  {s['replacement']}" for s in chaos_here]
                    for row in side_by_side(left, right):
                        add("    " + row)
                else:
                    for m in cosmic_here:
                        add(f"    cosmic-ray survivor: {m['operator']} ({m['key']}) in {m['function']}, ends on line {m['end_line']}")
                        add(indent(m["diff"], "      "))
                    for s in chaos_here:
                        add(f"    Chaos survivor: {s['mutator']} in {s['function']}")
                        add(indent(chaos_change(s), "      "))
                if group == "cosmic_ray_survivor_chaos_not_reached":
                    for m in (m for m in chaos_mid.get("not_reached_mutants", []) if m["line"] == line):
                        add(f"    Chaos not reached: {m['mutator']} in {m['function']}: {m['original']}  =>  {m['replacement']}")
                if group == "only_cosmic_ray":
                    add("    Chaos reported nothing on this line (no survivor, no not reached mutant)")
                if group in ("only_cosmic_ray", "cosmic_ray_survivor_chaos_not_reached"):
                    render_probe(add, probes.get(str(line), probes.get(line)))
                if group == "only_chaos":
                    others = [m for m in cosmic_mid["mutants"] if m["line"] == line]
                    seen = ", ".join(f"{m['operator']} {m['verdict']}" for m in others) or "no mutant starts here"
                    add(f"    cosmic-ray mutants starting on this line: {seen}")
        add("")
    if cosmic_mid:
        kinds = undecided(cosmic_mid["mutants"])
        if kinds:
            add("cosmic-ray mutants without a killed, survived or timeout verdict")
            for kind, items in sorted(kinds.items()):
                add(f"  {kind}: {len(items)}")
                for m in items:
                    add(f"    line {m['line']}  {m['operator']} ({m['key']})")
                    if m["diff"]:
                        add(indent(m["diff"], "        "))
                    if m.get("note"):
                        add(indent("cosmic-ray said: " + m["note"].strip(), "        "))
            add("")
    add("Verdicts that differ between runs of one tool")
    differences = result["cosmic_ray_differences"]
    add(f"  cosmic-ray: {len(differences)}")
    for d in differences:
        add(f"    line {d['line']} {d['key']}: {' / '.join(d['verdicts'])}")
    differences = result["chaos_differences"]
    add(f"  Chaos (survivors that are not in every run): {len(differences)}")
    for d in differences:
        add(f"    line {d['line']} {d['mutator']} {d['original']} -> {d['replacement']}: in run counts {d['survivor_in_run']}")
    return "\n".join(out) + "\n"


def json_ready(result, header, chaos_runs, cosmic_runs):
    def tool(summary, runs, name):
        slim = {k: v for k, v in summary.items() if k != "middle"}
        slim["runs"] = [
            {k: v for k, v in run.items() if k not in ("mutants", "report", "survivors")}
            for run in runs
        ]
        middle = summary["middle"]
        if middle:
            slim["middle_counts"] = middle["counts"]
            slim["middle_survivors"] = middle["survivors"]
            if name == "cosmic_ray":
                slim["middle_mutants"] = middle["mutants"]
                slim["middle_undecided"] = [m for k in undecided(middle["mutants"]).values() for m in k]
            else:
                slim["middle_not_reached_mutants"] = middle.get("not_reached_mutants", [])
        return slim

    data = {k: v for k, v in result.items() if k not in ("chaos", "cosmic_ray")}
    data["header"] = header
    data["chaos"] = tool(result["chaos"], chaos_runs, "chaos")
    data["cosmic_ray"] = tool(result["cosmic_ray"], cosmic_runs, "cosmic_ray")
    data["notes"] = {
        "cosmic_ray_matching": "mutants that span several lines are matched by the line they start on",
        "chaos_per_line": "Chaos is run once with --lines N-N for each line where only cosmic-ray has a survivor, outside the timed runs",
    }
    return data


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("project", help="the project folder, never written to")
    parser.add_argument("file", help="the audited file, relative to the project folder")
    parser.add_argument("--tests", nargs="+", required=True, help="test files, relative to the project folder")
    parser.add_argument("--keep-every", type=int, default=1, metavar="N", help="keep test functions 1, N+1, 2N+1 and so on in each test file, in the copies only (default 1, all)")
    parser.add_argument("--runs", type=int, default=3, help="runs per tool (default 3)")
    parser.add_argument("--chaos", required=True, help="the Chaos binary (a release build)")
    parser.add_argument("--python", required=True, help="the interpreter that has the project's packages")
    parser.add_argument("--cosmic-ray", default="cosmic-ray", help="the cosmic-ray command (default cosmic-ray)")
    parser.add_argument("--out", required=True, help="folder for the results")
    parser.add_argument("--tmp-base", default="/tmp", help="where the short temporary folder goes (default /tmp)")
    args = parser.parse_args(argv)
    if args.runs < 1:
        parser.error("--runs must be 1 or more")
    if args.keep_every < 1:
        parser.error("--keep-every must be 1 or more")
    args.names = [os.path.abspath(args.project), os.path.realpath(args.project)]
    args.project = os.path.realpath(args.project)
    args.chaos = os.path.abspath(args.chaos)
    args.python = os.path.abspath(args.python)
    args.out = os.path.abspath(args.out)
    if not os.path.isdir(args.project):
        parser.error(f"{args.project} is not a folder")
    if os.path.isabs(args.file):
        args.file = os.path.relpath(os.path.realpath(args.file), args.project)
    args.file = os.path.normpath(args.file)
    if args.file.split("/")[0] in ("..", ".") or any(
        os.path.isabs(t) or ".." in t.split("/") for t in args.tests
    ):
        parser.error("the file and the tests must be inside the project folder")
    # Found now, since the tools do not get the folders of the project in their `PATH`.
    cosmic = shlex.split(args.cosmic_ray)
    if cosmic and (program := shutil.which(cosmic[0])):
        args.cosmic_ray = shlex.join([os.path.abspath(program), *cosmic[1:]])
    if args.keep_every > 1:
        folders = [t for t in args.tests if os.path.isdir(os.path.join(args.project, t))]
        if folders:
            parser.error(f"--keep-every above 1 needs test files, not folders: {', '.join(folders)}")
    if len(os.path.realpath(args.tmp_base)) > MAX_TMP_BASE:
        parser.error(f"--tmp-base is longer than {MAX_TMP_BASE} characters, Chaos's socket path would be too long")
    args.skip = []
    return args


def tool_version(args, command):
    env = {**tool_env(args.names, "/")[0], "PYTHONDONTWRITEBYTECODE": "1"}
    try:
        done = subprocess.run(
            [*shlex.split(command), "--version"], capture_output=True, text=True, timeout=60, cwd="/", env=env
        )
        return (done.stdout or done.stderr).strip()
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    for exe in (args.chaos, args.python):
        if not (os.path.isfile(exe) and os.access(exe, os.X_OK)):
            raise SetupError(f"{exe} is not an executable file")
    # SIGTERM ends the comparison the same way Ctrl-C does, so the copies are deleted.
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    try:
        with working_folder(args) as work:
            use_git = is_git_project(args.project)
            randomly = has_plugin(args.python, "pytest-randomly")
            return run_all(args, work, use_git, randomly, tool_version(args, args.cosmic_ray))
    except BaseException:
        # cosmic-ray starts pytest in its own session, which can outlive the kill for a
        # moment and write its cache into the folder that was just removed.
        if args.skip:
            time.sleep(3)
            remove(args.skip[-1])
        raise


def run_all(args, work, use_git, randomly, cosmic_version):
    # Read from the project, which is not written to: the same choice the copies get.
    selection = thin_tests(args.project, args.tests, args.keep_every, write=False) if args.keep_every > 1 else {}
    pytest_info = probe_pytest(args, work, use_git)
    plugins = ", ".join(f"{n} {'yes' if v else 'no'}" for n, v in pytest_info["plugins"].items())
    header = {
        "file": args.file,
        "tests": " ".join(args.tests),
        "runs per tool": args.runs,
        "copy": "git ls-files" if use_git else "whole folder without caches and virtual environments",
        "pytest-randomly": "installed, seed 1 for both" if randomly else "not installed",
        "pytest addopts": " ".join(pytest_info["addopts"]) or "(none)",
        "PYTEST_ADDOPTS": pytest_info["env_addopts"] or "(not set)",
        "pytest plugins installed": plugins,
        "variables the tools do not get": " ".join(tool_env(args.names, work)[1]) or "(none)",
        "same for both": "PYTHONHASHSEED=0, PYTHONDONTWRITEBYTECODE=1",
        "chaos": tool_version(args, shlex.quote(args.chaos)),
        "cosmic-ray": cosmic_version,
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
        **selection_header(args.keep_every, selection),
    }  # fmt: skip
    problems = [f"the times do not compare: {w}" for w in pytest_info["warnings"]]
    if pytest_info["error"]:
        problems.append(f"the pytest options could not be read: {pytest_info['error']}")
    if "8.9.0" not in cosmic_version:
        problems.append(f"cosmic-ray is `{cosmic_version}`, 8.9.0 was meant")
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    base = result_base(args.out, args.file, stamp, args.keep_every)
    chaos_runs, cosmic_runs = [], []

    def finish(incomplete=None):
        result = compare(chaos_runs, cosmic_runs)
        result.update(keep_fields(args.keep_every, selection))
        if problems:
            result["counts"] = False
            result["setup_problems"] = problems
        if incomplete:
            result["counts"] = False
            result["incomplete"] = incomplete
        note_change(args, result)
        return result

    try:
        for number in range(1, args.runs + 1):
            print(f"run {number} of {args.runs}: Chaos", file=sys.stderr, flush=True)
            chaos_runs.append(run_chaos(args, work, use_git))
            print(f"run {number} of {args.runs}: cosmic-ray", file=sys.stderr, flush=True)
            cosmic_runs.append(run_cosmic(args, work, use_git, randomly))
    except BaseException as error:
        # Keep the runs that are finished, marked as incomplete, then go on failing.
        why = "interrupted" if isinstance(error, KeyboardInterrupt) else f"{type(error).__name__}: {error}"
        result = finish(f"{why} after {len(chaos_runs)} Chaos and {len(cosmic_runs)} cosmic-ray runs")
        try:
            write_results(base, header, result, chaos_runs, cosmic_runs)
        except Exception:  # noqa: BLE001
            pass
        raise
    result = finish()
    # The timed result is on disk before the extra runs start, so a failing probe cannot cost it.
    write_results(base, header, result, chaos_runs, cosmic_runs)
    targets = probe_targets(result)
    if targets:
        print(f"Chaos on {len(targets)} single lines (not timed)", file=sys.stderr, flush=True)
        result["line_probes"] = probe_lines(args, work, use_git, targets)
        note_change(args, result)
    text = write_results(base, header, result, chaos_runs, cosmic_runs)
    sys.stdout.write(text)
    print(f"written: {base}.txt and {base}.json", file=sys.stderr)
    return 0 if result["counts"] else 2


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SetupError as error:
        print(f"compare_python: {error}", file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        print("compare_python: interrupted, the copies are removed", file=sys.stderr)
        sys.exit(130)
