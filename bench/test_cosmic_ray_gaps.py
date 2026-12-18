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
        # One more than infinity is infinity, which cosmic-ray writes as a name.
        self.assert_same("x = 1e400", "x = inf")

    def test_a_loop_over_nothing(self):
        self.assert_same("for i in (): pass", "for i in []: pass")
        self.assert_different("for i in (1,): pass", "for i in []: pass")
        self.assert_different("x = ()", "x = []")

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

    def test_one_change_that_raises_stands_for_the_others_and_they_are_counted(self):
        none = "an order next to None, made by the one to <"
        text = "an operator after a text, made by the one to -"
        for source, old, name, new, ours, reason in [
            ("x = a is None\n", "is", "Comparison", "Is_GtE", "a < None", none),
            ("x = a is not None\n", "is not", "Comparison", "IsNot_Gt", "a < None", none),
            ("x = None == a\n", "==", "Comparison", "Eq_LtE", "None < a", none),
            ("x = b or a != ( # is <\n None)\n", "!=", "Comparison", "NotEq_Gt", "a < (\n None)", none),
            ("x = 'a%' % b\n", "% b", "Binary", "Mod_Pow", "'a%' - b", text),
            ("x = 'a' % b * c\n", "%", "Binary", "Mod_BitOr", "'a' - b * c", text),
        ]:
            typed = {"GtE": ">=", "Gt": ">", "LtE": "<=", "Pow": "** b", "BitOr": "|"}
            operator = f"Replace{name}Operator_{new}"
            change = changed(source, operator, old, typed[new.split("_")[1]])
            # All of the line but `x = `, up to the comparison itself.
            place = source[source.index("a") if "b or" in source else 4 :].rstrip()
            one = mutant(source, "any", place, ours)
            found, counts = gaps.compare(source, listing(one), [change])
            self.assertEqual((found, dict(counts)), ([], {reason: 1}), source)
            # Without that one nothing stands for it.
            found, _ = gaps.compare(source, listing(), [change])
            self.assertEqual(len(found), 1, source)

    def test_after_a_text_a_division_can_give_a_path(self):
        source = "x = 'a' % b\n"
        ours = mutant(source, "arithmetic", "'a' % b", "'a' - b")
        change = changed(source, "ReplaceBinaryOperator_Mod_Div", "%", "/")
        self.assertEqual(len(gaps.compare(source, listing(ours), [change])[0]), 1)

    def test_an_order_next_to_none_that_becomes_another_order_stays_as_it_is(self):
        source = "x = None >= a\n"
        change = changed(source, "ReplaceComparisonOperator_GtE_Lt", ">=", "<")
        found, counts = gaps.compare(source, listing(), [change])
        reason = "another order next to None, which raises like the one that is there"
        self.assertEqual((found, dict(counts)), ([], {reason: 1}))
        other = changed(source, "ReplaceComparisonOperator_GtE_Eq", ">=", "==")
        self.assertEqual(len(gaps.compare(source, listing(), [other])[0]), 1)

    def test_next_to_none_identity_is_equality(self):
        reason = "identity next to None, which is the same as equality"
        source = "x = a is None\n"
        same = changed(source, "ReplaceComparisonOperator_Is_Eq", "is", "==")
        found, counts = gaps.compare(source, listing(), [same])
        self.assertEqual((found, dict(counts)), ([], {reason: 1}))
        other = changed(source, "ReplaceComparisonOperator_Is_NotEq", "is", "!=")
        self.assertEqual(len(gaps.compare(source, listing(), [other])[0]), 1)
        ours = mutant(source, "equality", "a is None", "a is not None")
        found, counts = gaps.compare(source, listing(ours), [other])
        self.assertEqual((found, dict(counts)), ([], {reason: 1}))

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
        skip = {"line": 1, "mutator": "arithmetic", "reason": "a field", "start": 7, "end": 12}
        sum_ = changed(source, "ReplaceBinaryOperator_Add_Sub", "+", "-")
        number = changed(source, "NumberReplacer", "1", "2")
        found, counts = gaps.compare(source, listing(skipped=[skip]), [sum_, number])
        self.assertEqual([operator for _, operator, _ in found], ["NumberReplacer"])
        self.assertEqual(counts, {"reported as skipped: a field": 1})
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

    def test_line_endings_and_a_byte_order_mark_do_not_move_a_place(self):
        data = b"\xef\xbb\xbfdef f(a, b):\r\n    return a - b\r\n"
        source = gaps.read(data)
        self.assertEqual(source, "def f(a, b):\n    return a - b\n")
        at = data.index(b"a - b")
        each = {"start": at, "end": at + 5}
        listed = {"mutants": [each], "left_out": [], "skipped": [dict(each)]}
        for kind in ("mutants", "skipped"):
            place = gaps.in_source(data, listed)[kind][0]
            self.assertEqual(source.encode()[place["start"] : place["end"]], b"a - b")
        self.assertEqual(gaps.read(b"a = 1\rb = 2\r"), "a = 1\nb = 2\n")

    def test_an_operand_of_a_union_of_types_is_no_type(self):
        source = "x = int | f[1]\n"
        source = source.replace("int", "None")
        change = changed(source, "NumberReplacer", "1", "2")
        self.assertEqual(len(gaps.compare(source, listing(), [change])[0]), 1)
        operator = changed(source, "ReplaceBinaryOperator_BitOr_Add", "|", "+")
        self.assertEqual(gaps.compare(source, listing(), [operator])[0], [])


class SharedWithChaos(unittest.TestCase):
    def test_the_types_and_the_reason_are_those_of_chaos(self):
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../src/python/find.rs")
        with open(path, encoding="utf-8") as file:
            finder = file.read()
        path = os.path.join(os.path.dirname(path), "instrument.rs")
        with open(path, encoding="utf-8") as file:
            self.assertIn(f'const NOT_VALID: &str = "{gaps.NOT_VALID}";', file.read())
        body = re.search(r"const TYPES: .*?= \[(.*?)\];", finder, re.S).group(1)
        self.assertEqual(set(re.findall(r'"(\w+)"', body)), gaps.TYPES)


if __name__ == "__main__":
    unittest.main()
