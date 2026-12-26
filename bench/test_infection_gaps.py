"""Tests for infection_gaps.py: which changes count as the same, and what is an exception. Chaos
is not run: each test writes down what it would list. Run with
`python3 -m unittest discover -s bench`.

Infection is not installed for this. The tests that need it run when `CHAOS_TEST_INFECTION` names
a `vendor` folder that has version 0.35.8, and are skipped otherwise."""

import json
import os
import re
import tempfile
import unittest

import infection_gaps
from test_stryker_gaps import change

HERE = os.path.dirname(os.path.abspath(__file__))
VENDOR = os.environ.get("CHAOS_TEST_INFECTION")
WITHOUT = "CHAOS_TEST_INFECTION names no vendor folder with Infection"


def whole(source):
    return source if "<?php" in source else f"<?php class T {{ private function t() {{ {source} }} }}"


@unittest.skipUnless(VENDOR, WITHOUT)
class Gaps(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.helper = infection_gaps.Helper(VENDOR)
        cls.folder = tempfile.TemporaryDirectory()

    @classmethod
    def tearDownClass(cls):
        cls.helper.close()
        cls.folder.cleanup()

    def compare(self, source, *made, left_out=(), skipped=()):
        """Infection changes nothing outside of methods, so that is where it goes,
        unless it is a whole file."""
        source = whole(source)
        # Each in a file of its own, since PHP loads a file once.
        self.number = getattr(self, "number", 0) + 1
        path = os.path.join(self.folder.name, f"{self.id().split('.')[-1]}{self.number}.php")
        with open(path, "w", encoding="utf-8", newline="") as opened:
            opened.write(source)
        changes = [change(source, *each) if isinstance(each, tuple) else each for each in made]
        answer = self.helper.compare(path, source, {"mutants": changes, "left_out": list(left_out), "skipped": list(skipped)})
        self.assertNotIn("error", answer, source)
        return answer

    def missing(self, source, *made, **more):
        """The mutators of Infection that are missing."""
        return [gap["kind"].split()[0] for gap in self.compare(source, *made, **more)["gaps"]]

    def excused(self, source, *made):
        answer = self.compare(source, *made)
        return [name.split(": ")[1] for name in answer["counts"] if name.startswith("exception: ")]

    def test_a_change_that_chaos_lacks_is_a_gap(self):
        answer = self.compare("$x = $a + $b;", ("$a + $b", "$a * $b", "arithmetic"))
        gap = {
            "line": 1,
            "kind": "Plus Expr_BinaryOp_Plus",
            "original": "$a + $b",
            "replacement": "$a - $b",
            "chaos": ["$a + $b -> $a * $b"],
        }
        self.assertEqual((answer["gaps"], answer["mutators"]), ([gap], ["Plus"]))

    def test_the_same_program_is_the_same_change(self):
        for source, *made in [
            ("$x = $a  +/* c */$b;", ("$a  +/* c */$b", "$a-($b)")),
            ("f();", ("f();", ";")),
            ("$x = é($a)->b + $c;", ("é($a)->b + $c", "é($a)->b - $c")),
            ("$x = $a?->b()->c;", ("$a?->b()", "$a->b()")),
            ("<?php class T { private function f() { return $a; } }", ("$a", "null")),
            ("<?php class T { private function f() { return g(); } }", ("g()", "[g(), null][1]")),
            ("<?php class T { private function f(): ?A { return new A; } }", ("new A", "[new A, null][1]")),
            ("$x = match ($a) { $d => $b, default => $c };", ("$d", "\\NAN"), ("$c", "throw new \\UnhandledMatchError()")),
            ("$x = match (true) { $d => $b, default => $c };", ("$d", "false"), ("$c", "throw new \\UnhandledMatchError()"), ("true", "false")),
            ("switch ($a) { case $c: case $b: f($a); }", ("$c", "!($a)"), ("$b", "!($a)"), ("f($a);", ";")),
            ("try { $a; } finally { f($b); }", ("finally { f($b); }", "{ f($b); }", "branch"), ("{ f($b); }", "{}"), ("f($b);", ";")),
            ("$x = $a ?? null;", ("$a ?? null", "$a")),
            ("foreach ($a as $b) {}", ("$a", "[]")),
        ]:
            self.assertEqual(self.missing(source, *made), [], source)

    def test_a_catch_that_throws_again_is_none(self):
        source = "try { $a; } catch (A $e) { $b = $c; } catch (B) { $c = $b; }"
        last = change(whole(source), "catch (B)", "throw $chaosCaught;", "exception", replacement="catch (B) { throw")
        self.assertEqual(self.missing(source, last), ["CatchBlockRemoval"])
        # Not of another one than the last, where one after it could catch it too.
        first = change(whole(source), "catch (A $e)", "throw $e;", "exception", replacement="catch (A $e) { throw")
        self.assertEqual(self.missing(source, first, last), ["CatchBlockRemoval"])

    def test_other_programs_are_not_the_same(self):
        for source, *made in [
            ("$x = $a + $b; $y = $a + $b;", ("$a + $b", "$a - $b")),
            ("f(); g(); f();", ("f();", ";"), ("g();", ";")),
            ("$x = $a - ($b - $c);", ("$a - ($b - $c)", "$a + $b - $c"), ("$b - $c", "$b + $c")),
        ]:
            self.assertEqual(len(self.missing(source, *made)), 1, source)

    def test_a_test_that_is_turned_around_is_excused_by_both_outcomes(self):
        both = [("$a", "true"), ("$a", "false")]
        source = "if ($a) { $b; }"
        self.assertEqual(self.excused(source, *both), ["a test that is turned around, which Chaos makes always true and always false"])
        self.assertEqual(self.missing(source, *both), [])
        for one in both:
            self.assertEqual(self.missing(source, one), ["IfNegation"])

    def test_a_test_that_does_something_must_still_do_it(self):
        for test in ("f($b)", "$b->c()", "A::b()", "preg_match($b, $c, $d)", "strlen(f($b))"):
            source = f"if ({test}) {{ $b; }}"
            both = [change(whole(source), test, value, "condition") for value in ("true", "false")]
            self.assertIn("IfNegation", self.missing(source, *both), test)
            both = [change(whole(source), test, f"[{test}, {value}][1]", "condition") for value in ("true", "false")]
            self.assertNotIn("IfNegation", self.missing(source, *both), test)
        for test in ("strlen($b)", "$b->c", "isset($b[1])", "preg_match($b, $c)", "\\is_int($b)"):
            source = f"if ({test}) {{ $b; }}"
            both = [change(whole(source), test, value, "condition") for value in ("true", "false")]
            self.assertNotIn("IfNegation", self.missing(source, *both), test)

    def test_sides_that_are_turned_around_need_the_outcome_that_fits(self):
        for sign, fits, other in (("&&", "false", "true"), ("||", "true", "false")):
            source = f"$x = $a {sign} $b;"
            swapped = (f"$a {sign} $b", f"$a {'||' if sign == '&&' else '&&'} $b")
            self.assertEqual(self.missing(source, swapped, (f"$a {sign} $b", fits)), [], sign)
            self.assertEqual(len(self.missing(source, swapped, (f"$a {sign} $b", other))), 4, sign)

    def test_swapped_sides(self):
        self.assertEqual(self.missing("$x = $a ?? 1;", ("$a ?? 1", "1"), ("1", "2"), ("1", "0")), [])
        self.assertEqual(self.missing("$x = $a ?? $b;", ("$a ?? $b", "$b")), ["Coalesce"])
        self.assertEqual(self.missing("$x = $a ?: $b;", ("$a ?: $b", "$a")), [])
        self.assertEqual(self.missing("$x = $a ?: $b;", ("$a ?: $b", "$b")), ["Ternary"])
        self.assertEqual(self.missing("$x = $a ? $b : $c;", ("$a", "true"), ("$a", "false")), [])

    def test_an_order_that_is_turned_around(self):
        source = "if ($a > $b) { $c; }"
        self.assertEqual(self.missing(source, ("$a > $b", "$a <= $b"), ("$a > $b", "$a >= $b")), [])
        self.assertEqual(self.missing(source, ("$a > $b", "$a < $b"), ("$a > $b", "$a <= $b")), ["GreaterThan"])

    def test_a_last_return_is_only_excused_where_nothing_runs_after_it(self):
        made = ("g($a)", "[g($a), null][1]")
        self.assertEqual(self.missing("<?php class T { private function f($a) { return g($a); } }", made), [])
        source = "<?php class T { private function f($a) { if ($a) { return g($a); } h(); } }"
        made = [made, ("h();", ";"), change(source, "$a", "true", nth=1), change(source, "$a", "false", nth=1)]
        self.assertEqual(self.missing(source, *made), ["ReturnRemoval"])

    def test_a_last_return_of_a_declared_type_is_excused_by_a_change_of_its_value(self):
        source = "<?php class T { private function f(): string { try { return $a; } catch (A) { $b; } } }"
        self.assertEqual(self.missing(source), ["ReturnRemoval"])
        value = change(source, "$a", "''", "return")
        self.assertEqual(self.missing(source, value), [])
        self.assertEqual(self.missing(source, {**value, "mutator": "other"}), ["ReturnRemoval"])
        # Without a type it gives null, which is another change.
        self.assertEqual(self.missing(source.replace(": string", "        "), value), ["ReturnRemoval"])

    def test_a_catch_is_only_excused_where_no_later_one_takes_over(self):
        for types, missing in ((("\\TypeError", "\\LogicException"), 0), (("\\TypeError", "\\Error"), 1), (("\\TypeError", "B"), 1)):
            source = "try { $a; } catch (%s $e) { $b = $c; } catch (%s $e) { $c = $b; }" % types
            made = [
                change(whole(source), f"catch ({name} $e)", "throw $e;", "exception", replacement="catch { throw")
                for name in types
            ]
            self.assertEqual(len(self.missing(source, *made)), missing, types)

    def test_what_chaos_says_it_leaves_out_is_counted_by_its_reason(self):
        source = "<?php class A { public function b() {} public function c() {} }"
        skipped = [change(source, "public", "", "call", reason="a declaration cannot hold a switch")]
        answer = self.compare(source, skipped=skipped)
        self.assertEqual(answer["counts"], {"reported as skipped: a declaration cannot hold a switch": 1})
        self.assertEqual([gap["kind"] for gap in answer["gaps"]], ["PublicVisibility Stmt_ClassMethod"])
        other = [change(source, "public", "", "call", reason="another reason", nth=nth) for nth in (0, 1)]
        self.assertEqual(len(self.missing(source, skipped=other)), 2)
        source = "$x = $a + $b;"
        left = change(whole(source), "$a + $b", "$a - $b", reason="a reason")
        self.assertEqual(self.compare(source, left_out=[left])["counts"], {"reported as skipped: a reason": 1})

    def test_a_change_of_chaos_that_breaks_the_file_is_printed(self):
        answer = self.compare("$x = $a;", ("$a", "$a $b", "call"))
        self.assertEqual([gap["kind"] for gap in answer["gaps"]], ["call of Chaos does not compile"])
        left = change(whole("$x = $a;"), "$a", "$b", "call", reason="the file cannot be read with it")
        self.assertEqual(len(self.compare("$x = $a;", left_out=[left])["gaps"]), 1)

    def test_a_change_of_infection_that_breaks_the_file_is_no_gap(self):
        answer = self.compare("$GLOBALS ??= $a;")
        self.assertEqual((answer["gaps"], answer["counts"]), ([], {"does not compile": 1}))

    def test_traits_enums_and_what_a_class_extends_are_read(self):
        with open(os.path.join(self.folder.name, "Beside.php"), "w") as opened:
            opened.write("<?php namespace N; abstract class Beside {}")
        for number, source in enumerate(("trait %s {", "enum %s { case A;", "interface I%s {} abstract class %s {", "class %s extends Beside {")):
            source = "<?php namespace N; " + source.replace("%s", f"C{number}")
            source += " private function f($a, $b) { $x = $a + $b; } }"
            self.assertEqual(self.missing(source, ("$a + $b", "$a - $b")), [], source)

    def test_marks_line_ends_and_text_around_the_code_are_read(self):
        for source in ("\ufeff<?php\r\nclass T { private function f() {\r\n$x = $a + $b;\r\n} }", "#!/usr/bin/env php\n<?php class T { private function f() { $x = $a + $b; } }", "é <?php class T { private function f() { ?>é<?php $x = $a + $b; } } ?> b"):
            self.assertEqual(self.missing(source, ("$a + $b", "$a - $b")), [], source)

    def test_a_file_that_cannot_be_read_says_who_cannot(self):
        path = os.path.join(self.folder.name, "b.php")
        for source, said in (("<?php $x = ;", "Could not parse the file"), ("<?php class T { private function f() { $x = $a + $b; } }", "Chaos cannot read it and Infection makes 1 changes")):
            with open(path, "w") as opened:
                opened.write(source)
            self.assertIn(said, self.helper.compare(path, source, None)["error"])


class Texts(unittest.TestCase):
    def test_the_reasons_are_the_ones_in_the_source(self):
        with open(infection_gaps.HELPER) as opened:
            helper = opened.read()
        for file, name in (("instrument.rs", "BREAKS_FILE"), ("find.rs", "DECLARATION")):
            with open(os.path.join(HERE, "../src/php", file)) as opened:
                reason = re.search(rf'{name}: &str = "([^"]*)"', opened.read()).group(1)
            self.assertIn(f"const {name} = '{reason}';", helper)

    def test_every_exception_is_explained(self):
        with open(infection_gaps.HELPER) as opened:
            helper = opened.read()
        body = helper[helper.index("function exception(") : helper.index("function opposite_order(")]
        reasons = re.findall(r"'((?:a|the|sides) [^'\n]+)'", body)
        self.assertGreater(len(reasons), 4)
        about = " ".join(infection_gaps.__doc__.split())
        for reason in reasons:
            self.assertIn(f'"{reason}"', about)


class Vendor(unittest.TestCase):
    def test_the_nearest_folder_with_infection_is_used(self):
        with tempfile.TemporaryDirectory() as folder:
            file = os.path.join(folder, "src", "a", "B.php")
            self.assertIsNone(infection_gaps.vendor_version(os.path.join(folder, "vendor")))
            for place, packages in (("", [{"name": "infection/infection", "version": "0.35.8"}]), ("src", [])):
                composer = os.path.join(folder, place, "vendor", "composer")
                os.makedirs(composer)
                with open(os.path.join(composer, "installed.json"), "w") as opened:
                    json.dump({"packages": packages}, opened)
            vendor = infection_gaps.find_vendor(file)
            self.assertEqual(vendor, os.path.join(folder, "vendor"))
            self.assertEqual(infection_gaps.vendor_version(vendor), infection_gaps.INFECTION)


if __name__ == "__main__":
    unittest.main()
