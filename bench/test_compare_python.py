"""Tests for the pure parts of compare_python.py. Run by `cargo test` through tests/bench.rs."""

import argparse
import ast
import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare_python as cp  # noqa: E402


def dump_line(operator, occurrence, start, end, test_outcome, output="", diff="", worker="normal"):
    item = {
        "job_id": f"{operator}{occurrence}",
        "mutations": [
            {
                "module_path": "/x/m.py",
                "operator_name": operator,
                "occurrence": occurrence,
                "start_pos": start,
                "end_pos": end,
                "definition_name": "f",
            }
        ],
    }
    result = None
    if test_outcome != "pending":
        result = {"worker_outcome": worker, "test_outcome": test_outcome, "output": output, "diff": diff}
    return json.dumps([item, result])


class ReadingResults(unittest.TestCase):
    def test_verdicts_counts_and_missing_results(self):
        text = "\n".join(
            [
                dump_line("a", 0, [3, 4], [3, 9], "killed", "FAILED"),
                dump_line("a", 1, [5, 4], [6, 9], "killed", "timeout"),
                dump_line("b", 0, [7, 4], [7, 9], "survived", diff="--- a/x\n+++ b/x\n@@ -1 +1 @@\n-x\n+y"),
                dump_line("b", 1, [8, 4], [8, 9], "pending"),
                dump_line("c", 0, [9, 4], [9, 9], None, worker="no-test"),
            ]
        )
        mutants = cp.parse_cosmic_dump(text)
        self.assertEqual(
            [m["verdict"] for m in mutants],
            ["killed", "timed_out", "survived", "missing", "other:no-test"],
        )
        counts = cp.cosmic_counts(mutants)
        self.assertEqual(
            (counts["tested"], counts["caught"], counts["survived"], counts["no_result"], counts["other"]),
            (3, 2, 1, 1, 2),
        )
        # The lines that name the copy's path are dropped, the change stays.
        self.assertEqual(mutants[2]["diff"], "@@ -1 +1 @@\n-x\n+y")
        self.assertTrue(any("no result" in p for p in cp.cosmic_problems(mutants)))

    def test_mutants_without_a_verdict_are_kept_apart_not_dropped(self):
        text = "\n".join(
            [
                dump_line("a", 0, [3, 4], [3, 9], "killed"),
                dump_line("a", 1, [4, 4], [4, 9], "incompetent", output="SyntaxError"),
                dump_line("a", 2, [5, 4], [5, 9], None, worker="exception"),
            ]
        )
        kinds = cp.undecided(cp.parse_cosmic_dump(text))
        self.assertEqual({k: len(v) for k, v in kinds.items()}, {"incompetent": 1, "other:exception": 1})
        self.assertEqual(kinds["incompetent"][0]["note"], "SyntaxError")

    def test_a_mutant_that_spans_lines_is_matched_by_its_start_line(self):
        mutants = cp.parse_cosmic_dump(dump_line("a", 0, [5, 4], [7, 9], "survived"))
        self.assertEqual((mutants[0]["line"], mutants[0]["end_line"]), (5, 7))


class ChaosReports(unittest.TestCase):
    def report(self, **changes):
        base = {
            "mutants": 20, "killed": 12, "timed_out": 1, "survived": 2, "not_reached": 1,
            "not_scored": {"total": 4, "reasons": [], "could_not_be_switched": 4, "not_measured": 0, "not_run": 0},
            "strings": False, "test_files_used": 2, "test_files_left_out": 0,
            "test_files_not_tried": 0, "no_test_loads_file": False, "partial": False,
            "stopped_at_time_limit": False, "workers": 1, "survivors_hidden": 0,
            "sandbox_left_behind": None, "survivors": [{"replacements": ["a", "b"]}], "not_reached_mutants": [{}],
        }  # fmt: skip
        return {**base, **changes}

    def test_counts_and_skipped_share(self):
        counts = cp.chaos_counts(self.report())
        # A not reached mutant had no test run for it, so it is not a tested one.
        self.assertEqual((counts["tested"], counts["tested_with_not_reached"]), (15, 16))
        self.assertEqual((counts["caught"], counts["survived"]), (13, 3))
        self.assertEqual(counts["skipped"], 4)
        self.assertAlmostEqual(counts["skipped_share"], 0.2)

    def test_an_entry_with_several_changes_is_several_survivors(self):
        entry = {"line": 3, "mutator": "number", "original": "1", "replacements": ["2", "0"], "hints": ["h"]}
        one_by_one = cp.each_survivor(self.report(survivors=[entry]))
        self.assertEqual([s["replacement"] for s in one_by_one], ["2", "0"])
        self.assertEqual([cp.chaos_survivor_id(s)[:2] for s in one_by_one], [(3, "number")] * 2)

    def test_counts_that_do_not_add_up_are_a_problem(self):
        problems = cp.chaos_problems(self.report(mutants=21), 2)
        self.assertTrue(any("add up" in p for p in problems), problems)

    def test_a_run_that_caught_nothing_does_not_count(self):
        problems = cp.chaos_problems(self.report(killed=0, timed_out=0, mutants=7), 2)
        self.assertTrue(any("nothing was caught" in p for p in problems), problems)
        survived = [{"key": "a#0", "line": 1, "verdict": "survived"}]
        self.assertTrue(any("nothing was caught" in p for p in cp.cosmic_problems(survived)))

    def test_a_good_run_has_no_problems(self):
        self.assertEqual(cp.chaos_problems(self.report(), 2), [])

    def test_partial_untried_and_wrong_file_counts_are_named(self):
        problems = cp.chaos_problems(self.report(partial=True, test_files_not_tried=1, test_files_used=1), 2)
        text = " ".join(problems)
        self.assertIn("partial", text)
        self.assertIn("not tried", text)
        self.assertIn("used 1 test files, 2 were given", text)


class Matching(unittest.TestCase):
    def test_line_groups(self):
        cosmic = [{"line": 2}, {"line": 8}, {"line": 12}]
        chaos = [{"line": 2}, {"line": 17}]
        self.assertEqual(
            cp.line_groups(cosmic, chaos),
            {
                "only_cosmic_ray": [8, 12],
                "cosmic_ray_survivor_chaos_not_reached": [],
                "both": [2],
                "only_chaos": [17],
            },
        )
        # A line Chaos calls not reached is its own group, not "only cosmic-ray".
        groups = cp.line_groups(cosmic, chaos, [{"line": 12}])
        self.assertEqual(groups["only_cosmic_ray"], [8])
        self.assertEqual(groups["cosmic_ray_survivor_chaos_not_reached"], [12])

    def test_side_by_side_and_the_change_of_a_diff(self):
        self.assertEqual(cp.diff_change("@@\n-    x > 10\n+    x >= 10\n"), "x > 10  =>  x >= 10")
        rows = cp.side_by_side(["aa", "b"], ["1", "2", "3"])
        self.assertEqual(rows, ["aa  |  1", "b   |  2", "    |  3"])

    def test_pytest_options_that_change_the_times_are_named(self):
        self.assertEqual(cp.pytest_option_warnings(["-q", "-p", "no:randomly"]), [])
        found = " ".join(cp.pytest_option_warnings(["--cov=pkg", "-n", "auto"]))
        self.assertIn("coverage", found)
        self.assertIn("parallel", found)
        self.assertIn("parallel", " ".join(cp.pytest_option_warnings([], "-nauto")))

    def test_zero_processes_is_not_parallel(self):
        for words in (["-n0"], ["-n", "0"], ["--numprocesses=0"], ["-n=0"], ["--numprocesses", "0"]):
            self.assertEqual(cp.pytest_option_warnings(words), [], words)
        for words in (["-n4"], ["-n", "2"], ["--numprocesses=auto"], ["-nauto"]):
            self.assertTrue(cp.pytest_option_warnings(words), words)

    def test_a_failing_probe_is_an_error_for_that_line_only(self):
        def boom():
            raise OSError("no folder")

        self.assertIn("OSError", cp.guarded_probe(boom)["error"])
        # A report without a key, and a partial one, are errors too.
        self.assertIn("KeyError", cp.guarded_probe(lambda: cp.summarize_probe({"partial": False, "stopped_at_time_limit": False}))["error"])
        partial = {"partial": True, "stopped_at_time_limit": False}
        self.assertIn("partial", cp.guarded_probe(lambda: cp.summarize_probe(partial))["error"])
        self.assertEqual(cp.guarded_probe(lambda: {"mutants": 1}), {"mutants": 1})
        self.assertEqual(cp.probe_failures({12: {"error": "x"}, 8: {"mutants": 3}, "20": {"error": "y"}}), [12, 20])

    def test_an_incomplete_result_still_renders_and_names_a_failed_probe(self):
        result = cp.compare([], [])
        result["incomplete"] = "interrupted after 0 Chaos and 0 cosmic-ray runs"
        result["line_probes"] = {7: {"error": "RuntimeError: boom"}}
        text = cp.render_text({}, result, [], [])
        self.assertIn("INCOMPLETE", text)
        self.assertIn("line 7 could not be judged", text)
    def test_verdicts_that_differ_between_runs_are_listed(self):
        def run(verdict):
            return [
                {"key": "a#0", "line": 3, "verdict": "killed"},
                {"key": "b#0", "line": 4, "verdict": verdict},
            ]

        found = cp.cosmic_differences([run("killed"), run("survived"), run("killed")])
        self.assertEqual(found, [{"key": "b#0", "line": 4, "verdicts": ["killed", "survived", "killed"]}])

        s = {"line": 1, "mutator": "number", "original": "1", "replacement": "2"}
        self.assertEqual(cp.chaos_differences([[s], [s], [s]]), [])
        self.assertEqual(cp.chaos_differences([[s], [], [s]])[0]["survivor_in_run"], [1, 0, 1])


class Numbers(unittest.TestCase):
    def test_middle_run_is_the_middle_by_total_time(self):
        runs = [{"seconds": 9.0, "id": "slow"}, {"seconds": 1.0, "id": "fast"}, {"seconds": 4.0, "id": "mid"}]
        self.assertEqual(cp.middle_run(runs)["id"], "mid")
        self.assertEqual(cp.middle_run(runs[:2])["id"], "fast")

    def test_ratio_is_cosmic_ray_over_chaos_per_mutant(self):
        slow = cp.per_mutant(30.0, 60)
        fast = cp.per_mutant(2.0, 20)
        self.assertAlmostEqual(cp.ratio(slow, fast), 5.0)
        self.assertIsNone(cp.ratio(slow, cp.per_mutant(2.0, 0)))


def slurp(path, mode="r"):
    with open(path, mode) as f:
        return f.read()


def test_names(source):
    """The test functions of a source as the rewriting counts them, for the checks below."""
    return [name for name, _ in cp.find_tests(ast.parse(source))]


SAMPLE = """\
import pytest

HELPER = 1; OTHER = 2


@pytest.fixture
def thing():
    return 1


def helper_not_a_test():
    return 2


def test_one():
    assert 1


@pytest.mark.parametrize(
    "x",
    [1, 2, 3],
)
def test_two(x):
    assert x


async def test_three():
    assert 3


class TestBox:
    value = 5

    def test_four(self):
        assert 4

    @staticmethod
    def test_five():
        assert 5


def test_six(): return 6; x = 1


if HELPER:
    def test_seven():
        assert 7
"""


class KeepEvery(unittest.TestCase):
    def thin(self, source, n):
        data = source.encode() if isinstance(source, str) else source
        new, kept, left = cp.thin_source(data, n)
        # The result must parse and hold exactly the tests that stay.
        self.assertEqual(test_names(new.decode("utf-8-sig")), kept)
        return new.decode("utf-8-sig"), kept, left

    def test_all_seven_are_found_in_file_order_and_nested_helpers_are_not(self):
        self.assertEqual(
            test_names(SAMPLE),
            ["test_one", "test_two", "test_three", "TestBox.test_four", "TestBox.test_five", "test_six", "test_seven"],
        )
        nested = "def test_a():\n    def test_inner():\n        pass\n"
        self.assertEqual(test_names(nested), ["test_a"])

    def test_one_keeps_everything_byte_for_byte(self):
        new, kept, left = cp.thin_source(SAMPLE.encode(), 1)
        self.assertEqual(new, SAMPLE.encode())
        self.assertEqual(len(kept), 7)
        self.assertEqual(left, [])

    def test_two_keeps_the_first_third_fifth_and_so_on(self):
        text, kept, left = self.thin(SAMPLE, 2)
        self.assertEqual(kept, ["test_one", "test_three", "TestBox.test_five", "test_seven"])
        self.assertEqual(left, ["test_two", "TestBox.test_four", "test_six"])
        # Everything that is not a test function stays, also the line with two statements.
        for keep in ("import pytest", "HELPER = 1; OTHER = 2", "def thing():", "def helper_not_a_test():", "value = 5"):
            self.assertIn(keep, text)
        # A removed function takes its decorators, also over several lines.
        self.assertNotIn("parametrize", text)
        self.assertNotIn("[1, 2, 3]", text)
        self.assertNotIn("test_six", text)

    def test_three_keeps_the_first_fourth_and_seventh(self):
        _, kept, left = self.thin(SAMPLE, 3)
        self.assertEqual(kept, ["test_one", "TestBox.test_four", "test_seven"])
        self.assertEqual(len(left), 4)

    def test_a_parametrized_function_counts_as_one(self):
        source = "import pytest\n@pytest.mark.parametrize('x', range(50))\ndef test_a(x): pass\ndef test_b(): pass\n"
        self.assertEqual(self.thin(source, 2)[1:], (["test_a"], ["test_b"]))

    def test_a_class_without_a_body_gets_pass(self):
        source = "def test_a():\n    pass\n\nclass TestC:\n    @staticmethod\n    def test_b():\n        pass\n"
        text, kept, _ = self.thin(source, 2)
        self.assertEqual(kept, ["test_a"])
        self.assertIn("class TestC:\n    pass\n", text)

    def test_a_block_under_if_that_loses_all_its_tests_gets_pass(self):
        source = "def test_a(): pass\nif True:\n    def test_b(): pass\n    def test_c(): pass\nelse:\n    def test_d(): pass\n"
        text, kept, _ = self.thin(source, 4)
        self.assertEqual(kept, ["test_a"])
        self.assertEqual(text.count("pass"), 3)
        self.assertEqual(text, "def test_a(): pass\nif True:\n    pass\nelse:\n    pass\n")

    def test_a_whole_file_without_tests_left_still_parses(self):
        text, kept, left = self.thin("def test_a(): pass\ndef test_b(): pass\nX = 1\n", 2)
        self.assertEqual((kept, left), (["test_a"], ["test_b"]))
        self.assertIn("X = 1", text)

    def test_byte_order_mark_and_crlf_are_kept(self):
        raw = SAMPLE.replace("\n", "\r\n").encode()
        new, kept, left = cp.thin_source(b"\xef\xbb\xbf" + raw, 2)
        self.assertTrue(new.startswith(b"\xef\xbb\xbf"))
        self.assertNotIn(b"\n", new.replace(b"\r\n", b""))
        self.assertEqual(len(kept), 4)
        self.assertEqual(len(left), 3)
        self.assertEqual(test_names(new.decode("utf-8-sig")), kept)

    def test_a_form_feed_and_a_lone_carriage_return_do_not_shift_the_lines(self):
        source = "def test_a(): pass\n\x0c\ndef test_b():\r    pass\rdef test_c(): pass\n"
        _, kept, left = self.thin(source, 2)
        self.assertEqual((kept, left), (["test_a", "test_c"], ["test_b"]))

    def test_a_file_without_a_final_newline_works(self):
        text, kept, _ = self.thin("def test_a(): pass\ndef test_b():\n    assert 1", 2)
        self.assertEqual((kept, text), (["test_a"], "def test_a(): pass\n"))

    def test_a_file_that_cannot_be_rewritten_safely_stops(self):
        for bad in (
            b"def test_a(:\n",
            b"# -*- coding: latin-1 -*-\ndef test_a(): pass\ndef test_b(): pass\n",
            b"def test_a(): pass  # \xff\n",
        ):
            with self.assertRaises(cp.SetupError, msg=bad):
                cp.thin_source(bad, 2)

    def test_per_file_counting_and_nothing_is_written_without_asking(self):
        with tempfile.TemporaryDirectory() as root:
            for name in ("a.py", "b.py"):
                with open(os.path.join(root, name), "w") as f:
                    f.write("def test_x(): pass\ndef test_y(): pass\ndef test_z(): pass\n")
            chosen = cp.thin_tests(root, ["a.py", "b.py"], 2, write=False)
            self.assertEqual(chosen["a.py"]["kept"], ["test_x", "test_z"])
            self.assertEqual(chosen["b.py"]["kept"], ["test_x", "test_z"])
            self.assertEqual(chosen["b.py"]["total"], 3)
            self.assertIn("test_y", slurp(os.path.join(root, "a.py")))
            cp.thin_tests(root, ["a.py"], 2, write=True)
            self.assertNotIn("test_y", slurp(os.path.join(root, "a.py")))
            self.assertIn("test_y", slurp(os.path.join(root, "b.py")))

    def test_a_folder_is_refused_together_with_n_above_one(self):
        with tempfile.TemporaryDirectory() as root:
            os.mkdir(os.path.join(root, "tests"))
            with self.assertRaises(cp.SetupError) as caught:
                cp.thin_tests(root, ["tests"], 2, write=False)
            self.assertIn("folder", str(caught.exception))

    def test_a_symlink_is_never_written_through(self):
        with tempfile.TemporaryDirectory() as root:
            real = os.path.join(root, "real.py")
            with open(real, "w") as f:
                f.write("def test_a(): pass\ndef test_b(): pass\n")
            os.symlink(real, os.path.join(root, "link.py"))
            with self.assertRaises(cp.SetupError):
                cp.thin_tests(root, ["link.py"], 2, write=True)
            self.assertIn("test_b", slurp(real))

    def test_the_option_is_checked_on_the_command_line(self):
        with tempfile.TemporaryDirectory() as root:
            os.mkdir(os.path.join(root, "tests"))
            for name in ("m.py", "tests/test_a.py"):
                open(os.path.join(root, name), "w").close()
            base = [root, "m.py", "--chaos", "c", "--python", "p", "--out", "o"]
            self.assertEqual(cp.parse_args([*base, "--tests", "tests/test_a.py"]).keep_every, 1)
            self.assertEqual(cp.parse_args([*base, "--tests", "tests/test_a.py", "--keep-every", "3"]).keep_every, 3)
            for extra in (["--keep-every", "0", "--tests", "tests/test_a.py"], ["--keep-every", "2", "--tests", "tests"]):
                with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()) as err:
                    cp.parse_args([*base, *extra])
                self.assertIn("--keep-every", err.getvalue())
            # A folder is fine while all tests are kept.
            cp.parse_args([*base, "--tests", "tests"])

    def test_both_tools_get_the_same_file_and_the_project_is_untouched(self):
        with tempfile.TemporaryDirectory() as root:
            project = os.path.join(root, "project")
            os.makedirs(os.path.join(project, "tests"))
            with open(os.path.join(project, "m.py"), "w") as f:
                f.write("X = 1\n")
            original = SAMPLE.replace("\n", "\r\n").encode()
            with open(os.path.join(project, "tests", "test_m.py"), "wb") as f:
                f.write(original)
            args = argparse.Namespace(project=project, file="m.py", tests=["tests/test_m.py"], keep_every=2)
            work = os.path.join(root, "work")
            os.mkdir(work)
            one = cp.new_copy(args, work, "k", False)
            two = cp.new_copy(args, work, "r", False)
            read = lambda d: slurp(os.path.join(d, "tests", "test_m.py"), "rb")  # noqa: E731
            self.assertEqual(read(one), read(two))
            self.assertNotEqual(read(one), original)
            self.assertEqual(slurp(os.path.join(project, "tests", "test_m.py"), "rb"), original)

    def test_a_link_out_of_the_project_is_refused_before_anything_is_written(self):
        writes = "#!/bin/sh\nfor file in pkg/m.py chaos.toml tests/test_m.py .pytest_cache; do echo written >> $file; done\nexit 1\n"
        for linked in (None, "pkg", "pkg/m.py", "chaos.toml", "tests", "tests/test_m.py"):
            for relative in (False, True):
                for use_git in (False, True):
                    with self.subTest(linked=linked, relative=relative, git=use_git), tempfile.TemporaryDirectory() as top:
                        top = os.path.realpath(top)
                        project, work, tool = (os.path.join(top, name) for name in ("p", "work", "tool"))
                        files = {"pkg/m.py": "X = 1\n", "tests/test_m.py": SAMPLE, "chaos.toml": "workers = 9\n"}
                        files = {os.path.join(project, name): text for name, text in files.items()}
                        for path, text in {**files, tool: writes}.items():
                            os.makedirs(os.path.dirname(path), exist_ok=True)
                            with open(path, "w") as f:
                                f.write(text)
                        os.chmod(tool, 0o755)
                        os.mkdir(work)
                        if linked:
                            path, real = os.path.join(project, linked), os.path.join(top, "real")
                            os.rename(path, real)
                            os.symlink(os.path.relpath(real, os.path.dirname(path)) if relative else real, path)
                        if use_git:
                            for command in (["init", "-q"], ["add", "-A"]):
                                subprocess.run(["git", "-C", project, *command], check=True, capture_output=True)
                        args = argparse.Namespace(
                            project=project, file="pkg/m.py", tests=["tests/test_m.py"], keep_every=1, names=[project],
                            chaos=tool, cosmic_ray=tool, python=sys.executable,
                        )  # fmt: skip
                        for run in (lambda: cp.run_chaos(args, work, use_git), lambda: cp.run_cosmic(args, work, use_git, False)):
                            if linked:
                                with self.assertRaisesRegex(cp.SetupError, f"`{linked}` is a link .* leads out of the copy"):
                                    run()
                            else:
                                self.assertTrue(run()["problems"])
                        self.assertEqual({path: slurp(path) for path in files}, files)

    def test_a_file_outside_of_the_project_is_refused(self):
        with tempfile.TemporaryDirectory() as root:
            root = os.path.realpath(root)
            project = os.path.join(root, "p")
            os.makedirs(os.path.join(project, "pkg"))
            for name in ("m.py", "p/pkg/m.py", "p/test_m.py"):
                open(os.path.join(root, name), "w").close()
            base = [project, "--tests", "test_m.py", "--python", "x", "--chaos", "x", "--out", "x"]
            up = "pkg" + "/.." * 20
            for file in (f"{up}{root}/m.py", "pkg/../../m.py", "../m.py", f"{root}/m.py", "pkg/.."):
                with self.assertRaises(SystemExit, msg=file), contextlib.redirect_stderr(io.StringIO()):
                    cp.parse_args([base[0], file, *base[1:]])
            for file in ("pkg/m.py", "pkg/../pkg/m.py", f"{project}/pkg/m.py"):
                self.assertEqual(cp.parse_args([base[0], file, *base[1:]]).file, "pkg/m.py")

    def test_the_tools_get_nothing_that_names_the_project(self):
        mine = {
            "PWD": "/w/p/sub", "OLDPWD": "/x", "INIT_CWD": "/x", "npm_config_x": "1", "VIRTUAL_ENV": "/v",
            "PATH": "/w/p/node_modules/.bin:/usr/bin:/w/p:/w/pp/bin", "PYTHONPATH": "/w/p/src", "NODE_PATH": "/a:/w/p/b",
            "SOME_OPTION": "--require=/w/p/x.js", "A_URL": "file:///w/p", "B": "/w/pp", "C": "w/p", "LINKED": "/link/x", "GIT_DIR": "/g",
        }  # fmt: skip
        env, left_out = cp.tool_env(["/w/p", "/link"], "/copy", mine)
        self.assertEqual(
            env, {"PWD": "/copy", "PATH": "/usr/bin:/w/pp/bin", "NODE_PATH": "/a", "B": "/w/pp", "C": "w/p"}
        )
        self.assertEqual(left_out, sorted(set(mine) - {"PWD", "B", "C"}))

    def test_every_change_of_the_project_is_seen(self):
        with tempfile.TemporaryDirectory() as root:
            def write(name, text="x"):
                os.makedirs(os.path.dirname(os.path.join(root, name)), exist_ok=True)
                with open(os.path.join(root, name), "w") as f:
                    f.write(text)

            names = ("a", "b", "c", "mode", "gone", "node_modules/x/y", ".venv/z", ".git/HEAD", "sub/.git/HEAD", "out/r", "e/f")
            for name in names:
                write(name)
            os.symlink("a", os.path.join(root, "link"))
            skip = [os.path.join(root, "out")]
            before = cp.listing(root, skip)
            self.assertEqual(cp.changed(before, cp.listing(root, skip)), [])
            stat = os.stat(os.path.join(root, "c"))
            time.sleep(0.02)
            write("b", "yy")
            write("c", "z")
            os.utime(os.path.join(root, "c"), ns=(stat.st_atime_ns, stat.st_mtime_ns))
            write("node_modules/x/y", "z")
            write(".venv/z", "zz")
            write(".git/HEAD", "zz")
            write("sub/.git/HEAD", "zz")
            write("out/r", "zz")
            write("new/n")
            os.chmod(os.path.join(root, "mode"), 0o600)
            os.remove(os.path.join(root, "gone"))
            os.remove(os.path.join(root, "link"))
            os.symlink("b", os.path.join(root, "link"))
            write("e/h")
            os.remove(os.path.join(root, "e/h"))
            self.assertEqual(
                cp.changed(before, cp.listing(root, skip)),
                [".venv/z", "b", "c", "e", "gone", "link", "mode", "new/n", "node_modules/x/y"],
            )

    def test_a_copy_that_is_not_writable_is_removed_too(self):
        with tempfile.TemporaryDirectory() as root:
            copy, outside = os.path.join(root, "copy"), os.path.join(root, "outside")
            os.makedirs(os.path.join(copy, "a/b"))
            os.mkdir(outside, 0o500)
            open(os.path.join(copy, "a/b/c"), "w").close()
            os.symlink(outside, os.path.join(copy, "a/link"))
            for name in ("a/b", "a", ""):
                os.chmod(os.path.join(copy, name), 0o500)
            with contextlib.redirect_stderr(io.StringIO()) as said:
                cp.remove(copy)
            self.assertEqual((os.path.lexists(copy), said.getvalue()), (False, ""))
            self.assertEqual(os.stat(outside).st_mode & 0o777, 0o500)
            # Already gone is fine.
            cp.remove(copy)
            os.mkdir(copy)
            with mock.patch.object(cp.shutil, "rmtree"), contextlib.redirect_stderr(io.StringIO()) as said:
                cp.remove(copy)
            self.assertIn(f"{copy} could not be removed", said.getvalue())

    def test_a_file_is_written_in_the_place_of_a_link(self):
        with tempfile.TemporaryDirectory() as root:
            for name in ("a", "b"):
                with open(os.path.join(root, name), "w") as f:
                    f.write(name)
            os.symlink("a", os.path.join(root, "link"))
            cp.write_file(root, os.path.join(root, "link"), "new")
            self.assertEqual([slurp(os.path.join(root, name)) for name in ("a", "link")], ["a", "new"])

    def test_tools_that_write_in_the_project_are_noticed(self):
        # By `PWD` they reach their copy. A path that a project names itself cannot be stopped.
        for away in (None, "new"):
            with self.subTest(away=away), tempfile.TemporaryDirectory(dir="/tmp") as top:
                top = os.path.realpath(top)
                project, tool = os.path.join(top, "p"), os.path.join(top, "tool")
                os.makedirs(project)
                script = "#!/bin/sh\n[ $1 = --version ] && echo 8.9.0 && exit\necho x >> $PWD/written\n"
                script += f"echo x >> {project}/{away}\n" if away else ""
                for path, text in {f"{project}/m.py": "X = 1\n", f"{project}/test_m.py": SAMPLE, tool: script + "exit 1\n"}.items():
                    with open(path, "w") as f:
                        f.write(text)
                os.chmod(tool, 0o755)
                info = {"addopts": [], "env_addopts": "", "error": None, "plugins": {}, "warnings": []}
                arguments = [project, "m.py", "--tests", "test_m.py", "--python", sys.executable, "--chaos", tool]
                arguments += ["--cosmic-ray", tool, "--out", f"{top}/out", "--runs", "1", "--tmp-base", "/tmp"]
                said = io.StringIO()
                with mock.patch.dict(os.environ, {"PWD": project}), mock.patch.object(cp, "probe_pytest", return_value=info):
                    with contextlib.redirect_stdout(said), contextlib.redirect_stderr(io.StringIO()):
                        self.assertEqual(cp.main(arguments), 2)
                self.assertEqual(sorted(os.listdir(project)), sorted(filter(None, ["m.py", "test_m.py", away])))
                self.assertEqual("the project was changed: new" in said.getvalue(), bool(away), said.getvalue())

    def test_header_banner_and_file_name(self):
        selection = {"tests/a.py": {"total": 5, "kept": ["test_a", "T.test_c"], "left_out": ["test_b", "T.test_d", "test_e"]}}
        lines = cp.selection_header(2, selection)
        self.assertEqual(lines["keep every"], 2)
        self.assertEqual(lines["test functions kept"], "tests/a.py 2 of 5")
        self.assertEqual(lines["test functions left out"], "tests/a.py: test_b, T.test_d, test_e")
        self.assertEqual(cp.selection_header(1, selection), {})

        result = cp.compare([], [])
        result.update(cp.keep_fields(2, selection))
        self.assertTrue(result["counts"])
        self.assertFalse(result["speed_counts"])
        text = cp.render_text(lines, result, [], [])
        self.assertIn("tests were left out on purpose", text)
        self.assertIn("do not count for the speed target", text)
        self.assertIn("lines still count", text)
        self.assertNotIn("DOES NOT COUNT", text)
        plain = cp.compare([], [])
        plain.update(cp.keep_fields(1, {}))
        self.assertTrue(plain["speed_counts"])
        self.assertNotIn("left out on purpose", cp.render_text({}, plain, [], []))

        data = cp.json_ready(result, lines, [], [])
        self.assertEqual(data["header"]["test functions kept"], "tests/a.py 2 of 5")
        self.assertEqual(data["keep_every"], 2)
        self.assertEqual(data["test_selection"]["tests/a.py"]["left_out"], ["test_b", "T.test_d", "test_e"])

        self.assertEqual(cp.result_base("/o", "pkg/mod.py", "S", 1), "/o/compare-mod-S")
        self.assertEqual(cp.result_base("/o", "pkg/mod.py", "S", 2), "/o/compare-mod-keep2-S")


if __name__ == "__main__":
    unittest.main()
