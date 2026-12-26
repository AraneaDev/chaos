"""Tests for compare_php.py: reading what Infection and Chaos report, and what is written for
them. The tools are not run. Run with `python3 -m unittest discover -s bench`. Leaving tests out
needs PHP and a parser, see test_infection_gaps.py."""

import json
import os
import subprocess
import tempfile
import unittest

import compare_php as compare
import compare_typescript
import test_infection_gaps

HERE = os.path.dirname(os.path.abspath(__file__))


def entry(line, mutator, diff="--- Original\n+++ New\n@@ @@\n a\n-b\n+c\n"):
    return {"mutator": {"mutatorName": mutator, "originalStartLine": line}, "diff": diff}


def stats(**counts):
    return {"skippedCount": 0, "totalMutantsCount": 0, **counts}


def mutant(line, verdict, mutator="Plus"):
    return {"line": line, "mutator": mutator, "verdict": verdict, "original": "a", "replacement": "b"}


class Reading(unittest.TestCase):
    def test_every_list_of_the_report_has_a_verdict(self):
        report = {name: [entry(at, "Plus")] for at, name in enumerate(compare.VERDICTS)}
        mutants = compare.infection_mutants(report)
        self.assertEqual([m["verdict"] for m in mutants], list(compare.VERDICTS.values()))
        self.assertEqual((mutants[0]["original"], mutants[0]["replacement"]), ("b", "c"))

    def test_the_sides_of_a_diff_are_one_line_each(self):
        diff = "--- Original\n+++ New\n@@ @@\n if ($a) {\n-    return  1;\n-    }\n+\n+--$b;\n"
        self.assertEqual(compare.diff_sides(diff), ("return 1; }", "--$b;"))

    def test_a_part_that_is_taken_away_has_its_own_line(self):
        source = "a\nmatch {\n b,\n c,\n d\n}\n"
        for after, lines in [
            (source.replace(" c,\n", ""), (4, 4)),
            (source.replace(" b", " x").replace(" d", " y"), (3, 5)),
            (source.replace(" c,\n", " c,\n x\n"), (5, 5)),
            (source.replace("match", "x"), (2, 2)),
            (source, None),
            (source.replace(" b,", "\n b,\n\n"), None),
        ]:
            self.assertEqual(compare.changed_lines(source, after), lines, after)
        apart = "match {\n\n b,\n\n c,\n\n d\n}\n"
        self.assertEqual(compare.changed_lines(apart, "match {\n b,\n d\n}\n"), (5, 5))
        each = entry(2, "MatchArmRemoval")
        each["mutator"].update(originalSourceCode=source, mutatedSourceCode=source.replace(" c,\n", ""))
        [found] = compare.infection_mutants({"escaped": [each]})
        self.assertEqual((found["line"], found["end_line"]), (4, 4))
        # Of an array Chaos names the line where it starts, as Infection does.
        each["mutator"]["mutatorName"] = "ArrayItemRemoval"
        self.assertEqual(compare.infection_mutants({"escaped": [each]})[0]["line"], 2)

    def test_the_test_of_a_do_loop_has_its_own_line(self):
        source = "<?php\ndo {\n    f();\n} while ($a);\n"
        each = entry(2, "DoWhile")
        each["mutator"].update(originalSourceCode=source, mutatedSourceCode=source.replace("$a", "false"))
        [found] = compare.infection_mutants({"escaped": [each]})
        self.assertEqual((found["line"], found["end_line"]), (4, 4))
        source = "<?php\ndo {\n    f();\n} while (\n\n    $a\n    && $b\n);\ng();\n"
        for after in ("} while (false);\ng();\n", "} while (\n\n    false\n);\ng();\n"):
            after = source[: source.index("} while")] + after
            each["mutator"].update(originalSourceCode=source, mutatedSourceCode=after)
            [found] = compare.infection_mutants({"escaped": [each]})
            self.assertEqual(found["line"], 6, after)
            self.assertIn(found["end_line"], (7, 8), after)

    def test_an_outcome_that_nothing_uses(self):
        def same(original, replacement, before="<?php\n"):
            line = before.count("\n") + 1
            return compare.only_turns_the_outcome(before + original, line, original, replacement)

        for original, replacement in [
            ("$a && f();", "!($a && f());"),
            ("$a && f();", "$a && !f();"),
            ("$a || $b || f($c && 1);", "$a || $b || !f($c && 1);"),
            ("$a == 1 and f(') or (');", "$a == 1 and !f(') or (');"),
            ("$a or ($b && f());", "$a or !($b && f());"),
            ("$a && (b() || f());", "$a && (b() || !f());"),
            ("$a && (b() || ($c and f(1)));", "$a && (b() || ($c and !f(1)));"),
            ("$a or die('no');", "$a or !die('no');"),
            ("case 6: $a || f();", "case 6: $a || !f();"),
        ]:
            self.assertTrue(same(original, replacement), replacement)
        for original, replacement in [
            ("$a && f();", "!$a && f();"),
            ("$a && f();", "!$a && !f();"),
            ("$a || $b || f();", "$a || !$b || f();"),
            ("$x = $a && f();", "$x = $a && !f();"),
            ("return $a && f();", "return $a && !f();"),
            ("return $a && f();", "!(return $a && f());"),
            ("if ($a && f()) {", "if ($a && !f()) {"),
            ("g($a && f());", "g($a && !f());"),
            ("$a ? $b : $c && f();", "$a ? $b : $c && !f();"),
            ("$a && (b() || f());", "$a && (!b() || f());"),
            ("($a && b()) || f();", "($a && !b()) || f();"),
            ("$a && g(b() || f());", "$a && g(b() || !f());"),
            ("if ($x) return $a && $b;", "if ($x) return $a && !$b;"),
            ("case 6: return $a || $b;", "case 6: return $a || !$b;"),
            ("else return $a || $b;", "else return $a || !$b;"),
            ("exit $a && $b;", "exit $a && !$b;"),
            ("$a && $x = $b && $c;", "$a && $x = $b && !$c;"),
        ]:
            self.assertFalse(same(original, replacement), replacement)
        # The rest of a statement that starts further up.
        for before in ("$x = $b ||\n", "$x = $b ?\n1 :\n", "$x = $b\n? 1 :\n", "$x = $b ?\nA :\n"):
            self.assertFalse(same("$a && f();", "$a && !f();", "<?php\n" + before), before)
        for before in ("case A::B:\n", "default:\n", "again:\n", "if ($b):\n", "else:\n"):
            self.assertTrue(same("$a && f();", "$a && !f();", "<?php\n" + before), before)
        each = entry(2, "LogicalAndNegation", "@@ @@\n-$a && f();\n+!($a && f());\n")
        each["mutator"].update(originalSourceCode="<?php\n$a && f();\n")
        [found] = compare.infection_mutants({"escaped": [each]})
        groups = {"only_infection": [2]}
        self.assertEqual(compare.missed_lines([found], groups), [])
        self.assertEqual(compare.missed_lines([found, mutant(2, "Survived")], groups), [2])

    def test_an_error_of_php_is_caught(self):
        counts = compare_typescript.stryker_counts(compare.infection_mutants({"errored": [entry(1, "Plus")]}))
        self.assertEqual((counts["tested"], counts["caught"], counts["other"]), (1, 1, {}))

    def test_what_makes_a_run_not_count(self):
        good = [mutant(1, "Killed")]
        self.assertEqual(compare.infection_problems({"stats": stats(totalMutantsCount=1)}, good), [])
        for counts, mutants, said in [
            ({"skippedCount": 1, "totalMutantsCount": 2}, good, "skipped 1 mutants"),
            ({"totalMutantsCount": 3}, good, "counts 3 mutants and reports 1"),
            ({}, [], "made no mutants"),
            ({"totalMutantsCount": 1}, [mutant(1, "Survived")], "caught nothing"),
        ]:
            [problem] = compare.infection_problems({"stats": stats(**counts)}, mutants)
            self.assertIn(said, problem)


class Groups(unittest.TestCase):
    def result(self):
        infection = [
            mutant(1, "Survived"),
            mutant(1, "Killed"),
            mutant(2, "Survived"),
            mutant(3, "Survived", "PublicVisibility"),
            mutant(4, "NoCoverage", "PublicVisibility"),
            mutant(4, "NoCoverage"),
        ]
        chaos = [mutant(1, "survived"), mutant(2, "caught"), mutant(5, "not reached")]
        return {
            "infection": {"middle": {"mutants": infection}},
            "chaos": {"middle": {"mutants": chaos}},
            "groups": compare_typescript.line_groups(infection, chaos, "infection"),
        }

    def test_survivors_are_counted_for_each_mutator(self):
        result = self.result()
        compare.add_mutators(result)
        self.assertEqual(
            result["by_mutator"],
            {
                "Plus": {"survived": 3, "also": 1, "lines": [2, 4]},
                "PublicVisibility": {"survived": 2, "also": 0, "lines": [3, 4]},
            },
        )
        self.assertIn("  Plus: 3, 1 too, not on 2, 4", result["notes"])

    def test_a_visibility_alone_is_no_miss(self):
        result = self.result()
        compare.add_mutators(result)
        self.assertEqual(result["groups"]["only_infection"], [2, 3, 4])
        self.assertEqual(result["missed_lines"], [2, 4])

    def test_without_a_run_that_counts_there_is_nothing_to_add(self):
        result = {}
        compare.add_mutators(result)
        self.assertEqual(result, {})

    def test_the_result_names_infection(self):
        run = {"seconds": 1.0, "problems": [], "mutants": [mutant(2, "Survived")]}
        run["counts"] = compare_typescript.stryker_counts(run["mutants"])
        for m in run["mutants"]:
            m.update(column=0, end_line=2)
        chaos = {**run, "mutants": [mutant(2, "caught")]}
        result = compare_typescript.compare([chaos], [run], "infection")
        compare.add_mutators(result)
        text = compare_typescript.render({}, result, [chaos], [run], "infection")
        self.assertIn("Comparison of Chaos and Infection", text)
        self.assertIn("Only Infection has a survivor: 1 lines", text)
        self.assertIn("Lines that Chaos misses, without those of a visibility or an unused outcome alone: 2", text)
        self.assertNotIn("Stryker", text)


class Configs(unittest.TestCase):
    def test_only_the_given_tests_are_in_the_suite(self):
        suite = '<testsuites><testsuite name="compare"><file>tests/A&amp;Test.php</file></testsuite></testsuites>'
        for config, expected in [
            ("<phpunit a='1'><testsuites><testsuite name='x'/></testsuites><php/></phpunit>", f"<phpunit a='1'>{suite}<php/></phpunit>"),
            ("<phpunit><!-- <testsuites></testsuites> --><testsuites/></phpunit>", f"<phpunit><!-- <testsuites></testsuites> -->{suite}</phpunit>"),
            ('<phpunit defaultTestSuite="x" b="2"></phpunit>', f'<phpunit b="2">{suite}</phpunit>'),
        ]:
            self.assertEqual(compare.only_tests(config, ["tests/A&Test.php"]), expected)
        with self.assertRaises(compare.SetupError):
            compare.only_tests("<other/>", [])

    def test_infection_gets_all_its_default_mutators(self):
        config = compare.infection_config("src/a/B.php", "/w/infection.json", 20)
        self.assertEqual(config["mutators"], {"@default": True})
        self.assertEqual(config["source"], {"directories": ["src/a"]})
        self.assertEqual((config["timeout"], config["tmpDir"]), (20, "/w/i"))
        self.assertEqual(compare.infection_config("B.php", "/w/r", 1)["source"], {"directories": ["."]})


@unittest.skipUnless(test_infection_gaps.VENDOR, test_infection_gaps.WITHOUT)
class Thinning(unittest.TestCase):
    def thin(self, source, keep_every=2):
        done = subprocess.run(
            ["php", os.path.join(HERE, "thin_tests.php"), test_infection_gaps.VENDOR],
            input=json.dumps({"source": source, "keepEvery": keep_every}), capture_output=True, text=True,
        )  # fmt: skip
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_the_first_and_every_nth_test_stay_on_their_lines(self):
        source = """<?php
final class ATest extends TestCase
{
    public function testOne(): void {}
    private function testHelper(): void {}
    /**
     * @test
     */
    public function two(): void
    {
    }
    #[Test]
    public function three(): void {}
    public static function rows(): array { return []; }
    #[DataProvider('rows')] public function testFour(int $a): void {} // four
}
"""
        answer = self.thin(source)
        self.assertEqual(answer["kept"], ["ATest::testOne", "ATest::three"])
        self.assertEqual(answer["leftOut"], ["ATest::two", "ATest::testFour"])
        before, after = source.splitlines(), answer["source"].splitlines()
        self.assertEqual(len(before), len(after))
        gone = [at + 1 for at in range(len(before)) if before[at] != after[at]]
        self.assertEqual(gone, [6, 7, 8, 9, 10, 11, 15])
        self.assertEqual(self.thin(source, 1)["source"], source)

    def test_what_a_kept_test_needs_stays(self):
        source = """<?php class ATest {
            function testA() {}
            function testB() {}
            /** @depends testB */
            function testC() {}
            #[Depends('testF')] function testD() {}
            #[Depends('testD')] function testE() {}
            function testF() {}
        }"""
        self.assertEqual(self.thin(source)["leftOut"], [])
        self.assertEqual(self.thin(source, 3)["leftOut"], ["ATest::testB", "ATest::testC", "ATest::testE"])


class Arguments(unittest.TestCase):
    def test_the_timeout_is_that_of_infection_unless_given(self):
        with tempfile.TemporaryDirectory() as folder:
            for name in ("A.php", "ATest.php"):
                open(os.path.join(folder, name), "w").close()
            given = [folder, "A.php", "--tests", "./ATest.php", "--chaos", "c", "--out", "o"]
            args = compare.parse_args(given)
            self.assertEqual((args.timeout, args.tests, args.keep_every), (10, ["ATest.php"], 1))
            command = compare.infection_command(args)
            for option in ("--filter=A.php", "--threads=2", "--with-uncovered"):
                self.assertIn(option, command)
            self.assertEqual(compare.parse_args([*given, "--timeout", "120"]).timeout, 120)


if __name__ == "__main__":
    unittest.main()
