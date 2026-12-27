"""Tests for compare_rust.py. Run with `python3 -m unittest discover -s bench`.

Two stand-in programs take the place of Chaos and cargo-mutants, so nothing is built. The whole
comparison runs in `bwrap` and is skipped without it."""

import argparse
import contextlib
import io
import json
import os
import re
import shutil
import sys
import tempfile
import unittest
from unittest import mock

import compare_python as shared
import compare_rust as rust

SOURCE = """pub fn add(a: u8, b: u8) -> u8 {
    a + b
}

#[cfg(test)]
mod tests {
    #[test]
    fn one() { assert_eq!(super::add(1, 1), 2); }
    #[test] #[should_panic(expected = "#[test]")]
    fn two() { panic!("#[test] fn no() {}"); }
    #[tokio::test]
    async fn three() {}
    // #[test] fn never() {}
    #[test]
    #[ignore]
    fn four() {}
    #[test]
    fn five() {}
}
"""


def mutant(genre, line, columns, replacement):
    span = {"start": {"line": line, "column": columns[0]}, "end": {"line": line, "column": columns[1]}}
    return {"genre": genre, "name": "x", "file": "src/lib.rs", "replacement": replacement, "span": span, "function": None}


def outcome(summary, each=None, build=1.0, test=2.0):
    phases = [{"phase": "Build", "duration": build}, {"phase": "Test", "duration": test}]
    scenario = {"Mutant": each} if each else "Baseline"
    return {"scenario": scenario, "summary": summary, "phase_results": phases}


VALUE = ("FnValue", 2, (5, 10), "0")
OUTCOMES = [
    outcome("Success", build=3.0, test=4.0),
    outcome("MissedMutant", mutant(*VALUE)),
    outcome("CaughtMutant", mutant("BinaryOperator", 2, (7, 8), "-")),
    outcome("Unviable", mutant("BinaryOperator", 2, (7, 8), "*")),
]
REPORT = {"outcomes": OUTCOMES, "total_mutants": 3, "cargo_mutants_version": "27.1.0"}


def change(kind, start, end, line, original, replacement):
    return {
        "line": line, "column": 1, "start": start, "end": end, "function": "add", "mutator": kind,
        "original": original, "replacement": replacement, "written": replacement,
    }  # fmt: skip


BODY = (SOURCE.index("{"), SOURCE.index("}") + 1)
LISTING = {
    "file": "src/lib.rs", "left_out": [], "ignored": [], "skipped": [],
    "mutants": [
        change("block", *BODY, 1, "{ a + b }", "{ 0 }"),
        change("arithmetic", 37, 42, 2, "a + b", "(a) - (b)"),
        change("arithmetic", 37, 42, 2, "a + b", "(a) * (b)"),
    ],
}  # fmt: skip


def chaos_report(*survivors, **more):
    survivors = [
        {**{k: m[k] for k in ("line", "function", "mutator", "original")}, "replacements": [m["replacement"]]}
        for m in survivors
    ]
    return {
        "mutants": 3, "killed": 3 - len(survivors), "timed_out": 0, "survived": len(survivors), "not_reached": 0,
        "not_scored": {"total": 0, "not_measured": 0, "reasons": []}, "survivors": survivors, "not_reached_mutants": [],
        "partial": False, "stopped_at_time_limit": False, "test_files_not_tried": 0, "test_files_left_out": 0,
        "no_test_loads_file": False, "test_files_used": 2, "workers": 2, "strings": False, "survivors_hidden": 0,
        "sandbox_left_behind": None, "notes": [], "unreliable_tests": [], "seconds": 1, **more,
    }  # fmt: skip


class ReadingResults(unittest.TestCase):
    def read(self, report=REPORT):
        return rust.cargo_mutants_mutants(report, SOURCE.encode(), LISTING)

    def test_each_mutant_has_the_same_change_of_chaos_and_its_line(self):
        found = self.read()
        self.assertEqual([m["verdict"] for m in found], ["Survived", "CompileError", "Killed"])
        self.assertEqual([m["same_as"] for m in found], [0, 2, 1])
        # The body starts on the line above its first statement, where Chaos names it.
        self.assertEqual([(m["line"], m["place"]) for m in found], [(1, "2:5"), (2, "2:7"), (2, "2:7")])
        self.assertEqual((found[2]["original"], found[2]["replacement"]), ("a + b", "a - b"))

    def test_a_mutant_that_chaos_lacks_says_why(self):
        listing = {**LISTING, "mutants": [], "skipped": [{"mutator": "arithmetic", "start": 37, "end": 42, "reason": "why"}]}
        found = rust.cargo_mutants_mutants(REPORT, SOURCE.encode(), listing)
        self.assertEqual([(m["same_as"], m["how"]) for m in found], [(None, "missing"), (None, "skipped: why"), (None, "skipped: why")])
        self.assertEqual(found[0]["line"], 1)

    def test_problems(self):
        mutants = self.read()
        self.assertEqual(rust.cargo_mutants_problems(REPORT, mutants), [])
        for report, said in [
            ({**REPORT, "total_mutants": 4}, "4 mutants"),
            ({**REPORT, "outcomes": OUTCOMES[1:]}, "without any change"),
            ({**REPORT, "outcomes": [outcome("Failure"), *OUTCOMES[1:]]}, "without any change"),
        ]:
            self.assertIn(said, " ".join(rust.cargo_mutants_problems(report, mutants)))
        self.assertIn("no mutants", rust.cargo_mutants_problems({**REPORT, "total_mutants": 0}, [])[0])
        survived = [{**m, "verdict": "Survived"} for m in mutants]
        self.assertIn("caught nothing", rust.cargo_mutants_problems(REPORT, survived)[0])

    def test_problems_of_chaos(self):
        self.assertEqual(rust.chaos_problems(chaos_report(), 0, 2), [])
        measured = {"total": 0, "not_measured": 1, "reasons": [{"kind": "not measured", "reason": "x", "count": 1}]}
        self.assertEqual(rust.chaos_problems(chaos_report(not_scored=measured), 0, 2), [])
        for more in [{"workers": 1}, {"test_files_used": 0}, {"unreliable_tests": ["a"]}, {"partial": True}]:
            self.assertEqual(len(rust.chaos_problems(chaos_report(**more), 0, 2)), 1, more)

    def test_times(self):
        self.assertEqual(rust.times(REPORT, 20.0), {"building": 3.0, "first run": 4.0, "changes": 13.0, "total": 20.0})

    def test_tests_in_a_log(self):
        log = "test result: ok. 5 passed; 0 failed; 1 ignored; 0 measured\ntest a ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored;\n"
        self.assertEqual(rust.tests_in(log), {"passed": 7, "ignored": 1})

    def judged(self, *verdicts):
        chaos = [{**{k: m[k] for k in ("line", "mutator", "original", "replacement")}, "verdict": v} for m, v in zip(LISTING["mutants"], verdicts)]
        return rust.judged(self.read(), chaos)

    def test_the_same_change_is_judged_by_both(self):
        self.assertEqual(self.judged("survived", "caught", "caught"), {"same": 2, "only_chaos_missed": [], "only_chaos_caught": [], "not_there": [], "unclear": []})
        found = self.judged("caught", "not reached", "survived")
        self.assertEqual([m["place"] for m in found["only_chaos_caught"]], ["2:5"])
        self.assertEqual([m["place"] for m in found["only_chaos_missed"]], ["2:7"])

    def test_what_the_report_of_chaos_does_not_tell_apart_is_unclear(self):
        chaos = [{"line": 1, "mutator": "a", "original": "b", "replacement": "c", "verdict": v} for v in ("survived", "caught", "caught")]
        found = rust.judged(self.read(), chaos)
        self.assertEqual((found["same"], len(found["unclear"])), (0, 2))


class Thinning(unittest.TestCase):
    def test_tests_that_go_are_ignored_and_keep_their_line(self):
        thin, kept, left = rust.thin_source(SOURCE, 2)
        # One that is ignored already is no test that runs.
        self.assertEqual((kept, left), (["one", "three"], ["two", "five"]))
        self.assertEqual(thin.replace("#[ignore] #[test]", "#[test]"), SOURCE)
        self.assertEqual(thin.count("#[ignore] #[test]"), 2)
        self.assertEqual(rust.thin_source(SOURCE, 1)[0], SOURCE)

    def test_other_signs_and_line_ends_stay(self):
        source = "\ufeff// é\r\n#[test] fn a() {}\r\n#[test] fn é() {}\r\n"
        thin, _, left = rust.thin_source(source, 2)
        self.assertEqual((left, thin), (["é"], source.replace("#[test] fn é", "#[ignore] #[test] fn é")))


class Box(unittest.TestCase):
    def test_it_is_refused_without_bwrap(self):
        with mock.patch("shutil.which", return_value=None), self.assertRaisesRegex(rust.SetupError, "bwrap"):
            rust.sandbox(argparse.Namespace(chaos="/a", cargo_mutants="/b"), "/w")

    def test_it_is_refused_when_bwrap_does_not_work(self):
        with mock.patch("shutil.which", return_value="/bin/false"), self.assertRaisesRegex(rust.SetupError, "bwrap"):
            rust.sandbox(argparse.Namespace(chaos=sys.executable, cargo_mutants=sys.executable), tempfile.gettempdir())


STAND_IN = """#!/usr/bin/env python3
import json, os, sys
answers = json.loads({answers!r})
args = sys.argv[1:]
"""
CHAOS = STAND_IN + """
if "--version" in args:
    print("chaos 9")
elif "--list" in args:
    print(json.dumps(answers["listing"]))
elif "--lines" in args:
    print(json.dumps(answers["report"]))
else:
    said = {}
    for path in (answers["project"] + "/written", "/written"):
        try:
            open(path, "w")
            said[path] = "written"
        except OSError:
            pass
    said["env"] = {k: os.environ.get(k) for k in ("HOME", "TMPDIR", "CARGO_HOME", "CARGO_TARGET_DIR")}
    said["net"] = open("/proc/net/dev").read().count(":")
    said["pids"] = sum(name.isdigit() for name in os.listdir("/proc"))
    said["config"] = open("chaos.toml").read()
    said["cwd"] = os.getcwd()
    said["home"] = os.path.exists(answers["secret"])
    print(json.dumps({**answers["report"], "said": said}))
"""
MUTANTS = STAND_IN + """
if "--version" in args:
    print("cargo-mutants " + answers["version"])
    sys.exit()
out = os.path.join(args[args.index("--output") + 1], "mutants.out")
os.makedirs(out + "/log")
runner = [v for k, v in os.environ.items() if k.startswith("CARGO_TARGET_") and k.endswith("_RUNNER")]
answers["outcomes"]["said"] = {"args": args, "limit": os.popen(runner[0] + " sh -c 'ulimit -v'").read().strip()}
json.dump(answers["outcomes"], open(out + "/outcomes.json", "w"))
open(out + "/log/baseline.log", "w").write("test result: ok. 4 passed; 0 failed; 1 ignored;")
sys.exit(answers["code"])
"""


@unittest.skipUnless(shutil.which("bwrap") and shutil.which("rustc"), "bwrap and rustc are not both installed")
class WholeRun(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = os.path.realpath(folder.name)
        self.project = os.path.join(self.folder, "p")
        os.makedirs(os.path.join(self.project, "src"))
        self.write("p/src/lib.rs", SOURCE)
        self.write("p/Cargo.toml", '[package]\nname = "p"\nversion = "0.1.0"\nedition = "2021"\n')
        self.write("p/Cargo.lock", "# the lock\nversion = 4\n")
        self.secret = self.write("secret", "")
        self.out = os.path.join(self.folder, "out")

    def write(self, name, text):
        path = os.path.join(self.folder, name)
        with open(path, "w", encoding="utf-8") as opened:
            opened.write(text)
        return path

    def program(self, name, text, **answers):
        path = self.write(name, text.replace("{answers!r}", repr(json.dumps(answers))))
        os.chmod(path, 0o755)
        return path

    def run_it(self, *options, report=None, outcomes=REPORT, code=2, version="27.1.0"):
        report = report or chaos_report(LISTING["mutants"][0])
        chaos = self.program("chaos", CHAOS, listing=LISTING, report=report, project=self.project, secret=self.secret)
        mutants = self.program("cm", MUTANTS, outcomes=outcomes, code=code, version=version)
        command = [self.project, "src/lib.rs", "--chaos", chaos, "--cargo-mutants", mutants, "--out", self.out, "--runs", "1", *options]
        said = io.StringIO()
        with contextlib.redirect_stdout(said), contextlib.redirect_stderr(io.StringIO()):
            code = rust.main(command)
        name = next(each for each in os.listdir(self.out) if each.endswith(".json"))
        with open(os.path.join(self.out, name)) as opened:
            return code, said.getvalue(), json.load(opened)

    def test_a_whole_comparison(self):
        before = shared.listing(self.project)
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/elsewhere"}):
            code, text, result = self.run_it("--memory", "1000")
        self.assertEqual((code, result["counts"]), (0, True), text)
        self.assertEqual(shared.listing(self.project), before)
        self.assertEqual(result["groups"], {"only_cargo-mutants": [], "both": [1], "only_chaos": []})
        self.assertEqual(result["judged"]["same"], 2)
        self.assertIn("4 passed, 1 ignored", text)
        self.assertIn("the same verdict for 2 changes", text)
        said = result["chaos_runs"][0]["report"]["said"]
        # Nothing outside of the trial folder was written, and nothing of the home or the network is there.
        self.assertFalse([name for name in said if name.startswith("/")])
        work = os.path.dirname(said["cwd"])
        self.assertEqual(said["env"]["CARGO_TARGET_DIR"], None)
        for name in ("HOME", "TMPDIR", "CARGO_HOME"):
            self.assertTrue(said["env"][name].startswith(work + "/"), name)
        self.assertEqual((said["net"], said["home"]), (1, False))
        self.assertLess(said["pids"], 6)
        self.assertNotIn("tests =", said["config"])
        self.assertIn("workers = 2", said["config"])
        self.assertFalse(os.path.exists(work))

    def test_what_cargo_mutants_is_given(self):
        seen = {}
        reading = rust.cargo_mutants_mutants
        with mock.patch.object(rust, "cargo_mutants_mutants", lambda report, *rest: seen.update(report["said"]) or reading(report, *rest)):
            self.run_it("--memory", "1000")
        self.assertEqual(seen["limit"], str(1000 * 1024))
        pairs = dict(zip(seen["args"], seen["args"][1:]))
        self.assertEqual((pairs["--file"], pairs["--jobs"]), ("src/lib.rs", "2"))
        self.assertIn("--no-config", seen["args"])

    def test_tests_are_left_out_of_both_copies(self):
        code, text, result = self.run_it("--keep-every", "2")
        self.assertEqual(code, 0, text)
        self.assertEqual(result["header"]["test functions kept"], "src/lib.rs 2 of 4")
        with open(os.path.join(self.project, "src/lib.rs"), encoding="utf-8") as opened:
            self.assertEqual(opened.read(), SOURCE)

    def test_a_run_that_did_not_go_well_does_not_count(self):
        for more in [{"code": 4}, {"report": chaos_report(workers=1)}, {"outcomes": {**REPORT, "total_mutants": 9}}]:
            shutil.rmtree(self.out, ignore_errors=True)
            code, text, result = self.run_it(**more)
            self.assertEqual((code, result["counts"]), (2, False), more)
            self.assertIn("DOES NOT COUNT", text)

    def test_a_change_that_only_chaos_misses_is_told(self):
        _, text, result = self.run_it(report=chaos_report(*LISTING["mutants"][:2]))
        self.assertEqual(len(result["judged"]["only_chaos_missed"]), 1)
        self.assertRegex(text, re.compile(r"cargo-mutants caught.*Chaos did not: 1\n.*2:7.*a \+ b.*a - b", re.S))

    def test_a_crate_that_is_not_fetched_stops_it(self):
        with open(os.path.join(self.project, "Cargo.toml"), "a") as opened:
            opened.write('[dependencies]\nno-such-crate-of-mine = "1"\n')
        with self.assertRaisesRegex(rust.SetupError, "cargo fetch"):
            self.run_it()

    def test_another_version_is_refused(self):
        with self.assertRaisesRegex(rust.SetupError, "27.1.0"):
            self.run_it(version="26.0.0")


if __name__ == "__main__":
    unittest.main()
