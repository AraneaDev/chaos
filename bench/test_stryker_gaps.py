"""Tests for stryker_gaps.py: which changes count as the same, and what is an exception. Chaos
is not run: each test writes down what it would list. Run with
`python3 -m unittest discover -s bench`. Needs Node and npm, for Stryker's instrumenter."""

import argparse
import contextlib
import io
import os
import re
import tempfile
import unittest
from unittest import mock

import random_typescript
import stryker_gaps

HERE = os.path.dirname(os.path.abspath(__file__))


def change(source, original, written, mutator="other", nth=0, **more):
    """A change as `chaos audit --list --json` gives it, of the nth `original` in the source."""
    at = -1
    for _ in range(nth + 1):
        at = source.index(original, at + 1)
    start = len(source[:at].encode())
    return {
        "line": source[:at].count("\n") + 1,
        "start": start,
        "end": start + len(original.encode()),
        "mutator": mutator,
        "original": original,
        "written": written,
        **more,
    }


class Gaps(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.helper = stryker_gaps.Helper(stryker_gaps.instrumenter())

    @classmethod
    def tearDownClass(cls):
        cls.helper.close()

    def compare(self, source, *made, name="a.ts", left_out=(), skipped=(), covered=()):
        changes = [change(source, *each) if isinstance(each, tuple) else each for each in made]
        listing = {"mutants": changes, "left_out": list(left_out), "skipped": list(skipped), "covered": list(covered)}
        return self.helper.compare(name, source, listing)

    def missing(self, source, *made, **more):
        """The replacements of Stryker that are missing."""
        answer = self.compare(source, *made, **more)
        self.assertNotIn("error", answer, source)
        return [gap["replacement"] for gap in answer["gaps"]]

    def test_a_covered_change_is_no_gap_when_its_cover_is_made_on_the_same_line(self):
        source = "/* é */ if (a < 5) f();"
        others = [("a < 5", text) for text in ("true", "a <= 5")] + [("f()", ";")]
        cover = change(source, "a < 5", "false")
        left = change(source, "a < 5", "a >= 5", covered_by=cover)
        counts = self.compare(source, *others, cover, covered=[left])["counts"]
        self.assertEqual(counts["covered by another change on the same line"], 1)
        self.assertEqual(self.missing(source, *others, cover, covered=[left]), [])
        # What says so has to be there.
        self.assertIn("a >= 5", self.missing(source, *others, covered=[left]))
        away = {**cover, "line": 2}
        self.assertIn("a >= 5", self.missing(source, *others, away, covered=[{**left, "covered_by": away}]))

    def test_a_change_that_chaos_lacks_is_a_gap(self):
        answer = self.compare("x = a + b;", ("a + b", "a * b"))
        self.assertEqual(
            answer["gaps"],
            [
                {
                    "line": 1,
                    "kind": "ArithmeticOperator BinaryExpression +",
                    "original": "a + b",
                    "replacement": "a - b",
                    "chaos": ["a + b -> a * b"],
                }
            ],
        )

    def test_the_same_program_is_the_same_change(self):
        for source, *made in [
            ("x = a + b;", ("a + b", "a - b")),
            ("x = a  +/* c */b;", ("a  +/* c */b", "a-(b)")),
            ("x = (a + b) * c;", ("(a + b) * c", "(a + b) / c"), ("a + b", "a - b")),
            ("x = a * (b - c);", ("a * (b - c)", "a / (b - c)"), ("b - c", "b + c")),
            ("f();", ("f();", ";")),
            ("f()\ng()", ("f()", ";"), ("g()", ";")),
            ("if (a) b(); else c();", ("a", "true"), ("a", "false"), ("b();", ";"), ("c();", ";")),
            ("for (;;) { break; }", ("for (;;)", "for (;false;)"), ("{ break; }", "{}")),
            ("f(+a as B);", ("f(+a as B);", ";"), ("+a", "-a")),
            ("const f = () => a;", ("a", "undefined")),
            ("x = (a, (b, -c));", ("-c", "+c")),
            ("if (a) { if (b) {} } else {}", ("a", "true"), ("a", "false"), ("{ if (b) {} }", "{}"), ("b", "true"), ("b", "false")),
            ("x = é + (b ? '😀' : c - 1);", ("é + (b ? '😀' : c - 1)", "é - (b ? '😀' : c - 1)"),
             ("'😀'", '""'), ("c - 1", "c + 1")),
        ]:
            self.assertEqual(self.missing(source, *made), [], source)

    def test_a_comparison_in_brackets_is_no_call_with_a_type(self):
        for name in ("a.ts", "a.tsx", "a.js"):
            source = "x = (a >= 1) > ((b) => c);"
            made = [("a >= 1", "a < 1"), ("a >= 1", "a > 1"), ("(b) => c", "() => undefined")]
            made += [("(a >= 1) > ((b) => c)", f"(a >= 1) {sign} ((b) => c)") for sign in (">=", "<=")]
            made += [(whole, value) for whole in ("(a >= 1) > ((b) => c)", "a >= 1") for value in ("true", "false")]
            self.assertEqual(self.missing(source, *made, name=name), [], name)
            self.assertEqual(self.missing(source, *made[1:], name=name), ["a < 1"], name)

    def test_other_programs_are_not_the_same(self):
        self.assertEqual(self.missing("x = a - b - c;", ("a - b - c", "a - (b + c)"), ("a - b", "a + b")), ["a - b + c"])
        self.assertEqual(self.missing("x = -a;", ("-a", "a")), ["+a"])
        self.assertEqual(self.missing("x = !a;", ("!a", "!!a")), ["a"])
        # The place counts too.
        self.assertEqual(self.missing("x = a++; a++;", ("a++", "a--")), ["a--"])

    def test_chains_of_one_logical_operator_are_flat(self):
        source = "x = a || b && c;"
        others = [("b && c", "true"), ("b && c", "false"), ("a || b && c", "true"), ("a || b && c", "false")]
        made = [("a || b && c", "a && (b && c)"), ("b && c", "b || c")]
        self.assertEqual(self.missing(source, *made, *others), [])

    def test_a_chain_is_only_cut_where_it_ends(self):
        source = "x = a?.trim().b;"
        self.assertEqual(self.missing(source, ("a?.trim()", "a"), ("a?.trim", "a.trim")), [])
        source = "x = (a?.b)?.c;"
        dots = ("a?.b", "a.b")
        self.assertEqual(self.missing(source, ("(a?.b)?.c", "(a?.b).c"), dots), ["a?.b.c"])

    def test_a_link_of_a_chain_can_name_a_private_field(self):
        source = "class A { #b; c(d) { return d?.#b.e().f; } }"
        made = [("{ return d?.#b.e().f; }", "{}"), ("d?.#b", "d.#b"), ("d?.#b.e()", "d?.#b")]
        self.assertEqual(self.missing(source, *made), [])

    def test_a_change_of_a_statement_without_a_semicolon_is_typed_in_place(self):
        source = "x = b\na += f()\na++"
        self.assertEqual(self.missing(source, ("a += f()", "a -= f()"), ("a++", "a--")), [])

    def test_parameters_that_do_something_are_kept_apart(self):
        kinds = {
            "f = () => 1;": None,
            "f = (...a) => 1;": None,
            "f = (a = 1, b) => 1;": None,
            "f = (a) => 1;": "ArrowFunction plain parameters",
            "f = (a, b = 1) => 1;": "ArrowFunction plain parameters",
            "f = ({ a }) => 1;": "ArrowFunction parameters that do something",
            "f = (a = b()) => 1;": "ArrowFunction parameters that do something",
            "f = (undefined = 2) => 1;": "ArrowFunction parameters that do something",
            "f = async () => 1;": "ArrowFunction async, no parameters",
            "f = async (a) => 1;": "ArrowFunction async, plain parameters",
        }
        for source, kind in kinds.items():
            answer = self.compare(source, change(source, "1;", "undefined;", nth=source.count("1;") - 1))
            got = [gap["kind"] for gap in answer["gaps"] if gap["kind"].startswith("Arrow")]
            self.assertEqual(got, [kind] if kind else [], source)

    def test_what_chaos_fills_with_its_own_text_is_an_exception(self):
        for source, original, written in [
            ("x = '';", "''", '"Changed the text!"'),
            ("x = ``;", "``", "`Changed the text!`"),
            ("x = [];", "[]", '["Changed the item"]'),
        ]:
            answer = self.compare(source, (original, written))
            self.assertEqual(answer["gaps"], [], source)
            self.assertEqual(answer["counts"], {"exception: another text of the same shape in what was empty": 1})
            self.assertEqual(len(self.missing(source)), 1, source)
            # Any other text could be noticed by code that does not notice that of Stryker.
            for other in ["chaos", "Changed the text", "Changed the items", "Changed_the text!"]:
                text = written.replace("Changed the text!", other).replace("Changed the item", other)
                if text != written:
                    self.assertEqual(len(self.missing(source, (original, text))), 1, text)
        # Only for what was empty, and only at the same place.
        self.assertEqual(self.missing("x = 'a';", ("'a'", '"Changed the text!"')), ['""'])
        source = "x = ['', ''];"
        first = change(source, "''", '"Changed the text!"')
        self.assertEqual(len(self.missing(source, first)), 2)

    def test_the_texts_are_those_of_chaos_and_have_the_shape_of_those_of_stryker(self):
        with open(os.path.join(HERE, "stryker_gaps.mjs")) as opened:
            pairs = re.findall(r"^const (TEXT|ITEM) = { stryker: '(.*)', chaos: '(.*)' }$", opened.read(), re.M)
        with open(os.path.join(HERE, "../src/typescript/find/literals.rs")) as opened:
            source = opened.read()
        self.assertEqual([name for name, _, _ in pairs], ["TEXT", "ITEM"])
        for name, theirs, ours in pairs:
            self.assertIn(f'const {name}: &str = "{ours}";', source)
            shape = [re.sub("[a-z]", "a", re.sub("[A-Z]", "A", text)) for text in (theirs, ours)]
            self.assertEqual(shape[0], shape[1])

    def test_the_random_files_depend_on_their_seed_alone(self):
        files = [random_typescript.file(1, index) for index in range(20)]
        self.assertEqual(files, [random_typescript.file(1, index) for index in range(20)])
        self.assertNotEqual(files, [random_typescript.file(2, index) for index in range(20)])

    def test_the_name_of_an_export_is_an_exception_and_no_other_text_is(self):
        kind = "exception: the name of an export, with which Stryker stops on the whole file"
        answer = self.compare("const a = 1; export { a as 'b' };")
        self.assertEqual(answer["counts"], {kind: 1})
        self.assertEqual(answer["gaps"], [])
        answer = self.compare("export * as 'a' from 'b';")
        self.assertEqual((answer["counts"], answer["gaps"]), ({kind: 1}, []))
        for source in [
            "const a = 'b'; export { a };",
            "export const a = 'b';",
            "export default f('b');",
            "export * as a from 'b'; f('c');",
        ]:
            self.assertEqual(self.missing(source), ['""'], source)

    def test_what_chaos_says_it_leaves_out_is_counted_by_its_reason(self):
        source = "x = a + b;"
        left = change(source, "a + b", "a - b", reason="a reason")
        self.assertEqual(self.compare(source, left_out=[left])["counts"], {"reported as skipped: a reason": 1})
        skipped = change(source, "a + b", "", reason="too long")
        self.assertEqual(self.compare(source, skipped=[skipped])["counts"], {"reported as skipped: too long": 1})
        other = change(source, "a + b", "a * b", reason="a reason")
        self.assertEqual(self.missing(source, left_out=[other]), ["a - b"])

    def test_a_change_of_chaos_that_breaks_the_file_is_printed(self):
        answer = self.compare("x = a;", ("a", "a b", "call"))
        self.assertEqual([gap["kind"] for gap in answer["gaps"]], ["call of Chaos does not compile"])
        left = change("x = a;", "a", "b", "call", reason="the file cannot be read with it")
        answer = self.compare("x = a;", left_out=[left])
        self.assertEqual([gap["kind"] for gap in answer["gaps"]], ["call of Chaos does not compile"])

    def test_the_reason_for_a_broken_file_is_the_one_in_the_source(self):
        with open(os.path.join(HERE, "../src/typescript/instrument.rs")) as opened:
            reason = re.search(r'BREAKS_FILE: &str = "([^"]*)"', opened.read()).group(1)
        with open(stryker_gaps.HELPER) as opened:
            self.assertIn(f"BREAKS_FILE = '{reason}'", opened.read())

    def test_a_change_of_stryker_that_breaks_the_file_is_no_gap(self):
        source = "class A extends B { c() { return super.trim(); } }"
        answer = self.compare(source, ("{ return super.trim(); }", "{}"))
        self.assertEqual((answer["gaps"], answer["counts"]["does not compile"]), ([], 1))
        source = "x = /(a+)+b/;"
        self.assertEqual(len(self.missing(source)), 2)

    def test_a_name_that_stryker_itself_has_no_place_for_does_not_stop_it(self):
        source = "class A { 'b'() {} }\nx = a + b;"
        self.assertEqual(self.missing(source, ("'b'", '""')), ["a - b"])

    def test_marks_line_ends_and_scripts_are_read(self):
        source = "\ufeff#!/usr/bin/env node\r\nx = a + b;\r\n"
        self.assertIn("error", self.compare(source))
        source = "\ufeff// é\r\nx = <A b={a + b}>{c}</A>;\r\n"
        self.assertEqual(self.missing(source, ("a + b", "a - b"), name="a.jsx"), [])

    def test_a_file_that_cannot_be_read_says_who_cannot(self):
        self.assertIn("Stryker cannot read it", self.compare("x = ;")["error"])
        answer = self.helper.compare("a.ts", "x = a + b;", None)
        self.assertEqual(answer["error"], "Chaos cannot read it and Stryker makes 1 changes")


class Totals(unittest.TestCase):
    def test_a_file_that_is_not_utf_8_is_not_compared(self):
        with tempfile.NamedTemporaryFile(suffix=".rs") as file:
            file.write(b"\xff")
            file.flush()
            options = argparse.Namespace(chaos="chaos", quiet=False, files=[file.name])
            said = io.StringIO()
            with contextlib.redirect_stderr(said):
                code = stryker_gaps.compare_files(options, mock.Mock())
        self.assertEqual(code, 1)
        self.assertIn("not compared: it is not UTF-8", said.getvalue())

    def test_kinds_are_counted_with_their_shortest_example(self):
        total = stryker_gaps.Total()
        gap = {"line": 1, "kind": "K", "original": "a + b", "replacement": "a - b", "chaos": ["a -> b"]}
        total.add({"gaps": [gap], "counts": {"made by Chaos": 2}})
        total.add({"gaps": [{**gap, "original": "c"}], "counts": {"made by Chaos": 1}})
        total.not_compared.append("f")
        self.assertEqual(
            list(total.lines()),
            [
                "2 files compared, 1 not",
                "  3 made by Chaos",
                "  2 missing",
                "    2 K, such as c -> a - b",
                "        Chaos makes: a -> b",
            ],
        )


if __name__ == "__main__":
    unittest.main()
