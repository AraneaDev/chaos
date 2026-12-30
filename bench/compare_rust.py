#!/usr/bin/env python3
"""Compare Chaos with cargo-mutants 27.1.0 on one Rust file: does Chaos find every weak spot that
cargo-mutants finds, and how long does each take?

    python3 bench/compare_rust.py PROJECT FILE --chaos CHAOS --out FOLDER \\
        [--keep-every N] [--runs 3] [--workers 2] [--memory 1500] [--cargo-mutants PROGRAM]

FILE is relative to PROJECT, the folder of the package or of its workspace. Both tools run all tests
of the package of the file, and may use the same number of
workers. Chaos uses fewer when more do not help, and the result says how many.

Everything that builds or runs code of the project does so in `bwrap`, and without a `bwrap` that
works this script refuses to start. In there are only the programs of the system, what rustup and
cargo have, and a few variables. There is no network, no other process, and no socket of the user.
Only a short temporary folder can be written to: it has the copy of each tool, the HOME, the folder for temporary files and
what cargo builds, and it is removed afterwards, also on Ctrl-C and on errors. So the project is
never written to. When a file of it has changed all the same, the result does not count and says
which one. Nothing is fetched: run `cargo fetch` in the project first.

cargo-mutants gets no settings of the project. It has no memory limit for the tests, and a change
that makes a loop endless can take all there is. So its test programs start through
`CARGO_TARGET_<HOST>_RUNNER` with a limit of `--memory` megabytes of address space each. Chaos has a
limit of its own. When a test cannot do with it, the first run fails and the result does not count.

One tool at a time, they take turns, and the middle run by total time counts. With `--keep-every N`
the 1st test of each file of the package stays and every N after that, in both copies, so there are
weak spots to find. The others get an `#[ignore]` on the line where they are. Doc tests all stay.

At the end each change of cargo-mutants is put next to the same change of Chaos, as
cargo_mutants_gaps.py finds it, and what they do not agree on is listed. A change of cargo-mutants
counts for the line on which Chaos names the same one.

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

import cargo_mutants_gaps as gaps  # noqa: E402
import compare_php  # noqa: E402
import compare_python as shared  # noqa: E402
import compare_typescript as other  # noqa: E402
import rust_reader  # noqa: E402

SetupError = shared.SetupError
NAME = "cargo-mutants"
VERDICTS = {
    "CaughtMutant": "Killed",
    "Timeout": "Timeout",
    "MissedMutant": "Survived",
    "Unviable": "CompileError",
}
# Every mutant was tested, and all were caught, some were missed, or some took too long.
FINISHED = (0, 2, 3)
# All that can be seen of the disk in the sandbox, next to what rustup and cargo have. The last one
# is for how much memory there is.
VISIBLE = ("/usr", "/etc", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/sys/fs/cgroup")
# The variables of the user that both tools get, and those that the sandbox sets.
GIVEN = (
    "PATH", "LANG", "LC_ALL", "TZ", "USER", "LOGNAME", "CARGO_BUILD_JOBS", "CARGO_INCREMENTAL", "CARGO_PROFILE_DEV_DEBUG",
)  # fmt: skip
OWN = ("HOME", "TMPDIR", "CARGO_HOME", "RUSTUP_HOME", "CARGO_NET_OFFLINE", "XDG_CONFIG_HOME", "XDG_CACHE_HOME")
# What the report of Chaos can call its number of tests. It does not have one yet.
TEST_COUNTS = ("tests_used", "tests_run", "tests")


# --- Reading results. Tested in bench/test_compare_rust.py. ---------------------------------


def cargo_mutants_mutants(report, source, listing):
    """Every mutant of `outcomes.json`, with the index of the same one in the list of Chaos, or of the one that covers it."""
    file, found = gaps.File(source, listing), []
    index_of = {id(change): index for index, change in enumerate(listing["mutants"])}
    for each in report["outcomes"]:
        if each["scenario"] == "Baseline":
            continue
        theirs = each["scenario"]["Mutant"]
        start, end, new = gaps.edit_of(source, theirs)
        edit = start, end, new.encode().decode("latin-1")
        same, change = file.match(theirs, edit, listing["mutants"]) or (None, None)
        cover = None if change else file.cover(theirs, edit)
        gap, first = file.gap(theirs, edit), theirs["span"]["start"]
        # The body of a function starts at its `{`.
        line = change["line"] if change else file.line_of(file.body_of(edit)) if theirs["genre"] == "FnValue" else first["line"]
        found.append(
            {
                "line": line,
                "column": first["column"],
                "end_line": max(line, theirs["span"]["end"]["line"]),
                "place": f"{first['line']}:{first['column']}",
                "mutator": theirs["genre"],
                "original": gap["original"],
                "replacement": gap["replacement"],
                "verdict": VERDICTS.get(each["summary"], each["summary"]),
                "seconds": sum(phase["duration"] for phase in each["phase_results"]),
                "same_as": index_of[id(change)] if change else None,
                "covered_by": index_of[id(cover)] if cover else None,
                "how": same or "the same" if change else file.reason(theirs, edit) or "missing",
            }
        )
    return sorted(found, key=lambda m: (m["line"], m["column"], m["mutator"], m["replacement"]))


def cargo_mutants_problems(report, mutants, listed):
    """Everything that makes a run of cargo-mutants not count. `listed` is every mutant it was going
    to test, from `mutants.json`. The total in the report only counts what it has tested so far."""
    found = []
    if not report.get("end_time"):
        found.append("cargo-mutants did not come to its end")
    first = [each["summary"] for each in report["outcomes"] if each["scenario"] == "Baseline"]
    if first != ["Success"]:
        found.append("cargo-mutants has no good run of the tests without any change")
    if len(mutants) != len(listed):
        found.append(f"cargo-mutants has {len(mutants)} of the {len(listed)} mutants in its list")
    if not mutants:
        found.append("cargo-mutants made no mutants")
    elif not any(m["verdict"] in other.CAUGHT for m in mutants):
        found.append("cargo-mutants caught nothing")
    unknown = {m["verdict"] for m in mutants} - set(VERDICTS.values())
    if unknown:
        found.append(f"cargo-mutants has mutants that are {', '.join(sorted(unknown))}")
    return found


def chaos_problems(report, _test_files, workers):
    """As for PHP. All tests are used, so how many test files that are is for Chaos to say."""
    return compare_php.chaos_problems(report, report["test_files_used"] or "some", workers)


def times(report, seconds):
    """What cargo-mutants needed for what. All the changes together, with its own copies."""
    first = [each for each in report["outcomes"] if each["scenario"] == "Baseline"]
    phases = {phase["phase"]: phase["duration"] for each in first for phase in each["phase_results"]}
    building, testing = phases.get("Build", 0.0), phases.get("Test", 0.0)
    return {"building": building, "first run": testing, "changes": seconds - building - testing, "total": seconds}


def tests_in(log):
    """How many tests ran, from what each test program says at its end."""
    found = re.findall(r"^test result: .*? (\d+) passed; .*? (\d+) ignored;", log, re.M)
    return {"passed": sum(int(passed) for passed, _ in found), "ignored": sum(int(ignored) for _, ignored in found)}


def judged(mutants, chaos):
    """What both tools say about the same change, `same` by what makes it the same. The report of Chaos names a survivor by its line
    and its code. When that fits several and not all of them survived, it is not known which did."""
    verdicts = collections.defaultdict(set)
    for m in chaos:
        verdicts[other.change_id(m)].add(m["verdict"])
    same = collections.Counter()
    found = {name: [] for name in ("only_chaos_missed", "only_chaos_caught", "not_there", "unclear", "not_compiled")}
    for m in mutants:
        own = None if m["same_as"] is None else chaos[m["same_as"]]
        unclear = own and (own["verdict"] == "caught or not measured" or len(verdicts[other.change_id(own)]) > 1)
        if m["verdict"] not in other.DECIDED:
            found["not_compiled"].append({**m, "chaos": "unclear" if unclear else own["verdict"] if own else m["how"]})
            continue
        if own is None:
            cover = m.get("covered_by")
            found["not_there"].append(m if cover is None else {**m, "how": f"{m['how']}, which: {chaos[cover]['verdict']}"})
            continue
        caught_there, caught_here = m["verdict"] in other.CAUGHT, own["verdict"] == "caught"
        if unclear:
            found["unclear"].append(m)
        elif caught_there == caught_here:
            same[m["how"]] += 1
        else:
            found["only_chaos_caught" if caught_here else "only_chaos_missed"].append(m)
    return {"same": dict(same), **found}


def tests_compared(ran, report):
    """`(problem or None, note)` about whether both tools ran as many tests."""
    count = next((report[name] for name in TEST_COUNTS if isinstance(report.get(name), int)), None)
    note = f"Tests in the first run of cargo-mutants: {ran['passed']} passed, {ran['ignored']} ignored"
    if count is None:
        return None, f"{note}. NOT COMPARED with Chaos: its report has no number of tests"
    if count != ran["passed"]:
        return f"cargo-mutants ran {ran['passed']} tests and Chaos {count}", note
    return None, f"{note}. Chaos ran as many"


def told(m):
    how = "" if m["how"] == "the same" else f" [{m['how']}]"
    return f"{m['place']} {other.mutant_line(m)}{how}"


def add_judged(result):
    """Adds what the two tools say about the same changes, also as text."""
    if "groups" not in result:
        return
    middle = result[NAME]["middle"]
    mutants, chaos = middle["mutants"], result["chaos"]["middle"]
    found = result["judged"] = judged(mutants, chaos["mutants"])
    result["by_genre"] = compare_php.by_mutator(mutants, chaos["mutants"])
    result["times"] = {NAME: middle["times"], "chaos": {"total": chaos["seconds"]}}
    notes = ["", "Changes that both tools make", f"  the same verdict: {sum(found['same'].values())}"]
    notes += [f"    {count} {how}" for how, count in sorted(found["same"].items())]
    for name, title in (
        ("only_chaos_missed", "cargo-mutants caught them or stopped them for time, Chaos did not"),
        ("only_chaos_caught", "Chaos caught them, cargo-mutants did not"),
        ("unclear", "the report of Chaos does not tell which of several it is"),
    ):
        notes.append(f"  {title}: {len(found[name])}")
        notes += [f"    {told(m)}" for m in found[name]]
    notes += ["", f"Changes that do not compile for cargo-mutants: {len(found['not_compiled'])}"]
    for verdict in sorted({m["chaos"] for m in found["not_compiled"]}):
        some = [m for m in found["not_compiled"] if m["chaos"] == verdict]
        notes += [f"  Chaos says {verdict}: {len(some)}", *(f"    {told(m)}" for m in some)]
    notes += ["", f"Changes that Chaos does not test or make: {len(found['not_there'])}"]
    for (how, verdict), count in sorted(collections.Counter((m["how"], m["verdict"]) for m in found["not_there"]).items()):
        notes.append(f"  {count} {verdict}: {how}")
        if verdict == "Survived":
            notes += [f"    {told(m)}" for m in found["not_there"] if (m["how"], m["verdict"]) == (how, verdict)]
    notes += ["", "Survivors of cargo-mutants by genre, and how many are on a line where Chaos has one too"]
    for name, counts in result["by_genre"].items():
        lines = f", not on {', '.join(map(str, counts['lines']))}" if counts["lines"] else ""
        notes.append(f"  {name}: {counts['survived']}, {counts['also']} too{lines}")
    spent = ", ".join(f"{name} {shared.fmt_seconds(value)}" for name, value in middle["times"].items())
    notes += ["", f"Time of cargo-mutants: {spent}"]
    problem, note = tests_compared(middle["tests"], chaos["report"])
    notes.append(note)
    if problem:
        result.update(counts=False, setup_problems=[*result.get("setup_problems", []), problem])
    notes.append(f"Chaos skipped {chaos['counts']['skipped_share']:.1%} of its mutants")
    result["notes"] = notes


# --- Leaving tests out ----------------------------------------------------------------------


def thin_source(source, keep_every):
    """`(source, names of the tests that stay, names of those that go)`. A test that goes is ignored
    from then on, so no line moves and what only it uses still compiles."""
    code = source.encode().decode("latin-1")
    found = rust_reader.tokens(code)
    tests, at = [], 0
    while at < len(found) - 3:
        if (found[at].text, found[at + 1].text) == ("macro_rules", "!"):
            at = (rust_reader.closes(found, at + 3) or at) + 1
            continue
        if (found[at].text, found[at + 1].text) != ("#", "["):
            at += 1
            continue
        # All attributes of one thing.
        first, names = at, set()
        while at < len(found) - 1 and (found[at].text, found[at + 1].text) == ("#", "["):
            end = rust_reader.closes(found, at + 1)
            if end is None:
                break
            path = [each.text for each in found[at + 2 : end]]
            # As in src/rust/find.rs: `#[test]` and what is named like it, such as `#[tokio::test]`.
            until = next((i for i, text in enumerate(path) if text in ("(", "=")), len(path))
            names.add(path[until - 1] if until else "")
            at = end + 1
        else:
            if "ignore" not in names and any(name.endswith("test") for name in names):
                named = next((i for i in range(at, len(found) - 1) if found[i].text == "fn"), None)
                if named is not None:
                    tests.append((found[first].start, found[named + 1].text.encode("latin-1").decode()))
            continue
        at += 1
    keep = set(shared.kept_indexes(len(tests), keep_every))
    for index in reversed(range(len(tests))):
        if index not in keep:
            code = f"{code[: tests[index][0]]}#[ignore] {code[tests[index][0] :]}"
    names = [name for _, name in tests]
    kept = [name for index, name in enumerate(names) if index in keep]
    return code.encode("latin-1").decode(), kept, [name for index, name in enumerate(names) if index not in keep]


def thin(folder, keep_every, package):
    """Leaves tests out of every file of the package in the copy `folder`, and says per file which
    stay and which go."""
    selection = {}
    for where, names, files in os.walk(os.path.join(folder, package)):
        names[:] = sorted(name for name in names if name not in ("target", ".git"))
        for path in (os.path.join(where, name) for name in sorted(files) if name.endswith(".rs")):
            try:
                with open(path, "rb") as opened:
                    source = opened.read().decode()
            except UnicodeDecodeError:
                raise SetupError(f"{os.path.relpath(path, folder)} is not UTF-8, so its tests cannot be left out")
            text, kept, left = thin_source(source, keep_every)
            if kept:
                selection[os.path.relpath(path, folder)] = {"total": len(kept) + len(left), "kept": kept, "left_out": left}
            if left:
                shared.write_file(folder, path, text)
    if not selection:
        raise SetupError("no file of the package has a test function that can be left out")
    return selection


# --- The sandbox and the copies -------------------------------------------------------------


def sandbox(args, work):
    """The start of a command that runs the rest of it in `bwrap`, where only `work` can be written.
    What is there is what is named here: the rest of the disk has sockets of the user in it, such as
    those of systemd, which a program can use without a network."""
    bwrap = shutil.which("bwrap")
    if not bwrap:
        raise SetupError("this needs `bwrap` (bubblewrap): changed code of a project only runs in a sandbox")
    home = os.path.expanduser("~")
    cargo = os.environ.get("CARGO_HOME") or os.path.join(home, ".cargo")
    rustup = os.environ.get("RUSTUP_HOME") or os.path.join(home, ".rustup")
    own = os.path.join(work, "h")
    for folder in (os.path.join(own, ".cargo"), os.path.join(work, "t")):
        os.makedirs(folder, exist_ok=True)
    # Without the variables of the user also for `bwrap` itself, whose own can be read in `/proc`.
    command = ["env", "-i", bwrap, "--clearenv", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]
    for path in VISIBLE:
        if os.path.islink(path):
            command += ["--symlink", os.readlink(path), path]
        elif os.path.isdir(path):
            command += ["--ro-bind", path, path]
    command += ["--bind", work, work]
    # What cargo has fetched goes into a home of its own, in which it can write its locks.
    needed = [(path, path) for path in (rustup, os.path.join(cargo, "bin"), args.chaos, args.cargo_mutants)]
    needed += [(os.path.join(cargo, name), os.path.join(own, ".cargo", name)) for name in ("registry", "git", "config.toml")]
    for path, there in needed:
        if os.path.exists(path):
            command += ["--ro-bind", os.path.realpath(path), there]
    # Not `/dev/null`: a device cannot be opened there.
    empty = os.path.join(work, "empty")
    open(empty, "w").close()
    for name in ("credentials.toml", "credentials"):
        # The folder can be one of those that are visible.
        if os.path.exists(os.path.join(cargo, name)):
            command += ["--ro-bind", empty, os.path.join(cargo, name)]
    given = {name: value for name, value in shared.tool_env(args.names, work)[0].items() if name in GIVEN}
    given |= {
        "HOME": own, "TMPDIR": os.path.join(work, "t"), "CARGO_HOME": os.path.join(own, ".cargo"),
        "RUSTUP_HOME": rustup, "CARGO_NET_OFFLINE": "true",
        "XDG_CONFIG_HOME": os.path.join(work, "cfg"), "XDG_CACHE_HOME": os.path.join(work, "c"),
    }  # fmt: skip
    for name, value in given.items():
        command += ["--setenv", name, value]
    command += ["--unshare-net", "--unshare-pid", "--unshare-ipc", "--die-with-parent", "--remount-ro", "/"]
    tried = subprocess.run([*command, "true"], capture_output=True, text=True, cwd=work)
    if tried.returncode != 0:
        raise SetupError(f"`bwrap` does not work here, and nothing runs without it: {tried.stderr.strip()[-300:]}")
    return command


def package_of(project, file):
    """The folder of the package that the file is in, relative to the project."""
    folder = os.path.dirname(file)
    while not os.path.isfile(os.path.join(project, folder, "Cargo.toml")):
        if not folder:
            raise SetupError(f"there is no Cargo.toml in {project} for {file}")
        folder = os.path.dirname(folder)
    return folder


def new_copy(args, work, name):
    """`(the copy, which tests stay in it)`."""
    dest = os.path.join(work, name)
    shared.copy_project(args.project, dest, args.use_git)
    lock = os.path.join(args.project, "Cargo.lock")
    if os.path.isfile(lock) and not os.path.lexists(os.path.join(dest, "Cargo.lock")):
        # Not tracked in git. Both tools need the same versions, and those that were fetched.
        shutil.copyfile(lock, os.path.join(dest, "Cargo.lock"))
    shared.refuse_links(dest)
    if not os.path.isfile(os.path.join(dest, args.file)):
        raise SetupError(f"`{args.file}` is no file in the copy of the project (is it tracked in git?)")
    selection = {}
    if args.keep_every > 1:
        selection = thin(dest, args.keep_every, package_of(args.project, args.file))
    if args.use_git:
        other.track_all(dest)
    return dest, selection


def host(args, folder):
    """What the rustc of the project builds for, such as `x86_64-unknown-linux-gnu`, and its version."""
    said = in_sandbox(args, folder, "rustc", "-vV")
    return re.search(r"^host: (\S+)", said, re.M)[1], said.splitlines()[0]


def in_sandbox(args, folder, *command):
    code, out, err, _ = shared.run_process([*args.sandbox, *command], folder, {})
    if code != 0:
        raise SetupError(f"`{' '.join(command)}` does not work in the sandbox: {err.strip()[-500:]}")
    return out


class Copies:
    """The copy of each tool. They are made once, since neither tool changes what it copies."""

    def __init__(self, args, work):
        self.args = args
        self.work = work
        self.file = args.file
        self.tests = []
        self.chaos, self.selection = new_copy(args, work, "k")
        other.configure_chaos(self)
        self.mutants, _ = new_copy(args, work, "r")
        self.host, self.rustc = host(args, self.mutants)
        try:
            in_sandbox(args, self.mutants, "cargo", "fetch", "--offline", "--target", self.host)
        except SetupError as error:
            raise SetupError(f"{error}\nNothing is fetched here. Run `cargo fetch` in the project first")
        self.limit = os.path.join(work, "limit")
        shared.write_file(work, self.limit, f'#!/bin/sh\nulimit -v {args.memory * 1024} && exec "$@"\n')
        os.chmod(self.limit, 0o755)
        with open(os.path.join(self.mutants, args.file), "rb") as opened:
            self.source = opened.read()
        code, self.listing, err, _ = other.ask_chaos(args, self, "--list")
        if self.listing is None:
            raise SetupError(other.exit_problem("chaos", code, err))


# --- One run of each tool -------------------------------------------------------------------


def run_chaos(args, copies):
    return other.run_chaos(args, copies, chaos_problems)


def run_cargo_mutants(args, copies):
    out = os.path.join(copies.work, "m")
    if os.path.lexists(out):
        shared.remove(out)
    os.mkdir(out)
    command = [
        *args.sandbox, args.cargo_mutants, "mutants", "--dir", copies.mutants, "--workspace", "--file", args.file,
        "--jobs", str(args.workers), "--no-config", "--no-shuffle", "--colors", "never", "--output", out,
    ]  # fmt: skip
    # The sandbox takes all variables away, so this goes behind it.
    runner = f"CARGO_TARGET_{re.sub('[-.]', '_', copies.host).upper()}_RUNNER"
    command[len(args.sandbox) : len(args.sandbox)] = ["env", f"{runner}={copies.limit}"]
    code, said, err, seconds = shared.run_process(command, copies.mutants, {})
    run = {"seconds": seconds, "problems": []}
    report = os.path.join(out, "mutants.out", "outcomes.json")
    if code not in FINISHED or not os.path.exists(report):
        problem = other.exit_problem(NAME, code, said + err)
        run["problems"].append(problem or f"cargo-mutants wrote no report: {(said + err).strip()[-500:]}")
        return run
    with open(report) as opened:
        report = json.load(opened)
    with open(os.path.join(out, "mutants.out", "mutants.json")) as opened:
        listed = json.load(opened)
    with open(os.path.join(out, "mutants.out", "log", "baseline.log"), errors="replace") as opened:
        run["tests"] = tests_in(opened.read())
    run["times"] = times(report, seconds)
    run["mutants"] = cargo_mutants_mutants(report, copies.source, copies.listing)
    run["counts"] = other.stryker_counts(run["mutants"])
    run["problems"] += cargo_mutants_problems(report, run["mutants"], listed)
    return run


# --- The comparison -------------------------------------------------------------------------


def parse_args(argv):
    parser = other.argument_parser(__doc__, with_tests=False)
    parser.add_argument("--memory", type=int, default=1500, metavar="MB", help="the most that a test program of cargo-mutants can take (default 1500)")
    parser.add_argument("--cargo-mutants", default=gaps.program(), help="the cargo-mutants program")
    args = parser.parse_args(argv)
    args.tests = []
    if args.memory < 1:
        parser.error("--memory must be 1 or more")
    args.cargo_mutants = os.path.abspath(args.cargo_mutants)
    return other.checked(parser, args)


def run_all(args, work):
    try:
        version = gaps.version(args.cargo_mutants)
    except OSError as error:
        version = str(error)
    if version != gaps.CARGO_MUTANTS:
        raise SetupError(f"this needs cargo-mutants {gaps.CARGO_MUTANTS}, and there is: {version or 'nothing'}")
    args.sandbox = sandbox(args, work)
    copies = Copies(args, work)
    header = {
        "file": args.file,
        "tests": "all of the package",
        "runs per tool": args.runs,
        "workers each tool may use": args.workers,
        "chaos": shared.tool_version(args, shlex.quote(args.chaos)),
        NAME: f"{version}, at most {args.memory} MB for a test program",
        "rust": f"{copies.rustc} for {copies.host}",
        "sandbox": "bwrap: only system and Rust, read-only, no network, own processes, home and temporary files in the trial folder",
        "variables of the user that the tools get": " ".join(name for name in GIVEN if name in os.environ) or "(none)",
        "copy": "git ls-files and Cargo.lock" if args.use_git else "whole folder without caches",
        "date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M UTC"),
        **shared.selection_header(args.keep_every, copies.selection),
    }
    return other.take_turns(args, copies, header, {"chaos": run_chaos, NAME: run_cargo_mutants}, add_judged)


def main(argv=None):
    return other.in_copies(parse_args(sys.argv[1:] if argv is None else argv), run_all)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except SetupError as error:
        print(f"compare_rust: {error}", file=sys.stderr)
        sys.exit(1)
    except KeyboardInterrupt:
        print("compare_rust: interrupted, the copies are removed", file=sys.stderr)
        sys.exit(130)
