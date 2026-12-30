"""Tests for cargo_mutants_gaps.py: which changes count as the same, and what is an exception.
Neither program is run: each test writes down what both would list. Run with
`python3 -m unittest discover -s bench`.

The tests at the end ask cargo-mutants itself. They are skipped when version 27.1.0 is not there."""

import os
import tempfile
import unittest

import cargo_mutants_gaps as gaps

BINARY, UNARY, VALUE = "BinaryOperator", "UnaryOperator", "FnValue"
GUARD, ARM, FIELD = "MatchArmGuard", "MatchArm", "StructField"
KINDS = {BINARY: "arithmetic", UNARY: "logic", VALUE: "block", GUARD: "condition", ARM: "match", FIELD: "collection"}


def at(source, text):
    """`(start, end)` in bytes. A `@` in front of the text is not part of the place."""
    before, _, text = text.rpartition("@")
    start = source.index(before + text) + len(before)
    return len(source[:start].encode()), len(source[: start + len(text)].encode())


def place(source, offset):
    before = source.encode()[:offset].decode()
    line = before.count("\n") + 1
    return {"line": line, "column": len(before) - (before.rfind("\n") + 1) + 1}


def theirs(source, genre, text, new, function=None):
    """A change as cargo-mutants lists it."""
    def span(some):
        start, end = at(source, some)
        return {"start": place(source, start), "end": place(source, end)}

    about = {"span": span(function)} if function else None
    return {"genre": genre, "name": "a.rs:1:1: change", "replacement": new, "span": span(text), "function": about}


def ours(source, kind, text, new):
    """A change as Chaos lists it."""
    start, end = at(source, text)
    return {"mutator": kind, "start": start, "end": end, "line": 1, "original": text, "replacement": new, "written": new}


def skip(source, kind, text, reason):
    start, end = at(source, text)
    return {"mutator": kind, "start": start, "end": end, "line": 1, "reason": reason}


class Gaps(unittest.TestCase):
    def compare(self, source, change, *made, skipped=(), left_out=()):
        listing = {"mutants": [ours(source, *each) for each in made]}
        listing["skipped"] = [skip(source, *each) for each in skipped]
        listing["left_out"] = [{**ours(source, *each), "reason": why} for *each, why in left_out]
        return gaps.compare(source.encode(), [theirs(source, *change)], listing)

    def test_a_covered_change_is_no_gap_when_its_cover_is_made_on_the_same_line(self):
        source = "fn a(b: u8) -> bool { b < 5 }"
        change = theirs(source, BINARY, "<", "==")
        cover = ours(source, "condition", "b < 5", "false")
        left = {**ours(source, "boundary", "b < 5", "(b) == (5)"), "covered_by": cover}

        def compare(made, covered):
            listing = {"mutants": made, "skipped": [], "left_out": [], "covered": [covered]}
            return gaps.compare(source.encode(), [change], listing)

        answer = compare([cover], left)
        self.assertEqual(answer, {"counts": {"covered by another change on the same line": 1}, "gaps": []})
        self.assertEqual(len(compare([], left)["gaps"]), 1)
        away = {**cover, "line": 2}
        self.assertEqual(len(compare([away], {**left, "covered_by": away})["gaps"]), 1)

    def assert_same(self, source, change, *made):
        answer = self.compare(source, change, *made)
        self.assertEqual((answer["counts"], answer["gaps"]), ({"the same": 1}, []), (source, made))

    def assert_missing(self, source, change, *made, **more):
        answer = self.compare(source, change, *made, **more)
        self.assertEqual((answer["counts"], len(answer["gaps"])), ({}, 1), (source, made))

    def assert_excused(self, name, source, change, *made, **more):
        answer = self.compare(source, change, *made, **more)
        self.assertEqual((answer["counts"], answer["gaps"]), ({name: 1}, []), (source, made))

    def test_a_change_that_chaos_lacks_is_a_gap(self):
        source = "fn f() -> u8 {\n    a + b\n}"
        answer = self.compare(source, (BINARY, "+", "-"), ("arithmetic", "a + b", "(a) * (b)"))
        gap = {
            "line": 2,
            "kind": "BinaryOperator + with -",
            "original": "a + b",
            "replacement": "a - b",
            "chaos": ["a + b -> (a) * (b)"],
        }
        self.assertEqual((answer["counts"], answer["gaps"]), ({}, [gap]))

    def test_the_same_program_is_the_same_change(self):
        for source, change, made in [
            ("{ x = a /* c + */ + b; }", (BINARY, "*/ @+", "-"), ("arithmetic", "a /* c + */ + b", "(a) - (b)")),
            ("{ é.x(a) + b.c }", (BINARY, "+", "-"), ("arithmetic", "é.x(a) + b.c", "(é.x(a)) - (b.c)")),
            ("{ a * b + c }", (BINARY, "+", "-"), ("arithmetic", "a * b + c", "(a * b) - (c)")),
            ("{ if a < b { c } }", (BINARY, "<", "=="), ("boundary", "a < b", "(a) == (b)")),
            ("{ if (a + 1) < (b + 1) { c } }", (BINARY, "<", "=="), ("boundary", "(a + 1) < (b + 1)", "(a + 1) == (b + 1)")),
            ("{ a && b || c }", (BINARY, "&&", "||"), ("logic", "a && b", "(a) || (b)")),
            ("{ a += 1; }", (BINARY, "+=", "-="), ("assignment", "a += 1", "a -= 1")),
            ("{ x.map(|a| a + 1) }", (BINARY, "+", "-"), ("arithmetic", "a + 1", "(a) - (1)")),
            ("{ x == S { a } }", (BINARY, "==", "!="), ("equality", "x == S { a }", "(x) != (S { a })")),
            ("{ a as u8 + 1 }", (BINARY, "+", "-"), ("arithmetic", "a as u8 + 1", "(a as u8) - (1)")),
            ("{ x::<u8>() + 1 }", (BINARY, "+", "-"), ("arithmetic", "x::<u8>() + 1", "(x::<u8>()) - (1)")),
            ("{ x.map(|a, b| a == b) }", (BINARY, "==", "!="), ("equality", "a == b", "(a) != (b)")),
            ("{ if a { b } *c + d }", (BINARY, "+", "-"), ("arithmetic", "*c + d", "(*c) - (d)")),
            ("{ a += if b { c } else { d }; }", (BINARY, "+=", "-="), ("assignment", "a += if b { c } else { d }", "a -= if b { c } else { d }")),
            ("{ a || match b { C { d } => e } }", (BINARY, "||", "&&"), ("logic", "a || match b { C { d } => e }", "(a) && (match b { C { d } => e })")),
            ("{ a = unsafe { b } as u8 + c; }", (BINARY, "+", "-"), ("arithmetic", "unsafe { b } as u8 + c", "(unsafe { b } as u8) - (c)")),
            ("f(unsafe { b } as u8 + c)", (BINARY, "+", "-"), ("arithmetic", "unsafe { b } as u8 + c", "(unsafe { b } as u8) - (c)")),
            ("{ #![x(y)] a + b }", (BINARY, "+", "-"), ("arithmetic", "a + b", "(a) - (b)")),
            ("{ impl A for B { c } d + e }", (BINARY, "+", "-"), ("arithmetic", "d + e", "(d) - (e)")),
            ("{ fn a() -> B { c } d + e }", (BINARY, "+", "-"), ("arithmetic", "d + e", "(d) - (e)")),
            ("{ for a in b { c - d } }", (BINARY, "-", "+"), ("arithmetic", "c - d", "(c) + (d)")),
            ("{ !a.b() }", (UNARY, "!", ""), ("logic", "!a.b()", "a.b()")),
            ("{ !(a || b) }", (UNARY, "!", ""), ("logic", "!(a || b)", "a || b")),
            ("{ f(- 0.) }", (UNARY, "-", ""), ("sign", "- 0.", "0.")),
            ("{ f(-0e0) }", (UNARY, "-", ""), ("sign", "-0e0", "0e0")),
            ("{ f(-0., 1) }", (UNARY, "-", ""), ("sign", "-0.", "0.")),
            ("{ f(-a) }", (UNARY, "-", ""), ("sign", "-a", "a")),
            ("fn f() { a(); }", (VALUE, "a();", "()"), ("block", "{ a(); }", "{}")),
            ("fn f() -> u8 { a(); 5 }", (VALUE, "a(); 5", "0"), ("block", "{ a(); 5 }", "{ 0 }")),
            ("match a { b if c => d, _ => e }", (GUARD, "if @c", "true"), ("condition", "if @c", "true")),
            ("match a { b => c, _ => d }", (ARM, "b => c,", ""), ("match", "b", "never matches")),
            ("match a { #[x] b | c => d, _ => e }", (ARM, "#[x] b | c => d,", ""), ("match", "b | c", "never matches")),
            ("S { a: 1, b, ..c }", (FIELD, "a: 1,", ""), ("collection", "S { a: 1, b, ..c }", "S { b, ..c }")),
            ("S { a: 1, b, ..c }", (FIELD, "b,", ""), ("collection", "S { a: 1, b, ..c }", "S { a: 1, ..c }")),
        ]:
            self.assert_same(source, change, made)

    def test_another_program_is_a_gap(self):
        for source, change, made in [
            # Brackets that hold a program together count.
            ("{ (a + b) * c }", (BINARY, "*", "/"), ("arithmetic", "(a + b) * c", "a + b / c")),
            ("{ a - b - c }", (BINARY, "a @-", "+"), ("arithmetic", "a - b - c", "(a - b) + (c)")),
            ("{ !a.b() }", (UNARY, "!", ""), ("logic", "!a.b()", "true")),
            ("{ a(b) }", (UNARY, "(", ""), ("call", "a(b)", "a b")),
            ("{ a < 3 }", (BINARY, "<", "=="), ("boundary", "a < 3", "(a) <= (3)")),
            ("{ 'a' + 'b }", (BINARY, "+", "-"), ("arithmetic", "'a' + 'b", "('b') - ('b)")),
            # A text with what looks like a comment in it.
            ('{ a("/*") + b("*/") }', (BINARY, "+", "-"), ("arithmetic", 'a("/*") + b("*/")', '(a("/* */")) - (b(""))')),
            # Another arm, inside of the one that goes.
            ("match a { b => match c { d => e, _ => f }, _ => g }", (ARM, "b => match c { d => e, _ => f },", ""), ("match", "d", "never matches")),
            ("match a { b if c => d, _ => e }", (GUARD, "if @c", "true"), ("condition", "if @c", "false")),
            ("fn f() -> u8 { a(); 5 }", (VALUE, "a(); 5", "0"), ("return", "5", "0")),
        ]:
            self.assert_missing(source, change, made)

    def test_the_same_change_further_on_is_another_one(self):
        source = "{ a + b; a + b; }"
        change = (BINARY, "b; a @+", "-")
        self.assert_missing(source, change, ("arithmetic", "a + b", "(a) - (b)"))

    def test_an_exception_for_a_sign_that_takes_other_sides(self):
        for source, change, made in [
            ("{ a + b % c }", (BINARY, "+", "*"), ("arithmetic", "a + b % c", "(a) * (b % c)")),
            ("{ a || b && c }", (BINARY, "&&", "||"), ("logic", "b && c", "(b) || (c)")),
            ("{ a && b && c }", (BINARY, "a @&&", "||"), ("logic", "a && b", "(a) || (b)")),
            ("{ a as u8 - (b + c) / d }", (BINARY, "-", "/"), ("arithmetic", "a as u8 - (b + c) / d", "(a as u8) / ((b + c) / d)")),
        ]:
            self.assert_excused("exception: " + gaps.OTHER_SIDES, source, change, made)
        # Not when it is another sign, or at another place.
        for source, change, made in [
            ("{ a + b % c }", (BINARY, "+", "*"), ("arithmetic", "a + b % c", "(a) / (b % c)")),
            ("{ a + b % c }", (BINARY, "+", "*"), ("arithmetic", "b % c", "(b) * (c)")),
        ]:
            self.assert_missing(source, change, made)

    def test_an_exception_for_the_same_value_in_another_way(self):
        for new, own in [
            ("vec![]", "Vec::new()"), ('"xyzzy".into()', '"xyzzy".to_string()'), ("Ok(vec![])", "Ok(Vec::new())"),
            ("P::from_iter([a(1)])", "::core::iter::once(a(1)).collect()"),
            ("Some(P::from_iter([Q::from_iter([1])]))", "Some(::core::iter::once(::core::iter::once(1).collect()).collect())"),
            ("([a(1); 2], [vec![1]; N])", "(::core::array::from_fn(|_| a(1)), ::core::array::from_fn(|_| vec![1]))"),
            ("::std::iter::empty()", "::core::iter::empty()"),
            ("Some(::std::iter::once(1))", "Some(::core::iter::once(1))"),
            ("P::from_iter([1])", "::std::iter::once(1).collect()"),
            ("1.try_into().unwrap()", "::std::num::NonZeroU8::new(1).unwrap()"),
            ("Some((-1).try_into().unwrap())", "Some(NonZero::<i8>::new(-1).unwrap())"),
            ("HashSet::from_iter([1])", "std::collections::HashSet::from([1])"),
        ]:
            source = "fn f() -> T { a }"
            self.assert_excused("exception: " + gaps.OTHER_WORDS, source, (VALUE, "a", new), ("block", "{ a }", f"{{ {own} }}"))
        for new, own in [("vec![]", "vec![0]"), ("P::from_iter([1])", "P::from([1])"), ("P::from_iter([1])", "P::from_iter([0])")]:
            self.assert_missing("fn f() -> T { a }", (VALUE, "a", new), ("block", "{ a }", f"{{ {own} }}"))

    def test_an_exception_for_a_value_that_does_not_compile(self):
        def reason(returned, value):
            change = theirs("fn f() { a }", VALUE, "a", value, "fn f() { a }")
            change["function"]["return_type"] = f"-> {returned}"
            return list(gaps.compare(b"fn f() { a }", [change], {"mutants": [], "left_out": [], "skipped": []})["counts"])

        for returned, value in [
            ("Box<str>", 'Box::new("")'),
            ("Box<[u8]>", "Box::new(Vec::leak(vec![0]))"),
            ("Option<Box<dyn Error>>", "Some(Box::new(Default::default()))"),
            ("Option<&'static (dyn Error)>", "Some(Box::leak(Box::new(Default::default())))"),
            ("Cow<'_, T>", "Cow::Owned(Default::default().to_owned())"),
            ("Cow<'_, Text>", "Cow::Borrowed(Default::default())"),
            ("Option<&'a OsStr>", "Some(Box::leak(Box::new(Default::default())))"),
            ("&std::ffi::CStr", "Box::leak(Box::new(Default::default()))"),
            ("(Box<str>, Box<str>)", '(Box::new(""), Box::new("xyzzy"))'),
        ]:
            self.assertEqual(reason(returned, value), ["exception: " + gaps.NO_SUCH_VALUE], returned)
        self.assertEqual(reason("Box<T>", "Box::new(Default::default())"), [])
        self.assertEqual(reason("Box<str>", "Default::default()"), [])
        # `&OsStr` has a default.
        self.assertEqual(reason("Cow<'static, OsStr>", "Cow::Borrowed(Default::default())"), [])
        self.assertEqual(reason("Cow<'_, std::ffi::CStr>", "Cow::Borrowed(Default::default())"), [])
        self.assertEqual(reason("Cow<'_, [u8]>", "Cow::Borrowed(Default::default())"), [])
        self.assertEqual(reason("&OsString", "Box::leak(Box::new(Default::default()))"), [])
        self.assertEqual(reason("(&T, &OsStr)", "(Box::leak(Box::new(Default::default())), Default::default())"), [])
        # The value may be for the part of the type where it is right.
        self.assertEqual(reason("(Box<&str>, Box<str>)", '(Box::new(""), "".into())'), [])
        self.assertEqual(reason("Result<&T, Box<dyn Error>>", "Ok(Box::leak(Box::new(Default::default())))"), [])

    def test_a_function_in_a_function_has_a_body_of_its_own(self):
        source = "fn o() -> V { fn i() -> V { b } i() }"
        inner, outer = "{ b }", "{ fn i() -> V { b } i() }"
        change = (VALUE, "b", "0", "fn i() -> V { b }")
        self.assert_missing(source, change, ("block", outer, "{ 0 }"))
        self.assert_same(source, change, ("block", inner, "{ 0 }"))
        self.assert_missing(source, change, ("block", outer, "{ 0 }"), skipped=[("block", outer, "why")])
        self.assert_excused("skipped: why", source, change, skipped=[("block", inner, "why")])
        change = (VALUE, outer[2:-2], "vec![]", source)
        self.assert_missing(source, change, ("block", inner, "{ Vec::new() }"))
        self.assert_excused("exception: " + gaps.OTHER_WORDS, source, change, ("block", outer, "{ Vec::new() }"))

    def test_a_body_with_an_attribute_in_it(self):
        source = "fn f() -> V { #![allow(x)] b }"
        self.assert_excused("exception: " + gaps.OTHER_WORDS, source, (VALUE, "b", "0"), ("block", "{ #![allow(x)] b }", "{ 0 }"))

    def test_a_value_that_is_there_already_changes_nothing(self):
        self.assert_excused(gaps.NOTHING, "fn f() -> T { Vec::new() }", (VALUE, "Vec::new()", "vec![]"))

    def test_an_exception_for_test_code_that_only_chaos_knows(self):
        change = (BINARY, "+", "-")
        for cfg in ["all(test, unix)", "any(test)", "all(any(test, all(unix, test)))"]:
            source = f"#[cfg({cfg})] #[x] mod a {{ fn f(b: [u8; 3]) {{ b + c }} }}"
            self.assert_excused("exception: " + gaps.TEST_CODE, source, change)
        # What is behind the end of it is no test code.
        for source in [
            "struct A { #[cfg(all(test, unix))] a: u8, b: [u8; 1] } fn f() { b + c }",
            "struct A { #[cfg(all(test, unix))] pub a: u8 } fn f() { b + c }",
            "enum A { B, #[cfg(all(test, unix))] C(u8) } fn f() { b + c }",
            "enum A { #[cfg(all(test, unix))] B { a: u8 }, C } fn f() { b + c }",
            "fn f() { match a { #[cfg(all(test, unix))] B => 1, _ => b + c } }",
            "fn f() { match a { #[cfg(all(test, unix))] B { a } => { 1 } _ => { b + c } } }",
            "fn f() { match a { #[cfg(all(test, unix))] B => match d { _ => 1 } _ => b + c } }",
            "fn f<#[cfg(all(test, unix))] const N: usize>() { b + c }",
            "fn f<A, #[cfg(all(test, unix))] #[x] const N: usize = 1, B>() { b + c }",
            "fn f<'a, #[cfg(all(test, unix))] A: B<C<u8>>>() { b + c }",
            "fn f() { g(|#[cfg(all(test, unix))] a| { b + c }) }",
            "fn f() { g(|a, #[cfg(all(test, unix))] b: u8| { b + c }) }",
            "struct A(#[cfg(all(test, unix))] fn(), [u8; b + c]);",
            "struct A<#[cfg(all(test, unix))] T: B<u8>=u8> { a: [T; b + c] }",
            "fn f() { g(|#[cfg(all(test, unix))] a: u8|| b + c) }",
            "#[cfg(all(test, unix))] proptest! { fn a() {} } fn f() { b + c }",
            "struct A { #[cfg(all(test, unix))] union: u8, b: [u8; 1] } fn f() { b + c }",
        ]:
            self.assert_missing(source, change)
        for source in [
            "fn f() { match a { #[cfg(all(test, unix))] B { a } => { b + c } _ => 1 } }",
            "fn f() { match a { #[cfg(all(test, unix))] B if a => b + c, _ => 1 } }",
            "#[cfg(all(test, unix))] pub(crate) fn f<A, B>(a: A) { b + c }",
            "#[cfg(all(test, unix))] impl<A, B> C<A, B> { fn f() { b + c } }",
            "fn f() { #[cfg(all(test, unix))] if a { 1 } else { b + c } }",
        ]:
            self.assert_excused("exception: " + gaps.TEST_CODE, source, change)
        # An arm that goes, with its attribute.
        arm = "#[cfg(all(test, unix))] B => 1,"
        self.assert_excused("exception: " + gaps.TEST_CODE, f"match a {{ {arm} _ => 2 }}", (ARM, arm, ""))
        self.assert_missing(f"match a {{ {arm} C => 3, _ => 2 }}", (ARM, "C => 3,", ""))
        for before in ["#[cfg(any(test, unix))]", "#[cfg(not(test))]", "#[cfg(all(test, unix))] mod b;", "#[cfg(all(test, unix))] fn g() {}"]:
            self.assert_missing(f"{before} fn f() {{ b + c }}", change)

    def test_what_chaos_skips_is_told_with_its_reason(self):
        source = "const A: u8 = b + c;"
        change = (BINARY, "+", "-")
        self.assert_excused("skipped: constant", source, change, skipped=[("arithmetic", "b + c", "constant")])
        # Another kind, or a place that does not hold the change.
        self.assert_missing(source, change, skipped=[("number", "b + c", "constant")])
        self.assert_missing(source, change, skipped=[("arithmetic", "c", "constant")])

    def test_a_closure_in_a_constant_is_no_constant(self):
        reason = "a constant cannot hold a switch"
        change = ("BinaryOperator", "*", "+")
        for source in [
            "static A: L<u8> = L::new(|| b * c);",
            "const A: fn(u8, u8) -> u8 = |a, b| { d(a, 1); a * b };",
            "impl A { const A: B = B::new(1, move || { if a { b * c } else { 1 } }); }",
        ]:
            self.assert_missing(source, change, skipped=[("arithmetic", "*", reason)])
        for source in [
            "static A: u8 = b * c;",
            "static A: B = b(|a| a, b * c);",
            "static A: B = B::new(|| [0; b * c]);",
            "static A: B = B::new(|| const { b * c });",
            "static A: [u8; { || 1; b * c }] = [1];",
            "const A: u8 = a | b * c;",
            "fn f() { |a| [0; b * c] }",
            "enum A { B = b * c }",
        ]:
            self.assert_excused(f"skipped: {reason}", source, change, skipped=[("arithmetic", "*", reason)])

    def test_each_sign_has_its_kind(self):
        for sign, kind in [("+", "arithmetic"), ("<<=", "assignment"), ("<", "boundary"), ("==", "equality"), ("&&", "logic"), ("&", "arithmetic")]:
            source = f"x = a {sign} b;"
            self.assert_excused("skipped: why", source, (BINARY, sign, "?"), skipped=[(kind, f"a {sign} b", "why")])

    def test_what_chaos_leaves_out_is_told_with_its_reason(self):
        source = "x = a + b;"
        self.assert_excused("left out: why", source, (BINARY, "+", "-"), left_out=[("arithmetic", "a + b", "(a) - (b)", "why")])
        self.assert_missing(source, (BINARY, "+", "-"), left_out=[("arithmetic", "a + b", "(a) * (b)", "why")])

    def test_a_skipped_value_of_a_function(self):
        source = "fn f() -> T { a }\nfn g() -> U { b }"
        change = (VALUE, "a", "T::new(1)", "fn f() -> T { a }")
        self.assert_excused("skipped: many", source, change, skipped=[("block", "T", "many")])
        self.assert_missing(source, change, skipped=[("block", "U", "many")])
        # This one is about a single value.
        own = [("block", "{ a }", gaps.CALLS_ITSELF)]
        self.assert_missing(source, change, skipped=own)
        change = (VALUE, "a", "Default::default()", "fn f() -> T { a }")
        self.assert_excused("skipped: " + gaps.CALLS_ITSELF, source, change, skipped=own)


def installed():
    try:
        return gaps.version(gaps.program()) == gaps.CARGO_MUTANTS
    except OSError:
        return False


@unittest.skipUnless(installed(), f"cargo-mutants {gaps.CARGO_MUTANTS} is not installed")
class WithTheProgram(unittest.TestCase):
    SOURCE = (
        # An arm with a guard is not removed.
        "\ufefffn f(a: u8) -> u8 { a + 1 }\r\nmod gone;\r\n"
        "/* é */ fn g(é: S, b: bool) -> S {\r\n    match b {\r\n        true if !b => S { a: 1, ..é },\r\n        false => é,\r\n        _ => é,\r\n    }\r\n}\r\n"
    )

    def test_places_and_edits_are_those_of_the_program(self):
        with tempfile.TemporaryDirectory() as folder:
            file = os.path.join(folder, "odd.rs")
            with open(file, "w", encoding="utf-8", newline="") as opened:
                opened.write(self.SOURCE)
            found = gaps.cargo_mutants(gaps.program(), file)
            self.assertEqual(os.listdir(folder), ["odd.rs"])
        self.assertEqual({each["genre"] for each in found}, {BINARY, UNARY, VALUE, GUARD, ARM, FIELD})
        source = self.SOURCE.encode()
        for each in found:
            start, end, new = gaps.edit_of(source, each)
            after = (source[:start] + new.encode() + source[end:]).decode()
            changed = [line[1:] for line in each["diff"].splitlines() if line.startswith("+") and not line.startswith("+++")]
            changed = [line.split("/* ~")[0].strip("\ufeff\r ") for line in changed]
            for line in changed:
                self.assertIn(line, after, each["name"])


if __name__ == "__main__":
    unittest.main()
