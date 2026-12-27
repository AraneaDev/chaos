"""Tests for rust_reader.py. Run with `python3 -m unittest discover -s bench`."""

import unittest

import rust_reader as reader


class Tokens(unittest.TestCase):
    def test_tokens(self):
        for code, wanted in [
            ("a/*/* b */*/+c // d\n- e", ["a", "+", "c", "-", "e"]),
            (r"""r#"a"b"# b"\"" 'a' '\'' 'a b'c'""", ['r#"a"b"#', r'b"\""', "'a'", r"'\''", "'a", "b'c'"]),
            ("0..=1.5e-3 a.0.1 1.max(2)", ["0", "..=", "1.5e-3", "a", ".", "0.1", "1", ".", "max", "(", "2", ")"]),
            ("(-0.) 0.. 0.a 0./1", ["(", "-", "0.", ")", "0", "..", "0", ".", "a", "0.", "/", "1"]),
            ("a<<=b>>c::<d>", ["a", "<<=", "b", ">>", "c", "::", "<", "d", ">"]),
            ("r#type br\"a\\\"", ["r#type", 'br"a\\"']),
        ]:
            self.assertEqual([each.text for each in reader.tokens(code)], wanted)

    def ends(self, thing, behind):
        """Whether the thing ends right before what is behind it."""
        found = reader.tokens(f"{thing} {behind}")
        self.assertEqual(" ".join(each.text for each in found[: reader.end_of(found, 0)]), " ".join(each.text for each in reader.tokens(thing)))

    def test_where_a_thing_ends(self):
        for thing, behind in [
            # Macros with a block, which need no `;`.
            ("proptest! { fn a() {} }", "pub fn b() { c }"),
            ("thread_local! { static A: u8 = 1; }", "fn b() { c }"),
            ("a::b! { c, d }", "impl E { f }"),
            ("macro_rules! a { () => {} }", "fn b() { c }"),
            ("a!(b, c);", "d"),
            # Arms without a `,` behind them.
            ("A => match b { _ => 1 }", "B => c,"),
            ("A => if b { 1 } else if c { 2 } else { 3 }", "B => c,"),
            ("A { b } => { c }", "B => d"),
            ("A { b } => c(d, e),", "B => d"),
            ("A => match b { _ => 1 }.c(),", "B => d"),
            ("A => unsafe { b }", "B => d"),
            # Words that are only keywords in some places, as names of a field.
            *((f"{word}: u32,", "a: u8, b: u8") for word in ("union", "default", "auto", "macro_rules", "safe", "r#type")),
            ("pub union: u32,", "a: u8"),
            ("pub(crate) a: u32,", "b: u8"),
            ("A { b: u8 }", ", C"),
            ("a: u8", "}"),
            # Items, with a `,` between their types.
            ("pub(in a) fn b<C, D>(e: C) -> F where C: G, D: H { i }", "fn j() { k }"),
            ("const unsafe extern \"C\" fn a<B, C>() { d }", "fn e() { f }"),
            ("impl<A, B> C<A, B> for D { e }", "fn f() { g }"),
            ("unsafe impl<A, B> C<A, B> for D { e }", "fn f() { g }"),
            ("struct A<B, C>(B, C);", "fn d() { e }"),
            ("struct A<B, C> { b: B }", "fn d() { e }"),
            ("union A { b: B }", "fn d() { e }"),
            ("pub mod a { }", "fn d() { e }"),
            ("mod a;", "fn d() { e }"),
            ("extern \"C\" { fn a(); }", "fn d() { e }"),
            # These go up to their `;`, also behind a block.
            ("const A: B = B { c: 1 };", "fn d() { e }"),
            ("static mut A: B = if c { 1 } else { 2 };", "fn d() { e }"),
            ("let a = b::<C, D>(E { f }) + G { h };", "i"),
            ("let A { b } = c else { return };", "d"),
            ("type A<B, C> = fn(B, C) -> D;", "fn d() { e }"),
            ("use a::{b, c};", "fn d() { e }"),
            # Statements and arguments.
            ("{ a }", "b + c"),
            ("const { a }", "b + c"),
            ("unsafe { a }", ", b"),
            ("async move { a }", ", b"),
            ("static || a,", "b"),
            ("if a { b } else { c }", "d"),
            ("for a in b { c }", "d"),
            ("1,", "a + b"),
            ("fn(A) -> B,", "u8) ; fn c() { d }"),
            ("pub fn(A) -> B,", "u8) ; fn c() { d }"),
        ]:
            with self.subTest(thing):
                self.ends(thing, behind)

    def test_a_thing_that_may_have_ended_has(self):
        # It goes on here. What comes behind the block could also be something new.
        for thing, behind in [("A { b }", "| C => d"), ("A { b }", "if c => d"), ("A { b }", "+ c;"), ("default fn a<B,", "C>() {}")]:
            with self.subTest(thing):
                self.ends(thing, behind)


if __name__ == "__main__":
    unittest.main()
