"""Prints every change that Stryker makes to a TypeScript or JavaScript file and Chaos does not.

    python3 bench/stryker_gaps.py --chaos target/release/chaos FILE...

Nothing is tested: both tools only list their changes. Those of Stryker come from its own
instrumenter, version 10.2.0, which is installed once into a cache outside the repository and
never into the project of the file. Chaos lists its changes with `--strings`, since Stryker
changes texts by default.

Two changes are the same when the file is the same program with either of them: both are
written into the file, and the trees are compared without places, brackets, comments and types.
A change of Stryker that Chaos does not make is printed, with what Chaos makes at that place,
unless it changes nothing, does not compile, or is one of these:

- An exception, of which there are two.
  `another text of the same shape in what was empty`: Stryker fills an empty text with "Stryker
  was here!" and Chaos with "Changed the text!", and an empty array with one text in the same
  way. It only holds where Chaos makes the same change with exactly that text. The two are as
  long as each other, with the spaces, the capital and the `!` in the same places, so only code
  that looks for certain letters can tell them apart.
  `the name of an export, with which Stryker stops on the whole file`: the instrumenter lists
  `export { a as "" }` for `export { a as "b" }`, but no run of Stryker gets to it. It says that
  it could not place the mutant and stops.
- What Chaos lists itself as left out or skipped, with its reason. An audit counts those and
  does not call them caught.

Both are counted by their reason. At the end the kinds of gaps are counted, each with its
shortest example. The exit code is 1 when anything is missing or a file could not be compared.
A file that one of them cannot read is not compared, and it says so when only Chaos cannot.
"""

import argparse
import collections
import hashlib
import json
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER = os.path.join(HERE, "stryker_gaps.mjs")
# Chaos lists a file in less than a second, unless something is wrong.
LIST_SECONDS = 60


def installed(packages, *flags):
    """The `node_modules` with what the lock file in this folder of `bench` names, installed
    once into a cache. `CHAOS_TEST_NODE_MODULES` names another cache, as for the tests."""
    with open(os.path.join(HERE, packages, "package-lock.json"), "rb") as opened:
        version = hashlib.sha256(opened.read()).hexdigest()[:16]
    cache = os.environ.get("CHAOS_TEST_NODE_MODULES") or os.path.expanduser("~/.cache/chaos-dev/node")
    folder = os.path.join(cache, f"{packages}-{version}")
    if not os.path.isdir(folder):
        # Renamed into place, so that another program never sees half of it.
        unfinished = f"{folder}.{os.getpid()}"
        os.makedirs(unfinished)
        for file in ("package.json", "package-lock.json"):
            shutil.copy(os.path.join(HERE, packages, file), unfinished)
        command = ["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", *flags]
        # Started by npm itself, its variables name the project it was started in.
        places = ("INIT_CWD", "OLDPWD", "npm_config_local_prefix", "npm_package_json")
        env = {name: value for name, value in os.environ.items() if name not in places}
        env["PWD"] = unfinished
        done = subprocess.run(command, cwd=unfinished, env=env, capture_output=True, text=True)
        if done.returncode != 0:
            shutil.rmtree(unfinished)
            sys.exit(f"cannot install {packages}: {done.stderr.strip()[-500:]}")
        try:
            os.rename(unfinished, folder)
        except OSError:
            shutil.rmtree(unfinished)
    return os.path.join(folder, "node_modules")


def instrumenter():
    return installed("stryker")


class Helper:
    """The Node program that compares, one file after the other."""

    def __init__(self, modules):
        command = ["node", "--max-old-space-size=1500", HELPER, modules]
        # Stryker's parser looks for a Babel config where it is started.
        self.process = subprocess.Popen(
            command, cwd=os.path.dirname(modules), stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )

    def question(self, name, source, listing):
        return {"name": os.path.basename(name), "source": source, "listing": listing}

    def compare(self, name, source, listing):
        self.process.stdin.write(json.dumps(self.question(name, source, listing)).encode() + b"\n")
        self.process.stdin.flush()
        answer = self.process.stdout.readline()
        if not answer:
            sys.exit(f"{name}: the comparison stopped with exit code {self.process.wait()}")
        return json.loads(answer)

    def close(self):
        self.process.stdin.close()
        self.process.stdout.close()
        self.process.wait()


def chaos_list(chaos, file, *options):
    """What Chaos says it would change, or None and the error it gives."""
    folder, name = os.path.split(os.path.abspath(file))
    command = [chaos, "audit", name, "--list", "--json", *options]
    try:
        done = subprocess.run(command, cwd=folder, capture_output=True, text=True, timeout=LIST_SECONDS)
    except subprocess.TimeoutExpired:
        return None, f"chaos took more than {LIST_SECONDS} seconds"
    if done.returncode != 0:
        return None, done.stderr.strip()
    return json.loads(done.stdout), None


def gap_lines(file, gap):
    yield f"{file}:{gap['line']}: {gap['kind']}: {gap['original']} -> {gap['replacement']}"
    for change in gap["chaos"]:
        yield f"    Chaos makes: {change}"


class Total:
    """What all files together had."""

    def __init__(self):
        self.files = 0
        self.not_compared = []
        self.counts = collections.Counter()
        self.kinds = collections.Counter()
        self.examples = {}

    def add(self, answer):
        self.files += 1
        self.counts.update(answer["counts"])
        for gap in answer["gaps"]:
            kind = gap["kind"]
            self.kinds[kind] += 1
            shortest = self.examples.get(kind)
            if shortest is None or len(gap["original"]) < len(shortest["original"]):
                self.examples[kind] = gap

    def lines(self):
        yield f"{self.files} files compared, {len(self.not_compared)} not"
        for name, count in self.counts.most_common():
            yield f"  {count} {name}"
        yield f"  {sum(self.kinds.values())} missing"
        for kind, count in self.kinds.most_common():
            example = self.examples[kind]
            yield f"    {count} {kind}, such as {example['original']} -> {example['replacement']}"
            for change in example["chaos"]:
                yield f"        Chaos makes: {change}"


def argument_parser(about):
    parser = argparse.ArgumentParser(description=about.split("\n\n")[0])
    parser.add_argument("--chaos", default="chaos", help="the chaos program")
    parser.add_argument("--quiet", action="store_true", help="only print what all files together have")
    parser.add_argument("files", nargs="+")
    return parser


def compare_files(options, helper, *list_options, list_of=chaos_list):
    """Prints what is missing in each file, and at the end what all of them had. Gives the exit
    code. `list_of` asks Chaos for its list."""
    chaos = os.path.abspath(options.chaos) if "/" in options.chaos else options.chaos
    total = Total()
    for file in options.files:
        try:
            with open(file, "rb") as opened:
                source = opened.read().decode()
        except UnicodeDecodeError:
            total.not_compared.append(file)
            print(f"{file}: not compared: it is not UTF-8", file=sys.stderr)
            continue
        listing, refused = list_of(chaos, file, *list_options)
        answer = helper.compare(file, source, listing)
        if "error" in answer:
            total.not_compared.append(file)
            why = f"{answer['error']}. {refused}" if refused else answer["error"]
            print(f"{file}: not compared: {why}", file=sys.stderr)
            continue
        total.add(answer)
        if not options.quiet:
            for gap in answer["gaps"]:
                print("\n".join(gap_lines(file, gap)))
            known = ", ".join(f"{count} {name}" for name, count in answer["counts"].items())
            print(f"{file}: {len(answer['gaps'])} missing, {known or 'nothing to change'}", file=sys.stderr)
    helper.close()
    print("\n".join(total.lines()), file=sys.stderr)
    return 1 if total.kinds or total.not_compared else 0


def main():
    options = argument_parser(__doc__).parse_args()
    return compare_files(options, Helper(instrumenter()), "--strings")


if __name__ == "__main__":
    sys.exit(main())
