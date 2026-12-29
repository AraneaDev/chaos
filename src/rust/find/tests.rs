//! Where mutants stand, and what holds for all of them.

use super::testing::*;
use super::*;
use Mutator::{Arithmetic, Number, Unwrap};

#[test]
fn positions_are_right_after_other_signs() {
    for (file, place) in [
        ("fn f() {\n x = b + 1;\n}", (2, 6)),
        ("fn f() {\r\n\r\n x = b + 1;\r\n}", (3, 6)),
        ("\u{feff}fn f() { x = b + 1; }", (1, 14)),
        ("\u{feff}fn f() {\nx = b + 1; }", (2, 5)),
        ("#!/usr/bin/env é\nfn f() { x = b + 1; }", (2, 14)),
        ("\u{feff}#!/a\r\nfn f() { x = b + 1; }", (2, 14)),
        ("fn f() { /* é─ */ x = b + 1; }", (1, 23)),
        ("// ─\nfn f() { let é = \"😀\"; x = b + 1; }", (2, 27)),
        ("/// ─\r\n/** é\n ─ */ fn f() { x = b + 1; }", (3, 20)),
        ("fn f() { a(r#\"é\n\"#, b + 1); }", (2, 5)),
        ("fn f() { println!(\"─ {}\", b + 1); }", (1, 27)),
    ] {
        let found = found_in(file, &FindOptions::default());
        let sums = (found.mutants.iter()).filter(|m| m.mutator == Arithmetic);
        let places: Vec<_> = sums
            .map(|m| (m.line, m.column, &file[m.span.start..m.span.end]))
            .collect();
        assert_eq!(places, [(place.0, place.1, "b + 1"); 4], "{file}");
    }
}

#[test]
fn a_replacement_has_no_line_end() {
    let src = "x = a.map(|b| {\n  // é\n  b.c(\"d\n  e\")\n    .g(\n      1,\n    )\n}).trim();";
    assert_eq!(
        made(src, Unwrap)[0].split_once(" -> ").unwrap().1,
        "&(a.map(|b| { b.c(\"d\\n  e\").g(1,) }))[..]"
    );
    let file = "fn f() -> A {\n  // a\n  A {\n    b: 1, /* c */\n    ..d\n  }\n}";
    assert_eq!(replacements_in(file, Mutator::Collection), ["A { ..d }"]);
}

#[test]
fn mutants_are_in_the_order_of_the_source_and_come_once() {
    let src = "if true { return a.min(1, vec![2, 3]); }\nwhile false { a(); }\nx = !(b && c);";
    let found = found_in(&format!("fn f() {{ {src} }}"), &FindOptions::default());
    let places: Vec<_> = found.mutants.iter().map(|m| (m.line, m.column)).collect();
    assert!(places.len() > 10 && places.is_sorted());
    let mut seen = HashSet::new();
    for (index, m) in found.mutants.iter().enumerate() {
        assert_eq!(m.id, index as u32 + 1);
        assert!(seen.insert((m.span, m.code().to_string())), "{m:?}");
    }
}

#[test]
fn a_mutator_that_is_off_makes_nothing() {
    let file = "pub fn f() -> bool { a(-b + 1 < 2 && c == \"\"); d = e; d += 1; a?; a().b()?;
        for a in vec![1] { continue; } a.trim(); if a { return true; }
        match a { 1 => b, _ => S { a, ..b } } }
        const A: u8 = 1 + 2; unsafe fn g(a: &[u8; 3]) { a[1](!b) }";
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    let kinds: HashSet<Mutator> = (found_in(file, &options).mutants.iter())
        .map(|m| m.mutator)
        .collect();
    assert!(kinds.len() >= 15, "{kinds:?}");
    for kind in kinds {
        let options = FindOptions {
            off: vec![kind],
            ..options.clone()
        };
        let found = found_in(file, &options);
        assert!(found.mutants.iter().all(|m| m.mutator != kind));
        assert!(found.skipped.iter().all(|s| s.mutator != kind));
    }
}

#[test]
fn constants_are_noted() {
    let constant = |text: &str, kind| (1, text.to_string(), kind, CONSTANT);
    for file in [
        "const A: u8 = 1 + B;",
        "static A: u8 = 1 + B;",
        "impl A { const A: u8 = 1 + B; }",
        "trait A { const A: u8 = 1 + B; }",
        "enum A { B = 1 + B }",
        "struct A { b: [u8; 1 + B] }",
        "fn f(a: [u8; 1 + B]) {}",
        "fn f() { [a; 1 + B] }",
        "fn f() { const { 1 + B } }",
        "fn f() { a::<{ 1 + B }>() }",
        "fn f<const A: u8 = { 1 + B }>() {}",
        "type A = B<{ 1 + B }>;",
    ] {
        let found = found_in(file, &FindOptions::default());
        let inside = |m: &&Mutant| [Arithmetic, Number].contains(&m.mutator);
        assert_eq!(found.mutants.iter().filter(inside).count(), 0, "{file}");
        assert_eq!(
            skipped_in(file),
            [constant("1 + B", Arithmetic), constant("1", Number)],
            "{file}"
        );
    }
    for file in [
        "const _: () = assert!(1 + B > a);",
        "static A: B = vec![1 + B];",
        "const A: bool = matches!(a, _ if 1 + B > c);",
    ] {
        assert!(made_in(file, Arithmetic).is_empty(), "{file}");
        assert!(
            skipped_in(file).contains(&constant("1 + B", Arithmetic)),
            "{file}"
        );
    }
    assert_eq!(made_in("const fn f() -> u8 { a + 1 }", Number).len(), 2);
}

/// The compiler works out the constant, and the closure in it runs later.
#[test]
fn a_closure_in_a_constant_changes() {
    for file in [
        "static A: LazyLock<u8> = LazyLock::new(|| b * c);",
        "static A: fn(u8) -> u8 = |b| b * c;",
        "const A: fn(u8) -> u8 = |b| b * c;",
        "impl A { const A: fn(u8) -> u8 = |b| b * c; }",
        "trait A { const A: fn(u8) -> u8 = |b| b * c; }",
        "fn f() { static A: L<u8> = L::<u8>::new(move || { b * c }); }",
        "unsafe fn f() { static A: L<u8> = L::new(|| b * c); }",
        "thread_local! { static A: u8 = b * c; #[x] pub static B: L = L::new(|| d); }",
        "thread_local!(static A: u8 = { b * c });",
    ] {
        assert_eq!(made_in(file, Mutator::Arithmetic).len(), 4, "{file}");
        assert!(
            skipped_in(file)
                .iter()
                .all(|it| it.2 != Mutator::Arithmetic)
        );
    }
    for file in [
        "const A: u8 = B * f(|| 1);",
        "static A: [u8; { || b * c; 1 }] = [1];",
        "static A: L<{ || b * c; 1 }> = L::new(|| [0; { || b; 1 }]);",
        "const A: u8 = const { || b * c };",
        "enum A { B = { || b * c; 1 } }",
        "fn f(a: [u8; { || b * c; 1 }]) {}",
        "thread_local! { static A: u8 = const { b * c }; }",
        "const A: u8 = { fn f(a: [u8; { || b * c; 1 }]) {} 1 };",
    ] {
        assert!(made_in(file, Mutator::Arithmetic).is_empty(), "{file}");
        let noted = skipped_in(file);
        assert!(noted.iter().any(|it| it.3 == CONSTANT), "{file}: {noted:?}");
    }
    // A pattern in one is still a pattern.
    let file = "static A: fn(u8) -> u8 = |b| match b { 1 => 2, _ => 3 };";
    assert!(skipped_in(file).iter().any(|it| it.3 == PATTERN));
}

#[test]
fn nothing_in_test_code_changes() {
    for file in [
        "#[cfg(test)] mod a { fn f() { a(1) } const A: u8 = 1; }",
        "#[cfg(all(unix, test))] fn f() { a(1) }",
        "#[cfg(any(test, all(test, b)))] fn f() { a(1) }",
        "#[test] fn f() { a(1) }",
        "#[tokio::test(flavor = \"a\")] async fn f() { a(1) }",
        "#[rstest] fn f() { a(1) }",
        "#[cfg(test)] impl A { fn f() { a(1) } }",
        "impl A { #[cfg(test)] fn f() { a(1) } }",
        "trait A { #[cfg(test)] fn f() { a(1) } }",
        "impl A { #[cfg(test)] const B: u8 = 1; }",
        "trait A { #[cfg(test)] const B: u8 = 1; }",
        "enum A { #[cfg(test)] B = 1 }",
        "struct A { #[cfg(test)] b: [u8; 1] }",
        "#[cfg(test)] a! { 1 }",
        "impl A { #[cfg(test)] a! { 1 } }",
        "#![cfg(test)] fn f() { a(1) }",
        "#![allow(a)]\n#![cfg(test)]\nfn f() { a(1) }",
    ] {
        let found = found_in(file, &FindOptions::default());
        assert_eq!(found.mutants, [], "{file}");
        assert_eq!(found.skipped, [], "{file}");
    }
    for file in [
        "#[cfg(not(test))] fn f() { a(1) }",
        "#[cfg(any(test, a))] fn f() { a(1) }",
        "#[cfg(feature = \"test\")] fn f() { a(1) }",
        "#[cfg_attr(test, a)] fn f() { a(1) }",
        "fn f() { #[cfg(test)] a(2); #[cfg(test)] let b = 2; a(1); #[cfg(test)] { a(2) } c }",
    ] {
        assert_eq!(made_in(file, Number).len(), 2, "{file}");
    }
}

#[test]
fn a_function_has_the_name_of_what_it_is_in() {
    let file = "fn a() { fn b() { 1; } }
        impl<T> c::Cart<T> { fn total() { 1; } }
        impl A for Cart { fn total() { 1; } }
        impl A for &[u8] { fn d() { 1; } }
        trait B { fn e() { 1; } }
        mod g { mod h { fn i() { 1; } } }";
    let found = found_in(file, &FindOptions::default());
    let mut names: Vec<_> = (found.mutants.iter())
        .filter(|m| m.mutator == Number)
        .map(|m| m.function.as_str())
        .collect();
    names.dedup();
    assert_eq!(
        names,
        ["a::b", "Cart::total", "&[u8]::d", "B::e", "g::h::i"]
    );
}

#[test]
fn what_rust_can_do_is_walked_through() {
    let file = r##"#![allow(x)]
extern crate a;
use a::{b, c as d};
#[derive(Debug)] #[repr(u8)] pub enum E<'a, T: ?Sized + 'a> where T: Fn(u8) -> u8 { A = 1, B(&'a T), C { d: u8 } }
union U { a: u8 }
extern "C" { fn g(a: u8, ...); static H: u8; }
macro_rules! m { ($a:expr) => { $a + 1 }; }
m! { 1 + 2 }
pub trait J: K { type L<'a>: M where Self: 'a; fn n(&self) -> Self::L<'_>; }
impl<T, const N: usize> !Send for O<T, N> {}
async fn p(mut q: u8, &(ref r, _): &(u8, u8), [s, .., t @ 1..]: [u8; 9]) -> impl Sized + use<> {
    let v @ Some(w) = x else { panic!("{y:?}", y = 1) };
    let z = async move |a: u8| -> u8 { a.await? };
    let b = 'a: { if c { break 'a 1 } 2 };
    let d = &raw const e; let f = *g.0.1; let h = i as u8 as char;
    j = (1, 2.0, 'k', b'l', b"m", c"n", br#"o"#, ..=3, .., 1..2);
    let p = for<'a> |q: &'a u8| -> &'a u8 { q };
    (r, s[1], _) = t; u.v[w..][x..y] += z!{ a };
    match b { Some(1 | 2) | None if c => d, E::C { d, .. } => {} ref e @ (0 | 5..=9) => (), _ => loop {} }
    if let Some(a) = b && c || d {}
    while let Some(ref a) = b.c::<u8>() { yield_now().await; }
    return <A as B<C>>::d::<{ 1 }>(-1i8.pow(2), || {}, |_| ());
}
"##;
    // `a && let .. || d` is no Rust.
    let file = file.replace(" && c || d {}", " && (c || d) {}");
    let found = found_in(&file, &FindOptions::default());
    assert!(found.mutants.len() > 40);
}

/// The parser puts the attribute of a statement on the first operand in it.
#[test]
fn a_statement_of_a_test_does_not_change() {
    for statement in [
        "x = 1;",
        "self.n += 1;",
        "a()?;",
        "b().await;",
        "a(1) + 1 < 2;",
        "a(1) as u8 as u16;",
        "a[1] = b(2) + 3;",
        "a(1);",
        "a.b(1);",
        "a(1).b;",
        "[1];",
        "(1, 2);",
        "[1; 2];",
        "loop { a(1) }",
        "while a { b(1) }",
        "for a in b { c(1) }",
        "if a { b(1) }",
        "match a { _ => b(1) }",
        "unsafe { a(1) }",
        "{ a(1) }",
        "async { 1 };",
        "const { 1 };",
        "|| 1;",
        "&a(1);",
        "&raw const a[1];",
        "-1;",
        "!a;",
        "1;",
        "(a = 1);",
        "1..2;",
        "S { a: 1 };",
        "a!(1);",
        "println!(\"{}\", 1 + 2);",
        "return 1;",
        "let a = 1;",
        "let _ = a(1);",
        "const A: u8 = 1;",
    ] {
        let file = format!("fn f() {{ #[cfg(test)] {statement} c; }}");
        let inside = |span: Span| span.start < file.find(" c;").unwrap() && span.start > 8;
        let found = found_in(&file, &FindOptions::default());
        let changes: Vec<_> = found.mutants.iter().filter(|m| inside(m.span)).collect();
        assert!(changes.is_empty(), "{statement}: {changes:?}");
        assert_eq!(found.skipped, [], "{statement}");
    }
    let file = "fn f() { a([#[cfg(test)] 1, 2], #[cfg(test)] 3) }";
    assert_eq!(made_in(file, Number).len(), 2);
    let file = "fn f() -> S { S { #[cfg(test)] a, b, ..c } }";
    assert_eq!(made_in(file, Mutator::Collection).len(), 1);
}
