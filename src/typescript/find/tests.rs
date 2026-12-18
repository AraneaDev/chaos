//! Places, names and what is never changed.

use super::testing::*;
use super::*;
use Mutator::Arithmetic;

/// Line, column and the bytes of every `b + c` in the source.
fn places(src: &str, path: &str) -> Vec<(u32, u32, usize)> {
    let mut places: Vec<_> = (all_with(src, path, &FindOptions::default()).iter())
        .filter(|m| m.original == "b + c")
        .map(|m| {
            assert_eq!(&src[m.span.start..m.span.end], "b + c");
            (m.line, m.column, m.span.start)
        })
        .collect();
    places.dedup();
    places
}

#[test]
fn places_count_lines_and_characters() {
    assert_eq!(
        places("a = b + c;\na = b + c;\n", "a.ts"),
        [(1, 5, 4), (2, 5, 15)]
    );
    assert_eq!(places("a;\r\n  a = b + c;\r\n", "a.ts"), [(2, 7, 10)]);
    assert_eq!(
        places("\u{feff}a = b + c;\na = b + c;", "a.ts"),
        [(1, 5, 7), (2, 5, 18)]
    );
    assert_eq!(
        places("#!/usr/bin/env node\na = b + c;\n", "a.mjs"),
        [(2, 5, 24)]
    );
    assert_eq!(places("f('😀é', b + c);\n", "a.ts"), [(1, 9, 12)]);
    let element = "a = (\n  <p title={b + c}>\n    é {b + c}\n  </p>\n);\n";
    for path in ["a.tsx", "a.jsx", "a.js"] {
        assert_eq!(places(element, path), [(2, 13, 18), (3, 8, 34)], "{path}");
    }
}

#[test]
fn lines_and_kinds_can_be_left_out() {
    let options = FindOptions {
        lines: Some(2..=2),
        off: vec![Mutator::Sign],
        ..FindOptions::default()
    };
    let found = all_with("a = b - c;\na = -b - c;\n", "a.ts", &options);
    assert!(!found.is_empty());
    assert!(
        found
            .iter()
            .all(|m| m.line == 2 && m.mutator != Mutator::Sign)
    );
    assert_eq!(found[0].id, 1);
}

#[test]
fn types_and_declarations_are_never_changed() {
    let src = r#"
import a, { b } from "c" with { type: "json" };
import d = require("d");
import type { e } from "e";
export * from "f";
export { g, h as "i" } from "g";
export { b };
interface J<K = 1> { l: -1 | 2; m(n: "o"): true; [p: string]: false }
type Q = { [R in "s" | "t"]: `u${R}` } extends infer V ? [1, 2] : (a: 1) => 2;
enum W { X = 1 + 2, Y = -1, "z" = X | Y }
declare const aa: 1 | 2;
declare function bb(a: 1): true;
declare class Cc { dd: 1; ee(a: -1): "x" }
declare module "ff" { export const gg = 1; }
declare namespace hh { const ii = 1; }
declare global { interface Window { jj: 1 } }
export type { J };
declare let kk: typeof import("ll");
function mm(a: 1): 1;
function mm(a: 2): 2;
abstract class Nn<T = -1> implements J<-1> {
  declare oo: -1;
  pp?: -1;
  qq!: 5;
  [rr: string]: any;
  abstract ss(a: -1): 1;
  tt(a: 1): 1;
}
"#;
    // The body that the overloads need.
    let src = src.replace(
        "function mm(a: 2): 2;",
        "function mm(a: 2): 2;\nfunction mm(this: 1, a) {}",
    );
    let src = src.replace("  tt(a: 1): 1;\n", "  tt(a: 1): 1;\n  tt(a) {}\n");
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let found = all_with(&src, "a.ts", &options);
    assert!(
        found.is_empty(),
        "{:?}",
        found.iter().map(shown).collect::<Vec<_>>()
    );
}

#[test]
fn code_next_to_types_is_changed() {
    let src = "const a = (b + c) as number;\nconst d = <T,>(e: T) => (b + c)! satisfies 1;\nnamespace F { b + c; }\n";
    assert_eq!(places(src, "a.ts").len(), 3);
    assert_eq!(places("a = <1>(b + c);", "a.ts").len(), 1);
    assert_eq!(places("a<1 | 2>(b + c);", "a.ts").len(), 1);
    assert_eq!(places("export default b + c;", "a.ts").len(), 1);
    assert_eq!(places("export = b + c;", "a.cts").len(), 1);
}

#[test]
fn only_the_arguments_of_a_decorator_are_changed() {
    let src = "@A(b + c) class D { @E.f(b + c) g = 1; @H i() {} constructor(@J(b + c) k) {} }";
    assert_eq!(places(src, "a.ts").len(), 3);
    let options = FindOptions {
        off: vec![Mutator::Number, Arithmetic],
        ..FindOptions::default()
    };
    let found = all_with("@A(1) @b.c @(d()) class E {}", "a.ts", &options);
    assert!(
        found.is_empty(),
        "{:?}",
        found.iter().map(shown).collect::<Vec<_>>()
    );
}

#[test]
fn keys_are_only_changed_when_they_are_worked_out() {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let src =
        "var { 1: a, 'b': c } = d; ({ 'e': f, ['g']: h, 'i'() {} }); class J { 'k' = l; 'm'() {} }";
    let found = all_with(src, "a.ts", &options);
    assert!(
        found.iter().all(|m| m.mutator == Mutator::Collection),
        "{:?}",
        found.iter().map(shown).collect::<Vec<_>>()
    );
    assert_eq!(
        places(
            "a = { [b + c]: 1 }; class D { [b + c] = 1; [b + c]() {} }",
            "a.ts"
        )
        .len(),
        3
    );
    assert_eq!(
        places(
            "var { [b + c]: d = b + c } = e; ({ [b + c]: d } = e);",
            "a.ts"
        )
        .len(),
        3
    );
}

#[test]
fn a_mutant_knows_its_function() {
    let name_in = |src: &str| {
        let found = all_with(src, "a.ts", &FindOptions::default());
        let sum = found.iter().find(|m| m.original == "b + c");
        sum.unwrap_or_else(|| panic!("{src}")).function.clone()
    };
    for (src, name) in [
        ("b + c;", "<module>"),
        ("function f() { b + c; }", "f"),
        ("const f = () => b + c;", "f"),
        ("const f = (function () { b + c; }) as any;", "f"),
        ("const f = function g() { b + c; };", "g"),
        ("const f = [1].map(() => b + c);", "<module>"),
        ("class A { f() { return () => b + c; } }", "A.f"),
        ("class A { #f = () => b + c; }", "A.#f"),
        ("class A { get f() { return b + c; } }", "A.f"),
        ("class A { x = b + c; }", "A"),
        (
            "const A = class { constructor() { b + c; } };",
            "A.constructor",
        ),
        ("const o = { f() { b + c; } };", "f"),
        ("const o = { f: () => b + c, g: 1 };", "f"),
        ("const o = { g: () => 1, f: b + c };", "<module>"),
        ("module.exports = () => b + c;", "exports"),
        ("f = () => b + c;", "f"),
        ("export default () => b + c;", "<module>"),
        ("function f() { function g() { b + c; } }", "f.g"),
        ("function f() { function g() {} b + c; }", "f"),
    ] {
        assert_eq!(name_in(src), name, "{src}");
    }
}

#[test]
fn a_syntax_error_is_one() {
    let error = find_mutants(
        "a = 1;\nb = = 2;\n",
        Path::new("a.ts"),
        &FindOptions::default(),
    );
    let FindError::Syntax(error) = error.unwrap_err() else {
        panic!();
    };
    assert_eq!(error.line, 2);
}
