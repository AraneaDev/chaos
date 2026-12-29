#!/usr/bin/env python3
"""Compare Chaos with Stryker 10.2 on one TypeScript or JavaScript file that vitest or jest
tests: does Chaos find every weak spot that Stryker finds, and how long does each take?

    python3 bench/compare_typescript.py PROJECT FILE --tests TEST [TEST ...] \\
        --chaos CHAOS --out FOLDER [--keep-every N] [--runs 3] [--workers 2]

FILE and the tests are relative to PROJECT. The project is never written to: each tool works on
its own copy in a short temporary folder, with the packages of the project, and the copies are
removed afterwards, also on Ctrl-C and on errors. Stryker is installed once into a cache outside
the repository and from there only into its own copy, in a folder where it finds the vitest or
jest of the project. With both installed, `--runner` says which one to use. A project with a link
to a place outside of it is refused, because the tools could write there through it. Only a
`node_modules` that is a link is copied instead. The tools do not get the environment variables
that name the project. When a file of the project has changed all the same, for example because a
setting of the project names its full path, the result does not count and says which one.

One audit at a time, the tools take turns, and the middle run by total time counts. Both get the
same highest number of workers and the same test files, and neither changes texts. With `--keep-every N`
the 1st test function of each test file stays and every N after that, in both copies, so there
are weak spots to find. Tests that do not run are not counted.

When a process is stopped for lack of memory, or a mutant of Chaos has no result, the result does
not count. Chaos tells of other signals only in its first run: when somebody else stops a process
after that, it tests that mutant again and says nothing.

The exit code is 0 when the result counts, 2 when it does not and 1 when nothing could run.
"""

import argparse
import collections
import datetime
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import compare_python as shared  # noqa: E402
import stryker_gaps  # noqa: E402

SetupError = shared.SetupError
HERE = os.path.dirname(os.path.abspath(__file__))
STRYKER = "10.2.0"
# The major versions that Chaos knows, with the program of each.
RUNNERS = {"vitest": (("4", "5"), "vitest.mjs"), "jest": (("30",), "bin/jest.js")}
CAUGHT = ("Killed", "Timeout")
DECIDED = (*CAUGHT, "Survived", "NoCoverage")
# Caches that a tool writes beside the packages.
NOT_COPIED = (".cache", ".vite", ".vite-temp", ".vitest", ".vitest-cache", ".experimental-vitest-cache")
# What Stryker says when one of its processes is stopped from outside, such as by a memory limit.
STOPPED = re.compile(r"exited unexpectedly with exit code \S+ \((SIG\w+)\)")

# As in src, which a test compares: the note about tests that fail in the first run.
FAILED = "fail without any change to the code"
# The same for a process that was stopped from outside, after which Chaos ran that part again.
STOPPED_CHAOS = re.compile(r"stopped by signal (?:\d+ \()?(\w+)")
UNKNOWN_END = "it is not known how"
# What Chaos says when its run is another one than that of Stryker: with the config of a folder
# above, or without something of the project that Stryker follows.
OTHER_RUN = ("The tests ran with the vitest config", "is not used. Chaos runs each test file", "Chaos does not follow")


# --- Reading results. Tested in bench/test_compare_typescript.py. ---------------------------


def stryker_config(file, workers, plugin, report, config=None, runner="vitest", node_flags=()):
    """The whole configuration of Stryker. The one of the project is not read. It does not name
    the tests: with its option `testFiles`, Stryker 10.2 tests a mutant that runs while the file
    loads without loading the file again, so that it survives whatever the tests check."""
    file_of = {"configFile": config} if config else {}
    # Chaos runs every test file that it is given too.
    of_runner = {"related": False, **file_of}
    if runner == "jest":
        of_runner = {"projectType": "custom", "enableFindRelatedTests": False, **file_of}
    return {
        "testRunner": runner,
        "testRunnerNodeArgs": list(node_flags),
        "plugins": [plugin],
        "mutate": [file],
        "concurrency": workers,
        "mutator": {"excludedMutations": ["StringLiteral"]},
        "reporters": ["json"],
        "jsonReporter": {"fileName": report},
        "coverageAnalysis": "perTest",
        "checkers": [],
        runner: of_runner,
        "allowConsoleColors": False,
        "cleanTempDir": "always",
    }


def stryker_mutants(report, file):
    """Every mutant that Stryker tested, from its JSON report. Those of the kind that is left
    out are `Ignored` and go."""
    found = []
    for mutant in report["files"].get(file, {"mutants": []})["mutants"]:
        if mutant["status"] == "Ignored":
            continue
        start, end = mutant["location"]["start"], mutant["location"]["end"]
        found.append(
            {
                "line": start["line"],
                "column": start["column"],
                "end_line": end["line"],
                "end_column": end["column"],
                "mutator": mutant["mutatorName"],
                "replacement": mutant.get("replacement", ""),
                "verdict": mutant["status"],
                "static": bool(mutant.get("static")),
                "seconds": mutant["duration"] / 1000 if "duration" in mutant else None,
                "note": (mutant.get("statusReason") or "")[-300:],
            }
        )
    return found


def with_original(mutants, source):
    """Adds what stands in the source at the place of each mutant."""
    lines = re.split(r"\r\n|[\n\r\u2028\u2029]", source)
    for m in mutants:
        some = lines[m["line"] - 1 : m["end_line"]]
        some[-1] = some[-1][: m["end_column"] - 1]
        some[0] = some[0][m["column"] - 1 :]
        m["original"] = " ".join(" ".join(some).split())
    return mutants


def stryker_counts(mutants):
    counts = collections.Counter(m["verdict"] for m in mutants)
    caught = sum(counts[verdict] for verdict in CAUGHT)
    return {
        "mutants": len(mutants),
        "tested": caught + counts["Survived"],
        "caught": caught,
        "timed_out": counts["Timeout"],
        "survived": counts["Survived"] + counts["NoCoverage"],
        "not_reached": counts["NoCoverage"],
        "other": {k: n for k, n in sorted(counts.items()) if k not in DECIDED},
    }


def stryker_problems(report, mutants, tests, log):
    """Everything that makes a run of Stryker not count."""
    found = [f"a process of Stryker was stopped by {name}" for name in STOPPED.findall(log)]
    ran = {file for file, each in report.get("testFiles", {}).items() if each.get("tests")}
    found += [f"Stryker did not use the test file {test}" for test in tests if test not in ran]
    others = sorted(ran - set(tests))
    if others:
        found.append(f"Stryker also used other test files: {', '.join(others)}")
    if not mutants:
        found.append("Stryker made no mutants")
    elif not any(m["verdict"] in CAUGHT for m in mutants):
        found.append("Stryker caught nothing: the tests may not load the changed copy")
    waiting = [m for m in mutants if m["verdict"] == "Pending"]
    if waiting:
        found.append(f"{len(waiting)} mutants of Stryker have no result")
    return found


def chaos_problems(report, test_files, workers):
    """Everything that makes a run of Chaos not count. Stryker refuses to start when a test fails
    in the first run, and Chaos goes on without that test. Chaos also goes on when a process is
    stopped from outside, but only its notes about the first run say so."""
    found = shared.chaos_problems(report, test_files, workers)
    stopped = [name for note in report["notes"] for name in STOPPED_CHAOS.findall(note)]
    found += [f"a process of Chaos was stopped by {name}, and that part ran again" for name in stopped]
    if any(UNKNOWN_END in note for note in report["notes"]):
        found.append(f"a process of Chaos ended, and {UNKNOWN_END}, and that part ran again")
    if count := report["not_scored"]["not_measured"]:
        why = [r for r in report["not_scored"]["reasons"] if r["kind"] == "not measured"]
        why = ", ".join(f"{r['reason']} ({r['count']})" for r in why)
        found.append(f"Chaos has no result for {count} mutants: {why}")
    found += [f"Chaos did not use every test: {note}" for note in report["notes"] if FAILED in note]
    other = [note for note in report["notes"] if any(text in note for text in OTHER_RUN)]
    found += [f"Chaos and Stryker did not get the same run: {note}" for note in other]
    if report["unreliable_tests"]:
        found.append(f"Chaos calls tests unreliable: {report['unreliable_tests']}")
    return found


def exit_problem(name, code, output):
    """What a tool that did not end well has to say, or None."""
    if code == 0:
        return None
    if code < 0:
        return f"{name} was stopped by {signal.Signals(-code).name}"
    # Stryker says what is wrong first, and then where in its own code.
    at = output.find("ERROR")
    said = output[at : at + 700] if at >= 0 else output.strip()[-500:]
    return f"{name} exited with {code}: {said}"


def change_id(mutant):
    return (mutant["line"], mutant["mutator"], mutant["original"], mutant["replacement"])


def chaos_verdicts(listing, report):
    """Every mutant that Chaos lists, with what became of it. The report names the survivors and
    the not reached ones one by one. Of the others it only says how many were not scored, so
    they are only called caught when there are as many as were caught."""
    survived = collections.Counter(map(change_id, shared.each_survivor(report)))
    missed = collections.Counter(map(change_id, report.get("not_reached_mutants", [])))
    found = []
    for mutant in listing["mutants"]:
        verdict = None
        for name, some in (("survived", survived), ("not reached", missed)):
            if verdict is None and some[change_id(mutant)] > 0:
                some[change_id(mutant)] -= 1
                verdict = name
        kept = {k: mutant[k] for k in ("line", "mutator", "original", "replacement", "function")}
        found.append({**kept, "verdict": verdict})
    rest = [m for m in found if m["verdict"] is None]
    all_caught = len(rest) == report["killed"] + report["timed_out"]
    for mutant in rest:
        mutant["verdict"] = "caught" if all_caught else "caught or not measured"
    return found


def line_groups(stryker, chaos, name="stryker"):
    """The lines by which tool has a mutant there that survived or that no test reached. `name` is
    that of the other tool."""
    of_stryker = {m["line"] for m in stryker if m["verdict"] in ("Survived", "NoCoverage")}
    of_chaos = {m["line"] for m in chaos if m["verdict"] in ("survived", "not reached")}
    return {
        f"only_{name}": sorted(of_stryker - of_chaos),
        "both": sorted(of_stryker & of_chaos),
        "only_chaos": sorted(of_chaos - of_stryker),
    }


def inside(mutant, chaos):
    """What Chaos missed on the other lines of a mutant of Stryker that has several, and how
    many it has there that the tests caught."""
    lines = range(mutant["line"] + 1, mutant["end_line"] + 1)
    there = [m for m in chaos if m["line"] in lines]
    missed = [m for m in there if m["verdict"] in ("survived", "not reached")]
    return missed, len(there) - len(missed)


def differences(runs, ident):
    """Mutants that have another verdict in another run: the mutant and its verdicts."""
    seen = {}
    for number, mutants in enumerate(runs):
        for m in mutants:
            verdicts = seen.setdefault(ident(m), [[] for _ in runs])
            verdicts[number].append(m["verdict"])
    out = []
    for key, verdicts in sorted(seen.items(), key=lambda each: each[0][:2]):
        verdicts = ["+".join(sorted(v)) or "absent" for v in verdicts]
        if len(set(verdicts)) > 1:
            out.append({"mutant": list(key), "verdicts": verdicts})
    return out


def stryker_id(mutant):
    return (mutant["line"], mutant["column"], mutant["mutator"], mutant["original"], mutant["replacement"])


# --- Copies ---------------------------------------------------------------------------------


def package_folder(project, file):
    """The nearest folder with a `package.json`, where both tools are started."""
    folder = os.path.dirname(file)
    while not os.path.isfile(os.path.join(project, folder, "package.json")):
        if not folder:
            raise SetupError(f"there is no package.json in {project} for {file}")
        folder = os.path.dirname(folder)
    return folder


def package_folders(project):
    """Every `node_modules` of the project itself, relative to it."""
    for folder, names, _ in os.walk(project):
        if "node_modules" in names:
            yield os.path.relpath(os.path.join(folder, "node_modules"), project)
        names[:] = [n for n in names if n not in shared.NOT_COPIED_DIRS]


def copy_packages(project, dest):
    """Copies the installed packages, also when their folder is a link in the project, because a
    tool can write in them."""
    for folder in package_folders(project):
        source, target = os.path.realpath(os.path.join(project, folder)), os.path.join(dest, folder)
        # What git has of it comes along too.
        if os.path.isdir(shared.inside(dest, target)):
            shutil.rmtree(target)
        shutil.copytree(source, target, symlinks=True, ignore=shutil.ignore_patterns(*NOT_COPIED))


def runner_folder(dest, package, name):
    """Where the test runner is that the code in this package gets, or None."""
    folder = os.path.join(dest, package).rstrip("/")
    while folder.startswith(dest):
        found = os.path.join(folder, "node_modules", name)
        if os.path.isfile(os.path.join(found, "package.json")):
            return found
        folder = os.path.dirname(folder)
    return None


def find_runner(dest, package, wanted=None):
    """`(name, folder, version)` of the test runner of this package."""
    found = {name: folder for name in RUNNERS if (folder := runner_folder(dest, package, name))}
    if wanted is None and len(found) > 1:
        raise SetupError("vitest and jest are both installed in the project, choose one with --runner")
    name = wanted or next(iter(found), None)
    if name not in found:
        raise SetupError(f"{name or 'vitest or jest'} is not installed in the project")
    version = package_version(found[name])
    versions = RUNNERS[name][0]
    if version.split(".")[0] not in versions:
        raise SetupError(f"{name} {version} is not one of {', '.join(versions)}")
    return name, found[name], version


def package_version(folder):
    with open(os.path.join(folder, "package.json")) as opened:
        return json.load(opened)["version"]


class Script:
    """What the `test` script of a package gives to the runner. Both tools get exactly this: Chaos in
    a script that has only this in it, and Stryker in its config and its environment."""

    def __init__(self, env=None, node_flags=(), config=None, dropped=()):
        self.env = dict(env or {})
        self.node_flags = list(node_flags)
        self.config = config
        self.dropped = list(dropped)

    def text(self, runner):
        """The script for Chaos, which gets the config in its settings."""
        command = [f"{name}={shlex.quote(value)}" for name, value in self.env.items()]
        if self.node_flags:
            flags = map(shlex.quote, self.node_flags)
            return " ".join([*command, "node", *flags, f"node_modules/{runner}/{RUNNERS[runner][1]}"])
        return " ".join([*command, runner])


# These start a program and give it nothing.
STARTERS = ("cross-env", "cross-env-shell", "npx", "bunx", "npm", "pnpm", "yarn", "bun", "run", "exec", "x", "dlx")
# Options that do not change which tests run or what they check, so neither tool gets them. Those
# in the second list have a value. The name of an option that is not here stops the comparison.
HARMLESS = {
    "vitest": ("run", "watch", "--run", "--watch", "-w", "--silent", "--passWithNoTests", "--color", "--no-color"),
    "jest": (
        *("--ci", "--silent", "--verbose", "--runInBand", "-i", "--passWithNoTests", "--no-cache", "--cache"),
        *("--color", "--colors", "--no-color", "--forceExit", "--detectOpenHandles", "--watch", "--watchAll"),
        *("--no-watchman", "--collectCoverage", "--bail", "-b", "--logHeapUsage"),
    ),
}
HARMLESS_VALUE = {"vitest": ("--reporter", "--outputFile", "--maxWorkers"), "jest": ("--maxWorkers", "-w", "--reporters")}


def shell_commands(script):
    """The commands of a script, each as its words."""
    words = shlex.shlex(script, posix=True, punctuation_chars=";&|<>()")
    words.whitespace_split = True
    commands = [[]]
    for word in words:
        if word in ("&&", ";"):
            commands.append([])
        elif word and set(word) <= set(";&|<>()"):
            raise SetupError(f"the `test` script has `{word}` in it: {script}")
        else:
            commands[-1].append(word)
    return [command for command in commands if command]


def read_script(scripts, runner, name="test", depth=0):
    """What the script `name` gives to the runner. Whatever is not understood is an error, because
    the two tools could then get different runs."""
    script = scripts.get(name, "")
    refuse = f"the comparison cannot give both tools the same run as the script `{script}`:"
    if "$" in script or "`" in script:
        raise SetupError(f"{refuse} it has a value that only a shell knows")
    if depth > 9:
        raise SetupError(f"{refuse} it runs itself")
    try:
        commands = shell_commands(script)
    except ValueError as error:
        raise SetupError(f"{refuse} {error}")
    is_runner = lambda word: word == runner or re.search(rf"node_modules/(\.bin/{runner}|{runner}/.*\.m?js)$", word)
    exported, found = {}, []
    for command in commands:
        env = dict(exported)
        words = list(command)
        sets = words[0] == "export"
        if words[0] in (".", "source", "cd"):
            raise SetupError(f"{refuse} it has `{' '.join(words)}`")
        before = []
        while words and not is_runner(words[0]):
            word = words.pop(0)
            if re.match(r"[A-Za-z_]\w*=", word):
                key, value = word.split("=", 1)
                env[key] = value
            else:
                before.append(word)
        if sets:
            exported = env
            continue
        if not words:
            called = [word for word in before if word in scripts and word != name]
            starts = before and before[0] in (*STARTERS, "node")
            if starts and called:
                rest = before[before.index(called[0]) + 1 :]
                if rest and rest != ["--"]:
                    raise SetupError(f"{refuse} it gives `{called[0]}` more arguments")
                inner = read_script(scripts, runner, called[0], depth + 1)
                if inner is not None:
                    inner.env = {**env, **inner.env}
                    found.append(inner)
            continue
        flags = []
        if "node" in before:
            at = before.index("node")
            before, flags = before[:at], before[at + 1 :]
        for word in before:
            if word not in STARTERS and not word.startswith("-"):
                raise SetupError(f"{refuse} `{word}` is not followed")
        found.append(Script(env, flags, *read_options(words[1:], runner, refuse)))
    if len(found) > 1:
        raise SetupError(f"{refuse} it starts {runner} more than once")
    return found[0] if found else (Script() if depth == 0 else None)


def read_options(words, runner, refuse):
    """`(config, options that neither tool gets)`."""
    config, dropped = None, []
    while words:
        word = words.pop(0)
        name, has_value, value = word.partition("=")
        if name in ("--config", "-c"):
            config = value if has_value else (words.pop(0) if words else "")
            if not config or config.startswith("{"):
                raise SetupError(f"{refuse} its config is no file")
        elif name in HARMLESS[runner] or name.startswith("--coverage"):
            dropped.append(word)
        elif name in HARMLESS_VALUE[runner]:
            dropped.append(word if has_value or not words else f"{word} {words.pop(0)}")
        else:
            raise SetupError(f"{refuse} Stryker cannot be given `{word}`")
    return config, dropped


def same_script(dest, package, runner, wanted=None):
    """Puts a `test` script in the package that gives Chaos what Stryker gets too. `wanted` is the
    config that the user has chosen."""
    path = os.path.join(package, "package.json")
    with open(path) as opened:
        manifest = json.load(opened)
    scripts = manifest.get("scripts", {})
    script = read_script(scripts, runner)
    script.config = wanted or script.config
    if script.config and not os.path.isfile(os.path.join(package, script.config)):
        raise SetupError(f"the config `{script.config}` of the `test` script is not there")
    if "test" in scripts:
        scripts["test"] = script.text(runner)
        shared.write_file(dest, path, json.dumps(manifest, indent=2, ensure_ascii=False) + "\n")
    return script


def remove_other_tests(runner, folder, dest, package, tests, script, names):
    """Takes every test file away from the copy `dest` that the runner would run for this package and
    that is not one of `tests`. Returns how many."""
    command = ["node", *script.node_flags, os.path.join(folder, RUNNERS[runner][1])]
    command += ["list", "--filesOnly", "--json"] if runner == "vitest" else ["--listTests", "--json"]
    command += ["--config", script.config] if script.config else []
    env = {**shared.tool_env(names, package)[0], **script.env}
    done = subprocess.run(command, cwd=package, env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL)
    try:
        # Something in the project can write a line of its own before it.
        listed = json.loads(done.stdout[done.stdout.index("["):])
    except ValueError:
        raise SetupError(f"{runner} does not list its test files: {(done.stderr or done.stdout).strip()[-500:]}")
    files = {os.path.realpath(each["file"] if runner == "vitest" else each) for each in listed}
    given = {os.path.realpath(os.path.join(package, test)) for test in tests}
    if missing := sorted(given - files):
        raise SetupError(f"{runner} does not run {', '.join(os.path.relpath(each, package) for each in missing)}")
    others = sorted(files - given)
    for file in others:
        if not file.startswith(os.path.realpath(package) + os.sep):
            raise SetupError(f"{file} is a test file outside of the package")
        shared.inside(dest, file)
    for file in others:
        os.remove(shared.inside(dest, file))
    return len(others)


def thin(args, dest, write):
    """Leaves tests out of the files in `dest`, and says per file which stay and which go."""
    selection = {}
    env, _ = shared.tool_env(args.names, os.getcwd())
    for test in args.tests:
        path = os.path.join(dest, test)
        with open(path, "rb") as opened:
            source = opened.read().decode()
        question = {"name": os.path.basename(test), "source": source, "keepEvery": args.keep_every}
        command = ["node", os.path.join(HERE, "thin_tests.mjs"), stryker_gaps.instrumenter()]
        done = subprocess.run(command, input=json.dumps(question).encode(), capture_output=True, env=env)
        if done.returncode != 0:
            raise SetupError(f"{test}: {done.stderr.decode().strip()[-300:]}")
        answer = json.loads(done.stdout)
        if "error" in answer:
            raise SetupError(f"{test}: {answer['error']}")
        kept, left = answer["kept"], answer["leftOut"]
        selection[test] = {"total": len(kept) + len(left), "kept": kept, "left_out": left}
        if write and left:
            if os.path.islink(path) or not os.path.realpath(path).startswith(dest + os.sep):
                raise SetupError(f"`{test}` is a link, it is not rewritten")
            shared.write_file(dest, path, answer["source"])
    return selection


def track_all(dest):
    """Makes a repository of a copy. Chaos copies the whole one around it when git says that the
    project is part of it."""
    for command in (["init", "-q"], ["add", "-A", "-f"]):
        subprocess.run(["git", *command], cwd=dest, check=True, capture_output=True, env={**shared.git_env(), "PWD": dest})


def new_copy(args, work, name):
    dest = os.path.join(work, name)
    shared.copy_project(args.project, dest, args.use_git)
    for folder in package_folders(args.project):
        # Their packages are copied below.
        if os.path.islink(link := os.path.join(dest, folder)):
            shared.inside(dest, os.path.dirname(link))
            os.unlink(link)
    shared.refuse_links(dest)
    for needed in [args.file, *args.tests, *([args.config] if args.config else [])]:
        if not os.path.isfile(os.path.join(dest, needed)):
            raise SetupError(f"`{needed}` is no file in the copy of the project (is it tracked in git?)")
    if args.use_git:
        track_all(dest)
    copy_packages(args.project, dest)
    shared.refuse_links(dest)
    if args.keep_every > 1:
        thin(args, dest, write=True)
    return dest


def configure_chaos(copies, more=""):
    """The settings of Chaos for its copy, `k`: the user's own configuration does not count."""
    config = os.path.join(copies.work, "cfg", "chaos")
    os.makedirs(config)
    with open(os.path.join(config, "config.toml"), "w") as f:
        f.write(f"allowed_folders = {shared.toml_list([os.path.join(copies.work, 'k')])}\n")
        f.write("allow_project_commands = true\n")
    settings = (
        (f"tests = {shared.toml_list(copies.tests)}\n" if copies.tests else "")
        + f"workers = {copies.args.workers}\nstrings = false\ntime_limit = 86400\n"
        f"max_survivors = {shared.SURVIVOR_LIMIT}\n{more}"
    )
    shared.write_file(copies.work, os.path.join(copies.chaos, "chaos.toml"), settings)


class Copies:
    """The copy of each tool. They are made once, since neither tool changes what it copies."""

    def __init__(self, args, work):
        self.args = args
        self.work = work
        self.package = package_folder(args.project, args.file)
        self.file = os.path.relpath(args.file, self.package or ".")
        self.tests = [os.path.relpath(test, self.package or ".") for test in args.tests]
        if any(test.startswith("..") for test in self.tests):
            raise SetupError(f"the tests are not in the package of the file, `{self.package}`")
        self.chaos = os.path.join(new_copy(args, work, "k"), self.package)
        stryker = new_copy(args, work, "r")
        self.runner, folder, self.version = find_runner(stryker, self.package, args.runner)
        self.stryker = os.path.join(stryker, self.package).rstrip("/")
        for dest, package in ((os.path.join(work, "k"), self.chaos), (stryker, self.stryker)):
            self.script = same_script(dest, package, self.runner, args.runner_config)
        self.removed = remove_other_tests(
            self.runner, folder, stryker, self.stryker, self.tests, self.script, args.names
        )
        self.prepare_chaos()
        self.prepare_stryker()

    def prepare_chaos(self):
        settings = f'runner = "{self.runner}"\n'
        if self.script.config:
            settings += f"runner_config = {shared.toml_string(self.script.config)}\n"
        configure_chaos(self, settings)

    def prepare_stryker(self):
        # A `node_modules` of its own in the one of the project: Stryker finds its packages in
        # there first, and the test runner of the project one folder up.
        packages = os.path.join(self.stryker, "node_modules", ".stryker", "node_modules")
        shared.inside(self.work, packages)
        shutil.copytree(stryker_gaps.installed(f"stryker-{self.runner}", "--legacy-peer-deps"), packages, symlinks=True)
        scope = os.path.join(packages, "@stryker-mutator")
        self.program = os.path.join(scope, "core", "bin", "stryker.js")
        self.report = os.path.join(self.work, "stryker.json")
        plugin = os.path.join(scope, f"{self.runner}-runner", "dist", "src", "index.js")
        config = stryker_config(
            self.file, self.args.workers, plugin, self.report, self.script.config, self.runner, self.script.node_flags
        )
        self.config = os.path.join(self.stryker, "stryker.compare.json")
        shared.write_file(self.work, self.config, json.dumps(config))


# --- One run of each tool -------------------------------------------------------------------


def chaos_env(args, work):
    return {
        **shared.tool_env(args.names, work)[0],
        "XDG_CONFIG_HOME": os.path.join(work, "cfg"),
        "XDG_CACHE_HOME": os.path.join(work, "c"),
    }


def ask_chaos(args, copies, *options):
    """`(code, answer or None, stderr, seconds)` of `chaos audit FILE --json`."""
    # A list tests nothing, so there Chaos refuses it.
    fresh = [] if "--list" in options else ["--fresh"]
    command = [*getattr(args, "sandbox", []), args.chaos, "audit", copies.file, "--json", *fresh, *options]
    code, out, err, seconds = shared.run_process(command, copies.chaos, chaos_env(args, copies.work))
    try:
        answer = json.loads(out) if code == 0 else None
    except ValueError as error:
        raise RuntimeError(f"the output of chaos is not JSON: {error}")
    return code, answer, err, seconds


def run_chaos(args, copies, problems_of=chaos_problems):
    code, report, err, seconds = ask_chaos(args, copies)
    run = {"seconds": seconds, "problems": []}
    if report is None:
        run["problems"].append(exit_problem("chaos", code, err))
        return run
    _, listing, _, _ = ask_chaos(args, copies, "--list")
    run["report"] = report
    run["counts"] = shared.chaos_counts(report)
    run["mutants"] = chaos_verdicts(listing, report)
    run["problems"] += problems_of(report, len(copies.tests), args.workers)
    missed = sum(m["verdict"] in ("survived", "not reached") for m in run["mutants"])
    if missed != run["counts"]["survived"]:
        run["problems"].append("the list of Chaos does not have every survivor of its report")
    return run


def run_stryker(args, copies):
    if os.path.exists(copies.report):
        os.remove(copies.report)
    command = ["node", copies.program, "run", copies.config]
    env = {**shared.tool_env(args.names, copies.stryker)[0], **copies.script.env}
    code, out, err, seconds = shared.run_process(command, copies.stryker, env)
    log = out + err
    run = {"seconds": seconds, "problems": []}
    if code != 0 or not os.path.exists(copies.report):
        problem = exit_problem("Stryker", code, log) or f"Stryker wrote no report: {log.strip()[-500:]}"
        run["problems"].append(problem)
        return run
    with open(copies.report) as opened:
        report = json.load(opened)
    with open(os.path.join(copies.stryker, copies.file), "rb") as opened:
        source = opened.read().decode()
    run["mutants"] = with_original(stryker_mutants(report, copies.file), source)
    run["counts"] = stryker_counts(run["mutants"])
    run["problems"] += stryker_problems(report, run["mutants"], copies.tests, log)
    return run


def killed_for_memory():
    """How many processes the system has stopped for lack of memory: of the control group that
    this script and the tools are in, or else of the whole machine."""
    places = ["/proc/vmstat"]
    if os.path.exists("/proc/self/cgroup"):
        with open("/proc/self/cgroup") as opened:
            own = [line.rstrip("\n")[3:] for line in opened if line.startswith("0::")]
        places = [f"/sys/fs/cgroup{folder}/memory.events" for folder in own] + places
    for path in places:
        try:
            with open(path) as opened:
                return next(int(line.split()[1]) for line in opened if line.startswith("oom_kill "))
        except (OSError, StopIteration):
            continue
    return 0


def watched(run, name):
    """One run, with what the tool itself may not say: that a process of it was stopped for lack
    of memory. Chaos then tests that mutant again."""
    before = killed_for_memory()
    result = run()
    if count := killed_for_memory() - before:
        result["problems"].append(f"the system stopped {count} processes for lack of memory while {name} ran")
    return result


def probe(args, copies, line):
    """Chaos on one line, not timed: whether it finds something there by itself."""
    code, report, err, _ = ask_chaos(args, copies, "--lines", str(line))
    if report is None:
        raise RuntimeError(exit_problem("chaos", code, err))
    return shared.summarize_probe(report)


# --- The comparison and its output ----------------------------------------------------------


def compare(chaos_runs, stryker_runs, other="stryker"):
    """`other` is the name of the tool that Chaos is compared with, and of its keys in the result."""
    result = {"counts": True}
    for name, runs, ident in (("chaos", chaos_runs, change_id), (other, stryker_runs, stryker_id)):
        tool = shared.summarize_tool(runs)
        result[name] = tool
        result["counts"] &= bool(runs) and not any(run["problems"] for run in runs)
        tool["differences"] = differences([r["mutants"] for r in runs if "mutants" in r], ident)
        if tool["middle"]:
            tool["per_mutant"] = shared.per_mutant(tool["middle_seconds"], tool["middle"]["counts"]["tested"])
    chaos, stryker = result["chaos"]["middle"], result[other]["middle"]
    if chaos and stryker:
        result["groups"] = line_groups(stryker["mutants"], chaos["mutants"], other)
        result[f"time_of_chaos_to_{other}"] = chaos["seconds"] / stryker["seconds"]
    return result


def mutant_line(m):
    seconds = f", {m['seconds']:.2f}s" if m.get("seconds") is not None else ""
    static = ", runs while the file loads" if m.get("static") else ""
    return f"{m['mutator']}: {m['original'][:120]}  ->  {m['replacement'][:120]}  ({m['verdict']}{seconds}{static})"


def render(header, result, chaos_runs, stryker_runs, other="stryker"):
    title = other.capitalize()
    only = f"only_{other}"
    out = [f"Comparison of Chaos and {title}", *(f"  {k}: {v}" for k, v in header.items()), ""]
    add = out.append
    if not result["counts"]:
        problems = []
        for name, runs in (("Chaos", chaos_runs), (title, stryker_runs)):
            for number, run in enumerate(runs, 1):
                problems += [f"  {name} run {number}: {p}" for p in run["problems"]]
        problems += [f"  {p}" for p in result.get("setup_problems", [])]
        if result.get("incomplete"):
            problems.append(f"  incomplete: {result['incomplete']}")
        shared.banner(out, ["THIS RESULT DOES NOT COUNT. Problems:", *problems])
    for name in ("chaos", other):
        tool = result[name]
        add(name.capitalize())
        times = ", ".join(map(shared.fmt_seconds, tool["seconds_per_run"]))
        add(f"  total time per run: {times}, middle {shared.fmt_seconds(tool['middle_seconds'])}")
        if not tool["middle"]:
            add("")
            continue
        counts = tool["middle"]["counts"]
        add(f"  mutants: {counts['mutants']}, tested: {counts['tested']}, per tested mutant: {shared.fmt_seconds(tool['per_mutant'])}")
        add(
            f"  caught: {counts['caught']} (timed out: {counts['timed_out']}), survived: "
            f"{counts['survived']} (not reached by a test: {counts['not_reached']}), no verdict: {counts['other'] or 'none'}"
        )
        for reason in counts.get("skipped_reasons", []):
            add(f"    {reason['count']} x {reason['kind']}: {reason['reason']}")
        add(f"  mutants with another verdict in another run: {len(tool['differences'])}")
        for each in tool["differences"]:
            add(f"    {' '.join(map(str, each['mutant']))}: {' / '.join(each['verdicts'])}")
        add("")
    groups = result.get("groups")
    if not groups:
        return "\n".join(out) + "\n"
    add(f"Chaos took {result[f'time_of_chaos_to_{other}']:.2f} times as long as {title} (middle runs)")
    add("")
    add("Lines with a mutant that survived or that no test reached, from the middle runs.")
    add("A mutant counts for the line it starts on.")
    chaos, stryker = result["chaos"]["middle"]["mutants"], result[other]["middle"]["mutants"]
    for group, whose in ((only, f"Only {title} has"), ("both", "Both have"), ("only_chaos", "Only Chaos has")):
        add("")
        add(f"{whose} a survivor: {len(groups[group])} lines")
        for line in groups[group]:
            add(f"  line {line}")
            for m in (m for m in stryker if m["line"] == line):
                if group != "only_chaos" or m["verdict"] not in CAUGHT:
                    add(f"    {title} {mutant_line(m)}")
                if group == only and m["verdict"] not in CAUGHT:
                    missed, others = inside(m, chaos)
                    if others:
                        add(f"      on the other lines in it, Chaos has {others} mutants that did not survive")
                    for each in missed:
                        add(f"      on line {each['line']} in it, Chaos {mutant_line(each)}")
            for m in (m for m in chaos if m["line"] == line):
                if group == only or "caught" not in m["verdict"]:
                    add(f"    Chaos {mutant_line(m)}")
            alone = result.get("line_probes", {}).get(line)
            if alone and "error" in alone:
                add(f"    Chaos on this line alone: {alone['error']}")
            elif alone:
                said = ", ".join(f"{alone[k]} {k.replace('_', ' ')}" for k in ("killed", "timed_out", "survived", "not_reached", "skipped"))
                add(f"    Chaos on this line alone: {said}")
    out += result.get("notes", [])
    return "\n".join(out) + "\n"


def write_results(base, header, result, chaos_runs, stryker_runs, other="stryker"):
    text = render(header, result, chaos_runs, stryker_runs, other)
    with open(base + ".txt", "w") as f:
        f.write(text)
    with open(base + ".json", "w") as f:
        runs = {"chaos_runs": chaos_runs, f"{other}_runs": stryker_runs}
        slim = {**result, **{k: {a: b for a, b in result[k].items() if a != "middle"} for k in ("chaos", other)}}
        json.dump({"header": header, **slim, **runs}, f, indent=1)
        f.write("\n")
    return text


def workers_used(allowed, chaos_runs, other):
    """How many workers each tool had. Chaos uses fewer when more do not help, and then the times are
    not of equal numbers."""
    reports = [run["report"] for run in chaos_runs if run.get("report")]
    if not reports:
        return "not known"
    used = [report["workers"] for report in reports]
    text = f"Chaos {', '.join(map(str, used))} (each run), {other.capitalize()} {allowed}"
    if all(count == allowed for count in used):
        return text
    reasons = {report.get("fewer_workers_reason") for report in reports if report["workers"] < allowed}
    why = "; ".join(sorted(filter(None, reasons))) or "no reason given"
    return f"{text}. THE NUMBERS ARE NOT EQUAL, so the times do not compare the same thing. Chaos says: {why}"


def argument_parser(about, with_tests=True):
    """What this script, compare_php.py and compare_rust.py all take."""
    parser = argparse.ArgumentParser(description=about.split("\n\n")[0])
    parser.add_argument("project", help="the project folder, never written to")
    parser.add_argument("file", help="the audited file, relative to the project folder")
    if with_tests:
        parser.add_argument("--tests", nargs="+", required=True, help="test files, relative to the project folder")
    parser.add_argument("--keep-every", type=int, default=1, metavar="N", help="keep test functions 1, N+1, 2N+1 and so on in each test file, in the copies only (default 1, all)")
    parser.add_argument("--runs", type=int, default=3, help="runs per tool (default 3)")
    parser.add_argument("--workers", type=int, default=2, help="workers that each tool may use (default 2)")
    parser.add_argument("--chaos", required=True, help="the Chaos binary (a release build)")
    parser.add_argument("--out", required=True, help="folder for the results")
    parser.add_argument("--tmp-base", default="/tmp", help="where the short temporary folder goes (default /tmp)")
    return parser


def checked(parser, args):
    """The arguments with full paths, or an end with what is wrong."""
    for name in ("runs", "keep_every", "workers"):
        if getattr(args, name) < 1:
            parser.error(f"--{name.replace('_', '-')} must be 1 or more")
    args.names = [os.path.abspath(args.project), os.path.realpath(args.project)]
    args.project = os.path.realpath(args.project)
    args.chaos = os.path.abspath(args.chaos)
    args.out = os.path.abspath(args.out)
    args.file = os.path.normpath(args.file)
    args.tests = list(dict.fromkeys(os.path.normpath(test) for test in args.tests))
    for each in [args.file, *args.tests]:
        if os.path.isabs(each) or each.startswith(".."):
            parser.error(f"{each} is not relative to the project folder")
        if not os.path.isfile(os.path.join(args.project, each)):
            parser.error(f"{each} is no file in {args.project}")
    if len(os.path.realpath(args.tmp_base)) > shared.MAX_TMP_BASE:
        parser.error(f"--tmp-base is longer than {shared.MAX_TMP_BASE} characters, Chaos's socket path would be too long")
    return args


def parse_args(argv):
    parser = argument_parser(__doc__)
    parser.add_argument("--runner", choices=list(RUNNERS), help="the test runner (default: the one that is installed)")
    parser.add_argument("--runner-config", "--vitest-config", help="the config file of the test runner, relative to the package of the file")
    args = checked(parser, parser.parse_args(argv))
    args.config = None
    if args.runner_config:
        # Relative to the folder of the package, as the runner itself reads it there.
        package = package_folder(args.project, args.file)
        config = os.path.normpath(os.path.join(package, args.runner_config))
        if os.path.isabs(args.runner_config) or config.split("/")[0] == "..":
            parser.error(f"{args.runner_config} is not relative to the package and inside of the project")
        if not os.path.isfile(os.path.join(args.project, config)):
            parser.error(f"{config} is no file in {args.project}")
        args.runner_config = os.path.relpath(config, package or ".")
        args.config = config
    return args


def main(argv=None):
    return in_copies(parse_args(sys.argv[1:] if argv is None else argv), run_all)


def in_copies(args, run_all):
    if not os.access(args.chaos, os.X_OK):
        raise SetupError(f"{args.chaos} is not a program")
    # SIGTERM ends the comparison the same way Ctrl-C does, so the copies are deleted.
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    with shared.working_folder(args) as work:
        args.use_git = shared.is_git_project(args.project)
        return run_all(args, work)


def run_all(args, work):
    selection = thin(args, args.project, write=False) if args.keep_every > 1 else {}
    copies = Copies(args, work)
    header = {
        "file": args.file,
        "tests": " ".join(args.tests),
        "runs per tool": args.runs,
        "workers each tool may use": args.workers,
        "chaos": shared.tool_version(args, shlex.quote(args.chaos)),
        "stryker": STRYKER,
        copies.runner: copies.version,
        "both tools get": copies.script.text(copies.runner)
        + (f" with the config {copies.script.config}" if copies.script.config else ""),
        "not given to either": " ".join(copies.script.dropped) or "(nothing)",
        "test files taken from the copy of Stryker": copies.removed,
        "variables the tools do not get": " ".join(shared.tool_env(args.names, work)[1]) or "(none)",
        "copy": "git ls-files and the installed packages" if args.use_git else "whole folder without caches",
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
        **shared.selection_header(args.keep_every, selection),
    }
    return take_turns(args, copies, header, {"chaos": run_chaos, "stryker": run_stryker})


def take_turns(args, copies, header, tools, add_to=lambda result: None):
    """Runs both tools as often as asked and writes the results. `tools` has how to run each, first
    Chaos, and `add_to` adds to a result what only one of the comparisons has."""
    _, other = tools

    def results():
        result = compare(*runs.values(), other)
        header["workers used"] = workers_used(args.workers, runs["chaos"], other)
        add_to(result)
        return result

    keep = f"-keep{args.keep_every}" if args.keep_every > 1 else ""
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    base = os.path.join(args.out, f"compare-{os.path.basename(args.file)}{keep}-{stamp}")
    runs = {"chaos": [], other: []}
    try:
        for number in range(1, args.runs + 1):
            for name, run in tools.items():
                print(f"run {number} of {args.runs}: {name}", file=sys.stderr, flush=True)
                runs[name].append(watched(lambda run=run: run(args, copies), name.capitalize()))
    except BaseException as error:
        result = results()
        result.update(counts=False, incomplete=type(error).__name__)
        shared.note_change(args, result)
        write_results(base, header, result, *runs.values(), other)
        raise
    result = results()
    shared.note_change(args, result)
    # The result is on disk before the extra runs start, so a failing one cannot cost it.
    write_results(base, header, result, *runs.values(), other)
    result["line_probes"] = {
        line: shared.guarded_probe(lambda line=line: probe(args, copies, line))
        for line in result.get("groups", {}).get(f"only_{other}", [])
    }
    shared.note_change(args, result)
    sys.stdout.write(write_results(base, header, result, *runs.values(), other))
    print(f"written: {base}.txt and {base}.json", file=sys.stderr)
    return 0 if result["counts"] else 2


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SetupError as error:
        print(f"compare_typescript: {error}", file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        print("compare_typescript: interrupted, the copies are removed", file=sys.stderr)
        sys.exit(130)
