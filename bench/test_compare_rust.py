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
REPORT = {"outcomes": OUTCOMES, "total_mutants": 3, "end_time": "2026-12-26T13:05:00Z", "cargo_mutants_version": "27.1.0"}
LISTED = [each["scenario"]["Mutant"] for each in OUTCOMES[1:]]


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

    def test_a_covered_change_tells_what_became_of_its_cover(self):
        block, minus, times = LISTING["mutants"]
        listing = {**LISTING, "mutants": [block, times], "covered": [{**minus, "covered_by": times}]}
        found = rust.cargo_mutants_mutants(REPORT, SOURCE.encode(), listing)
        self.assertEqual([(m["same_as"], m["covered_by"]) for m in found], [(0, None), (1, None), (None, 1)])
        chaos = [{**m, "verdict": verdict} for m, verdict in ((block, "survived"), (times, "survived"))]
        [left] = rust.judged(found, chaos)["not_there"]
        self.assertEqual(left["how"], "covered by another change on the same line, which: survived")

    def test_problems(self):
        mutants = self.read()
        self.assertEqual(rust.cargo_mutants_problems(REPORT, mutants, LISTED), [])
        for report, said in [
            # As cargo-mutants leaves it when it is stopped: its total is what it had tested by then.
            ({**REPORT, "end_time": None}, "did not come to its end"),
            ({k: v for k, v in REPORT.items() if k != "end_time"}, "did not come to its end"),
            ({**REPORT, "outcomes": OUTCOMES[1:]}, "without any change"),
            ({**REPORT, "outcomes": [outcome("Failure"), *OUTCOMES[1:]]}, "without any change"),
        ]:
            self.assertIn(said, " ".join(rust.cargo_mutants_problems(report, mutants, LISTED)))
        self.assertIn("has 3 of the 4 mutants", rust.cargo_mutants_problems(REPORT, mutants, [*LISTED, {}])[0])
        self.assertIn("no mutants", rust.cargo_mutants_problems({**REPORT, "total_mutants": 0}, [], [])[0])
        survived = [{**m, "verdict": "Survived"} for m in mutants]
        self.assertIn("caught nothing", rust.cargo_mutants_problems(REPORT, survived, LISTED)[0])

    def test_problems_of_chaos(self):
        self.assertEqual(rust.chaos_problems(chaos_report(), 0, 2), [])
        measured = {"total": 0, "not_measured": 1, "reasons": [{"kind": "not measured", "reason": "x", "count": 1}]}
        self.assertEqual(rust.chaos_problems(chaos_report(not_scored=measured), 0, 2), [])
        for more in [{"workers": 3}, {"test_files_used": 0}, {"unreliable_tests": ["a"]}, {"partial": True}]:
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
        found = self.judged("survived", "caught", "caught")
        self.assertEqual({k: v for k, v in found.items() if v}, {"same": {"the same": 2}, "not_compiled": found["not_compiled"]})
        found = self.judged("caught", "not reached", "survived")
        self.assertEqual([m["place"] for m in found["only_chaos_caught"]], ["2:5"])
        self.assertEqual([m["place"] for m in found["only_chaos_missed"]], ["2:7"])

    def test_what_does_not_compile_for_cargo_mutants_is_told_with_the_verdict_of_chaos(self):
        for verdict in ("survived", "caught"):
            found = self.judged("survived", "caught", verdict)["not_compiled"]
            self.assertEqual([(m["place"], m["replacement"], m["chaos"]) for m in found], [("2:7", "a * b", verdict)])
        lacking = [{**m, "same_as": None, "how": "skipped: why"} for m in self.read()]
        self.assertEqual([m["chaos"] for m in rust.judged(lacking, [])["not_compiled"]], ["skipped: why"])

    def test_agreement_is_counted_for_each_exception(self):
        mutants = [{**m, "how": how} for m, how in zip(self.read(), ("the same", "x", "exception"))]
        chaos = [{**m, "verdict": v} for m, v in zip(LISTING["mutants"], ("survived", "caught", "caught"))]
        self.assertEqual(rust.judged(mutants, chaos)["same"], {"the same": 1, "exception": 1})

    def test_the_number_of_tests_is_compared_when_chaos_tells_it(self):
        ran = {"passed": 4, "ignored": 1}
        self.assertEqual(rust.tests_compared(ran, {"tests_used": 4})[0], None)
        self.assertIn("4 tests and Chaos 3", rust.tests_compared(ran, {"tests_used": 3})[0])
        problem, note = rust.tests_compared(ran, {"test_files_used": 4})
        self.assertEqual(problem, None)
        self.assertIn("NOT COMPARED", note)

    def test_what_the_report_of_chaos_does_not_tell_apart_is_unclear(self):
        chaos = [{"line": 1, "mutator": "a", "original": "b", "replacement": "c", "verdict": v} for v in ("survived", "caught", "caught")]
        found = rust.judged(self.read(), chaos)
        self.assertEqual((found["same"], len(found["unclear"])), ({}, 2))


class Thinning(unittest.TestCase):
    def test_tests_that_go_are_ignored_and_keep_their_line(self):
        thin, kept, left = rust.thin_source(SOURCE, 2)
        # One that is ignored already is no test that runs.
        self.assertEqual((kept, left), (["one", "three"], ["two", "five"]))
        self.assertEqual(thin.replace("#[ignore] #[test]", "#[test]"), SOURCE)
        self.assertEqual(thin.count("#[ignore] #[test]"), 2)
        self.assertEqual(rust.thin_source(SOURCE, 1)[0], SOURCE)

    def test_a_test_with_a_reason_to_be_ignored_does_not_run(self):
        source = '#[test] #[ignore = "slow"] fn a() {}\n#[ignore]\n#[test] fn b() {}\n#[test] fn c() {}'
        self.assertEqual(rust.thin_source(source, 2), (source, ["c"], []))

    def test_a_test_in_a_macro_is_none(self):
        source = "macro_rules! m { ($a:ident) => { #[test] fn $a() {} #[test] fn b() {} } }\n#[test] fn c() {}\n#[test] fn d() {}"
        self.assertEqual(rust.thin_source(source, 2)[1:], (["c"], ["d"]))

    def test_a_file_that_is_not_utf_8_stops_it(self):
        with tempfile.TemporaryDirectory() as folder:
            with open(os.path.join(folder, "a.rs"), "wb") as opened:
                opened.write(b"#[test] fn a() {} // \xff")
            with self.assertRaisesRegex(rust.SetupError, "a.rs"):
                rust.thin(folder, 2, "")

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
            rust.sandbox(argparse.Namespace(chaos=sys.executable, cargo_mutants=sys.executable, names=[]), self.enterContext(tempfile.TemporaryDirectory()))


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
    said["env"] = dict(os.environ)
    said["root"] = os.listdir("/")
    environs = [open("/proc/" + name + "/environ").read() for name in os.listdir("/proc") if name.isdigit()]
    said["leaks"] = sum("CLAUDE_TEST_TOKEN" in each for each in environs)
    # The disks of Windows are slow to walk. That they are there is wrong already.
    top = "/" if "mnt" not in said["root"] else "/mnt/wslg/run"
    look = "find " + top + " -path /proc -prune -o -type s -print 2>/dev/null"
    said["sockets"] = os.popen(look).read().split() if answers["look"] else None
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
json.dump(answers["listed"], open(out + "/mutants.json", "w"))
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

    def run_it(self, *options, report=None, outcomes=REPORT, code=2, version="27.1.0", listed=LISTED, look=False):
        report = report or chaos_report(LISTING["mutants"][0])
        chaos = self.program("chaos", CHAOS, listing=LISTING, report=report, project=self.project, secret=self.secret, look=look)
        mutants = self.program("cm", MUTANTS, outcomes=outcomes, code=code, version=version, listed=listed)
        command = [self.project, "src/lib.rs", "--chaos", chaos, "--cargo-mutants", mutants, "--out", self.out, "--runs", "1", *options]
        said = io.StringIO()
        with contextlib.redirect_stdout(said), contextlib.redirect_stderr(io.StringIO()):
            code = rust.main(command)
        name = next(each for each in os.listdir(self.out) if each.endswith(".json"))
        with open(os.path.join(self.out, name)) as opened:
            return code, said.getvalue(), json.load(opened)

    def test_a_whole_comparison(self):
        before = shared.listing(self.project)
        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/elsewhere", "CLAUDE_TEST_TOKEN": "a", "WSL_INTEROP": "b"}):
            code, text, result = self.run_it("--memory", "1000", look=True)
        self.assertEqual((code, result["counts"]), (0, True), text)
        self.assertEqual(shared.listing(self.project), before)
        self.assertEqual(result["groups"], {"only_cargo-mutants": [], "both": [1], "only_chaos": []})
        self.assertEqual(result["judged"]["same"], {"the same": 2})
        self.assertIn("4 passed, 1 ignored", text)
        self.assertIn("the same verdict: 2", text)
        self.assertIn("NOT COMPARED", text)
        self.assertRegex(text, r"do not compile for cargo-mutants: 1\n +Chaos says caught: 1\n +2:7 ")
        said = result["chaos_runs"][0]["report"]["said"]
        # Nothing outside of the trial folder was written, and nothing of the home or the network is there.
        self.assertFalse([name for name in said if name.startswith("/")])
        work = os.path.dirname(said["cwd"])
        # `LC_CTYPE` is from Python itself, `PWD` from bwrap.
        self.assertLessEqual(set(said["env"]), {*rust.GIVEN, *rust.OWN, "PWD", "LC_CTYPE"})
        self.assertLessEqual(set(said["root"]), {"usr", "etc", "bin", "sbin", "dev", "proc", "sys", "tmp", *(n for n in os.listdir("/") if n.startswith("lib")), "home"})
        self.assertEqual((said["sockets"], said["leaks"]), ([], 0))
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
        for more in [{"code": 4}, {"report": chaos_report(workers=3)}, {"outcomes": {**REPORT, "end_time": None}}, {"listed": [*LISTED, {}]}, {"report": chaos_report(tests_used=9)}]:
            shutil.rmtree(self.out, ignore_errors=True)
            code, text, result = self.run_it(**more)
            self.assertEqual((code, result["counts"]), (2, False), more)
            self.assertIn("DOES NOT COUNT", text)

    def test_fewer_workers_than_allowed_count_and_are_told(self):
        code, text, result = self.run_it(report=chaos_report(workers=1, fewer_workers_reason="too little memory"))
        self.assertEqual((code, result["counts"]), (0, True), text)
        self.assertIn("workers used: Chaos 1", text)
        self.assertIn("THE NUMBERS ARE NOT EQUAL", result["header"]["workers used"])
        self.assertIn("too little memory", text)
        self.assertNotIn("NOT EQUAL", self.run_it()[1])

    def test_a_change_that_only_chaos_misses_is_told(self):
        _, text, result = self.run_it(report=chaos_report(*LISTING["mutants"][:2]))
        self.assertEqual(len(result["judged"]["only_chaos_missed"]), 1)
        self.assertRegex(text, re.compile(r"cargo-mutants caught.*Chaos did not: 1\n.*2:7.*a \+ b.*a - b", re.S))

    def test_a_crate_that_is_not_fetched_stops_it(self):
        with open(os.path.join(self.project, "Cargo.toml"), "a") as opened:
            opened.write('[dependencies]\nno-such-crate-of-mine = "1"\n')
        with self.assertRaisesRegex(rust.SetupError, "cargo fetch"):
            self.run_it()

    def test_a_login_in_a_folder_that_is_visible_is_not(self):
        cargo = os.path.join(self.folder, "cargo")
        os.makedirs(os.path.join(cargo, "bin"))
        logins = [self.write(f"cargo/{name}", "token") for name in ("credentials.toml", "credentials")]
        args = argparse.Namespace(chaos=sys.executable, cargo_mutants=sys.executable, names=[self.project])
        work = os.path.join(self.folder, "w")
        os.mkdir(work)
        # `/etc` is visible, and stands for a home of cargo such as `/usr/local/cargo`.
        with mock.patch.dict(os.environ, {"CARGO_HOME": cargo}), mock.patch.object(rust, "VISIBLE", (*rust.VISIBLE, cargo)):
            command = [*rust.sandbox(args, work), "cat", *logins]
        done = shared.run_process(command, work, dict(os.environ))
        self.assertEqual((done[0], done[1]), (0, ""), done[2])

    def test_a_survivor_that_chaos_does_not_make_is_named(self):
        skipped = [{"mutator": "arithmetic", "start": 37, "end": 42, "line": 2, "reason": "why"}]
        outcomes = [OUTCOMES[0], outcome("CaughtMutant", mutant(*VALUE)), outcome("MissedMutant", mutant("BinaryOperator", 2, (7, 8), "-")), OUTCOMES[3]]
        with mock.patch.dict(LISTING, {"mutants": LISTING["mutants"][:1], "skipped": skipped}):
            _, text, _ = self.run_it(report=chaos_report(mutants=1, killed=1), outcomes={**REPORT, "outcomes": outcomes})
        self.assertRegex(text, r"Changes that Chaos does not test or make: 1\n +1 Survived: skipped: why\n +2:7 .*a \+ b.*a - b")

    def test_another_version_is_refused(self):
        with self.assertRaisesRegex(rust.SetupError, "27.1.0"):
            self.run_it(version="26.0.0")


if __name__ == "__main__":
    unittest.main()
