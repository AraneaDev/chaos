"""Tests for the parts of cosmic_ray_gaps.py that need neither cosmic-ray nor Chaos. Run by
`cargo test` through tests/bench.rs."""

import os
import re
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cosmic_ray_gaps as gaps  # noqa: E402


def mutant(source, mutator, original, replacement, written=None):
    start = source.encode().index(original.encode())
    return {
        "line": source.encode().count(b"\n", 0, start) + 1,
        "mutator": mutator,
        "original": original,
        "replacement": replacement,
        "written": replacement if written is None else written,
        "start": start,
        "end": start + len(original.encode()),
    }


def listing(*mutants, skipped=(), left_out=(), covered=()):
    return {
        "mutants": list(mutants),
        "skipped": list(skipped),
        "left_out": list(left_out),
        "covered": list(covered),
    }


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
        self.assert_same("x = not 1", "x = False")
        # `is False` tells them apart, and so does the text of it.
        self.assert_different("x = not 1", "x = 1 - 1")
        self.assert_same("x = -(1 - 0.5) ** b", "x = -0.5 ** b")
        self.assert_different("x = (0.5 - 1) ** b", "x = -0.5 ** b")
        self.assert_different("x = 5 * 1", "x = 5")
        # One more than infinity is infinity, which cosmic-ray writes as a name.
        self.assert_same("x = 1e400", "x = inf")

    def test_a_loop_over_nothing(self):
        self.assert_same("for i in (): pass", "for i in []: pass")
        self.assert_different("for i in (1,): pass", "for i in []: pass")
        self.assert_different("x = ()", "x = []")
        # Both raise a TypeError in an `async for`, and its message names the type.
        loop = "async def f():\n    async for i in {}: pass"
        self.assert_different(loop.format("()"), loop.format("[]"))

    def test_only_the_truth_of_a_test_counts(self):
        self.assert_same("if 5: pass", "if 4: pass")
        self.assert_same("while not a is b: pass", "while a is not b: pass")
        self.assert_same("if not a in b: pass", "if a not in b: pass")
        # Two methods, of which a class can have one.
        self.assert_different("while not a == b: pass", "while a != b: pass")
        self.assert_same("x = b if not not a else c", "x = b if a else c")
        self.assert_same("assert a and 5", "assert a")
        self.assert_same("assert 1 and 0 and a", "assert False")
        # Here it runs f or a `__bool__` first, and there the value is used.
        self.assert_different("assert f() and 0", "assert False")
        self.assert_different("assert a and 0", "assert False")
        self.assert_different("x = a and 5", "x = a")
        self.assert_same("x = not (a and 5)", "x = not (a and 4)")
        self.assert_different("x = not not a", "x = a")
        self.assert_different("if not a < b: pass", "if a >= b: pass")

    def test_a_chain_asks_each_once_whether_it_is_true(self):
        self.assert_same("x = a or (b or c)", "x = a or b or c")
        self.assert_different("x = (a or b) or c", "x = a or b or c")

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
        self.assert_same(handler("(KeyError, builtins.Exception)"), handler("builtins.Exception"))
        # These can be other classes than the built-in ones.
        other = handler("(jobs.TimeoutError, Exception)")
        self.assert_different(other, handler("Exception"))
        for bound in ["class KeyError(BaseException): pass", "from jobs import *"]:
            mine = f"{bound}\n{handler('(KeyError, Exception)')}"
            self.assert_different(mine, f"{bound}\n{handler('Exception')}")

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
            ("class G[T: int | a]: pass\n", "|", "+", "a type"),
            ("if TYPE_CHECKING:\n    @a(1)\n    def b(): pass\n", "1", "2", "a type"),
            ("def f[T: (int, a[1])](): pass\n", "1", "2", "a type"),
            ("x = Literal[1]\n", "1", "2", "a type"),
            ("if TYPE_CHECKING:\n    x = 1\n", "1", "2", "a type"),
            ("def f(a, *, b): pass\n", "*", "/", "the signature of a function"),
        ]:
            if "[T: " in source and sys.version_info < (3, 12):
                continue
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

    def test_an_async_loop_over_an_empty_tuple_is_a_change_of_its_own(self):
        # Cosmic-ray types `[]` over any iterable. In a loop that is not async the tuple
        # already does what `[]` does, so there is nothing to make. In an `async for` it fails
        # in another way, with the name of the other type.
        for keyword, count in [("for", 0), ("async for", 1)]:
            source = f"async def f(a):\n    {keyword} i in (): pass\n"
            change = changed(source, "ZeroIterationForLoop", "()", "[]")
            self.assertEqual(len(gaps.compare(source, listing(), [change])[0]), count, keyword)
            chaos = listing(mutant(source, "loop", "()", "[]"))
            self.assertEqual(gaps.compare(source, chaos, [change])[0], [], keyword)

    def test_no_change_stands_for_another(self):
        for source, ours, old, operator, new in [
            ("x = a == None\n", "a < None", "==", "ReplaceComparisonOperator_Eq_IsNot", "is not"),
            ("x = None is a\n", "None < a", "is", "ReplaceComparisonOperator_Is_Gt", ">"),
            ("x = None is a\n", "None is not a", "is", "ReplaceComparisonOperator_Is_NotEq", "!="),
            ("x = None < a\n", "None <= a", "<", "ReplaceComparisonOperator_Lt_Gt", ">"),
            ("x = 'a' % b\n", "'a' - b", "%", "ReplaceBinaryOperator_Mod_BitOr", "|"),
        ]:
            expression = source[4:-1]
            change = changed(source, operator, old, new)
            other = mutant(source, "any", expression, ours)
            found, _ = gaps.compare(source, listing(other), [change])
            self.assertEqual(len(found), 1, source)
            same = mutant(source, "any", expression, change[2][4:-1])
            self.assertEqual(gaps.compare(source, listing(same), [change])[0], [])

    def test_a_decorator_for_a_type_checker_is_a_type_from_its_at(self):
        source = "if TYPE_CHECKING:\n    @(a)\n    def b(): pass\n"
        change = ("RemoveDecorator", (2, 4), "if TYPE_CHECKING:\n    def b(): pass\n")
        self.assertEqual(gaps.compare(source, listing(), [change])[0], [])

    def test_next_to_an_exception_everything_is_still_listed(self):
        for source, old, new in [
            ("def f(a=1 + 2, *, b): pass\n", "+", "-"),
            ("x: int = a | b\n", "|", "+"),
            ("x = a | int\n", "|", "+"),
            ("x = a | None\n", "|", "+"),
            ("def f(type): type | None\n", "|", "+"),
            ("class Literal: pass\nx = Literal[1]\n", "1", "2"),
            ("if TYPE_CHECKING:\n    x = 1\n", "T", "not T"),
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
        skip = {"line": 1, "mutator": "arithmetic", "reason": "a field", "start": 7, "end": 12}
        sum_ = changed(source, "ReplaceBinaryOperator_Add_Sub", "+", "-")
        number = changed(source, "NumberReplacer", "1", "2")
        found, counts = gaps.compare(source, listing(skipped=[skip]), [sum_, number])
        self.assertEqual([operator for _, operator, _ in found], ["NumberReplacer"])
        self.assertEqual(counts, {"reported as skipped: a field": 1})
        # cosmic-ray counts from the bracket, Chaos from what is in it.
        bracket = "x = f'{b if (a) else c=}'\n"
        field = {**skip, "mutator": "condition", "start": 13, "end": 14}
        change = changed(bracket, "AddNot", "(a)", "not (a)")
        self.assertEqual(gaps.compare(bracket, listing(skipped=[field]), [change])[0], [])
        # The stars in front of a dict are a power to cosmic-ray.
        stars = "x = f'{ {**a}=}'\n"
        field = {**skip, "mutator": "collection", "start": 8, "end": 13}
        change = changed(stars, "ReplaceBinaryOperator_Pow_Mul", "**", "*")
        self.assertEqual(gaps.compare(stars, listing(skipped=[field]), [change])[0], [])
        # One on the same line at another place says nothing about this one.
        away = {**skip, "start": 0, "end": 1}
        found, _ = gaps.compare(source, listing(skipped=[away]), [sum_])
        self.assertEqual(len(found), 1)

    def test_what_is_written_into_the_file_counts_and_not_what_is_shown(self):
        source = "x = a == 'b'\n"
        change = changed(source, "ReplaceComparisonOperator_Eq_Is", "==", "is")
        shown = "a is 'b'"
        for written, missing in [
            ("a is _chaos_rt.itself('b')", 0),
            ("_chaos_rt.itself(a) is _chaos_rt.itself('b')", 0),
            ("a is _chaos_rt.itself('c')", 1),
        ]:
            chaos = listing(mutant(source, "equality", "a == 'b'", shown, written))
            found, _ = gaps.compare(source, chaos, [change])
            self.assertEqual(len(found), missing, written)

    def test_a_change_of_chaos_that_does_not_compile_is_always_listed(self):
        source = "def g(x):\n    y = x == (yield)\n"
        written = "x is (_chaos_rt.itself(yield))"
        bad = mutant(source, "equality", "x == (yield)", "x is (yield)", written)
        line = (2, "equality of Chaos does not compile", "x == (yield) -> " + written)
        # Also when cosmic-ray makes nothing there that compiles.
        for changes in [[], [("Any", (2, 8), "def g(x:")]]:
            self.assertEqual(gaps.compare(source, listing(bad), changes)[0], [line])
        # Two words that became one.
        source = "x = a==b\n"
        bad = mutant(source, "equality", "a==b", "a is b", "aisb")
        unknown = "equality of Chaos uses a name that the file does not have"
        found, _ = gaps.compare(source, listing(bad), [])
        self.assertEqual(found, [(1, unknown, "a==b -> aisb")])

    def test_words_that_cosmic_ray_ran_together_are_counted(self):
        source = "x = a==b\n"
        change = changed(source, "ReplaceComparisonOperator_Eq_IsNot", "==", " is not")
        found, counts = gaps.compare(source, listing(), [change])
        self.assertEqual((found, sum(counts.values())), ([], 1))
        source = "x = a == b\n"
        change = changed(source, "ReplaceComparisonOperator_Eq_IsNot", "==", "is not")
        self.assertEqual(len(gaps.compare(source, listing(), [change])[0]), 1)

    def test_a_change_that_chaos_left_out_because_it_broke_the_file_is_listed(self):
        source = "def g(x):\n    y = x == (yield)\n"
        written = "x is (_chaos_rt.itself(yield))"
        bad = mutant(source, "equality", "x == (yield)", "x is (yield)", written)
        line = (2, "equality of Chaos does not compile", "x == (yield) -> " + written)
        # Chaos has then left it out itself, which is a fault all the same.
        out = listing(left_out=[{**bad, "reason": gaps.NOT_VALID}])
        self.assertEqual(gaps.compare(source, out, [])[0], [line])

    def test_a_covered_change_is_no_gap_when_its_cover_is_made_on_the_same_line(self):
        source = "def f(a):\n    if a < 5:\n        g()\n"
        change = changed(source, "ReplaceComparisonOperator_Lt_Eq", "<", "==")
        cover = mutant(source, "condition", "a < 5", "False")
        left = {**mutant(source, "boundary", "a < 5", "a == 5"), "covered_by": cover}
        made = listing(cover, covered=[left])
        found, counts = gaps.compare(source, made, [change])
        self.assertEqual(found, [])
        self.assertEqual(counts, {"covered by another change on the same line": 1})
        # What says so has to be there.
        other = mutant(source, "condition", "a < 5", "True")
        self.assertEqual(len(gaps.compare(source, listing(other, covered=[left]), [change])[0]), 1)
        away = {**cover, "line": 1}
        left = {**left, "covered_by": away}
        self.assertEqual(len(gaps.compare(source, listing(away, covered=[left]), [change])[0]), 1)

    def test_line_endings_and_a_byte_order_mark_do_not_move_a_place(self):
        data = b"\xef\xbb\xbfdef f(a, b):\r\n    return a - b\r\n"
        source = gaps.read(data)
        self.assertEqual(source, "def f(a, b):\n    return a - b\n")
        at = data.index(b"a - b")
        each = {"start": at, "end": at + 5}
        listed = listing(each, skipped=[dict(each)], covered=[{**each, "covered_by": each}])
        place = gaps.in_source(data, listed)["covered"][0]
        self.assertEqual(place["covered_by"]["start"], place["start"])
        for kind in ("mutants", "skipped"):
            place = gaps.in_source(data, listed)[kind][0]
            self.assertEqual(source.encode()[place["start"] : place["end"]], b"a - b")
        self.assertEqual(gaps.read(b"a = 1\rb = 2\r"), "a = 1\nb = 2\n")

    def test_an_operand_of_a_union_of_types_is_no_type(self):
        source = "x = None | int[f(1)]\n"
        change = changed(source, "NumberReplacer", "1", "2")
        self.assertEqual(len(gaps.compare(source, listing(), [change])[0]), 1)
        operator = changed(source, "ReplaceBinaryOperator_BitOr_Add", "|", "+")
        self.assertEqual(gaps.compare(source, listing(), [operator])[0], [])


class SharedWithChaos(unittest.TestCase):
    def test_the_types_and_the_reason_are_those_of_chaos(self):
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../src/python/find.rs")
        with open(path, encoding="utf-8") as file:
            finder = file.read()
        path = os.path.join(os.path.dirname(path), "../switches.rs")
        with open(path, encoding="utf-8") as file:
            self.assertIn(f'const NOT_VALID: &str = "{gaps.NOT_VALID}";', file.read())
        body = re.search(r"const TYPES: .*?= \[(.*?)\];", finder, re.S).group(1)
        self.assertEqual(set(re.findall(r'"(\w+)"', body)), gaps.TYPES)


if __name__ == "__main__":
    unittest.main()
