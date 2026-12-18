"""Tests for the parts of cosmic_ray_gaps.py that need neither cosmic-ray nor Chaos. Run by
`cargo test` through tests/bench.rs."""

import os
import re
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cosmic_ray_gaps as gaps  # noqa: E402


def mutant(source, mutator, original, replacement):
    start = source.encode().index(original.encode())
    end = start + len(original.encode())
    return {"mutator": mutator, "replacement": replacement, "start": start, "end": end}


def listing(*mutants, skipped=(), left_out=()):
    return {"mutants": list(mutants), "skipped": list(skipped), "left_out": list(left_out)}


def changed(source, operator, old, new):
    """A change of cosmic-ray, which types `new` over the first `old`."""
    at = source.index(old)
    line = source.count("\n", 0, at) + 1
    start = (line, at - (source.rfind("\n", 0, at) + 1))
    return operator, start, source[:at] + new + source[at + len(old) :]


class Simplifying(unittest.TestCase):
    def assert_same(self, left, right):
        self.assertIsNotNone(gaps.simplified(left))
        self.assertEqual(gaps.simplified(left), gaps.simplified(right))

    def assert_different(self, left, right):
        self.assertNotEqual(gaps.simplified(left), gaps.simplified(right))

    def test_numbers_that_are_worked_out(self):
        self.assert_same("x = (5 + 1)", "x = 6")
        self.assert_same("x = -(5 + 1)", "x = ~5")
        self.assert_same("x = not 1", "x = 1 - 1")
        self.assert_same("x = -(1 - 0.5) ** b", "x = -0.5 ** b")
        self.assert_different("x = (0.5 - 1) ** b", "x = -0.5 ** b")
        self.assert_different("x = 5 * 1", "x = 5")

    def test_only_the_truth_of_a_test_counts(self):
        self.assert_same("if 5: pass", "if 4: pass")
        self.assert_same("while not a == b: pass", "while a != b: pass")
        self.assert_same("x = b if not not a else c", "x = b if a else c")
        self.assert_same("assert a and 5", "assert a")
        self.assert_same("assert a and 0", "assert False")
        # Here it runs f first, and there the value is used.
        self.assert_different("assert f() and 0", "assert False")
        self.assert_different("x = a and 5", "x = a")
        self.assert_different("if not a < b: pass", "if a >= b: pass")

    def test_a_type_that_is_no_longer_caught(self):
        def handler(types):
            return f"try: pass\nexcept {types}: pass"

        never = gaps.COSMIC_NEVER_RAISED
        self.assert_same(handler(f"(A, {never})"), handler("A"))
        self.assert_same(handler(f"(A, B, {never})"), handler("(A, B)"))
        self.assert_same(handler(f"({never},)"), handler(never))
        self.assert_same(handler(f"({never}, Exception)"), handler("(KeyError, Exception)"))
        self.assert_same(handler("(A, BaseException)"), handler("BaseException"))
        self.assert_different(handler("(A, Exception)"), handler("Exception"))
        self.assert_different(handler("(KeyboardInterrupt, Exception)"), handler("Exception"))

    def test_a_decorator_that_changes_nothing_is_none(self):
        self.assert_same("@(lambda f: f)\n@b\ndef f(): pass", "@b\ndef f(): pass")
        self.assert_different("@(lambda f: g)\ndef f(): pass", "def f(): pass")

    def test_code_that_does_not_compile(self):
        self.assertIsNone(gaps.simplified("a * not b"))
        self.assertIsNone(gaps.simplified("return 1"))


class Comparing(unittest.TestCase):
    def test_a_change_counts_by_what_it_does_and_not_by_how_it_is_written(self):
        source = "x = a + b * c\n"
        chaos = listing(mutant(source, "arithmetic", "a + b * c", "a + b - c"))
        same = changed(source, "ReplaceBinaryOperator_Mul_Sub", "*", "-")
        other = changed(source, "ReplaceBinaryOperator_Mul_Add", "*", "+")
        found, counts = gaps.compare(source, chaos, [same, other])
        self.assertEqual(found, [(1, "ReplaceBinaryOperator_Mul_Add", "x = a + b + c")])
        self.assertEqual(counts, {"made by Chaos": 1})
        # The bracketed form takes other operands, so it is not the same change.
        chaos = listing(mutant(source, "arithmetic", "b * c", "b - c"))
        self.assertEqual(len(gaps.compare(source, chaos, [same])[0]), 1)

    def test_places_count_in_bytes(self):
        source = "x = 'é'; y = a < b\n"
        chaos = listing(mutant(source, "boundary", "a < b", "a <= b"))
        change = changed(source, "ReplaceComparisonOperator_Lt_LtE", "<", "<=")
        self.assertEqual(gaps.compare(source, chaos, [change])[0], [])

    def test_what_the_readme_names_is_counted_and_not_listed(self):
        for source, old, new, reason in [
            ("x: int | str = a\n", "|", "+", "a type"),
            ("x = int | None\n", "|", "+", "a type"),
            ("x = Literal[1]\n", "1", "2", "a type"),
            ("if TYPE_CHECKING:\n    x = 1\n", "1", "2", "a type"),
            ("def f(a, *, b): pass\n", "*", "/", "the signature of a function"),
            ("x = None < a\n", "<", ">", "order or identity next to None"),
            ("x = 'a' % b\n", "%", "-", "% that fills in a text"),
        ]:
            found, counts = gaps.compare(source, listing(), [changed(source, "Any", old, new)])
            self.assertEqual((found, dict(counts)), ([], {f"exception: {reason}": 1}))

    def test_every_decorator_has_to_be_left_out(self):
        for name in ["property", "functools.wraps(g)", "staticmethod", "typing.override"]:
            source = f"@{name}\ndef f(a): pass\n"
            change = ("RemoveDecorator", (1, 0), "def f(a): pass\n")
            found, _ = gaps.compare(source, listing(), [change])
            self.assertEqual(found, [(1, "RemoveDecorator", "def f(a): pass")])
            chaos = listing(mutant(source, "decorator", name, "lambda f: f"))
            self.assertEqual(gaps.compare(source, chaos, [change])[0], [])

    def test_next_to_an_exception_everything_is_still_listed(self):
        for source, old, new in [
            ("def f(a=1 + 2, *, b): pass\n", "+", "-"),
            ("x: int = a | b\n", "|", "+"),
            ("x = a | int\n", "|", "+"),
            ("x = b % a\n", "%", "-"),
            ("x = {**a}\n", "**", "-"),
            ("async def f(a):\n    async for b in a: pass\n", "in a", "in []"),
            ("x = None is a < b\n", "<", ">"),
            ("if TYPE_CHECKING:\n    pass\nelse:\n    x = 1\n", "1", "2"),
        ]:
            found, _ = gaps.compare(source, listing(), [changed(source, "Any", old, new)])
            self.assertEqual(len(found), 1, source)

    def test_what_chaos_says_it_skipped_is_counted_for_its_kind_only(self):
        source = "x = f'{a + 1=}'\n"
        skip = {"line": 1, "mutator": "arithmetic", "reason": "a field"}
        sum_ = changed(source, "ReplaceBinaryOperator_Add_Sub", "+", "-")
        number = changed(source, "NumberReplacer", "1", "2")
        found, counts = gaps.compare(source, listing(skipped=[skip]), [sum_, number])
        self.assertEqual([operator for _, operator, _ in found], ["NumberReplacer"])
        self.assertEqual(counts, {"reported as skipped: a field": 1})


class SharedWithChaos(unittest.TestCase):
    def test_the_types_are_those_of_the_finder(self):
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../src/python/find.rs")
        with open(path, encoding="utf-8") as file:
            finder = file.read()
        body = re.search(r"const TYPES: .*?= \[(.*?)\];", finder, re.S).group(1)
        self.assertEqual(set(re.findall(r'"(\w+)"', body)), gaps.TYPES)


if __name__ == "__main__":
    unittest.main()
