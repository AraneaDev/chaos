"""Prints every change that Infection makes to a PHP file and Chaos does not.

    python3 bench/infection_gaps.py --chaos target/release/chaos [--vendor FOLDER] FILE...

Nothing is tested: both tools only list their changes. Those of Infection come from its own
generator, version 0.35.8, with its default mutators. The config of a project is not read, so
what it leaves out counts here, and so does what no test reaches or `@infection-ignore-all` in
the source keeps out. Infection is taken from the
`vendor` folder of the project of the file, or from the one that `--vendor` names. It is never
installed. As in a run of Infection the classes of the file are loaded, through Composer or else
from the file itself, so only compare code that you trust.

Two changes are the same when the file is the same program with either of them: both are
written into the file, and the trees are compared without places, brackets and comments.
A change of Infection that Chaos does not make is printed, with what Chaos makes at that place,
unless it changes nothing, does not compile, or is one of these:

- An exception. Each holds only where Chaos has a change of the same place that no test catches
  either when none catches that of Infection, so that a weak spot is found all the same.
  "a comparison that is turned around, for which Chaos has the opposite sign": `!($a > $b)` and
  `$a <= $b` only differ for what has no order, such as NAN.
  "the test of a loop left out, which Chaos makes always false": Chaos still works it out once,
  as in `[f(), false][1]`, so it does no less than the change of Infection leaves.
  "the sides of `??` swapped, which Chaos makes the right side": only where the right side is
  never null, since then both give it whenever the left side is there.
  "a constant put first in `??`, which Chaos makes the right side": the same, unless the constant
  is null, which it hardly ever is.
  "the outcome turned around of a row that is a statement, which nothing uses": the whole of
  `$a && f();` or its last side. It only counts where the rest is as before or as Chaos has it.
  "the last `return` removed, which Chaos makes null while the call in it stays": without it
  the function gives null as well, and does less.
  "the last `return` removed, for which PHP throws an error, and Chaos changes its value": of a
  function with a declared type. Each test that comes there sees the error, unless something in
  between catches it, and Chaos tells of the place by the value.
  "a condition of `match (true)` removed, which Chaos makes always false": it is never chosen
  either way, and Chaos still works it out.
  "a `throw` left out, with which Chaos leaves out what it throws": Infection still makes the
  exception. Only where that does nothing else: no call in it, and the constructor is one of PHP.
  "a `catch` removed, for which Chaos throws again what no later one catches": only where the
  classes are known and no object is of both.
  "a `protected` method that nothing outside of its class can use": in a final class without a
  parent it is private already.
- What Chaos lists itself as left out or skipped, with its reason. That a method is less visible
  is one of those: a declaration cannot hold a switch, so Chaos skips it and counts it.

Both are counted by their reason. At the end the kinds of gaps are counted, each with its
shortest example. The exit code is 1 when anything is missing or a file could not be compared.
"""

import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import stryker_gaps  # noqa: E402

HELPER = os.path.join(os.path.dirname(os.path.abspath(__file__)), "infection_gaps.php")
INFECTION = "0.35.8"


def vendor_version(vendor, package="infection/infection"):
    """The version of a package in a `vendor` folder, or None."""
    try:
        with open(os.path.join(vendor, "composer", "installed.json")) as opened:
            installed = json.load(opened)
    except (OSError, ValueError):
        return None
    found = [each["version"] for each in installed["packages"] if each["name"] == package]
    return found[0].removeprefix("v") if found else None


def find_vendor(file):
    """The nearest `vendor` folder above the file that has Infection, or None."""
    folder = os.path.dirname(os.path.abspath(file))
    while True:
        vendor = os.path.join(folder, "vendor")
        if vendor_version(vendor):
            return vendor
        if folder == os.path.dirname(folder):
            return None
        folder = os.path.dirname(folder)


class Helper(stryker_gaps.Helper):
    """The PHP program that compares, one file after the other."""

    def __init__(self, vendor):
        # Without a limit of its own one long file stops it. `assert` is not for what is compared.
        command = ["php", "-d", "memory_limit=1500M", "-d", "display_errors=stderr", HELPER, vendor]
        self.process = subprocess.Popen(command, cwd=vendor, stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    def question(self, name, source, listing):
        return {"path": os.path.abspath(name), "listing": listing}


def main():
    parser = stryker_gaps.argument_parser(__doc__)
    parser.add_argument("--vendor", help="a `vendor` folder with Infection (default: that of the project)")
    options = parser.parse_args()
    vendor = os.path.abspath(options.vendor) if options.vendor else find_vendor(options.files[0])
    version = vendor and vendor_version(vendor)
    if version != INFECTION:
        there = f"{vendor} has {version or 'none'}" if vendor else "no `vendor` folder above the file has it"
        sys.exit(f"infection_gaps: this needs Infection {INFECTION}, and {there}. Name another one with --vendor")
    return stryker_gaps.compare_files(options, Helper(vendor))


if __name__ == "__main__":
    sys.exit(main())
