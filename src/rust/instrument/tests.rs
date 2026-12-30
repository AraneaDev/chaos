use super::*;
use crate::find::FindOptions;
use crate::rust::find::find_mutants;
use Edition::{E2018, E2021, E2024};

fn found(source: &str) -> Found {
    let options = FindOptions {
        strings: true,
        ..FindOptions::default()
    };
    find_mutants(source, &options).unwrap_or_else(|e| panic!("{e} in {source}"))
}

fn all(source: &str, edition: Edition) -> Instrumented {
    let made = instrument(source, &found(source), &Without::default(), 1, edition);
    check(source, &made);
    made
}

/// What holds for each file that is written.
fn check(source: &str, made: &Instrumented) {
    let error = on_stack(STACK_BYTES, || read(&made.source).err()).unwrap();
    if let Some(error) = error {
        panic!("{error} in {}", made.source);
    }
    assert_eq!(source.lines().count(), made.source.lines().count());
    for piece in &made.pieces {
        assert!(!made.source[piece.at.clone()].is_empty());
    }
    for id in &made.switched {
        assert!(
            made.pieces
                .iter()
                .any(|piece| piece.id == *id && piece.is_new_code)
        );
    }
}

/// Only the first change that makes `to` out of `from`, with `on` for its switch.
fn one_in(source: &str, from: &str, to: &str, edition: Edition) -> String {
    let found = found(source);
    let is_it = |m: &&Mutant| m.original == from && m.replacement == to;
    let Some(it) = found.mutants.iter().find(is_it) else {
        let all: Vec<_> = (found.mutants.iter())
            .map(|m| (&m.original, &m.replacement))
            .collect();
        panic!("no such change: {all:?}");
    };
    let others = found.mutants.iter().map(|m| m.id).filter(|id| *id != it.id);
    let without = Without {
        mutants: others.collect(),
        ..Without::default()
    };
    let made = instrument(source, &found, &without, 1, edition);
    check(source, &made);
    assert_eq!(made.switched, [it.id], "{:?}", made.left_out);
    made.source.replace(
        &format!("::chaos_rt::on({:#x})", 1u64 << 32 | u64::from(it.id)),
        "on",
    )
}

fn one(body: &str, from: &str, to: &str) -> String {
    let source = format!("fn f() {{ {body} }}");
    let made = one_in(&source, from, to, E2021);
    let made = made
        .strip_prefix("fn f() { ")
        .and_then(|made| made.strip_suffix(" }"));
    made.unwrap().to_string()
}

/// The reason why this change gets no switch.
fn reason(body: &str, from: &str, to: &str) -> &'static str {
    let source = format!("fn f() {{ {body} }}");
    let found = found(&source);
    let it = (found.mutants.iter()).find(|m| m.original == from && m.replacement == to);
    let id = it.unwrap_or_else(|| panic!("{:?}", found.mutants)).id;
    let mut reasons = Vec::new();
    for edition in [E2018, E2021, E2024] {
        let made = all(&source, edition);
        reasons.push(made.left_out.iter().find(|it| it.id == id).unwrap().reason);
    }
    assert!(reasons.iter().all(|it| *it == reasons[0]));
    reasons[0]
}

#[test]
fn an_expression_gets_its_switches_in_one_row() {
    let made = all("fn f(a: bool) -> bool { let b = !a; b }", E2021);
    assert!(
        made.source
            .contains("let b = (if ::chaos_rt::on(0x100000003){a}else {!a}); "),
        "{}",
        made.source
    );
    assert_eq!(
        one("x = a + b;", "a + b", "(a) - (b)"),
        "x = (if on{(a) - (b)}else {a + b});"
    );
    let made = all("fn f() { x = 5; }", E2021);
    assert!(
        made.source.contains(
            "x = (if ::chaos_rt::on(0x100000003){6}else if ::chaos_rt::on(0x100000004){4}else {5});"
        ),
        "{}",
        made.source
    );
}

#[test]
fn a_block_in_front_does_not_end_it() {
    for (code, inside) in [
        ("unsafe { a } + b", "(unsafe { a } + b)"),
        ("match a { _ => b } + c", "(match a { _ => b } + c)"),
        ("a + b", "a + b"),
    ] {
        let first = code.rsplit_once(" + ").unwrap();
        let to = format!("({}) - ({})", first.0, first.1);
        let made = one(&format!("x = {code};"), code, &to);
        assert_eq!(made, format!("x = (if on{{{to}}}else {{{inside}}});"));
    }
    // An attribute can only stand on a statement.
    assert_eq!(
        one("#[b] a()", "#[b] a()", "()"),
        "(if on{()}else {#[b] a();})"
    );
}

#[test]
fn a_statement_is_left_out() {
    for statement in ["a();", "a.b()?;", "let _ = a();", "a = b;"] {
        assert_eq!(
            one(statement, statement, ";"),
            format!("if !on{{{statement}}}")
        );
    }
    assert_eq!(one("a()", "a()", "()"), "(if on{()}else {a()})");
}

#[test]
fn a_loop_never_starts() {
    assert_eq!(
        one("for a in b() { c }", "b()", "[]"),
        "if !on{for a in b() { c }}"
    );
    assert_eq!(
        one(
            "'a: while let Some(b) = c { d }",
            "let Some(b) = c",
            "false"
        ),
        "if !on{'a: while let Some(b) = c { d }}"
    );
    assert_eq!(
        one("while a { b }", "a", "false"),
        "while (if on{false}else {a}) { b }"
    );
}

#[test]
fn an_if_let_never_matches() {
    let test = "let Some(a) = b";
    let source = "fn f() { if let Some(a) = b { c } }";
    for edition in [E2018, E2021] {
        assert_eq!(
            one_in(source, test, "false", edition),
            "fn f() { match b {Some(a) if !on => { c } _ => {}} }"
        );
    }
    assert_eq!(
        one_in(source, test, "false", E2024),
        "fn f() { if !on && let Some(a) = b { c } }"
    );
    assert_eq!(
        one("if let Some(a) = b { c } else { d }", test, "false"),
        "match b {Some(a) if !on => { c } _ => { d }}"
    );
    assert_eq!(
        one(
            "if a { c } else if let Some(a) = b { c } else if d { e }",
            test,
            "false"
        ),
        "if a { c } else {match b {Some(a) if !on => { c } _ => if d { e }}}"
    );
    assert_eq!(
        one(
            "if let\nSome(\na\n) =\nb\n{ c }",
            "let Some( a ) = b",
            "false"
        ),
        "match\n\n\n\nb\n{Some(a) if !on => { c } _ => {}}"
    );
    // All of them at once.
    let made = all(
        "fn f() { if let A = b { c() } else if let D = e() { g() } else { h() } }",
        E2021,
    );
    assert_eq!(made.left_out, []);
}

#[test]
fn a_let_in_a_row_stays_outside_of_the_brackets() {
    let source = "fn f() { if a && let Some(b) = c && b < 1 { d } }";
    let test = "a && let Some(b) = c && b < 1";
    assert!(one_in(source, test, "false", E2024).contains("if !on && a && let Some(b) = c"));
    let one = one_in(source, "b < 1", "true", E2024);
    assert!(
        one.contains("a && let Some(b) = c && (if on{true}else {b < 1}) {"),
        "{one}"
    );
    assert_eq!(all(source, E2024).left_out, []);
}

#[test]
fn an_arm_is_left_out() {
    let never = "never matches";
    assert_eq!(
        one("match a { 1 | 2 => b, _ => c }", "1 | 2", never),
        "match a { 1 | 2 if !on => b, _ => c }"
    );
    assert_eq!(
        one(
            "match a { b if let Some(c) = d(|| e) => c, _ => f }",
            "b",
            never
        ),
        "match a { b if !on && let Some(c) = d(|| e) => c, _ => f }"
    );
    let source = "fn f() { match a { b if c || d => c, _ => f } }";
    let options = FindOptions {
        off: vec![Mutator::Condition, Mutator::Logic],
        ..FindOptions::default()
    };
    let found = find_mutants(source, &options).unwrap();
    let made = instrument(source, &found, &Without::default(), 1, E2021).source;
    assert!(
        made.contains("b if !::chaos_rt::on(0x100000002) && (c || d) => c"),
        "{made}"
    );
}

/// The source with a switch for each change of a pattern, and nothing else.
fn narrowed(source: &str, edition: Edition) -> String {
    let mut found = found(source);
    (found.mutants).retain(|m| matches!(m.place, Place::Pattern { .. }));
    let made = instrument(source, &found, &Without::default(), 1, edition);
    check(source, &made);
    assert_eq!(made.left_out, []);
    let mut text = made.source;
    for (index, m) in found.mutants.iter().enumerate() {
        let on = format!("::chaos_rt::on({:#x})", 1u64 << 32 | u64::from(m.id));
        text = text.replace(&on, &format!("on{}", index + 1));
    }
    text
}

#[test]
fn a_guard_looks_at_the_value_again() {
    let test = "(match (match a { 1 => 1, 2 => 2, _ => 0 }, match a { 2 => 2, 1 => 1, _ => 0 }) \
                { (1, 1) => !on1, (2, 2) => !on2, _ => true })";
    for edition in [E2021, E2024] {
        assert_eq!(
            narrowed("fn f() { match a { 1 | 2 => b, _ => c } }", edition),
            format!("fn f() {{ match a {{ 1 | 2 if {test} => b, _ => c }} }}")
        );
        assert_eq!(
            narrowed("fn f() { matches!(a, 1 | 2 if b || c) }", edition),
            format!("fn f() {{ matches!(a, 1 | 2 if {test} && (b || c)) }}")
        );
    }
    let source = "fn f() { match a { 1 | 2 if let Some(b) = c => b, _ => c } }";
    assert!(narrowed(source, E2024).contains(&format!("if {test} && let Some(b) = c =>")));
    let source = "fn f() { if c && let 1 | 2 = a && d {} }";
    assert!(narrowed(source, E2024).contains(&format!("if c && {test} && let 1 | 2 = a && d {{")));
    let source = "fn f() { if let 1 | 2 = a() { b } }";
    assert!(narrowed(source, E2024).contains("if let ref chaos_seen @ (1 | 2) = a() && (match"));
    let source = "fn f() { if let 1 | 2 = a { b } }";
    assert_eq!(
        narrowed(source, E2024),
        format!("fn f() {{ if {test} && let 1 | 2 = a {{ b }} }}")
    );
    assert_eq!(
        narrowed(source, E2021),
        format!("fn f() {{ match a {{1 | 2 if {test} => {{ b }} _ => {{}}}} }}")
    );
}

#[test]
fn a_guard_gives_nothing_a_name() {
    let source = "fn f() { match a { B(b, 1..=5) | C { b, c: ref d @ 7, .. } => e, _ => f } }";
    let made = narrowed(source, E2021);
    let (one, two) = ("B(_, 1..=5)", "C { b: _, c:  7, .. }");
    for part in [
        format!("(match a {{ {one} => 1, {two} => 2, _ => 0 }}"),
        // The end of the range only goes where nothing else takes it.
        format!(
            "(match a {{ {two} => true, B(_, (1)) | {two} => !on2, B(_, (5)) | {two} => !on3, \
                 B(_, (2..=5)) | {two} => true, B(_, (1..5)) | {two} => true, _ => true"
        ),
    ] {
        assert!(made.contains(&part), "{part} in {made}");
    }
}

#[test]
fn what_has_no_name_is_held() {
    for value in [
        "a()", "(a, b)", "a.b()?", "&a", "A", "B::C", "A.b", "a[b + 1]",
    ] {
        let made = narrowed(
            &format!("fn f() {{ match {value} {{ 1 | 2 => b, _ => c }} }}"),
            E2021,
        );
        let start =
            format!("match {value} {{ ref chaos_seen @ (1 | 2) if (match (match *chaos_seen {{");
        assert!(made.contains(&start), "{made}");
    }
    for value in ["a", "(a)", "self.b", "*a", "a[0]", "a[b].c", "a[B]"] {
        let made = narrowed(
            &format!("fn f() {{ match {value} {{ 1 | 2 => b, _ => c }} }}"),
            E2021,
        );
        assert!(!made.contains("chaos_seen"), "{made}");
    }
}

#[test]
fn a_range_that_is_an_alternative_keeps_its_place() {
    let made = narrowed("fn f() { match a { 0 | 1..=3 => b, _ => c } }", E2021);
    let test = "(match a { 0 => true, 0 | (1) => !on3, 0 | (3) => !on4, \
                0 | (2..=3) => true, 0 | (1..3) => true, _ => true })";
    for text in [test, "match a { 0 => 1, 1..=3 => 2,"] {
        assert!(made.contains(text), "{made}");
    }
}

/// Whether the guard holds the value, and does not read it again.
fn is_held(source: &str, edition: Edition) -> bool {
    narrowed(source, edition).contains("ref chaos_seen @ (")
}

#[test]
fn a_name_that_is_in_the_value_too_does_not_hide_it() {
    for (value, pattern, expected) in [
        ("s", "[1 | 2, s @ ..]", true),
        ("s", "[1 | 2, t @ ..]", false),
        ("(s)", "A { s, t: 1 | 2 }", true),
        ("v[i]", "(i, 1 | 2)", true),
        ("v[N]", "(N, 1 | 2)", true),
        ("*s.t", "(ref s, 1 | 2)", true),
        // Only a field has the name.
        ("a.s", "[1 | 2, s @ ..]", false),
        // The name is the same value.
        ("s", "s @ (1 | 2)", false),
        ("s", "ref s @ (1 | 2)", true),
        ("s.0", "s @ (1 | 2)", true),
    ] {
        let source = format!("fn f() {{ match {value} {{ {pattern} => b, _ => c }} }}");
        assert_eq!(is_held(&source, E2021), expected, "{source}");
        let source = format!("fn f() {{ matches!({value}, {pattern} if b) }}");
        assert_eq!(is_held(&source, E2024), expected, "{source}");
        let source = format!("fn f() {{ if let {pattern} = {value} {{}} }}");
        assert_eq!(is_held(&source, E2021), expected, "{source}");
        // The switches stand before it.
        assert!(!is_held(&source, E2024), "{source}");
    }
    let source = "fn f() { match s { [_, s @ ..] if let [1 | 2, s @ ..] = s => b, _ => c } }";
    assert!(!is_held(source, E2024));
}

#[test]
fn a_move_closure_takes_nothing_more() {
    for (closure, count) in [
        ("move || match s { (1 | 2, s) => s, _ => c }", 2),
        ("async move { match s { (1 | 2, s) => s, _ => c } }", 2),
        ("|| match s { (1 | 2, s) => s, _ => c }", 0),
        ("move || match s { (1 | 2, t) => t, _ => c }", 0),
        ("(move || a, match s { (1 | 2, s) => s, _ => c })", 0),
    ] {
        let made = all(&format!("fn f() {{ g({closure}) }}"), E2021);
        let left_out = made.left_out.iter().filter(|it| it.reason == TAKES_MORE);
        assert_eq!(left_out.count(), count, "{closure}");
    }
}

#[test]
fn a_constant_is_not_a_name() {
    // Each alternative has to give the same names.
    let made = narrowed(
        "fn f() { match a { (low, 1) | (4, 2) => b, _ => c } }",
        E2021,
    );
    assert!(
        made.contains("match a { (low, 1) => 1, (4, 2) => 2,"),
        "{made}"
    );
}

#[test]
fn all_changes_of_an_arm_share_a_guard() {
    let source = "fn f() { match a { 1 | 2 => b, _ => c } if let 1 | 2 = a {} }";
    let made = all(source, E2021);
    assert_eq!(made.left_out, []);
    assert!(
        made.source.contains("1 | 2 if !::chaos_rt::on("),
        "{}",
        made.source
    );
    let source = "fn f() { match a { b if c => d, 1 | 2 if c => d, _ => e } }";
    all(source, E2024);
}

#[test]
fn a_while_let_can_hold_none_before_2024() {
    let source = "fn f() { while let 1 | 2 = a {} }";
    for edition in [E2018, E2021] {
        let made = all(source, edition);
        let reasons = made.left_out.iter().filter(|it| it.reason == OLD_LET);
        assert_eq!(reasons.count(), 2);
    }
    assert_eq!(all(source, E2024).left_out, []);
}

#[test]
fn a_pattern_in_an_assert_changes_with_all_of_that() {
    let source = "fn f() { assert!(matches!(a, 1 | 2)); }";
    let made = one_in(source, "1", "without 1", E2021);
    assert_eq!(
        made,
        "fn f() { (if on{assert!(matches!(a,  2))}else {assert!(matches!(a, 1 | 2))}); }"
    );
}

#[test]
fn a_guard_does_not_grow_without_end() {
    let list = |count: usize| {
        let cases: Vec<String> = (0..count).map(|it| format!("\"{it:04}\"")).collect();
        format!(
            "fn f() {{ match a {{ {} => b, 5 | 6 => c, _ => d }} }}",
            cases.join(" | ")
        )
    };
    let left_out = |count: usize| all(&list(count), E2021).left_out.len();
    assert_eq!(left_out(500), 0);
    let left = all(&list(1000), E2021).left_out;
    assert_eq!(left.len(), 1000);
    assert!(left.iter().all(|it| it.reason == TOO_OFTEN));
}

#[test]
fn an_arm_without_a_comma_gets_one() {
    let source = "fn f() -> u8 { match a { b => loop { c() } _ => unsafe { d } } }";
    let made = all(source, E2021);
    assert!(made.source.contains("}),"), "{}", made.source);
}

#[test]
fn a_body_gives_a_value_at_once() {
    let source = "fn f() -> u8 { a(); b }";
    let made = one_in(source, "{ a(); ... }", "{ 0 }", E2021);
    assert_eq!(made, "fn f() -> u8 {if on{return { 0 };} a(); b }");
    let source = "fn f() -> u8 {\n    //! a\n    b\n}";
    let made = one_in(source, "{ b }", "{ 0 }", E2021);
    assert_eq!(
        made,
        "fn f() -> u8 {\n    //! a\nif on{return { 0 };}    b\n}"
    );
}

#[test]
fn a_number_takes_the_as_behind_it_along() {
    assert_eq!(
        one("x = 5 as u64 + 1;", "5", "6"),
        "x = (if on{(6) as u64}else {5 as u64}) + 1;"
    );
    assert_eq!(
        one("x = -5 as u8;", "-5", "-4"),
        "x = (if on{(-4) as u8}else {-5 as u8});"
    );
    assert_eq!(
        one("x = { 5 } as u64;", "5", "4"),
        "x = (if on{({ (4) } as u64)}else {({ 5 } as u64)});"
    );
    assert_eq!(
        one("x = (a + 5) as u64;", "5", "4"),
        "x = (a + (if on{4}else {5})) as u64;"
    );
}

#[test]
fn a_reference_that_stays_changes_as_a_whole() {
    assert_eq!(one("x = &1;", "1", "2"), "x = (if on{&(2)}else {&1});");
    assert_eq!(
        one("x = &[A, B(1)];", "1", "2"),
        "x = (if on{&[A, B((2))]}else {&[A, B(1)]});"
    );
    assert_eq!(
        one("x = &[a, 1];", "1", "2"),
        "x = &[a, (if on{2}else {1})];"
    );
    assert_eq!(
        one("x = &mut [1];", "1", "2"),
        "x = &mut [(if on{2}else {1})];"
    );
    let table = format!("x = &[{}7];", "5, ".repeat(6000));
    assert!(one(&table, "7", "8").ends_with("5, (if on{8}else {7})];"));
}

#[test]
fn a_part_of_what_goes_away_changes_with_all_around_it() {
    let chain = "g(a().trim()).b()";
    assert_eq!(
        one(&format!("x = {chain};"), "a().trim()", "&(a())[..]"),
        format!("x = (if on{{g((&(a())[..])).b()}}else {{{chain}}});")
    );
    // The chain itself ends with something of its own.
    let chain = "S::from(x).trim().to_string()";
    assert_eq!(
        one(
            &format!("g({chain});"),
            chain,
            "(&(S::from(x))[..]).to_string()"
        ),
        format!("g((if on{{(&(S::from(x))[..]).to_string()}}else {{{chain}}}));")
    );
    assert_eq!(
        one("println!(\"{}\", a().trim());", "a().trim()", "&(a())[..]"),
        "(if on{println!(\"{}\", (&(a())[..]))}else {println!(\"{}\", a().trim())});"
    );
    assert_eq!(
        one("s += a().trim();", "a().trim()", "&(a())[..]"),
        "(if on{s += (&(a())[..])}else {s += a().trim()});"
    );
    assert_eq!(
        one("g(a.trim());", "a.trim()", "&(a)[..]"),
        "g((if on{&(a)[..]}else {a.trim()}));"
    );
}

#[test]
fn a_place_is_not_copied() {
    // `max` gives a part of what `a.b()` made, and its `d` is changed where it is.
    let chain = "a.b().iter_mut().max().unwrap()";
    let other = "(a.b().iter_mut().min()).unwrap()";
    for around in ["g(&mut @.d)", "@.d = 1"] {
        assert_eq!(
            one(&format!("{};", around.replace('@', chain)), chain, other),
            format!(
                "(if on{{{}}}else {{{}}});",
                around.replace('@', &format!("({other})")),
                around.replace('@', chain)
            )
        );
    }
    for pattern in ["S { d }", "ref mut d"] {
        let body = format!("let {pattern} = {chain}.d;");
        assert_eq!(reason(&body, chain, other), WORKS_ON_COPY);
    }
    // Here the value itself is taken.
    assert_eq!(
        one(&format!("let d = {chain};"), chain, other),
        format!("let d = (if on{{{other}}}else {{{chain}}});")
    );
}

/// What the head of a `match` makes goes away behind the whole of it.
#[test]
fn a_head_changes_with_all_behind_it() {
    let (chain, other) = ("a().first()", "a().last()");
    for (before, whole, behind) in [
        ("x = ", "match @ { b => c }", ";"),
        ("let x = ", "match @ { b => c }", ";"),
        ("return ", "match @ { b => c }", ";"),
        ("x = ", "match @.d { ref mut b => c }", ";"),
        ("x = ", "match @ { b => c }.d(1..)", ";"),
        ("match b { c => ", "match @ { b => c }", ", }"),
    ] {
        let (copy, whole) = (
            whole.replace('@', &format!("({other})")),
            whole.replace('@', chain),
        );
        assert_eq!(
            one(&format!("{before}{whole}{behind}"), chain, other),
            format!("{before}(if on{{({copy})}}else {{({whole})}}){behind}")
        );
    }
    for (body, expected) in [
        // Without a sign behind it, it would be called with what follows.
        (
            "for b in @ {} (c)()",
            "(if on{(for b in (a().last()) {})}else {(for b in a().first() {})}); (c)()",
        ),
        (
            "if b {} else if let c = @ {}",
            "if b {} else {(if on{(if let c = (a().last()) {})}else {(if let c = a().first() {})})}",
        ),
        (
            "d && if let c = @ { e } else { f }",
            "d && (if on{(if let c = (a().last()) { e } else { f })}else {(if let c = a().first() { e } else { f })})",
        ),
        (
            "'b: while let c = @ { break 'b; }",
            "(if on{('b: while let c = (a().last()) { break 'b; })}else {('b: while let c = a().first() { break 'b; })})",
        ),
        // Each round of a loop and each test ends what is made in it.
        ("if @ {}", "if (if on{a().last()}else {a().first()}) {}"),
    ] {
        assert_eq!(one(&body.replace('@', chain), chain, other), expected);
    }
    // What is there for good can change where it is.
    assert_eq!(
        one("match a.first() {}", "a.first()", "a.last()"),
        "match (if on{a.last()}else {a.first()}) {}"
    );
}

/// Each change of a table that is one constant has all of the table in it.
#[test]
fn a_table_is_not_copied_without_end() {
    let table = |numbers: usize| {
        let source = format!(
            "fn f() {{ x = &[{}]; y = &[1]; }}",
            "0xabcdef, ".repeat(numbers)
        );
        let made = all(&source, E2021);
        let few: Vec<&str> = made.left_out.iter().map(|it| it.reason).collect();
        (made.source.len(), made.switched.len(), few)
    };
    let (_, switched, left_out) = table(100);
    assert_eq!((switched, left_out.len()), (205, 0));
    let (size, switched, left_out) = table(800);
    assert!(size < 400_000, "{size}");
    // Also those of the other table, which is small.
    assert!(
        switched > 20 && switched + left_out.len() == 1605,
        "{switched}"
    );
    let reason = "in code that would be there too many times, once for each change in it";
    assert!(left_out.iter().all(|it| *it == reason));
    // Of an `assert!` too.
    let source = format!("fn f() {{ assert!(g(&[{}])); }}", "a + b, ".repeat(1400));
    let made = all(&source, E2021);
    assert!(made.source.len() < 400_000, "{}", made.source.len());
    assert!(made.switched.len() > 20 && made.left_out.iter().all(|it| it.reason == reason));
}

/// The compiler only sees that it divides by zero when the switch is around both.
#[test]
fn what_the_compiler_can_refuse_is_shown_to_it() {
    for (code, from, to) in [
        ("a / 1", "1", "0"),
        ("a(b) % 1", "1", "0"),
        ("a << 31", "31", "32"),
        ("a >> 0x7u8", "0x7u8", "0x8u8"),
        ("a /= 1", "1", "0"),
        ("a <<= 63", "63", "64"),
    ] {
        let changed = code.replace(from, &format!("({to})"));
        assert_eq!(
            one(&format!("{code};"), from, to),
            format!("(if on{{{changed}}}else {{{code}}});")
        );
    }
    for code in ["a / 2", "a << 30", "1 / a", "a - 1"] {
        let number = code.split(' ').find(|it| it.parse::<u8>().is_ok()).unwrap();
        let more = (number.parse::<u8>().unwrap() + 1).to_string();
        let made = one(&format!("x = {code};"), number, &more);
        let switch = format!("(if on{{{more}}}else {{{number}}})");
        assert_eq!(made, format!("x = {};", code.replace(number, &switch)));
    }
    let shown = |base: &str| {
        let seen = format!("if !on {{ match {base}[(2)] {{ _ => () }} }} 2");
        format!("{base}[(if on{{({{ {seen} }})}}else {{1}})]")
    };
    for (before, base, behind) in [
        ("x = ", "a", ";"),
        ("x = b + ", "self.a.0", ";"),
        ("f(", "(*a)", ");"),
        ("let b = ", "a[0]", ";"),
        ("println!(\"{}\", ", "a", ");"),
        ("x[b] = ", "a", ";"),
        ("if ", "a", " == b {}"),
    ] {
        let made = one(&format!("{before}{base}[1]{behind}"), "1", "2");
        assert_eq!(made, format!("{before}{}{behind}", shown(base)));
    }
    // What is looked at once more here can be borrowed, or do something.
    for body in [
        "a[@] = b;",
        "a[@] += b;",
        "x = &mut a[@];",
        "a[@].push(b);",
        "a[@].b = c;",
        "x = a()[@];",
        "x = a.b()[@];",
        "x = a[b()][@];",
        "match a[@] { ref mut b => c }",
        "let ref mut b = a[@];",
        "if let Some(b) = a[@] {}",
    ] {
        let made = one(&body.replace('@', "1"), "1", "2");
        assert_eq!(made, body.replace('@', "(if on{2}else {1})"));
    }
}

#[test]
fn a_head_with_too_much_behind_it_is_left_out() {
    let rest = "d();".repeat(places::MAX_COPY / 4);
    let source = |head: &str| format!("{head} {{ {rest} }}");
    for head in [
        "match a().first()",
        "for b in a().first()",
        "if let b = a().first()",
    ] {
        let mut body = source(head);
        if head.starts_with("match") {
            body = format!("{head} {{ b => {{ {rest} }} }}");
        }
        assert_eq!(reason(&body, "a().first()", "a().last()"), TOO_LONG_BEHIND);
    }
}

#[test]
fn heads_in_heads_do_not_multiply() {
    let deep = |times: usize| {
        let source = format!(
            "fn f() {{ x = {}a().first(){}; }}",
            "match ".repeat(times),
            " { b => c().last() }".repeat(times)
        );
        all(&source, E2021).source.len()
    };
    assert!(deep(40) < 5 * deep(20), "{} {}", deep(40), deep(20));
    let deep = |times: usize| {
        let source = format!(
            "fn f() {{ x = {}a{}; }}",
            "match a().first() { b => ".repeat(times),
            " }".repeat(times)
        );
        all(&source, E2021).source.len()
    };
    assert!(deep(40) < 5 * deep(20), "{} {}", deep(40), deep(20));
}

/// The compiler refuses more with a switch than by hand: a value that is gone at its end, or one that
/// is moved away or gets its first value only when the change is off.
#[test]
fn what_only_a_switch_can_break_is_said_so() {
    let source = "fn f() { let Some(b) = a().first() else { return }; c(1 + 2); }";
    let found = found(source);
    let without = Without {
        mutants: found.mutants.iter().map(|m| m.id).collect(),
        ..Without::default()
    };
    let made = instrument(source, &found, &without, 1, E2021);
    for m in &found.mutants {
        let reason = made
            .left_out
            .iter()
            .find(|it| it.id == m.id)
            .unwrap()
            .reason;
        let is_part = m.original == "a().first()";
        let is_left_out = matches!(m.place, Place::Statement { .. });
        assert_eq!(
            reason,
            if is_part || is_left_out {
                NO_COMPILE_BEHIND
            } else {
                NO_COMPILE
            }
        );
    }
}

/// Before edition 2024 an `if let` becomes a `match`, and other switches can go around the same.
#[test]
fn an_if_let_with_a_switch_around_it_is_written_inside_of_that() {
    for source in [
        "fn c(x: Option<bool>, z: bool) -> bool { z && if let Some(a) = x { a } else { false } }",
        "fn c() { if if let a = b { c } else { false } {} }",
        "fn c() { while if let a = b { c } else { false } {} }",
        "fn c() { if z && if let a = b { c } else { false } {} }",
        "fn c() { x = if let a = b().first() { c } else { d }; }",
        "fn c() { if a {} else if let a = b().first() { c } else { d } }",
        "fn c() { for a in b().first() {} for a in b().last() {} }",
    ] {
        for edition in [E2018, E2021, E2024] {
            let made = all(source, edition);
            assert_eq!(made.left_out, [], "{source}");
        }
    }
}

#[test]
fn an_assert_shows_the_code_that_was_there() {
    assert_eq!(
        one("assert!(a < b);", "a < b", "(a) <= (b)"),
        "(if on{assert!(((a) <= (b)))}else {assert!(a < b)});"
    );
    assert_eq!(
        one("assert!(a < b, \"c\");", "a < b", "(a) <= (b)"),
        "assert!((if on{(a) <= (b)}else {a < b}), \"c\");"
    );
    assert_eq!(
        one("assert!({ a(); b });", "a();", ";"),
        "(if on{assert!({ ; b })}else {assert!({ a(); b })});"
    );
    assert_eq!(
        one("assert! { a < b } c()", "a < b", "true"),
        "(if on{assert! { (true) }}else {assert! { a < b }}); c()"
    );
    assert_eq!(
        reason("assert!({ for a in b {} c });", "b", "[]"),
        IN_ASSERT
    );
    let long = format!("assert!(a{});", " | b".repeat(3000));
    assert!(
        all(&format!("fn f() {{ {long} }}"), E2021)
            .left_out
            .iter()
            .all(|it| it.reason == TOO_LARGE)
    );
}

const CONSTANT: &str = "pub const fn a(b: u8) -> u8 { fn c() -> u8 { 1 } b + 1 }\nconst fn d() {}";

#[test]
fn a_const_fn_with_changes_is_none_any_more() {
    let made = all(CONSTANT, E2021);
    assert!(made.source.starts_with("pub  fn a("), "{}", made.source);
    assert!(made.source.ends_with("\nconst fn d() {}"));
    let names: Vec<&str> = (made.functions.iter())
        .map(|it| {
            made.source[it.at.clone()]
                .trim_start()
                .split('(')
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(names, ["fn a", "fn c", "const fn d"]);
    let places: Vec<_> = made.functions.iter().map(|it| it.const_at).collect();
    assert_eq!(places, [Some(4), None, CONSTANT.find("const fn d")]);
    let count: Vec<_> = made.functions.iter().map(|it| it.mutants.len()).collect();
    assert_eq!(count.iter().sum::<usize>(), made.switched.len());
    assert!(count[0] > 0 && count[1] > 0 && count[2] == 0);
}

#[test]
fn a_function_that_has_to_stay_const_has_no_switch() {
    let found = found(CONSTANT);
    let without = Without {
        keep_const: [4].into(),
        ..Without::default()
    };
    let made = instrument(CONSTANT, &found, &without, 1, E2021);
    check(CONSTANT, &made);
    assert!(
        made.source
            .starts_with("pub const fn a(b: u8) -> u8 { fn c() -> u8 {if")
    );
    assert!(made.source.contains(" b + 1 }"));
    assert!(!made.left_out.is_empty() && !made.switched.is_empty());
    assert!(
        made.left_out
            .iter()
            .all(|it| it.reason == "a constant uses this function")
    );
}

#[test]
fn what_a_build_took_out_is_left_out() {
    let source = "fn f() { a(); b(); }";
    let found = found(source);
    let without = Without {
        mutants: [2].into(),
        ..Without::default()
    };
    let made = instrument(source, &found, &without, 1, E2021);
    assert_eq!(
        made.left_out,
        [LeftOut {
            id: 2,
            reason: NO_COMPILE_BEHIND
        }]
    );
    assert_eq!(made.switched.len(), found.mutants.len() - 1);
}

#[test]
fn a_piece_says_what_is_new_and_what_was_there() {
    let source = "fn f() { x = a + b; }";
    let found = found(source);
    let made = all(source, E2021);
    let id = (found.mutants.iter())
        .find(|m| m.replacement == "(a) % (b)")
        .unwrap()
        .id;
    let pieces: Vec<_> = (made.pieces.iter().filter(|it| it.id == id))
        .map(|it| (&made.source[it.at.clone()], it.is_new_code))
        .collect();
    let new = format!(
        "if ::chaos_rt::on({:#x}){{(a) % (b)}}",
        1u64 << 32 | u64::from(id)
    );
    assert_eq!(pieces, [(new.as_str(), true), ("a + b", false)]);
}

#[test]
fn the_number_of_the_build_is_in_each_switch() {
    let source = "fn f() { a(); }";
    let made = instrument(source, &found(source), &Without::default(), u32::MAX, E2021);
    assert!(
        made.source.contains("on(0xffffffff00000002)"),
        "{}",
        made.source
    );
}

#[test]
fn what_is_no_code_stays_as_it_is() {
    let source = "\u{feff}#!/bin/a\r\n//! é\r\nstatic A: Lock = 1; // a + b\r\n/* c\r\n */ fn f() -> u8 {\r\n\t// a\r\n\td /* e */ + 1 // f\r\n}\r\n";
    let made = all(source, E2021);
    assert!(made.has_statics);
    assert!(made.source.starts_with(
        "\u{feff}#!/bin/a\r\n//! é\r\nstatic A: Lock = 1; // a + b\r\n/* c\r\n */ fn f() -> u8 {if"
    ));
    assert!(made.source.ends_with("d /* e */ + (if ::chaos_rt::on(0x100000007){2}else if ::chaos_rt::on(0x100000008){0}else {1})}) // f\r\n}\r\n"), "{}", made.source);
}

#[test]
fn a_file_that_cannot_be_read_stays_as_it_is() {
    let found = found("fn f() { a(); }");
    let made = instrument("fn f( {", &found, &Without::default(), 1, E2021);
    assert_eq!(made.source, "fn f( {");
    assert!(made.left_out.iter().all(|it| it.reason == BREAKS_FILE));
    assert_eq!(made.left_out.len(), found.mutants.len());
}

#[test]
fn deep_code_is_written() {
    for (code, times) in [
        ("a + (", 190),
        ("if a { ", 1500),
        ("g(b.c().first(), ", 300),
    ] {
        let ends = if code.ends_with("{ ") { "}" } else { ")" };
        let source = format!(
            "fn f() {{ x = {}a{}; }}",
            code.repeat(times),
            ends.repeat(times)
        );
        all(&source, E2021);
    }
}
