"""Tests for the pure parts of compare_python.py. Run by `cargo test` through tests/bench.rs."""

import json
import os
import sys
import unittest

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
            "sandbox_left_behind": None, "survivors": [{}, {}], "not_reached_mutants": [{}],
        }  # fmt: skip
        return {**base, **changes}

    def test_counts_and_skipped_share(self):
        counts = cp.chaos_counts(self.report())
        # A not reached mutant had no test run for it, so it is not a tested one.
        self.assertEqual((counts["tested"], counts["tested_with_not_reached"]), (15, 16))
        self.assertEqual((counts["caught"], counts["survived"]), (13, 3))
        self.assertEqual(counts["skipped"], 4)
        self.assertAlmostEqual(counts["skipped_share"], 0.2)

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


if __name__ == "__main__":
    unittest.main()
