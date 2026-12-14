#!/usr/bin/env python3
"""Compare Chaos with cosmic-ray on one Python file: does Chaos find every weak spot that
cosmic-ray finds, and how much faster is it per tested mutant?

Standard library only. One audit at a time, tools alternate, and the middle run by total
time counts. The project given is never written to: each tool works on its own copy in a
short temporary folder, which is removed afterwards, also on Ctrl-C and on errors.

    python3 bench/compare_python.py PROJECT FILE --tests TEST [TEST ...] \\
        --python PYTHON --chaos CHAOS --cosmic-ray COMMAND --out FOLDER [--runs 3]
"""

import argparse
import datetime
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from collections import Counter

# Chaos keeps its socket path in its sandbox, which has to stay under 100 bytes.
MAX_TMP_BASE = 24
BASELINE_TIMEOUT = 1800
SURVIVOR_LIMIT = 1_000_000
NOT_COPIED_DIRS = {
    "__pycache__", ".git", ".hg", ".svn", ".pytest_cache", ".mypy_cache", ".ruff_cache",
    ".tox", ".nox", ".venv", "venv", "node_modules", ".eggs", ".hypothesis",
}  # fmt: skip

CHAOS_LACKS = (
    "Chaos's JSON has no list of the mutants it made per line, no caught mutants per line "
    "and no skipped places per line. It lists survivors only, and the mutants it counts as "
    "not reached (no test runs that code) are in a total without lines."
)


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
    return mutants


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
        "no_result": counts["missing"],
        "other_verdicts": {k: v for k, v in sorted(counts.items()) if k not in ("killed", "timed_out", "survived")},
    }  # fmt: skip


def chaos_counts(report):
    caught = report["killed"] + report["timed_out"]
    survived = report["survived"] + report["not_reached"]
    skipped = report["not_scored"]["total"]
    return {
        "mutants": report["mutants"],
        "tested": caught + survived,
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


def chaos_problems(report, expected_test_files):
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
    if report["workers"] != 1:
        found.append(f"Chaos used {report['workers']} workers, not 1")
    if report["strings"]:
        found.append("Chaos mutated strings")
    if report["survivors_hidden"]:
        found.append(f"{report['survivors_hidden']} survivors are hidden by a limit")
    if report["sandbox_left_behind"]:
        found.append(f"Chaos left a sandbox behind: {report['sandbox_left_behind']}")
    if len(report["survivors"]) != report["survived"]:
        found.append("the survivors listed are not as many as the survived count")
    return found


def cosmic_problems(mutants):
    found = []
    missing = sum(1 for m in mutants if m["verdict"] == "missing")
    if missing:
        found.append(f"{missing} cosmic-ray mutants have no result")
    if not mutants:
        found.append("cosmic-ray made no mutants")
    return found


def chaos_survivor_id(survivor):
    return (survivor["line"], survivor["mutator"], survivor["original"], survivor["replacement"])


def line_groups(cosmic_survivors, chaos_survivors):
    """Lines with a survivor in cosmic-ray only, in both, and in Chaos only."""
    cosmic_lines = {m["line"] for m in cosmic_survivors}
    chaos_lines = {s["line"] for s in chaos_survivors}
    return {
        "only_cosmic_ray": sorted(cosmic_lines - chaos_lines),
        "both": sorted(cosmic_lines & chaos_lines),
        "only_chaos": sorted(chaos_lines - cosmic_lines),
    }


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
# Copies and processes.
# ---------------------------------------------------------------------------------------


def is_git_project(project):
    done = subprocess.run(
        ["git", "-C", project, "rev-parse", "--is-inside-work-tree"],
        capture_output=True, text=True,
    )  # fmt: skip
    return done.returncode == 0 and done.stdout.strip() == "true"


def copy_project(project, dest, use_git):
    """A git project is copied from `git ls-files` (tracked files, current state), so no
    ignored files such as .env or databases come along. Another project is copied whole,
    without caches and virtual environments."""
    if use_git:
        listed = subprocess.run(
            ["git", "-C", project, "ls-files", "-z"], capture_output=True, check=True
        ).stdout
        os.makedirs(dest)
        for raw in filter(None, listed.split(b"\0")):
            rel = os.fsdecode(raw)
            src = os.path.join(project, rel)
            # A tracked file that was deleted, or a submodule folder, is not copied.
            if not os.path.lexists(src) or (os.path.isdir(src) and not os.path.islink(src)):
                continue
            target = os.path.join(dest, rel)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            shutil.copy2(src, target, follow_symlinks=False)
        # Chaos finds the project folder by `.git`. The copy has none of the history.
        os.makedirs(os.path.join(dest, ".git"), exist_ok=True)
    else:

        def ignore(folder, names):
            skip = {n for n in names if n in NOT_COPIED_DIRS or n.endswith((".pyc", ".pyo"))}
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
    return subprocess.run([python, "-I", "-c", code], capture_output=True).returncode == 0


# ---------------------------------------------------------------------------------------
# One run of each tool.
# ---------------------------------------------------------------------------------------


def new_copy(args, work, name, use_git):
    dest = os.path.join(work, name)
    copy_project(args.project, dest, use_git)
    for needed in [args.file, *args.tests]:
        if not os.path.exists(os.path.join(dest, needed)):
            raise SetupError(f"`{needed}` is not in the copy of the project (is it tracked in git?)")
    return dest


def run_chaos(args, work, use_git, tests_count_cache):
    dest = new_copy(args, work, "k", use_git)
    try:
        expected = expected_test_files(dest, args.tests)
        tests_count_cache["expected"] = expected
        # The user's own configuration is left alone: this one lives in the temporary
        # folder and reaches only the child process.
        config_home = os.path.join(work, "cfg")
        os.makedirs(os.path.join(config_home, "chaos"), exist_ok=True)
        with open(os.path.join(config_home, "chaos", "config.toml"), "w") as f:
            f.write(f"allowed_folders = {toml_list([os.path.realpath(dest)])}\n")
            f.write("allow_project_commands = true\n")
        with open(os.path.join(dest, "chaos.toml"), "w") as f:
            f.write(f"tests = {toml_list(args.tests)}\n")
            f.write("workers = 1\nstrings = false\ntime_limit = 86400\n")
            f.write(f"max_survivors = {SURVIVOR_LIMIT}\n")
            f.write(f"python = {toml_string(os.path.abspath(args.python))}\n")
        env = dict(os.environ)
        env["XDG_CONFIG_HOME"] = config_home
        env["XDG_CACHE_HOME"] = os.path.join(work, "c")
        env.pop("VIRTUAL_ENV", None)
        code, out, err, seconds = run_process([args.chaos, "audit", args.file, "--json"], dest, env)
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
        run["survivors"] = report["survivors"]
        run["problems"] += chaos_problems(report, expected)
        return run
    finally:
        shutil.rmtree(dest, ignore_errors=True)
        shutil.rmtree(os.path.join(work, "c"), ignore_errors=True)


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
        env = dict(os.environ)
        env.pop("VIRTUAL_ENV", None)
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
        shutil.rmtree(dest, ignore_errors=True)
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
        chaos_pm = per_mutant(chaos["middle_seconds"], cc["tested"])
        cosmic_pm = per_mutant(cosmic["middle_seconds"], rc["tested"])
        chaos["per_mutant"], cosmic["per_mutant"] = chaos_pm, cosmic_pm
        result["speed_ratio_middle"] = ratio(cosmic_pm, chaos_pm)
        # The same, without the mutants Chaos settles from coverage alone.
        run_only = cc["tested"] - cc["not_reached"]
        result["speed_ratio_middle_without_not_reached"] = ratio(
            cosmic_pm, per_mutant(chaos["middle_seconds"], run_only)
        )
        first_c, first_r = chaos_runs[0], cosmic_runs[0]
        if "counts" in first_c and "counts" in first_r:
            result["speed_ratio_first_run"] = ratio(
                per_mutant(first_r["seconds"], first_r["counts"]["tested"]),
                per_mutant(first_c["seconds"], first_c["counts"]["tested"]),
            )
        groups = line_groups(cosmic["middle"]["survivors"], chaos["middle"]["survivors"])
        result["groups"] = groups
    result["cosmic_ray_differences"] = cosmic_differences(
        [r["mutants"] for r in cosmic_runs if "mutants" in r]
    )
    result["chaos_differences"] = chaos_differences([r["survivors"] for r in chaos_runs if "survivors" in r])
    return result


def fmt_seconds(value):
    return "n/a" if value is None else f"{value:.2f}s"


def fmt_ratio(value):
    return "n/a" if value is None else f"{value:.1f}x"


def indent(text, prefix="      "):
    return "\n".join(prefix + line for line in str(text).splitlines())


def chaos_change(s):
    return f"- {s['original']}\n+ {s['replacement']}"


def render_text(header, result, chaos_runs, cosmic_runs):
    out = []
    add = out.append
    add("Comparison of Chaos and cosmic-ray")
    for key, value in header.items():
        add(f"  {key}: {value}")
    add("")
    if not result["counts"]:
        add("!" * 72)
        add("THIS RESULT DOES NOT COUNT. Problems:")
        for problem in result.get("setup_problems", []):
            add(f"  {problem}")
        for name, runs in (("chaos", chaos_runs), ("cosmic-ray", cosmic_runs)):
            for number, run in enumerate(runs, 1):
                for problem in run["problems"]:
                    add(f"  {name} run {number}: {problem}")
        add("!" * 72)
        add("")
    for name, tool, runs in (("Chaos", result["chaos"], chaos_runs), ("cosmic-ray", result["cosmic_ray"], cosmic_runs)):
        add(f"{name}")
        times = ", ".join(fmt_seconds(s) for s in tool["seconds_per_run"])
        add(f"  total time per run: {times}")
        add(f"  middle run: {fmt_seconds(tool['middle_seconds'])}  ({tool['valid_runs']} of {len(runs)} runs usable)")
        middle = tool["middle"]
        if middle:
            c = middle["counts"]
            add(f"  mutants: {c['mutants']}, tested: {c['tested']}, time per tested mutant: {fmt_seconds(tool.get('per_mutant'))}")
            add(f"  caught: {c['caught']} (of which timed out: {c['timed_out']}), survived: {c['survived']}, other: {c['other']}")
            if name == "Chaos":
                add(f"  survived includes {c['not_reached']} not reached (no lines in the JSON)")
                add(f"  places skipped: {c['skipped']} ({c['skipped_share'] * 100:.1f}% of {c['mutants']})")
                for reason in c["skipped_reasons"]:
                    add(f"    {reason['count']} x {reason['kind']}: {reason['reason']}")
            else:
                add(f"  mutants without a result: {c['no_result']}")
                if c["other_verdicts"]:
                    add(f"  other verdicts: {c['other_verdicts']}")
                phases = middle.get("phases")
                if phases:
                    add("  time split: " + ", ".join(f"{k} {fmt_seconds(v)}" for k, v in phases.items()))
                add(f"  timeout per mutant: {fmt_seconds(middle.get('timeout_per_mutant'))}")
            lines = sorted({s["line"] for s in middle["survivors"]})
            add(f"  lines with survivors ({len(lines)}): {', '.join(map(str, lines)) or 'none'}")
        add("")
    add("Speed (cosmic-ray time per tested mutant divided by Chaos)")
    add(f"  middle runs: {fmt_ratio(result.get('speed_ratio_middle'))}")
    add(f"  middle runs, not counting Chaos's not reached mutants as tested: {fmt_ratio(result.get('speed_ratio_middle_without_not_reached'))}")
    add(f"  first runs (cold): {fmt_ratio(result.get('speed_ratio_first_run'))}")
    add("")
    groups = result.get("groups")
    if groups:
        add("Lines with survivors, from the middle runs")
        add("  cosmic-ray mutants that span several lines are matched by the line they start on.")
        add(f"  {CHAOS_LACKS}")
        cosmic_mid = result["cosmic_ray"]["middle"]
        chaos_mid = result["chaos"]["middle"]
        not_reached = chaos_mid["counts"]["not_reached"]
        titles = (
            ("only_cosmic_ray", "Only cosmic-ray has a survivor"),
            ("both", "Both have a survivor"),
            ("only_chaos", "Only Chaos has a survivor"),
        )
        for group, title in titles:
            lines = groups[group]
            add("")
            add(f"{title}: {len(lines)} lines")
            for line in lines:
                add(f"  line {line}")
                for m in (m for m in cosmic_mid["survivors"] if m["line"] == line):
                    add(f"    cosmic-ray survivor: {m['operator']} ({m['key']}) in {m['function']}, ends on line {m['end_line']}")
                    add(indent(m["diff"], "      "))
                for s in (s for s in chaos_mid["survivors"] if s["line"] == line):
                    add(f"    Chaos survivor: {s['mutator']} in {s['function']}")
                    add(indent(chaos_change(s), "      "))
                if group == "only_cosmic_ray":
                    note = "    Chaos had no survivor on this line"
                    if not_reached:
                        note += f" (Chaos counts {not_reached} mutants as not reached, without lines: check whether this is one)"
                    add(note)
                if group == "only_chaos":
                    others = [m for m in cosmic_mid["mutants"] if m["line"] == line]
                    seen = ", ".join(f"{m['operator']} {m['verdict']}" for m in others) or "no mutant starts here"
                    add(f"    cosmic-ray mutants starting on this line: {seen}")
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
        return slim

    data = {k: v for k, v in result.items() if k not in ("chaos", "cosmic_ray")}
    data["header"] = header
    data["chaos"] = tool(result["chaos"], chaos_runs, "chaos")
    data["cosmic_ray"] = tool(result["cosmic_ray"], cosmic_runs, "cosmic_ray")
    data["notes"] = {
        "cosmic_ray_matching": "mutants that span several lines are matched by the line they start on",
        "chaos_json_lacks": CHAOS_LACKS,
    }
    return data


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("project", help="the project folder, never written to")
    parser.add_argument("file", help="the audited file, relative to the project folder")
    parser.add_argument("--tests", nargs="+", required=True, help="test files, relative to the project folder")
    parser.add_argument("--runs", type=int, default=3, help="runs per tool (default 3)")
    parser.add_argument("--chaos", required=True, help="the Chaos binary (a release build)")
    parser.add_argument("--python", required=True, help="the interpreter that has the project's packages")
    parser.add_argument("--cosmic-ray", default="cosmic-ray", help="the cosmic-ray command (default cosmic-ray)")
    parser.add_argument("--out", required=True, help="folder for the results")
    parser.add_argument("--tmp-base", default="/tmp", help="where the short temporary folder goes (default /tmp)")
    args = parser.parse_args(argv)
    if args.runs < 1:
        parser.error("--runs must be 1 or more")
    args.project = os.path.realpath(args.project)
    args.chaos = os.path.abspath(args.chaos)
    args.python = os.path.abspath(args.python)
    args.out = os.path.abspath(args.out)
    if not os.path.isdir(args.project):
        parser.error(f"{args.project} is not a folder")
    if os.path.isabs(args.file):
        args.file = os.path.relpath(os.path.realpath(args.file), args.project)
    if args.file.startswith("..") or any(
        os.path.isabs(t) or ".." in t.split("/") for t in args.tests
    ):
        parser.error("the file and the tests must be inside the project folder")
    if len(os.path.realpath(args.tmp_base)) > MAX_TMP_BASE:
        parser.error(f"--tmp-base is longer than {MAX_TMP_BASE} characters, Chaos's socket path would be too long")
    return args


def tool_version(command):
    try:
        done = subprocess.run([*shlex.split(command), "--version"], capture_output=True, text=True, timeout=60)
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
    use_git = is_git_project(args.project)
    randomly = has_plugin(args.python, "pytest-randomly")
    cosmic_version = tool_version(args.cosmic_ray)
    header = {
        "file": args.file,
        "tests": " ".join(args.tests),
        "runs per tool": args.runs,
        "copy": "git ls-files" if use_git else "whole folder without caches and virtual environments",
        "pytest-randomly": "installed, seed 1 for both" if randomly else "not installed",
        "chaos": tool_version(args.chaos),
        "cosmic-ray": cosmic_version,
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
    }  # fmt: skip
    problems = []
    if "8.9.0" not in cosmic_version:
        problems.append(f"cosmic-ray is `{cosmic_version}`, 8.9.0 was meant")
    os.makedirs(args.out, exist_ok=True)
    work = tempfile.mkdtemp(prefix="cmp", dir=os.path.realpath(args.tmp_base))
    chaos_runs, cosmic_runs, cache = [], [], {}
    try:
        for number in range(1, args.runs + 1):
            print(f"run {number} of {args.runs}: Chaos", file=sys.stderr, flush=True)
            chaos_runs.append(run_chaos(args, work, use_git, cache))
            print(f"run {number} of {args.runs}: cosmic-ray", file=sys.stderr, flush=True)
            cosmic_runs.append(run_cosmic(args, work, use_git, randomly))
    finally:
        shutil.rmtree(work, ignore_errors=True)
    result = compare(chaos_runs, cosmic_runs)
    if problems:
        result["counts"] = False
        result["setup_problems"] = problems
    text = render_text(header, result, chaos_runs, cosmic_runs)
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    base = os.path.join(args.out, f"compare-{os.path.basename(args.file)[:-3]}-{stamp}")
    with open(base + ".txt", "w") as f:
        f.write(text)
    with open(base + ".json", "w") as f:
        json.dump(json_ready(result, header, chaos_runs, cosmic_runs), f, indent=1)
        f.write("\n")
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
