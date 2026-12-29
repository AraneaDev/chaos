#!/usr/bin/env python3
"""Compare Chaos with Infection 0.35.8 on one PHP file that PHPUnit tests: does Chaos find every
weak spot that Infection finds, and how long does each take?

    python3 bench/compare_php.py PROJECT FILE --tests TEST [TEST ...] \\
        --chaos CHAOS --out FOLDER [--keep-every N] [--runs 3] [--workers 2] [--timeout 10]

FILE and the tests are relative to PROJECT, which needs Infection and PHPUnit in its `vendor`
folder, and PHP needs pcov or Xdebug, with which Infection sees what the tests reach. Nothing is
installed. The project is never written to: each tool works on its own copy in a short temporary
folder, with the packages, and the copies are removed afterwards, also on Ctrl-C and on errors.
A project with a link to a place outside of it is refused, because the tools could write there
through it. When a file of the project has changed all the same, the result does not count and
says which one.

One audit at a time, the tools take turns, and the middle run by total time counts. Both get the
same highest number of workers and the same test files: in both copies the PHPUnit config names those
instead of its own suites, and keeps all its other settings. Infection gets a config of this
script with its default mutators, so what the project's own config leaves out counts, and it also
makes the mutants that no test reaches, as Chaos does. With
`--keep-every N` the 1st test method of each test file stays and every N after that, in both
copies, so there are weak spots to find.

`--timeout` is the time that Infection gives the tests of one mutant, in seconds. It skips a
mutant whose tests take longer than that without it, and then the result does not count.

At the end the survivors of Infection are counted for each of its mutators, with how many are on
a line where Chaos has one too. A line where only the visibility of a method survived is no miss:
Chaos skips and counts those on purpose.

What `@infection-ignore-all` in the source keeps from Infection is changed all the same, and how
many mutants count as caught because PHP itself stopped is told.

The exit code is 0 when the result counts, 2 when it does not and 1 when nothing could run. That
some mutants of Chaos are not measured is told with the reasons, and the result still counts.
"""

import collections
import datetime
import json
import os
import re
import shlex
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import compare_python as shared  # noqa: E402
import compare_typescript as other  # noqa: E402
import infection_gaps  # noqa: E402

SetupError = shared.SetupError
HERE = os.path.dirname(os.path.abspath(__file__))
# In the order in which PHPUnit looks for them.
PHPUNIT_CONFIGS = ("phpunit.xml", "phpunit.dist.xml", "phpunit.xml.dist")
CONFIG = "infection.compare.json"
# The lists in the report of Infection, with the names that compare_typescript.py knows. What
# stops PHP with an error is caught, as Infection itself counts it.
VERDICTS = {
    "killed": "Killed",
    "killedByStaticAnalysis": "Killed",
    "errored": "Killed",
    "timeouted": "Timeout",
    "escaped": "Survived",
    "uncovered": "NoCoverage",
    "syntaxErrors": "SyntaxError",
    "ignored": "Ignored",
}
# These change a part of what starts further up, where Chaos names the line of the part itself.
PARTS = ("MatchArmRemoval", "SharedCaseRemoval", "CatchBlockRemoval", "UnwrapFinally", "DoWhile")
# A comment with this keeps Infection from a class, a method or a statement.
IGNORE = "@infection-ignore-all"
VISIBILITY = ("PublicVisibility", "ProtectedVisibility")


# --- Reading results. Tested in bench/test_compare_php.py. ----------------------------------


def infection_config(file, report, timeout):
    """The whole configuration of Infection. The one of the project is not read."""
    return {
        "source": {"directories": [os.path.dirname(file) or "."]},
        "timeout": timeout,
        "mutators": {"@default": True},
        "logs": {"json": report},
        "tmpDir": os.path.join(os.path.dirname(report), "i"),
        "testFramework": "phpunit",
    }


def only_tests(config, tests):
    """The PHPUnit config with one suite of these files in the place of all its own."""
    files = "".join(f"<file>{each.replace('&', '&amp;').replace('<', '&lt;')}</file>" for each in tests)
    suite = f'<testsuites><testsuite name="compare">{files}</testsuite></testsuites>'
    comment, own = r"<!--.*?-->", r"<testsuites\s*/>|<testsuites\b.*?</testsuites\s*>"
    found = 0

    def replaced(match):
        nonlocal found
        if match.group().startswith("<!--"):
            return match.group()
        found += 1
        return suite if found == 1 else ""

    text = re.sub(f"{comment}|{own}", replaced, config, flags=re.S)
    if not found:
        text, found = re.subn(r"</phpunit\s*>", lambda end: suite + end.group(), text, count=1)
    if not found:
        raise SetupError("the PHPUnit config has no <phpunit> with something in it")
    # The names of suites that are gone.
    return re.sub(r'\sdefaultTestSuite\s*=\s*("[^"]*"|\'[^\']*\')', "", text)


def diff_sides(diff):
    """What a diff takes away and what it puts there, each on one line."""
    lines = [line for line in diff.splitlines() if not line.startswith(("---", "+++", "@@"))]
    return tuple(
        " ".join(word for line in lines if line.startswith(sign) for word in line[1:].split()) for sign in "-+"
    )


def changed_lines(before, after):
    """The first and the last line of a source that a change is on, or None. Empty lines do not
    count: Infection writes a `match` that lost an arm without those that were in it."""
    numbered = [(at, line) for at, line in enumerate(before.splitlines(), 1) if line.strip()]
    before = [line for _, line in numbered]
    after = [line for line in after.splitlines() if line.strip()]
    same = 0
    while same < min(len(before), len(after)) and before[same] == after[same]:
        same += 1
    if same == len(before) == len(after):
        return None
    end = 0
    while end < min(len(before), len(after)) - same and before[-1 - end] == after[-1 - end]:
        end += 1
    first = min(same + 1, len(before))
    return numbered[first - 1][0], numbered[max(first, len(before) - end) - 1][0]


def line_of_the_test(source, line):
    """Where the test of a loop starts, when its `while (` stands alone on `line`."""
    lines = source.splitlines()
    while line < len(lines) and re.search(r"(^|\bwhile\s*\(?|^\()$", lines[line - 1].strip(), re.I):
        line += 1
    return line


def without_brackets(code):
    """Code with nothing in its texts and brackets."""
    code = re.sub(r"""'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*\"""", "''", code)
    count = 1
    while count:
        code, count = re.subn(r"\([^()]*\)|\[[^\[\]]*\]|\{[^{}]*\}", "_", code)
    return code


JOIN = r"&&|\|\||\b(?:and|or)\b"


def ends_a_statement(lines):
    """Whether a new statement can start after these lines. The `:` of a `? :` ends none."""
    if not lines or lines[-1].endswith((";", "{", "}", "*/", "<?php")):
        return True
    if re.fullmatch(r"(case|if|elseif|while|for|foreach|switch)\b[^?]*:|(default|else)\s*:", lines[-1], re.I):
        return True
    return re.fullmatch(r"\w+\s*:", lines[-1]) is not None and ends_a_statement(lines[:-1])


def last_sides_turned(row):
    """A row with a `!` in front of its last side, in each way to write it. When that side is a row
    in brackets, also with one in front of its last side."""
    found = []
    for join in re.finditer(JOIN, row, re.I):
        head, last = row[: join.end()], row[join.end() :].strip()
        if "(" in without_brackets(head) or re.search(JOIN, without_brackets(last), re.I):
            continue
        found += [f"{head} !{last}", f"{head} !({last})"]
        if last.startswith("(") and without_brackets(last) == "_":
            found += [f"{head} ({inner})" for inner in last_sides_turned(last[1:-1])]
    return found


def only_turns_the_outcome(source, line, original, replacement):
    """Whether a change puts a `!` in front of a row of `&&` or `||` that is a statement, or in
    front of its last side. Nothing uses the outcome, so the program stays the same."""
    if not ends_a_statement([each.strip() for each in source.splitlines()[: line - 1] if each.strip()]):
        return False
    row, code = re.fullmatch(r"(.*);", original), without_brackets(original)
    joins = list(re.finditer(JOIN, code, re.I))
    if not row or not joins or re.search(r"[;{}?]", code[:-1]):
        return False
    # What a `return` or an assignment does with it is a use. One that is in the last side itself
    # does not see the change.
    before = code[: joins[-1].start()]
    used = r"(?<![$\w>:])(return|echo|print|yield|throw|exit|die|fn|static|include|require|include_once|require_once)\b"
    if re.search(used, before, re.I) or re.search(r"(?<![=!<>])=(?![=>])", before):
        return False
    return replacement == f"!({row[1]});" or replacement[:-1] in last_sides_turned(row[1])


def infection_mutants(report):
    """Every mutant of the JSON report of Infection."""
    found = []
    for name, verdict in VERDICTS.items():
        for each in report.get(name, []):
            original, replacement = diff_sides(each["diff"])
            of = each["mutator"]
            line = end_line = of["originalStartLine"]
            if of["mutatorName"] in PARTS:
                lines = changed_lines(of["originalSourceCode"], of["mutatedSourceCode"])
                line, end_line = lines or (line, end_line)
            if of["mutatorName"] == "DoWhile":
                line = line_of_the_test(of["originalSourceCode"], line)
                end_line = max(line, end_line)
            found.append(
                {
                    "line": line,
                    "column": 0,
                    "end_line": end_line,
                    "mutator": of["mutatorName"],
                    "original": original,
                    "replacement": replacement,
                    "verdict": verdict,
                    "same": of["mutatorName"].endswith("Negation")
                    and only_turns_the_outcome(of["originalSourceCode"], line, original, replacement),
                }
            )
    return sorted(found, key=lambda m: (m["line"], m["mutator"], m["replacement"]))


def infection_problems(report, mutants):
    """Everything that makes a run of Infection not count."""
    found = []
    stats = report["stats"]
    if stats["skippedCount"]:
        found.append(f"Infection skipped {stats['skippedCount']} mutants: their tests take longer than its --timeout")
    if len(mutants) + stats["skippedCount"] != stats["totalMutantsCount"]:
        found.append(f"Infection counts {stats['totalMutantsCount']} mutants and reports {len(mutants)}")
    if not mutants:
        found.append("Infection made no mutants")
    elif not any(m["verdict"] in other.CAUGHT for m in mutants):
        found.append("Infection caught nothing: the tests may not load the changed copy")
    return found


def chaos_problems(report, test_files, workers):
    """As for TypeScript, but what is not measured is only told."""
    measured = {**report, "not_scored": {**report["not_scored"], "not_measured": 0}}
    return other.chaos_problems(measured, test_files, workers)


def by_mutator(infection, chaos):
    """For each mutator of Infection its survivors, how many are on a line where Chaos has one
    too, and the lines of the others."""
    there = {m["line"] for m in chaos if m["verdict"] in ("survived", "not reached")}
    found = collections.defaultdict(lambda: {"survived": 0, "also": 0, "lines": []})
    for m in infection:
        if m["verdict"] not in ("Survived", "NoCoverage"):
            continue
        counts = found[m["mutator"]]
        counts["survived"] += 1
        if m["line"] in there:
            counts["also"] += 1
        elif m["line"] not in counts["lines"]:
            counts["lines"].append(m["line"])
    return dict(sorted(found.items()))


def missed_lines(infection, groups):
    """The lines where only Infection has a survivor, without those that only have a visibility or
    a change that leaves the program the same."""
    kinds = collections.defaultdict(set)
    for m in infection:
        if m["verdict"] in ("Survived", "NoCoverage") and not m.get("same"):
            kinds[m["line"]].add(m["mutator"])
    return [line for line in groups["only_infection"] if kinds[line] - set(VISIBILITY)]


def add_mutators(result):
    """Adds the counts for each mutator, also as text."""
    if "groups" not in result:
        return
    infection, chaos = (result[name]["middle"]["mutants"] for name in ("infection", "chaos"))
    result["by_mutator"] = by_mutator(infection, chaos)
    result["missed_lines"] = missed_lines(infection, result["groups"])
    notes = ["", "Survivors of Infection by mutator, and how many are on a line where Chaos has one too"]
    for name, counts in result["by_mutator"].items():
        lines = f", not on {', '.join(map(str, counts['lines']))}" if counts["lines"] else ""
        notes.append(f"  {name}: {counts['survived']}, {counts['also']} too{lines}")
    missed = ", ".join(map(str, result["missed_lines"])) or "none"
    errors = result["infection"]["middle"].get("errored")
    if errors:
        notes += ["", f"Infection counts {errors} mutants as caught because PHP stopped with an error, or was stopped"]
    result["notes"] = [*notes, "", f"Lines that Chaos misses, without those of a visibility or an unused outcome alone: {missed}"]


# --- The copies -----------------------------------------------------------------------------


def thin(args, dest, write):
    """Leaves tests out of the files in `dest`, and says per file which stay and which go."""
    selection = {}
    env, _ = shared.tool_env(args.names, HERE)
    for test in args.tests:
        path = os.path.join(dest, test)
        with open(path, encoding="utf-8", newline="") as opened:
            source = opened.read()
        command = ["php", os.path.join(HERE, "thin_tests.php"), os.path.join(args.project, "vendor")]
        question = json.dumps({"source": source, "keepEvery": args.keep_every})
        done = subprocess.run(command, input=question.encode(), capture_output=True, env=env, cwd=HERE)
        if done.returncode != 0:
            raise SetupError(f"{test}: {(done.stderr or done.stdout).decode().strip()[-300:]}")
        answer = json.loads(done.stdout)
        kept, left = answer["kept"], answer["leftOut"]
        if not kept:
            raise SetupError(f"{test} has no test method")
        selection[test] = {"total": len(kept) + len(left), "kept": kept, "left_out": left}
        if write and left:
            shared.write_file(dest, path, answer["source"])
    return selection


def new_copy(args, work, name):
    """A copy with its packages, and with a PHPUnit config that names the given tests."""
    dest = os.path.join(work, name)
    shared.copy_project(args.project, dest, args.use_git)
    vendor = os.path.join(dest, "vendor")
    if not os.path.isdir(vendor):
        # Not tracked in git.
        shutil.copytree(os.path.join(args.project, "vendor"), vendor, symlinks=True)
    shared.refuse_links(dest)
    for needed in [args.file, *args.tests]:
        if not os.path.isfile(os.path.join(dest, needed)):
            raise SetupError(f"`{needed}` is no file in the copy of the project (is it tracked in git?)")
    config = next((each for each in PHPUNIT_CONFIGS if os.path.isfile(os.path.join(dest, each))), None)
    if config is None:
        raise SetupError(f"the project has none of {', '.join(PHPUNIT_CONFIGS)}")
    with open(os.path.join(dest, config), encoding="utf-8", newline="") as opened:
        text = opened.read()
    shared.write_file(dest, os.path.join(dest, config), only_tests(text, args.tests))
    if args.keep_every > 1:
        thin(args, dest, write=True)
    return dest


class Copies:
    """The copy of each tool. They are made once, since neither tool changes what it copies."""

    def __init__(self, args, work):
        self.args = args
        self.work = work
        self.file = args.file
        self.tests = args.tests
        self.chaos = new_copy(args, work, "k")
        other.configure_chaos(self)
        self.infection = new_copy(args, work, "r")
        self.report = os.path.join(work, "infection.json")
        self.heed_all(os.path.join(self.infection, args.file))
        config = infection_config(args.file, self.report, args.timeout)
        shared.write_file(work, os.path.join(self.infection, CONFIG), json.dumps(config, indent=1))

    def heed_all(self, path):
        """Lets Infection change what a comment in the source keeps from it."""
        with open(path, encoding="utf-8", newline="") as opened:
            source = opened.read()
        if IGNORE in source:
            shared.write_file(self.infection, path, source.replace(IGNORE, IGNORE.replace("-", "_")))


# --- One run of each tool -------------------------------------------------------------------


def run_chaos(args, copies):
    return other.run_chaos(args, copies, chaos_problems)


def infection_command(args):
    return [
        "php", os.path.join("vendor", "infection", "infection", "bin", "infection"), "run",
        f"--configuration={CONFIG}", f"--filter={args.file}", f"--threads={args.workers}",
        "--with-uncovered", "--no-interaction", "--no-progress", "--no-ansi", "--show-mutations=0",
    ]  # fmt: skip


def run_infection(args, copies):
    # What it keeps from an earlier run, such as the order of the tests, is gone too.
    for left in (copies.report, os.path.join(copies.work, "i")):
        if os.path.lexists(left):
            shared.remove(left) if os.path.isdir(left) else os.remove(left)
    env, _ = shared.tool_env(args.names, copies.infection)
    code, out, err, seconds = shared.run_process(infection_command(args), copies.infection, env)
    run = {"seconds": seconds, "problems": []}
    if code != 0 or not os.path.exists(copies.report):
        said = (out + err).strip()[-1500:]
        run["problems"].append(other.exit_problem("Infection", code, said) or f"Infection wrote no report: {said}")
        return run
    with open(copies.report) as opened:
        report = json.load(opened)
    run["mutants"] = infection_mutants(report)
    run["errored"] = len(report.get("errored", []))
    run["counts"] = other.stryker_counts(run["mutants"])
    run["problems"] += infection_problems(report, run["mutants"])
    return run


# --- The comparison -------------------------------------------------------------------------


def coverage_driver():
    """What Infection can see the reached lines with, or None."""
    done = subprocess.run(["php", "-m"], capture_output=True, text=True)
    modules = done.stdout.lower().split()
    return next((name for name in ("pcov", "xdebug") if name in modules), None)


def parse_args(argv):
    parser = other.argument_parser(__doc__)
    parser.add_argument("--timeout", type=float, default=10, help="seconds that Infection gives the tests of one mutant (default 10, as Infection)")
    return other.checked(parser, parser.parse_args(argv))


def run_all(args, work):
    vendor = os.path.join(args.project, "vendor")
    version = infection_gaps.vendor_version(vendor)
    if version != infection_gaps.INFECTION:
        raise SetupError(f"the project needs Infection {infection_gaps.INFECTION} in `vendor`, there is {version or 'none'}")
    driver = coverage_driver()
    if driver is None:
        raise SetupError("PHP has neither pcov nor Xdebug, without which Infection does not see what the tests reach")
    selection = thin(args, args.project, write=False) if args.keep_every > 1 else {}
    copies = Copies(args, work)
    header = {
        "file": args.file,
        "tests": " ".join(args.tests),
        "runs per tool": args.runs,
        "workers each tool may use": args.workers,
        "chaos": shared.tool_version(args, shlex.quote(args.chaos)),
        "infection": f"{version} with {driver}, {args.timeout:g} seconds for a mutant",
        "phpunit": infection_gaps.vendor_version(vendor, "phpunit/phpunit") or "unknown",
        "variables the tools do not get": " ".join(shared.tool_env(args.names, work)[1]) or "(none)",
        "copy": "git ls-files and vendor" if args.use_git else "whole folder without caches",
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
        **shared.selection_header(args.keep_every, selection),
    }
    return other.take_turns(args, copies, header, {"chaos": run_chaos, "infection": run_infection}, add_mutators)


def main(argv=None):
    return other.in_copies(parse_args(sys.argv[1:] if argv is None else argv), run_all)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SetupError as error:
        print(f"compare_php: {error}", file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        print("compare_php: interrupted, the copies are removed", file=sys.stderr)
        sys.exit(130)
