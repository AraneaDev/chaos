"""Tests for the parts of compare_typescript.py that need neither Stryker nor Chaos, and for
leaving out tests, which needs Node. Run by `cargo test` through tests/bench.rs."""

import os
import sys
import tempfile
import types
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare_typescript as compare  # noqa: E402


def stryker(line, verdict="Survived", **more):
    base = {"line": line, "column": 1, "end_line": line, "end_column": 3, "mutator": "M", "original": "a", "replacement": "b"}
    return {**base, "verdict": verdict, "seconds": None, **more}


def chaos(line, verdict="survived", **more):
    return {"line": line, "mutator": "call", "original": "a", "replacement": "b", "function": "f", "verdict": verdict, **more}


class ReadingStryker(unittest.TestCase):
    def report(self, *mutants, tests=("a.test.ts",)):
        place = {"start": {"line": 2, "column": 5}, "end": {"line": 3, "column": 4}}
        return {
            "files": {"a.ts": {"mutants": [{"mutatorName": "M", "location": place, **m} for m in mutants]}},
            "testFiles": {name: {"tests": [{"id": "0"}]} for name in tests},
        }

    def test_mutants_have_their_place_verdict_and_time(self):
        report = self.report({"status": "Killed", "duration": 1500, "replacement": "c"}, {"status": "Ignored"})
        (mutant,) = compare.with_original(compare.stryker_mutants(report, "a.ts"), "x\r\ny = a +\r\n  b;\r\n")
        self.assertEqual((mutant["line"], mutant["verdict"], mutant["seconds"]), (2, "Killed", 1.5))
        self.assertEqual((mutant["original"], mutant["replacement"]), ("a + b", "c"))

    def test_what_has_no_verdict_is_counted_apart(self):
        mutants = [stryker(1, v) for v in ("Killed", "Timeout", "Survived", "NoCoverage", "RuntimeError")]
        counts = compare.stryker_counts(mutants)
        self.assertEqual((counts["caught"], counts["survived"], counts["tested"]), (2, 2, 3))
        self.assertEqual(counts["other"], {"RuntimeError": 1})

    def problems(self, *verdicts, tests=("a.test.ts",), given=("a.test.ts",), log=""):
        report = self.report(tests=tests)
        return compare.stryker_problems(report, [stryker(1, v) for v in verdicts], list(given), log)

    def test_a_run_that_does_not_count_says_why(self):
        self.assertEqual(self.problems("Killed"), [])
        self.assertIn("did not use", self.problems("Killed", tests=())[0])
        self.assertIn("also used", self.problems("Killed", tests=("a.test.ts", "b.test.ts"))[0])
        self.assertIn("no mutants", self.problems()[0])
        self.assertIn("caught nothing", self.problems("Survived")[0])
        self.assertIn("no result", self.problems("Killed", "Pending")[0])
        log = "WARN Child process [pid 5] exited unexpectedly with exit code null (SIGKILL). "
        self.assertEqual(self.problems("Killed", log=log), ["a process of Stryker was stopped by SIGKILL"])
        # It stops by itself in some mutants.
        log = "exited unexpectedly with exit code 1 (without signal)."
        self.assertEqual(self.problems("Killed", log=log), [])

    def test_the_end_of_a_tool(self):
        self.assertIsNone(compare.exit_problem("chaos", 0, ""))
        self.assertEqual(compare.exit_problem("chaos", -9, ""), "chaos was stopped by SIGKILL")
        self.assertIn("exited with 1: no", compare.exit_problem("chaos", 1, "no\n"))
        self.assertEqual(compare.exit_problem("Stryker", 1, "INFO a\nERROR b"), "Stryker exited with 1: ERROR b")


class ReadingChaos(unittest.TestCase):
    def verdicts(self, killed, survivors, not_reached, listed):
        def entry(line, text):
            return {"line": line, "mutator": "call", "original": "a", "replacement": text, "function": "f"}

        report = {
            "killed": killed,
            "timed_out": 0,
            "survivors": [{**entry(1, ""), "replacements": survivors}],
            "not_reached_mutants": [entry(2, text) for text in not_reached],
        }
        listing = {"mutants": [entry(*each) for each in listed]}
        return [m["verdict"] for m in compare.chaos_verdicts(listing, report)]

    def test_every_listed_mutant_gets_a_verdict(self):
        listed = [(1, "b"), (1, "c"), (2, "b"), (3, "b")]
        self.assertEqual(self.verdicts(2, ["c"], ["b"], listed), ["caught", "survived", "not reached", "caught"])
        # One of two was not measured, and the report does not say which.
        self.assertEqual(self.verdicts(1, ["c"], ["b"], listed)[0], "caught or not measured")

    def test_a_test_that_failed_in_the_first_run_is_a_problem(self):
        def entry(text):
            return {"line": 1, "mutator": "call", "original": "a", "replacements": [text]}

        report = {
            "partial": False, "stopped_at_time_limit": False, "test_files_not_tried": 0, "test_files_left_out": 0,
            "no_test_loads_file": False, "test_files_used": 2, "workers": 2, "strings": False, "survivors_hidden": 0,
            "sandbox_left_behind": None, "survivors": [entry("b")], "survived": 1, "not_reached": 0, "killed": 1,
            "timed_out": 0, "not_scored": {"total": 0}, "mutants": 2, "unreliable_tests": [], "notes": ["A note."],
        }  # fmt: skip
        self.assertEqual(compare.chaos_problems(report, 2, 2), [])
        self.assertEqual(compare.chaos_problems(report, 2, 1), ["Chaos used 2 workers, not 1"])
        self.assertIn("used 2 test files, 3 were given", compare.chaos_problems(report, 3, 2)[0])
        note = f"These {compare.FAILED}, so their results are not used: a."
        (problem,) = compare.chaos_problems({**report, "notes": [note]}, 2, 2)
        self.assertIn("did not use every test", problem)
        self.assertIn("unreliable", compare.chaos_problems({**report, "unreliable_tests": ["a"]}, 2, 2)[0])
        with open(os.path.join(compare.HERE, "../src/typescript/schedule/first_run.rs")) as opened:
            self.assertIn(compare.FAILED, opened.read())

    def test_two_of_the_same_are_two(self):
        self.assertEqual(self.verdicts(1, ["b"], [], [(1, "b"), (1, "b")]), ["survived", "caught"])


class Comparing(unittest.TestCase):
    def test_lines_are_grouped_by_who_missed_something(self):
        groups = compare.line_groups(
            [stryker(1), stryker(2, "NoCoverage"), stryker(3, "Killed"), stryker(5, "RuntimeError")],
            [chaos(2), chaos(3, "not reached"), chaos(1, "caught"), chaos(4, "caught or not measured")],
        )
        self.assertEqual(groups, {"only_stryker": [1], "both": [2], "only_chaos": [3]})

    def test_what_chaos_missed_further_on_in_a_mutant_is_shown(self):
        there = [chaos(1), chaos(2), chaos(3, "caught"), chaos(4, "not reached"), chaos(5)]
        missed, others = compare.inside(stryker(1, end_line=4), there)
        self.assertEqual(([m["line"] for m in missed], others), ([2, 4], 1))

    def test_other_verdicts_in_other_runs_are_found(self):
        runs = [[stryker(1), stryker(2)], [stryker(1, "Killed"), stryker(2)]]
        (found,) = compare.differences(runs, compare.stryker_id)
        self.assertEqual((found["mutant"][0], found["verdicts"]), (1, ["Survived", "Killed"]))

    def test_a_run_with_a_problem_makes_the_result_not_count(self):
        counts = {"mutants": 1, "tested": 1, "caught": 0, "timed_out": 0, "survived": 1, "not_reached": 0, "other": 0}
        good = {"seconds": 2.0, "problems": [], "counts": counts}
        of_chaos = [{**good, "mutants": [chaos(1)]}]
        result = compare.compare(of_chaos, [{**good, "seconds": 4.0, "mutants": [stryker(1), stryker(7)]}])
        self.assertTrue(result["counts"])
        self.assertEqual(result["time_of_chaos_to_stryker"], 0.5)
        text = compare.render({}, result, [], [])
        self.assertIn("Only Stryker has a survivor: 1 lines\n  line 7", text)
        bad = [{"seconds": 1.0, "problems": ["it was stopped"]}]
        result = compare.compare(of_chaos, bad)
        self.assertFalse(result["counts"])
        self.assertIn("DOES NOT COUNT", compare.render({}, result, of_chaos, bad))


class Copying(unittest.TestCase):
    def test_the_packages_are_copied_and_the_package_of_a_file_is_found(self):
        with tempfile.TemporaryDirectory() as top:
            top = os.path.realpath(top)
            project = os.path.join(top, "p")
            for file, text in {
                "package.json": "{}",
                "node_modules/vitest/package.json": '{"version": "5.1.2"}',
                "node_modules/.vite/x": "",
                "packages/a/package.json": "{}",
                "packages/a/src/a.ts": "",
                "packages/a/node_modules/b/index.js": "1",
            }.items():
                path = os.path.join(project, file)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w") as opened:
                    opened.write(text)
            self.assertEqual(compare.package_folder(project, "packages/a/src/a.ts"), "packages/a")
            self.assertEqual(compare.package_folder(project, "b.ts"), "")
            dest = os.path.join(top, "c")
            compare.copy_packages(project, dest)
            self.assertTrue(os.path.isfile(os.path.join(dest, "packages/a/node_modules/b/index.js")))
            self.assertFalse(os.path.exists(os.path.join(dest, "node_modules/.vite")))
            self.assertEqual(compare.vitest_version(compare.vitest_folder(dest, "packages/a")), "5.1.2")
            with self.assertRaises(compare.SetupError):
                compare.package_folder(os.path.join(project, "node_modules/vitest/.."), "x.ts")


class LeavingOutTests(unittest.TestCase):
    def thin(self, source, keep_every=2, name="a.test.ts"):
        with tempfile.TemporaryDirectory() as top:
            top = os.path.realpath(top)
            path = os.path.join(top, name)
            with open(path, "wb") as opened:
                opened.write(source.encode())
            args = types.SimpleNamespace(tests=[name], keep_every=keep_every)
            chosen = compare.thin(args, top, write=True)[name]
            with open(path, "rb") as opened:
                return opened.read().decode(), chosen["kept"], chosen["left_out"]

    def test_every_nth_test_stays_also_in_a_describe(self):
        source = "test('a', f);\ndescribe('d', () => {\n  it('b', () => {\n    g();\n  });\n  it('c', f);\n});\nit('e', f)\n"
        text, kept, left = self.thin(source)
        self.assertEqual((kept, left), (["a", "d > c"], ["d > b", "e"]))
        self.assertEqual(text, "test('a', f);\ndescribe('d', () => {\n  void 0\n\n;\n  it('c', f);\n});\nvoid 0\n")
        self.assertEqual(self.thin(source, 3)[1], ["a", "e"])

    def test_the_variants_of_a_test_are_tests(self):
        for variant in [
            "it.only('b', f)",
            "test.concurrent.each([1, 2])('b', f)",
            "it.each`a\n${1}`('b', f)",
            "test.for([1])('b', f)",
            "it.skipIf(x)('b', f)",
            "test.runIf(x).each([1])('b', f)",
            "it.fails('b', f)",
            "t('b', f)",
            "mine('b', f)",
            "v.test('b', f)",
        ]:
            before = (
                "import { test as t } from 'vitest';\nimport * as v from 'vitest';\n"
                "const mine = test.extend({ a: 1 }).extend({});\nit('a', f);\n"
            )
            text, kept, left = self.thin(f"{before}{variant};\n")
            self.assertEqual((kept, left), (["a"], ["b"]), variant)
            self.assertEqual(text, before + "void 0" + "\n" * variant.count("\n") + ";\n")

    def test_what_is_no_test_or_does_not_run_stays(self):
        source = "a.it('x', f); test.beforeEach(f); it.skip('y', f); it.todo('z'); it('b', () => { it('c', f); }); fit;\n"
        self.assertEqual(self.thin(source), (source, ["b"], []))

    def test_a_describe_without_tests_goes_as_well(self):
        source = "it('a', f);\ndescribe('d', () => {\n  describe('e', () => { it('b', f); });\n});\nit('c', f);\n"
        text, kept, _ = self.thin(source)
        self.assertEqual((text, kept), ("it('a', f);\nvoid 0\n\n;\nit('c', f);\n", ["a", "c"]))
        source = "it('a', f); describe('d', () => { it('b', f); it.todo('c'); });\n"
        self.assertEqual(self.thin(source)[0], "it('a', f); describe('d', () => { void 0; it.todo('c'); });\n")

    def test_tests_that_a_loop_or_a_function_makes(self):
        source = "it('a', f);\nfor (const x of y) it(x, f);\ny.forEach((x) => it(`${x}`, f));\ny && it('d', f);\n"
        text, kept, _ = self.thin(source, 9)
        self.assertEqual(text, "it('a', f);\nfor (const x of y) void 0;\ny.forEach((x) => void 0);\ny && void 0;\n")
        self.assertEqual(kept, ["a"])

    def test_a_test_whose_value_is_used_is_refused(self):
        with self.assertRaisesRegex(compare.SetupError, "line 2: the value of the test `b` is used"):
            self.thin("it('a', f);\nconst x = it('b', f);\n")
        with self.assertRaisesRegex(compare.SetupError, "a.test.ts: "):
            self.thin("it('a', ;")

    def test_scripts_and_jsx_are_read(self):
        source = "it('a', () => <b>{é}</b>); it('b', f);\r\n"
        self.assertEqual(self.thin(source, name="a.test.jsx")[0], "it('a', () => <b>{é}</b>); void 0;\r\n")
        self.assertEqual(self.thin("\ufeffit('a', <T>(x: T) => x); it('b', f);")[1], ["a"])


if __name__ == "__main__":
    unittest.main()
